//! Player save data: the keys `Player.addAdditionalSaveData` / `readAdditionalSaveData` (`addAdditionalSaveData`
//! and `readAdditionalSaveData`), with the `LivingEntity` (803-…) and `Entity.saveWithoutId`
//!  halves they inherit, and the `ServerPlayer` half ( `addAdditionalSaveData`
//! `readAdditionalSaveData`), in vanilla's key names. The file the server writes is `<world>/players/data/<uuid>.dat`; the
//! keys the server already wrote before this module (`Inventory`, `EnderItems`, `Tags`, `post_effects`, `Score`,
//! `warden_spawn_tracker`, `last_explosion_impact_pos`, `recipeBook`, the shoulder entities) stay in the server's writer.
//!
//! [`write`] fills a compound from a player. [`read`] parses the same keys into [`Saved`], with `None` for an absent key so
//! the caller can keep the join default. [`apply`] sets the fields onto the new player, after the join literal, and before
//! the join packets are sent (the game type and the last death location ride on the `Login` packet).

use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, List, Tag};

use crate::entity::living::effect_to_nbt;
use crate::entity::nbt::{read_vec3, vec3_tag};
use crate::{shared_flags, Player, GAMEMODE_ADVENTURE, GAMEMODE_CREATIVE, GAMEMODE_SPECTATOR};

/// `BlockPos.CODEC`: an int array `[x, y, z]`.
fn block_pos_tag(p: BlockPos) -> Tag {
    Tag::IntArray(vec![p.x, p.y, p.z])
}

fn read_block_pos(tag: Option<&Tag>) -> Option<BlockPos> {
    let Some(Tag::IntArray(v)) = tag else { return None };
    match v[..] {
        [x, y, z] => Some(BlockPos::new(x, y, z)),
        _ => None,
    }
}

/// Write `p`'s save keys into `root`. `dimension` is the level's `ns:path` id, which `Dimension` stores.
pub fn write(p: &Player, dimension: &str, root: &mut Compound) {
    // --- Entity.saveWithoutId
    root.insert("Pos", vec3_tag(p.pos));
    root.insert("Motion", vec3_tag(p.delta));
    root.insert("Rotation", Tag::List(List::from_vec(vec![Tag::Float(p.y_rot), Tag::Float(p.x_rot)])));
    root.put_double("fall_distance", p.fall_distance);
    root.put_short("Fire", p.fire_ticks as i16);
    root.put_short("Air", p.air_supply as i16);
    root.put_bool("OnGround", p.on_ground);
    root.put_bool("Invulnerable", false);
    root.put_int("PortalCooldown", p.portal_cooldown);
    if p.damage_cooldown_time > 0 {
        root.put_int("invulnerable_time", p.damage_cooldown_time);
    }
    root.insert("UUID", crate::entity::nbt::uuid_tag(p.identity.uuid));
    if p.ticks_frozen > 0 {
        root.put_int("TicksFrozen", p.ticks_frozen);
    }
    // --- LivingEntity.addAdditionalSaveData
    root.put_float("Health", p.health);
    root.put_short("HurtTime", 0);
    root.put_short("DeathTime", 0);
    root.put_float("AbsorptionAmount", p.absorption);
    root.put_int("current_impulse_context_reset_grace_time", p.impulse_grace);
    if let Some(pos) = p.impulse_impact {
        root.insert("current_explosion_impact_pos", vec3_tag(pos));
    }
    root.insert("attributes", Tag::List(attributes_list(p)));
    if !p.effects.is_empty() {
        root.put_list(
            "active_effects",
            List::from_vec(p.effects.values().map(effect_to_nbt).collect()),
        );
    }
    root.put_bool("FallFlying", p.shared_flag_bits & shared_flags::FALL_FLYING != 0);
    // `LivingEntity`: a player's brain never ticks (no serverAiStep), so it packs as `Brain.Packed.EMPTY`.
    let mut brain = Compound::new();
    brain.insert("memories", Tag::Compound(Compound::new()));
    root.insert("Brain", Tag::Compound(brain));
    // --- Player.addAdditionalSaveData
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    root.put_int("SelectedItemSlot", p.inventory.selected);
    root.put_short("SleepTimer", p.sleep_timer as i16);
    root.put_float("XpP", p.xp_progress);
    root.put_int("XpLevel", p.xp_level);
    root.put_int("XpTotal", p.xp_total);
    root.put_int("XpSeed", p.enchantment_seed);
    root.put_int("foodLevel", p.food_data.food_level);
    root.put_int("foodTickTimer", p.food_data.tick_timer);
    root.put_float("foodSaturationLevel", p.food_data.saturation_level);
    root.put_float("foodExhaustionLevel", p.food_data.exhaustion_level);
    root.insert("abilities", Tag::Compound(abilities(p)));
    if let Some(gp) = &p.last_death_location {
        let mut c = Compound::new();
        c.put_str("dimension", gp.dimension.to_string());
        c.insert("pos", block_pos_tag(gp.pos));
        root.insert("LastDeathLocation", Tag::Compound(c));
    }
    // --- ServerPlayer.addAdditionalSaveData
    root.put_int("playerGameType", p.gamemode);
    // `storeGameTypes`: nullable, so absent until the first change.
    if let Some(prev) = p.previous_gamemode {
        root.put_int("previousPlayerGameType", prev);
    }
    root.put_bool("spawn_extra_particles_on_fall", p.spawn_extra_particles_on_fall);
    root.put_bool("seenCredits", p.seen_credits);
    if let Some(pos) = p.entered_nether_position {
        root.insert("entered_nether_pos", vec3_tag(pos));
    }
    root.put_str("Dimension", dimension);
    if let Some(rc) = &p.respawn_point {
        let mut c = Compound::new();
        c.put_str("dimension", rc.dimension.clone());
        c.insert("pos", block_pos_tag(rc.pos));
        c.put_float("yaw", rc.angle);
        c.put_float("pitch", rc.pitch);
        if rc.forced {
            c.put_bool("forced", true);
        }
        root.insert("respawn", Tag::Compound(c));
    }
    if let Some(pos) = p.raid_omen_position {
        root.insert("raid_omen_position", block_pos_tag(pos));
    }
}

/// `Abilities.pack()` for the port's gamemode-derived abilities (`update_abilities` sends the same values).
fn abilities(p: &Player) -> Compound {
    let creative = p.gamemode == GAMEMODE_CREATIVE;
    let spectator = p.gamemode == GAMEMODE_SPECTATOR;
    let mut c = Compound::new();
    c.put_bool("invulnerable", creative || spectator);
    c.put_bool("flying", p.is_flying);
    c.put_bool("mayfly", creative || spectator);
    c.put_bool("instabuild", creative);
    c.put_bool("mayBuild", p.gamemode != GAMEMODE_ADVENTURE && !spectator);
    c.put_float("flySpeed", 0.05);
    c.put_float("walkSpeed", 0.1);
    c
}

/// Modifier ids the engine adds only as TRANSIENT (`add_transient_modifier` / `add_or_update_transient_modifier`).
/// A save written before the transient split carries them as permanent; the loader drops them, because the source
/// re-applies its own transient modifier whenever it runs (a permanent copy would outlive the source: a Weakness 255
/// stuck at -1024, or a main-hand sword's damage added twice). Derived from every transient insertion site:
/// - `minecraft:effect.*`: mob effects (`MobEffectData.modifiers_for`, rules/src/effects.rs).
/// - `minecraft:enchantment.*` (with a `/<slot>` suffix): enchantment `minecraft:attributes` and location effects
///   (rules/src/attributes.rs `EnchantAttributeModifier`, server health.rs `refresh_attributes`).
/// - `minecraft:armor.*`, `minecraft:base_attack_damage`, `minecraft:base_attack_speed`,
///   `minecraft:waypoint_transmit_range_hide`: item `attribute_modifiers` (items.json; `apply_item_modifiers`).
/// - `minecraft:sprinting`: `LivingEntity.setSprinting` (health.rs `sprint_speed_modifier`).
/// - `minecraft:attacking` (Enderman, Zombie), `minecraft:baby` (Piglin), `minecraft:evil` (Farm),
///   `minecraft:suffocating` (Strider): mob state.
/// - `*:strength_nerf_offset` / `*:weakness_nerf_offset`: transient plugin combat-nerf modifiers.
const ENGINE_TRANSIENT_PREFIXES: [&str; 3] = ["minecraft:effect.", "minecraft:enchantment.", "minecraft:armor."];
const ENGINE_TRANSIENT_SUFFIXES: [&str; 2] = [":strength_nerf_offset", ":weakness_nerf_offset"];
const ENGINE_TRANSIENT_IDS: [&str; 8] = [
    "minecraft:base_attack_damage",
    "minecraft:base_attack_speed",
    "minecraft:waypoint_transmit_range_hide",
    "minecraft:sprinting",
    "minecraft:attacking",
    "minecraft:baby",
    "minecraft:evil",
    "minecraft:suffocating",
];

/// Whether `id` is a modifier the engine only ever adds as transient (see [`ENGINE_TRANSIENT_PREFIXES`]).
pub(crate) fn is_engine_transient_modifier(id: &str) -> bool {
    ENGINE_TRANSIENT_PREFIXES.iter().any(|p| id.starts_with(*p))
        || ENGINE_TRANSIENT_SUFFIXES.iter().any(|s| id.ends_with(*s))
        || ENGINE_TRANSIENT_IDS.contains(&id)
}

/// The `AttributeInstance.Packed` id: the namespaced registry name, written once (`minecraft:max_health`).
/// `AttributeDef.name` already carries the namespace, so it is only prefixed when it is missing.
fn attribute_save_id(def: &mc_rules::attributes::AttributeDef) -> String {
    let path = def.name.strip_prefix("minecraft:").unwrap_or(def.name);
    format!("minecraft:{path}")
}

/// One `AttributeInstance.Packed` entry (`{id, base, modifiers}`). Vanilla `AttributeInstance.save` writes only the
/// permanent modifiers; transient ones (mob effects, sprinting, equipment, enchantments) are rebuilt from their source.
fn attribute_entry(inst: &mc_rules::attributes::AttributeInstance) -> Compound {
    let mut entry = Compound::new();
    entry.put_str("id", attribute_save_id(inst.def));
    entry.put_double("base", inst.base_value());
    let mods: Vec<Tag> = inst
        .permanent_modifiers()
        .map(|m| {
            let mut mc = Compound::new();
            mc.put_str("id", m.id.clone());
            mc.put_double("amount", m.amount);
            mc.put_str("operation", m.operation.name());
            Tag::Compound(mc)
        })
        .collect();
    if !mods.is_empty() {
        entry.put_list("modifiers", List::from_vec(mods));
    }
    entry
}

/// Whether an instance belongs in the player pack (`AttributeMap.pack()` walks
/// the instances vanilla's map HOLDS). The dense port map seeds every supplier
/// entry unmaterialized, so materialization alone is the baseline — but a
/// restored entry stays unmaterialized by design ([`load_attribute`]: the join
/// tick, not the file, decides the sync set), and vanilla's map holds every
/// entry it loaded, defaults included. Dropping those lost exactly the
/// `armor`/`armor_toughness` 0.0 entries of a vanilla-written player file on
/// the first beichen save (and any command-set base on an attribute the tick
/// path never touches). So an entry is packed when it is materialized, was
/// restored from the file, or carries state no untouched supplier entry can
/// have (a non-supplier base or a permanent modifier).
fn attribute_is_saved(map: &mc_rules::attributes::AttributeMap, inst: &mc_rules::attributes::AttributeInstance) -> bool {
    inst.is_materialized()
        || map.is_persisted(inst.def)
        || inst.base_value() != inst.supplier_base()
        || inst.permanent_modifiers().count() > 0
}

/// `AttributeInstance.Packed.LIST_CODEC`: one [`attribute_entry`] per instance
/// [`attribute_is_saved`] admits. Untouched supplier entries are not packed:
/// vanilla's map only contains the instances `getInstance` created (or the
/// file loaded), so the dense port map must filter or every player persists
/// all ~40 attributes.
fn attributes_list(p: &Player) -> List {
    List::from_vec(
        p.attributes
            .instances()
            .iter()
            .filter(|inst| attribute_is_saved(&p.attributes, inst))
            .map(|inst| Tag::Compound(attribute_entry(inst)))
            .collect(),
    )
}

/// The saved values of a player. A `None` is an absent key: the join keeps its own default for that field.
#[derive(Default, Debug)]
pub struct Saved {
    /// `Pos`.
    pub pos: Option<Vec3>,
    /// `Dimension`: the level id (`ns:path`).
    pub dimension: Option<String>,
    pub y_rot: Option<f32>,
    pub x_rot: Option<f32>,
    pub delta: Option<Vec3>,
    pub on_ground: Option<bool>,
    pub fall_distance: Option<f64>,
    pub fire_ticks: Option<i32>,
    pub air_supply: Option<i32>,
    pub portal_cooldown: Option<i32>,
    pub invulnerable_time: Option<i32>,
    pub ticks_frozen: Option<i32>,
    pub health: Option<f32>,
    pub absorption: Option<f32>,
    pub impulse_grace: Option<i32>,
    pub impulse_impact: Option<Vec3>,
    pub attributes: Vec<AttrSaved>,
    pub effects: Vec<mc_rules::effects::MobEffectInstance>,
    pub fall_flying: Option<bool>,
    pub selected_slot: Option<i32>,
    pub sleep_timer: Option<i32>,
    pub xp_progress: Option<f32>,
    pub xp_level: Option<i32>,
    pub xp_total: Option<i32>,
    pub xp_seed: Option<i32>,
    pub food_level: Option<i32>,
    pub food_tick_timer: Option<i32>,
    pub food_saturation: Option<f32>,
    pub food_exhaustion: Option<f32>,
    pub flying: Option<bool>,
    pub last_death_location: Option<(String, BlockPos)>,
    pub gamemode: Option<i32>,
    pub previous_gamemode: Option<i32>,
    pub spawn_extra_particles_on_fall: Option<bool>,
    pub seen_credits: Option<bool>,
    pub entered_nether_position: Option<Vec3>,
    pub raid_omen_position: Option<BlockPos>,
    pub respawn: Option<SavedRespawn>,
}

/// One saved attribute: its name (without namespace), base value and modifiers.
#[derive(Debug, Clone)]
pub struct AttrSaved {
    pub name: String,
    pub base: f64,
    pub modifiers: Vec<(String, f64, String)>,
}

/// The saved `respawn` compound (`ServerPlayer.RespawnConfig`).
#[derive(Debug, Clone)]
pub struct SavedRespawn {
    pub dimension: String,
    pub pos: BlockPos,
    pub yaw: f32,
    pub pitch: f32,
    pub forced: bool,
}

/// An untrusted save float: NaN and the infinities read as an absent key, so the join keeps its default (full health, no fall
/// distance, ...) instead of a player that is dead on arrival, never heals or never takes fall damage. Vanilla loads these
/// raw (`Player.readAdditionalSaveData`), which is how a NaN written by an old plugin call would live on in the file.
fn finite_f32(v: Option<f32>) -> Option<f32> {
    v.filter(|v| v.is_finite())
}

/// [`finite_f32`] for a vector: one non-finite component drops the whole vector (`Entity.setDeltaMovement(Vec3)` ignores
/// it).
fn finite_vec3(v: Option<Vec3>) -> Option<Vec3> {
    v.filter(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite())
}

/// `Entity.load` position: each axis goes through `Mth.clamp` (±3.0000512E7
/// horizontally, ±2.0E7 vertically, so an infinity lands on the bound) and then a position that is still not finite (NaN)
/// is `Entity has invalid position`. Vanilla then drops the whole player file. DELIBERATE DIVERGENCE: only the position (and
/// the saved dimension, see `read`) is dropped, so the player joins at the spawn with their inventory instead of an empty
/// one; a plugin bug must never wipe a player's inventory. Without this the NaN would be the spawn position, `first_good`
/// and `last_good`, and kick or lock the player on every rejoin.
fn load_pos(tag: Option<&Tag>) -> Option<Vec3> {
    let v = read_vec3(tag)?;
    if v.x.is_nan() || v.y.is_nan() || v.z.is_nan() {
        return None;
    }
    Some(Vec3::new(v.x.clamp(-3.0000512E7, 3.0000512E7), v.y.clamp(-2.0E7, 2.0E7), v.z.clamp(-3.0000512E7, 3.0000512E7)))
}

/// Parse the save keys of `root` (what [`write`] produces, and what vanilla's readers accept with their defaults).
pub fn read(root: &Compound) -> Saved {
    let mut s = Saved {
        pos: load_pos(root.get("Pos")),
        dimension: root.get_str("Dimension").map(str::to_string),
        delta: finite_vec3(read_vec3(root.get("Motion"))),
        on_ground: root.get_bool("OnGround"),
        fall_distance: root.get_double("fall_distance").filter(|v| v.is_finite()),
        fire_ticks: root.get_short("Fire").map(i32::from),
        air_supply: root.get_short("Air").map(i32::from),
        portal_cooldown: root.get_int("PortalCooldown"),
        invulnerable_time: root.get_int("invulnerable_time"),
        ticks_frozen: root.get_int("TicksFrozen"),
        health: finite_f32(root.get_float("Health")),
        absorption: finite_f32(root.get_float("AbsorptionAmount")),
        impulse_grace: root.get_int("current_impulse_context_reset_grace_time"),
        impulse_impact: finite_vec3(read_vec3(root.get("current_explosion_impact_pos"))),
        fall_flying: root.get_bool("FallFlying"),
        selected_slot: root.get_int("SelectedItemSlot"),
        sleep_timer: root.get_short("SleepTimer").map(i32::from),
        xp_progress: finite_f32(root.get_float("XpP")),
        xp_level: root.get_int("XpLevel"),
        xp_total: root.get_int("XpTotal"),
        xp_seed: root.get_int("XpSeed"),
        food_level: root.get_int("foodLevel"),
        food_tick_timer: root.get_int("foodTickTimer"),
        food_saturation: finite_f32(root.get_float("foodSaturationLevel")),
        food_exhaustion: finite_f32(root.get_float("foodExhaustionLevel")),
        gamemode: root.get_int("playerGameType"),
        previous_gamemode: root.get_int("previousPlayerGameType"),
        spawn_extra_particles_on_fall: root.get_bool("spawn_extra_particles_on_fall"),
        seen_credits: root.get_bool("seenCredits"),
        entered_nether_position: finite_vec3(read_vec3(root.get("entered_nether_pos"))),
        raid_omen_position: read_block_pos(root.get("raid_omen_position")),
        ..Saved::default()
    };
    // A dropped `Pos` leaves the join to place the player at the default spawn of the overworld, so a saved dimension that
    // belongs to the lost position (a nether player) is dropped with it.
    if s.pos.is_none() && root.get("Pos").is_some() {
        s.dimension = None;
    }
    if let Some(list) = root.get_list("Rotation") {
        let v: Vec<f32> = list.iter().filter_map(|t| t.as_f64().map(|f| f as f32)).collect();
        if let [y, x] = v[..] {
            // `Entity.load` stores the rotation through `setYRot` / `setXRot`, which discard a
            // non-finite value (the entity keeps its default) and clamp the pitch to ±90.
            s.y_rot = finite_f32(Some(y));
            s.x_rot = finite_f32(Some(x)).map(|x| (x % 360.0).clamp(-90.0, 90.0));
        }
    }
    if let Some(ab) = root.get_compound("abilities") {
        s.flying = ab.get_bool("flying");
    }
    if let Some(gp) = root.get_compound("LastDeathLocation") {
        if let (Some(dim), Some(pos)) = (gp.get_str("dimension"), read_block_pos(gp.get("pos"))) {
            s.last_death_location = Some((dim.to_string(), pos));
        }
    }
    if let Some(rc) = root.get_compound("respawn") {
        if let (Some(dim), Some(pos)) = (rc.get_str("dimension"), read_block_pos(rc.get("pos"))) {
            s.respawn = Some(SavedRespawn {
                dimension: dim.to_string(),
                pos,
                yaw: finite_f32(rc.get_float("yaw")).unwrap_or(0.0),
                pitch: finite_f32(rc.get_float("pitch")).unwrap_or(0.0),
                forced: rc.get_bool("forced").unwrap_or(false),
            });
        }
    }
    if let Some(list) = root.get_list("attributes") {
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            let Some(id) = c.get_str("id") else { continue };
            let name = id.strip_prefix("minecraft:").unwrap_or(id).to_string();
            let base = match c.get_double("base") {
                Some(v) if v.is_finite() => v,
                Some(_) => continue,
                None => 0.0,
            };
            let mut modifiers = Vec::new();
            if let Some(mods) = c.get_list("modifiers") {
                for m in mods.iter() {
                    let Some(mc) = m.as_compound() else { continue };
                    if let (Some(mid), Some(amount), Some(op)) =
                        (mc.get_str("id"), mc.get_double("amount").filter(|v| v.is_finite()), mc.get_str("operation"))
                    {
                        modifiers.push((mid.to_string(), amount, op.to_string()));
                    }
                }
            }
            s.attributes.push(AttrSaved { name, base, modifiers });
        }
    }
    if let Some(list) = root.get_list("active_effects") {
        for entry in list.iter() {
            if let Some(inst) = mc_rules::effects::parse_instance(entry) {
                s.effects.push(inst);
            }
        }
    }
    s
}

/// Set a saved attribute onto the live map: its base, then its permanent modifiers. A modifier the engine only adds as
/// transient ([`is_engine_transient_modifier`]) is dropped: saves written before the transient split carry it as
/// permanent, and its source re-applies its own transient modifier when it runs, so a permanent copy would outlive
/// the source (a Weakness 255 stuck at -1024, or a stale main-hand weapon modifier counted twice).
///
/// `AttributeMap.apply` runs on a map a fresh `ServerPlayer` owns, so the write must not
/// mark anything materialized or dirty: which attributes the entity HOLDS comes from the join tick, never from the
/// file. [`mc_rules::attributes::AttributeMap::restore_persisted`] is that non-marking form;
/// the restore is remembered as persisted instead, so the save pack keeps the entry
/// ([`attribute_is_saved`]) without the sync set growing.
fn load_attribute(map: &mut mc_rules::attributes::AttributeMap, a: &AttrSaved) {
    let mut mods = Vec::new();
    for (id, amount, op) in &a.modifiers {
        if is_engine_transient_modifier(id) {
            continue;
        }
        let Some(operation) = mc_rules::attributes::ModifierOp::from_name(op) else { continue };
        mods.push(mc_rules::attributes::AttributeModifier {
            id: id.clone(),
            amount: *amount,
            operation,
        });
    }
    map.restore_persisted(&a.name, a.base, &mods);
}

/// Set the saved values that do not affect the join literal's position or level (the caller uses `Saved::pos` and
/// `Saved::dimension` before the literal). Applied before the join packets, so the game type and the last death
/// location reach the client on `Login`.
/// `LivingEntity.readAdditionalSaveData` (1165-1171`)
/// loads attributes before clamping health; zero health means dead, not a fresh spawn.
pub fn apply(s: &Saved, p: &mut Player) {
    if let Some(v) = s.y_rot {
        p.y_rot = v;
    }
    if let Some(v) = s.x_rot {
        p.x_rot = v;
    }
    if let Some(v) = s.delta {
        p.delta = v;
    }
    if let Some(v) = s.on_ground {
        p.on_ground = v;
    }
    if let Some(v) = s.fall_distance {
        p.fall_distance = v;
    }
    if let Some(v) = s.fire_ticks {
        p.fire_ticks = v;
    }
    if let Some(v) = s.air_supply {
        p.air_supply = v;
    }
    if let Some(v) = s.portal_cooldown {
        p.portal_cooldown = v;
    }
    if let Some(v) = s.invulnerable_time {
        p.damage_cooldown_time = v;
    }
    if let Some(v) = s.ticks_frozen {
        p.ticks_frozen = v;
    }
    if let Some(v) = s.absorption {
        p.absorption = v.max(0.0);
    }
    if let Some(v) = s.impulse_grace {
        p.impulse_grace = v;
    }
    p.impulse_impact = s.impulse_impact;
    for a in &s.attributes {
        load_attribute(&mut p.attributes, a);
    }
    let max_health = p.attributes.value("max_health") as f32;
    p.health = s.health.unwrap_or(max_health).clamp(0.0, max_health);
    p.dead = p.health <= 0.0;
    if !s.effects.is_empty() {
        p.effects.clear();
        for inst in &s.effects {
            p.effects.insert(inst.effect, inst.clone());
        }
    }
    if s.fall_flying == Some(true) {
        p.shared_flag_bits |= shared_flags::FALL_FLYING;
    }
    if let Some(v) = s.selected_slot {
        p.inventory.selected = v.clamp(0, 8);
    }
    if let Some(v) = s.sleep_timer {
        p.sleep_timer = v;
    }
    if let Some(v) = s.xp_progress {
        p.xp_progress = v;
    }
    if let Some(v) = s.xp_level {
        p.xp_level = v.max(0);
    }
    if let Some(v) = s.xp_total {
        p.xp_total = v.max(0);
    }
    if let Some(v) = s.xp_seed.filter(|v| *v != 0) {
        p.enchantment_seed = v;
    }
    if let Some(v) = s.food_level {
        p.food_data.food_level = v;
    }
    if let Some(v) = s.food_tick_timer {
        p.food_data.tick_timer = v;
    }
    if let Some(v) = s.food_saturation {
        p.food_data.saturation_level = v;
    }
    if let Some(v) = s.food_exhaustion {
        p.food_data.exhaustion_level = v;
    }
    if let Some(v) = s.gamemode.filter(|g| (0..=3).contains(g)) {
        p.gamemode = v;
    }
    p.previous_gamemode = s.previous_gamemode.filter(|g| (0..=3).contains(g));
    if let Some(v) = s.spawn_extra_particles_on_fall {
        p.spawn_extra_particles_on_fall = v;
    }
    // `Abilities.load` restores `flying` as saved; the game mode then resets it wherever the mode cannot fly
    // (`GameType.updatePlayerAbilities`): creative keeps the saved value, spectator always flies, survival
    // and adventure never do.
    p.is_flying = match p.gamemode {
        GAMEMODE_CREATIVE => s.flying == Some(true),
        GAMEMODE_SPECTATOR => true,
        _ => false,
    };
    if let Some((dim, pos)) = &s.last_death_location {
        if let Ok(dimension) = dim.parse::<mc_protocol::Identifier>() {
            p.last_death_location = Some(mc_protocol::packets::play_clientbound_world::GlobalPos { dimension, pos: *pos });
        }
    }
    if let Some(v) = s.seen_credits {
        p.seen_credits = v;
    }
    p.entered_nether_position = s.entered_nether_position;
    p.raid_omen_position = s.raid_omen_position;
    if let Some(r) = &s.respawn {
        p.respawn_point = Some(crate::RespawnConfig {
            pos: r.pos,
            dimension: r.dimension.clone(),
            angle: r.yaw,
            pitch: r.pitch,
            forced: r.forced,
        });
    }
}

#[cfg(test)]
mod attribute_save_tests {
    use super::*;
    use mc_rules::attributes::{self as attrs, AttributeInstance, AttributeModifier, ModifierOp};

    const WEAKNESS: &str = "minecraft:effect.weakness";

    fn attack_inst() -> AttributeInstance {
        AttributeInstance::new(attrs::by_name("attack_damage").expect("attack_damage"))
    }

    /// Write `inst` as a save entry, then read it back through the save reader.
    fn round_trip(inst: &AttributeInstance) -> AttrSaved {
        let mut root = Compound::new();
        root.put_list("attributes", List::from_vec(vec![Tag::Compound(attribute_entry(inst))]));
        read(&root).attributes.pop().expect("one saved attribute")
    }

    /// Read `a` the way the join path does (into a fresh player map) and take its instance back out.
    fn loaded_from(a: &AttrSaved) -> AttributeInstance {
        let mut map = attrs::AttributeMap::player();
        load_attribute(&mut map, a);
        map.get(&a.name).cloned().expect("the saved attribute is in the map")
    }

    #[test]
    fn attribute_id_is_namespaced_once() {
        let def = attrs::by_name("max_health").expect("max_health");
        assert_eq!(attribute_save_id(def), "minecraft:max_health");
        let entry = attribute_entry(&AttributeInstance::new(def));
        assert_eq!(entry.get_str("id"), Some("minecraft:max_health"));
    }

    #[test]
    fn writer_saves_only_permanent_modifiers() {
        let mut inst = attack_inst();
        inst.add_transient_modifier(AttributeModifier {
            id: WEAKNESS.into(),
            amount: -1024.0,
            operation: ModifierOp::AddValue,
        });
        inst.add_permanent_modifier(AttributeModifier {
            id: "minecraft:command.boost".into(),
            amount: 2.0,
            operation: ModifierOp::AddValue,
        });
        let saved = round_trip(&inst);
        assert_eq!(
            saved.modifiers,
            vec![("minecraft:command.boost".to_string(), 2.0, "add_value".to_string())]
        );
    }

    /// A Weakness 255 player is saved while the effect runs, then loads: the effect's modifier is not in the save, so
    /// attack damage is the base value and no `minecraft:effect.*` modifier exists.
    #[test]
    fn weakness_255_does_not_survive_save_and_load() {
        let mut live = attack_inst();
        live.set_base_value(1.0);
        live.add_transient_modifier(AttributeModifier {
            id: WEAKNESS.into(),
            amount: -1024.0,
            operation: ModifierOp::AddValue,
        });
        let saved = round_trip(&live);
        let loaded = loaded_from(&saved);
        assert!(!loaded.has_modifier(WEAKNESS));
        assert_eq!(loaded.permanent_modifiers().count(), 0);
        assert_eq!(loaded.value_now(), 1.0);

        // The effect ends on the live player: the rebuilt instance has no modifier left to save or load.
        live.remove_modifier(WEAKNESS);
        assert_eq!(live.value_now(), 1.0);
        let after_expiry = round_trip(&live);
        assert!(after_expiry.modifiers.is_empty());
    }

    /// A save written before the transient split carries the effect modifier as permanent: it must load clean.
    #[test]
    fn stale_effect_modifier_in_old_save_loads_clean() {
        let stale = AttrSaved {
            name: "attack_damage".into(),
            base: 1.0,
            modifiers: vec![(WEAKNESS.into(), -1024.0, "add_value".into())],
        };
        let loaded = loaded_from(&stale);
        assert!(!loaded.has_modifier(WEAKNESS));
        assert_eq!(loaded.permanent_modifiers().count(), 0);
        assert_eq!(loaded.value_now(), 1.0);
    }

    /// A save from before the transient split carries the held sword's `minecraft:base_attack_damage`, an enchantment
    /// modifier and the sprint modifier as permanent. They are dropped on load; a `/attribute` modifier survives.
    #[test]
    fn stale_equipment_and_sprint_modifiers_in_old_save_load_clean() {
        let stale_damage = AttrSaved {
            name: "attack_damage".into(),
            base: 1.0,
            modifiers: vec![
                ("minecraft:base_attack_damage".into(), 6.0, "add_value".into()),
                ("minecraft:enchantment.sharpness/mainhand".into(), 1.0, "add_value".into()),
                ("minecraft:command.boost".into(), 2.0, "add_value".into()),
            ],
        };
        let damage = loaded_from(&stale_damage);
        assert!(!damage.has_modifier("minecraft:base_attack_damage"));
        assert!(!damage.has_modifier("minecraft:enchantment.sharpness/mainhand"));
        let kept: Vec<&str> = damage.permanent_modifiers().map(|m| m.id.as_str()).collect();
        assert_eq!(kept, vec!["minecraft:command.boost"]);
        assert_eq!(damage.value_now(), 3.0, "base 1 + the kept /attribute modifier 2");

        let stale_sprint = AttrSaved {
            name: "movement_speed".into(),
            base: 0.1,
            modifiers: vec![("minecraft:sprinting".into(), 0.3, "add_multiplied_total".into())],
        };
        let speed = loaded_from(&stale_sprint);
        assert!(!speed.has_modifier("minecraft:sprinting"));
        assert_eq!(speed.permanent_modifiers().count(), 0);
    }

    /// A vanilla-written player file carries entries beichen's tick path never
    /// materializes (`armor`/`armor_toughness` at their 0.0 supplier defaults).
    /// Loading them must not materialize (the sync set is the join tick's), but
    /// the next save must pack them again — vanilla's map holds every loaded
    /// entry — while an untouched supplier entry (`scale`) stays unpacked.
    #[test]
    fn restored_default_attributes_survive_the_save_filter() {
        let mut map = attrs::AttributeMap::player();
        for name in ["armor", "armor_toughness"] {
            let saved = AttrSaved { name: name.into(), base: 0.0, modifiers: Vec::new() };
            load_attribute(&mut map, &saved);
            let inst = map.get(name).expect("restored attribute is in the map");
            assert!(!inst.is_materialized(), "{name}: the file alone must not materialize");
            assert!(attribute_is_saved(&map, inst), "{name}: a loaded entry packs again on save");
        }
        let scale = map.get("scale").expect("supplier scale");
        assert!(!attribute_is_saved(&map, scale), "an untouched supplier entry is not packed");
        // A command-set base on an attribute the tick path never touches also
        // survives the round-trip (restored persisted, base kept).
        let health = AttrSaved { name: "max_health".into(), base: 30.0, modifiers: Vec::new() };
        load_attribute(&mut map, &health);
        let inst = map.get("max_health").expect("restored max_health");
        assert_eq!(inst.base_value(), 30.0);
        assert!(attribute_is_saved(&map, inst));
    }

    /// Saves written before the id fix carry `minecraft:minecraft:<name>`; the reader still resolves them.
    #[test]
    fn double_prefixed_attribute_id_in_old_save_still_resolves() {
        let mut entry = Compound::new();
        entry.put_str("id", "minecraft:minecraft:max_health");
        entry.put_double("base", 40.0);
        let mut root = Compound::new();
        root.put_list("attributes", List::from_vec(vec![Tag::Compound(entry)]));
        let saved = read(&root).attributes.pop().expect("one saved attribute");
        let def = attrs::by_name(&saved.name).expect("old id resolves");
        assert_eq!(def.name, "minecraft:max_health");
    }
}

/// R6-49: a save file is untrusted. Vanilla rejects a non-finite `Pos` (`Entity.load`) and its
/// rotation / motion setters discard non-finite values (`Entity.setYRot`/`setXRot`/`setDeltaMovement`), so none of
/// them can reach a live player.
#[cfg(test)]
mod untrusted_load_tests {
    use super::*;

    fn doubles(v: [f64; 3]) -> Tag {
        Tag::List(List::from_vec(v.iter().map(|d| Tag::Double(*d)).collect()))
    }

    fn floats(v: [f32; 2]) -> Tag {
        Tag::List(List::from_vec(v.iter().map(|d| Tag::Float(*d)).collect()))
    }

    #[test]
    fn a_nan_position_is_dropped_so_the_join_uses_the_default() {
        for bad in [[f64::NAN, 64.0, 0.0], [0.0, f64::NAN, 0.0], [0.0, 64.0, f64::NAN]] {
            let mut root = Compound::new();
            root.insert("Pos", doubles(bad));
            root.put_str("Dimension", "minecraft:the_nether");
            let s = read(&root);
            assert_eq!(s.pos, None, "{bad:?}");
            assert_eq!(s.dimension, None, "the lost position's dimension goes with it: {bad:?}");
        }
        let mut root = Compound::new();
        root.insert("Pos", doubles([1.0, 64.0, 2.0]));
        root.put_str("Dimension", "minecraft:the_nether");
        assert_eq!(read(&root).dimension.as_deref(), Some("minecraft:the_nether"));
        let mut root = Compound::new();
        root.put_str("Dimension", "minecraft:the_nether");
        assert_eq!(read(&root).dimension.as_deref(), Some("minecraft:the_nether"), "an absent Pos keeps the dimension");
    }

    /// `Entity.load` clamps first (`Mth.clamp(pos.x, ±3.0000512E7)`), so an infinity becomes the bound and
    /// then passes the finite check.
    #[test]
    fn an_infinite_position_is_clamped_like_entity_load() {
        let mut root = Compound::new();
        root.insert("Pos", doubles([f64::INFINITY, -f64::INFINITY, 1.0e300]));
        let pos = read(&root).pos.expect("clamped, finite");
        assert_eq!((pos.x, pos.y, pos.z), (3.0000512E7, -2.0E7, 3.0000512E7));
        let mut root = Compound::new();
        root.insert("Pos", doubles([1.5, 70.0, -2.5]));
        let pos = read(&root).pos.expect("finite");
        assert_eq!((pos.x, pos.y, pos.z), (1.5, 70.0, -2.5));
    }

    #[test]
    fn rotation_and_motion_follow_the_entity_setters() {
        let mut root = Compound::new();
        root.insert("Rotation", floats([f32::NAN, f32::NAN]));
        root.insert("Motion", doubles([0.0, f64::NAN, 0.0]));
        let s = read(&root);
        assert_eq!((s.y_rot, s.x_rot, s.delta), (None, None, None));
        let mut root = Compound::new();
        root.insert("Rotation", floats([f32::INFINITY, 170.0]));
        let s = read(&root);
        assert_eq!((s.y_rot, s.x_rot), (None, Some(90.0)), "setYRot discards inf; setXRot clamps to 90");
        let mut root = Compound::new();
        root.insert("Rotation", floats([-30.0, 45.0]));
        let s = read(&root);
        assert_eq!((s.y_rot, s.x_rot), (Some(-30.0), Some(45.0)));
    }

    /// Health, absorption, fall distance, food and xp: NaN or infinity is treated as an absent key, so the join keeps its
    /// default (full health, zero fall distance) instead of a dead-on-arrival or never-healing player.
    #[test]
    fn scalar_floats_that_are_not_finite_read_as_absent() {
        let mut root = Compound::new();
        root.put_float("Health", f32::NAN);
        root.put_float("AbsorptionAmount", f32::INFINITY);
        root.put_double("fall_distance", f64::NAN);
        root.put_float("foodSaturationLevel", f32::NAN);
        root.put_float("foodExhaustionLevel", f32::NEG_INFINITY);
        root.put_float("XpP", f32::NAN);
        let s = read(&root);
        assert_eq!(s.health, None);
        assert_eq!(s.absorption, None);
        assert_eq!(s.fall_distance, None);
        assert_eq!(s.food_saturation, None);
        assert_eq!(s.food_exhaustion, None);
        assert_eq!(s.xp_progress, None);
        let mut root = Compound::new();
        root.put_float("Health", 7.5);
        root.put_double("fall_distance", 3.25);
        let s = read(&root);
        assert_eq!((s.health, s.fall_distance), (Some(7.5), Some(3.25)));
    }

    #[test]
    fn impulse_and_nether_positions_and_the_respawn_angle_are_finite() {
        let mut root = Compound::new();
        root.insert("current_explosion_impact_pos", doubles([f64::NAN, 0.0, 0.0]));
        root.insert("entered_nether_pos", doubles([0.0, f64::INFINITY, 0.0]));
        let s = read(&root);
        assert_eq!((s.impulse_impact, s.entered_nether_position), (None, None));
        let mut rc = Compound::new();
        rc.put_str("dimension", "minecraft:overworld");
        rc.insert("pos", Tag::IntArray(vec![1, 2, 3]));
        rc.put_float("yaw", f32::NAN);
        rc.put_float("pitch", f32::INFINITY);
        let mut root = Compound::new();
        root.insert("respawn", Tag::Compound(rc));
        let r = read(&root).respawn.expect("respawn read");
        assert_eq!((r.yaw, r.pitch), (0.0, 0.0));
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn read_filters_non_finite_attribute_base_and_modifier_amounts() {
        let mut root = Compound::new();
        let mut bad_attr = Compound::new();
        bad_attr.insert("id", Tag::String("minecraft:max_health".into()));
        bad_attr.insert("base", Tag::Double(f64::INFINITY));

        let mut good_attr = Compound::new();
        good_attr.insert("id", Tag::String("minecraft:attack_damage".into()));
        good_attr.insert("base", Tag::Double(2.0));
        let mut bad_mod = Compound::new();
        bad_mod.insert("id", Tag::String("test:inf".into()));
        bad_mod.insert("amount", Tag::Double(f64::NAN));
        bad_mod.insert("operation", Tag::String("add_value".into()));
        let mut ok_mod = Compound::new();
        ok_mod.insert("id", Tag::String("test:ok".into()));
        ok_mod.insert("amount", Tag::Double(1.5));
        ok_mod.insert("operation", Tag::String("add_value".into()));
        good_attr.insert("modifiers", Tag::List(List::from_vec(vec![Tag::Compound(bad_mod), Tag::Compound(ok_mod)])));

        root.insert("attributes", Tag::List(List::from_vec(vec![Tag::Compound(bad_attr), Tag::Compound(good_attr)])));
        let saved = read(&root);
        assert_eq!(saved.attributes.len(), 1);
        assert_eq!(saved.attributes[0].name, "attack_damage");
        assert_eq!(saved.attributes[0].modifiers.len(), 1);
        assert_eq!(saved.attributes[0].modifiers[0].0, "test:ok");
    }
}
