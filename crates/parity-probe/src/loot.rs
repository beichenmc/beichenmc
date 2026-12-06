//! `parity-probe loot <resources> <cases.jsonl> <out.txt>` — the Rust side of the loot
//! differential harness (`tools/parity/java/dev/beichen/parity/VanillaLootOracle.java`).
//!
//! Each input line is one case: a `group` (`block`, `entity`, `chest`, `fishing`, `table`, `barter`,
//! `archaeology`, `gift`, `vault`, `spawner`), the
//! context spec (state/tool/victim/attacker/etc. — the same JSON the oracle reads) and the seeds
//! (`seed` = the loot-table seed, `world_seed` = the `RandomSequences` world seed, `level_seed` =
//! the level random). Our `mc-loot` evaluation runs on the same inputs through its public API, and
//! the probe prints `case N`, then `drop <canon>` / `fill <slot> <canon>` in the oracle's format —
//! `ParityData.canon` of `ItemStack.CODEC` SNBT — so the two outputs diff byte for byte.
//!
//! The RNG is vanilla's exact pick (`LootContext.Builder.create`, `LootContext`):
//! `seed != 0` → `RandomSource.create(seed)` (the `LegacyRandomSource` LCG); else the table's
//! declared `random_sequence` → `RandomSequences.get(key, world_seed)` (a `RandomSequence`
//! Xoroshiro128++, `RandomSequence`); else `level.getRandom()`
//! (`RandomSource.create(level_seed)`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::item::Item;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack};

use beichen_world::access::LootStream;
use mc_loot::{
    DamageSourceInfo, EntityEquipment, EntityFlagsState, EntityInfo, EquippedItem, Eval, LootContext,
    LootRng, LootTable, LootTables, RaiderState, EMPTY_STACK,
};
use mc_random::LegacyRandomSource;
use mc_rules::enchant;

// ---------------------------------------------------------------------------
// RNG — the production stream selection (`LootContext.Builder.create`)
// ---------------------------------------------------------------------------

/// One `RandomSource` a case draws from: `Legacy` for an explicit table seed (`RandomSource.create(seed)`), else the
/// [`LootStream`] the server's own `take_loot_stream` picks (the table's named sequence, else the level random).
enum CaseRng<'k> {
    Legacy(LegacyRandomSource),
    Stream(LootStream<'k>),
}

impl LootRng for CaseRng<'_> {
    fn next_f32(&mut self) -> f32 {
        match self {
            Self::Legacy(r) => r.next_float(),
            Self::Stream(s) => LootRng::next_f32(&mut s.rng()),
        }
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        match self {
            Self::Legacy(r) => r.next_int_bound(bound),
            Self::Stream(s) => LootRng::next_i32(&mut s.rng(), bound),
        }
    }
    fn next_bool(&mut self) -> bool {
        match self {
            Self::Legacy(r) => r.next_boolean(),
            Self::Stream(s) => LootRng::next_bool(&mut s.rng()),
        }
    }
}

/// `LootContext.Builder.create` (`LootContext`) through the production helper: an explicit `seed` beats
/// everything (`withOptionalRandomSeed`); else the table's `random_sequence` key draws from a `RandomSequences` store
/// of this case's world (`beichen_world::random_sequences::take_loot_stream`, the call `Server::take_loot_stream`
/// makes); else the level random.
fn case_rng<'k>(seed: i64, sequence_key: Option<&'k str>, world_seed: i64, level_seed: i64) -> CaseRng<'k> {
    if seed != 0 {
        return CaseRng::Legacy(LegacyRandomSource::new(seed));
    }
    // A case is one fresh world: its store holds only the sequences this draw creates.
    let mut store = beichen_world::random_sequences::RandomSequences::default();
    CaseRng::Stream(beichen_world::random_sequences::take_loot_stream(
        &mut store,
        world_seed,
        sequence_key,
        || LegacyRandomSource::new(level_seed),
    ))
}

// ---------------------------------------------------------------------------
// canon — `ParityData.canon` of an `ItemStack.CODEC` NBT tag, byte for byte
// ---------------------------------------------------------------------------

/// `stack_to_nbt` (`ItemStack.CODEC`) + `ParityData.canon` (sorted keys, `-` for empty).
pub(crate) fn canon_stack(stack: &ItemStack) -> String {
    if stack.count <= 0 || stack.item == Item::AIR {
        return "-".to_string();
    }
    canon(&Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)))
}

fn canon(tag: &Tag) -> String {
    let mut out = String::new();
    canon_into(tag, &mut out);
    out
}

fn canon_into(tag: &Tag, out: &mut String) {
    match tag {
        Tag::End => out.push_str("END"),
        Tag::Byte(v) => out.push_str(&format!("{v}b")),
        Tag::Short(v) => out.push_str(&format!("{v}s")),
        Tag::Int(v) => out.push_str(&v.to_string()),
        Tag::Long(v) => out.push_str(&format!("{v}L")),
        Tag::Float(v) => {
            out.push_str(&mc_nbt::snbt::java_real_str(*v as f64, true));
            out.push('f');
        }
        Tag::Double(v) => {
            out.push_str(&mc_nbt::snbt::java_real_str(*v, false));
            out.push('d');
        }
        Tag::String(s) => {
            out.push('"');
            out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
            out.push('"');
        }
        Tag::ByteArray(v) => {
            out.push_str("[B;");
            for (i, b) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&b.to_string());
            }
            out.push(']');
        }
        Tag::IntArray(v) => {
            out.push_str("[I;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&n.to_string());
            }
            out.push(']');
        }
        Tag::LongArray(v) => {
            out.push_str("[L;");
            for (i, n) in v.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&n.to_string());
            }
            out.push(']');
        }
        Tag::List(list) => {
            out.push('[');
            for (i, el) in list.0.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                canon_into(el, out);
            }
            out.push(']');
        }
        Tag::Compound(c) => {
            out.push('{');
            let mut first = true;
            for (key, value) in sorted(c) {
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(key);
                out.push(':');
                canon_into(value, out);
            }
            out.push('}');
        }
    }
}

/// `new TreeSet<>(t.keySet())` — compound keys in Java `String.compareTo` (UTF-16) order.
fn sorted(c: &Compound) -> Vec<(&str, &Tag)> {
    let mut entries: Vec<(&str, &Tag)> = c.iter().collect();
    entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    entries
}

// ---------------------------------------------------------------------------
// Spec parsing — the same JSON shapes the oracle reads
// ---------------------------------------------------------------------------

fn obj<'a>(c: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    c.get(key).filter(|v| v.is_object())
}

fn long(c: &serde_json::Value, key: &str, fallback: i64) -> i64 {
    c.get(key).and_then(|v| v.as_i64()).unwrap_or(fallback)
}

/// `{"id": item, "count": n, "ench": {name: level}}` → our `ItemStack` (enchantments applied in
/// name order, like the oracle's `ItemStack.enchant` loop).
pub(crate) fn stack(spec: Option<&serde_json::Value>) -> Result<ItemStack, String> {
    let Some(spec) = spec else { return Ok(EMPTY_STACK) };
    let Some(id) = spec.get("id").and_then(|v| v.as_str()) else { return Ok(EMPTY_STACK) };
    let item = Item::from_name(id).ok_or_else(|| format!("item {id}"))?;
    let mut out = ItemStack {
        item,
        count: spec.get("count").and_then(|v| v.as_i64()).unwrap_or(1) as i32,
        patch: DataComponentPatch::default(),
    };
    if let Some(ench) = obj(spec, "ench") {
        let reg = enchant::registry();
        let mut names: Vec<(&String, &serde_json::Value)> =
            ench.as_object().map(|m| m.iter().collect()).unwrap_or_default();
        names.sort_by(|a, b| a.0.cmp(b.0));
        let mut list = Vec::new();
        for (name, level) in names {
            let id = reg.id_of(name).ok_or_else(|| format!("enchantment {name}"))?;
            list.push((id, level.as_i64().unwrap_or(0) as i32));
        }
        if !list.is_empty() {
            out.patch.set_named("enchantments", DataComponent::Enchantments(list));
        }
    }
    Ok(out)
}

/// Entity types our `EntityInfo.is_living` must report `false` for — the non-`LivingEntity`
/// entities of the 26.3 registry a case can name (projectiles, vehicles, displays, items, the
/// fishing bobber). Everything else (mobs, players) is living.
fn is_living(type_name: &str) -> bool {
    !matches!(
        type_name,
        "minecraft:area_effect_cloud"
            | "minecraft:arrow"
            | "minecraft:spectral_arrow"
            | "minecraft:acacia_boat"
            | "minecraft:bamboo_raft"
            | "minecraft:birch_boat"
            | "minecraft:cherry_boat"
            | "minecraft:dark_oak_boat"
            | "minecraft:jungle_boat"
            | "minecraft:mangrove_boat"
            | "minecraft:oak_boat"
            | "minecraft:pale_oak_boat"
            | "minecraft:spruce_boat"
            | "minecraft:block_display"
            | "minecraft:interaction"
            | "minecraft:item_display"
            | "minecraft:text_display"
            | "minecraft:dragon_fireball"
            | "minecraft:end_crystal"
            | "minecraft:evoker_fangs"
            | "minecraft:experience_bottle"
            | "minecraft:experience_orb"
            | "minecraft:eye_of_ender"
            | "minecraft:falling_block"
            | "minecraft:fireball"
            | "minecraft:small_fireball"
            | "minecraft:firework_rocket"
            | "minecraft:fishing_bobber"
            | "minecraft:glow_item_frame"
            | "minecraft:item"
            | "minecraft:item_frame"
            | "minecraft:leash_knot"
            | "minecraft:lightning_bolt"
            | "minecraft:lingering_potion"
            | "minecraft:marker"
            | "minecraft:minecart"
            | "minecraft:chest_minecart"
            | "minecraft:command_block_minecart"
            | "minecraft:furnace_minecart"
            | "minecraft:hopper_minecart"
            | "minecraft:spawner_minecart"
            | "minecraft:tnt_minecart"
            | "minecraft:ominous_item_spawner"
            | "minecraft:painting"
            | "minecraft:potion"
            | "minecraft:shulker_bullet"
            | "minecraft:snowball"
            | "minecraft:splash_potion"
            | "minecraft:tnt"
            | "minecraft:trident"
            | "minecraft:wind_charge"
            | "minecraft:breeze_wind_charge"
            | "minecraft:wither_skull"
    )
}

/// An entity spec's state, owned so [`EntityInfo`] can borrow it. The lookups are boxed closures
/// over the spec's own data, so `info()` can hand them to `LootContext` without extra locals.
struct EntitySpec {
    type_name: Option<String>,
    is_living: bool,
    flags: EntityFlagsState,
    slots: [Option<ItemStack>; 8],
    drop_chances: [f32; 8],
    slime_size: Option<i32>,
    raider: Option<RaiderState>,
    sheared: Option<bool>,
    fishing_open_water: Option<bool>,
    /// `EnchantmentHelper.getEnchantmentLevel(name, entity)` — best level over the worn pieces.
    level_fn: Box<dyn Fn(&str) -> i32>,
    /// The `minecraft:components` predicate values (`entity.get(type)` serialized).
    components_fn: Box<dyn Fn(&str) -> Option<serde_json::Value>>,
    vehicle: Option<Box<EntitySpec>>,
}

const SLOT_NAMES: [&str; 8] =
    ["head", "chest", "legs", "feet", "body", "mainhand", "offhand", "saddle"];

impl EntitySpec {
    fn parse(spec: Option<&serde_json::Value>) -> Result<Option<Self>, String> {
        let Some(spec) = spec else { return Ok(None) };
        let type_name = if spec.get("player").is_some() {
            Some("minecraft:player".to_string())
        } else {
            spec.get("type").and_then(|v| v.as_str()).map(|s| {
                if s.contains(':') { s.to_string() } else { format!("minecraft:{s}") }
            })
        };
        let mut slots: [Option<ItemStack>; 8] = Default::default();
        let mut drop_chances = [0.085f32; 8];
        if let Some(equipment) = obj(spec, "equipment") {
            for (i, name) in SLOT_NAMES.iter().enumerate() {
                if let Some(item) = obj(equipment, name) {
                    slots[i] = Some(stack(Some(item))?);
                }
                if let Some(chance) =
                    equipment.get(&format!("chance_{name}")).and_then(|v| v.as_f64())
                {
                    drop_chances[i] = chance as f32;
                }
            }
        }
        // `EnchantmentHelper.getEnchantmentLevel` — name → best level over the slots.
        let reg = enchant::registry();
        let mut levels: BTreeMap<String, i32> = BTreeMap::new();
        for (i, _) in SLOT_NAMES.iter().enumerate() {
            let Some(stack) = &slots[i] else { continue };
            if let Some(DataComponent::Enchantments(list)) = stack.patch.get_named("enchantments") {
                for &(enchant_id, level) in list {
                    if let Some(name) = reg.name_of(enchant_id) {
                        let e = levels.entry(name.to_string()).or_default();
                        *e = (*e).max(level);
                    }
                }
            }
        }
        let level_fn = Box::new(move |name: &str| {
            let full = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
            levels.get(&full).copied().unwrap_or(0)
        });
        let flags = EntityFlagsState {
            is_on_ground: spec.get("on_ground").and_then(|v| v.as_bool()).unwrap_or(false),
            is_on_fire: spec.get("on_fire").and_then(|v| v.as_bool()).unwrap_or(false),
            is_sneaking: spec.get("sneaking").and_then(|v| v.as_bool()).unwrap_or(false),
            is_sprinting: spec.get("sprinting").and_then(|v| v.as_bool()).unwrap_or(false),
            is_swimming: spec.get("swimming").and_then(|v| v.as_bool()).unwrap_or(false),
            // `EntityFlagsPredicate` composes `is_flying` = `isFallFlying || abilities.flying`;
            // the oracle's setSharedFlag(7) sets only `is_fall_flying`.
            is_flying: spec.get("fall_flying").and_then(|v| v.as_bool()).unwrap_or(false),
            is_baby: spec.get("baby").and_then(|v| v.as_bool()).unwrap_or(false),
            is_in_water: spec.get("in_water").and_then(|v| v.as_bool()).unwrap_or(false),
            is_fall_flying: spec.get("fall_flying").and_then(|v| v.as_bool()).unwrap_or(false),
        };
        let components: BTreeMap<String, serde_json::Value> = obj(spec, "components")
            .map(|m| {
                m.as_object()
                    .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let components_fn = Box::new(move |name: &str| components.get(name).cloned());
        let living = type_name.as_deref().map(is_living).unwrap_or(false);
        // `Raider.isCaptain()` (Raider): a captain banner on the head AND patrol leader. The spec's
        // `captain` is the patrol-leader half; the head must hold a banner (the ominous pattern itself is not modelled,
        // no case gives a pattern).
        let head_banner = slots[0].as_ref().is_some_and(|s| s.item.name().ends_with("_banner"));
        let raider = spec.get("captain").map(|v| RaiderState {
            has_raid: false,
            is_captain: v.as_bool().unwrap_or(false) && head_banner,
        });
        let vehicle = obj(spec, "vehicle")
            .map(|v| EntitySpec::parse(Some(v)).map(|e| e.map(Box::new)))
            .transpose()?
            .flatten();
        // `AbstractCubeMob.entityData.define(ID_SIZE, 1)` (AbstractCubeMob): an unspecified cube size is 1.
        let cube_default = matches!(type_name.as_deref(), Some("minecraft:slime" | "minecraft:magma_cube")).then_some(1);
        Ok(Some(Self {
            type_name,
            is_living: living,
            flags,
            slots,
            drop_chances,
            slime_size: spec.get("size").and_then(|v| v.as_i64()).map(|v| v as i32).or(cube_default),
            raider,
            sheared: spec.get("sheared").and_then(|v| v.as_bool()),
            fishing_open_water: spec.get("open_water").and_then(|v| v.as_bool()),
            level_fn,
            components_fn,
            vehicle,
        }))
    }

    /// The `EntityEquipment` view — slots in declaration order.
    fn equipment(&self) -> EntityEquipment<'_> {
        fn wrap<'a>(slot: &'a Option<ItemStack>, chance: f32) -> Option<EquippedItem<'a>> {
            slot.as_ref().map(|s| EquippedItem { stack: s, drop_chance: chance })
        }
        EntityEquipment {
            head: wrap(&self.slots[0], self.drop_chances[0]),
            chest: wrap(&self.slots[1], self.drop_chances[1]),
            legs: wrap(&self.slots[2], self.drop_chances[2]),
            feet: wrap(&self.slots[3], self.drop_chances[3]),
            body: wrap(&self.slots[4], self.drop_chances[4]),
            mainhand: wrap(&self.slots[5], self.drop_chances[5]),
            offhand: wrap(&self.slots[6], self.drop_chances[6]),
            saddle: wrap(&self.slots[7], self.drop_chances[7]),
        }
    }

    /// The `EntityInfo` view; the caller fills `vehicle` on the returned value when the spec
    /// rides something (`victim.vehicle` → its own `EntityInfo`, built as a separate local).
    fn info(&self) -> EntityInfo<'_> {
        EntityInfo {
            type_name: self.type_name.as_deref(),
            enchantment_level: Some(&*self.level_fn),
            is_living: self.is_living,
            flags: self.flags,
            equipment: self.equipment(),
            vehicle: None,
            passengers: &[],
            targeted_entity: None,
            slime_size: self.slime_size,
            raider: self.raider,
            sheared: self.sheared,
            fishing_open_water: self.fishing_open_water,
            lightning_fire: None,
            struck_entities: &[],
            looking_at: None,
            is_jockey: false,
            xp_level: 0,
            spectator: false,
            pos: None,
            dimension: Some("minecraft:overworld"),
            components: Some(&*self.components_fn),
            effects: None,
        }
    }
}

/// `DamageSource(type, direct, causing)` as data, plus the attacker and direct-attacker entities
/// the params wire from it (`LivingEntity.dropFromLootTable`, `LivingEntity`).
struct DamageSpec {
    damage_type: String,
    is_direct: bool,
    attacker: Option<EntitySpec>,
    direct: Option<EntitySpec>,
}

fn damage_spec(c: &serde_json::Value) -> Result<DamageSpec, String> {
    let spec = obj(c, "source");
    let damage_type = spec
        .and_then(|s| s.get("type"))
        .and_then(|v| v.as_str())
        .map(|s| if s.contains(':') { s.to_string() } else { format!("minecraft:{s}") })
        .unwrap_or_else(|| "minecraft:generic".to_string());
    let attacker = entity_ref_parse(c, spec.and_then(|s| s.get("entity")))?;
    // `direct` absent → the same entity as `entity` (`DamageSource(type, causing)` →
    // `isDirect() == true`, `DamageSource`).
    let (direct, is_direct) = match spec.and_then(|s| s.get("direct")) {
        Some(d) => (entity_ref_parse(c, Some(d))?, false),
        None => (None, true),
    };
    Ok(DamageSpec { damage_type, is_direct, attacker, direct })
}

/// `"attacker"`/`"player"` refs and inline entity specs inside `source`.
fn entity_ref_parse(
    c: &serde_json::Value,
    r: Option<&serde_json::Value>,
) -> Result<Option<EntitySpec>, String> {
    match r {
        None => Ok(None),
        Some(serde_json::Value::String(s)) if s == "attacker" => EntitySpec::parse(obj(c, "attacker")),
        Some(serde_json::Value::String(s)) if s == "player" => EntitySpec::parse(obj(c, "player")),
        Some(v @ serde_json::Value::Object(_)) => EntitySpec::parse(Some(v)),
        Some(_) => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Modes
// ---------------------------------------------------------------------------

struct CaseCtx<'a> {
    tables: &'a LootTables,
    enchantments: &'static enchant::Enchantments,
}

/// The table's stacks for one case (count-0 stacks kept, like vanilla's `createStackSplitter`).
fn eval_stacks(
    table: &LootTable,
    cc: &CaseCtx<'_>,
    loot_ctx: &LootContext<'_>,
    rng: &mut CaseRng,
) -> Vec<ItemStack> {
    Eval::new(loot_ctx, Some(cc.tables), rng)
        .with_keep_empty()
        .with_enchantments(cc.enchantments)
        .eval(table)
}

/// Evaluate `table` and print its drops.
fn eval_drops(
    table: &LootTable,
    cc: &CaseCtx<'_>,
    loot_ctx: &LootContext<'_>,
    rng: &mut CaseRng,
    out: &mut String,
) {
    for stack in eval_stacks(table, cc, loot_ctx, rng) {
        out.push_str(&format!("drop {}\n", canon_stack(&stack)));
    }
}

fn parse_state(spec: &serde_json::Value) -> Result<BlockState, String> {
    let name = spec.get("id").and_then(|v| v.as_str()).ok_or("state id")?;
    let mut props: Vec<(&str, &str)> = spec
        .get("properties")
        .and_then(|v| v.as_object())
        .map(|m| m.iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap_or(""))).collect())
        .unwrap_or_default();
    props.sort_unstable();
    state_from_name_and_props(name, &props).ok_or_else(|| format!("missing {name}{props:?}"))
}

fn drops_block(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let state = parse_state(c.get("state").ok_or("no state")?)?;
    let table = cc
        .tables
        .for_block(state)
        .ok_or_else(|| format!("missing table for {}", state.block().name()))?;
    let tool = stack(obj(c, "tool"))?;
    let breaker = EntitySpec::parse(obj(c, "breaker"))?;
    let origin = [
        long(c, "ox", 0) as f64 + 0.5,
        long(c, "oy", 64) as f64 + 0.5,
        long(c, "oz", 0) as f64 + 0.5,
    ];
    let breaker_info;
    let loot_ctx = LootContext {
        block_state: Some(state),
        tool: Some(&tool),
        this_entity: {
            breaker_info = breaker.as_ref().map(|b| b.info());
            breaker_info.as_ref()
        },
        origin: Some(origin),
        explosion_radius: c.get("explosion").and_then(|v| v.as_f64()).map(|v| v as f32),
        block_entity_components: Some(&|_| None),
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    let seq = table.random_sequence.as_deref();
    // `BlockBehaviour.getDrops` calls `getRandomItems(lootParams)` unseeded → seed 0: the table's
    // `random_sequence` (`BlockBehaviour`; `LootContext.Builder.create` keeps
    // `params.seedOrWorldSeed(0)` = 0, `LootParams`).
    let mut rng = case_rng(0, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

fn drops_entity(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let victim = EntitySpec::parse(obj(c, "victim"))?.ok_or("no victim")?;
    let type_name = victim.type_name.clone().ok_or("victim type")?;
    let table =
        cc.tables.for_entity(&type_name).ok_or_else(|| format!("missing table for {type_name}"))?;
    let damage = damage_spec(c)?;
    let player = EntitySpec::parse(obj(c, "player"))?;

    // Vanilla passes `damageSource.getEntity()` / `getDirectEntity()` as ATTACKING_ENTITY /
    // DIRECT_ATTACKING_ENTITY; `direct` unset means the same object (isDirect).
    let attacker = damage.attacker.as_ref();
    let direct_entity = damage.direct.as_ref().or(attacker);

    let victim_vehicle_info = victim.vehicle.as_deref().map(|v| v.info());
    let mut victim_info = victim.info();
    victim_info.vehicle = victim_vehicle_info.as_ref();
    let attacker_vehicle_info = attacker.and_then(|b| b.vehicle.as_deref()).map(|v| v.info());
    let mut attacker_info = attacker.map(|b| b.info());
    if let Some(info) = attacker_info.as_mut() {
        info.vehicle = attacker_vehicle_info.as_ref();
    }
    let direct_vehicle_info = direct_entity.and_then(|b| b.vehicle.as_deref()).map(|v| v.info());
    let mut direct_info = direct_entity.map(|b| b.info());
    if let Some(info) = direct_info.as_mut() {
        info.vehicle = direct_vehicle_info.as_ref();
    }
    let player_info;
    let damage_info = DamageSourceInfo {
        damage_type: Some(&damage.damage_type),
        direct_entity: direct_info.as_ref(),
        source_entity: attacker_info.as_ref(),
        is_direct: damage.is_direct,
    };
    let loot_ctx = LootContext {
        this_entity: Some(&victim_info),
        origin: Some([0.5, 64.0, 0.5]),
        damage_source: Some(&damage_info),
        attacker: attacker_info.as_ref(),
        direct_attacker: direct_info.as_ref(),
        attacking_player: {
            player_info = player.as_ref().map(|b| b.info());
            player_info.as_ref()
        },
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    // `Mob.getLootTableSeed` — the victim spec's `loot_seed` (vanilla default 0 → the table's
    // `random_sequence`); the case `seed` does not apply here.
    let victim_spec = obj(c, "victim").unwrap();
    let seed = long(victim_spec, "loot_seed", 0);
    let seq = table.random_sequence.as_deref();
    let mut rng = case_rng(seed, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

fn drops_chest(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).ok_or("no table")?;
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let player = EntitySpec::parse(obj(c, "player"))?;
    let luck = obj(c, "player")
        .and_then(|p| p.get("luck"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as f32;
    let player_info;
    let loot_ctx = LootContext {
        this_entity: {
            player_info = player.as_ref().map(|b| b.info());
            player_info.as_ref()
        },
        origin: Some([0.5, 0.5, 0.5]),
        luck,
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    let seq = table.random_sequence.as_deref();
    let mut rng =
        case_rng(long(c, "seed", 0), seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    let mut slots = vec![EMPTY_STACK; 27];
    // `LootTable.fill` (`LootTable`): roll with the context random, then
    // `getAvailableSlots` + `shuffleAndSplitItems` + pop-from-end placement on the same rng.
    let mut stacks = Eval::new(&loot_ctx, Some(cc.tables), &mut rng)
        .with_enchantments(cc.enchantments)
        .eval(table);
    distribute(&mut stacks, &mut rng, &mut slots);
    for (slot, stack) in slots.iter().enumerate() {
        if !(stack.count <= 0 || stack.item == Item::AIR) {
            out.push_str(&format!("fill {slot} {}\n", canon_stack(stack)));
        }
    }
    Ok(())
}

fn drops_fishing(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).unwrap_or("minecraft:gameplay/fishing");
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let rod = stack(obj(c, "rod"))?;
    let hook = EntitySpec {
        type_name: Some("minecraft:fishing_bobber".to_string()),
        is_living: false,
        flags: EntityFlagsState::default(),
        slots: Default::default(),
        drop_chances: [0.085; 8],
        slime_size: None,
        raider: None,
        sheared: None,
        fishing_open_water: c.get("open_water").and_then(|v| v.as_bool()),
        level_fn: Box::new(|_| 0),
        components_fn: Box::new(|_| None),
        vehicle: None,
    };
    let hook_info = hook.info();
    let loot_ctx = LootContext {
        origin: Some([0.5, 64.0, 0.5]),
        tool: Some(&rod),
        this_entity: Some(&hook_info),
        // `this.luck + owner.getLuck()` (`FishingHook`).
        luck: (long(c, "luck", 0) as f32)
            + c.get("player_luck").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    // `FishingHook.retrieve` calls `getRandomItems(lootParams)` unseeded → the table's
    // `random_sequence` (`FishingHook`).
    let seq = table.random_sequence.as_deref();
    let mut rng = case_rng(0, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

fn drops_table(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).ok_or("no table")?;
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let this_entity = EntitySpec::parse(obj(c, "this_entity"))?;
    let attacker = EntitySpec::parse(obj(c, "attacker"))?;
    let direct = EntitySpec::parse(obj(c, "direct_attacker"))?;
    let target = EntitySpec::parse(obj(c, "target_entity"))?;
    let player = EntitySpec::parse(obj(c, "player"))?;
    let has_source = obj(c, "source").is_some();
    let damage = damage_spec(c)?;
    let tool = stack(obj(c, "tool"))?;
    let state = obj(c, "state").map(parse_state).transpose()?;

    // A `source` spec wires its own entities into attacker/direct (vanilla's optional params);
    // otherwise the case's explicit attacker/direct specs are used.
    let source_attacker = if has_source { damage.attacker.as_ref() } else { attacker.as_ref() };
    let source_direct = if has_source {
        damage.direct.as_ref().or(damage.attacker.as_ref())
    } else {
        direct.as_ref()
    };

    let this_info;
    let attacker_info;
    let direct_info;
    let target_info;
    let player_info;
    let damage_info;
    let loot_ctx = LootContext {
        block_state: state,
        tool: Some(&tool),
        this_entity: {
            this_info = this_entity.as_ref().map(|b| b.info());
            this_info.as_ref()
        },
        target_entity: {
            // `target_entity` unset → `this_entity` (the oracle does the same: the brushing
            // player's target is the mob).
            target_info = target.as_ref().map(|b| b.info());
            target_info.as_ref().or(this_info.as_ref())
        },
        origin: Some([
            c.get("x").and_then(|v| v.as_f64()).unwrap_or(0.5),
            c.get("y").and_then(|v| v.as_f64()).unwrap_or(64.0),
            c.get("z").and_then(|v| v.as_f64()).unwrap_or(0.5),
        ]),
        damage_source: if has_source {
            damage_info = Some(DamageSourceInfo {
                damage_type: Some(&damage.damage_type),
                direct_entity: None,
                source_entity: None,
                is_direct: damage.is_direct,
            });
            damage_info.as_ref()
        } else {
            None
        },
        attacker: {
            attacker_info = source_attacker.map(|b| b.info());
            attacker_info.as_ref()
        },
        direct_attacker: {
            direct_info = source_direct.map(|b| b.info());
            direct_info.as_ref()
        },
        attacking_player: {
            player_info = player.as_ref().map(|b| b.info());
            player_info.as_ref()
        },
        explosion_radius: c.get("explosion").and_then(|v| v.as_f64()).map(|v| v as f32),
        luck: c.get("luck").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32,
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    let seq = table.random_sequence.as_deref();
    let mut rng =
        case_rng(long(c, "seed", 0), seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

/// Luck from a spec (`LivingEntity.getLuck()`: the `LUCK` attribute `apply` sets; default 0).
fn luck_of(spec: Option<&serde_json::Value>) -> f32 {
    spec.and_then(|s| s.get("luck")).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32
}

/// A position field of a spec (`apply` places the entity at x/y/z; defaults 0.5/64/0.5).
fn spec_num(spec: Option<&serde_json::Value>, key: &str, fallback: f64) -> f64 {
    spec.and_then(|s| s.get(key)).and_then(|v| v.as_f64()).unwrap_or(fallback)
}

/// `PiglinAi.getBarterResponseItems` (`PiglinAi`): `PIGLIN_BARTER`, THIS_ENTITY only, unseeded
/// (`getRandomItems(params)` → `LootContext.Builder.create(randomSequence)`, `LootTable`).
fn drops_barter(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).unwrap_or("minecraft:gameplay/piglin_bartering");
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let piglin = EntitySpec::parse(obj(c, "this_entity"))?.ok_or("no this_entity")?;
    let piglin_vehicle = piglin.vehicle.as_deref().map(|v| v.info());
    let mut piglin_info = piglin.info();
    piglin_info.vehicle = piglin_vehicle.as_ref();
    let loot_ctx = LootContext {
        this_entity: Some(&piglin_info),
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    let seq = table.random_sequence.as_deref();
    let mut rng = case_rng(0, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

/// `BrushableBlockEntity.unpackLootTable` (`BrushableBlockEntity`): `ARCHAEOLOGY` — ORIGIN at the block
/// centre, the user's luck, THIS_ENTITY = the user, TOOL = the brush; `seed` seeds the table, 0 → its sequence.
fn drops_archaeology(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).ok_or("no table")?;
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let user = EntitySpec::parse(obj(c, "user"))?.ok_or("no user")?;
    let user_vehicle = user.vehicle.as_deref().map(|v| v.info());
    let mut user_info = user.info();
    user_info.vehicle = user_vehicle.as_ref();
    let tool = stack(obj(c, "tool"))?;
    let loot_ctx = LootContext {
        origin: Some([0.5, 0.5, 0.5]),
        luck: luck_of(obj(c, "user")),
        tool: Some(&tool),
        this_entity: Some(&user_info),
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    let seq = table.random_sequence.as_deref();
    let mut rng =
        case_rng(long(c, "seed", 0), seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

/// `LivingEntity.dropFromGiftLootTable` (`LivingEntity`): `GIFT` — ORIGIN = the giver's position,
/// THIS_ENTITY = the giver, unseeded. Covers the cat, sniffer, hero-gift and animal gift drops.
fn drops_gift(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).ok_or("no table")?;
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let spec = obj(c, "this_entity");
    let giver = EntitySpec::parse(spec)?.ok_or("no this_entity")?;
    let giver_vehicle = giver.vehicle.as_deref().map(|v| v.info());
    let mut giver_info = giver.info();
    giver_info.vehicle = giver_vehicle.as_ref();
    let loot_ctx = LootContext {
        origin: Some([spec_num(spec, "x", 0.5), spec_num(spec, "y", 64.0), spec_num(spec, "z", 0.5)]),
        this_entity: Some(&giver_info),
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    let seq = table.random_sequence.as_deref();
    let mut rng = case_rng(0, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

/// `VaultBlockEntity.Server.resolveItemsToEject` (`VaultBlockEntity`): `VAULT` — ORIGIN at the block
/// centre, the player's luck, THIS_ENTITY = the player, TOOL = the key; unseeded. With `display`, the oracle's
/// `getRandomDisplayItemFromLootTable` rolls on `level.getRandom()` (an explicit RandomSource, so
/// the table's sequence is ignored) and then `Util.getRandom` picks the display stack from the same source.
fn drops_vault(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).ok_or("no table")?;
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let player = EntitySpec::parse(obj(c, "player"))?.ok_or("no player")?;
    let player_vehicle = player.vehicle.as_deref().map(|v| v.info());
    let mut player_info = player.info();
    player_info.vehicle = player_vehicle.as_ref();
    let tool = stack(obj(c, "tool"))?;
    let loot_ctx = LootContext {
        origin: Some([0.5, 0.5, 0.5]),
        luck: luck_of(obj(c, "player")),
        tool: Some(&tool),
        this_entity: Some(&player_info),
        dimension: Some("minecraft:overworld"),
        ..Default::default()
    };
    if c.get("display").and_then(|v| v.as_bool()).unwrap_or(false) {
        let mut rng = CaseRng::Legacy(LegacyRandomSource::new(long(c, "level_seed", 0)));
        let stacks = eval_stacks(table, cc, &loot_ctx, &mut rng);
        for stack in &stacks {
            out.push_str(&format!("drop {}\n", canon_stack(stack)));
        }
        // `results.isEmpty() ? EMPTY : Util.getRandom(results, level.getRandom())` → `list.get(nextInt(size))`.
        let pick = if stacks.is_empty() {
            EMPTY_STACK
        } else {
            let idx = rng.next_i32(stacks.len() as i32) as usize;
            stacks[idx].clone()
        };
        out.push_str(&format!("pick {}\n", canon_stack(&pick)));
    } else {
        let seq = table.random_sequence.as_deref();
        let mut rng = case_rng(0, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
        eval_drops(table, cc, &loot_ctx, &mut rng, out);
    }
    Ok(())
}

/// `TrialSpawner.ejectReward` (`TrialSpawner`): `EMPTY` param set, unseeded. `getRandomItems` still
/// reads the table's `random_sequence` (`LootTable`).
fn drops_spawner(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    let name = c.get("table").and_then(|v| v.as_str()).ok_or("no table")?;
    let table = cc.tables.get(name).ok_or_else(|| format!("missing table {name}"))?;
    let loot_ctx = LootContext { dimension: Some("minecraft:overworld"), ..Default::default() };
    let seq = table.random_sequence.as_deref();
    let mut rng = case_rng(0, seq, long(c, "world_seed", 0), long(c, "level_seed", 0));
    eval_drops(table, cc, &loot_ctx, &mut rng, out);
    Ok(())
}

/// `LootTable.fill`'s distribution half (`LootTable`): the oracle calls `fill`, our
/// side replays `getAvailableSlots`, `shuffleAndSplitItems` and the
/// pop-from-end placement with the same rng.
fn distribute(stacks: &mut Vec<ItemStack>, rng: &mut CaseRng, slots: &mut [ItemStack]) {
    let mut available: Vec<usize> = (0..slots.len()).filter(|i| slots[*i].count <= 0).collect();
    shuffle(&mut available, rng);
    shuffle_and_split(stacks, available.len(), rng);
    for stack in std::mem::take(stacks) {
        let Some(slot) = available.pop() else { return };
        slots[slot] = stack;
    }
}

/// `Util.shuffle` (`Util`): Fisher-Yates from the back, `nextInt(i)` per step.
fn shuffle<T>(list: &mut [T], rng: &mut CaseRng) {
    for i in (1..list.len()).rev() {
        list.swap(i, rng.next_i32(i as i32 + 1) as usize);
    }
}

/// `Mth.nextInt(random, min, max)` (`Mth`).
fn mth_next_int(rng: &mut CaseRng, min: i32, max: i32) -> i32 {
    if min >= max {
        min
    } else {
        rng.next_i32(max - min + 1) + min
    }
}

/// `LootTable.shuffleAndSplitItems` (`LootTable`): oversized stacks are split while
/// there is room left, then everything is shuffled.
fn shuffle_and_split(result: &mut Vec<ItemStack>, available_slots: usize, rng: &mut CaseRng) {
    let mut splittable = Vec::new();
    result.retain(|stack| {
        if stack.count <= 0 {
            false
        } else if stack.count > 1 {
            splittable.push(stack.clone());
            false
        } else {
            true
        }
    });
    while available_slots - result.len() - splittable.len() > 0 && !splittable.is_empty() {
        let idx = mth_next_int(rng, 0, splittable.len() as i32 - 1) as usize;
        let mut stack = splittable.remove(idx);
        let take = mth_next_int(rng, 1, stack.count / 2);
        stack.count -= take;
        let mut copy = stack.clone();
        copy.count = take;
        if stack.count > 1 && rng.next_bool() {
            splittable.push(stack);
        } else {
            result.push(stack);
        }
        if copy.count > 1 && rng.next_bool() {
            splittable.push(copy);
        } else {
            result.push(copy);
        }
    }
    result.extend(splittable);
    shuffle(result, rng);
}

fn run_case(c: &serde_json::Value, cc: &CaseCtx<'_>, out: &mut String) -> Result<(), String> {
    match c.get("group").and_then(|v| v.as_str()) {
        Some("block") => drops_block(c, cc, out),
        Some("entity") => drops_entity(c, cc, out),
        Some("chest") => drops_chest(c, cc, out),
        Some("fishing") => drops_fishing(c, cc, out),
        Some("table") => drops_table(c, cc, out),
        Some("barter") => drops_barter(c, cc, out),
        Some("archaeology") => drops_archaeology(c, cc, out),
        Some("gift") => drops_gift(c, cc, out),
        Some("vault") => drops_vault(c, cc, out),
        Some("spawner") => drops_spawner(c, cc, out),
        Some(other) => Err(format!("group {other}")),
        None => Err("no group".to_string()),
    }
}

/// Entry point for `parity-probe loot <resources> <cases.jsonl> <out.txt>`.
pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe loot <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let _resources = PathBuf::from(&args[2]);
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let tables = match LootTables::vanilla() {
        Ok(tables) => tables,
        Err(error) => {
            eprintln!("parity-probe: loot tables: {error}");
            std::process::exit(2);
        }
    };
    let cc = CaseCtx { tables, enchantments: enchant::registry() };
    let mut out = String::new();
    let mut index = 0;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        out.push_str(&format!("case {index}\n"));
        index += 1;
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(case) => {
                if let Err(error) = run_case(&case, &cc, &mut out) {
                    out.push_str(&format!("error {error}\n"));
                }
            }
            Err(error) => out.push_str(&format!("error json {error}\n")),
        }
    }
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
