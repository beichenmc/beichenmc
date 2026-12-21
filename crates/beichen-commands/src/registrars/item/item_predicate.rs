//! `ItemPredicateArgument` (`ItemPredicateArgument`) and the packrat grammar it wraps
//! (`ComponentPredicateParser`), as used by `/clear` and `execute if items`.
//!
//! The grammar, as vanilla builds it (`ComponentPredicateParser.createGrammar`):
//!
//! ```text
//! top          := type ( '[' conditions? ']' )?
//! type         := id | '#' tag | '*'
//! conditions   := alternatives ( ',' conditions )?      AND over the items
//! alternatives := term ( '|' alternatives )?            OR
//! term         := test | '!' test                       NOT
//! test         := component '=' snbt
//!               | predicate '~' snbt
//!               | component
//! ```
//!
//! Nothing skips whitespace inside a predicate (`StringReaderTerms.character` does not), so the
//! argument ends where the grammar does: `execute if items … minecraft:stone[…] run …`.
//!
//! Matching (`ItemPredicateArgument.Result` = `Util.allOf(conditions)`): every top-level condition
//! must hold. A component `=` test compares the decoded expected value with the stack's effective
//! component (`Objects.equals(expected, itemStack.get(type))`, patch first, then the item's
//! default components); a bare component tests `itemStack.has(type)`, which includes defaults.
use mc_data::item::Item;
use mc_loot::Bounds;
use mc_nbt::{Compound, Tag};
use std::sync::Arc;

use mc_protocol::item::{
    component_id, AttributeModifierEntry, DataComponent, EquipmentSlotGroup, FireworkExplosion, Holder, ItemStack,
    ItemStackTemplate,
};
use mc_protocol::text::Text;
use mc_protocol::Identifier;

use mc_nbt::compare::compare_nbt;
use crate::{lang_msg, tag_to_component};

/// `Registries.ITEM` tag registry name (`TagKey.create(Registries.ITEM, id)`).
const ITEM_REGISTRY: &str = "minecraft:item";
/// `ItemPredicateArgument.COUNT_ID` — the pseudo component/predicate `count`.
const COUNT_ID: &str = "minecraft:count";
/// `DataComponentPredicates`' registered predicate types, in registration order.
const PREDICATE_IDS: [&str; 15] = [
    "minecraft:damage",
    "minecraft:enchantments",
    "minecraft:stored_enchantments",
    "minecraft:potion_contents",
    "minecraft:custom_data",
    "minecraft:container",
    "minecraft:bundle_contents",
    "minecraft:firework_explosion",
    "minecraft:fireworks",
    "minecraft:writable_book_content",
    "minecraft:written_book_content",
    "minecraft:attribute_modifiers",
    "minecraft:trim",
    "minecraft:jukebox_playable",
    "minecraft:villager/variant",
];
/// The predicates `sub_predicate` decodes (all 15 registered `DataComponentPredicates`).
const SUPPORTED_PREDICATE_IDS: [&str; 15] = [
    "minecraft:damage",
    "minecraft:custom_data",
    "minecraft:enchantments",
    "minecraft:stored_enchantments",
    "minecraft:potion_contents",
    "minecraft:trim",
    "minecraft:container",
    "minecraft:bundle_contents",
    "minecraft:fireworks",
    "minecraft:firework_explosion",
    "minecraft:written_book_content",
    "minecraft:writable_book_content",
    "minecraft:attribute_modifiers",
    "minecraft:jukebox_playable",
    "minecraft:villager/variant",
];
const ENCHANTMENT_REGISTRY: &str = "minecraft:enchantment";
const POTION_REGISTRY: &str = "minecraft:potion";
const TRIM_MATERIAL_REGISTRY: &str = "minecraft:trim_material";
const TRIM_PATTERN_REGISTRY: &str = "minecraft:trim_pattern";
const JUKEBOX_SONG_REGISTRY: &str = "minecraft:jukebox_song";
const VILLAGER_TYPE_REGISTRY: &str = "minecraft:villager_type";

/// A parsed `ItemPredicateArgument`: the conditions that must all hold (`Util.allOf`).
#[derive(Debug, Clone)]
pub struct ItemPredicate {
    /// One entry per condition: the OR of its (possibly negated) tests.
    conditions: Vec<Vec<Literal>>,
}

/// `term`: a test, negated by a leading `!`.
#[derive(Debug, Clone)]
struct Literal {
    negated: bool,
    test: Test,
}

/// `test` / `type`: one leaf of the grammar.
#[derive(Debug, Clone)]
enum Test {
    /// `*`, and a bare `count` (`PSEUDO_COMPONENTS` presence is always true).
    Always,
    /// `minecraft:stone` — `itemStack.is(item)`.
    Item(Item),
    /// `#minecraft:logs` — `itemStack.is(tag)`; the namespaced tag name.
    Tag(String),
    /// `count=…` / `count~…` — `MinMaxBounds.Ints` on the stack count.
    Count(Bounds<i32>),
    /// `<component>` — `itemStack.has(type)`; the namespaced component id.
    Has(String),
    /// `<component>=<snbt>` — the namespaced component id and its decoded expected value.
    Equals(String, DataComponent),
    /// `<predicate>~<snbt>`: a supported `DataComponentPredicate`, tested on the component `id`.
    Sub { id: String, sub: Sub },
}

impl ItemPredicate {
    /// `ItemPredicateArgument.Result.test(itemStack)`.
    pub fn test(&self, stack: &ItemStack) -> bool {
        self.conditions
            .iter()
            .all(|alternatives| alternatives.iter().any(|lit| lit.test.matches(stack) != lit.negated))
    }
}

impl Test {
    fn matches(&self, stack: &ItemStack) -> bool {
        match self {
            Test::Always => true,
            Test::Item(item) => stack.item == *item,
            Test::Tag(tag) => mc_data::tags::item_contains(tag, stack.item.0),
            Test::Count(bounds) => bounds.matches(stack.count),
            Test::Has(id) => !matches!(effective(stack, id), Effective::Absent),
            Test::Equals(id, expected) => match effective(stack, id) {
                Effective::Absent => false,
                Effective::Patched(actual) => actual == *expected,
                // A default is decoded through the same decoder as the expected value, so the
                // comparison is between two typed values of the same component.
                Effective::Default(tag) => tag_to_component(id, &tag).is_ok_and(|actual| actual == *expected),
            },
            Test::Sub { id, sub } => sub.matches(stack, id),
        }
    }
}

/// The stack's effective view of one component (`DataComponentGetter.get`).
enum Effective {
    /// Absent: removed by the patch, or not in the patch and not a default of the item.
    Absent,
    /// Set by the stack's own patch (typed, already on the wire).
    Patched(DataComponent),
    /// The item's default value (`items.json` SNBT `components`), not yet decoded.
    Default(Tag),
}

/// The stack's effective typed value of one component: a patch entry, else an item default decoded
/// through the decoder the expected values use. `None` when absent or not decodable.
fn typed(stack: &ItemStack, id: &str) -> Option<DataComponent> {
    match effective(stack, id) {
        Effective::Absent => None,
        Effective::Patched(value) => Some(value),
        Effective::Default(tag) => tag_to_component(id, &tag).ok(),
    }
}

/// A `DataComponentPredicate` (`~` form). `SingleComponentItemPredicate.matches` needs the component
/// to be present; each arm below is the vanilla `matches(value)` of that predicate.
#[derive(Debug, Clone)]
enum Sub {
    /// `DamagePredicate.matches`: `durability` bounds `maxDamage - damage`, `damage` bounds `damage`.
    Damage { durability: Bounds<i32>, damage: Bounds<i32> },
    /// `NbtPredicate.matches`: a partial match against the custom data (the empty compound when absent).
    CustomData(Tag),
    /// `EnchantmentsPredicate.matches`: every predicate must be contained.
    Enchantments(Vec<EnchantmentPredicate>),
    /// `PotionsPredicate.matches`: the stack's potion is in the set.
    Potion(Holders),
    /// `TrimPredicate.matches`: the material and the pattern, when given, are in their sets.
    Trim { material: Option<Holders>, pattern: Option<Holders> },
    /// `FireworksPredicate.matches`: the explosions collection, and the flight duration bounds.
    Fireworks { explosions: Option<Collection<FireworkPredicate>>, flight_duration: Bounds<i32> },
    /// `FireworkExplosionPredicate.matches`.
    FireworkExplosion(FireworkPredicate),
    /// `WrittenBookPredicate.matches`: exact author and title, the generation bounds, `resolved`, and the pages.
    WrittenBook {
        pages: Option<Collection<Text>>,
        author: Option<String>,
        title: Option<String>,
        generation: Bounds<i32>,
        resolved: Option<bool>,
    },
    /// `WritableBookPredicate.matches`: the pages' raw text.
    WritableBook(Option<Collection<String>>),
    /// `AttributeModifiersPredicate.matches`: the modifier entries.
    Attributes(Option<Collection<AttributeEntryPredicate>>),
    /// `ContainerPredicate.matches`: the container's non-empty items.
    Container(Option<Collection<Arc<mc_loot::ItemPredicate>>>),
    /// `BundlePredicate.matches`: the bundle's items.
    Bundle(Option<Collection<Arc<mc_loot::ItemPredicate>>>),
    /// `JukeboxPlayablePredicate.matches`: the optional `song` holder set.
    JukeboxPlayable(Option<Holders>),
    /// `VillagerTypePredicate.matches`: the `villager/variant` holder set.
    VillagerVariant(Holders),
}

impl Sub {
    fn matches(&self, stack: &ItemStack, id: &str) -> bool {
        match self {
            Sub::Damage { durability, damage } => match typed(stack, "minecraft:damage") {
                Some(DataComponent::Int(d)) => {
                    let max = match typed(stack, "minecraft:max_damage") {
                        Some(DataComponent::Int(max)) => max,
                        _ => 0,
                    };
                    durability.matches(max - d) && damage.matches(d)
                }
                _ => false,
            },
            Sub::CustomData(expected) => {
                let actual = match typed(stack, id) {
                    Some(DataComponent::Nbt(tag)) => tag,
                    _ => Tag::Compound(Compound::default()),
                };
                compare_nbt(expected, Some(&actual))
            }
            Sub::Enchantments(predicates) => match typed(stack, id) {
                Some(DataComponent::Enchantments(list)) => predicates.iter().all(|p| p.contained_in(&list)),
                _ => false,
            },
            Sub::Potion(potions) => match typed(stack, id) {
                Some(DataComponent::PotionContents(contents)) => contents.potion.is_some_and(|p| potions.contains(p)),
                _ => false,
            },
            Sub::Trim { material, pattern } => match typed(stack, id) {
                Some(DataComponent::ArmorTrim(trim)) => {
                    material.as_ref().is_none_or(|m| m.contains(trim.material.entry_id()))
                        && pattern.as_ref().is_none_or(|p| p.contains(trim.pattern.entry_id()))
                }
                _ => false,
            },
            Sub::Fireworks { explosions, flight_duration } => match typed(stack, id) {
                Some(DataComponent::Fireworks(fireworks)) => {
                    explosions.as_ref().is_none_or(|c| c.matches(&fireworks.explosions, |p, e| p.test(e)))
                        && flight_duration.matches(fireworks.flight_duration)
                }
                _ => false,
            },
            Sub::FireworkExplosion(predicate) => match typed(stack, id) {
                Some(DataComponent::FireworkExplosion(explosion)) => predicate.test(&explosion),
                _ => false,
            },
            Sub::WrittenBook { pages, author, title, generation, resolved } => match typed(stack, id) {
                Some(DataComponent::WrittenBookContent(book)) => {
                    author.as_ref().is_none_or(|a| *a == book.author)
                        && title.as_ref().is_none_or(|t| *t == book.title.raw)
                        && generation.matches(book.generation)
                        && resolved.is_none_or(|r| r == book.resolved)
                        && pages.as_ref().is_none_or(|c| c.matches(&book.pages, |p, page| *p == page.raw))
                }
                _ => false,
            },
            Sub::WritableBook(pages) => match typed(stack, id) {
                Some(DataComponent::WritableBookContent(book)) => {
                    pages.as_ref().is_none_or(|c| c.matches(&book.pages, |p, page| *p == page.raw))
                }
                _ => false,
            },
            Sub::Attributes(modifiers) => match typed(stack, id) {
                Some(DataComponent::AttributeModifiers(entries)) => {
                    modifiers.as_ref().is_none_or(|c| c.matches(&entries, |p, e| p.test(e)))
                }
                _ => false,
            },
            Sub::Container(items) => match typed(stack, id) {
                Some(DataComponent::ContainerContents(slots)) => {
                    let stacks: Vec<ItemStack> = slots.iter().flatten().map(template_stack).filter(|s| !s.is_empty()).collect();
                    items.as_ref().is_none_or(|c| c.matches(&stacks, |p, s| item_matches(p, s)))
                }
                _ => false,
            },
            Sub::Bundle(items) => match typed(stack, id) {
                Some(DataComponent::ItemStackTemplates(templates)) => {
                    let stacks: Vec<ItemStack> = templates.iter().map(template_stack).collect();
                    items.as_ref().is_none_or(|c| c.matches(&stacks, |p, s| item_matches(p, s)))
                }
                _ => false,
            },
            Sub::JukeboxPlayable(song) => match typed(stack, id) {
                Some(DataComponent::JukeboxPlayable(holder)) => match (song, holder) {
                    (None, _) => true,
                    (Some(set), Holder::Reference(ref_id)) => set.contains(ref_id - 1),
                    (Some(_), Holder::Direct(_)) => false,
                },
                _ => false,
            },
            Sub::VillagerVariant(variants) => match typed(stack, id) {
                Some(DataComponent::RegistryEntry(v)) => variants.contains(v),
                _ => false,
            },
        }
    }
}

/// `EnchantmentPredicate`: an enchantment from `enchantments` (any when absent) at a level in `levels`.
#[derive(Debug, Clone)]
struct EnchantmentPredicate {
    enchantments: Option<Holders>,
    levels: Bounds<i32>,
}

impl EnchantmentPredicate {
    /// `EnchantmentPredicate.containedIn` over the stack's `(enchantment id, level)` list.
    fn contained_in(&self, enchantments: &[(i32, i32)]) -> bool {
        match &self.enchantments {
            Some(set) => enchantments.iter().any(|&(id, level)| set.contains(id) && self.levels.matches(level)),
            None if self.levels.min.is_some() || self.levels.max.is_some() => {
                enchantments.iter().any(|&(_, level)| self.levels.matches(level))
            }
            None => !enchantments.is_empty(),
        }
    }
}

/// A `HolderSet` of one registry (`RegistryCodecs.homogeneousList`): listed ids, or a `#tag`.
#[derive(Debug, Clone)]
enum Holders {
    Ids(Vec<i32>),
    Tag { registry: &'static str, name: String },
}

impl Holders {
    fn contains(&self, id: i32) -> bool {
        match self {
            Holders::Ids(ids) => ids.contains(&id),
            Holders::Tag { registry, name } => u16::try_from(id).is_ok_and(|id| mc_data::tags::contains(registry, name, id)),
        }
    }
}

/// Decode the `~` value of a supported predicate (`DataComponentPredicates`' codecs).
fn sub_predicate(id: &str, tag: &Tag) -> Result<Sub, String> {
    let compound = |tag: &Tag| match tag {
        Tag::Compound(c) => Ok(c.clone()),
        other => Err(format!("Not a map: {}", mc_nbt::snbt::to_snbt(other))),
    };
    Ok(match id {
        "minecraft:damage" => {
            let c = compound(tag)?;
            Sub::Damage { durability: field_bounds(id, &c, "durability")?, damage: field_bounds(id, &c, "damage")? }
        }
        "minecraft:custom_data" => {
            compound(tag)?;
            Sub::CustomData(tag.clone())
        }
        "minecraft:enchantments" | "minecraft:stored_enchantments" => {
            let Tag::List(list) = tag else {
                return Err(format!("expected a list, got {}", mc_nbt::snbt::to_snbt(tag)));
            };
            let mut predicates = Vec::with_capacity(list.0.len());
            for element in list.0.iter() {
                let c = compound(element)?;
                predicates.push(EnchantmentPredicate {
                    enchantments: c.get("enchantments").map(|t| holders(ENCHANTMENT_REGISTRY, t)).transpose()?,
                    levels: field_bounds(id, &c, "levels")?,
                });
            }
            Sub::Enchantments(predicates)
        }
        "minecraft:potion_contents" => Sub::Potion(holders(POTION_REGISTRY, tag)?),
        "minecraft:trim" => {
            let c = compound(tag)?;
            Sub::Trim {
                material: c.get("material").map(|t| holders(TRIM_MATERIAL_REGISTRY, t)).transpose()?,
                pattern: c.get("pattern").map(|t| holders(TRIM_PATTERN_REGISTRY, t)).transpose()?,
            }
        }
        "minecraft:fireworks" => {
            let c = compound_of(tag)?;
            Sub::Fireworks {
                explosions: c.get("explosions").map(|t| collection(id, t, firework_element)).transpose()?,
                flight_duration: field_bounds(id, c, "flight_duration")?,
            }
        }
        "minecraft:firework_explosion" => Sub::FireworkExplosion(firework_element(tag)?),
        "minecraft:written_book_content" => {
            let c = compound_of(tag)?;
            Sub::WrittenBook {
                pages: c.get("pages").map(|t| collection(id, t, page_text)).transpose()?,
                author: c.get("author").map(|t| string_of(t).map(str::to_string)).transpose()?,
                title: c.get("title").map(|t| string_of(t).map(str::to_string)).transpose()?,
                generation: field_bounds(id, c, "generation")?,
                resolved: flag_of(c, "resolved")?,
            }
        }
        "minecraft:writable_book_content" => {
            let c = compound_of(tag)?;
            Sub::WritableBook(
                c.get("pages")
                    .map(|t| collection(id, t, |page| string_of(page).map(str::to_string)))
                    .transpose()?,
            )
        }
        "minecraft:attribute_modifiers" => {
            let c = compound_of(tag)?;
            Sub::Attributes(c.get("modifiers").map(|t| collection(id, t, attribute_element)).transpose()?)
        }
        "minecraft:container" => {
            let c = compound_of(tag)?;
            Sub::Container(c.get("items").map(|t| collection(id, t, item_element)).transpose()?)
        }
        "minecraft:bundle_contents" => {
            let c = compound_of(tag)?;
            Sub::Bundle(c.get("items").map(|t| collection(id, t, item_element)).transpose()?)
        }
        "minecraft:jukebox_playable" => {
            let c = compound_of(tag)?;
            Sub::JukeboxPlayable(c.get("song").map(|t| holders(JUKEBOX_SONG_REGISTRY, t)).transpose()?)
        }
        "minecraft:villager/variant" => Sub::VillagerVariant(holders(VILLAGER_TYPE_REGISTRY, tag)?),
        other => return Err(format!("{other} is not supported yet")),
    })
}

/// An optional `MinMaxBounds.Ints` field of a predicate compound (`ANY` when absent).
fn field_bounds(_id: &str, c: &Compound, key: &str) -> Result<Bounds<i32>, String> {
    match c.get(key) {
        Some(tag) => bounds(tag),
        None => Ok(Bounds { min: None, max: None }),
    }
}

/// `RegistryCodecs.homogeneousList(registry)`: one entry, one `#tag`, or a list of entries.
fn holders(registry: &'static str, tag: &Tag) -> Result<Holders, String> {
    match tag {
        Tag::String(s) => match s.strip_prefix('#') {
            Some(tag_name) => {
                let name = namespaced(tag_name);
                if mc_data::tags::sorted(registry, &name).is_none() {
                    return Err(format!("Unknown {registry} tag '{name}'"));
                }
                Ok(Holders::Tag { registry, name })
            }
            None => entry_id(registry, s).map(|id| Holders::Ids(vec![id])),
        },
        Tag::List(list) => list
            .0
            .iter()
            .map(|t| match t {
                Tag::String(s) => entry_id(registry, s),
                other => Err(format!("expected a registry entry, got {}", mc_nbt::snbt::to_snbt(other))),
            })
            .collect::<Result<Vec<i32>, String>>()
            .map(Holders::Ids),
        other => Err(format!("expected a registry entry, got {}", mc_nbt::snbt::to_snbt(other))),
    }
}

fn entry_id(registry: &str, name: &str) -> Result<i32, String> {
    let name = namespaced(name);
    // The same tables the component decoders write with: potions are plain protocol ids
    // (`protocol_id`), enchantments and trim entries are synced registry ids (`synced`).
    mc_data::registry::protocol_id(registry, &name)
        .or_else(|| mc_data::synced::entry_id(registry, &name).map(i32::from))
        .ok_or_else(|| format!("Unknown {registry} '{name}'"))
}

/// `minecraft:`-qualify a registry name written without a namespace.
fn namespaced(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

const ATTRIBUTE_REGISTRY: &str = "minecraft:attribute";

/// `CollectionPredicate` (advancements/predicates/CollectionPredicate) over the values of a list:
/// `contains` (every element predicate matches some value), `count` (each entry's matching values are
/// within its bounds) and `size` (the number of values is within bounds). An absent part always holds.
#[derive(Debug, Clone)]
struct Collection<P> {
    contains: Vec<P>,
    counts: Vec<(P, Bounds<i32>)>,
    size: Option<Bounds<i32>>,
}

impl<P> Collection<P> {
    fn matches<T>(&self, values: &[T], test: impl Fn(&P, &T) -> bool) -> bool {
        self.contains.iter().all(|p| values.iter().any(|v| test(p, v)))
            && self
                .counts
                .iter()
                .all(|(p, bounds)| bounds.matches(values.iter().filter(|v| test(p, *v)).count() as i32))
            && self.size.is_none_or(|bounds| bounds.matches(values.len() as i32))
    }
}

/// Decode a `CollectionPredicate` object; `element` decodes one element predicate from its NBT value.
fn collection<P>(_id: &str, tag: &Tag, element: impl Fn(&Tag) -> Result<P, String>) -> Result<Collection<P>, String> {
    let c = compound_of(tag)?;
    let contains = match c.get("contains") {
        None => Vec::new(),
        Some(Tag::List(list)) => list.0.iter().map(&element).collect::<Result<Vec<P>, String>>()?,
        Some(other) => return Err(format!("expected a list, got {}", mc_nbt::snbt::to_snbt(other))),
    };
    let counts = match c.get("count") {
        None => Vec::new(),
        Some(Tag::List(list)) => list
            .0
            .iter()
            .map(|entry| -> Result<(P, Bounds<i32>), String> {
                let e = compound_of(entry)?;
                let test = element(e.get("test").ok_or_else(|| "a count entry needs a test".to_string())?)?;
                let count = bounds(e.get("count").ok_or_else(|| "a count entry needs a count".to_string())?)?;
                Ok((test, count))
            })
            .collect::<Result<Vec<(P, Bounds<i32>)>, String>>()?,
        Some(other) => return Err(format!("expected a list, got {}", mc_nbt::snbt::to_snbt(other))),
    };
    let size = c.get("size").map(|t| bounds(t)).transpose()?;
    Ok(Collection { contains, counts, size })
}

fn compound_of(tag: &Tag) -> Result<&Compound, String> {
    match tag {
        Tag::Compound(c) => Ok(c),
        other => Err(format!("Not a map: {}", mc_nbt::snbt::to_snbt(other))),
    }
}

fn string_of(tag: &Tag) -> Result<&str, String> {
    match tag {
        Tag::String(s) => Ok(s),
        other => Err(format!("expected a string, got {}", mc_nbt::snbt::to_snbt(other))),
    }
}

/// A boolean field. NBT booleans are bytes (`NbtOps.getBooleanValue`): nonzero is true.
fn flag_of(c: &Compound, key: &str) -> Result<Option<bool>, String> {
    match c.get(key) {
        None => Ok(None),
        Some(Tag::Byte(v)) => Ok(Some(*v != 0)),
        Some(other) => Err(format!("expected a boolean for {key}, got {}", mc_nbt::snbt::to_snbt(other))),
    }
}

/// `Bounds<f64>` for `MinMaxBounds.Doubles`: an exact number, or `{min?, max?}`.
fn bounds_f64(tag: &Tag) -> Result<Bounds<f64>, String> {
    let num = |t: &Tag| t.as_f64().ok_or_else(|| format!("expected a number, got {}", mc_nbt::snbt::to_snbt(t)));
    match tag {
        Tag::Compound(c) => Ok(Bounds {
            min: c.get("min").map(|t| num(t)).transpose()?,
            max: c.get("max").map(|t| num(t)).transpose()?,
        }),
        other => {
            let v = num(other)?;
            Ok(Bounds { min: Some(v), max: Some(v) })
        }
    }
}

/// `FireworkExplosionPredicate.FireworkPredicate`: an explosion's shape, twinkle and trail.
#[derive(Debug, Clone)]
struct FireworkPredicate {
    shape: Option<i32>,
    twinkle: Option<bool>,
    trail: Option<bool>,
}

impl FireworkPredicate {
    fn test(&self, explosion: &FireworkExplosion) -> bool {
        self.shape.is_none_or(|shape| shape == explosion.shape)
            && self.twinkle.is_none_or(|twinkle| twinkle == explosion.has_twinkle)
            && self.trail.is_none_or(|trail| trail == explosion.has_trail)
    }
}

fn firework_element(tag: &Tag) -> Result<FireworkPredicate, String> {
    let c = compound_of(tag)?;
    let shape = match c.get("shape") {
        None => None,
        Some(t) => Some(match string_of(t)? {
            "small_ball" => 0,
            "large_ball" => 1,
            "star" => 2,
            "creeper" => 3,
            "burst" => 4,
            other => return Err(format!("unknown firework shape '{other}'")),
        }),
    };
    Ok(FireworkPredicate { shape, twinkle: flag_of(c, "has_twinkle")?, trail: flag_of(c, "has_trail")? })
}

/// A written page's expected content decoded via the standard SNBT text component parser.
fn page_text(tag: &Tag) -> Result<Text, String> {
    crate::snbt_component(tag)
}

/// `AttributeModifiersPredicate.EntryPredicate`: the attribute, modifier id, amount, operation and slot.
#[derive(Debug, Clone)]
struct AttributeEntryPredicate {
    attribute: Option<Holders>,
    id: Option<Identifier>,
    amount: Bounds<f64>,
    operation: Option<i32>,
    slot: Option<EquipmentSlotGroup>,
}

impl AttributeEntryPredicate {
    fn test(&self, entry: &AttributeModifierEntry) -> bool {
        self.attribute.as_ref().is_none_or(|set| set.contains(entry.attribute))
            && self.id.as_ref().is_none_or(|id| *id == entry.modifier_id)
            && self.amount.matches(entry.amount)
            && self.operation.is_none_or(|op| op == entry.operation)
            && self.slot.as_ref().is_none_or(|slot| *slot == entry.slot)
    }
}

fn attribute_element(tag: &Tag) -> Result<AttributeEntryPredicate, String> {
    let c = compound_of(tag)?;
    Ok(AttributeEntryPredicate {
        attribute: c.get("attribute").map(|t| holders(ATTRIBUTE_REGISTRY, t)).transpose()?,
        id: match c.get("id") {
            None => None,
            Some(t) => Some(string_of(t)?.parse::<Identifier>().map_err(|e| e.to_string())?),
        },
        amount: match c.get("amount") {
            None => Bounds { min: None, max: None },
            Some(t) => bounds_f64(t)?,
        },
        operation: match c.get("operation") {
            None => None,
            Some(t) => Some(operation_id(string_of(t)?)?),
        },
        slot: match c.get("slot") {
            None => None,
            Some(t) => Some(slot_group(string_of(t)?)?),
        },
    })
}

/// `AttributeModifier.Operation` by its serialized name, as the attribute id the stack stores.
fn operation_id(name: &str) -> Result<i32, String> {
    match name {
        "add_value" => Ok(0),
        "add_multiplied_base" => Ok(1),
        "add_multiplied_total" => Ok(2),
        other => Err(format!("unknown attribute operation '{other}'")),
    }
}

/// `EquipmentSlotGroup.CODEC` by its serialized name.
fn slot_group(name: &str) -> Result<EquipmentSlotGroup, String> {
    EquipmentSlotGroup::from_name(name).ok_or_else(|| format!("unknown equipment slot group '{name}'"))
}

/// A container or bundle element: an advancement `ItemPredicate` (`items`, `count`, `components`,
/// `predicates`), read through the loot item predicate parser.
fn item_element(tag: &Tag) -> Result<Arc<mc_loot::ItemPredicate>, String> {
    mc_loot::parse_item_predicate_json(&mc_nbt::nbt_to_json(tag)).map(Arc::new).map_err(|e| e.to_string())
}

/// `ItemPredicate.test(stack)` for a nested item predicate. The predicate reads no randomness, so one
/// fixed source serves every call.
fn item_matches(predicate: &mc_loot::ItemPredicate, stack: &ItemStack) -> bool {
    mc_loot::item_predicate_matches(
        &mc_loot::LootContext::default(),
        predicate,
        stack,
        &mut PredicateRng(mc_random::LegacyRandomSource::new(0)),
    )
}

/// `LootRng` over vanilla's legacy random source. An item predicate draws nothing, so the seed never
/// reaches a result; the wrapper carries the source the shared matcher's signature takes.
struct PredicateRng(mc_random::LegacyRandomSource);

impl mc_loot::LootRng for PredicateRng {
    fn next_f32(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            0
        } else {
            self.0.next_int_bound(bound)
        }
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// An `ItemStackTemplate` as the stack it makes.
fn template_stack(template: &ItemStackTemplate) -> ItemStack {
    ItemStack { item: Item(template.item as u16), count: template.count, patch: template.patch.clone() }
}

/// `PatchedDataComponentMap.get`: a patch entry wins; a patch removal hides the default.
fn effective(stack: &ItemStack, id: &str) -> Effective {
    if let Some(value) = stack.patch.get_named(id) {
        return Effective::Patched(value.clone());
    }
    if component_id(id).is_some_and(|wire| stack.patch.removed().contains(&wire)) {
        return Effective::Absent;
    }
    let Some(snbt) = stack.item.components_snbt() else { return Effective::Absent };
    let Ok(components) = mc_nbt::snbt::parse_compound(snbt) else { return Effective::Absent };
    match components.get(id) {
        Some(tag) => Effective::Default(tag.clone()),
        None => Effective::Absent,
    }
}

/// Parse an `ItemPredicateArgument` from its full text (`minecraft:stone[…]`).
pub fn parse(src: &str) -> Result<ItemPredicate, String> {
    parse_at(src).map_err(|(message, _)| message)
}

/// [`parse`] with the error's cursor, a byte offset into `src`: where the parser stood when it failed. Vanilla reports
/// the item predicate's errors there (the id, component or value it had read).
pub fn parse_at(src: &str) -> Result<ItemPredicate, (String, usize)> {
    let mut p = Parser { src, pos: 0 };
    let conditions = match predicate(&mut p) {
        Ok(conditions) => conditions,
        Err(message) => return Err((message, p.pos)),
    };
    if p.pos != src.len() {
        return Err((lang_msg("command.expected.separator", &[]), p.pos));
    }
    Ok(ItemPredicate { conditions })
}

/// `type ('[' conditions? ']')?`, read to the end of the predicate's brackets.
fn predicate(p: &mut Parser) -> Result<Vec<Vec<Literal>>, String> {
    let ty = p.type_()?;
    let mut conditions = vec![vec![Literal { negated: false, test: ty }]];
    if p.eat('[') {
        p.skip_spaces();
        if p.peek() != Some(']') {
            conditions.extend(p.conditions()?);
        }
        p.expect(']')?;
    }
    Ok(conditions)
}

/// The number of whitespace-split tokens one item predicate spans, starting at `tokens[0]`:
/// the first token, plus the following ones while its `[`…`]` is still open. The dispatcher
/// joins them back with single spaces (as the other SNBT-bearing arguments do). A lone `#`
/// is incomplete the same way an open bracket is: the grammar skips the whitespace before
/// the tag identifier (`# x` reads the tag `minecraft:x`), so the next token is the same
/// argument.
pub(crate) fn token_extent(tokens: &[&str]) -> usize {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, token) in tokens.iter().enumerate() {
        for c in token.chars() {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => quote = Some(c),
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 && quote.is_none() && !(*token == "#" && i + 1 < tokens.len()) {
            return i + 1;
        }
    }
    tokens.len()
}

/// The recursive-descent parser over the predicate text. Positions are byte offsets.
struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn skip_spaces(&mut self) {
        let rest = &self.src[self.pos..];
        self.pos += rest.len() - rest.trim_start_matches(' ').len();
    }

    /// `StringReaderTerms.character`: whitespace comes before the terminal, never after it.
    fn eat(&mut self, c: char) -> bool {
        self.skip_spaces();
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(format!("Expected literal {c}"))
        }
    }

    /// `type := element | '#' tag | '*'` (`ElementLookupRule` / `TagLookupRule`).
    fn type_(&mut self) -> Result<Test, String> {
        if self.eat('*') {
            return Ok(Test::Always);
        }
        if self.eat('#') {
            let id = self.identifier()?;
            if mc_data::tags::sorted(ITEM_REGISTRY, &id).is_none() {
                return Err(lang_msg("arguments.item.tag.unknown", &[&id]));
            }
            return Ok(Test::Tag(id));
        }
        let id = self.identifier()?;
        let item = Item::from_name(&id).ok_or_else(|| lang_msg("argument.item.id.invalid", &[&id]))?;
        Ok(Test::Item(item))
    }

    /// `conditions := alternatives (',' conditions)?`
    fn conditions(&mut self) -> Result<Vec<Vec<Literal>>, String> {
        let mut out = vec![self.alternatives()?];
        while self.eat(',') {
            out.push(self.alternatives()?);
        }
        Ok(out)
    }

    /// `alternatives := term ('|' alternatives)?`
    fn alternatives(&mut self) -> Result<Vec<Literal>, String> {
        let mut out = vec![self.term()?];
        while self.eat('|') {
            out.push(self.term()?);
        }
        Ok(out)
    }

    /// `term := test | '!' test`
    fn term(&mut self) -> Result<Literal, String> {
        let negated = self.eat('!');
        Ok(Literal { negated, test: self.test()? })
    }

    /// `test := component '=' snbt | predicate '~' snbt | component`. The first matching
    /// alternative wins; errors come from the first alternative that names the failing lookup
    /// (`LongestOnly` keeps the first error at the furthest cursor).
    fn test(&mut self) -> Result<Test, String> {
        let id = self.identifier()?;
        let end = self.pos;
        if self.eat('=') {
            if id == COUNT_ID {
                let tag = self.snbt()?;
                self.value_terminator()?;
                return Ok(Test::Count(count_bounds(&id, &tag, false)?));
            }
            if let Err(message) = ensure_component(&id) {
                // The component is checked before its operator is read, so the cursor stays at the id's end.
                self.pos = end;
                return Err(message);
            }
            let tag = self.snbt()?;
            self.value_terminator()?;
            let value = tag_to_component(&id, &tag).map_err(|why| lang_msg("arguments.item.component.malformed", &[&id, &why]))?;
            return Ok(Test::Equals(id, value));
        }
        if self.eat('~') {
            if id == COUNT_ID {
                let tag = self.snbt()?;
                self.value_terminator()?;
                return Ok(Test::Count(count_bounds(&id, &tag, true)?));
            }
            // Unknown names report the component error: the first alternative's lookup stores it
            // first (`ComponentPredicateParser.test`). A component that is not a predicate reports
            // the predicate error.
            if SUPPORTED_PREDICATE_IDS.contains(&id.as_str()) {
                let tag = self.snbt()?;
                self.value_terminator()?;
                let sub = sub_predicate(&id, &tag).map_err(|why| lang_msg("arguments.item.predicate.malformed", &[&id, &why]))?;
                return Ok(Test::Sub { id, sub });
            }
            if PREDICATE_IDS.contains(&id.as_str()) {
                return Err(format!("Item predicate '{id}' is not supported yet"));
            }
            if component_id(&id).is_none() {
                self.pos = end;
                return Err(lang_msg("arguments.item.component.unknown", &[&id]));
            }
            self.pos = end;
            return Err(lang_msg("arguments.item.predicate.unknown", &[&id]));
        }
        if id == COUNT_ID {
            return Ok(Test::Always);
        }
        ensure_component(&id)?;
        Ok(Test::Has(id))
    }

    /// `IdentifierParseRule`: `namespace:path`, the namespace defaulting to `minecraft`.
    fn identifier(&mut self) -> Result<String, String> {
        self.skip_spaces();
        let rest = &self.src[self.pos..];
        let len = rest
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | ':' | '/' | '.' | '-')))
            .unwrap_or(rest.len());
        let raw = &rest[..len];
        if raw.is_empty() {
            return Err(lang_msg("argument.id.invalid", &[]));
        }
        self.pos += len;
        let (ns, path) = raw.split_once(':').unwrap_or(("minecraft", raw));
        let ns_ok = !ns.is_empty() && ns.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
        let path_ok = !path.is_empty()
            && path.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-' | '/'));
        if !ns_ok || !path_ok {
            return Err(lang_msg("argument.id.invalid", &[]));
        }
        Ok(format!("{ns}:{path}"))
    }

    /// One SNBT value (`TagParseRule`). The SNBT grammar itself stops at the end of the value;
    /// the predicate grammar's `|`/`,`/`]` terminals read what follows it.
    fn snbt(&mut self) -> Result<Tag, String> {
        self.skip_spaces();
        let start = self.pos;
        match mc_nbt::snbt::parse_prefix(&self.src[start..]) {
            Ok((tag, used)) => {
                self.pos = start + used;
                Ok(tag)
            }
            Err(e) => {
                self.pos = start + e.pos;
                Err(e.message)
            }
        }
    }

    /// After a component or predicate value the next token of the alternatives grammar is `|`.
    /// When it is another character, that terminal's failure is the first error stored at the
    /// furthest cursor (ahead of the enclosing `,` and `]` terminals).
    fn value_terminator(&mut self) -> Result<(), String> {
        self.skip_spaces();
        if self.peek().is_some_and(|c| !matches!(c, '|' | ',' | ']')) {
            return Err("Expected literal |".to_string());
        }
        Ok(())
    }
}

/// A component name must be a registered data component (`ComponentLookupRule`).
fn ensure_component(id: &str) -> Result<(), String> {
    if component_id(id).is_some() {
        Ok(())
    } else {
        Err(lang_msg("arguments.item.component.unknown", &[id]))
    }
}

/// The `count` pseudo component/predicate's integer codec. A scalar in the `=` form decodes as
/// the exact integer; in the `~` form the codec's map alternative is tried first, so a scalar
/// that is not a number carries both either-branch failures.
fn count_bounds(id: &str, tag: &Tag, predicate: bool) -> Result<Bounds<i32>, String> {
    let malformed = |why: &str| {
        if predicate {
            lang_msg("arguments.item.predicate.malformed", &[id, why])
        } else {
            lang_msg("arguments.item.component.malformed", &[id, why])
        }
    };
    let as_int = |t: &Tag| t.as_f64().map(|v| v as i32);
    let out = match tag {
        Tag::Compound(c) => {
            let mut min = None;
            let mut max = None;
            if let Some(t) = c.get("min") {
                let Some(v) = as_int(t) else {
                    let why = if predicate {
                        "Failed to parse either. First: Not a number; Second: Not a number"
                    } else {
                        "Not a number"
                    };
                    return Err(malformed(why));
                };
                min = Some(v);
            }
            if let Some(t) = c.get("max") {
                let Some(v) = as_int(t) else {
                    let why = if predicate {
                        "Failed to parse either. First: Not a number; Second: Not a number"
                    } else {
                        "Not a number"
                    };
                    return Err(malformed(why));
                };
                max = Some(v);
            }
            Bounds { min, max }
        }
        other => {
            let Some(v) = as_int(other) else {
                let why = if predicate {
                    format!(
                        "Failed to parse either. First: Not a map: {}; Second: Not a number",
                        mc_nbt::snbt::to_snbt(other)
                    )
                } else {
                    "Not a number".to_string()
                };
                return Err(malformed(&why));
            };
            Bounds { min: Some(v), max: Some(v) }
        }
    };
    if let (Some(min), Some(max)) = (out.min, out.max) {
        if min > max {
            return Err(malformed(&format!("min {min} is greater than max {max}")));
        }
    }
    Ok(out)
}

/// `MinMaxBounds.Ints.CODEC`: an exact integer, or `{min?, max?}`. The failure is the
/// codec's raw DFU error (the `count~` scalar form's either, as in [`count_bounds`]):
/// every caller reaches it inside a `~` predicate, whose handler wraps it with
/// `arguments.item.predicate.malformed`.
fn bounds(tag: &Tag) -> Result<Bounds<i32>, String> {
    let field = |t: &Tag| -> Result<i32, String> {
        t.as_f64()
            .map(|v| v as i32)
            .ok_or_else(|| "Failed to parse either. First: Not a number; Second: Not a number".to_string())
    };
    let bounds = match tag {
        Tag::Compound(c) => Bounds {
            min: c.get("min").map(field).transpose()?,
            max: c.get("max").map(field).transpose()?,
        },
        other => {
            let v = other.as_f64().map(|v| v as i32).ok_or_else(|| {
                format!(
                    "Failed to parse either. First: Not a map: {}; Second: Not a number",
                    mc_nbt::snbt::to_snbt(other)
                )
            })?;
            Bounds { min: Some(v), max: Some(v) }
        }
    };
    if let (Some(min), Some(max)) = (bounds.min, bounds.max) {
        if min > max {
            return Err(format!("min {min} is greater than max {max}"));
        }
    }
    Ok(bounds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack { item: Item::from_name(name).expect("item"), count, patch: Default::default() }
    }

    #[test]
    fn the_token_extent_follows_the_open_brackets() {
        assert_eq!(token_extent(&["minecraft:stone", "run", "say"]), 1);
        assert_eq!(token_extent(&["minecraft:stone[a=1]", "run"]), 1);
        assert_eq!(token_extent(&["#", "x"]), 2);
        assert_eq!(token_extent(&["#"]), 1);
        assert_eq!(token_extent(&["#minecraft:logs", "run"]), 1);
        assert_eq!(token_extent(&["minecraft:stone[custom_name=\"a", "b\"]", "run"]), 2);
        assert_eq!(token_extent(&["*[x={a:[1,", "2]}]", "5"]), 2);
    }

    #[test]
    fn the_grammar_accepts_every_structural_form() {
        for src in [
            "minecraft:stone",
            "stone",
            "*",
            "#minecraft:logs",
            "*[]",
            "minecraft:stone[count=1]",
            "minecraft:stone[minecraft:max_stack_size]",
            "minecraft:stone[!minecraft:max_stack_size]",
            "minecraft:stone[count=1,minecraft:max_stack_size]",
            "minecraft:stone[count=1|count=2]",
        ] {
            assert!(parse(src).is_ok(), "{src}: {:?}", parse(src).err());
        }
    }

    #[test]
    fn the_grammar_rejects_what_vanilla_rejects() {
        for src in [
            "minecraft:nope",
            "#minecraft:not_a_tag",
            "minecraft:stone[",
            "minecraft:stone[count=1",
            "minecraft:stone[!!count=1]",
            "minecraft:stone[nope]",
            "minecraft:stone x",
        ] {
            assert!(parse(src).is_err(), "{src} should not parse");
        }
    }

    #[test]
    fn vanilla_error_text_and_cursor_for_the_malformed_predicate_forms() {
        let err = |src: &str| parse_at(src).unwrap_err();
        assert_eq!(
            err("stone[damage~5]"),
            (lang_msg("arguments.item.predicate.malformed", &["minecraft:damage", "Not a map: 5"]), 14)
        );
        assert_eq!(
            err("stone[count~a]"),
            (
                lang_msg(
                    "arguments.item.predicate.malformed",
                    &["minecraft:count", "Failed to parse either. First: Not a map: \"a\"; Second: Not a number"]
                ),
                13
            )
        );
        assert_eq!(
            err("stone[count=a]"),
            (lang_msg("arguments.item.component.malformed", &["minecraft:count", "Not a number"]), 13)
        );
        assert_eq!(err("stone[count~]"), ("Expected a valid unquoted string".to_string(), 12));
        assert_eq!(
            err("stone[fireworks~{flight_duration:\"x\"}]"),
            (
                lang_msg(
                    "arguments.item.predicate.malformed",
                    &["minecraft:fireworks", "Failed to parse either. First: Not a map: \"x\"; Second: Not a number"]
                ),
                37
            )
        );
        assert_eq!(err("stone[damage=1 count=2]"), ("Expected literal |".to_string(), 15));
        assert_eq!(err("stone[damage=1)]"), ("Expected literal |".to_string(), 14));
        assert_eq!(
            err("stone[ x"),
            (lang_msg("arguments.item.component.unknown", &["minecraft:x"]), 8)
        );
        assert_eq!(
            err("# x"),
            (lang_msg("arguments.item.tag.unknown", &["minecraft:x"]), 3)
        );
        assert_eq!(err("stone[ ]x"), (lang_msg("command.expected.separator", &[]), 8));
        assert_eq!(err("*x"), (lang_msg("command.expected.separator", &[]), 1));
        assert!(parse("stone[ damage = 5 , count = 1 ]").is_ok());
        assert!(parse("# minecraft:logs").is_ok());
    }

    #[test]
    fn a_bare_count_always_holds_and_counts_bound_the_stack() {
        let p = parse("*[count={min:3}]").expect("parse");
        assert!(p.test(&stack("minecraft:stone", 3)));
        assert!(!p.test(&stack("minecraft:stone", 2)));
        assert!(parse("*[count]").unwrap().test(&stack("minecraft:stone", 1)));
    }

    #[test]
    fn negation_and_alternatives_compose_with_and() {
        let stone = stack("minecraft:stone", 1);
        // `|` and `!` join tests inside brackets; the type at the top level is a single item.
        assert!(parse("minecraft:stone|minecraft:dirt").is_err());
        assert!(parse("minecraft:stone[!count=1]").is_ok());
        assert!(parse("*[count=1|count=2]").unwrap().test(&stone));
        assert!(!parse("*[count=3|count=2]").unwrap().test(&stone));
        assert!(!parse("*[!minecraft:max_stack_size]").unwrap().test(&stone));
        assert!(parse("*[minecraft:max_stack_size,!count=2]").unwrap().test(&stone));
        assert!(!parse("*[minecraft:max_stack_size,count=2]").unwrap().test(&stone));
    }

    #[test]
    fn tags_match_by_registry_membership() {
        assert!(parse("#minecraft:logs").unwrap().test(&stack("minecraft:oak_log", 1)));
        assert!(!parse("#minecraft:logs").unwrap().test(&stack("minecraft:stone", 1)));
    }

    #[test]
    fn attribute_modifiers_predicate_accepts_saddle_slot_group() {
        let p = parse("*[attribute_modifiers~{modifiers:{contains:[{slot:\"saddle\"}]}}]").expect("parse saddle slot");
        let mut s = stack("minecraft:saddle", 1);
        s.patch.set_named(
            "minecraft:attribute_modifiers",
            DataComponent::AttributeModifiers(vec![AttributeModifierEntry {
                attribute: 0,
                modifier_id: "minecraft:test".parse().unwrap(),
                amount: 1.0,
                operation: 0,
                slot: EquipmentSlotGroup::Saddle,
                display: mc_protocol::item::AttributeDisplay::Default,
            }]),
        );
        assert!(p.test(&s));
    }

    #[test]
    fn written_book_predicate_accepts_styled_page_components() {
        let p = parse("*[written_book_content~{pages:{contains:[{text:\"hi\",bold:1b}]}}]")
            .expect("parse styled page component");
        let mut s = stack("minecraft:written_book", 1);
        let page = Text::literal("hi").bold();
        s.patch.set_named(
            "minecraft:written_book_content",
            DataComponent::WrittenBookContent(mc_protocol::item::WrittenBookContent {
                title: mc_protocol::item::Filterable::raw("Book".to_string()),
                author: "Alice".to_string(),
                generation: 0,
                pages: vec![mc_protocol::item::Filterable::raw(page)],
                resolved: false,
            }),
        );
        assert!(p.test(&s));
    }
}
