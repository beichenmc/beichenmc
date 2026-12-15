//! `EnderDragon` runtime state (`EnderDragon` / `EnderDragonPart`
//! / `DragonFlightHistory` / `phases/* Java`, 26.1.2).
//!
//! The *behavior* (aiStep, phases, wall breaking, part layout, damage rules)
//! lives in `server::gameplay::mobs::dragon`; this is the durable per-entity
//! payload carried by `EntData::Dragon` so the entity store, packet cache
//! and region IO can hold a dragon without depending on the server crate.
//!
//! Vanilla anchors:
//! - `EnderDragon` — max health 200.
//! - `EnderDragon` `DATA_PHASE` — synched phase id (wire index 16; base
//!   `Entity` ids 0-7 + `LivingEntity` 8-14 + `Mob` 15, then the dragon's
//!   first `defineId` — `SynchedEntityData`/`ClassTreeIdRegistry`).
//! - `DragonFlightHistory` — 64-slot `(y, yRot)` ring buffer.

use mc_data::math::Vec3;

/// One `EnderDragonPart` box (`EnderDragonPart` + the per-part sizes in
/// the `EnderDragon` ctor, `EnderDragon`). `EnderDragon`
/// boxes are centered on the part's position with
/// `EntityDimensions.scalable(w, h)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DragonPartBox {
    /// Part center (physics center convention).
    pub center: Vec3,
    pub half_width: f32,
    pub height: f32,
}

/// Transient per-phase instance state — the `phases/* Java` instance fields.
///
/// Vanilla keeps one lazily-created `DragonPhaseInstance` per phase id on the
/// `EnderDragonPhaseManager`; every phase's `begin()` clears the fields it
/// uses before the phase runs, so one slot per field per dragon is exactly
/// equivalent (the phases never run concurrently).
#[derive(Clone, Debug)]
pub struct DragonPhaseState {
    /// The current `Path` — the node sequence of block positions
    /// (`Path.getNextNodePos`) plus the `advance()` cursor (`Path.index`).
    pub path: Vec<[i32; 3]>,
    pub path_pos: usize,
    /// `targetLocation` (all path-following phases + landing/charge/death).
    pub target: Option<Vec3>,
    /// `clockwise` / `holdingPatternClockwise` — kept across `begin()`.
    pub clockwise: bool,
    /// `DragonStrafePlayerPhase.fireballCharge`.
    pub fireball_charge: i32,
    /// `DragonStrafePlayerPhase.attackTarget` (entity id).
    pub attack_target: Option<i32>,
    /// `DragonSittingFlamingPhase.flameTicks`.
    pub flame_ticks: i32,
    /// `DragonSittingFlamingPhase.flameCount`.
    pub flame_count: i32,
    /// `DragonSittingFlamingPhase.flame` — the breath cloud entity id.
    pub flame_eid: Option<i32>,
    /// `DragonSittingScanningPhase.scanningTime`.
    pub scanning_time: i32,
    /// `DragonSittingAttackingPhase.attackingTicks`.
    pub attacking_ticks: i32,
    /// `DragonChargePlayerPhase.timeSinceCharge`.
    pub time_since_charge: i32,
    /// `DragonTakeoffPhase.firstTick`.
    pub first_tick: bool,
    /// `DragonDeathPhase.time`.
    pub death_time: i32,
    /// `EnderDragon.nodes` — the 24-node flight ring built lazily from the
    /// End heightmap (`EnderDragon`). `None` = the column's
    /// chunk was not resident when the node was probed; the node is skipped
    /// by `findClosestNode`/`findPath` until the ring can be built.
    pub nodes: [Option<[i32; 3]>; 24],
    /// Every node of the ring resolved (cached `EnderDragon.nodes[0] != null`).
    pub nodes_built: bool,
}

impl Default for DragonPhaseState {
    fn default() -> Self {
        Self {
            path: Vec::new(),
            path_pos: 0,
            target: None,
            clockwise: false,
            fireball_charge: 0,
            attack_target: None,
            flame_ticks: 0,
            flame_count: 0,
            flame_eid: None,
            scanning_time: 0,
            attacking_ticks: 0,
            time_since_charge: 0,
            first_tick: false,
            death_time: 0,
            nodes: [None; 24],
            nodes_built: false,
        }
    }
}

/// `EnderDragon` state payload.
pub struct DragonData {
    /// `LivingEntity.health` — 200 max (`EnderDragon`).
    pub health: f32,
    /// `EnderDragon.DATA_PHASE` (`EnderDragonPhase` id 0-10).
    pub phase: u8,
    /// `EnderDragon.history` — `DragonFlightHistory` y samples.
    pub flight_y: [f32; 64],
    /// `DragonFlightHistory` yRot samples.
    pub flight_rot: [f32; 64],
    /// `DragonFlightHistory.head` — next write slot.
    pub history_index: i32,
    /// `EnderDragon.yRotA`.
    pub y_rot_a: f32,
    /// `EnderDragon.nearestCrystal` — entity id of the heal source.
    pub nearest_crystal: Option<i32>,
    /// The 8 part boxes (index i = part i, eid = `part_ids[i]`).
    pub parts: [DragonPartBox; 8],
    /// Reserved part entity ids (`dragon_eid+1..=dragon_eid+8`; vanilla
    /// `EnderDragonPart` ids, server-side `dragonParts` map).
    pub part_ids: [i32; 8],
    /// This dragon is the fight dragon (boss bar + death callbacks).
    pub fight: bool,
    /// `LivingEntity.deathTime` — the 200-tick death animation.
    pub death_time: i32,
    /// `EnderDragonFight.setDragonKilled` already ran for this dragon.
    pub killed: bool,
    /// `LivingEntity.isDeadOrDying` / `dead`.
    pub dead: bool,
    /// `LivingEntity.damageCooldownTime` (`LivingEntity`, the 20-tick damage window).
    pub damage_cooldown_time: i32,
    /// `LivingEntity.hurtTime`.
    pub hurt_time: i32,
    /// `LivingEntity.lastHurt` — the previous hit of the invulnerability
    /// window (`LivingEntity`).
    pub last_hurt: f32,
    /// `LivingEntity.lastHurtByPlayer` — the player eid
    /// whose hit last landed (`really_hurt` writes it),
    /// the dragon's `getKiller()` for the death event.
    pub last_hurt_by_player: Option<i32>,
    /// The last player damager's uuid (online or not) —
    /// the `DragonRushScen` last-damager fallback.
    pub last_damager_uuid: Option<uuid::Uuid>,
    pub sitting_damage: f32,
    /// `EnderDragon.getHeadYRot`-ish head yaw (wire `RotateHead`).
    pub y_head_rot: f32,
    /// `EnderDragon.inWall` — the last `checkWalls` result.
    pub in_wall: bool,
    /// The per-phase instance fields (`phases/* Java`).
    pub phase_state: DragonPhaseState,
    /// `Mob.noAi` (`Mob`) — the `NoAI` flag. A NoAI dragon's phase/flight
    /// AI is frozen while it lives (`isDeadOrDying` still ticks death).
    pub no_ai: bool,
    /// Unowned shared `LivingEntity`/`Mob` NBT the dragon does not model
    /// (`PersistenceRequired`, `attributes`, `active_effects`, `HurtTime`,
    /// `CanPickUpLoot`, …), captured by `nbt::entity_from_nbt` minus the
    /// common/passenger keys and the dragon's own save keys, and written
    /// back verbatim on save. `None` on a freshly spawned dragon.
    pub saved_extras: Option<Box<mc_nbt::Compound>>,
}

impl DragonData {
    /// Fresh spawn state; `phase` starts at HOLDING_PATTERN (0) per
    /// `createNewDragon` (`EnderDragonFight`).
    pub fn new(part_ids: [i32; 8], fight: bool) -> Self {
        Self {
            health: 200.0,
            phase: 0,
            flight_y: [0.0; 64],
            flight_rot: [0.0; 64],
            history_index: -1,
            y_rot_a: 0.0,
            nearest_crystal: None,
            parts: [DragonPartBox::default(); 8],
            part_ids,
            fight,
            death_time: 0,
            killed: false,
            dead: false,
            damage_cooldown_time: 0,
            hurt_time: 0,
            last_hurt: 0.0,
            last_hurt_by_player: None,
            last_damager_uuid: None,
            sitting_damage: 0.0,
            y_head_rot: 0.0,
            in_wall: false,
            phase_state: DragonPhaseState::default(),
            no_ai: false,
            saved_extras: None,
        }
    }

    /// `DragonFlightHistory.record(y, yRot)` (`DragonFlightHistory`).
    pub fn record_flight(&mut self, y: f64, y_rot: f32) {
        if self.history_index < 0 {
            self.flight_y = [y as f32; 64];
            self.flight_rot = [y_rot; 64];
        }
        self.history_index = (self.history_index + 1) & 63;
        let i = self.history_index as usize;
        self.flight_y[i] = y as f32;
        self.flight_rot[i] = y_rot;
    }

    /// `DragonFlightHistory.get(delay)` — `(y, yRot)` at `delay` samples ago
    /// (`DragonFlightHistory`).
    pub fn flight_sample(&self, delay: i32) -> (f32, f32) {
        let i = ((self.history_index - delay) & 63) as usize;
        (self.flight_y[i], self.flight_rot[i])
    }
}

impl Default for DragonData {
    fn default() -> Self {
        Self::new([0; 8], false)
    }
}
