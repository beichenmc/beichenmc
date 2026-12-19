#![allow(unused_imports, dead_code)]
use bytes::Bytes;
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::AabbExt;
use mc_protocol::Encode;
use mc_protocol::item::{DataComponent, ItemStack, Slot, SoundEvent};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::consumables;
use mc_rules::damage::{self, DamageSource};
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion;
use mc_rules::projectile::{BREEZE_WIND_CHARGE_RADIUS, WIND_CHARGE_RADIUS};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity, PhysicsWorld, ProjectileWorld, ThrowableKind};
use beichen_player::entity::{EntityTracker, TrackedEntity};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use crate::level_ctx::LevelCtx;
use super::*;

// ---------------------------------------------------------------------------
// PrimedTnt + MinecartTnt (PrimedTnt, MinecartTNT)
// ---------------------------------------------------------------------------

/// `MinecartTNT.tick` (`MinecartTNT`) after `super.tick()` — the rail/physics half
/// runs in `vehicle::minecart::tick_minecart`: count the fuse down while `fuse > 0`, explode when
/// it is `0`, then explode on a fast horizontal collision (`speedSqr >= 0.009999999776482582`).
/// `speed_sqr` is read after the whole move, like the vanilla field read.
pub fn tick_minecart_tnt_fuse(server: &mut beichen_state::ServerState, eid: i32, horizontal_collision: bool) {
    let fuse = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::MinecartTnt { fuse, .. }) => *fuse,
        _ => return,
    };
    let speed_sqr = |server: &beichen_state::ServerState| {
        server.entity_of(eid).map(|e| e.vel.x * e.vel.x + e.vel.z * e.vel.z).unwrap_or(0.0)
    };
    if fuse > 0 {
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::MinecartTnt { fuse: f, .. } = &mut e.data
        {
            *f = fuse - 1;
        }
    } else if fuse == 0 {
        let s = speed_sqr(server);
        explode_minecart_tnt(server, eid, s);
    }
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return;
    }
    // `horizontalCollision` + speed² ≥ 0.01 (`MinecartTNT`).
    if horizontal_collision {
        let s = speed_sqr(server);
        if s >= explosion::TNT_MINECART_COLLISION_SPEED_SQ {
            explode_minecart_tnt(server, eid, s);
        }
    }
}

/// `PrimedTnt.tick` — fuse countdown, then `explode()`.
pub(super) fn tick_tnt(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let (mut fuse, pos, owner) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::Tnt { fuse, owner } => (*fuse, e.pos, *owner),
            _ => return,
        }
    };
    // `PrimedTnt.tick` (`PrimedTnt`): `fuse - 1`, explode if `<= 0`.
    // Spigot `max-tnt-per-tick` (`PrimedTnt` / `SpigotWorldConfig`):
    // skip the rest of the tick (including explode) once the cap is hit.
    // Vanilla knobs use `i32::MAX` so this never fires.
    let cap = server.level_knobs(level).spigot.max_tnt_per_tick;
    if cap > 0 {
        server.core_mut().tnt_this_tick += 1;
        if server.core().tnt_this_tick > cap {
            return;
        }
    }
    fuse -= 1;
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        if let EntData::Tnt { fuse: f, .. } = &mut e.data {
            *f = fuse;
        }
        e.push_meta(EntityDataItem::new(8, EntityDataValue::Int(fuse)));
        e.meta_rev += 1;
    }
    if fuse <= 0 {
        let block_state = mc_data::block::Block::from_name("minecraft:tnt")
            .map(|b| b.default_state())
            .unwrap_or(mc_data::block::BlockState::AIR);
        // `PrimedTnt.tick`: `discard()` then `explode()` (`PrimedTnt`).
        // The primer stays the blast's source: `hurt_nonplayers` skips it
        // (`ServerExplosion`), and `cause_info` still resolves it.
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        explode_tnt(server, level, eid, pos, block_state, owner);
    }
}

/// `EntityType.TNT` height (0.98, the f32 `EntityDimensions` vanilla reads): the store centre sits this
/// far above the feet.
pub(super) fn tnt_half_height() -> f64 {
    mc_physics::Kinematics::default_half_extents("minecraft:tnt").y
}

/// Store centre of a primed TNT whose FEET are at `feet`. Vanilla builds `PrimedTnt` at its feet
/// (`TntBlock`, `DispenseItemBehavior`, `SummonCommand`), but the store keeps the
/// centre (`EntStore::feet_pos` subtracts the same half). Handing the feet straight to `spawn_entity`
/// put the TNT half a body into the block below, where its sweep never blocks and it sinks through.
pub fn tnt_store_center(feet: Vec3) -> Vec3 {
    Vec3 { x: feet.x, y: feet.y + tnt_half_height(), z: feet.z }
}

/// The blast centre of a primed TNT at store centre `center`: `PrimedTnt.explode` (`PrimedTnt`)
/// explodes at `getY(0.0625)`, the feet plus `bbHeight * 0.0625` (oracle: 201.06125 for feet 201.0), not
/// at the centre.
pub(super) fn tnt_blast_center(center: Vec3) -> Vec3 {
    let half = tnt_half_height();
    Vec3 { x: center.x, y: center.y - half + 2.0 * half * 0.0625, z: center.z }
}

/// `PrimedTnt.explode` — `ServerLevel.explode` with `tnt_explodes` +
/// `tnt_explosion_drop_decay` gamerules (`PrimedTnt`):
/// `TNT` interaction honoring drop decay, radius 4.0, centred at `tnt_blast_center`.
pub(super) fn explode_tnt(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    center: Vec3,
    _block_state: mc_data::block::BlockState,
    owner: Option<i32>,
) {
    if !beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLODES,
    ) {
        return;
    }
    let drop_decay = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::TNT_EXPLOSION_DROP_DECAY,
    );
    // `ServerLevel.explode` → `Explosion.BlockInteraction` via
    // `block_interaction(Tnt, tnt_explosion_drop_decay)`
    // (ServerLevel + PrimedTnt).
    let block_interaction =
        explosion::block_interaction(explosion::ExplosionInteraction::Tnt, drop_decay);
    // `PrimedTnt.explode` passes the primer as the indirect source
    // (`PrimedTnt`,
    // `DamageSources`).
    let damage_type = if owner.is_some() { "minecraft:player_explosion" } else { "minecraft:explosion" };
    explode_at_owned(
        server,
        level,
        tnt_blast_center(center),
        4.0,
        damage_type,
        block_interaction,
        Some(eid),
        owner,
        false,
    );
}

/// `Entity.getScoreboardName()`: a player's name, or the UUID string of a non-player entity.
/// `None` when the id names no live entity.
pub fn scoreboard_name(server: &beichen_state::ServerState, eid: i32) -> Option<String> {
    match server.players().players.get(&eid) {
        Some(p) => Some(p.identity.name.clone()),
        None => server.entity_of(eid).map(|e| e.uuid.to_string()),
    }
}

/// `Entity.doTeamsAllowDamage(other)` (`Entity`) with `this` = the blast's source
/// and `other` = the hit entity: damage is refused only when both share a scoreboard team with
/// friendly fire off (`Team.isAlliedTo`, `Team`). `Scoreboard::can_harm` encodes that
/// rule; an entity on no team is always damageable.
pub fn do_teams_allow_damage(server: &beichen_state::ServerState, source: i32, target: i32) -> bool {
    match (
        scoreboard_name(server, source),
        scoreboard_name(server, target),
    ) {
        (Some(a), Some(b)) => server.players().scoreboard.can_harm(&a, &b),
        _ => true,
    }
}

/// Shared `ServerExplosion` driver — gathers blocks, damages entities,
/// sends `explode` packet, drops items, sets air blocks.
/// Vanilla: `ServerExplosion` (`explode` → `calculateExplodedPositions`
/// → `hurtEntities` → `destroyBlocks` → `ClientboundExplodePacket` with
/// per-player knockback).
pub fn explode_at(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    center: Vec3,
    radius: f32,
    damage_type_name: &str,
    interaction: explosion::BlockInteraction,
) {
    explode_at_owned(
        server,
        level,
        center,
        radius,
        damage_type_name,
        interaction,
        None,
        None,
        false,
    );
}

/// `explode_at` + causing-entity attribution (`ServerLevel.explode` carries
/// `Entity source` — TNT primers, mode-launched blasts get kill credit) +
/// `fire` (`ServerExplosion.fire` — bed/respawn-anchor blasts seed fires).
/// Uses `TNT_CALCULATOR`; `explode_at_owned_with` takes an explicit calculator.
#[allow(clippy::too_many_arguments)]
pub fn explode_at_owned(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    center: Vec3,
    radius: f32,
    damage_type_name: &str,
    interaction: explosion::BlockInteraction,
    source: Option<i32>,
    owner: Option<i32>,
    fire: bool,
) {
    explode_at_owned_with(
        server,
        level,
        center,
        radius,
        damage_type_name,
        interaction,
        source,
        owner,
        fire,
        explosion::TNT_CALCULATOR,
    );
}

/// `ServerExplosion.canTriggerBlocks` (`ServerExplosion`): a
/// `TRIGGER_BLOCK` blast toggles interactables, except that a **breeze** charge
/// needs the `mobGriefing` game rule for it. (A player's wind charge always
/// triggers; the rule only silences the breeze.)
pub(super) fn can_trigger_blocks(server: &beichen_state::ServerState, source: Option<i32>) -> bool {
    let breeze_charge = source
        .and_then(|s| server.entity_of(s))
        .is_some_and(|e| matches!(e.kind, EntityKind::BreezeWindCharge));
    !breeze_charge
        || beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::MOB_GRIEFING,
        )
}

/// `ServerExplosion.createFire`'s `level.random.nextInt(3) == 0` roll (`ServerExplosion`). The level random is
/// taken for the draw only and put back, so the block write that follows draws from the level stream in vanilla's order.
pub(super) fn level_roll_fire(server: &mut beichen_state::ServerState, level: LevelId) -> bool {
    let mut random = server.take_level_random(level);
    let roll = explosion::roll_fire(&mut random);
    server.put_level_random(level, random);
    roll
}

/// The explosion's direct source entity as the drop context's `THIS_ENTITY` (`BlockBehaviour.onExplosionHit`,
/// BlockBehaviour: `withOptionalParameter(THIS_ENTITY, explosion.getDirectSourceEntity())`). Absent when the
/// explosion has no source entity. A player or mob gets its full info; any other entity its type and position.
pub(super) fn explosion_source_info(
    server: &beichen_state::ServerState,
    source: Option<i32>,
) -> Option<mc_loot::EntityInfo<'static>> {
    let eid = source?;
    server.player_entity_info( eid)
        .or_else(|| server.mob_entity_info( eid))
        .or_else(|| {
            let e = server.entity_of(eid)?;
            Some(mc_loot::EntityInfo {
                type_name: Some(e.kind.type_name()),
                pos: Some([e.pos.x, e.pos.y, e.pos.z]),
                ..Default::default()
            })
        })
}

/// One merged drop stack of an explosion, at the block that dropped it (`ServerExplosion.StackCollector`,
/// ServerExplosion).
pub(super) struct ExplosionStack {
    pub(super) pos: BlockPos,
    pub(super) stack: mc_protocol::item::ItemStack,
}

/// `ServerExplosion.addOrAppendStack` (ServerExplosion): a drop merges into the collectors in order, and what is
/// left after the merges opens a new collector at `pos`.
pub(super) fn add_or_append_explosion_stack(
    stacks: &mut Vec<ExplosionStack>,
    by_item: &mut rustc_hash::FxHashMap<mc_data::item::Item, Vec<usize>>,
    mut stack: mc_protocol::item::ItemStack,
    pos: BlockPos,
) {
    let item = stack.item;
    if let Some(indices) = by_item.get(&item) {
        for &idx in indices {
            try_merge_explosion_stack(&mut stacks[idx], &mut stack);
            if stack.is_empty() {
                return;
            }
        }
    }
    let idx = stacks.len();
    stacks.push(ExplosionStack { pos, stack });
    by_item.entry(item).or_default().push(idx);
}

/// `StackCollector.tryMerge` (ServerExplosion): `ItemEntity.areMergable(this, input)` (ItemEntity),
/// then `ItemEntity.merge(this, input, 16)` (ItemEntity), which moves as many as fit and shrinks the input.
pub(super) fn try_merge_explosion_stack(c: &mut ExplosionStack, input: &mut mc_protocol::item::ItemStack) {
    if input.count + c.stack.count > beichen_menu::max_stack_size(input)
        || !beichen_menu::same_item_same_components(&c.stack, input)
    {
        return;
    }
    let delta = (beichen_menu::max_stack_size(&c.stack).min(16) - c.stack.count).min(input.count);
    c.stack.count += delta;
    input.count -= delta;
}

/// `explode_at_owned` with an explicit `ExplosionDamageCalculator` (`ServerExplosion`'s
/// `calculator`). Wind charge bursts pass their own calculator.
#[allow(clippy::too_many_arguments)]
pub fn explode_at_owned_with(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    center: Vec3,
    radius: f32,
    damage_type_name: &str,
    interaction: explosion::BlockInteraction,
    source: Option<i32>,
    owner: Option<i32>,
    fire: bool,
    calc: explosion::ExplosionDamageCalculator,
) {
    explode_at_owned_fx(
        server,
        level,
        center,
        radius,
        damage_type_name,
        interaction,
        source,
        owner,
        fire,
        calc,
        DEFAULT_EXPLOSION_FX,
    );
}

/// `Level.explode`'s presentation arguments (`ServerLevel`): the small
/// and large particle ids and the burst sound. The packet carries one of the two
/// particles, picked by `Explosion.isSmall` (`ServerLevel`).
#[derive(Clone, Copy)]
pub struct ExplosionFx {
    /// `ParticleTypes.EXPLOSION` for a generic blast.
    pub small_particle: &'static str,
    /// `ParticleTypes.EXPLOSION_EMITTER`.
    pub large_particle: &'static str,
    /// The `ClientboundExplodePacket` sound the client plays (`playSound`).
    pub sound: &'static str,
    /// The `blockParticles` the packet carries: `(particle, scaling, speed)`, each weighted 1.
    pub block_particles: &'static [(&'static str, f32, f32)],
}

/// `ServerLevel.explode`'s convenience overload: `ParticleTypes.EXPLOSION` /
/// `EXPLOSION_EMITTER` + `SoundEvents.GENERIC_EXPLODE`.
pub const DEFAULT_EXPLOSION_FX: ExplosionFx = ExplosionFx {
    small_particle: "minecraft:explosion",
    large_particle: "minecraft:explosion_emitter",
    sound: "minecraft:entity.generic.explode",
    block_particles: DEFAULT_BLOCK_PARTICLES,
};

/// `Level.DEFAULT_EXPLOSION_BLOCK_PARTICLES` (`Level`): POOF at scaling 0.5 and SMOKE at 1.0, speed 1.
pub const DEFAULT_BLOCK_PARTICLES: &[(&str, f32, f32)] = &[("minecraft:poof", 0.5, 1.0), ("minecraft:smoke", 1.0, 1.0)];

/// The `blockParticles` list of `ClientboundExplodePacket` for a `(particle, scaling, speed)` table, every entry weight 1.
pub(super) fn explosion_block_particles(list: &[(&str, f32, f32)]) -> Vec<wp::WeightedExplosionParticle> {
    list.iter()
        .map(|&(name, scaling, speed)| wp::WeightedExplosionParticle {
            particle: ParticleOptions::named(name, ParticleData::None),
            scaling,
            speed,
            weight: 1,
        })
        .collect()
}

/// `WindCharge.explode` (`WindCharge`): the gust particle pair and
/// `SoundEvents.WIND_CHARGE_BURST` (`SoundEvents`).
pub const WIND_CHARGE_FX: ExplosionFx = ExplosionFx {
    small_particle: "minecraft:gust_emitter_small",
    large_particle: "minecraft:gust_emitter_large",
    sound: "minecraft:entity.wind_charge.wind_burst",
    block_particles: &[],
};

/// `BreezeWindCharge.explode` (`BreezeWindCharge`): the same gust pair,
/// `SoundEvents.BREEZE_WIND_CHARGE_BURST` (`SoundEvents`).
pub const BREEZE_WIND_CHARGE_FX: ExplosionFx = ExplosionFx {
    small_particle: "minecraft:gust_emitter_small",
    large_particle: "minecraft:gust_emitter_large",
    sound: "minecraft:entity.breeze.wind_burst",
    block_particles: &[],
};

/// `Level.isInWorldBounds` as `ServerExplosion.calculateExplodedPositions` reads it (`ServerExplosion`,
/// `Level`): inside the build height and, horizontally, `-30000000 <= x, z < 30000000`. The ray
/// march stops at the first position outside, so a blast near the world edge does not keep destroying blocks (and loading
/// chunks) beyond it.
pub fn explosion_in_world_bounds(pos: BlockPos, min_y: i32, max_y: i32) -> bool {
    pos.y >= min_y && pos.y < max_y && pos.x >= -30_000_000 && pos.z >= -30_000_000 && pos.x < 30_000_000 && pos.z < 30_000_000
}

/// The `ServerExplosion` driver with an explicit presentation (`Level.explode`'s
/// particle and sound arguments).
#[allow(clippy::too_many_arguments)]
pub fn explode_at_owned_fx(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    center: Vec3,
    radius: f32,
    damage_type_name: &str,
    interaction: explosion::BlockInteraction,
    source: Option<i32>,
    owner: Option<i32>,
    fire: bool,
    calc: explosion::ExplosionDamageCalculator,
    fx: ExplosionFx,
) {
    // 1) Gather exploded blocks (`ServerExplosion.calculateExplodedPositions`).
    // `ServerExplosion.calculateExplodedPositions` draws the ray power from `level.random` (`ServerExplosion`).
    let mut rays = server.take_level_random(level);
    let mut blocks: Vec<BlockPos> = {
        let blk_level = level;
        let (min_y, max_y) = (server.level(blk_level).spec.min_y, server.level(blk_level).spec.max_y);
        let cached = beichen_world::state::CachedWorld4x4::new(&server.level(blk_level).world);
        let knobs = server.level_knobs(blk_level);
        explosion::calculate_exploded_positions(
            center,
            radius,
            &calc,
            |pos| cached.block_state(pos),
            |pos| {
                let s = cached.block_state(pos);
                if s.physics().has_fluid { 100.0 } else { 0.0 }
            },
            |pos| explosion_in_world_bounds(pos, min_y, max_y),
            // Paper `ServerExplosion` #9 (`Block` #0):
            // `block.isDestroyable()` joins the gather predicate, so an
            // indestructible block never reaches the block list plugins see.
            |state| beichen_state::level::is_destroyable(knobs, state.block()),
            &mut rays,
        )
    };
    server.put_level_random(level, rays);
    // 2) Damage entities (`hurtEntities` — ServerExplosion).
    let ty = damage::damage_type(damage_type_name)
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    // Paper `ServerExplosion` #4: the blast query becomes
    // `entity.isAlive() && !entity.isSpectator()`, and the source entity is
    // excluded from damage while `excludeSourceFromDamage` holds (the field
    // defaults to `true`; only `CraftWorld.createExplosion(…,
    // excludeSourceFromDamage)` clears it and we have no such caller).
    let lk = server.level_knobs(level);
    let paper_filters = lk.base != beichen_paper::KnobBase::Vanilla;
    // Deterministic per-explosion exposure memo table shared by both damage passes.
    let mut density_cache = beichen_combat::explosion::DensityCache::new();
    let player_ids: Vec<i32> = server.players().players.keys().copied().collect();
    // `ServerExplosion.hurtEntities` collects the blast's entity list ONCE, before it damages anything
    // (`ServerExplosion`). A player this blast kills drops its inventory and XP as new entities; those are
    // not in the list, so the same blast cannot vaporize them. The non-player pass below walks this snapshot.
    let blast_snapshot = if radius >= explosion::MIN_RADIUS {
        crate::vehicle::nearby_store_eids(
            server,
            level,
            beichen_combat::explosion::blast_query_area(center, radius),
        )
    } else {
        Vec::new()
    };
    // Per-player knockback for the explode packet (client-side smoothness).
    let mut per_player_kb: Vec<(i32, Vec3)> = Vec::new();
    // `ServerPlayer.onExplosionHit(causedBy)` records the DIRECT source
    // (the primed TNT, charge or fireball), a predicate snapshot taken while it still exists.
    let cause_info = source.and_then(|s| {
        let info = crate::advancements::any_entity_info(server, s)?;
        let level = match server.players().players.get(&s) {
            Some(p) => p.level,
            None => server.entity_of(s)?.level,
        };
        Some(beichen_player::ExplosionCause {
            type_name: info.type_name,
            pos: info.pos,
            dimension: crate::advancements::dimension_name(
                &server.level(level).dimension,
            ),
            is_living: info.is_living,
        })
    });
    // `DamageSource.getDirectEntity()` for every hit this blast lands: the
    // explosion's source entity (primed TNT, end crystal, creeper, fireball),
    // resolved once while it is still alive — the crystal/TNT damager test
    // (`NoCleanScen`) keys on its entity type.
    let blast_direct: Option<&'static str> = source.and_then(|s| {
        if server.players().players.contains_key(&s) {
            return Some("minecraft:player");
        }
        server.entity_of(s).map(|e| e.kind.type_name())
    });
    // `ServerExplosion.hurtEntities` queries `this.level` only
    // (`ServerExplosion`).
    for pid in player_ids {
        let (ppos, spectator, creative, dead) = match server.players().players.get(&pid) {
            Some(p) if p.level == level => (
                p.pos,
                p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                p.gamemode == beichen_player::GAMEMODE_CREATIVE,
                p.dead,
            ),
            _ => continue,
        };
        // `ServerExplosion.hitPlayers` gate (`ServerExplosion`): `!isSpectator() && (!isCreative() || !abilities.flying)`.
        let flying = server.players().players.get(&pid).is_some_and(|p| p.is_flying);
        // `entity.isAlive() && !entity.isSpectator()` — dead players and
        // spectators are not in the query at all.
        if paper_filters && (dead || spectator) {
            continue;
        }
        // `getEntities(this.source, …)` (`ServerExplosion`): the source
        // is never in the blast query, whatever the server flavour.
        if source == Some(pid) {
            continue;
        }
        // `ServerExplosion`: the distance is measured from the feet; the knockback origin is the eye.
        let pose_eye = server.players().players.get(&pid).map_or(1.62, |p| beichen_player::pose_eye_height(p.pose));
        let eye = Vec3::new(ppos.x, ppos.y + pose_eye, ppos.z);
        let dx = ppos.x - center.x;
        let dy = ppos.y - center.y;
        let dz = ppos.z - center.z;
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        // `if (!(dist > 1.0))` (`ServerExplosion`): a player out of reach is never asked for its exposure.
        if explosion::blast_dist(distance, radius) > 1.0 {
            continue;
        }
        // `getSeenPercent` — `clip` returns `true` when the ray is
        // UNOBSTRUCTED (vanilla `HitResult.MISS`), so `.is_none()`.
        let aabb = beichen_combat::health::player_hitbox(ppos);
        let cached = beichen_world::state::CachedWorld4x4::new(&server.level(level).world);
        let mut clip = |from: Vec3, to: Vec3| {
            mc_physics::clip_blocks(
                from,
                to,
                &cached,
                mc_physics::clip::ShapeMode::Collider,
                mc_physics::clip::FluidMode::None,
            )
            .is_none()
        };
        let exposure = density_cache.get_seen_percent(center, &aabb, &mut clip);
        // `getAttributeValue(EXPLOSION_KNOCKBACK_RESISTANCE)` (`ServerExplosion`):
        // blast protection (`EnchantmentHelper`'s `minecraft:attributes`) lowers the push.
        let kb_resist = server.players().players.get(&pid).map_or(0.0, |p| {
            p.attributes
                .value_of_now(&mc_rules::attributes::EXPLOSION_KNOCKBACK_RESISTANCE)
        });
        let Some(hit) = explosion::hurt_entity(
            center,
            radius,
            &calc,
            distance,
            ppos,
            eye,
            false, // is_tnt (entity isn't primed TNT)
            flying, // `Player.getAbilities().flying` (`SimpleExplosionDamageCalculator`)
            true,  // is_living
            kb_resist,
            exposure,
            !spectator && (!creative || !flying),
        ) else {
            continue;
        };
        // `Entity.pushFromExplosion` (`ServerExplosion`) runs for every blast victim; only the `hitPlayers` map
        //  is gated on `!isSpectator() && (!isCreative() || !isFlying())`, so a creative flyer is still pushed.
        if let Some(p) = server.players_mut().players.get_mut(&pid) {
            p.delta.x += hit.knockback.x;
            p.delta.y += hit.knockback.y;
            p.delta.z += hit.knockback.z;
        }
        // `Entity.push` → `needsSync` (`Entity`, reached from `ServerExplosion`): the tracker
        // pass sends this motion to the tracking players, not the victim (its copy is the explode packet's knockback).
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&pid) {
            tr.needs_sync = true;
        }
        if let Some(kb) = hit.player_knockback {
            per_player_kb.push((pid, kb));
        }
        // `ServerPlayer.onExplosionHit` (`ServerPlayer`): every player the blast
        // reaches (not only the damaged ones) records the impact position and the causing entity;
        // `trackStartFallingPosition` turns that into FALL_AFTER_EXPLOSION.
        if let Some(p) = server.players_mut().players.get_mut(&pid) {
            p.current_explosion_impact_pos = Some(ppos);
            p.current_explosion_cause = cause_info.clone();
        }
        // `if (shouldDamageEntity && (this.source == null || this.source.doTeamsAllowDamage(entity)))`
        // (`ServerExplosion`): a team-mate of the blast's source is knocked back but not hurt.
        let team_ok = source.is_none_or(|s| do_teams_allow_damage(server, s, pid));
        if let Some(damage) = hit.damage.filter(|_| team_ok) {
            // The blast's direct source, at its feet: `getSourcePosition` falls back to
            // `directEntity.position()` (`DamageSource`), not the box centre.
            let src_feet = source
                .and_then(|s| server.players().players.get(&s).map(|p| p.pos).or_else(|| server.entity_of(s).map(|e| e.feet_pos())))
                .unwrap_or(center);
            let causing_is_player = owner.and_then(|o| server.players().players.get(&o)).is_some();
            beichen_combat::health::hurt_player_with_attacker(
                server,
                pid,
                DamageSource {
                    ty: ty.clone(),
                    causing: None,
                    direct: None,
                    // Bed and anchor blasts use a positional damage source
                    // (`DamageSources`).
                    source_position: ty.is_type("minecraft:bad_respawn_point").then_some((center.x, center.y, center.z)),
                    direct_position: Some((src_feet.x, src_feet.y, src_feet.z)),
                    is_direct: Some(source == owner),
                    weapon_components: None,
                    direct_has_weapon: false,
                    direct_is_piercing_arrow: false,
                    direct_projectile_velocity: None,
                    causing_is_living_non_player: false,
                    causing_is_player,
                    direct_eid: source,
                    // `DamageSource.getDirectEntity()` of a blast is the
                    // exploding entity itself (`ServerExplosion` carries
                    // `this.source`), which `EntityDamageEvent` reports as the
                    // damager — the crystal/TNT test
                    // (`NoCleanScen`) reads it.
                    direct_type_name: blast_direct,
                    location: None,
                },
                damage,
                None,
                owner,
            );
        }
        // `ServerPlayer.onExplosionHit` (`ServerPlayer`) runs after `hurtServer`,
        // the push and `hitPlayers` (`ServerExplosion`): a wind-charge blast arms the
        // post-impulse grace and records this position as the impact point; any other blast clears
        // the grace (`setIgnoreFallDamageFromCurrentImpulse`, `LivingEntity`). The breeze's own
        // charge is the same impulse explosion (`WindCharge`, `BreezeWindCharge`) — both arm the
        // protection.
        let wind_charge = source
            .and_then(|s| server.entity_of(s))
            .is_some_and(|e| matches!(e.kind, EntityKind::WindCharge | EntityKind::BreezeWindCharge));
        beichen_combat::health::set_ignore_fall_damage_from_current_impulse(
            server,
            pid,
            wind_charge,
            ppos,
        );
    }
    beichen_combat::explosion::hurt_nonplayers(
        server,
        level,
        center,
        radius,
        calc,
        damage_type_name,
        interaction,
        source,
        owner,
        &mut density_cache,
        blast_snapshot,
    );
    // 3) Destroy blocks + drops. Blocks always break visually for the
    //    packet; drops honor `block_drops`... vanilla explosions always drop
    //    (drop decay via `DESTROY_WITH_DECAY` radius probability).
    //
    // `EntityExplodeEvent` / `BlockExplodeEvent` (`ServerExplosion`,
    // Paper patch #6) — fired after `hurtEntities` (vanilla order: entity
    // damage, the event) and before any block is
    // destroyed. `blocks` is `event.blockList()` (mutable); returning `false`
    // cancels the block damage (the `explode` packet still goes out, with an
    // empty block list — matching a cleared `blockList()`).
    if server.listens(beichen_state::hooks::EventKind::Explode) {
        // KEEP keeps the shell for `createFire` (`ServerExplosion`) and the packet count, but destroys
        // nothing: the event's block list stays empty for it, as before.
        let mut event_blocks = if interaction == explosion::BlockInteraction::Keep { Vec::new() } else { std::mem::take(&mut blocks) };
        let mut g = server.take_game_slot();
        let allow = g.as_mut().map(|g| g.on_explode(server.as_host_ops_mut(), center, owner, &mut event_blocks)).unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if interaction != explosion::BlockInteraction::Keep {
            blocks = if allow { event_blocks } else { Vec::new() };
        }
    }
    let decay = matches!(interaction, explosion::BlockInteraction::DestroyWithDecay);
    if interaction == explosion::BlockInteraction::TriggerBlock {
        // `ServerExplosion.explode` (`ServerExplosion`): `interactWithBlocks`
        // runs for every interaction but `KEEP`, and a `TRIGGER_BLOCK` explosion destroys
        // nothing — each collected block's `onExplosionHit` override decides what happens,
        // which for this interaction is the interactable families only
        // (`ServerExplosion.canTriggerBlocks`).
        if !blocks.is_empty() {
            let mut shuffle_random = server.take_level_random(level);
            explosion::shuffle(&mut blocks, &mut shuffle_random);
            server.put_level_random(level, shuffle_random);
            if can_trigger_blocks(server, source) {
                for pos in &blocks {
                    crate::blocks::explosion_trigger(server, level, *pos);
                }
            }
        }
    } else if interaction != explosion::BlockInteraction::Keep && !blocks.is_empty() {
        // `ServerExplosion.interactWithBlocks` shuffles the list with `level.random` (ServerExplosion), so the
        // drop rolls and the fire rolls of this explosion follow the vanilla block order.
        let mut shuffle_random = server.take_level_random(level);
        explosion::shuffle(&mut blocks, &mut shuffle_random);
        server.put_level_random(level, shuffle_random);
        let indirect = explosion_indirect_source(server, source, owner);
        let stacks = explosion_destroy_blocks(
            server,
            level,
            &blocks,
            decay,
            radius,
            damage_type_name,
            source,
            indirect,
        );
        // `ServerExplosion.interactWithBlocks` pops the merged stacks after every block is hit (ServerExplosion).
        for c in stacks {
            spawn_item_at(server, level, block_center(c.pos), c.stack);
        }
    }
    // 3b) `ServerExplosion.createFire` (ServerExplosion; call
    //     site) — bed / respawn-anchor explosions light blown
    //     positions that are air above a `isSolidRender` block, 1-in-3 each,
    //     in the shuffled order `interactWithBlocks` used (the same list, shuffled in place).
    if fire {
        for pos in &blocks {
            if !level_roll_fire(server, level) {
                continue;
            }
            let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
            let is_air = server.level(level).world.block_state(*pos).is_air();
            let below_solid = server
                .level(level)
                .world
                .block_state(below)
                .physics()
                .solid_render;
            if is_air && below_solid {
                let fs = beichen_world::fire::state_for_position(&mut server.level_ctx(level), *pos);
                // `setBlockAndUpdate` — flag 3 with the queued event echo.
                server.set_block(level, *pos, fs, beichen_world::update::flags::UPDATE_ALL);
            }
        }
    }
    // `ServerLevel.explode` (`ServerLevel`): the packet carries the small
    // particle for a small blast (`Explosion.isSmall` — radius < 2 or no block
    // interaction), the large one otherwise.
    let packet_particle = if explosion::is_small(radius, interaction) {
        fx.small_particle
    } else {
        fx.large_particle
    };
    if !server.services.replay.runs.is_empty() {
        let indirect = explosion_indirect_source(server, source, owner);
        beichen_state::replay::FidelityState::explosion(
            server, level, center, radius, source, indirect, packet_particle, fx.sound, &per_player_kb,
        );
    }
    // 4) `explode` packet (`ClientboundExplodePacket`) — per-player
    //    knockback for client-side smoothness (vanilla `hitPlayers` map). The
    //    packet carries the sound, and vanilla sends it to the players of that
    //    level within 64 blocks (`ServerLevel`).
    for p in server.players().players.values() {
        if p.level != level {
            continue;
        }
        let (dx, dy, dz) = (p.pos.x - center.x, p.pos.y - center.y, p.pos.z - center.z);
        if dx * dx + dy * dy + dz * dz >= 4096.0 {
            continue;
        }
        let kb = per_player_kb
            .iter()
            .find(|(id, _)| *id == p.eid)
            .map(|(_, k)| *k);
        p.conn.send(
            wp::Explode::ID,
            &wp::Explode {
                center,
                radius,
                block_count: blocks.len() as i32,
                particle: Some(ParticleOptions::named(packet_particle, ParticleData::None)),
                sound: Some(SoundEvent::named(fx.sound)),
                block_particles: explosion_block_particles(fx.block_particles),
            },
        );
        if let Some(impulse) = kb {
            p.conn.send(wp::AddEntityMotion::ID, &wp::AddEntityMotion { id: p.eid, impulse });
        }
    }
    // `MH-053` / `MH-037`: notify anticheat of additive explosion knockback.
    for (pid, kb) in per_player_kb {
        server.ac_on_player_explosion_velocity( pid, kb);
    }
}

/// `Explosion.getIndirectSourceEntity(source)` (`Explosion`): a primed TNT's owner, a living source itself
/// (a player or a mob). Any other source keeps the caller's `owner`, the shooter of a projectile blast.
pub(super) fn explosion_indirect_source(server: &beichen_state::ServerState, source: Option<i32>, owner: Option<i32>) -> Option<i32> {
    let s = source?;
    if server.players().players.contains_key(&s) {
        return Some(s);
    }
    match server.entity_of(s).map(|e| &e.data) {
        Some(EntData::Tnt { owner, .. }) => *owner,
        Some(EntData::Mob(_)) => Some(s),
        _ => owner,
    }
}

/// One block of `ServerExplosion.interactWithBlocks` (`ServerExplosion`), i.e. `BlockBehaviour.onExplosionHit`
/// (`BlockBehaviour`). The block's drops are evaluated while its block entity is still in place
/// (`BlockEntity blockEntity`, `state.getDrops(params)`); then the block is removed
/// (`setBlockAndUpdate(pos, AIR)`, no break event), then `wasExploded`. Under `DESTROY_WITH_DECAY` the
/// drops carry the explosion radius. TNT's `dropFromExplosion` is false (`TntBlock`), so it drops nothing
/// and its `wasExploded` (`TntBlock`) primes a short-fuse `PrimedTnt`: the chain reaction.
/// Destroy every block in `blocks` for an explosion, hoisting invariant loot/enchant
/// tables, source entity info, weather, and an indexed drop-merge table once per blast.
#[allow(clippy::too_many_arguments)]
pub(super) fn explosion_destroy_blocks(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    blocks: &[BlockPos],
    decay: bool,
    radius: f32,
    damage_type_name: &str,
    source: Option<i32>,
    indirect: Option<i32>,
) -> Vec<ExplosionStack> {
    let by_player = indirect.is_some_and(|eid| server.players().players.contains_key(&eid));
    let this_entity = explosion_source_info(server, source);
    let tables = std::sync::Arc::clone(&server.core().loot_tables);
    let enchantments = std::sync::Arc::clone(&server.core().enchantments);
    let modifiers = server.core().item_modifiers.clone();
    let predicates = server.core().predicates.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stacks: Vec<ExplosionStack> = Vec::new();
    let mut stacks_by_item: rustc_hash::FxHashMap<mc_data::item::Item, Vec<usize>> =
        rustc_hash::FxHashMap::default();
    for &pos in blocks {
        explosion_block_hit(
            server,
            level,
            pos,
            decay,
            radius,
            damage_type_name,
            source,
            indirect,
            by_player,
            this_entity.as_ref(),
            &tables,
            &enchantments,
            &modifiers,
            &predicates,
            raining,
            thundering,
            day_time,
            &mut stacks,
            &mut stacks_by_item,
        );
    }
    stacks
}

#[allow(clippy::too_many_arguments)]
pub(super) fn explosion_block_hit(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    decay: bool,
    radius: f32,
    damage_type_name: &str,
    source: Option<i32>,
    indirect: Option<i32>,
    by_player: bool,
    this_entity: Option<&mc_loot::EntityInfo<'static>>,
    tables: &mc_loot::LootTables,
    enchantments: &mc_rules::enchant::Enchantments,
    modifiers: &dyn mc_loot::ItemModifierLookup,
    predicates: &dyn mc_loot::PredicateLookup,
    raining: bool,
    thundering: bool,
    day_time: i64,
    stacks: &mut Vec<ExplosionStack>,
    stacks_by_item: &mut rustc_hash::FxHashMap<mc_data::item::Item, Vec<usize>>,
) {
    let state = server.level(level).world.block_state(pos);
    // `destroy_block_announced` refuses an indestructible block (Paper's knob); it must not drop loot from a block that
    // stays, so the same predicate gates the drops here.
    if state.is_air() || !beichen_state::level::is_destroyable(server.level_knobs(level), state.block()) {
        return;
    }
    let block_name = state.block().name();
    if block_name == "minecraft:creaking_heart" {
        let mut damage = beichen_combat::health::mk_simple_source(damage_type_name);
        damage.direct_eid = source;
        damage.causing_is_player = by_player;
        damage.is_direct = Some(source == indirect);
        server.creaking_heart_on_damaged_removal( level, pos, state, &damage, indirect);
    }
    // `block.dropFromExplosion(explosion)` (`BlockBehaviour`): TNT is the only override that returns false.
    let drops_from_explosion = block_name != "minecraft:tnt";
    if drops_from_explosion {
        // The block-entity component source (`BlockEntity blockEntity`) for `copy_components` (`container`,
        // `banner_patterns`, `custom_name`, `pot_decorations`) and the sherds of a cracked pot (`minecraft:sherds`,
        // `DecoratedPotBlock`). Read before the removal drops the entry.
        let has_be = state.block().block_entity_type().is_some();
        let is_pot = has_be && beichen_world::decorated_pot::is_decorated_pot(block_name);
        let comps = if has_be {
            beichen_world::update::block_entity_components(&server.level(level).world, pos, state)
        } else {
            Vec::new()
        };
        let getter = |name: &str| comps.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let sherds = if is_pot {
            beichen_world::update::sherd_stacks(&server.level(level).world, pos, state)
        } else {
            Vec::new()
        };
        let dynamic = |name: &str, out: &mut Vec<mc_protocol::item::ItemStack>| {
            if name == "minecraft:sherds" {
                out.extend(sherds.iter().cloned());
            }
        };
        let components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>> =
            if comps.is_empty() && !is_pot { None } else { Some(&getter) };
        let dynamic_drop: Option<&dyn Fn(&str, &mut Vec<mc_protocol::item::ItemStack>)> =
            if is_pot { Some(&dynamic) } else { None };
        // `state.spawnAfterBreak(level, pos, ItemStack.EMPTY, doDropExperienceHack)`, where the hack is
        // `explosion.getIndirectSourceEntity() instanceof Player`. Every hit block runs it, and only the XP
        // arm reads the flag (`DropExperienceBlock`), so a creeper/TNT/bed blast still leaves an infested
        // block's silverfish behind (`InfestedBlock`).
        server.level_ctx(level).spawn_after_break(pos, state, None, None, by_player);
        let sequence = tables.block_random_sequence(state);
        let mut stream = server.take_loot_stream(level, sequence.as_deref());
        let drops = tables.block_drops_full(
            state,
            None,
            if decay { Some(radius) } else { None },
            this_entity,
            components,
            dynamic_drop,
            Some(enchantments),
            Some(modifiers),
            Some(predicates),
            Some(raining),
            Some(thundering),
            Some(day_time),
            &mut stream.rng(),
            false,
            true,
        );
        server.put_loot_stream(level, stream);
        for d in drops {
            add_or_append_explosion_stack(stacks, stacks_by_item, d, pos);
        }
    }
    // `level.setBlockAndUpdate(pos, Blocks.AIR.defaultBlockState())`, then `block.wasExploded`.
    if !server.explosion_remove_block(level, pos) {
        return;
    }
    if !drops_from_explosion {
        beichen_world::blocks::misc::tnt_was_exploded(&mut server.level_ctx(level), pos, indirect);
    }
}

pub(super) fn spawn_item_at(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, stack: ItemStack) {
    spawn_item_entity(server, level, pos, stack);
}

// ---------------------------------------------------------------------------
// FallingBlock (FallingBlockEntity)
// ---------------------------------------------------------------------------

/// `BlockState.canBeReplaced(DirectionalPlaceContext)` for a landing falling
/// block (`FallingBlockEntity`): the context carries an EMPTY
/// stack, so the item-matching placement overrides all decline and the
/// default is `state.canBeReplaced()` (`BlockBehaviour`).
/// `ScaffoldingBlock` and `PitcherCropBlock` reject every context
/// `SnowLayerBlock` accepts only one layer
/// a `MultifaceBlock` accepts a different/empty item
/// (`MultifaceBlock`), and a `VineBlock` accepts while it still
/// has a free face (`VineBlock`).
pub(super) fn falling_block_can_replace(state: mc_data::block::BlockState) -> bool {
    let name = state.block().name();
    if state.is_air() {
        return true;
    }
    if matches!(name, "minecraft:scaffolding" | "minecraft:pitcher_crop") {
        return false;
    }
    if name == "minecraft:snow" {
        return state.property("layers") == Some("1");
    }
    if beichen_world::multiface::is_multiface(name) {
        return true;
    }
    if name == "minecraft:vine" {
        let faces = ["north", "south", "west", "east", "up"]
            .iter()
            .filter(|face| state.property(face) == Some("true"))
            .count();
        return faces < 5 || state.physics().replaceable;
    }
    state.physics().replaceable
}

/// `FallingBlockEntity.tick`: gravity + move ran in physics; here: land →
/// `setBlock` (when replaceable + can survive), anvil-style entity damage
/// (`fall_damage_per_dist`), or drop as item; out-of-world/timeout discard.
pub fn tick_falling_block(server: &mut beichen_state::ServerState, eid: i32, result: &mc_physics::StepResult) {
    let level = server.entity_level(eid);
    let (state_id, drop_item, cancel_drop, fall_damage_per_dist, max_damage, hurt_entities) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::FallingBlock {
                state,
                drop_item,
                cancel_drop,
                fall_damage_per_dist,
                max_damage,
                hurt_entities,
                ..
            } => (
                *state,
                *drop_item,
                *cancel_drop,
                *fall_damage_per_dist,
                *max_damage,
                *hurt_entities,
            ),
            _ => return,
        }
    };
    // Track fall distance from this tick's actual movement (`Entity.checkFallDamage`
    // accumulation), not the post-step velocity: the step's drag scales the
    // velocity down every tick and restitution zeroes it on the landing tick,
    // dropping the clipped final descent. The parallel landing hook re-enters
    // with zero applied movement, so it adds nothing there.
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        if let EntData::FallingBlock { fall_distance, .. } = &mut e.data {
            *fall_distance =
                mc_rules::fall::accumulate_fall_distance(*fall_distance, result.applied.y, false);
        }
    }
    let on_ground = result.on_ground;
    let state = mc_data::block::BlockState(state_id);
    if state.is_air() {
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }
    // Landing cell override for a powder that entered water mid-fall:
    // water has no collision shape, so `onGround` only fires at the
    // column's bottom — but a concrete powder hardens in the first
    // water cell it touches (the surface cell), never at the bottom.
    let mut water_landing: Option<BlockPos> = None;
    if !on_ground {
        // Timeout / out-of-world (`FallingBlockEntity: time > 100 &&
        // outside height || time > 600` → drop + discard).
        let (time, pos) = (
            server.entity_of(eid).map(|e| e.tick_count()).unwrap_or(0),
            server.entity_of(eid).map(|e| e.pos).unwrap_or_default(),
        );
        let spec = &server.level(level).spec;
        let out = pos.y < spec.min_y as f64 || pos.y > spec.max_y as f64;
        if (time > 100 && out) || time > 600 {
            if drop_item {
                spawn_item_at_block(server, level, block_pos_of(pos), state);
            }
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
            return;
        }
        // Concrete powder only — sand and friends keep falling through
        // the water to the bottom (no queries, no allocation for them).
        if state.block().name().ends_with("_concrete_powder") {
            let feet_post = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
            let feet_pre = Vec3::new(
                feet_post.x - result.applied.x,
                feet_post.y - result.applied.y,
                feet_post.z - result.applied.z,
            );
            let world = &server.level(level).world;
            water_landing = powder_water_entry_cell(feet_pre, feet_post, |p| {
                beichen_world::fluid::fluid_cell(world.block_state(p))
                    .is_some_and(|fluid| fluid.kind.is_water())
            });
        }
        if water_landing.is_none() {
            return;
        }
    }
    // `FrogspawnBlock.entityInside` (`FrogspawnBlock`): a falling
    // block destroys frogspawn it overlaps — the pad is not sturdy, so the
    // contact happens on the landing tick, when the block's own cell holds
    // the spawn. `InsideBlockEffectApplier` would queue this during the move;
    // the port runs it at the landing check, which is the same tick.
    {
        let feet = server
            .entity_of(eid)
            .map(|e| e.feet_pos())
            .unwrap_or_default();
        let cell = block_pos_of(feet);
        if server.level(level).world.block_state(cell).block().name() == "minecraft:frogspawn" {
            beichen_world::blocks::frogspawn::falling_block_inside(
                &mut server.level_ctx(level),
                cell,
            );
        }
    }
    // `FallingBlockEntity.causeFallDamage` (`FallingBlockEntity`)
    // queries the landing box in the falling block's own level.
    if hurt_entities && fall_damage_per_dist > 0.0 {
        let fall_distance = match server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::FallingBlock { fall_distance, .. }) => *fall_distance,
            _ => 0.0,
        };
        let dmg = ((fall_distance - 1.0) * fall_damage_per_dist as f64).floor() as i32;
        if dmg > 0 {
            let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
            let box_at = entity_aabb(EntityKind::FallingBlock, pos);
            let victims: Vec<i32> = server
                .players().players
                .iter()
                .filter(|(_, p)| {
                    p.level == level && !p.dead
                        && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                        && box_at.intersects(&player_aabb(p.pos))
                })
                .map(|(id, _)| *id)
                .collect();
            let mob_victims: Vec<i32> = server
                .level(level)
                .entities
                .iter()
                .filter(|e| {
                    !e.removed
                        && matches!(&e.data, EntData::Mob(m) if !m.living.dead)
                        && box_at.intersects(&crate::piston_entities::store_box(e))
                })
                .map(|e| e.eid)
                .collect();
            let dealt = dmg.min(max_damage.max(0)) as f32;
            // `Fallable.getFallDamageSource` (`Fallable`):
            // `fallingStalactite` for speleothems
            // (`SpeleothemBlock`), `fallingBlock` for the
            // rest (`FallingBlockEntity`).
            let source = if beichen_world::blocks::dripstone::is_speleothem_state(state) {
                "minecraft:falling_stalactite"
            } else {
                "minecraft:falling_block"
            };
            for v in victims {
                beichen_combat::health::hurt_player(
                    server,
                    v,
                    mk_source(source, None, Some(pos)),
                    dealt,
                    None,
                );
            }
            for mob_eid in mob_victims {
                server.hurt_mob(
                    mob_eid,
                    &mk_source(source, None, Some(pos)),
                    dealt,
                    None,
                );
            }
        }
    }
    // `if (!this.cancelDrop) { … } else { this.discard(); this.callOnBrokenAfterFall(block, pos); }`
    // (`FallingBlockEntity`): `disableDrop()` (`BrushableBlock.tick`)
    // breaks the block on landing with no placement and no item. The break is
    // `BrushableBlock.onBrokenAfterFall` (`BrushableBlock`): the 2001
    // event with the state id at the entity's centre cell, then `BLOCK_DESTROY`
    // sourced from the entity. The entity is flagged removed after the event so
    // the game-event source still resolves (vanilla discards first; the entity
    // object outlives the discard there).
    if cancel_drop {
        use beichen_world::LevelAccess as _;
        let at_ = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
        let centre = Vec3::new(at_.x, at_.y + 0.49, at_.z);
        let break_pos = block_pos_of(centre);
        server
            .effects_mut()
            .push_level_event(level, 2001, break_pos, i32::from(state_id), None);
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::BLOCK_DESTROY,
            centre,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }
    // Try to place (`FallingBlockEntity`): the cell must be
    // replaceable under a `DirectionalPlaceContext` (EMPTY stack), the block
    // below must not be free (or this is concrete stuck in water), and the
    // falling state must survive here.
    let pos = water_landing
        .unwrap_or_else(|| block_pos_of(server.entity_of(eid).map(|e| e.pos).unwrap_or_default()));
    let cur = server.level(level).world.block_state(pos);
    let replaceable = falling_block_can_replace(cur);
    let below = server
        .level(level)
        .world
        .block_state(BlockPos::new(pos.x, pos.y - 1, pos.z));
    let is_concrete = state.block().name().ends_with("_concrete_powder");
    let is_stuck_in_water = is_concrete
        && beichen_world::fluid::fluid_cell(cur).is_some_and(|fluid| fluid.kind.is_water());
    let would_continue_falling =
        beichen_world::blocks::falling::is_free(below) && (!is_concrete || !is_stuck_in_water);
    let would_survive = replaceable
        && !would_continue_falling
        && {
            let ctx = server.level_ctx(level);
            beichen_world::behavior::can_survive(&ctx, state, pos)
        };
    if would_survive {
        // `ConcretePowderBlock.onLand` (`ConcretePowderBlock`):
        // a powder that lands in or beside liquid hardens into concrete
        // instead of placing the powder back.
        let placed = if is_concrete {
            concrete_for_powder(server, level, pos, state)
        } else {
            state
        };
        // `FallingBlockEntity`: keep the waterlogged bit when
        // the landing cell holds water. A missing property leaves it alone.
        let placed = if placed.property("waterlogged").is_some()
            && beichen_world::fluid::fluid_cell(cur).is_some_and(|fluid| fluid.kind.is_water())
        {
            placed.with_property("waterlogged", "true").unwrap_or(placed)
        } else {
            placed
        };
        if server
            .set_block(level, pos, placed, beichen_world::update::flags::UPDATE_ALL)
            .is_some()
        {
            // `FallingBlockEntity`: after the block update, the
            // landed state also reaches the trackers as a transient block
            // (`sendToTrackingPlayers(this, ClientboundAddTransientBlockPacket)`).
            let landed = server.level(level).world.block_state(pos);
            let mut body = Vec::with_capacity(16);
            wp::AddTransientBlock { pos, state: landed }.encode(&mut body);
            send_entity_packet_to_trackers(
                server,
                eid,
                wp::AddTransientBlock::ID,
                Bytes::from(body),
                false,
            );
            if let Some(e) = server.entity_of_mut(eid) {
                e.removed = true;
            }
            return;
        }
    }
    // Couldn't place → drop as item (when `drop_item`) + discard.
    // `Fallable.onBrokenAfterFall` (`SpeleothemBlock`): the
    // landing `levelEvent` of `getStalactiteLandingSound()` (1045
    // `PointedDripstoneBlock` / 1052 `SulfurSpikeBlock`)
    // unless the entity is silent.
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
    if let Some(event) = beichen_world::blocks::dripstone::speleothem_landing_event(state, silent) {
        server.effects_mut().push_level_event(level, event, pos, 0, None);
    }
    if drop_item {
        spawn_item_at_block(server, level, pos, state);
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// First water cell a falling powder's feet entered this tick, swept over
/// the cells between the pre-move and post-move feet positions in the
/// feet column. Falling at terminal velocity (~2 blocks/tick) a powder
/// can cross a one-cell water layer within a single move — its
/// post-move feet cell is already below the water, so a post-move-only
/// check would place it a cell (or, in a deep column, at the bottom)
/// too low; scanning the spanned cells in movement order returns the
/// surface cell it first touched. The span is this tick's displacement
/// (gravity-bounded, a few cells); an absurd span (teleport-scale
/// motion) degrades to checking the post-move feet cell only, so the
/// scan never marches unboundedly through the world.
pub(super) fn powder_water_entry_cell<F: Fn(BlockPos) -> bool>(
    feet_pre: Vec3,
    feet_post: Vec3,
    is_water: F,
) -> Option<BlockPos> {
    let x = feet_post.x.floor() as i32;
    let z = feet_post.z.floor() as i32;
    let y_pre = feet_pre.y.floor() as i32;
    let y_post = feet_post.y.floor() as i32;
    if y_pre.abs_diff(y_post) > 8 {
        let cell = BlockPos::new(x, y_post, z);
        return is_water(cell).then_some(cell);
    }
    if y_pre >= y_post {
        // Falling (the norm): first entered is the highest spanned cell.
        let mut y = y_pre;
        loop {
            let cell = BlockPos::new(x, y, z);
            if is_water(cell) {
                return Some(cell);
            }
            if y == y_post {
                return None;
            }
            y -= 1;
        }
    } else {
        let mut y = y_pre;
        loop {
            let cell = BlockPos::new(x, y, z);
            if is_water(cell) {
                return Some(cell);
            }
            if y == y_post {
                return None;
            }
            y += 1;
        }
    }
}

/// Harden a landing concrete powder block only when its landing cell or a
/// non-sturdy neighbor holds water (never in dry air or next to lava).
pub(super) fn concrete_for_powder(
    server: &beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    powder: mc_data::block::BlockState,
) -> mc_data::block::BlockState {
    let world = &server.level(level).world;
    let is_water = |state: mc_data::block::BlockState| -> bool {
        beichen_world::fluid::FluidKind::of(state).is_some_and(|f| f.is_water())
    };
    let here = world.block_state(pos);
    let own_water = is_water(here);
    let solidifies = own_water
        || beichen_world::blocks::dir::ALL.iter().any(|&d| {
            if d == beichen_world::blocks::dir::DOWN && !own_water {
                return false;
            }
            let (dx, dy, dz) = beichen_world::blocks::dir::step(d);
            let npos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            let ns = world.block_state(npos);
            is_water(ns) && !ns.is_face_sturdy(beichen_world::blocks::dir::opposite(d))
        });
    if !solidifies {
        return powder;
    }
    let concrete = powder
        .block()
        .name()
        .replace("_concrete_powder", "_concrete");
    mc_data::block::Block::from_name(&concrete)
        .map(|b| b.default_state())
        .unwrap_or(powder)
}

pub(super) fn spawn_item_at_block(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) {
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let modifiers = server.core().item_modifiers.clone();
    let predicates = server.core().predicates.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let sequence = tables.block_random_sequence(state);
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let drops = tables.block_drops_full(
        state,
        None,
        None,
        Some(&mc_loot::PRESENT_ENTITY),
        None,
        None,
        Some(&enchantments),
        Some(&modifiers),
        Some(&predicates),
        Some(raining),
        Some(thundering),
        Some(day_time),
        &mut stream.rng(),
        false,
        true,
    );
    server.put_loot_stream(level, stream);
    for stack in drops {
        spawn_item_entity(server, level, block_center(pos), stack);
    }
}

