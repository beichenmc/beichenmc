//! Advancement data model + JSON parser.
//!
//! Ports `net.minecraft.advancements.{Advancement, DisplayInfo, AdvancementRewards,
//! AdvancementRequirements, AdvancementType}` (26.2) and the `Criterion` codec
//! (`triggers/Criterion`). Field names match the vanilla codec keys
//! (`Advancement.CODEC`, `DisplayInfo.CODEC`, `AdvancementRewards.CODEC`).
//!
//! Parse strictness follows vanilla: an unknown trigger id, a criterion set that
//! the requirements do not reference exactly, or a text component other than a
//! translation key is a hard error (vanilla's codec refuses the file).

use std::collections::{BTreeMap, BTreeSet};

use mc_protocol::text::Text;
use serde_json::Value;

/// Vanilla `CriteriaTriggers` registry keys (`CriteriaTriggers`, 58 `register` calls).
pub const VANILLA_TRIGGERS: &[&str] = &[
    "impossible",
    "player_killed_entity",
    "entity_killed_player",
    "enter_block",
    "inventory_changed",
    "recipe_unlocked",
    "player_hurt_entity",
    "entity_hurt_player",
    "enchanted_item",
    "filled_bucket",
    "brewed_potion",
    "construct_beacon",
    "used_ender_eye",
    "summoned_entity",
    "bred_animals",
    "location",
    "slept_in_bed",
    "cured_zombie_villager",
    "villager_trade",
    "item_durability_changed",
    "levitation",
    "changed_dimension",
    "tick",
    "tame_animal",
    "placed_block",
    "consume_item",
    "effects_changed",
    "used_totem",
    "nether_travel",
    "fishing_rod_hooked",
    "channeled_lightning",
    "shot_crossbow",
    "spear_mobs",
    "killed_by_arrow",
    "hero_of_the_village",
    "voluntary_exile",
    "slide_down_block",
    "bee_nest_destroyed",
    "target_hit",
    "item_used_on_block",
    "default_block_use",
    "any_block_use",
    "player_generates_container_loot",
    "thrown_item_picked_up_by_entity",
    "thrown_item_picked_up_by_player",
    "player_interacted_with_entity",
    "player_sheared_equipment",
    "started_riding",
    "lightning_strike",
    "using_item",
    "fall_from_height",
    "ride_entity_in_lava",
    "kill_mob_near_sculk_catalyst",
    "allay_drop_item_on_block",
    "avoid_vibration",
    "recipe_crafted",
    "crafter_recipe_crafted",
    "fall_after_explosion",
];

/// Parse failure with the vanilla-style reason (`Codec` error text). Shared with `mc-loot`, whose
/// predicate parsers the criteria use.
pub use mc_loot::ParseError;

type P<T> = Result<T, ParseError>;

fn err<T>(m: impl Into<String>) -> P<T> {
    Err(ParseError(m.into()))
}

/// `Identifier` string with the vanilla default namespace (`story/root` → `minecraft:story/root`).
pub fn ident(s: &str) -> String {
    if s.contains(':') { s.to_owned() } else { format!("minecraft:{s}") }
}

/// `AdvancementType` (`AdvancementType`): the frame style. The ordinal is the wire id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AdvancementType {
    #[default]
    Task,
    Challenge,
    Goal,
}

impl AdvancementType {
    /// `AdvancementType.getChatColor` is client-side; the server only needs the
    /// wire ordinal (`DisplayInfo.serializeToNetwork` writes `type.ordinal()`-style enum).
    pub fn wire_id(self) -> i32 {
        match self {
            AdvancementType::Task => 0,
            AdvancementType::Challenge => 1,
            AdvancementType::Goal => 2,
        }
    }

    fn parse(s: &str) -> P<Self> {
        match s {
            "task" => Ok(AdvancementType::Task),
            "challenge" => Ok(AdvancementType::Challenge),
            "goal" => Ok(AdvancementType::Goal),
            other => err(format!("unknown advancement frame {other:?}")),
        }
    }
}

/// `ItemStackTemplate` as written in an advancement icon: `{"id", "count"?, "components"?}`.
/// `components` is kept as the raw JSON patch object (`DataComponentPatch` codec);
/// the server turns it into wire components.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemTemplate {
    /// Namespaced item id (`minecraft:crafting_table`).
    pub item: String,
    pub count: i32,
    pub components: Option<Value>,
}

/// `DisplayInfo` (`DisplayInfo`). `title`/`description` accept any vanilla JSON
/// text component (plain string, `{"text": …}`, `{"translate": …}`, styled
/// objects, or component lists). `x`/`y` are not in the JSON: the tree layout
/// computes them (`TreeNodePosition.finalizePosition`, see `tree.rs`).
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    pub title: Text,
    pub description: Text,
    pub icon: ItemTemplate,
    pub frame: AdvancementType,
    /// `ClientAsset.ResourceTexture` id (`minecraft:gui/advancements/backgrounds/stone`).
    pub background: Option<String>,
    pub show_toast: bool,
    pub announce_to_chat: bool,
    pub hidden: bool,
    pub x: f32,
    pub y: f32,
}

/// `AdvancementRewards` (`AdvancementRewards`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdvancementRewards {
    pub experience: i32,
    /// `ResourceKey<LootTable>` ids.
    pub loot: Vec<String>,
    /// `ResourceKey<Recipe>` ids.
    pub recipes: Vec<String>,
    /// `CacheableFunction` id.
    pub function: Option<String>,
}

/// `AdvancementRequirements` (`AdvancementRequirements`): an AND over sets, each set an OR
/// over criterion names. Vanilla's default (`allOf`) is one single-name set per criterion.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdvancementRequirements {
    pub groups: Vec<Vec<String>>,
}

impl AdvancementRequirements {
    /// `AdvancementRequirements.allOf` — every criterion required.
    pub fn all_of<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self { groups: names.into_iter().map(|n| vec![n.to_owned()]).collect() }
    }

    /// `test(Predicate)`: every set has a matching name. Empty requirements never pass.
    pub fn test(&self, mut pred: impl FnMut(&str) -> bool) -> bool {
        if self.groups.is_empty() {
            return false;
        }
        self.groups.iter().all(|set| set.iter().any(|n| pred(n)))
    }

    /// `count(Predicate)`: how many sets have a matching name.
    pub fn count(&self, mut pred: impl FnMut(&str) -> bool) -> usize {
        self.groups.iter().filter(|set| set.iter().any(|n| pred(n))).count()
    }

    /// `names()`: every criterion name the requirements reference.
    pub fn names(&self) -> BTreeSet<&str> {
        self.groups.iter().flatten().map(String::as_str).collect()
    }

    pub fn size(&self) -> usize {
        self.groups.len()
    }
}

/// `Criterion` (`triggers/Criterion`): the trigger id plus its trigger-specific
/// `conditions` object, kept as JSON until the trigger module decodes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Criterion {
    /// Namespaced trigger id (`minecraft:inventory_changed`).
    pub trigger: String,
    pub conditions: Option<Value>,
}

/// `Advancement` (`Advancement`).
#[derive(Debug, Clone, PartialEq)]
pub struct Advancement {
    /// `parent` (absent = a tree root).
    pub parent: Option<String>,
    pub display: Option<DisplayInfo>,
    pub rewards: AdvancementRewards,
    /// Criteria by name, sorted (the JSON object order is not preserved by serde_json).
    pub criteria: BTreeMap<String, Criterion>,
    pub requirements: AdvancementRequirements,
    pub sends_telemetry_event: bool,
}

impl Advancement {
    /// `Advancement.isRoot`.
    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }

    /// Parse one advancement file (`Advancement.CODEC` + `Advancement.validate`).
    pub fn from_json(v: &Value) -> P<Self> {
        let obj = v.as_object().ok_or_else(|| ParseError("advancement must be an object".into()))?;
        let parent = match obj.get("parent") {
            None => None,
            Some(p) => Some(ident(p.as_str().ok_or_else(|| ParseError("parent must be a string".into()))?)),
        };
        let display = match obj.get("display") {
            None => None,
            Some(d) => Some(parse_display(d)?),
        };
        let rewards = match obj.get("rewards") {
            None => AdvancementRewards::default(),
            Some(r) => parse_rewards(r)?,
        };
        let crit_obj = obj
            .get("criteria")
            .and_then(Value::as_object)
            .ok_or_else(|| ParseError("criteria must be an object".into()))?;
        if crit_obj.is_empty() {
            return err("Advancement criteria cannot be empty");
        }
        let mut criteria = BTreeMap::new();
        for (name, c) in crit_obj {
            criteria.insert(name.clone(), parse_criterion(name, c)?);
        }
        let requirements = match obj.get("requirements") {
            None => AdvancementRequirements::all_of(criteria.keys().map(String::as_str)),
            Some(r) => parse_requirements(r)?,
        };
        // `AdvancementRequirements.validate`: exactly the declared criteria are referenced.
        let referenced = requirements.names();
        let declared: BTreeSet<&str> = criteria.keys().map(String::as_str).collect();
        if declared != referenced {
            return err(format!(
                "Advancement completion requirements did not exactly match specified criteria. Missing: {:?}. Unknown: {:?}",
                declared.difference(&referenced).collect::<Vec<_>>(),
                referenced.difference(&declared).collect::<Vec<_>>(),
            ));
        }
        let sends_telemetry_event = match obj.get("sends_telemetry_event") {
            None => false,
            Some(b) => b.as_bool().ok_or_else(|| ParseError("sends_telemetry_event must be a bool".into()))?,
        };
        Ok(Advancement { parent, display, rewards, criteria, requirements, sends_telemetry_event })
    }
}

fn opt_bool(o: &serde_json::Map<String, Value>, k: &str, default: bool) -> P<bool> {
    match o.get(k) {
        None => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| ParseError(format!("{k} must be a bool"))),
    }
}

/// `ComponentSerialization` text component for advancement `title`/`description`.
fn parse_display_text(v: &Value, what: &str) -> P<Text> {
    let tag = mc_nbt::json_to_nbt(v);
    Text::from_nbt(&tag)
        .map_err(|e| ParseError(format!("{what}: invalid text component: {e}")))
}

fn parse_display(v: &Value) -> P<DisplayInfo> {
    let o = v.as_object().ok_or_else(|| ParseError("display must be an object".into()))?;
    let icon = parse_item_template(o.get("icon").ok_or_else(|| ParseError("display.icon missing".into()))?)?;
    let title = parse_display_text(o.get("title").ok_or_else(|| ParseError("display.title missing".into()))?, "title")?;
    let description = parse_display_text(
        o.get("description").ok_or_else(|| ParseError("display.description missing".into()))?,
        "description",
    )?;
    let background = match o.get("background") {
        None => None,
        Some(b) => Some(ident(b.as_str().ok_or_else(|| ParseError("background must be a string".into()))?)),
    };
    let frame = match o.get("frame") {
        None => AdvancementType::Task,
        Some(f) => AdvancementType::parse(f.as_str().ok_or_else(|| ParseError("frame must be a string".into()))?)?,
    };
    Ok(DisplayInfo {
        title,
        description,
        icon,
        frame,
        background,
        show_toast: opt_bool(o, "show_toast", true)?,
        announce_to_chat: opt_bool(o, "announce_to_chat", true)?,
        hidden: opt_bool(o, "hidden", false)?,
        x: 0.0,
        y: 0.0,
    })
}

fn parse_item_template(v: &Value) -> P<ItemTemplate> {
    let o = v.as_object().ok_or_else(|| ParseError("icon must be an object".into()))?;
    let item = ident(o.get("id").and_then(Value::as_str).ok_or_else(|| ParseError("icon.id missing".into()))?);
    let count = match o.get("count") {
        None => 1,
        Some(c) => c.as_i64().ok_or_else(|| ParseError("icon.count must be an int".into()))? as i32,
    };
    Ok(ItemTemplate { item, count, components: o.get("components").cloned() })
}

fn str_list(v: Option<&Value>, what: &str) -> P<Vec<String>> {
    match v {
        None => Ok(Vec::new()),
        Some(a) => a
            .as_array()
            .ok_or_else(|| ParseError(format!("{what} must be a list")))?
            .iter()
            .map(|s| {
                s.as_str()
                    .map(ident)
                    .ok_or_else(|| ParseError(format!("{what} entries must be strings")))
            })
            .collect(),
    }
}

fn parse_rewards(v: &Value) -> P<AdvancementRewards> {
    let o = v.as_object().ok_or_else(|| ParseError("rewards must be an object".into()))?;
    let experience = match o.get("experience") {
        None => 0,
        Some(e) => e.as_i64().ok_or_else(|| ParseError("experience must be an int".into()))? as i32,
    };
    let function = match o.get("function") {
        None => None,
        Some(f) => Some(ident(f.as_str().ok_or_else(|| ParseError("function must be a string".into()))?)),
    };
    Ok(AdvancementRewards {
        experience,
        loot: str_list(o.get("loot"), "loot")?,
        recipes: str_list(o.get("recipes"), "recipes")?,
        function,
    })
}

fn parse_criterion(name: &str, v: &Value) -> P<Criterion> {
    let o = v.as_object().ok_or_else(|| ParseError(format!("criterion {name} must be an object")))?;
    let trigger = ident(
        o.get("trigger")
            .and_then(Value::as_str)
            .ok_or_else(|| ParseError(format!("criterion {name}: trigger missing")))?,
    );
    let bare = trigger.strip_prefix("minecraft:").unwrap_or(&trigger);
    if !VANILLA_TRIGGERS.contains(&bare) {
        return err(format!("criterion {name}: unknown trigger {trigger}"));
    }
    Ok(Criterion { trigger, conditions: o.get("conditions").cloned() })
}

fn parse_requirements(v: &Value) -> P<AdvancementRequirements> {
    let sets = v.as_array().ok_or_else(|| ParseError("requirements must be a list".into()))?;
    let mut groups = Vec::with_capacity(sets.len());
    for set in sets {
        let names = set.as_array().ok_or_else(|| ParseError("requirement entries must be lists".into()))?;
        groups.push(
            names
                .iter()
                .map(|n| {
                    n.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| ParseError("requirement names must be strings".into()))
                })
                .collect::<P<Vec<_>>>()?,
        );
    }
    Ok(AdvancementRequirements { groups })
}
