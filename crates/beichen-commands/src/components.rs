//! Item component SNBT parsing, `/give` prototype defaults, text component resolution, and gamemode helpers.

use crate::ast::*;
use crate::host::CommandHost;
use crate::teleport::resolve_entities;
use crate::{CommandCtx, item_cmds, lang_msg, player_cmds, response, selectors};

/// Resolve a `minecraft:entity` players-only argument: `@s` is the executing
/// entity; anything else is a player name (`Server.find_player`). Console/
/// RCON sources have no self (`EntitySelector` `@s` errors there).
pub(crate) fn player_arg(ctx: &CommandCtx, name: &str) -> Option<i32> {
    if name == "@s" {
        ctx.player
    } else {
        ctx.server.find_player(name)
    }
}

pub(crate) fn give_impl(ctx: &mut CommandCtx, count: i32) -> Result<(), String> {
    let pname = ctx.parsed.args[0].clone();
    let item_name = ctx.parsed.args[1].clone();
    // `EntityArgument.players()` (`EntityArgument`): matches that are players only,
    // `NO_PLAYERS_FOUND` when none.
    let targets: Vec<i32> = resolve_entities(ctx, &pname)?.into_iter().filter(|id| ctx.server.players().players.contains_key(id)).collect();
    if targets.is_empty() {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    }
    // `minecraft:item[component=snbt, …]` — vanilla `item_stack` syntax.
    // Component parsing covers the components `/give` types
    // (`potion_contents`, `food`, `use_cooldown`, `attribute_modifiers`,
    // `custom_name`/`item_name`, `lore`, `dyed_color`, `enchantments`/
    // `stored_enchantments`, `fireworks`, `firework_explosion`, `trim`,
    // `written_book_content`, `writable_book_content`, ints/floats/units,
    // NBT-wire `custom_data`); anything else is a command error, never raw
    // NBT on the wire.
    let (name, mut patch) = match item_name.find('[') {
        Some(i) if item_name.ends_with(']') => {
            let patch = parse_component_patch(&item_name[i + 1..item_name.len() - 1])
                .map_err(|e| format!("bad components: {e}"))?;
            (item_name[..i].to_string(), patch)
        }
        _ => (item_name, Default::default()),
    };
    // Vanilla applies each parsed component with `ItemStack.set`, so the patch
    // is the DIFFERENCE from the item prototype (see `apply_prototype_defaults`).
    let full = normalize_component_name(&name);
    // `ItemParser.readItem` (`ItemParser`): the unknown-item error resets the cursor to the id's start, so the
    // context ends at the id and the rest of the line follows it.
    if mc_data::item::Item::from_name(&full).is_none() {
        return Err(parse_error(ctx, ctx.arg_start(1), "argument.item.id.invalid", &[&full]));
    }
    if let Some(item) = mc_data::item::Item::from_name(&full) {
        apply_prototype_defaults(item, &mut patch);
    }
    let mut response = response::ResponseTracker::new();
    let mut prototype = None;
    for &target in &targets {
        // `GiveCommand.giveItem` (`GiveCommand`): the too-many check runs before
        // any player gets items; `give_item_stack` raises it on the first call.
        prototype = Some(ctx.server.give_item_stack(target, &name, count, patch.clone()).map_err(|e| e.to_string())?);
        // `tracker.track(player)` (`GiveCommand`).
        response.track(target, 1);
    }
    let Some(prototype) = prototype else {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    };
    // `RESPONSE_GIVE` (`GiveCommand`) through `sendFeedback`: single names the
    // recipient, multiple counts them; both name the prototype's display name.
    let server = &*ctx.server;
    let item = item_cmds::item_display_name(&prototype);
    let message = response.dispatch(
        response::ElementType::NonZero,
        |e, _| {
            mc_protocol::text::Text::translatable_with(
                "commands.give.success.single",
                vec![
                    mc_protocol::text::Text::literal(count.to_string()),
                    item.clone(),
                    entity_display_name(server, *e),
                ],
            )
        },
        |n, _| {
            mc_protocol::text::Text::translatable_with(
                "commands.give.success.multiple",
                vec![
                    mc_protocol::text::Text::literal(count.to_string()),
                    item.clone(),
                    mc_protocol::text::Text::literal(n.to_string()),
                ],
            )
        },
    );
    // `return tracker.sendFeedback(...)` (GiveCommand): one per recipient.
    ctx.result = Some((true, response.total_value()));
    player_cmds::send_success(ctx, message);
    Ok(())
}

/// Prototype default components for one item, decoded from
/// `ItemRecord.components_snbt` (the persistent `DataComponentPatch` SNBT that
/// mc-data extracted from vanilla's `RegistryComponentsReport`).
struct PrototypeDefaults {
    /// Component ids the prototype declares (decoded or not).
    present: Vec<i32>,
    /// Defaults that decode through [`tag_to_component`], i.e. the ones that
    /// can be compared against a `/give` value. A default we cannot decode is
    /// simply never equal to anything (safe: the entry is kept).
    values: Vec<(i32, mc_protocol::item::DataComponent)>,
}

impl PrototypeDefaults {
    fn has(&self, id: i32) -> bool {
        self.present.contains(&id)
    }
    fn value(&self, id: i32) -> Option<&mc_protocol::item::DataComponent> {
        self.values.iter().find(|(i, _)| *i == id).map(|(_, v)| v)
    }
}

/// Decode one item's prototype defaults from its `components_snbt`.
fn decode_prototype_defaults(item: mc_data::item::Item) -> PrototypeDefaults {
    let mut defaults = PrototypeDefaults { present: Vec::new(), values: Vec::new() };
    let Some(snbt) = item.components_snbt() else {
        return defaults;
    };
    let Ok(tag) = mc_nbt::snbt::parse(snbt) else {
        return defaults;
    };
    let Some(compound) = tag.as_compound() else {
        return defaults;
    };
    for (name, value) in compound.iter() {
        let Some(id) = mc_protocol::item::component_id(name) else {
            continue;
        };
        defaults.present.push(id);
        if let Ok(decoded) = tag_to_component(name, value) {
            defaults.values.push((id, decoded));
        }
    }
    defaults
}

/// Per-item default cache: one `LazyLock` cell per item id, so the SNBT decode
/// runs once for each item `/give` actually touches and the hot path is a
/// lock-free array index. (Cells are lazily initialized from a runtime item id,
/// so each carries its own initializer.)
type PrototypeInit = Box<dyn Fn() -> PrototypeDefaults + Send + Sync>;

static PROTOTYPE_DEFAULTS: std::sync::LazyLock<
    Vec<std::sync::LazyLock<PrototypeDefaults, PrototypeInit>>,
> = std::sync::LazyLock::new(|| {
    (0..mc_data::item::Item::count())
        .map(|id| {
            let item = mc_data::item::Item(id as u16);
            std::sync::LazyLock::new(Box::new(move || decode_prototype_defaults(item)) as PrototypeInit)
        })
        .collect()
});

fn prototype_defaults(item: mc_data::item::Item) -> &'static PrototypeDefaults {
    &PROTOTYPE_DEFAULTS[item.0 as usize]
}

/// `PatchedDataComponentMap.set`/`remove` defaults pruning.
pub(crate) fn apply_prototype_defaults(
    item: mc_data::item::Item,
    patch: &mut mc_protocol::item::DataComponentPatch,
) {
    let defaults = prototype_defaults(item);
    patch.added_mut().retain(|(id, value)| defaults.value(*id) != Some(value));
    patch.removed_mut().retain(|id| defaults.has(*id));
}

/// Parse `k=v[,k=v]*` into a `DataComponentPatch` (`k` = component name or
/// `!k` removal; `v` = SNBT). Vanilla's `item_stack` argument spells removals
/// as a bare `!component` with no `=value`
/// (`ComponentPredicateParser`/`DataComponentPatch.REMOVED_PREFIX`), so the
/// removal form is matched before the `=` split.
pub(crate) fn parse_component_patch(src: &str) -> Result<mc_protocol::item::DataComponentPatch, String> {
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    if src.trim().is_empty() {
        return Ok(patch);
    }
    // Split top-level commas while respecting nested `{}` / `[]` and quoted SNBT strings.
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut parts = Vec::new();
    let mut cur = String::new();
    for ch in src.chars() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            cur.push(ch);
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    parts.push(cur);
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            return Err("expected component".to_string());
        }
        if let Some(key) = part.strip_prefix('!') {
            let name = normalize_component_name(key.trim());
            if !patch.remove_named(&name) {
                return Err(format!("unknown component {name}"));
            }
            continue;
        }
        let (key, val) = part
            .split_once('=')
            .ok_or_else(|| format!("component '{part}' needs =value"))?;
        let name = normalize_component_name(key.trim());
        let tag = mc_nbt::snbt::parse(val.trim()).map_err(|e| e.to_string())?;
        let comp = tag_to_component(&name, &tag)?;
        if !patch.set_named(&name, comp) {
            return Err(format!("unknown component {name}"));
        }
    }
    Ok(patch)
}

/// `minecraft:`-qualify a component name from the command text.
pub(crate) fn normalize_component_name(name: &str) -> String {
    if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") }
}

/// SNBT tag → wire `DataComponent` for the components `/give` supports.
/// Only components whose vanilla NETWORK codec is NBT may fall back to
/// `Nbt`: `custom_data` and `bucket_entity_data` (`CustomData.STREAM_CODEC`
/// = `ByteBufCodecs.COMPOUND_TAG`, DataComponents). `entity_data`
/// and `block_entity_data` are NOT NBT on the wire (`TypedEntityData`
/// compound: plain `registry()` type id + `COMPOUND_TAG` type tag) — they
/// need typed arms below and are rejected until those exist. Every other
/// untyped component name is rejected with a clear error: emitting
/// `DataComponent::Nbt` for a component with a structured network codec
/// sends a malformed item packet the client drops. (The `enchantments` /
/// `potion_contents` arms belong to items C1/C2 — leave them untouched.)
/// The SNBT → wire-component path, for callers outside the command layer
/// (the advancement icon's `components` JSON reaches the wire through it).
pub fn tag_to_component_public(
    name: &str,
    tag: &mc_nbt::Tag,
) -> Result<mc_protocol::item::DataComponent, String> {
    tag_to_component(name, tag)
}

/// The DFU failure of an integer component codec (`ExtraCodecs` ranges in
/// `DataComponents`) the shared decoder already rejected, worded as vanilla's
/// codec words it: a non-number is "Not a number", a negative of a non-negative
/// codec "Value must be non-negative: …", an out-of-range value the range error.
fn int_component_error(name: &str, tag: &mc_nbt::Tag, lo: i32, hi: i32, non_negative: bool) -> String {
    let Some(v) = tag.as_f64() else {
        return "Not a number".to_string();
    };
    let shown = mc_nbt::snbt::to_snbt(tag);
    if non_negative && v < 0.0 {
        return format!("Value must be non-negative: {shown}");
    }
    if v < lo as f64 || v > hi as f64 {
        return format!("Value must be within range [{lo};{hi}]: {shown}");
    }
    format!("component {name} is malformed or not supported")
}

pub(crate) fn tag_to_component(
    name: &str,
    tag: &mc_nbt::Tag,
) -> Result<mc_protocol::item::DataComponent, String> {
    use mc_protocol::item::DataComponent as C;
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    // One decoder for persistent components (`item_components`): every component whose persistent NBT is
    // also its `/give` SNBT shape decodes here, so `/give`, the advancement icon and the item savers agree.
    if let Some(comp) = beichen_world::item_components::component_from_nbt(short, tag) {
        return Ok(comp);
    }
    Ok(match short {
        // `ItemEnchantments.CODEC` = `unboundedMap(Enchantment.CODEC, intRange(1, 255))`
        // (`ItemEnchantments`). The shared decoder above takes every valid map; this arm
        // only runs for one it rejected, and reports why the way vanilla's codec does: the loot-style
        // `{levels:{…}}` wrapper, an unknown id, or a level outside 1..255. Without it the reply was a
        // bare "malformed or not supported".
        "damage" | "repair_cost" => return Err(int_component_error(name, tag, 0, i32::MAX, true)),
        "max_damage" => return Err(int_component_error(name, tag, 1, i32::MAX, false)),
        "max_stack_size" => return Err(int_component_error(name, tag, 1, 99, false)),
        "ominous_bottle_amplifier" => return Err(int_component_error(name, tag, 0, 4, false)),
        "rarity" => {
            return Err(match tag.as_str() {
                Some(s) => format!("Unknown element name: {s}"),
                None => format!("component {name} is malformed or not supported"),
            });
        }
        "enchantments" | "stored_enchantments" => {
            let c = tag
                .as_compound()
                .ok_or_else(|| format!("Not a map: {}", mc_nbt::snbt::to_snbt(tag)))?;
            if c.get("levels").is_some() {
                return Err("Not a number; Failed to get element minecraft:levels".to_string());
            }
            let mut list = Vec::with_capacity(c.len());
            for (k, v) in c.iter() {
                let full = if k.contains(':') { k.to_string() } else { format!("minecraft:{k}") };
                let Some(id) = mc_rules::enchant::active_registry().id_of(&full) else {
                    return Err(format!("unknown enchantment {k}"));
                };
                let lvl = v.as_f64().ok_or_else(|| format!("bad level for {k}"))?;
                if !(1.0..=255.0).contains(&lvl) {
                    return Err(format!("level {lvl} for {k} is outside 1..255"));
                }
                list.push((id, lvl as i32));
            }
            C::Enchantments(list)
        }
        "potion_contents" => {
            let c = tag
                .as_compound()
                .ok_or("potion_contents must be a compound")?;
            let potion = c
                .get("potion")
                .and_then(|t| t.as_str())
                .map(|n| {
                    if n.contains(':') { n.to_string() } else { format!("minecraft:{n}") }
                })
                // `Potion.STREAM_CODEC` = holderRegistry = plain entry id
                // (`ByteBufCodecs`), NO +1.
                .and_then(|n| mc_data::registry::protocol_id("minecraft:potion", &n));
            let custom_color = c
                .get("custom_color")
                .and_then(|t| t.as_f64())
                .map(|v| v as i32);
            let custom_name = c.get("custom_name").and_then(|t| t.as_str()).map(|s| s.to_string());
            let mut custom_effects = Vec::new();
            if let Some(list) = c.get("custom_effects").and_then(|t| t.as_list()) {
                for e in list.iter() {
                    if let Some(inst) = snbt_effect_instance(e) {
                        custom_effects.push(inst);
                    }
                }
            }
            C::PotionContents(mc_protocol::item::PotionContents {
                potion,
                custom_color,
                custom_effects,
                custom_name,
            })
        }
        "food" => {
            let c = tag.as_compound().ok_or("food must be a compound")?;
            C::Food {
                nutrition: c.get("nutrition").and_then(|t| t.as_f64()).unwrap_or(0.0) as i32,
                saturation: c.get("saturation").and_then(|t| t.as_f64()).unwrap_or(0.0) as f32,
                can_always_eat: matches!(c.get("can_always_eat"), Some(mc_nbt::Tag::Byte(b)) if *b != 0)
                    || c.get("can_always_eat").and_then(|t| t.as_str()) == Some("true"),
            }
        }
        "use_cooldown" => {
            let c = tag.as_compound().ok_or("use_cooldown must be a compound")?;
            C::UseCooldown {
                seconds: c.get("seconds").and_then(|t| t.as_f64()).unwrap_or(0.0) as f32,
                cooldown_group: c
                    .get("cooldown_group")
                    .and_then(|t| t.as_str())
                    .and_then(|s| s.parse().ok()),
            }
        }
        "attribute_modifiers" => snbt_attribute_modifiers(tag)?,
        "bucket_entity_data" => C::Nbt(tag.clone()),
        // `BundleContents.CODEC`: an ordered list of item stacks (`{id, count}`).
        "bundle_contents" => {
            let list = tag.as_list().ok_or("bundle_contents must be a list")?;
            if list.len() > 256 {
                return Err(format!("bundle has {} items, maximum is 256", list.len()));
            }
            let mut items = Vec::with_capacity(list.len());
            for e in list.iter() {
                let c = e.as_compound().ok_or("bundle_contents entries must be compounds")?;
                items.push(snbt_stack_template(c)?);
            }
            C::ItemStackTemplates(items)
        }
        // `ItemContainerContents.CODEC` (`ItemContainerContents`):
        // `sizeLimitedListOf(256)` of `{slot:<byte>, item:<ItemStack>}` —
        // `fromSlots` builds a dense `Option` list up to the max slot index.
        "container" => {
            let list = tag.as_list().ok_or("container must be a list")?;
            if list.len() > 256 {
                return Err(format!("container has {} entries, maximum is 256", list.len()));
            }
            let mut max_slot = -1i32;
            let mut entries: Vec<(usize, mc_protocol::item::ItemStackTemplate)> = Vec::new();
            for e in list.iter() {
                let c = e.as_compound().ok_or("container entries must be compounds")?;
                let slot = c
                    .get("slot")
                    .and_then(|t| t.as_f64())
                    .ok_or("container entry needs slot")? as i32;
                if !(0..256).contains(&slot) {
                    return Err(format!("container slot {slot} out of range"));
                }
                let item = snbt_stack_template(
                    c.get_compound("item").ok_or("container entry needs item")?,
                )?;
                max_slot = max_slot.max(slot);
                entries.push((slot as usize, item));
            }
            let mut slots: Vec<Option<mc_protocol::item::ItemStackTemplate>> =
                vec![None; (max_slot + 1).max(0) as usize];
            for (slot, item) in entries {
                if slot < slots.len() {
                    slots[slot] = Some(item);
                }
            }
            C::ContainerContents(slots)
        }
        // `DataComponents.RECIPES` (`DataComponents`):
        // `Recipe.KEY_CODEC.listOf()` — a list of recipe keys. Persistent only
        // (no `networkSynchronized`), so this arm exists for the server-side
        // reads (`KnowledgeBookItem.use`, `KnowledgeBookItem`); the
        // wire never carries it (`DataComponent::is_network_synced` false).
        "recipes" => {
            let list = tag.as_list().ok_or("recipes must be a list")?;
            let mut ids = Vec::with_capacity(list.len());
            for e in list.iter() {
                let s = e.as_str().ok_or("recipes entries must be strings")?;
                ids.push(if s.contains(':') {
                    s.to_string()
                } else {
                    format!("minecraft:{s}")
                });
            }
            C::Recipes(ids)
        }
        _ => return Err(format!("component {name} is malformed or not supported")),
    })
}

/// `ItemStack.CODEC` SNBT (`{id, count?, components?}`) → `ItemStackTemplate`
/// (the container-entry payload).
pub(crate) fn snbt_stack_template(c: &mc_nbt::Compound) -> Result<mc_protocol::item::ItemStackTemplate, String> {
    let id = c.get_str("id").ok_or("item needs id")?;
    let full = normalize_component_name(id);
    let item = mc_data::item::Item::from_name(&full).ok_or_else(|| format!("unknown item {full}"))?;
    let count = c.get("count").and_then(|t| t.as_f64()).unwrap_or(1.0) as i32;
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    if let Some(comps) = c.get_compound("components") {
        for (name, tag) in comps.iter() {
            if let Some(key) = name.strip_prefix('!') {
                let n = normalize_component_name(key.trim());
                if !patch.remove_named(&n) {
                    return Err(format!("unknown component {n}"));
                }
                continue;
            }
            let n = normalize_component_name(name);
            let dc = tag_to_component(&n, tag)?;
            if !patch.set_named(&n, dc) {
                return Err(format!("unknown component {n}"));
            }
        }
    }
    apply_prototype_defaults(item, &mut patch);
    Ok(mc_protocol::item::ItemStackTemplate {
        item: item.0 as i32,
        count,
        patch,
    })
}

/// SNBT `[{type, id, amount, operation, slot, display?}]` → wire
/// `AttributeModifiers` (`ItemAttributeModifiers.Entry.STREAM_CODEC`:
/// `Attribute.STREAM_CODEC` = holderRegistry → plain entry id, then the
/// `AttributeModifier` id as an Identifier, f64 amount, operation idMapper
/// VarInt, `EquipmentSlotGroup` idMapper VarInt, display dispatch).
fn snbt_attribute_modifiers(tag: &mc_nbt::Tag) -> Result<mc_protocol::item::DataComponent, String> {
    use mc_protocol::item::{AttributeDisplay, AttributeModifierEntry, DataComponent as C};
    let list = tag.as_list().ok_or("attribute_modifiers must be a list")?;
    let mut out = Vec::with_capacity(list.len().min(256));
    for e in list.iter() {
        let c = e.as_compound().ok_or("attribute_modifiers entries must be compounds")?;
        let ty = c.get("type").and_then(|t| t.as_str()).ok_or("attribute entry needs type")?;
        let ty = if ty.contains(':') { ty.to_string() } else { format!("minecraft:{ty}") };
        let attribute = mc_data::registry::protocol_id("minecraft:attribute", &ty)
            .ok_or_else(|| format!("unknown attribute {ty}"))?;
        let mod_id = c.get("id").and_then(|t| t.as_str()).ok_or("attribute entry needs id")?;
        let modifier_id: mc_protocol::Identifier = mod_id
            .parse()
            .map_err(|_| format!("bad attribute modifier id {mod_id}"))?;
        let amount = c.get("amount").and_then(|t| t.as_f64()).unwrap_or(0.0);
        let op_name = c.get("operation").and_then(|t| t.as_str()).unwrap_or("add_value");
        let operation = mc_rules::attributes::ModifierOp::from_name(op_name)
            .map(|op| match op {
                mc_rules::attributes::ModifierOp::AddValue => 0,
                mc_rules::attributes::ModifierOp::AddMultipliedBase => 1,
                mc_rules::attributes::ModifierOp::AddMultipliedTotal => 2,
            })
            .ok_or_else(|| format!("bad attribute operation {op_name}"))?;
        let slot_name = c.get("slot").and_then(|t| t.as_str()).unwrap_or("any");
        let slot = mc_protocol::item::EquipmentSlotGroup::from_name(slot_name)
            .ok_or_else(|| format!("bad attribute slot {slot_name}"))?;
        // `Display.CODEC` is type-dispatched: `{type:"hidden"}` /
        // `{type:"override", value:<component>}`; absent = default. A bare
        // `"hidden"`/`"default"` string is also accepted.
        let display = match c.get("display") {
            None => AttributeDisplay::Default,
            Some(mc_nbt::Tag::String(s)) if s == "hidden" => AttributeDisplay::Hidden,
            Some(mc_nbt::Tag::String(s)) if s == "default" => AttributeDisplay::Default,
            Some(d) => {
                let dc = d.as_compound();
                let dtype = dc.and_then(|c| c.get("type")).and_then(|t| t.as_str()).unwrap_or("");
                match dtype {
                    "hidden" => AttributeDisplay::Hidden,
                    "default" => AttributeDisplay::Default,
                    _ => {
                        let txt = dc
                            .and_then(|c| c.get("value"))
                            .map(|v| match v {
                                mc_nbt::Tag::String(s) => mc_protocol::Text::literal(s.clone()),
                                _ => mc_protocol::Text::literal(mc_nbt::snbt::to_snbt(v)),
                            })
                            .unwrap_or_else(|| mc_protocol::Text::literal(mc_nbt::snbt::to_snbt(d)));
                        AttributeDisplay::Override(Box::new(txt))
                    }
                }
            }
        };
        out.push(AttributeModifierEntry { attribute, modifier_id, amount, operation, slot, display });
    }
    Ok(C::AttributeModifiers(out))
}

/// SNBT `{id, amplifier, duration, ambient, show_particles, show_icon}` →
/// wire `MobEffectInstance` (`effect` = plain `minecraft:mob_effect` entry
/// id — `MobEffect.STREAM_CODEC` = holderRegistry, NO +1).
fn snbt_effect_instance(tag: &mc_nbt::Tag) -> Option<mc_protocol::item::MobEffectInstance> {
    let c = tag.as_compound()?;
    let name = c.get("id").and_then(|t| t.as_str())?;
    let name = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
    let id = mc_data::registry::protocol_id("minecraft:mob_effect", &name)?;
    Some(mc_protocol::item::MobEffectInstance {
        effect: id,
        amplifier: c.get("amplifier").and_then(|t| t.as_f64()).unwrap_or(0.0) as i32,
        duration: c.get("duration").and_then(|t| t.as_f64()).unwrap_or(-1.0) as i32,
        ambient: matches!(c.get("ambient"), Some(mc_nbt::Tag::Byte(b)) if *b != 0),
        show_particles: matches!(c.get("show_particles"), Some(mc_nbt::Tag::Byte(b)) if *b != 0)
            || c.get("show_particles").is_none(),
        show_icon: matches!(c.get("show_icon"), Some(mc_nbt::Tag::Byte(b)) if *b != 0)
            || c.get("show_icon").is_none(),
        hidden_effect: None,
    })
}

/// SNBT text component → wire `Text` (the `ComponentSerialization` NBT shape:
/// a bare string for plain literals, a compound otherwise).
pub(crate) fn snbt_component(tag: &mc_nbt::Tag) -> Result<mc_protocol::Text, String> {
    // `ComponentSerialization.CODEC`'s `DataResult` error is the `argument.component.invalid`
    // argument verbatim (no prefix), so `/tellraw {"color":"nope"}` reads
    // `Invalid chat component: Invalid color name: nope` (`TextColor`).
    mc_protocol::Text::from_nbt(tag).map_err(|e| e.to_string())
}

/// `Entity.getEyeHeight()` (`EntityAnchorArgument`): a player's pose-aware eye height (1.62 standing, 1.27
/// sneaking, 0.4 swimming), a non-player's own (`Mob.eyeHeight`, else its type's `EntityType.eyeHeight`). `None`
/// for an entity that is not loaded.
pub(crate) fn entity_eye_height(server: &dyn CommandHost, eid: i32) -> Option<f64> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(beichen_player::pose_eye_height(p.pose));
    }
    server.entity_of(eid).map(|e| server.entity_eye_height_non_player(e))
}

/// `Entity.getDisplayName` as `EntitySelector.joinNames` formats it
/// (`EntitySelector`): the player's username, a mob's custom
/// name or its type's translated name.
pub(crate) fn entity_display_name(server: &dyn CommandHost, eid: i32) -> mc_protocol::Text {
    use mc_protocol::text::Text;
    if let Some(p) = server.players().players.get(&eid) {
        return Text::literal(p.identity.name.clone());
    }
    match server.entity_of(eid) {
        Some(e) => e.custom_name.as_deref().cloned().unwrap_or_else(|| match &e.data {
            // `ItemEntity.getName` (`ItemEntity`): the custom name, else the stack's item name.
            beichen_player::entity::store::EntData::Item { stack, .. } => item_cmds::item_description_text(stack),
            _ => Text::translatable_with(format!("entity.{}", e.kind.type_name().replace(':', ".")), vec![]),
        }),
        None => Text::literal(""),
    }
}

/// `ComponentUtils.resolve` (`ComponentUtils`): the per-target
/// command-time resolution `ComponentArgument.getResolvedComponent` applies
/// (`ComponentArgument`). `SelectorContents` becomes the matched
/// entities' display names joined by the separator
/// (`SelectorContents`), `ScoreContents` the scoreboard value or an
/// empty component when unset (`ScoreContents`, `*` naming
/// `score_entity`), and translatable `with` args and hover texts recurse
/// (`TranslatableContents`, `ComponentUtils`).
/// `NbtContents` resolution needs the entity/block/storage NBT lookup the port
/// has no resolver for and stays verbatim (disclosed deviation).
pub(crate) fn resolve_component(
    server: &dyn CommandHost,
    source: selectors::SelectorSource,
    score_entity: Option<i32>,
    text: &mc_protocol::Text,
) -> Result<mc_protocol::Text, String> {
    resolve_component_at(server, source, score_entity, text, 0)
}

fn resolve_component_at(
    server: &dyn CommandHost,
    source: selectors::SelectorSource,
    score_entity: Option<i32>,
    text: &mc_protocol::Text,
    depth: u32,
) -> Result<mc_protocol::Text, String> {
    use mc_protocol::text::{HoverEvent, Style, Text, TextArg, TextContent};
    // `ResolutionContext.depthLimit` (100) with
    // `STOP_PROCESSING_AND_COPY_REMAINING`.
    if depth > 100 {
        return Ok(text.clone());
    }
    let resolve = |t: &Text| resolve_component_at(server, source, score_entity, t, depth + 1);
    let content = match &text.content {
        TextContent::Selector { selector, separator } => {
            // `ComponentUtils.formatList`: the display names joined by the
            // separator (`DEFAULT_SEPARATOR` = ", ").
            let sep = match separator {
                Some(s) => resolve(s)?,
                None => Text::literal(", "),
            };
            let mut names = Vec::new();
            if let Ok(sel) = selectors::EntitySelector::parse(selector) {
                for m in sel.resolve_from(server, &source)? {
                    names.push(entity_display_name(server, m.id));
                }
            }
            let mut out = Text::literal("");
            for (i, name) in names.into_iter().enumerate() {
                if i > 0 {
                    out = out.then(sep.clone());
                }
                out = out.then(name);
            }
            return finish(out, text, &resolve);
        }
        TextContent::Score { name, objective, .. } => {
            // `ScoreContents.findTargetName`/`getScore`
            // (`ScoreContents`): `*` is the entity override, a
            // selector its single match, anything else the literal holder.
            let holder = if name == "*" {
                score_entity.map(|eid| score_holder_key(server, eid))
            } else if name.starts_with('@') {
                match selectors::EntitySelector::parse(name) {
                    Ok(sel) => {
                        let m = sel.resolve_from(server, &source)?;
                        match m.len() {
                            0 => Some(name.clone()),
                            1 => Some(score_holder_key(server, m[0].id)),
                            _ => return Err(lang_msg("argument.entity.toomany", &[])),
                        }
                    }
                    Err(_) => Some(name.clone()),
                }
            } else {
                Some(name.clone())
            };
            match holder.and_then(|h| server.players().scoreboard.score(&h, objective)).map(|s| s.value) {
                Some(v) => Text::literal(v.to_string()),
                None => Text::literal(""),
            }
        }
        TextContent::Translatable { key, fallback, args } => Text {
            content: TextContent::Translatable {
                key: key.clone(),
                fallback: fallback.clone(),
                args: args
                    .iter()
                    .map(|a| match a {
                        TextArg::Primitive(t) => Ok(TextArg::Primitive(t.clone())),
                        TextArg::Component(c) => Ok(TextArg::Component(Box::new(resolve(c)?))),
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            },
            style: Style::default(),
            extra: Vec::new(),
        },
        other => Text { content: other.clone(), style: Style::default(), extra: Vec::new() },
    };
    let mut out = content;
    for sibling in &text.extra {
        out.extra.push(resolve(sibling)?);
    }
    out.style = text.style.clone();
    if let Some(HoverEvent::ShowText(t)) = &text.style.hover_event {
        out.style.hover_event = Some(HoverEvent::ShowText(Box::new(resolve(t)?)));
    }
    Ok(out)
}

/// The resolved-node tail of [`resolve_component_at`]: siblings appended,
/// style carried over with its hover text resolved (`ComponentUtils`).
fn finish(
    mut out: mc_protocol::Text,
    orig: &mc_protocol::Text,
    resolve: &impl Fn(&mc_protocol::Text) -> Result<mc_protocol::Text, String>,
) -> Result<mc_protocol::Text, String> {
    use mc_protocol::text::HoverEvent;
    for sibling in &orig.extra {
        out.extra.push(resolve(sibling)?);
    }
    out.style = orig.style.clone();
    if let Some(HoverEvent::ShowText(t)) = &orig.style.hover_event {
        out.style.hover_event = Some(HoverEvent::ShowText(Box::new(resolve(t)?)));
    }
    Ok(out)
}

/// The scoreboard key an entity's scores are stored under
/// (`Entity.getScoreboardName`): the player's name, otherwise its UUID.
pub(crate) fn score_holder_key(server: &dyn CommandHost, eid: i32) -> String {
    if let Some(p) = server.players().players.get(&eid) {
        return p.identity.name.clone();
    }
    server.entity_of(eid).map(|e| e.uuid.to_string()).unwrap_or_default()
}

/// `GameType.byName`: the four serialized names, case-sensitive.
pub fn parse_gamemode(s: &str) -> Option<i32> {
    // `GameType.CODEC` (`GameType`): `StringRepresentable.fromEnum`, an exact match on the four names.
    match s {
        "survival" => Some(beichen_player::GAMEMODE_SURVIVAL),
        "creative" => Some(beichen_player::GAMEMODE_CREATIVE),
        "adventure" => Some(beichen_player::GAMEMODE_ADVENTURE),
        "spectator" => Some(beichen_player::GAMEMODE_SPECTATOR),
        _ => None,
    }
}

/// `GameModeCommand.logGamemodeChange` (GameModeCommand): `gameMode.<name>`
/// as English, e.g. `Creative Mode`.
pub(crate) fn gamemode_text(mode: i32) -> String {
    let name = match mode {
        beichen_player::GAMEMODE_CREATIVE => "creative",
        beichen_player::GAMEMODE_ADVENTURE => "adventure",
        beichen_player::GAMEMODE_SPECTATOR => "spectator",
        _ => "survival",
    };
    lang_msg(&format!("gameMode.{name}"), &[])
}

/// `gameMode.<name>` key for a mode (`GameType.getName`, the key `logGamemodeChange` shows, GameModeCommand).
pub(crate) fn gamemode_key(mode: i32) -> &'static str {
    match mode {
        beichen_player::GAMEMODE_CREATIVE => "gameMode.creative",
        beichen_player::GAMEMODE_ADVENTURE => "gameMode.adventure",
        beichen_player::GAMEMODE_SPECTATOR => "gameMode.spectator",
        _ => "gameMode.survival",
    }
}

/// `GameModeCommand.setMode` (GameModeCommand) over `targets`. Each player goes through
/// `setGameMode` (GameModeCommand), which is `ServerPlayer.setGameMode`: a player already in
/// the mode is refused (`ServerPlayerGameMode.changeGameModeForPlayer`, ServerPlayerGameMode),
/// so only the players it changed are logged and counted. The command returns that count.
pub(crate) fn gamemode_set(ctx: &mut CommandCtx, targets: &[i32], mode: i32) {
    let mut count = 0;
    for &target in targets {
        if !ctx.server.players().players.get(&target).is_some_and(|p| p.gamemode != mode) {
            continue;
        }
        ctx.server.set_gamemode(target, mode);
        log_gamemode_change(ctx, target, mode);
        count += 1;
    }
    ctx.result = Some((true, count));
}

/// `GameModeCommand.logGamemodeChange` (GameModeCommand): when the source is the target, the
/// self line; otherwise the target gets `gameMode.changed` if the `send_command_feedback` rule is on, and
/// the source gets the other line naming the target. Both are `sendSuccess(…, true)`.
fn log_gamemode_change(ctx: &mut CommandCtx, target: i32, mode: i32) {
    let mode_text = mc_protocol::Text::translatable(gamemode_key(mode));
    if ctx.player == Some(target) {
        player_cmds::send_success(ctx, mc_protocol::Text::translatable_with("commands.gamemode.success.self", vec![mode_text]));
        return;
    }
    if beichen_world::gamerules::get_bool(&ctx.server.core().gamerules, "send_command_feedback") {
        player_cmds::send_system(ctx.server, target, mc_protocol::Text::translatable_with("gameMode.changed", vec![mode_text.clone()]));
    }
    let name = entity_display_name(ctx.server, target);
    player_cmds::send_success(ctx, mc_protocol::Text::translatable_with("commands.gamemode.success.other", vec![name, mode_text]));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn int_components_word_their_codec_errors() {
        let err = |name: &str, src: &str| tag_to_component(name, &mc_nbt::snbt::parse(src).unwrap()).unwrap_err();
        assert_eq!(err("minecraft:damage", "x"), "Not a number");
        assert_eq!(err("minecraft:damage", "-5"), "Value must be non-negative: -5");
        assert_eq!(err("minecraft:damage", "{durability:5}"), "Not a number");
        assert_eq!(err("minecraft:max_stack_size", "0"), "Value must be within range [1;99]: 0");
        assert_eq!(err("minecraft:max_stack_size", "100"), "Value must be within range [1;99]: 100");
        assert_eq!(err("minecraft:rarity", "nope"), "Unknown element name: nope");
        assert_eq!(err("minecraft:enchantments", "1"), "Not a map: 1");
    }
}
