#[allow(unused_imports)]
use rustc_hash::FxHashMap;

#[allow(unused_imports)]
use mc_ai::brain::{MemoryModuleType, MemoryValue};
#[allow(unused_imports)]
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, Vec3};
#[allow(unused_imports)]
use mc_loot::{
    base_experience_reward, DamageSourceInfo, EntityEquipment, EntityFlagsState,
    EntityInfo, EquippedItem, LootContext,
};
#[allow(unused_imports)]
use mc_physics::{BlockGetter, Kinematics, StepKind};
#[allow(unused_imports)]
use mc_protocol::item::ItemStack;
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput};
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant;
#[allow(unused_imports)]
use rand::Rng;

#[allow(unused_imports)]
use beichen_combat::health::{self, McRand};
#[allow(unused_imports)]
use beichen_player::Player;
#[allow(unused_imports)]
use beichen_player::conn::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::living::{MobData, MobVariant};
#[allow(unused_imports)]
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt};
#[allow(unused_imports)]
use beichen_player::entity::store::{EntData, NonPlayerEntity, PhysicsWorld};
#[allow(unused_imports)]
use beichen_state::features::Feature;
#[allow(unused_imports)]
use beichen_state::level::{Level, LevelId};
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::LevelAccess as _;

#[allow(unused_imports)]
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::MobOps as _;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// M1: Paper entity activation range
// ---------------------------------------------------------------------------

/// Paper `ActivationType` (`.paper/paper-server/src/main/java/io/papermc/paper/entity/activation/ActivationType`).
///
/// The order below *is* the classification order of
/// `ActivationType.activationTypeFor` (first match wins): `WATER`
/// (`WaterAnimal || AgeableWaterCreature || AbstractNautilus`) → `VILLAGER`
/// (`Villager`) → `FLYING_MONSTER` (`Ghast || Phantom`) → `RAIDER`
/// (`Raider`) → `MONSTER` (`Enemy`) → `ANIMAL` (`PathfinderMob ||
/// AmbientCreature`) → `MISC`.
pub use beichen_state::entity_util::ActivationType;

/// `ActivationType.activationTypeFor` (`ActivationType`; the
/// 26.3 `io/papermc/paper/entity/activation/ActivationType.class` bytecode
/// runs the same `instanceof` chain) keyed by the `minecraft:entity_type`
/// registry name.
///
/// One classification, two consumers: the activation range
/// (`ActivationRange.activateEntities`) and the Spigot tracking range
/// (`TrackingRange.getEntityTrackingRange` switches on
/// `entity.activationType` and then splits `MISC` three ways). A mob reaches
/// it through [`activation_type_for`]. Every registry name outside the chain
/// is `MISC`, exactly Java's fallback (an arrow, TNT, a `Marker`, a
/// `Mannequin`), so each arm below is the whole bucket — an omission shows up
/// as the `Misc` tracking range, which is what `ear_tests` sweeps for.
///
/// The bucket order *is* the Java test order: first match wins.
pub fn activation_type_for_type(entity_type: &str) -> ActivationType {
    use ActivationType::*;
    match entity_type {
        // Step 1: `WaterAnimal` (`WaterAnimal`), `AgeableWaterCreature`
        // (`AgeableWaterCreature`), `AbstractNautilus`
        // (`AbstractNautilus`; `Nautilus` and
        // `ZombieNautilus` both extend it).
        "minecraft:cod" | "minecraft:dolphin" | "minecraft:glow_squid" | "minecraft:nautilus" |
        "minecraft:pufferfish" | "minecraft:salmon" | "minecraft:squid" | "minecraft:tadpole" |
        "minecraft:tropical_fish" | "minecraft:zombie_nautilus" => Water,
        // Step 2: `Villager` (`Villager`). The wandering trader is an
        // `AbstractVillager`, NOT a `Villager` (`WanderingTrader`) —
        // it falls through to ANIMAL below with the rest of `PathfinderMob`.
        "minecraft:villager" => Villager,
        // Step 3: `Ghast || Phantom` (`Ghast`, `Phantom`).
        // `HappyGhast extends Animal` (`HappyGhast`) — NOT a Ghast;
        // the registry name lies and it is ANIMAL below.
        "minecraft:ghast" | "minecraft:phantom" => FlyingMonster,
        // Step 4: `Raider` (`Raider`), tested BEFORE `Enemy` — every
        // raider is also `Monster`/`Enemy` via `PatrollingMonster`.
        "minecraft:evoker" | "minecraft:illusioner" | "minecraft:pillager" | "minecraft:ravager" |
        "minecraft:vindicator" | "minecraft:witch" => Raider,
        // Step 5: `Enemy` (`Enemy`). `Monster extends PathfinderMob
        // implements Enemy` (`Monster`), so every monster subclass is
        // both and `Enemy` wins; Slime/MagmaCube (`Slime`,
        // `MagmaCube`), Hoglin (`Hoglin`) and Shulker
        // (`Shulker`) implement `Enemy` directly off the
        // Animal/AbstractGolem chains; Piglin/PiglinBrute go through
        // `AbstractPiglin` (`AbstractPiglin`). 26.3's `Parched` is an
        // `AbstractSkeleton` (`Parched`); `SulfurCube` is NOT an
        // `Enemy` (`SulfurCube` implements only `Bucketable,
        // Shearable`) and is ANIMAL below. `EnderDragon extends Mob
        // implements Enemy` (`EnderDragon`) — MONSTER for the
        // activation range, though `TrackingRange` short-circuits it to
        // `serverViewDistance << 4` before the activation-type switch.
        "minecraft:ender_dragon" | "minecraft:blaze" | "minecraft:bogged" |
        "minecraft:breeze" | "minecraft:cave_spider" | "minecraft:creaking" |
        "minecraft:creeper" | "minecraft:drowned" |
        "minecraft:elder_guardian" | "minecraft:enderman" | "minecraft:endermite" |
        "minecraft:frostbite" |
        "minecraft:giant" | "minecraft:guardian" | "minecraft:hoglin" | "minecraft:husk" |
        "minecraft:magma_cube" | "minecraft:parched" | "minecraft:piglin" |
        "minecraft:piglin_brute" | "minecraft:shulker" | "minecraft:silverfish" |
        "minecraft:skeleton" | "minecraft:slime" | "minecraft:spider" | "minecraft:stray" |
        "minecraft:vex" | "minecraft:warden" | "minecraft:wither" | "minecraft:wither_skeleton" |
        "minecraft:zoglin" | "minecraft:zombie" | "minecraft:zombie_villager" |
        "minecraft:zombified_piglin" => Monster,
        // Step 6: `PathfinderMob` (`PathfinderMob`) or
        // `AmbientCreature` (`AmbientCreature`, the bat) — the animals,
        // golems, horses, `Allay` (`Allay`), the wandering trader and
        // `SulfurCube` (`AbstractCubeMob extends AgeableMob`,
        // `AbstractCubeMob`).
        "minecraft:allay" | "minecraft:armadillo" | "minecraft:axolotl" | "minecraft:bat" |
        "minecraft:bee" | "minecraft:camel" | "minecraft:camel_husk" | "minecraft:cat" |
        "minecraft:chicken" | "minecraft:copper_golem" | "minecraft:cow" | "minecraft:donkey" |
        "minecraft:fox" | "minecraft:frog" | "minecraft:goat" | "minecraft:happy_ghast" |
        "minecraft:horse" | "minecraft:iron_golem" | "minecraft:llama" | "minecraft:mooshroom" |
        "minecraft:mule" | "minecraft:ocelot" | "minecraft:panda" | "minecraft:parrot" |
        "minecraft:pig" | "minecraft:polar_bear" | "minecraft:rabbit" | "minecraft:sheep" |
        "minecraft:skeleton_horse" | "minecraft:sniffer" | "minecraft:snow_golem" |
        "minecraft:strider" | "minecraft:sulfur_cube" | "minecraft:trader_llama" |
        "minecraft:turtle" | "minecraft:wandering_trader" | "minecraft:wolf" |
        "minecraft:zombie_horse" => Animal,
        // Not `Enemy`, not `PathfinderMob`: projectiles, vehicles, `Display`
        // entities, `Marker` and `Mannequin` (`Avatar extends LivingEntity`,
        // `Avatar`).
        _ => Misc,
    }
}

/// `ActivationType.activationTypeFor` for a modelled mob — its entity type's
/// bucket ([`activation_type_for_type`]), so the activation range and the
/// tracking range cannot drift apart.
pub fn activation_type_for(mob: &MobData) -> ActivationType {
    activation_type_for_type(mob.type_name())
}

/// The `entity-activation-range` knobs `activateEntities` /
/// `checkEntityImmunities` read, unwrapped once per level tick (Paper reads
/// `world.spigotConfig` per call).
#[derive(Clone, Copy)]
#[allow(dead_code)] // The villager arms read `server.level_knobs(level)` directly.
pub(crate) struct ActivationKnobs {
    animals: i32,
    monsters: i32,
    raiders: i32,
    misc: i32,
    water: i32,
    villagers: i32,
    flying_monsters: i32,
    wake_up_inactive_animals_max_per_tick: i32,
    wake_up_inactive_animals_every: i32,
    wake_up_inactive_animals_for: i32,
    wake_up_inactive_monsters_max_per_tick: i32,
    wake_up_inactive_monsters_every: i32,
    wake_up_inactive_monsters_for: i32,
    wake_up_inactive_villagers_max_per_tick: i32,
    wake_up_inactive_villagers_every: i32,
    wake_up_inactive_villagers_for: i32,
    wake_up_inactive_flying_max_per_tick: i32,
    wake_up_inactive_flying_every: i32,
    wake_up_inactive_flying_for: i32,
    villagers_work_immunity_after: i32,
    villagers_work_immunity_for: i32,
    villagers_active_for_panic: bool,
    tick_inactive_villagers: bool,
    ignore_spectators: bool,
}

impl ActivationKnobs {
    fn from_knobs(knobs: &beichen_paper::Knobs) -> Self {
        let r = &knobs.spigot.entity_activation_range;
        Self {
            animals: r.animals,
            monsters: r.monsters,
            raiders: r.raiders,
            misc: r.misc,
            water: r.water,
            villagers: r.villagers,
            flying_monsters: r.flying_monsters,
            wake_up_inactive_animals_max_per_tick: r.wake_up_inactive_animals_max_per_tick,
            wake_up_inactive_animals_every: r.wake_up_inactive_animals_every,
            wake_up_inactive_animals_for: r.wake_up_inactive_animals_for,
            wake_up_inactive_monsters_max_per_tick: r.wake_up_inactive_monsters_max_per_tick,
            wake_up_inactive_monsters_every: r.wake_up_inactive_monsters_every,
            wake_up_inactive_monsters_for: r.wake_up_inactive_monsters_for,
            wake_up_inactive_villagers_max_per_tick: r.wake_up_inactive_villagers_max_per_tick,
            wake_up_inactive_villagers_every: r.wake_up_inactive_villagers_every,
            wake_up_inactive_villagers_for: r.wake_up_inactive_villagers_for,
            wake_up_inactive_flying_max_per_tick: r.wake_up_inactive_flying_max_per_tick,
            wake_up_inactive_flying_every: r.wake_up_inactive_flying_every,
            wake_up_inactive_flying_for: r.wake_up_inactive_flying_for,
            villagers_work_immunity_after: r.villagers_work_immunity_after,
            villagers_work_immunity_for: r.villagers_work_immunity_for,
            villagers_active_for_panic: r.villagers_active_for_panic,
            tick_inactive_villagers: r.tick_inactive_villagers,
            ignore_spectators: r.ignore_spectators,
        }
    }

    /// `SpigotWorldConfig.animalActivationRange` for the entity's
    /// `ActivationType`.
    fn range(&self, t: ActivationType) -> i32 {
        match t {
            ActivationType::Water => self.water,
            ActivationType::FlyingMonster => self.flying_monsters,
            ActivationType::Villager => self.villagers,
            ActivationType::Monster => self.monsters,
            ActivationType::Animal => self.animals,
            ActivationType::Raider => self.raiders,
            ActivationType::Misc => self.misc,
        }
    }
}

/// `ActivationRange.activateEntities(world)` —
/// `0005-Entity-Activation-Range-2.0.patch`'s `ServerLevel` hunk, run
/// once per level tick right before the entity loop.
///
/// * pays one token into each wake-up budget (`Math.min(x + 1, cap)`);
/// * `maxRange` = the largest configured range, clamped to
///   `(simulationDistance << 4) - 8` blocks (the entity query box every
///   category box must fit inside);
/// * per player: stamps `player.activatedTick = currentTick`, skips
///   spectators when `ignore-spectators`, then activates every entity in the
///   player's `maxRange` box whose on-category
///   `player.getBoundingBox().inflate(range, worldHeight, range)` box
///   intersects the entity box.
///
/// The port keeps the 97f2971 cell index for the scan: entities are bucketed
/// per tick and each player only visits the cells its box overlaps (instead
/// of Paper's per-player `getEntities` query over the box).
pub fn activate_entities(server: &mut beichen_state::ServerState, level: LevelId) {
    let lk = server.level_knobs(level);
    if lk.base == beichen_paper::KnobBase::Vanilla {
        return;
    }
    let k = ActivationKnobs::from_knobs(lk);
    // Per-tick budgets refill by one (capped), then every wake-up consumes one.
    {
        let w = &mut server.level_mut(level).ear_wakeup;
        w.animals = (w.animals + 1).min(k.wake_up_inactive_animals_max_per_tick);
        w.villagers = (w.villagers + 1).min(k.wake_up_inactive_villagers_max_per_tick);
        w.monsters = (w.monsters + 1).min(k.wake_up_inactive_monsters_max_per_tick);
        w.flying = (w.flying + 1).min(k.wake_up_inactive_flying_max_per_tick);
    }
    let sim = server.core().config.simulation_distance;
    let mut max_range = k
        .monsters
        .max(k.animals)
        .max(k.raiders)
        .max(k.misc)
        .max(k.flying_monsters)
        .max(k.water)
        .max(k.villagers);
    max_range = max_range.min(sim.wrapping_shl(4).wrapping_sub(8));
    ensure_activation_mobs(server, level);
    ensure_activation_players(server, level);
    // One candidate buffer for the whole tick: cleared per player, so the
    // activation pass does not allocate per player.
    let mut found: Vec<i32> = Vec::new();
    for pi in 0..server.mob_ai().act_players.len() {
        // Read a copy so `server` is free for `activate_entity`.
        let peid = server.mob_ai().act_players[pi].eid;
        // `if (config.ignoreSpectatorActivation && player.isSpectator())
        // continue;` (`player.activatedTick = currentTick` precedes it).
        let skip_player = {
            let p = match server.players().players.get(&peid) {
                Some(p) => p,
                None => continue,
            };
            if p.level != level {
                continue;
            }
            k.ignore_spectators && p.gamemode == beichen_player::GAMEMODE_SPECTATOR
        };
        if skip_player || max_range <= 0 {
            continue;
        }
        let Some((px, pz)) = server.players().players.get(&peid).map(|p| (p.pos.x, p.pos.z)) else {
            continue;
        };
        // `world.getEntities((Entity) null, ActivationRange.maxBB, e -> true)`
        // — the port's cell index walks only the cells the max-range box
        // overlaps and re-checks the live entity (it may have despawned
        // within the tick). The scan uses the max-range box for every
        // category; the per-category inflation is applied in
        // `activate_entity`'s box test below.
        let hw = max_range as f64 + ACT_PLAYER_HALF_WIDTH;
        found.clear();
        if act_cells_for(px - hw, px + hw, pz - hw, pz + hw) <= 256 {
            let (x0, x1) = (act_cell(px - hw), act_cell(px + hw));
            let (z0, z1) = (act_cell(pz - hw), act_cell(pz + hw));
            for cx in x0..=x1 {
                for cz in z0..=z1 {
                    collect_act_mobs_in_cell(server, level, (cx, cz), px, pz, hw, &mut found);
                }
            }
        } else {
            collect_act_mobs_linear(server, level, px, pz, hw, &mut found);
        }
        for &eid in &found {
            activate_entity(server, eid, (px, pz), &k);
        }
    }
}

/// `ActivationRange.activateEntity(entity)` for one entity the player's
/// max-range box found.
///
/// `defaultActivationState` is `initializeEntityActivationState`
/// (`0005-Entity-Activation-Range-2.0.patch`): any category range `<= 0`
/// exempts the whole category. Java computes it once in the `Entity`
/// constructor; the port computes it on the first activation pass (the knob
/// set is constant for the server's lifetime, so the two agree after the
/// entity's first tick).
pub(crate) fn activate_entity(server: &mut beichen_state::ServerState, eid: i32, player: (f64, f64), k: &ActivationKnobs) {
    let now = server.core().tick_count as i64;
    let Some(e) = server.entity_of_mut(eid) else { return };
    let (mx, mz) = (e.pos.x, e.pos.z);
    let EntData::Mob(mob) = &mut e.data else { return };
    // `if (MinecraftServer.currentTick > entity.activatedTick)` — an entity
    // already granted this tick (or immune until later) is left alone.
    if now <= mob.activated_tick {
        return;
    }
    let range = k.range(activation_type_for(mob));
    if !mob.default_activation_state {
        mob.default_activation_state = range <= 0;
    }
    if mob.default_activation_state {
        mob.activated_tick = now;
        return;
    }
    // `if (entity.activationType.boundingBox.intersects(entity.getBoundingBox()))`:
    // the category box is the player box inflated by the category's range.
    let (w, _) = mob.dims();
    let h = range as f64 + ACT_PLAYER_HALF_WIDTH;
    if act_box_hits_mob(player.0, player.1, h, mx, mz, w as f64 / 2.0) {
        mob.activated_tick = now;
    }
}

/// Paper's `box.intersects(entity box)` in x/z: `h` is the box's inflated
/// half-extent around the player, `(mx, mz)` the entity centre and `mhw` its
/// half-width. The vertical inflation is the whole world height, so only x/z
/// can separate the boxes.
pub(crate) fn act_box_hits_mob(px: f64, pz: f64, h: f64, mx: f64, mz: f64, mhw: f64) -> bool {
    px + h > mx - mhw && px - h < mx + mhw && pz + h > mz - mhw && pz - h < mz + mhw
}

/// `player.getBoundingBox().inflate(range, worldHeight, range)` against a
/// store mob's box; `h` is the inflated half-extent (see [`act_box_hits_mob`]).
pub(crate) fn act_mob_in_box(server: &beichen_state::ServerState, level: LevelId, am: ActMob, px: f64, pz: f64, h: f64) -> bool {
    let Some(e) = server.level(level).entities.get(am.eid) else {
        return false;
    };
    if e.level != level {
        return false;
    }
    let EntData::Mob(mob) = &e.data else { return false };
    let (w, _) = mob.dims();
    act_box_hits_mob(px, pz, h, e.pos.x, e.pos.z, w as f64 / 2.0)
}

/// The mobs bucketed at one cell, filtered by [`act_mob_in_box`].
pub(crate) fn collect_act_mobs_in_cell(
    server: &beichen_state::ServerState,
    level: LevelId,
    cell: (i32, i32),
    px: f64,
    pz: f64,
    h: f64,
    out: &mut Vec<i32>,
) {
    let (start, end) = {
        let a = &server.mob_ai().act_mobs;
        let s = a.partition_point(|m| m.cell < cell);
        (s, a.partition_point(|m| m.cell <= cell))
    };
    for i in start..end {
        let am = server.mob_ai().act_mobs[i];
        if act_mob_in_box(server, level, am, px, pz, h) {
            out.push(am.eid);
        }
    }
}

/// The linear fallback for a pathological range (more than 16×16 cells).
pub(crate) fn collect_act_mobs_linear(
    server: &beichen_state::ServerState,
    level: LevelId,
    px: f64,
    pz: f64,
    h: f64,
    out: &mut Vec<i32>,
) {
    for i in 0..server.mob_ai().act_mobs.len() {
        let am = server.mob_ai().act_mobs[i];
        if act_mob_in_box(server, level, am, px, pz, h) {
            out.push(am.eid);
        }
    }
}

/// Cells a box spans, saturating (a pathological range must not overflow).
pub(crate) fn act_cells_for(min_x: f64, max_x: f64, min_z: f64, max_z: f64) -> i64 {
    let nx = i64::from(act_cell(max_x).saturating_sub(act_cell(min_x))) + 1;
    let nz = i64::from(act_cell(max_z).saturating_sub(act_cell(min_z))) + 1;
    nx.saturating_mul(nz)
}

/// `Level.getEntities(this, aabb)` over the per-tick activation cell index
/// (the `EntitySectionStorage` analogue): `visit` sees every store mob of
/// `level` whose indexed cell intersects the `lo..hi` box (the caller keeps
/// its own box/liveness test). Allocation-free — binary searches over the
/// cell-sorted `act_mobs` buckets (`collect_act_mobs_in_cell`'s walk).
pub fn visit_store_mobs_in_box(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    lo: Vec3,
    hi: Vec3,
    mut visit: impl FnMut(i32),
) {
    ensure_activation_mobs(server, level);
    let (min_cx, max_cx) = (act_cell(lo.x), act_cell(hi.x));
    let (min_cz, max_cz) = (act_cell(lo.z), act_cell(hi.z));
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            let cell = (cx, cz);
            let (start, end) = {
                let a = &server.mob_ai().act_mobs;
                let s = a.partition_point(|m| m.cell < cell);
                (s, a.partition_point(|m| m.cell <= cell))
            };
            for i in start..end {
                visit(server.mob_ai().act_mobs[i].eid);
            }
        }
    }
}

/// `Level.getEntities(this, aabb)` over the non-mob hit index: every end
/// crystal, armour stand and interaction whose indexed cell intersects the
/// `lo..hi` box. Same walk as [`visit_store_mobs_in_box`].
pub fn visit_store_hit_entities_in_box(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    lo: Vec3,
    hi: Vec3,
    mut visit: impl FnMut(i32),
) {
    ensure_activation_mobs(server, level);
    let (min_cx, max_cx) = (act_cell(lo.x), act_cell(hi.x));
    let (min_cz, max_cz) = (act_cell(lo.z), act_cell(hi.z));
    for cx in min_cx..=max_cx {
        for cz in min_cz..=max_cz {
            let cell = (cx, cz);
            let (start, end) = {
                let a = &server.mob_ai().hit_entities;
                let s = a.partition_point(|m| m.cell < cell);
                (s, a.partition_point(|m| m.cell <= cell))
            };
            for i in start..end {
                visit(server.mob_ai().hit_entities[i].eid);
            }
        }
    }
}

/// Build the activation index for `level` once per tick — every store mob
/// with its cell, sorted by cell. The activation pass (`activate_entities`)
/// visits it per player; nothing else reads it.
pub(crate) fn ensure_activation_mobs(server: &mut beichen_state::ServerState, level: LevelId) {
    let tick = server.core().tick_count;
    let beichen_state::domains::WorldSet { levels, mob_ai, .. } = server.worlds_mut();
    let mob_ai = mob_ai.get_mut::<MobAiScratch>().expect("MobAiScratch");
    let li = level.0 as usize;
    if mob_ai.act_level == level.0 && mob_ai.act_tick == tick {
        return;
    }
    mob_ai.act_level = level.0;
    mob_ai.act_tick = tick;
    mob_ai.act_mobs.clear();
    mob_ai.hit_entities.clear();
    for e in levels[li].entities.iter() {
        let cell = (act_cell(e.pos.x), act_cell(e.pos.z));
        match &e.data {
            EntData::Mob(_) => mob_ai.act_mobs.push(ActMob { cell, eid: e.eid }),
            EntData::Crystal(_) | EntData::ArmorStand { .. } | EntData::Interaction { .. } => {
                mob_ai.hit_entities.push(ActMob { cell, eid: e.eid });
            }
            _ => {}
        }
    }
    mob_ai.act_mobs.sort_unstable_by_key(|m| m.cell);
    mob_ai.hit_entities.sort_unstable_by_key(|m| m.cell);
}

/// The `checkIfActive` decision that governs `eid`'s tick this tick. Paper's
/// `tickNonPassenger` decides for a top-level entity and `tickPassenger`
/// hands that decision to every passenger, so a rider follows its root
/// vehicle. A root that is not a mob (a player, boat, minecart, …) is not
/// EAR-gated in this port (see the module note), so it is always active.
pub(crate) fn ear_tick_active(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> bool {
    let mut root = eid;
    for _ in 0..RIDE_CHAIN_LIMIT {
        match beichen_gameplay_world::passengers::vehicle_of(server, root) {
            Some(v) => root = v,
            None => break,
        }
    }
    let is_mob = matches!(server.entity_of(root).map(|e| &e.data), Some(EntData::Mob(_)));
    !is_mob || ear_check_if_active(server, root, level)
}

/// Bound on the vehicle walk in [`ear_tick_active`]: real ride chains are a
/// few links, and a corrupt link must not hang the tick.
pub(crate) const RIDE_CHAIN_LIMIT: usize = 16;

/// [`ear_decide`] memoized per tick (`MobData::ear_checked_tick`): a rider's
/// tick and its root's tick both ask, and the 1-in-20 probe (with its
/// `checkEntityImmunities` side effects) must run once per tick.
pub(crate) fn ear_check_if_active(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> bool {
    ear_check_if_active_with_tick_offset(server, eid, level, 0)
}

/// Pre-evaluate [`ear_check_if_active`] in Stage 0 before Pass 1 bumps
/// `Entity::tickCount` by 1 so mobs exiting the 200-tick grace on this tick
/// run the exact same 1-in-20 immunity/temporary-active probe as the serial path.
pub(crate) fn ear_check_if_active_pre_bump(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> bool {
    ear_check_if_active_with_tick_offset(server, eid, level, 1)
}

fn ear_check_if_active_with_tick_offset(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: LevelId,
    tick_offset: i32,
) -> bool {
    // A vanilla knob base has every range `0`: `defaultActivationState`
    // would make everything always-active anyway, but skip the whole pass
    // so the port reads exactly like the M0 baseline.
    if server.level_knobs(level).base == beichen_paper::KnobBase::Vanilla {
        return true;
    }
    let now = server.core().tick_count as i64;
    if let Some(e) = server.entity_of(eid) {
        if let EntData::Mob(mob) = &e.data {
            if mob.ear_checked_tick == now {
                return mob.ear_checked_active;
            }
        }
    }
    let active = ear_decide_with_offset(server, eid, now, level, tick_offset);
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.ear_checked_tick = now;
            mob.ear_checked_active = active;
        }
    }
    active
}

/// Paper `ActivationRange.checkIfActive(entity)` plus Purpur's
/// `squidImmuneToEAR` line
/// (`.purpur/.../activation/ActivationRange` at `checkIfActive`).
///
/// Order (`0005-Entity-Activation-Range-2.0.patch`):
/// 1. `FireworkRocketEntity`, and `ItemEntity` every 4th
///    `(tickCount + id)` — always tick. The port's fireworks and item
///    entities are not gated by EAR (see the module note on non-mob
///    entities), so this arm is mob-unreachable.
/// 2. `defaultActivationState || tickCount < 200 || !isAlive() ||
///    (portalProcess != null && !hasExpired) || portalCooldown > 0` —
///    brand-new, dead or portal-transitioning entities always tick.
/// 3. a mob leashed to a player always ticks.
/// 4. else active iff `activatedTick >= currentTick`; otherwise, on the
///    1-in-20 `(currentTick - activatedTick - 1) % 20 == 0` cadence,
///    `checkEntityImmunities` decides the next wake-up (granting `immunity`
///    ticks when `>= 0`, or running one `isTemporarilyActive` tick when `-1`).
/// The `checkIfActive` body for one mob at tick `now`.
pub(crate) fn ear_decide_with_offset(
    server: &mut beichen_state::ServerState,
    eid: i32,
    now: i64,
    level: LevelId,
    tick_offset: i32,
) -> bool {
    let (default_state, tick_count, alive, activated, portal_cooldown, squid_immune) = {
        let Some(e) = server.entity_of(eid) else { return true };
        let EntData::Mob(mob) = &e.data else { return true };
        (
            mob.default_activation_state,
            e.tick_count().saturating_add(tick_offset),
            !mob.living.dead && mob.living.health > 0.0,
            mob.activated_tick,
            e.portal_cooldown,
            server.level_knobs(level).purpur.squid_immune_to_ear
                && matches!(mob.variant, MobVariant::Squid { .. } | MobVariant::GlowSquid { .. }),
        )
    };
    if squid_immune {
        return true;
    }
    // `entity.defaultActivationState || entity.tickCount < 20 * 10 ||
    // !entity.isAlive() || portal || portalCooldown > 0`.
    if default_state || tick_count < 20 * 10 || !alive || portal_cooldown > 0 {
        return true;
    }
    // `entity instanceof Mob mob && mob.getLeashHolder() instanceof Player`.
    let leashed_to_player = {
        let Some(e) = server.entity_of(eid) else { return true };
        let EntData::Mob(mob) = &e.data else { return true };
        match mob.leash.as_ref().and_then(|l| l.holder) {
            Some(beichen_player::entity::leash::LeashHolder::Entity(h)) => {
                server.players().players.contains_key(&h)
            }
            _ => false,
        }
    };
    if leashed_to_player {
        return true;
    }
    // `boolean isActive = entity.activatedTick >= MinecraftServer.currentTick;
    //  entity.isTemporarilyActive = false;` then the 1-in-20 probe with
    // `checkEntityImmunities`. Both branches of the probe make the entity
    // active for this tick (`isActive = true`).
    let (new_activated_tick, temporarily_active) =
        ear_active_decision(now, activated, || ear_check_entity_immunities(server, eid, level));
    if let Some(tick) = new_activated_tick {
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                mob.activated_tick = tick;
            }
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.is_temporarily_active = temporarily_active;
        }
    }
    new_activated_tick.is_some() || activated >= now || temporarily_active
}

/// The pure core of `checkIfActive` after the grace/portal/leash arms
/// (`0005-Entity-Activation-Range-2.0.patch`): "is this entity active this
/// tick?", plus the `activatedTick` writes the caller must apply.
///
/// * `activated >= now` → active (no write);
/// * otherwise, only on the `(now - activated - 1) % 20 == 0` cadence, the
///   probe runs `check_immunities()`: `>= 0` → active and
///   `activatedTick = now + immunity`; `-1` → active for this tick only with
///   `isTemporarilyActive = true`;
/// * off-cadence → inactive.
///
/// `check_immunities` runs only inside the cadence window, exactly as the
/// Java does (the budget-consuming wake-up pass must not run per tick).
pub(crate) fn ear_active_decision(
    now: i64,
    activated: i64,
    mut check_immunities: impl FnMut() -> i64,
) -> (Option<i64>, bool) {
    if activated >= now {
        return (None, false);
    }
    if (now - activated - 1) % 20 == 0 {
        let immunity = check_immunities();
        if immunity >= 0 {
            return (Some(now + immunity), false);
        }
        return (None, true);
    }
    (None, false)
}

/// `ActivationRange.checkEntityImmunities(entity)` — the number of ticks of
/// immunity to grant, `-1` for none. The wake-up budget is consulted first
/// (it consumes a token even when the later checks would wake the entity
/// anyway), then the rule chain in the patch's order.
pub(crate) fn ear_check_entity_immunities(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) -> i64 {
    let now = server.core().tick_count as i64;
    let inactive_wakeup = {
        // Read the two inputs before the mutable budget call (the entity
        // borrow must end first).
        let (activated_tick, t) = {
            let Some(e) = server.entity_of(eid) else { return -1 };
            let EntData::Mob(mob) = &e.data else { return -1 };
            (mob.activated_tick, activation_type_for(mob))
        };
        ear_check_inactive_wakeup(server, level, activated_tick, t)
    };
    if inactive_wakeup > -1 {
        return inactive_wakeup;
    }
    // `entity.getRemainingFireTicks() > 0` → 2.
    let burning = server
        .entity_of(eid)
        .map(|e| e.remaining_fire_ticks > 0)
        .unwrap_or(false);
    if burning {
        return 2;
    }
    let (
        activated_immunity_tick,
        activated,
        on_ground,
        speed_sqr,
        hurt_time,
        has_effects,
        has_target,
        on_climbable,
        jumping,
        type_name,
    ) = {
        let Some(e) = server.entity_of(eid) else { return -1 };
        let EntData::Mob(mob) = &e.data else { return -1 };
        (
            mob.activated_immunity_tick,
            mob.activated_tick,
            e.on_ground,
            e.vel.x * e.vel.x + e.vel.z * e.vel.z,
            mob.living.hurt_time,
            !mob.living.effects.is_empty(),
            mob.ai.state.target.is_some(),
            spider::on_climbable(mob).unwrap_or(false),
            mob.ai.state.jumping,
            mob.type_name(),
        )
    };
    // `entity.activatedImmunityTick >= MinecraftServer.currentTick` → 1
    // (piston pushes and hopper carts stamp it via `immunize()`).
    if activated_immunity_tick >= now {
        return 1;
    }
    let inactive_for = now - activated;
    // Paper entity activation range:
    // `entity.activationType != WATER && entity.isInWater() && entity.isPushedByFluid()` → 100.
    // `isInWater` is the feet fluid state (`state.in_water`); `isPushedByFluid` is
    // `fluid_push::mob_pushed_by_fluid`, the same overrides the fluid push pass applies.
    let water_immune = server.entity_of(eid).is_some_and(|e| match &e.data {
        EntData::Mob(m) => {
            !matches!(activation_type_for(m), ActivationType::Water)
                && m.ai.state.in_water
                && beichen_gameplay_world::fluid_push::mob_pushed_by_fluid(m.type_name())
        }
        _ => false,
    });
    if water_immune {
        return 100;
    }
    // `!entity.onGround() || deltaMovement.horizontalDistanceSqr() >
    //  9.999999747378752E-6` → 100.
    if !on_ground || speed_sqr > 9.999999747378752e-6 {
        return 100;
    }
    // `if (!(entity instanceof AbstractArrow arrow)) { if (!onGround &&
    // !flies) return 10; } else if (!arrow.isInGround()) return 1;` — the
    // outer `!onGround` arm is unreachable after the check above; arrows are
    // not EAR-gated in the port (non-mob entities), so nothing remains here.
    // `if (entity instanceof LivingEntity living) { ... }` — every store
    // mob is a LivingEntity.
    {
        // `living.blockPosition().equals(living.getLastClimbablePos()) ||
        //  living.jumping || living.hurtTime > 0 ||
        //  !living.activeEffects.isEmpty() || living.isFreezing()` → 1.
        // The port has no `lastClimbablePos` (the spider family's synched
        // climb flag stands in; non-spiders are never climbing).
        if on_climbable || jumping || hurt_time > 0 || has_effects {
            return 1;
        }
        // `entity instanceof Mob mob && mob.getTarget() != null` → 20.
        if has_target {
            return 20;
        }
        // `entity instanceof Bee bee` — `bee.getMovingTarget()` is the
        // `MoveToBlockGoal`'s `blockPos`; an angry bee, or one whose moving
        // target is its hive or saved flower, → 20. The port's bee goals
        // store `hive_pos`/`flower_pos` only, so the target comparison is
        // replaced by "the bee has a hive or flower to return to" while
        // angry — the closest available signal (flagged in the port note).
        let bee_immune = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => match &mob.variant {
                MobVariant::Bee { anger_end_time, hive_pos, flower_pos, .. } => {
                    let game_time = server
                        .level(server.entity_level(eid))
                        .world_ticks
                        .game_time();
                    *anger_end_time > game_time && (hive_pos.is_some() || flower_pos.is_some())
                }
                _ => false,
            },
            _ => false,
        };
        if bee_immune {
            return 20;
        }
        // `entity instanceof Villager villager` — the panic activities and
        // the work immunity.
        if type_name == "minecraft:villager" {
            if server.level_knobs(level).spigot.entity_activation_range.villagers_active_for_panic {
                let panicking = server.entity_of(eid).is_some_and(|e| match &e.data {
                    EntData::Mob(mob) => villagers::in_panic_activity(mob),
                    _ => false,
                });
                if panicking {
                    return 20 * 5;
                }
            }
            let work_after = server
                .level_knobs(level)
                .spigot
                .entity_activation_range
                .villagers_work_immunity_after;
            if work_after > 0 && inactive_for >= i64::from(work_after) {
                let working = server.entity_of(eid).is_some_and(|e| match &e.data {
                    EntData::Mob(mob) => villagers::is_working(mob),
                    _ => false,
                });
                if working {
                    return i64::from(
                        server
                            .level_knobs(level)
                            .spigot
                            .entity_activation_range
                            .villagers_work_immunity_for,
                    );
                }
            }
        }
        // `entity instanceof Llama llama && llama.inCaravan()` → 1 (`Llama`;
        // `TraderLlama extends Llama`). The caravan head is the llama's `caravanHead`.
        let llama_in_caravan = server.entity_of(eid).is_some_and(|e| {
            matches!(&e.data, EntData::Mob(m)
                if matches!(m.type_name(), "minecraft:llama" | "minecraft:trader_llama")
                    && m.ai.state.llama_caravan_head.is_some())
        });
        if llama_in_caravan {
            return 1;
        }
        // `entity instanceof Animal animal` — a baby or one in love → 5; a
        // sheared sheep → 1. The arm list is exactly the ported subset of
        // `Animal` (`Animal`; `Wolf`/`Cat`/`Parrot` via
        // `TamableAnimal`, `HappyGhast` via its own `extends Animal`,
        // `WanderingTrader` via `AbstractVillager`).
        let (animal_arm, sheared_sheep) = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => (
                is_animal_variant(&mob.variant) && (mob_is_baby(mob) || mob.in_love > 0),
                matches!(&mob.variant, MobVariant::Sheep { sheared: true, .. }),
            ),
            _ => (false, false),
        };
        if animal_arm {
            return 5;
        }
        if sheared_sheep {
            return 1;
        }
        // `entity instanceof Creeper creeper && creeper.isIgnited()` → 20.
        let ignited_creeper = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(mob)) => {
                matches!(&mob.variant, MobVariant::Creeper { ignited: true, .. })
            }
            _ => false,
        };
        if ignited_creeper {
            return 20;
        }
        // `entity instanceof Mob mob && mob.targetSelector.hasTasks()` → 0
        // (wake with no immunity: the running goals may re-target).
        // Brain-driven mobs have no target-selector tasks in the port; goal
        // mobs registered their target goals at spawn.
        let has_tasks = server.entity_of(eid).is_some_and(|e| match &e.data {
            EntData::Mob(mob) => mob.ai.brain.is_none() && mob.ai.targets.has_tasks(),
            _ => false,
        });
        if has_tasks {
            return 0;
        }
    }
    // `entity instanceof ExperienceOrb` → 20 (SPIGOT-6644; orbs are not
    // EAR-gated in the port). Fall through: no immunity.
    -1
}

/// `entity instanceof Animal` for the ported set — the last two arms of
/// `checkEntityImmunities` (baby / in-love → 5, sheared sheep → 1). Covers
/// `Animal` (`Animal`) plus the two other `AgeableMob` branches
/// (`AgeableWaterCreature` for squid/dolphin,
/// `AbstractNautilus` for the nautilus) — they are not `Animal`s in Java,
/// where the arm simply does not fire for them; including them keeps the
/// port's single list honest for its ageable set. The wandering trader is
/// an `AbstractVillager` here exactly as in Java.
pub(crate) fn is_animal_variant(v: &MobVariant) -> bool {
    matches!(
        v,
        MobVariant::Sheep { .. }
            | MobVariant::Cow { .. }
            | MobVariant::Mooshroom { .. }
            | MobVariant::Pig { .. }
            | MobVariant::Chicken { .. }
            | MobVariant::Rabbit { .. }
            | MobVariant::Wolf { .. }
            | MobVariant::Cat { .. }
            | MobVariant::Ocelot { .. }
            | MobVariant::Fox { .. }
            | MobVariant::Parrot { .. }
            | MobVariant::Goat { .. }
            | MobVariant::Frog { .. }
            | MobVariant::Axolotl { .. }
            | MobVariant::Armadillo { .. }
            | MobVariant::Turtle { .. }
            | MobVariant::PolarBear { .. }
            | MobVariant::Panda { .. }
            | MobVariant::Bee { .. }
            | MobVariant::Sniffer { .. }
            | MobVariant::Strider { .. }
            | MobVariant::HappyGhast { .. }
            | MobVariant::Horse { .. }
            | MobVariant::Donkey { .. }
            | MobVariant::Mule { .. }
            | MobVariant::SkeletonHorse { .. }
            | MobVariant::ZombieHorse { .. }
            | MobVariant::Llama { .. }
            | MobVariant::TraderLlama { .. }
            | MobVariant::Camel { .. }
            | MobVariant::CamelHusk { .. }
            | MobVariant::WanderingTrader { .. }
    )
}

/// `ActivationRange.checkInactiveWakeup(entity)` — pay one unit of the
/// category's wake-up budget when the entity has been inactive long enough.
/// The level's budget refills in `activate_entities`.
pub(crate) fn ear_check_inactive_wakeup(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    activated_tick: i64,
    t: ActivationType,
) -> i64 {
    let k = ActivationKnobs::from_knobs(server.level_knobs(level));
    let now = server.core().tick_count as i64;
    let inactive_for = now - activated_tick;
    let w = &mut server.level_mut(level).ear_wakeup;
    let (remaining, every, duration) = match t {
        ActivationType::Villager => (
            &mut w.villagers,
            k.wake_up_inactive_villagers_every,
            k.wake_up_inactive_villagers_for,
        ),
        ActivationType::Animal => (
            &mut w.animals,
            k.wake_up_inactive_animals_every,
            k.wake_up_inactive_animals_for,
        ),
        ActivationType::FlyingMonster => (
            &mut w.flying,
            k.wake_up_inactive_flying_every,
            k.wake_up_inactive_flying_for,
        ),
        ActivationType::Monster | ActivationType::Raider => (
            &mut w.monsters,
            k.wake_up_inactive_monsters_every,
            k.wake_up_inactive_monsters_for,
        ),
        _ => return -1,
    };
    if inactive_for <= i64::from(every) || *remaining <= 0 {
        return -1;
    }
    *remaining -= 1;
    i64::from(duration)
}

/// `AgeableMob.inactiveTick` (`0005-Entity-Activation-Range-2.0.patch`'s
/// `AgeableMob` hunk): the age counter still advances for an inactive
/// ageable mob — up for a can-age-up baby, down for an adult — and nothing
/// else of `aiStep` runs (no love countdown).
pub(crate) fn ageable_tick_inactive(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    if e.removed {
        return;
    }
    let EntData::Mob(mob) = &mut e.data else { return };
    if !mob.is_ageable() || mob.living.dead || mob.living.health <= 0.0 {
        return;
    }
    let age = mob.age;
    let new_age = if mob.can_age_up() {
        age + 1
    } else if age > 0 {
        age - 1
    } else {
        age
    };
    let mut became_adult = false;
    if new_age != age {
        let baby_flag = set_age(mob, new_age);
        became_adult = baby_flag == Some(false);
        if let Some(baby) = baby_flag {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Boolean(baby),
            ));
        }
    }
    if became_adult {
        age_boundary_reached(server, eid);
    }
}

