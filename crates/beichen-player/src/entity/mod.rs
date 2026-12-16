//! Generic entity tracking — port of `ChunkMap.TrackedEntity` +
//! `ServerEntity.sendChanges` (vanilla/vanilla-reference
//! level/ServerEntity, ChunkMap).
//!
//! Non-player entities: `TrackedEntity` holds a `SpawnPacket` builder +
//! metadata accessor supplied by the owning gameplay module; players use the
//! same path via `TrackedPlayer`.

use rustc_hash::{FxHashMap, FxHashSet};

use bytes::{Bytes, BytesMut};
use mc_data::math::{ChunkPos, Vec3};
use mc_protocol::metadata::EntityDataItem;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{Angle, Encode, VarInt};
use uuid::Uuid;

use crate::{pack_degrees, Player};

pub mod store;
pub mod living;
pub mod long_jump_state;
pub mod gossip;
pub mod nbt;
pub mod dragon;
pub mod crystal;
pub mod vehicle;
pub mod leash;
pub mod painting_variants;
pub mod hanging;
pub mod mannequin;
mod meta_defaults;
#[cfg(test)]
mod meta_guard;


/// Inline-first viewer set for [`TrackedEntity::seen_by`]: holds up to 8 viewer
/// entity IDs inline (zero heap allocation for the 95%+ entities with <= 8
/// viewers) and spills to a boxed `FxHashSet<i32>` when a 9th viewer pairs.
///
/// Mirrors `FxHashSet<i32>`'s query/mutation/iteration API so callers can
/// switch `TrackedEntity::seen_by` with a 2-line closure annotation update.
#[derive(Clone, Debug)]
pub struct SmallSeenBy(SmallSeenByInner);

const SMALL_SEEN_CAP: usize = 8;

#[derive(Clone, Debug)]
enum SmallSeenByInner {
    Inline { items: [i32; SMALL_SEEN_CAP], len: u8 },
    Spilled(Box<FxHashSet<i32>>),
}

impl Default for SmallSeenBy {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl SmallSeenBy {
    #[inline]
    pub const fn new() -> Self {
        Self(SmallSeenByInner::Inline { items: [0; SMALL_SEEN_CAP], len: 0 })
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            SmallSeenByInner::Inline { len, .. } => *len as usize,
            SmallSeenByInner::Spilled(set) => set.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn clear(&mut self) {
        match &mut self.0 {
            SmallSeenByInner::Inline { len, .. } => *len = 0,
            SmallSeenByInner::Spilled(set) => set.clear(),
        }
    }

    #[inline]
    pub fn contains(&self, cid: &i32) -> bool {
        match &self.0 {
            SmallSeenByInner::Inline { items, len } => items[..*len as usize].contains(cid),
            SmallSeenByInner::Spilled(set) => set.contains(cid),
        }
    }

    #[inline]
    pub fn insert(&mut self, cid: i32) -> bool {
        match &mut self.0 {
            SmallSeenByInner::Inline { items, len } => {
                let n = *len as usize;
                if items[..n].contains(&cid) {
                    return false;
                }
                if n < SMALL_SEEN_CAP {
                    items[n] = cid;
                    *len = (n + 1) as u8;
                    return true;
                }
                let mut set = FxHashSet::with_capacity_and_hasher(SMALL_SEEN_CAP * 2, Default::default());
                for &existing in &items[..n] {
                    set.insert(existing);
                }
                set.insert(cid);
                self.0 = SmallSeenByInner::Spilled(Box::new(set));
                true
            }
            SmallSeenByInner::Spilled(set) => set.insert(cid),
        }
    }

    #[inline]
    pub fn remove(&mut self, cid: &i32) -> bool {
        match &mut self.0 {
            SmallSeenByInner::Inline { items, len } => {
                let n = *len as usize;
                if let Some(pos) = items[..n].iter().position(|x| x == cid) {
                    let last = n - 1;
                    items[pos] = items[last];
                    *len = last as u8;
                    true
                } else {
                    false
                }
            }
            SmallSeenByInner::Spilled(set) => set.remove(cid),
        }
    }

    #[inline]
    pub fn iter(&self) -> SmallSeenByIter<'_> {
        match &self.0 {
            SmallSeenByInner::Inline { items, len } => SmallSeenByIter::Inline(items[..*len as usize].iter()),
            SmallSeenByInner::Spilled(set) => SmallSeenByIter::Spilled(set.iter()),
        }
    }
}

impl PartialEq for SmallSeenBy {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|cid| other.contains(cid))
    }
}

impl Eq for SmallSeenBy {}

pub enum SmallSeenByIter<'a> {
    Inline(std::slice::Iter<'a, i32>),
    Spilled(std::collections::hash_set::Iter<'a, i32>),
}

impl<'a> Iterator for SmallSeenByIter<'a> {
    type Item = &'a i32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Inline(it) => it.next(),
            Self::Spilled(it) => it.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Inline(it) => it.size_hint(),
            Self::Spilled(it) => it.size_hint(),
        }
    }
}

impl<'a> ExactSizeIterator for SmallSeenByIter<'a> {}

impl<'a> IntoIterator for &'a SmallSeenBy {
    type Item = &'a i32;
    type IntoIter = SmallSeenByIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub enum SmallSeenByIntoIter {
    Inline { items: [i32; SMALL_SEEN_CAP], idx: u8, len: u8 },
    Spilled(std::collections::hash_set::IntoIter<i32>),
}

impl Iterator for SmallSeenByIntoIter {
    type Item = i32;

    #[inline]
    fn next(&mut self) -> Option<i32> {
        match self {
            Self::Inline { items, idx, len } => {
                if *idx < *len {
                    let v = items[*idx as usize];
                    *idx += 1;
                    Some(v)
                } else {
                    None
                }
            }
            Self::Spilled(it) => it.next(),
        }
    }
}

impl IntoIterator for SmallSeenBy {
    type Item = i32;
    type IntoIter = SmallSeenByIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            SmallSeenByInner::Inline { items, len } => SmallSeenByIntoIter::Inline { items, idx: 0, len },
            SmallSeenByInner::Spilled(set) => SmallSeenByIntoIter::Spilled(set.into_iter()),
        }
    }
}

impl FromIterator<i32> for SmallSeenBy {
    fn from_iter<T: IntoIterator<Item = i32>>(iter: T) -> Self {
        let mut s = Self::new();
        for cid in iter {
            s.insert(cid);
        }
        s
    }
}

impl Extend<i32> for SmallSeenBy {
    fn extend<T: IntoIterator<Item = i32>>(&mut self, iter: T) {
        for cid in iter {
            self.insert(cid);
        }
    }
}

/// `EntityType.clientTrackingRange()` * 16 — blocks (26.1.2 EntityType
/// builder calls; default is 5 chunks).
pub fn tracking_range_for(entity_type: &str) -> f64 {
    // The generated entity table is authoritative for `0`: a
    // `clientTrackingRange()` of 0 means the type is NEVER sent
    // (`Marker.getAddEntityPacket` throws with "Markers should never be
    // sent", `Marker`; `ChunkMap.TrackedEntity` pairs only when
    // `distanceSqr < range * range`). The hand-written table below predates
    // the generated one and has no zero entries.
    if mc_data::entity::EntityType::from_name(entity_type)
        .is_some_and(|t| t.record().client_tracking_range == 0)
    {
        return 0.0;
    }
    let chunks = match entity_type {
        "minecraft:player" => 10, // PLAYER createNothing builder → treated as 10 by ChunkMap usage
        "minecraft:item" | "minecraft:experience_orb" => 6,
        "minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:trident"
        | "minecraft:snowball" | "minecraft:egg" | "minecraft:ender_pearl"
        | "minecraft:splash_potion" | "minecraft:lingering_potion"
        | "minecraft:experience_bottle" | "minecraft:wind_charge"
        | "minecraft:breeze_wind_charge" | "minecraft:ice_ball" | "minecraft:firework_rocket"
        | "minecraft:fireball" | "minecraft:small_fireball" | "minecraft:dragon_fireball"
        | "minecraft:wither_skull" => 4,
        "minecraft:tnt" | "minecraft:falling_block" | "minecraft:area_effect_cloud" => 10,
        // `EntityType.ENDER_DRAGON` `.clientTrackingRange(10)` (16x8,
        // fireImmune — `EntityType`).
        "minecraft:ender_dragon" => 10,
        // `EntityType.END_CRYSTAL` `.clientTrackingRange(16)`
        // (`EntityType`).
        "minecraft:end_crystal" => 16,
        // `EntityType.ARMOR_STAND` `.clientTrackingRange(10)`
        // (EntityType).
        "minecraft:armor_stand" => 10,
        "minecraft:tnt_minecart" | "minecraft:minecart" | "minecraft:chest_minecart"
        | "minecraft:furnace_minecart" | "minecraft:hopper_minecart"
        | "minecraft:command_block_minecart" | "minecraft:spawner_minecart" => 8,
        // `EntityType.MANNEQUIN` `.clientTrackingRange(32)`
        // (EntityType).
        "minecraft:mannequin" => 32,
        // `EntityType` `.clientTrackingRange(n)` (EntityType): zombie
        // and creeper 8, slime/sheep/cow/pig 10.
        "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned"
        | "minecraft:frostbite" | "minecraft:creeper" => 8,
        "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sheep" | "minecraft:cow"
        | "minecraft:mooshroom" | "minecraft:pig" => 10,
        _ => 5,
    };
    (chunks * 16) as f64
}

/// `EntityType.trackDeltas()` (26.3 `EntityType`): false for every type whose builder calls
/// `dontTrackDeltas()` (`EntityTypes`), `minecraft:player` included (`EntityTypes`). Without it
/// `ServerEntity.sendChanges` sends `set_entity_motion` for a player every tick its server-side delta moves
/// (`ServerEntity`, `if (needsSync || trackDelta || fallFlying)`), while vanilla sends nothing for a
/// client-authoritative player. Names the data does not know keep the default `true`.
pub fn track_deltas_for(entity_type: &str) -> bool {
    mc_data::entity::EntityType::from_name(entity_type).is_none_or(|t| t.record().track_deltas)
}

/// `UpdateInterval.NEVER` (`EntityType.hasUpdateInterval()` false, `ChunkMap`): the interval of an entity
/// whose `updateInterval` is `Integer.MAX_VALUE` (`EntityType`).
pub const NEVER_UPDATE_INTERVAL: u32 = i32::MAX as u32;

/// `EntityType.updateInterval()` — ticks between `sendChanges` passes
/// (EntityType per-type `.updateInterval(n)`; Builder default 3).
pub fn update_interval_for(entity_type: &str) -> u32 {
    match entity_type {
        "minecraft:player" => 2,
        "minecraft:item" | "minecraft:experience_orb" | "minecraft:arrow"
        | "minecraft:falling_block" => 20,
        "minecraft:snowball" | "minecraft:egg" | "minecraft:ender_pearl"
        | "minecraft:splash_potion" | "minecraft:lingering_potion"
        | "minecraft:experience_bottle" | "minecraft:ice_ball" | "minecraft:firework_rocket"
        | "minecraft:tnt" => 10,
        // `EntityType` `.updateInterval(10)` for every hurting projectile
        // (`FIREBALL`, `SMALL_FIREBALL`, `DRAGON_FIREBALL`).
        "minecraft:fireball" | "minecraft:small_fireball" | "minecraft:dragon_fireball" => 10,
        // `updateInterval(Integer.MAX_VALUE)` — never resend position (`UpdateInterval.NEVER`).
        "minecraft:area_effect_cloud" | "minecraft:glow_item_frame"
        | "minecraft:item_frame" | "minecraft:leash_knot" | "minecraft:painting" => NEVER_UPDATE_INTERVAL,
        // `EntityType.MANNEQUIN` `.updateInterval(2)`
        // (EntityType).
        "minecraft:mannequin" => 2,
        _ => 3,
    }
}

/// `VecDeltaCodec` (VecDeltaCodec):
/// positions quantized to 1/4096, deltas carried on that grid.
#[derive(Debug, Clone, Copy)]
pub struct VecDeltaCodec {
    base: Vec3,
}

impl Default for VecDeltaCodec {
    fn default() -> Self {
        Self { base: Vec3::default() }
    }
}

/// `VecDeltaCodec.encode` (VecDeltaCodec) is `Math.round(v * 4096.0)`:
/// ties round toward +infinity, which Rust's `f64::round` does not do for negatives.
#[inline]
fn enc(v: f64) -> i64 {
    (v * 4096.0 + 0.5).floor() as i64
}

impl VecDeltaCodec {
    pub fn set_base(&mut self, base: Vec3) {
        self.base = base;
    }
    pub fn encode_x(&self, pos: Vec3) -> i64 {
        enc(pos.x) - enc(self.base.x)
    }
    pub fn encode_y(&self, pos: Vec3) -> i64 {
        enc(pos.y) - enc(self.base.y)
    }
    pub fn encode_z(&self, pos: Vec3) -> i64 {
        enc(pos.z) - enc(self.base.z)
    }
    pub fn delta_len_sqr(&self, pos: Vec3) -> f64 {
        let dx = pos.x - self.base.x;
        let dy = pos.y - self.base.y;
        let dz = pos.z - self.base.z;
        dx * dx + dy * dy + dz * dz
    }

    /// `VecDeltaCodec.tryEncode(Vec3)` (VecDeltaCodec): the relative
    /// `(xa, ya, za)` from the base, or `None` when any component leaves the
    /// `i16` range (`isDeltaTooBig`, VecDeltaCodec).
    pub fn try_encode(&self, pos: Vec3) -> Option<(i16, i16, i16)> {
        let (xa, ya, za) = (self.encode_x(pos), self.encode_y(pos), self.encode_z(pos));
        let fits = |v: i64| (-32768..=32767).contains(&v);
        (fits(xa) && fits(ya) && fits(za)).then(|| (xa as i16, ya as i16, za as i16))
    }
}

/// `Entity.yHeadRot` for a non-player entity: `Mob` keeps the head yaw in its
/// AI body state (`PathMob.y_head_rot`), independently of the body `Entity.yRot`.
/// Every other entity has no separate head rotation and carries 0 on the wire.
pub fn head_yaw_of(data: &store::EntData) -> f32 {
    match data {
        store::EntData::Mob(mob) => mob.ai.state.y_head_rot,
        _ => 0.0,
    }
}

/// Build the `add_entity` body bytes once per broadcastable spawn — shared
/// via `Bytes` (ARCHITECTURE.md: encode-once-share-Bytes).
pub fn encode_add_entity(
    eid: i32,
    uuid: Uuid,
    entity_type: i32,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    y_head_rot: f32,
    data: i32,
    delta: Vec3,
) -> Bytes {
    let mut body = Vec::with_capacity(48);
    wp::AddEntity {
        id: eid,
        uuid,
        entity_type,
        x: pos.x,
        y: pos.y,
        z: pos.z,
        movement: delta,
        x_rot: Angle(pack_degrees(x_rot)),
        y_rot: Angle(pack_degrees(y_rot)),
        y_head_rot: Angle(pack_degrees(y_head_rot)),
        data,
    }
    .encode(&mut body);
    Bytes::from(body)
}

/// `SteppedInterpolationTracker` (`SteppedInterpolationTracker`, 26.3): the server half of
/// `Entity.interpolationHandler` for a `LivingEntity` (`SteppedInterpolationHandler.create`,
/// `SteppedInterpolationHandler`). It records the positions the entity passed through since
/// the last sync so that `ServerEntity` can send them as a `PositionPath.Stepped`. Other entities have
/// the `NO_OP` tracker and always send `PositionPath.of(current)`.
#[derive(Debug, Clone)]
pub struct SteppedTracker {
    /// `trackedSteps`: `(position, ticks since the previous step)`.
    steps: Vec<wp::PositionStep>,
    /// `ticksSinceLastStep` (`-1` until the first `updateTracking`).
    ticks_since_last_step: i32,
    /// `predictedDelta`: movement recorded by `recordMovement` since the last `updateTracking`.
    predicted_delta: Vec3,
}

impl Default for SteppedTracker {
    fn default() -> Self {
        Self { steps: Vec::new(), ticks_since_last_step: -1, predicted_delta: Vec3::default() }
    }
}

impl SteppedTracker {
    /// `SteppedInterpolationTracker.applyPredictedMovement`.
    pub fn apply_predicted_movement(&mut self, delta: Vec3) {
        self.predicted_delta = Vec3::new(
            self.predicted_delta.x + delta.x,
            self.predicted_delta.y + delta.y,
            self.predicted_delta.z + delta.z,
        );
    }

    /// `addStep`: a step is only recorded after at least one tick has passed.
    fn add_step(&mut self, pos: Vec3) {
        if self.ticks_since_last_step > 0 {
            self.steps.push(wp::PositionStep { pos, tick_offset: self.ticks_since_last_step });
            self.ticks_since_last_step = 0;
        }
    }

    /// `updateTracking`: shift the recorded steps by this tick's predicted movement, count
    /// the tick, and consume `Entity.syncPosition` into a step at the tracking position.
    pub fn update_tracking(&mut self, tracking_pos: Vec3, sync_position: &mut bool) {
        let d = self.predicted_delta;
        if d.x * d.x + d.y * d.y + d.z * d.z > 9.999999747378752E-6 {
            for step in &mut self.steps {
                step.pos = Vec3::new(step.pos.x + d.x, step.pos.y + d.y, step.pos.z + d.z);
            }
        }
        self.predicted_delta = Vec3::default();
        self.ticks_since_last_step += 1;
        if *sync_position {
            *sync_position = false;
            self.add_step(tracking_pos);
        }
    }

    /// `getPositionPath`: the steps plus the current position, or a linear path when there
    /// are none. `start_immediately` is the entity's `needsSync` for this pass:
    /// a needs-sync snap clears the steps, so the client must begin applying
    /// the path this tick rather than the next.
    pub fn position_path(&mut self, current: Vec3, start_immediately: bool) -> wp::PositionPath {
        self.add_step(current);
        if self.steps.is_empty() {
            wp::PositionPath::Linear { end: current }
        } else {
            wp::PositionPath::Stepped { steps: self.steps.clone(), start_immediately }
        }
    }

    /// `clear`.
    pub fn clear(&mut self) {
        self.steps.clear();
        self.ticks_since_last_step = 0;
    }
}

/// `VecDelta.Stepped.tryEncode` (`VecDelta`) over a whole `PositionPath`
/// (`VecDeltaCodec.tryEncode(PositionPath)`, `VecDeltaCodec`): a linear path is one
/// `VecDelta.Linear` against the base; a stepped path is one `DeltaStep` per step, each relative
/// to the previous step's position, and `None` when any component is out of `i16` range.
pub fn try_encode_path(codec: &VecDeltaCodec, path: &wp::PositionPath) -> Option<wp::VecDelta> {
    match path {
        wp::PositionPath::Linear { end } => codec.try_encode(*end).map(|(xa, ya, za)| wp::VecDelta::Linear { xa, ya, za }),
        wp::PositionPath::Stepped { steps, start_immediately } => {
            let mut base = codec.base;
            let mut out = Vec::with_capacity(steps.len());
            for s in steps {
                let (xa, ya, za) = VecDeltaCodec { base }.try_encode(s.pos)?;
                out.push(wp::VecDeltaStep { ticks: s.tick_offset, xa, ya, za });
                base = s.pos;
            }
            Some(wp::VecDelta::Stepped { steps: out, start_immediately: *start_immediately })
        }
    }
}

/// Tracker for one entity (players + future entities).
pub struct TrackedEntity {
    /// Entity id.
    pub eid: i32,
    /// `minecraft:entity_type` registry id + name (for range/interval).
    pub entity_type: i32,
    /// `ServerEntity.level` — the `Server::levels` index this entity lives
    /// in (`can_track` refuses viewers in other levels).
    pub level: beichen_world::LevelId,
    /// `updateInterval` ticks.
    pub update_interval: u32,
    /// `trackDelta` — send `set_entity_motion` when delta changes.
    pub track_delta: bool,
    /// Tracking range in blocks (post-`clientTrackingRange()*16`).
    pub range: f64,
    /// The largest `range` among the entity's indirect passengers (`ChunkMap`), kept current by the
    /// server's rider pass and read through [`TrackedEntity::effective_range`].
    pub rider_range: f64,
    /// `seenBy` — player conn ids currently paired.
    pub seen_by: SmallSeenBy,
    /// Last section the entity was in (for the periodic re-eval fast path).
    pub last_chunk: ChunkPos,
    /// `tickCount` — ServerEntity's own counter (mod updateInterval, %60, %400).
    pub tick_count: u32,
    /// Sent position base (`positionCodec`).
    pub codec: VecDeltaCodec,
    /// `lastSentYRot/XRot/YHeadRot` (packed bytes).
    pub last_sent_y_rot: u8,
    pub last_sent_x_rot: u8,
    pub last_sent_y_head_rot: u8,
    pub was_on_ground: bool,
    /// `teleportDelay` — forces `EntityPositionSync` when >400
    /// (ServerEntity).
    pub teleport_delay: u32,
    /// `lastSentMovement`.
    pub last_sent_movement: Vec3,
    /// Last sent metadata fingerprint — we rebuild the full dirty set when
    /// changed (metadata diffs arrive via `dirty_metadata` queue instead).
    pub needs_sync: bool,
    /// `wasRiding` — forces a full sync the tick after dismount.
    pub was_riding: bool,
    /// `Entity.syncPosition` (`Entity`) — set by
    /// `restituteMovementAfterCollisions` (`Entity`) on bounce;
    /// forces the position branch this pass (26.2).
    pub sync_position: bool,
    /// `Entity.getRequiresPrecisePosition()` (Entity). Falling
    /// blocks and `PrimedTnt` set it each tick from `horizontalCollision ||
    /// verticalCollision` (FallingBlockEntity, PrimedTnt);
    /// `createMovePacket` then sends an absolute position sync (ServerEntity).
    pub requires_precise_position: bool,
    /// `Entity.horizontalCollision` / `verticalCollision` of the last move,
    /// read by `full_precision_encoding_required` for item entities.
    pub horizontal_collision: bool,
    pub vertical_collision: bool,
    /// `instanceof Player` — avoids per-entity `players.get(&eid)` hash probes
    /// in `snapshot_tracked` and `tick_entity_sync_parallel` for 8,000+ mobs.
    pub is_player: bool,
    /// `instanceof ItemEntity` (ServerEntity).
    pub is_item: bool,
    /// `instanceof AbstractArrow` (ServerEntity): `Arrow`, `SpectralArrow`,
    /// `ThrownTrident`; arrows always send position and rotation.
    pub is_arrow: bool,
    /// `Entity.getInterpolation().interpolationTracker()` (`ServerEntity`): the stepped
    /// tracker of a `LivingEntity`, `None` for the `NO_OP` tracker of every other entity.
    pub stepped: Option<SteppedTracker>,
    /// `AbstractHurtingProjectile.accelerationPower` when the entity is one
    /// (`ServerEntity`): every `set_entity_motion` for such an
    /// entity travels inside a `ClientboundBundlePacket` together with a
    /// `ClientboundProjectilePowerPacket`, because the client re-applies the
    /// push per tick (`applyInertia`, `AbstractHurtingProjectile`) and
    /// a deflection changes it. `None` for every other entity.
    pub acceleration_power: Option<f64>,
    /// `LivingEntity.isFallFlying()` (`LivingEntity`): a flying living entity sends its velocity like a
    /// `trackDelta` one (`ServerEntity`). Set by the driver for living entities only.
    pub fall_flying: bool,
    /// `Entity.syncVelocity` (`Entity`; set by `markHurt`, `Entity`), copied in by the caller for
    /// this pass. [`send_changes`] sends the velocity tail (`ServerEntity`) and clears it.
    pub sync_velocity: bool,
    /// Squared horizontal distance (blocks^2) to the closest current viewer, updated by the
    /// server's entity-sync pass. `0.0` (default) disables distance-based mob LOD culling.
    pub min_viewer_dist_sq: f64,
}

impl TrackedEntity {
    /// `ChunkMap.TrackedEntity.getEffectiveRange` (`ChunkMap`): the entity's own range or the largest
    /// range among its indirect passengers, whichever is bigger. Both terms carry the broadcast percentage, which is
    /// monotone, so the max of the scaled values is the scaled max vanilla takes.
    pub fn effective_range(&self) -> f64 {
        self.range.max(self.rider_range)
    }

    pub fn new(eid: i32, entity_type_id: i32, entity_type_name: &str, pos: Vec3, level: beichen_world::LevelId) -> Self {
        Self {
            eid,
            entity_type: entity_type_id,
            level,
            update_interval: update_interval_for(entity_type_name),
            track_delta: track_deltas_for(entity_type_name),
            range: tracking_range_for(entity_type_name),
            rider_range: 0.0,
            seen_by: SmallSeenBy::default(),
            last_chunk: ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4),
            tick_count: 0,
            codec: VecDeltaCodec::default(),
            last_sent_y_rot: 0,
            last_sent_x_rot: 0,
            last_sent_y_head_rot: 0,
            was_on_ground: true,
            teleport_delay: 0,
            last_sent_movement: Vec3::default(),
            needs_sync: true,
            was_riding: false,
            sync_position: false,
            requires_precise_position: false,
            horizontal_collision: false,
            vertical_collision: false,
            is_player: entity_type_name == "minecraft:player",
            is_item: entity_type_name == "minecraft:item",
            is_arrow: matches!(entity_type_name, "minecraft:arrow" | "minecraft:spectral_arrow" | "minecraft:trident"),
            stepped: None,
            acceleration_power: None,
            fall_flying: false,
            sync_velocity: false,
            min_viewer_dist_sq: 0.0,
        }
    }

    /// `ServerEntity.sendChanges` (ServerEntity): `updateInterval.test(tickCount)`. The periodic test is
    /// `tick % period == 0`; `UpdateInterval.NEVER` never passes (`UpdateInterval`).
    pub fn update_due(&self) -> bool {
        self.update_interval != NEVER_UPDATE_INTERVAL && self.tick_count % self.update_interval == 0
    }

    /// Give this entity the stepped tracker of a `LivingEntity` (`ServerEntity`).
    pub fn enable_stepped(&mut self) {
        self.stepped = Some(SteppedTracker::default());
    }

    /// `Entity.recordMovement` (Entity) for a tracked entity: a non-`SELF` move adds its
    /// resolved movement to the stepped tracker's predicted delta. `NO_OP` trackers ignore it.
    pub fn record_movement(&mut self, movement: Vec3) {
        if let Some(st) = self.stepped.as_mut() {
            st.apply_predicted_movement(movement);
        }
    }

    /// `ServerEntity` constructor state (ServerEntity): the position
    /// base is the entity's tracking position, and the last-sent
    /// rotation/head/movement and `wasOnGround` start from the entity as it is
    /// now. Without this the first `sendChanges` saw a zero base (forcing a
    /// full position sync for anything above y≈8) and a zero motion/rotation
    /// baseline (sending motion + look for an entity that never moved).
    /// `needsSync` is the entity's flag, which starts clear.
    pub fn init_from_entity(
        &mut self,
        feet: Vec3,
        y_rot: f32,
        x_rot: f32,
        y_head_rot: f32,
        on_ground: bool,
        delta: Vec3,
        track_delta: bool,
    ) {
        self.codec.set_base(feet);
        self.last_sent_y_rot = pack_degrees(y_rot);
        self.last_sent_x_rot = pack_degrees(x_rot);
        self.last_sent_y_head_rot = pack_degrees(y_head_rot);
        self.was_on_ground = on_ground;
        self.last_sent_movement = delta;
        self.track_delta = track_delta;
        self.needs_sync = false;
    }
}

/// `ServerEntity.addPairing` (ServerEntity): the pairing group is
/// one `ClientboundBundlePacket`, which the wire carries as `bundle_delimiter`,
/// the packets in order, then `bundle_delimiter`. The add-entity packet and the
/// non-default `set_entity_data` come first; `extras` are the rest of
/// `ServerEntity.sendPairingData` (equipment, passengers, leash), in that order.
pub fn send_pairing_bundle(
    conn: &beichen_net::ConnHandle,
    add: Bytes,
    meta: Option<Bytes>,
    extras: &[(i32, Bytes)],
) {
    use crate::conn::ConnExt;
    conn.send_shared(wp::BundleDelimiter::ID, Bytes::new());
    conn.send_shared(wp::AddEntity::ID, add);
    if let Some(m) = meta {
        conn.send_shared(wp::SetEntityData::ID, m);
    }
    for (id, body) in extras {
        conn.send_shared(*id, body.clone());
    }
    conn.send_shared(wp::BundleDelimiter::ID, Bytes::new());
}

/// One tracked entity as the viewer passes read it. The server copies these
/// out of the live records once per pass: the old per-pair lookups cost about
/// seven hash probes per viewer/entity pair. The fields are the ones
/// `ChunkMap.TrackedEntity.updatePlayers` reads (ChunkMap).
#[derive(Clone, Copy, Debug, Default)]
pub struct EntitySnap {
    pub eid: i32,
    /// `false` when the entity has no live record: the pass skips it.
    pub present: bool,
    pub pos: Vec3,
    pub chunk: ChunkPos,
    pub level: beichen_world::LevelId,
    pub range: f64,
    /// `Player.gamemode == GAMEMODE_SPECTATOR` (false for non-players).
    pub spectator: bool,
    /// `Player.getCamera() == this`: the player is not watching another entity
    /// (`Player.camera == None`). True for non-players, which have no camera.
    pub camera_self: bool,
}

/// The subject side of `ServerPlayer.broadcastToPlayer`
/// (ServerPlayer), split by the viewer's kind.
///
/// Vanilla: `if (player.isSpectator()) return this.getCamera() == this;`
/// else `return this.isSpectator() ? false : super.broadcastToPlayer(player)`.
/// `Entity.broadcastToPlayer` is `true` for non-players (Entity),
/// which is what `Broadcast::of(false, true)` yields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broadcast {
    /// Visible to non-spectator viewers: the subject is not a spectator.
    pub to_players: bool,
    /// Visible to spectator viewers: the subject is its own camera.
    pub to_spectators: bool,
}

impl Broadcast {
    /// `ServerPlayer.broadcastToPlayer` for a subject with this gamemode and camera.
    pub const fn of(spectator: bool, camera_self: bool) -> Self {
        Self { to_players: !spectator, to_spectators: camera_self }
    }
}

impl EntitySnap {
    /// The subject's `broadcastToPlayer` inputs (see [`Broadcast`]).
    pub const fn broadcast(&self) -> Broadcast {
        Broadcast::of(self.spectator, self.camera_self)
    }
}

/// One pairing transition. In a viewer pass `id` is the entity; in an entity
/// pass it is the viewer. `add` sends the pairing bundle, otherwise the pair
/// is removed with `ClientboundRemoveEntitiesPacket`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub id: i32,
    pub add: bool,
}

/// The server's entity table — every trackable entity (players included).
pub struct EntityTracker {
    /// eid → tracked record.
    pub tracked: FxHashMap<i32, TrackedEntity>,
    /// eids whose viewers must be re-evaluated (entity crossed a chunk
    /// boundary, or a viewer did, or join/leave).
    pub dirty: FxHashSet<i32>,
    /// Player eids whose viewer must be fully re-evaluated against every
    /// entity (a viewer crossed a chunk boundary, received newly tracked
    /// chunks, or (re)joined — `ChunkMap.updatePlayers(moved)`).
    pub viewer_dirty: FxHashSet<i32>,
    /// Player eids whose continuous XZ position changed inside their current
    /// chunk. Chunk visibility cannot change on such a move, but the exact
    /// horizontal distance term of `can_track` can cross a tracking boundary,
    /// so these viewers receive the direct spatial re-evaluation without a
    /// whole-tracker snapshot.
    pub viewer_pos_dirty: FxHashSet<i32>,
    /// Entities whose rider chain changed (a mount, a dismount, a record insert): `entity_sync_tick` recomputes their
    /// `rider_range` before the next pass reads it.
    pub riders_dirty: FxHashSet<i32>,
    next_recheck: u32,
    /// `tracked` copied in its map order by the server before a viewer pass.
    /// Reused across ticks (never reallocated while the entity count holds).
    pub snaps: Vec<EntitySnap>,
    /// Transition scratch of one pass (reused).
    pub changes: Vec<Change>,
}

impl Default for EntityTracker {
    fn default() -> Self {
        Self {
            tracked: FxHashMap::default(),
            dirty: FxHashSet::default(),
            viewer_dirty: FxHashSet::default(),
            viewer_pos_dirty: FxHashSet::default(),
            riders_dirty: FxHashSet::default(),
            next_recheck: 0,
            snaps: Vec::new(),
            changes: Vec::new(),
        }
    }
}

impl EntityTracker {
    /// `ChunkMap.updatePlayerPos`-style incremental viewer maintenance:
    /// called when an entity crosses a chunk or a player crosses a chunk —
    /// vanilla `updatePlayerStatus(player, added)` + `updatePlayers(moved)`.
    /// Returns `(entity_eid, viewer_conn_id, add?)` decisions; the caller
    /// resolves packet bytes.
    pub fn mark_dirty(&mut self, eid: i32) {
        self.dirty.insert(eid);
    }

    /// Mark a VIEWER (player) as chunk-moved: re-evaluate this viewer
    /// against every tracked entity (`ChunkMap.updatePlayers(moved)`) —
    /// O(E), not O(P·E).
    pub fn mark_viewer_dirty(&mut self, eid: i32) {
        self.viewer_pos_dirty.remove(&eid);
        self.viewer_dirty.insert(eid);
    }

    /// Mark a VIEWER (player) as continuously moved inside the same chunk:
    /// re-evaluate the exact distance term against nearby entities, without
    /// the chunk-visibility pass a full [`Self::mark_viewer_dirty`] implies.
    /// A full dirty mark already covers the positional move.
    pub fn mark_viewer_pos_dirty(&mut self, eid: i32) {
        if !self.viewer_dirty.contains(&eid) {
            self.viewer_pos_dirty.insert(eid);
        }
    }

    /// A rider chain changed around `eid` (see [`EntityTracker::riders_dirty`]).
    pub fn mark_riders_dirty(&mut self, eid: i32) {
        self.riders_dirty.insert(eid);
    }

    /// Periodic safety re-evaluation every 80 ticks (avoids O(P²) every
    /// tick while never letting a stale pairing linger — vanilla evaluates
    /// on move events; this is our fallback for missed edges).
    pub fn tick(&mut self) -> bool {
        self.next_recheck += 1;
        self.next_recheck >= 80
    }

    pub fn reset_recheck(&mut self) {
        self.next_recheck = 0;
    }
}

/// The viewer-side reads of [`can_track`] and of the passes below: the
/// `Player` fields that decide whether one tracked entity is paired with a
/// viewer. `Player` implements it; the tracker's equivalence test implements
/// it on a stub.
pub trait TrackViewer {
    /// `Player.level`.
    fn track_level(&self) -> beichen_world::LevelId;
    /// `Player.gamemode == GAMEMODE_SPECTATOR`.
    fn track_is_spectator(&self) -> bool;
    /// `Player.isChunkTracked(pos)`.
    fn track_chunk_tracked(&self, pos: ChunkPos) -> bool;
    /// `Player.position()`; only x and z are read.
    fn track_pos(&self) -> Vec3;
    /// `ChunkTrackingView.viewDistance`, in chunks.
    fn track_view_distance(&self) -> i32;
    /// `Player#hideEntity`: whether this viewer keeps `eid` untracked. False by default.
    fn track_hides(&self, _eid: i32) -> bool {
        false
    }
}

impl TrackViewer for Player {
    fn track_level(&self) -> beichen_world::LevelId {
        self.level
    }
    fn track_is_spectator(&self) -> bool {
        self.gamemode == crate::GAMEMODE_SPECTATOR
    }
    fn track_chunk_tracked(&self, pos: ChunkPos) -> bool {
        self.is_chunk_tracked(pos)
    }
    fn track_pos(&self) -> Vec3 {
        self.pos
    }
    fn track_view_distance(&self) -> i32 {
        self.view.view_distance
    }

    fn track_hides(&self, eid: i32) -> bool {
        self.hides_entity(eid)
    }
}

impl Player {
    /// `Player#hideEntity` (`Player.hidden_entities`): the entity is not paired with this viewer.
    pub fn hides_entity(&self, eid: i32) -> bool {
        self.hidden_entities.contains(&eid)
    }
}

/// `ChunkMap.isChunkTracked` visibility check + distance rule
/// (ChunkMap) + `broadcastToPlayer` (see [`Broadcast`]).
/// `viewer` = observing player, `entity_pos` = tracked entity position.
/// Vanilla `ServerPlayer.broadcastToPlayer` (ServerPlayer): a
/// spectator entity is never broadcast to non-spectator viewers; it reaches
/// spectator viewers only when it is its own camera (`getCamera() == this`).
/// `isInvisibleTo` (Entity) additionally hides spectators from
/// non-spectators via the invisible shared flag
/// (`ServerPlayer.updateInvisibilityStatus`, .../ServerPlayer).
pub fn can_track<V: TrackViewer + ?Sized>(
    viewer: &V,
    entity_level: beichen_world::LevelId,
    entity_pos: Vec3,
    entity_chunk: ChunkPos,
    range: f64,
    entity_broadcast: Broadcast,
) -> bool {
    // A tracking range of 0 means "never sent" (vanilla's
    // `ChunkMap.TrackedEntity` pairs only when
    // `player.distanceToSqr(entity) < range * range`; `Marker` relies on
    // exactly this, `Marker`). The port's horizontal
    // `dist_sq <= visible²` comparison below would otherwise pair an
    // entity sitting in the viewer's own XZ column.
    if range <= 0.0 {
        return false;
    }
    // `Entity.level != viewer.level` → never broadcast across levels
    // (vanilla keeps a `ChunkMap` per `ServerLevel`; an entity only ever
    // pairs with viewers in its own level).
    if entity_level != viewer.track_level() {
        return false;
    }
    // Distance first: it is pure arithmetic on the viewer, and every pair
    // that fails it would otherwise pay the chunk-set probe below (the
    // per-pair cost of the O(players × entities) pass). The conjunction is
    // order-independent — every check is a pure predicate.
    let vp = viewer.track_pos();
    let dx = vp.x - entity_pos.x;
    let dz = vp.z - entity_pos.z;
    let dist_sq = dx * dx + dz * dz;
    let view_blocks = (viewer.track_view_distance() * 16) as f64;
    let visible = range.min(view_blocks);
    if dist_sq > visible * visible {
        return false;
    }
    // `ServerPlayer.broadcastToPlayer` (ServerPlayer): a spectator
    // subject is hidden from non-spectator viewers (dead→spectator corpses must not
    // linger on screens); a spectator viewer sees a subject only while that subject
    // is its own camera (`getCamera() == this`). Non-players are `Broadcast::of(false, true)`.
    let broadcast_ok = if viewer.track_is_spectator() {
        entity_broadcast.to_spectators
    } else {
        entity_broadcast.to_players
    };
    if !broadcast_ok {
        return false;
    }
    // `ChunkMap.isChunkTracked`: the chunk is inside the view AND the client
    // has it.
    viewer.track_chunk_tracked(entity_chunk)
}

/// Viewer pass: `ChunkMap.TrackedEntity.updatePlayers` for one moved viewer
/// (ChunkMap). `pairs` yields every tracked entity in tracked
/// order with whether this viewer is paired with it right now; the transitions
/// are pushed in that order and applied by the caller. An entity without a
/// live record (`present == false`) is skipped, as is the viewer itself.
pub fn viewer_changes<V, I>(viewer_cid: i32, viewer: &V, pairs: I, out: &mut Vec<Change>)
where
    V: TrackViewer + ?Sized,
    I: IntoIterator<Item = (EntitySnap, bool)>,
{
    for (e, seen) in pairs {
        if e.eid == viewer_cid || !e.present {
            continue;
        }
        let visible = can_track(viewer, e.level, e.pos, e.chunk, e.range, e.broadcast())
            && !viewer.track_hides(e.eid);
        if visible != seen {
            out.push(Change { id: e.eid, add: visible });
        }
    }
}

/// Entity pass: `ChunkMap.updatePlayerStatus` for one entity against every
/// player. `viewers` yields `(cid, player, seen)` in player order; the
/// entity itself is skipped. The caller checks that the entity is present.
pub fn entity_changes<'a, V, I>(e: &EntitySnap, viewers: I, out: &mut Vec<Change>)
where
    V: TrackViewer + 'a,
    I: IntoIterator<Item = (i32, &'a V, bool)>,
{
    for (cid, viewer, seen) in viewers {
        if cid == e.eid {
            continue;
        }
        let visible = can_track(viewer, e.level, e.pos, e.chunk, e.range, e.broadcast())
            && !viewer.track_hides(e.eid);
        if visible != seen {
            out.push(Change { id: cid, add: visible });
        }
    }
}

/// `ServerEntity.sendChanges` movement branch (ServerEntity).
/// `conn_send` delivers a packet body (`id|payload`, both pre-encoded) to
/// one viewer. Returns nothing; emits packets via `out`.
pub struct SendCtx<'a> {
    pub now_tick: u64,
    /// Packet writer: `(viewers, id, body)` — body excludes the VarInt id.
    pub emit: &'a mut dyn FnMut(&FxHashSet<i32>, PacketIdArg, Bytes),
    /// Same but also to the entity's own conn when the entity is a player.
    pub emit_and_self: &'a mut dyn FnMut(&FxHashSet<i32>, Option<i32>, PacketIdArg, Bytes),
}

pub type PacketIdArg = i32;

/// `ServerEntity.sendChanges` (ServerEntity): snap `tickCount` up to
/// the next `updateInterval` boundary — `tickCount / updateInterval *
/// updateInterval + updateInterval` — so the position branch runs this pass.
fn snap_tick_for_sync(tick_count: u32, update_interval: u32) -> u32 {
    if update_interval == NEVER_UPDATE_INTERVAL {
        // `UpdateInterval.NEVER.nextInterval` is 0 (UpdateInterval).
        return 0;
    }
    tick_count / update_interval * update_interval + update_interval
}

/// What one `sendChanges` pass sends for a moving entity
/// (`ServerEntity.createMovePacket`, ServerEntity).
#[derive(Debug, Clone, PartialEq)]
enum MovePacket {
    /// `ClientboundEntityPositionSyncPacket`: the entity's `PositionPath` and rotation.
    PositionSync,
    /// `MoveEntityPos` (`rot == false`) or `MoveEntityPosRot` (`rot == true`), with the encoded
    /// `VecDelta` (linear, or stepped when the path has steps).
    Pos { delta: wp::VecDelta, rot: bool },
    /// `MoveEntityRot`.
    Rot,
    /// Nothing to send this pass.
    None,
}

/// `ServerEntity.createMovePacket` (ServerEntity). `wasOnGround`
/// and `teleportDelay` reset only on the forced-sync branch (ServerEntity),
/// not when a sync is chosen after `tryEncode` fails.
fn forces_position_sync(tr: &TrackedEntity, on_ground: bool) -> bool {
    tr.requires_precise_position
        || tr.teleport_delay > 400
        || tr.was_riding
        || tr.was_on_ground != on_ground
}

fn choose_move_packet(
    tr: &mut TrackedEntity,
    path: &wp::PositionPath,
    on_ground: bool,
    should_send_position: bool,
    should_send_rotation: bool,
) -> MovePacket {
    if forces_position_sync(tr, on_ground) {
        tr.was_on_ground = on_ground;
        tr.teleport_delay = 0;
        return MovePacket::PositionSync;
    }
    if !should_send_position {
        return if should_send_rotation { MovePacket::Rot } else { MovePacket::None };
    }
    match try_encode_path(&tr.codec, path) {
        Some(delta)
            if !full_precision_encoding_required(
                tr.is_item,
                tr.vertical_collision,
                tr.horizontal_collision,
                path.end_position(),
                &delta,
            ) =>
        {
            MovePacket::Pos { delta, rot: should_send_rotation }
        }
        _ => MovePacket::PositionSync,
    }
}

/// `VecDeltaCodec.encodingPrecisionLoss` (VecDeltaCodec): `decode(encode(d)) - d`.
fn encoding_precision_loss(d: f64) -> f64 {
    enc(d) as f64 / 4096.0 - d
}

/// `VecDelta.hasDeltaX` / `hasDeltaZ` (VecDelta): any non-zero step on the axis.
fn delta_has_axis(delta: &wp::VecDelta, z: bool) -> bool {
    match delta {
        wp::VecDelta::Linear { xa, za, .. } => if z { *za != 0 } else { *xa != 0 },
        wp::VecDelta::Stepped { steps, .. } => steps.iter().any(|s| if z { s.za != 0 } else { s.xa != 0 }),
    }
}

/// `ServerEntity.isFullPrecisionEncodingRequired` (ServerEntity):
/// an `ItemEntity` that collided on an axis whose absolute position would lose
/// precision in the quantised delta is sent as an absolute sync.
fn full_precision_encoding_required(
    is_item: bool,
    vertical_collision: bool,
    horizontal_collision: bool,
    pos: Vec3,
    delta: &wp::VecDelta,
) -> bool {
    if !is_item {
        return false;
    }
    let (has_dx, has_dz) = (delta_has_axis(delta, false), delta_has_axis(delta, true));
    let loss_x = encoding_precision_loss(pos.x) != 0.0;
    let loss_z = encoding_precision_loss(pos.z) != 0.0;
    (vertical_collision && ((has_dx && loss_x) || (has_dz && loss_z)))
        || (horizontal_collision && ((has_dx && loss_z) || (has_dz && loss_x)))
}


/// Run one entity's `sendChanges`. `_self_conn` = conn id of the entity when
/// it's a player (so `sendToTrackingPlayersAndSelf` reaches it).
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub fn send_changes(
    tr: &mut TrackedEntity,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    y_head_rot: f32,
    on_ground: bool,
    delta: Vec3,
    self_conn: Option<i32>,
    dirty_meta: Option<Vec<EntityDataItem>>,
    is_passenger: bool,
    mut emit: impl FnMut(&SmallSeenBy, i32, Bytes),
) {
    send_changes_dyn(
        tr,
        pos,
        y_rot,
        x_rot,
        y_head_rot,
        on_ground,
        delta,
        self_conn,
        dirty_meta,
        is_passenger,
        &mut emit,
    )
}

/// Run one entity's `sendChanges`, skipping packet encoding and allocation
/// when `tr.seen_by.is_empty()` while still advancing all `TrackedEntity`
/// state identically to [`send_changes`].
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub fn send_changes_if_viewed(
    tr: &mut TrackedEntity,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    y_head_rot: f32,
    on_ground: bool,
    delta: Vec3,
    self_conn: Option<i32>,
    dirty_meta: Option<Vec<EntityDataItem>>,
    is_passenger: bool,
    mut emit: impl FnMut(&SmallSeenBy, i32, Bytes),
) {
    let encode_packets = !tr.seen_by.is_empty();
    send_changes_inner(
        tr,
        pos,
        y_rot,
        x_rot,
        y_head_rot,
        on_ground,
        delta,
        self_conn,
        dirty_meta,
        is_passenger,
        encode_packets,
        &mut emit,
    )
}

/// Non-generic core of [`send_changes`], compiled once inside `libbeichen_player.rlib`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub fn send_changes_dyn(
    tr: &mut TrackedEntity,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    y_head_rot: f32,
    on_ground: bool,
    delta: Vec3,
    self_conn: Option<i32>,
    dirty_meta: Option<Vec<EntityDataItem>>,
    is_passenger: bool,
    emit: &mut dyn FnMut(&SmallSeenBy, i32, Bytes),
) {
    send_changes_inner(
        tr,
        pos,
        y_rot,
        x_rot,
        y_head_rot,
        on_ground,
        delta,
        self_conn,
        dirty_meta,
        is_passenger,
        true,
        emit,
    )
}

/// Distance threshold (32 blocks) beyond which idle mob rotation/head-rotation
/// 1-step micro-jitter (~1.4°) is culled to save wire bandwidth.
const DISTANT_ROT_DEADBAND_DIST_SQ: f64 = 32.0 * 32.0;
/// Distance threshold (48 blocks) beyond which non-player, non-projectile mob
/// movement updates halve their tick cadence when not forced by sync/metadata.
const DISTANT_THROTTLE_DIST_SQ: f64 = 48.0 * 48.0;
/// Slab chunk size for thread-local entity packet encoding.
const ENTITY_PKT_SLAB_BYTES: usize = 4096;

/// Encode a small entity packet into a thread-local scratch `Vec` and slice a
/// zero-copy `Bytes` out of a 4 KiB thread-local `BytesMut` slab, eliminating
/// per-packet `malloc`/`free` churn across thousands of tracked entities.
#[inline]
fn encode_entity_packet(f: impl FnOnce(&mut Vec<u8>)) -> Bytes {
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<u8>, BytesMut)> =
            std::cell::RefCell::new((Vec::with_capacity(128), BytesMut::with_capacity(ENTITY_PKT_SLAB_BYTES)));
    }
    SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (scratch, slab) = &mut *guard;
        scratch.clear();
        f(scratch);
        let len = scratch.len();
        if slab.capacity() < len {
            *slab = BytesMut::with_capacity(ENTITY_PKT_SLAB_BYTES.max(len));
        }
        slab.extend_from_slice(scratch);
        if scratch.capacity() > 4096 {
            scratch.clear();
            scratch.shrink_to(256);
        }
        slab.split().freeze()
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn send_changes_inner(
    tr: &mut TrackedEntity,
    pos: Vec3,
    y_rot: f32,
    x_rot: f32,
    y_head_rot: f32,
    on_ground: bool,
    delta: Vec3,
    _self_conn: Option<i32>,
    dirty_meta: Option<Vec<EntityDataItem>>,
    is_passenger: bool,
    has_viewers: bool,
    emit: &mut dyn FnMut(&SmallSeenBy, i32, Bytes),
) {
    let y_rot_b = pack_degrees(y_rot);
    let x_rot_b = pack_degrees(x_rot);
    let metadata_dirty = dirty_meta.is_some();

    // `ServerEntity.sendChanges` (ServerEntity): `updateTracking(currentPosition)` runs
    // first. A stepped tracker consumes `Entity.syncPosition` itself (SteppedInterpolationTracker:
    // 50-52), so the snap below only applies to the `NO_OP` tracker, as in vanilla.
    if let Some(st) = tr.stepped.as_mut() {
        st.update_tracking(pos, &mut tr.sync_position);
    }
    // `ServerEntity.sendChanges` (ServerEntity): `Entity.syncPosition`
    // snaps `tickCount` up to the next `updateInterval` boundary so the
    // position branch below runs this pass, then clears the flag.
    if tr.sync_position {
        tr.tick_count = snap_tick_for_sync(tr.tick_count, tr.update_interval);
        tr.sync_position = false;
    }

    // Distance-tiered mob LOD: players, projectiles, items, and close entities
    // (< 32 blocks) always keep 100% vanilla cadence and 1-step angular precision.
    let lod_eligible = !tr.is_player
        && !tr.is_arrow
        && !tr.is_item
        && !tr.fall_flying
        && tr.acceleration_power.is_none()
        && tr.min_viewer_dist_sq > DISTANT_ROT_DEADBAND_DIST_SQ;
    let distant_throttled = lod_eligible
        && tr.min_viewer_dist_sq > DISTANT_THROTTLE_DIST_SQ
        && !forces_position_sync(tr, on_ground)
        && !tr.needs_sync
        && !metadata_dirty
        && !tr.sync_velocity
        && tr.update_interval > 0
        && tr.update_interval < 6
        && ((tr.tick_count / tr.update_interval) & 1) == 1;

    if (tr.update_due() && !distant_throttled) || tr.needs_sync || metadata_dirty {
        let rot_deadband: i16 = if lod_eligible { 1 } else { 0 };
        let dy_rot = (y_rot_b.wrapping_sub(tr.last_sent_y_rot) as i8 as i16).abs();
        let dx_rot = (x_rot_b.wrapping_sub(tr.last_sent_x_rot) as i8 as i16).abs();
        let should_send_rotation = dy_rot > rot_deadband || dx_rot > rot_deadband;
        // `ServerEntity.sendChanges` passenger branch (ServerEntity)
        // skips the else branch that bumps `teleportDelay` (ServerEntity).
        if !is_passenger {
            tr.teleport_delay += 1;
        }
        // `ServerEntity.sendChanges` (ServerEntity): arrows always
        // send position and rotation; everything else sends a position only when
        // it moved (`lengthSqr >= 7.62939453125E-6`) or every 60 ticks.
        let (should_send_position, should_send_rot) = if tr.is_arrow {
            (true, true)
        } else {
            let position_changed = tr.codec.delta_len_sqr(pos) >= 7.62939453125e-6;
            (position_changed || tr.tick_count % 60 == 0, should_send_rotation)
        };
        // `PositionPath position = interpolationTracker.getPositionPath(currentPosition); clear();`
        // (ServerEntity) on the non-passenger branch; the passenger branch only
        // `clear()`s it (ServerEntity).
        let needs_sync_now = tr.needs_sync;
        let path = match tr.stepped.as_mut() {
            Some(st) if !is_passenger => {
                let path = st.position_path(pos, needs_sync_now);
                st.clear();
                path
            }
            Some(st) => {
                st.clear();
                wp::PositionPath::Linear { end: pos }
            }
            None => wp::PositionPath::Linear { end: pos },
        };
        // Riding entities send only a rotation, unfiltered (ServerEntity).
        let kind = if !is_passenger {
            choose_move_packet(tr, &path, on_ground, should_send_position, should_send_rot)
        } else if should_send_rotation {
            MovePacket::Rot
        } else {
            MovePacket::None
        };
        let mut packet: Option<(i32, Bytes)> = None;
        let mut sent_position = false;
        let mut sent_rotation = false;
        let mut sent_head = false;
        match kind {
            MovePacket::PositionSync => {
                if has_viewers {
                    // `ClientboundEntityPositionSyncPacket.of` (ServerEntity, 229):
                    // the absolute position with the entity's float rotations
                    // (body AND head yaw). The head yaw rides this packet, so
                    // `lastSentYHeadRot` advances with it below and no separate
                    // RotateHead follows on the same pass.
                    let body = encode_entity_packet(|b| {
                        wp::EntityPositionSync {
                            id: tr.eid,
                            position: path,
                            y_rot,
                            x_rot,
                            y_head_rot,
                            on_ground,
                        }
                        .encode(b);
                    });
                    packet = Some((wp::EntityPositionSync::ID, body));
                }
                sent_position = true;
                sent_rotation = true;
                sent_head = true;
            }
            MovePacket::Pos { delta, rot: true } => {
                if has_viewers {
                    let body = encode_entity_packet(|b| {
                        wp::MoveEntityPosRot {
                            entity_id: tr.eid,
                            delta,
                            y_rot: Angle(y_rot_b),
                            x_rot: Angle(x_rot_b),
                            on_ground,
                        }
                        .encode(b);
                    });
                    packet = Some((wp::MoveEntityPosRot::ID, body));
                }
                sent_position = true;
                sent_rotation = true;
            }
            MovePacket::Pos { delta, rot: false } => {
                if has_viewers {
                    let body = encode_entity_packet(|b| {
                        wp::MoveEntityPos {
                            entity_id: tr.eid,
                            delta,
                            on_ground,
                        }
                        .encode(b);
                    });
                    packet = Some((wp::MoveEntityPos::ID, body));
                }
                sent_position = true;
            }
            MovePacket::Rot => {
                if has_viewers {
                    let body = encode_entity_packet(|b| {
                        wp::MoveEntityRot {
                            entity_id: tr.eid,
                            y_rot: Angle(y_rot_b),
                            x_rot: Angle(x_rot_b),
                            on_ground,
                        }
                        .encode(b);
                    });
                    packet = Some((wp::MoveEntityRot::ID, body));
                }
                sent_rotation = true;
            }
            MovePacket::None => {}
        }

        // `trackDelta` → `set_entity_motion` when delta changed enough
        // (ServerEntity; skip projectile-bundle special case).
        if (tr.track_delta || tr.needs_sync || tr.fall_flying) && !is_passenger {
            let diff = (delta.x - tr.last_sent_movement.x).powi(2)
                + (delta.y - tr.last_sent_movement.y).powi(2)
                + (delta.z - tr.last_sent_movement.z).powi(2);
            let moving = delta.x * delta.x + delta.y * delta.y + delta.z * delta.z;
            if diff > 1.0e-7 || (diff > 0.0 && moving == 0.0) {
                tr.last_sent_movement = delta;
                if has_viewers {
                    let body = encode_entity_packet(|b| {
                        wp::SetEntityMotion { id: tr.eid, movement: delta }.encode(b);
                    });
                    // `ServerEntity`: an `AbstractHurtingProjectile`
                    // sends its motion inside a `ClientboundBundlePacket` with the
                    // current `accelerationPower`; the client re-applies that push
                    // every tick (`AbstractHurtingProjectile.applyInertia`), so a
                    // deflection that changes it (a breeze's halving) has to reach
                    // the client with the new velocity or the two diverge.
                    if let Some(power) = tr.acceleration_power {
                        emit(&tr.seen_by, wp::BundleDelimiter::ID, Bytes::new());
                        emit(&tr.seen_by, wp::SetEntityMotion::ID, body);
                        let pbody = encode_entity_packet(|b| {
                            wp::ProjectilePower { id: tr.eid, power }.encode(b);
                        });
                        emit(&tr.seen_by, wp::ProjectilePower::ID, pbody);
                        emit(&tr.seen_by, wp::BundleDelimiter::ID, Bytes::new());
                    } else {
                        emit(&tr.seen_by, wp::SetEntityMotion::ID, body);
                    }
                }
            }
        }

        if let Some((id, body)) = packet {
            emit(&tr.seen_by, id, body);
        }
        if let Some(items) = dirty_meta {
            if has_viewers {
                let body = encode_entity_packet(|b| {
                    VarInt(tr.eid).encode(b);
                    mc_protocol::metadata::encode_packed(&items, b);
                });
                emit(&tr.seen_by, wp::SetEntityData::ID, body);
            }
        }
        // Passenger branch: `positionCodec.setBase(currentPosition)` (ServerEntity).
        if sent_position || is_passenger {
            tr.codec.set_base(pos);
        }
        if sent_rotation {
            tr.last_sent_y_rot = y_rot_b;
            tr.last_sent_x_rot = x_rot_b;
        }
        if sent_head {
            tr.last_sent_y_head_rot = pack_degrees(y_head_rot);
        }
        // `wasRiding` (ServerEntity, 198).
        tr.was_riding = is_passenger;

        // `RotateHead` — head yaw to trackers (ServerEntity).
        // Distant mobs (> 32 blocks) apply the same 1-step deadband as body yaw/pitch.
        let y_head_b = pack_degrees(y_head_rot);
        let d_head = (y_head_b.wrapping_sub(tr.last_sent_y_head_rot) as i8 as i16).abs();
        if d_head > rot_deadband {
            if has_viewers {
                let body = encode_entity_packet(|b| {
                    wp::RotateHead { entity_id: tr.eid, y_head_rot: Angle(y_head_b) }.encode(b);
                });
                emit(&tr.seen_by, wp::RotateHead::ID, body);
            }
            tr.last_sent_y_head_rot = y_head_b;
        }
        tr.needs_sync = false;
    }
    tr.tick_count += 1;
    // `ServerEntity.sendChanges` velocity tail (`ServerEntity`): after `tickCount++`, outside the
    // update-interval branch, so a hit's velocity leaves on any pass. `sendToTrackingPlayersAndSelf`: the viewers are
    // sent here; a player's own copy is written by the server's pass, which clears its `hurt_marked`.
    if tr.sync_velocity {
        tr.sync_velocity = false;
        if has_viewers {
            let body = encode_entity_packet(|b| {
                wp::SetEntityMotion { id: tr.eid, movement: delta }.encode(b);
            });
            emit(&tr.seen_by, wp::SetEntityMotion::ID, body);
        }
    }
}

#[cfg(test)]
mod sync_position_tests {
    use super::snap_tick_for_sync;

    /// `ServerEntity`: a `syncPosition` snap must land on an
    /// `updateInterval` boundary, so `tickCount % updateInterval == 0` holds
    /// for the position branch that follows.
    #[test]
    fn sync_snap_lands_on_interval_boundary() {
        for interval in [1u32, 2, 3, 20] {
            for tick in 0..100u32 {
                let snapped = snap_tick_for_sync(tick, interval);
                assert_eq!(snapped % interval, 0, "tick {tick} interval {interval}");
                assert!(snapped > tick, "tick {tick} interval {interval}");
                assert!(snapped - tick <= interval, "tick {tick} interval {interval}");
            }
        }
    }
}

#[cfg(test)]
mod move_packet_tests {
    use super::*;
    use beichen_world::LevelId;
    use mc_protocol::Decode;

    /// A tracker whose position base sits at `(0, 64, 0)`, so deltas to nearby
    /// positions stay inside `i16`.
    fn tracked(name: &str) -> TrackedEntity {
        let mut tr = TrackedEntity::new(7, 0, name, Vec3::new(0.0, 64.0, 0.0), LevelId(0));
        tr.codec.set_base(Vec3::new(0.0, 64.0, 0.0));
        tr.needs_sync = false;
        tr
    }

    /// Packet ids one `sendChanges` pass emits for `tr` at `pos`.
    fn ids(tr: &mut TrackedEntity, pos: Vec3) -> Vec<i32> {
        let mut out = Vec::new();
        send_changes(tr, pos, 0.0, 0.0, 0.0, true, Vec3::default(), None, None, false, |_, id, _| out.push(id));
        out
    }

    /// `ServerEntity`: arrows always send position and rotation.
    #[test]
    fn arrows_send_position_and_rotation_every_pass() {
        let mut tr = tracked("minecraft:arrow");
        assert_eq!(ids(&mut tr, Vec3::new(0.0, 64.0, 0.0)), vec![wp::MoveEntityPosRot::ID]);
    }

    /// `ServerEntity`: `syncVelocity` (`markHurt`, Entity) leaves on the next pass even when
    /// the update interval skips it, carries the entity's current velocity, and clears the flag.
    #[test]
    fn sync_velocity_leaves_on_a_pass_the_interval_skips() {
        let mut tr = tracked("minecraft:zombie");
        tr.tick_count = 1;
        assert!(!tr.update_due());
        tr.sync_velocity = true;
        let mut out = Vec::new();
        let velocity = Vec3::new(0.3, 0.4, -0.2);
        send_changes(&mut tr, Vec3::new(0.0, 64.0, 0.0), 0.0, 0.0, 0.0, true, velocity, None, None, false, |_, id, body| {
            out.push((id, body))
        });
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, wp::SetEntityMotion::ID);
        let mut expected = Vec::new();
        wp::SetEntityMotion { id: 7, movement: velocity }.encode(&mut expected);
        assert_eq!(out[0].1, expected);
        assert!(!tr.sync_velocity);
    }

    /// `ServerEntity`: the velocity tail follows the move packet and the head rotation of the same pass.
    #[test]
    fn sync_velocity_follows_the_move_packet_of_its_pass() {
        let mut tr = tracked("minecraft:zombie");
        tr.sync_velocity = true;
        assert_eq!(
            ids(&mut tr, Vec3::new(0.5, 64.0, 0.0)),
            vec![wp::MoveEntityPos::ID, wp::SetEntityMotion::ID],
        );
    }

    /// `ServerEntity`: `getRequiresPrecisePosition` forces the absolute sync.
    #[test]
    fn precise_position_forces_an_absolute_sync() {
        let mut tr = tracked("minecraft:falling_block");
        tr.requires_precise_position = true;
        let pos = Vec3::new(0.0, 64.0, 0.0);
        assert_eq!(choose_move_packet(&mut tr, &linear(pos), true, true, false), MovePacket::PositionSync);
    }

    /// `ServerEntity`: a riding entity sends only its rotation
    /// (unfiltered), never its position, and the position base follows it.
    #[test]
    fn passenger_sends_only_rotation_and_resets_the_position_base() {
        let moved = Vec3::new(3.0, 64.0, 0.0);
        let mut turned = tracked("minecraft:zombie");
        let mut out = Vec::new();
        send_changes(&mut turned, moved, 90.0, 0.0, 0.0, true, Vec3::default(), None, None, true, |_, id, _| out.push(id));
        assert_eq!(out, vec![wp::MoveEntityRot::ID]);
        assert_eq!(turned.codec.delta_len_sqr(moved), 0.0);
        assert!(turned.was_riding);
        assert_eq!(turned.last_sent_y_rot, pack_degrees(90.0));

        // Same rotation, moved position: a rider sends nothing.
        let mut still = tracked("minecraft:zombie");
        let mut out = Vec::new();
        send_changes(&mut still, moved, 0.0, 0.0, 0.0, true, Vec3::default(), None, None, true, |_, id, _| out.push(id));
        assert!(out.is_empty(), "no rotation change, so no packet: {out:?}");
    }

    /// `ServerEntity`: `x = 0.1` quantises to 410/4096, which loses
    /// precision, so an item on a collided axis is sent as an absolute sync.
    #[test]
    fn item_on_a_collided_axis_sends_full_precision() {
        let pos = Vec3::new(0.1, 64.0, 0.1);
        let mut item = tracked("minecraft:item");
        assert_eq!(
            choose_move_packet(&mut item, &linear(pos), true, true, false),
            MovePacket::Pos { delta: lin_delta(410, 0, 410), rot: false },
        );
        let mut item = tracked("minecraft:item");
        item.vertical_collision = true;
        assert_eq!(choose_move_packet(&mut item, &linear(pos), true, true, false), MovePacket::PositionSync);
        // Only `ItemEntity` has the rule.
        let mut other = tracked("minecraft:falling_block");
        other.vertical_collision = true;
        assert_eq!(
            choose_move_packet(&mut other, &linear(pos), true, true, false),
            MovePacket::Pos { delta: lin_delta(410, 0, 410), rot: false },
        );
    }

    /// `VecDeltaCodec.tryEncode` → null (`isDeltaTooBig`) forces the absolute sync.
    #[test]
    fn out_of_range_delta_forces_an_absolute_sync() {
        let mut tr = tracked("minecraft:zombie");
        assert_eq!(
            choose_move_packet(&mut tr, &linear(Vec3::new(9.0, 64.0, 0.0)), true, true, false),
            MovePacket::PositionSync,
        );
    }

    /// `ClientboundEntityPositionSyncPacket.of` carries the entity's head yaw
    /// itself: the packet's yHeadRot field is the head yaw (not body yaw), and
    /// no separate RotateHead follows on the same pass.
    #[test]
    fn position_sync_carries_head_yaw_without_a_rotate_head() {
        let mut tr = tracked("minecraft:zombie");
        tr.teleport_delay = 401; // forces PositionSync in choose_move_packet
        let mut out = Vec::new();
        send_changes(
            &mut tr, Vec3::new(0.0, 64.0, 0.0), 30.0, 10.0, -70.0, true, Vec3::default(), None, None, false,
            |_, id, body| out.push((id, body)),
        );
        assert_eq!(out.len(), 1, "only the sync packet leaves this pass");
        assert_eq!(out[0].0, wp::EntityPositionSync::ID);
        let body = &out[0].1;
        let n = body.len();
        // Trailing fields: yRot | xRot | yHeadRot | onGround.
        assert_eq!(&body[n - 13..n - 9], &30.0f32.to_be_bytes());
        assert_eq!(&body[n - 5..n - 1], &(-70.0f32).to_be_bytes(), "sync carries the head yaw, not body yaw");
        assert_eq!(body[n - 1], 1);
        // Next pass at the same rotations: no RotateHead trail either.
        let mut out2 = Vec::new();
        send_changes(
            &mut tr, Vec3::new(0.0, 64.0, 0.0), 30.0, 10.0, -70.0, true, Vec3::default(), None, None, false,
            |_, id, body| out2.push((id, body)),
        );
        assert!(
            out2.iter().all(|(id, _)| *id != wp::RotateHead::ID),
            "no redundant RotateHead after the sync carried the head yaw"
        );
    }

    /// `SteppedInterpolationTracker` (SteppedInterpolationTracker): a step is recorded
    /// with the ticks since the previous one, and `clear` restarts the count.
    #[test]
    fn stepped_tracker_records_ticks_since_the_last_clear() {
        let mut st = SteppedTracker::default();
        let mut sync = false;
        let p = Vec3::new(1.0, 64.0, 0.0);
        // First `updateTracking` makes `ticksSinceLastStep` 0: no step yet, a linear path.
        st.update_tracking(p, &mut sync);
        assert_eq!(st.position_path(p, false), wp::PositionPath::Linear { end: p });
        st.clear();
        for _ in 0..3 {
            st.update_tracking(p, &mut sync);
        }
        let q = Vec3::new(2.0, 64.0, 0.0);
        assert_eq!(
            st.position_path(q, true),
            wp::PositionPath::Stepped {
                steps: vec![wp::PositionStep { pos: q, tick_offset: 3 }],
                start_immediately: true,
            },
        );
    }

    /// `SteppedInterpolationTracker.updateTracking`: recorded steps move with the
    /// predicted delta of the tick, and `syncPosition` is consumed into a step.
    #[test]
    fn predicted_movement_shifts_recorded_steps() {
        let mut st = SteppedTracker::default();
        let mut sync = true;
        st.update_tracking(Vec3::new(0.0, 64.0, 0.0), &mut sync);
        assert!(!sync, "updateTracking consumes syncPosition");
        st.update_tracking(Vec3::new(0.0, 64.0, 0.0), &mut false);
        st.clear();
        let mut sync = true;
        st.update_tracking(Vec3::new(0.0, 64.0, 0.0), &mut sync);
        st.apply_predicted_movement(Vec3::new(0.5, 0.0, 0.0));
        st.update_tracking(Vec3::new(0.5, 64.0, 0.0), &mut false);
        // The recorded step moved by the predicted delta (`replaceAll(addDelta)`).
        assert_eq!(st.steps[0].pos, Vec3::new(0.5, 64.0, 0.0));
        assert_eq!(st.steps[0].tick_offset, 1);
    }

    /// `VecDeltaCodec.tryEncode(PositionPath)` (VecDeltaCodec): a stepped path encodes one
    /// step per position, each relative to the previous one.
    #[test]
    fn stepped_path_encodes_relative_to_each_step() {
        let codec = VecDeltaCodec::default();
        let path = wp::PositionPath::Stepped {
            steps: vec![
                wp::PositionStep { pos: Vec3::new(0.5, 0.0, 0.0), tick_offset: 2 },
                wp::PositionStep { pos: Vec3::new(1.0, 0.0, 0.0), tick_offset: 1 },
            ],
            start_immediately: true,
        };
        let delta = try_encode_path(&codec, &path).expect("in range");
        assert_eq!(
            delta,
            wp::VecDelta::Stepped {
                steps: vec![
                    wp::VecDeltaStep { ticks: 2, xa: 2048, ya: 0, za: 0 },
                    wp::VecDeltaStep { ticks: 1, xa: 2048, ya: 0, za: 0 },
                ],
                start_immediately: true,
            },
        );
    }

    /// `VecDeltaCodec.encode` is `Math.round`: ties go toward +infinity.
    #[test]
    fn quantiser_rounds_ties_like_java_math_round() {
        assert_eq!(enc(-0.5 / 4096.0), 0);
    }

    fn tracked_with_rot(
        name: &str,
        y_rot: f32,
        x_rot: f32,
        y_head_rot: f32,
        on_ground: bool,
    ) -> TrackedEntity {
        let at = Vec3::new(0.0, 64.0, 0.0);
        let mut tr = TrackedEntity::new(7, 0, name, at, LevelId(0));
        tr.init_from_entity(at, y_rot, x_rot, y_head_rot, on_ground, Vec3::default(), track_deltas_for(name));
        tr.tick_count = 3; // due for the zombie interval, not a 60-tick reminder
        tr
    }

    /// A mob whose head yaw turns while body yaw stays fixed sends only
    /// `RotateHead`, not a body rotation or position sync.
    #[test]
    fn independent_head_only_change_sends_rotate_head_without_body_packet() {
        let mut tr = tracked_with_rot("minecraft:zombie", 30.0, 0.0, -70.0, true);
        let at = Vec3::new(0.0, 64.0, 0.0);
        let mut out = Vec::new();
        send_changes(
            &mut tr,
            at,
            30.0,
            0.0,
            -10.0,
            true,
            Vec3::default(),
            None,
            None,
            false,
            |_, id, body| out.push((id, body)),
        );
        assert_eq!(out.len(), 1, "only the head rotation changes: {:?}", out.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        assert_eq!(out[0].0, wp::RotateHead::ID);
        let p = wp::RotateHead::decode(&mut &out[0].1[..]).expect("RotateHead");
        assert_eq!(p.entity_id, 7);
        assert_eq!(p.y_head_rot.0, pack_degrees(-10.0));
        assert_eq!(tr.last_sent_y_head_rot, pack_degrees(-10.0));
    }

    /// Body and head yaw changes in one pass are sent body-first and head-second,
    /// each with its own angle (the head must not be replaced by the body yaw).
    #[test]
    fn body_rotation_precedes_distinct_head_rotation() {
        let mut tr = tracked_with_rot("minecraft:zombie", 30.0, 0.0, -70.0, true);
        let at = Vec3::new(0.0, 64.0, 0.0);
        let mut out = Vec::new();
        send_changes(
            &mut tr,
            at,
            60.0,
            0.0,
            -10.0,
            true,
            Vec3::default(),
            None,
            None,
            false,
            |_, id, body| out.push((id, body)),
        );
        assert_eq!(
            out.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            vec![wp::MoveEntityRot::ID, wp::RotateHead::ID],
        );
        let body = wp::MoveEntityRot::decode(&mut &out[0].1[..]).expect("MoveEntityRot");
        assert_eq!(body.entity_id, 7);
        assert_eq!(body.y_rot.0, pack_degrees(60.0));
        let head = wp::RotateHead::decode(&mut &out[1].1[..]).expect("RotateHead");
        assert_eq!(head.entity_id, 7);
        assert_eq!(head.y_head_rot.0, pack_degrees(-10.0));
    }

    /// An on-ground change forces `EntityPositionSync`, which carries the
    /// independent head yaw itself; no redundant `RotateHead` follows.
    #[test]
    fn on_ground_change_sends_position_sync_with_distinct_head_yaw() {
        let mut tr = tracked_with_rot("minecraft:zombie", 30.0, 10.0, -70.0, true);
        let at = Vec3::new(0.0, 64.0, 0.0);
        let mut out = Vec::new();
        send_changes(
            &mut tr,
            at,
            30.0,
            10.0,
            -70.0,
            false,
            Vec3::default(),
            None,
            None,
            false,
            |_, id, body| out.push((id, body)),
        );
        assert_eq!(out.len(), 1, "only the position sync leaves this pass");
        assert_eq!(out[0].0, wp::EntityPositionSync::ID);
        let sync = wp::EntityPositionSync::decode(&mut &out[0].1[..]).expect("EntityPositionSync");
        assert_eq!(sync.y_rot, 30.0);
        assert_eq!(sync.x_rot, 10.0);
        assert_eq!(sync.y_head_rot, -70.0, "sync carries the AI head yaw, not body yaw");
        assert!(!sync.on_ground);
    }

    /// Distant-mob LOD throttling must never skip a forced position sync
    /// (on-ground flip, teleport-delay sync, or riding transition).
    #[test]
    fn distant_throttled_entity_still_sends_on_ground_position_sync() {
        let mut tr = tracked_with_rot("minecraft:zombie", 30.0, 10.0, -70.0, true);
        tr.min_viewer_dist_sq = (DISTANT_THROTTLE_DIST_SQ + 1.0).max(DISTANT_ROT_DEADBAND_DIST_SQ + 1.0);
        assert!(tr.update_due() && ((tr.tick_count / tr.update_interval) & 1) == 1, "fixture is in the throttled half");
        let at = Vec3::new(0.0, 64.0, 0.0);
        let mut out = Vec::new();
        send_changes(
            &mut tr,
            at,
            30.0,
            10.0,
            -70.0,
            false,
            Vec3::default(),
            None,
            None,
            false,
            |_, id, body| out.push((id, body)),
        );
        assert_eq!(out.len(), 1, "forced on-ground sync must not be throttled away");
        assert_eq!(out[0].0, wp::EntityPositionSync::ID);
        let sync = wp::EntityPositionSync::decode(&mut &out[0].1[..]).expect("EntityPositionSync");
        assert_eq!(sync.y_head_rot, -70.0);
        assert!(!sync.on_ground);
    }

    fn linear(end: Vec3) -> wp::PositionPath {
        wp::PositionPath::Linear { end }
    }

    fn lin_delta(xa: i16, ya: i16, za: i16) -> wp::VecDelta {
        wp::VecDelta::Linear { xa, ya, za }
    }
}

#[cfg(test)]
mod tracking_equivalence_tests {
    //! The dense snapshot passes ([`viewer_changes`] / [`entity_changes`])
    //! must produce the same pairing transitions, in the same order, as the
    //! per-pair lookup loop they replaced (`reeval_viewer_entities` /
    //! `reeval_entity_viewers` before the snapshot).

    use super::*;
    use beichen_world::LevelId;

    /// A viewer stub: `can_track` reads exactly these six things off a
    /// `Player`, so random worlds of stubs exercise the same decisions.
    #[derive(Clone)]
    struct StubViewer {
        level: LevelId,
        spectator: bool,
        pos: Vec3,
        view_distance: i32,
        /// `Player.is_chunk_tracked` = view box AND `chunk_sender.seen`; the
        /// stub's set only ever holds near chunks, so set membership is the
        /// whole check.
        seen: FxHashSet<ChunkPos>,
    }

    impl TrackViewer for StubViewer {
        fn track_level(&self) -> LevelId {
            self.level
        }
        fn track_is_spectator(&self) -> bool {
            self.spectator
        }
        fn track_chunk_tracked(&self, pos: ChunkPos) -> bool {
            self.seen.contains(&pos)
        }
        fn track_pos(&self) -> Vec3 {
            self.pos
        }
        fn track_view_distance(&self) -> i32 {
            self.view_distance
        }
    }

    /// xorshift64* — deterministic random worlds, no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn f64(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn chunk_of(pos: Vec3) -> ChunkPos {
        ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4)
    }

    fn rand_pos(rng: &mut Rng) -> Vec3 {
        Vec3::new(rng.f64() * 512.0 - 256.0, 64.0, rng.f64() * 512.0 - 256.0)
    }

    fn rand_entity(rng: &mut Rng, eid: i32) -> EntitySnap {
        let pos = rand_pos(rng);
        EntitySnap {
            eid,
            present: rng.below(10) != 0, // 1 in 10: tracked but no live record
            pos,
            chunk: chunk_of(pos),
            level: LevelId(rng.below(2) as u8),
            range: [0.0, 16.0, 32.0, 64.0, 160.0, 320.0][rng.below(6) as usize],
            spectator: rng.below(6) == 0,
            camera_self: rng.below(4) != 0,
        }
    }

    fn rand_viewer(rng: &mut Rng) -> StubViewer {
        let pos = rand_pos(rng);
        let view_distance = 2 + rng.below(8) as i32;
        let c = chunk_of(pos);
        let mut seen = FxHashSet::default();
        for dz in -(view_distance + 2)..=(view_distance + 2) {
            for dx in -(view_distance + 2)..=(view_distance + 2) {
                if rng.below(8) != 0 {
                    seen.insert(ChunkPos::new(c.x + dx, c.z + dz));
                }
            }
        }
        StubViewer {
            level: LevelId(rng.below(2) as u8),
            spectator: rng.below(6) == 0,
            pos,
            view_distance,
            seen,
        }
    }

    /// A random world: tracked entities (players included) + viewers + the
    /// current `seen_by` state.
    #[derive(Clone)]
    struct World {
        /// `tracked` (`EntityTracker::tracked`) — the map order is the packet
        /// order both passes must keep.
        entities: FxHashMap<i32, EntitySnap>,
        viewers: FxHashMap<i32, StubViewer>,
        /// eid → `seen_by`.
        seen: FxHashMap<i32, FxHashSet<i32>>,
    }

    impl World {
        fn random(seed: u64, viewers: i32, entities: i32) -> Self {
            let mut rng = Rng(seed ^ 0x9E37_79B9_7F4A_7C15);
            let mut w = World {
                entities: FxHashMap::default(),
                viewers: FxHashMap::default(),
                seen: FxHashMap::default(),
            };
            for cid in 0..viewers {
                w.viewers.insert(cid, rand_viewer(&mut rng));
            }
            for i in 0..entities {
                let e = rand_entity(&mut rng, 1000 + i);
                w.entities.insert(e.eid, e);
            }
            // Players are tracked entities too (`TrackedEntity` holds them).
            let player_eids: Vec<i32> = w.viewers.keys().copied().collect();
            for cid in player_eids {
                let v = &w.viewers[&cid];
                w.entities.insert(
                    cid,
                    EntitySnap {
                        eid: cid,
                        present: true,
                        pos: v.pos,
                        chunk: chunk_of(v.pos),
                        level: v.level,
                        range: 160.0,
                        spectator: v.spectator,
                        camera_self: true,
                    },
                );
            }
            // Random leftover pairings (an earlier tick's state).
            let eids: Vec<i32> = w.entities.keys().copied().collect();
            let cids: Vec<i32> = w.viewers.keys().copied().collect();
            for eid in eids {
                for cid in &cids {
                    if rng.below(4) == 0 {
                        w.seen.entry(eid).or_default().insert(*cid);
                    }
                }
            }
            w
        }

        /// Move one viewer and one entity a bit (chunk crossings, level
        /// changes, flag flips).
        fn step(&mut self, rng: &mut Rng, viewers: i32, entities: i32) -> (i32, i32) {
            let cid = rng.below(viewers as u64) as i32;
            let eid = if rng.below(3) == 0 {
                rng.below(viewers as u64) as i32
            } else {
                1000 + rng.below(entities as u64) as i32
            };
            {
                let v = self.viewers.get_mut(&cid).unwrap();
                v.pos = Vec3::new(
                    v.pos.x + rng.f64() * 96.0 - 48.0,
                    64.0,
                    v.pos.z + rng.f64() * 96.0 - 48.0,
                );
                if rng.below(10) == 0 {
                    v.level = LevelId(rng.below(2) as u8);
                }
            }
            if let Some(e) = self.entities.get_mut(&eid) {
                e.pos = Vec3::new(
                    e.pos.x + rng.f64() * 96.0 - 48.0,
                    64.0,
                    e.pos.z + rng.f64() * 96.0 - 48.0,
                );
                e.chunk = chunk_of(e.pos);
                if rng.below(8) == 0 {
                    e.spectator = !e.spectator;
                }
                if rng.below(8) == 0 {
                    e.level = LevelId(rng.below(2) as u8);
                }
            }
            (cid, eid)
        }
    }

    /// The pre-snapshot viewer loop (`reeval_viewer_entities` before the
    /// change), as the equivalence oracle: a Vec of eids from the map, a
    /// per-pair `entity_pos` + `tracked` + `seen_by` lookup chain, and the
    /// inline `visible && !was_seen` / `!visible && was_seen` update.
    fn old_viewer_pass(w: &mut World, cid: i32) -> Vec<(i32, bool)> {
        let mut out = Vec::new();
        let eids: Vec<i32> = w.entities.keys().copied().collect();
        for eid in eids {
            if eid == cid {
                continue;
            }
            // `entity_pos(eid)`: None when there is no live record.
            let Some(e) = w.entities.get(&eid).copied() else { continue };
            if !e.present {
                continue;
            }
            let was_seen = w.seen.get(&eid).is_some_and(|s| s.contains(&cid));
            let visible = can_track(
                &w.viewers[&cid],
                e.level,
                e.pos,
                e.chunk,
                e.range,
                e.broadcast(),
            );
            if visible && !was_seen {
                w.seen.entry(eid).or_default().insert(cid);
                out.push((eid, true));
            } else if !visible && was_seen {
                w.seen.get_mut(&eid).unwrap().remove(&cid);
                out.push((eid, false));
            }
        }
        out
    }

    /// The pre-snapshot entity loop (`reeval_entity_viewers` before the
    /// change) — same oracle shape, over the players.
    fn old_entity_pass(w: &mut World, eid: i32) -> Vec<(i32, bool)> {
        let mut out = Vec::new();
        let Some(e) = w.entities.get(&eid).copied() else { return out };
        if !e.present {
            return out;
        }
        let cids: Vec<i32> = w.viewers.keys().copied().collect();
        for cid in cids {
            if cid == eid {
                continue;
            }
            let was = w.seen.get(&eid).is_some_and(|s| s.contains(&cid));
            let visible = can_track(
                &w.viewers[&cid],
                e.level,
                e.pos,
                e.chunk,
                e.range,
                e.broadcast(),
            );
            if visible && !was {
                w.seen.entry(eid).or_default().insert(cid);
                out.push((cid, true));
            } else if !visible && was {
                w.seen.get_mut(&eid).unwrap().remove(&cid);
                out.push((cid, false));
            }
        }
        out
    }

    /// The snapshot viewer pass in the server's shape: the map iterated once
    /// into a dense Vec, zipped back with the map for the `seen_by` bits.
    fn new_viewer_pass(w: &mut World, cid: i32) -> Vec<(i32, bool)> {
        let snaps: Vec<EntitySnap> = w.entities.values().copied().collect();
        let mut out = Vec::new();
        {
            let pairs = snaps.iter().zip(w.entities.iter()).map(|(s, (&eid, _))| {
                assert_eq!(s.eid, eid, "snapshot out of step with the map");
                (*s, w.seen.get(&eid).is_some_and(|set| set.contains(&cid)))
            });
            viewer_changes(cid, &w.viewers[&cid], pairs, &mut out);
        }
        for ch in &out {
            if ch.add {
                w.seen.entry(ch.id).or_default().insert(cid);
            } else {
                w.seen.get_mut(&ch.id).unwrap().remove(&cid);
            }
        }
        out.into_iter().map(|c| (c.id, c.add)).collect()
    }

    fn new_entity_pass(w: &mut World, eid: i32) -> Vec<(i32, bool)> {
        let Some(e) = w.entities.get(&eid).copied() else { return Vec::new() };
        if !e.present {
            return Vec::new();
        }
        let mut out = Vec::new();
        {
            let seen = w.seen.get(&eid);
            entity_changes(
                &e,
                w.viewers
                    .iter()
                    .map(|(&cid, v)| (cid, v, seen.is_some_and(|s| s.contains(&cid)))),
                &mut out,
            );
        }
        for ch in &out {
            if ch.add {
                w.seen.entry(eid).or_default().insert(ch.id);
            } else {
                w.seen.get_mut(&eid).unwrap().remove(&ch.id);
            }
        }
        out.into_iter().map(|c| (c.id, c.add)).collect()
    }

    #[test]
    fn can_track_truth_table() {
        // The checks inside `can_track` are re-ordered by cost (distance
        // before the chunk-set probe); pin the decision itself.
        let base = EntitySnap {
            eid: 7,
            present: true,
            pos: Vec3::new(10.0, 64.0, 10.0),
            chunk: ChunkPos::new(0, 0),
            level: LevelId(0),
            range: 64.0,
            spectator: false,
            camera_self: true,
        };
        let near = StubViewer {
            level: LevelId(0),
            spectator: false,
            pos: Vec3::new(12.0, 64.0, 12.0),
            view_distance: 8,
            seen: FxHashSet::from_iter([ChunkPos::new(0, 0)]),
        };
        let far = StubViewer { pos: Vec3::new(300.0, 64.0, 300.0), ..near.clone() };
        let other_level = StubViewer { level: LevelId(1), ..near.clone() };
        let unsent_chunk = StubViewer { seen: FxHashSet::default(), ..near.clone() };
        let spectator_viewer = StubViewer { spectator: true, ..near.clone() };
        let wide_view = StubViewer { view_distance: 20, ..near.clone() };

        let t = |e: &EntitySnap, v: &StubViewer| can_track(v, e.level, e.pos, e.chunk, e.range, e.broadcast());
        assert!(t(&base, &near), "in range, chunk tracked");
        assert!(!t(&base, &far), "outside the tracking range");
        assert!(!t(&base, &other_level), "other level");
        assert!(!t(&base, &unsent_chunk), "chunk the client does not have");
        // 20 blocks away with a 1-chunk view: the chunk IS in `seen`, so the
        // distance is what refuses the pair (view distance caps the range).
        let twenty = EntitySnap { pos: Vec3::new(30.0, 64.0, 10.0), chunk: ChunkPos::new(1, 0), ..base };
        let narrow = StubViewer {
            view_distance: 1,
            seen: FxHashSet::from_iter([ChunkPos::new(0, 0), ChunkPos::new(1, 0)]),
            ..near.clone()
        };
        assert!(!t(&twenty, &narrow), "view distance caps the tracking range");
        assert!(!t(&EntitySnap { range: 0.0, ..base }, &near), "range 0 = never sent (Marker)");
        assert!(!t(&EntitySnap { spectator: true, ..base }, &near), "spectator hidden from players");
        assert!(t(&EntitySnap { spectator: true, ..base }, &spectator_viewer), "spectators see spectators");
        assert!(
            !t(&EntitySnap { spectator: true, camera_self: false, ..base }, &spectator_viewer),
            "a spectator watching another entity is not its viewers' camera: hidden from spectators"
        );
        // 100 blocks away: inside a 20-chunk view, but outside the 64 range.
        let distant = EntitySnap { pos: Vec3::new(110.0, 64.0, 10.0), chunk: ChunkPos::new(6, 0), ..base };
        let far_viewer = StubViewer { pos: Vec3::new(10.0, 64.0, 10.0), ..wide_view };
        assert!(!t(&distant, &far_viewer), "view distance does not extend the entity range");
    }

    #[test]
    fn snapshot_passes_match_the_per_pair_oracle_over_random_worlds() {
        for seed in 0..40u64 {
            let mut rng = Rng(seed ^ 0x1234_5678_9ABC_DEF0);
            let viewers = 1 + rng.below(6) as i32;
            let entities = 1 + rng.below(40) as i32;
            let mut world = World::random(seed, viewers, entities);
            for step in 0..60 {
                let (cid, eid) = world.step(&mut rng, viewers, entities);
                // Both passes start from the same state and mutate only
                // their own copy.
                let mut old_w = world.clone();
                let mut new_w = world.clone();
                let old_v = old_viewer_pass(&mut old_w, cid);
                let new_v = new_viewer_pass(&mut new_w, cid);
                assert_eq!(old_v, new_v, "seed {seed} step {step}: viewer pass for {cid}");
                let old_e = old_entity_pass(&mut old_w, eid);
                let new_e = new_entity_pass(&mut new_w, eid);
                assert_eq!(old_e, new_e, "seed {seed} step {step}: entity pass for {eid}");
                assert_eq!(
                    old_w.seen, new_w.seen,
                    "seed {seed} step {step}: seen_by diverged"
                );
                world = old_w;
            }
        }
        assert!(
            std::mem::size_of::<SmallSeenBy>() <= 48,
            "SmallSeenBy stays compact: {} B",
            std::mem::size_of::<SmallSeenBy>()
        );
    }

    #[test]
    fn small_seen_by_inline_and_spill_parity() {
        let mut s = SmallSeenBy::new();
        assert!(s.is_empty());
        for id in 1..=8 {
            assert!(s.insert(id));
            assert!(!s.insert(id));
        }
        assert_eq!(s.len(), 8);
        assert!(s.contains(&5));
        assert!(s.remove(&5));
        assert!(!s.contains(&5));
        assert_eq!(s.len(), 7);
        // Spill past inline capacity (8)
        for id in 9..=15 {
            assert!(s.insert(id));
        }
        assert_eq!(s.len(), 14);
        assert!(s.contains(&15));
        assert!(s.remove(&1));
        assert!(!s.contains(&1));
        let mut collected: Vec<i32> = s.iter().copied().collect();
        collected.sort_unstable();
        assert_eq!(collected, vec![2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        let owned: Vec<i32> = s.clone().into_iter().collect();
        assert_eq!(owned.len(), 13);
        s.clear();
        assert!(s.is_empty());
    }
}
