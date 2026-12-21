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
// Arrows + Trident (AbstractArrow)
// ---------------------------------------------------------------------------

/// Shared arrow/trident tick. `is_trident` selects loyalty return +
/// `ThrownTrident` pickup rules; otherwise `AbstractArrow` rules.
/// `Pickup` ordinals (`AbstractArrow`): 0 = DISALLOWED,
/// 1 = ALLOWED, 2 = CREATIVE_ONLY.
pub fn tick_arrow(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: LevelId,
    result: &mc_physics::StepResult,
    is_trident: bool,
    pre_pos: Vec3,
    pre_vel: Vec3,
) {
    // `AbstractArrow.tick`'s in-flight branch runs `checkLeftOwner()` before the
    // move (`AbstractArrow`); stuck arrows skip it.
    let stuck_now = result.stuck_in_ground
        || matches!(
            server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Arrow {
                in_ground: true,
                ..
            }) | Some(EntData::Trident {
                in_ground: true,
                ..
            })
        );
    if !stuck_now {
        check_left_owner(server, eid, pre_pos, pre_vel);
    }
    // Fresh block hit this tick (`stepMoveAndHit` → `onHitBlock`). Vanilla runs the
    // entity leg FIRST over `[tick-start, block hit location]` (`AbstractArrow:
    // 274-302`): a target on that segment takes the hit instead of the block, and a
    // deflected arrow skips the block this tick.
    if let Some(hit) = &result.block_hit {
        if arrow_entity_leg(
            server,
            eid,
            pre_pos,
            pre_vel,
            Some(hit.location),
            is_trident,
        ) {
            crate::fluid_push::projectile(server, eid, true, pre_pos);
            return;
        }
        if hit.world_border {
            // `Projectile.hitTargetOrDeflectSelf`'s border arm (`Projectile`)
            // → `shouldBounceOnWorldBorder` (`AbstractArrow`, true for
            // arrows AND tridents) → `deflect(REVERSE, null, owner, false, 0.2)`:
            // `ProjectileDeflection.REVERSE` (`ProjectileDeflection`)
            // scales the movement by `-power * 0.5` = -0.1 per axis, turns the
            // projectile `170 + nextFloat() * 20` degrees and flags `needsSync`.
            let rotation = server
                .entity_random(eid)
                .map(|r| mc_rules::projectile::arrow_deflect_turn(r))
                .unwrap_or(170.0);
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::new(e.vel.x * -0.1, e.vel.y * -0.1, e.vel.z * -0.1);
                e.y_rot += rotation;
            }
            if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
                tr.needs_sync = true;
            }
            // `AbstractArrow.tick`'s tail still applies drag and gravity to
            // the surviving arrow (`AbstractArrow`).
            arrow_post_hit_motion(server, eid);
            crate::fluid_push::projectile(server, eid, true, pre_pos);
            return;
        }
        arrow_hit_block(
            server,
            eid,
            Some(hit.location),
            hit.pos,
            Some(hit.face),
            pre_vel,
        );
        // A fresh embed still samples the fluid after its impact pitch.
        // The stuck arrow cannot be pushed, but may have entered water.
        crate::fluid_push::projectile(server, eid, false, pre_pos);
        return;
    }
    // Already-stuck continuation (`AbstractArrow.tick`):
    // `tickDespawn` (life++ → discard at 1200), `inGroundTime++`, and
    // `shouldFall` un-stick when the block is gone. Stuck arrows skip
    // entity hits (they only hurt while flying) but stay pickupable.
    let already_stuck = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Arrow {
            in_ground: true,
            ..
        }) | Some(EntData::Trident {
            in_ground: true,
            ..
        })
    );
    if already_stuck || result.stuck_in_ground {
        let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
        if arrow_should_fall(server, eid, pos) {
            // `startFalling` (`AbstractArrow`): clear in-ground,
            // zero-ish velocity (ours is already zero), `life = 0` — the
            // arrow falls from rest under gravity next tick.
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::default();
                match &mut e.data {
                    EntData::Arrow {
                        in_ground,
                        in_ground_time,
                        life,
                        ..
                    } => {
                        *in_ground = false;
                        *in_ground_time = 0;
                        *life = 0;
                    }
                    EntData::Trident {
                        life,
                        in_ground,
                        in_ground_time,
                        ..
                    } => {
                        *in_ground = false;
                        *in_ground_time = 0;
                        *life = 0;
                    }
                    _ => return,
                }
                e.push_meta(EntityDataItem::new(10, EntityDataValue::Boolean(false)));
                e.meta_rev += 1;
            }
            if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
                tr.needs_sync = true;
            }
        } else {
            // `tickDespawn` (`AbstractArrow`): `life++`,
            // discard at Spigot `arrow-despawn-rate` / `trident-despawn-rate`
            // (`SpigotWorldConfig`; vanilla 1200).
            let arrow_rate = server.level_knobs(level).spigot.arrow_despawn_rate;
            let trident_rate = server.level_knobs(level).spigot.trident_despawn_rate;
            let discard = {
                let e = match server.entity_of_mut(eid) {
                    Some(e) => e,
                    None => return,
                };
                e.vel = Vec3::default();
                match &mut e.data {
                    EntData::Arrow {
                        in_ground,
                        in_ground_time,
                        life,
                        ..
                    } => {
                        *in_ground = true;
                        *in_ground_time += 1;
                        *life += 1;
                        *life >= arrow_rate
                    }
                    EntData::Trident {
                        life,
                        in_ground,
                        in_ground_time,
                        pickup,
                        loyalty,
                        ..
                    } => {
                        *in_ground = true;
                        *in_ground_time += 1;
                        // `ThrownTrident.tickDespawn` (`ThrownTrident`): only a
                        // non-ALLOWED or loyalty-less trident times out.
                        if *pickup != 1 || *loyalty == 0 {
                            *life += 1;
                            *life >= trident_rate
                        } else {
                            false
                        }
                    }
                    _ => return,
                }
            };
            if discard {
                mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Despawn);
                return;
            }
        }
        // Loyalty return of a trident that was already stuck (`ThrownTrident.tick`'s top half,
        // `ThrownTrident`); a trident that stuck this tick ran it before the move. Then the
        // pickup scan (`playerTouch`), with NO entity-hit check while stuck.
        if is_trident && already_stuck {
            beichen_combat::tridents::trident_loyalty(server, eid);
        }
        arrow_try_pickup(server, eid, is_trident);
        return;
    }

    // Paper `AbstractArrow` #3 (`entities.spawning
    // .max-arrow-despawn-invulnerability`, default 200; `-1` = disabled):
    // while in flight — the `else` branch of the in-ground check — once
    // `tickCount` exceeds the limit the arrow runs the normal `tickDespawn`
    // life counter, so it still despawns after `arrow-despawn-rate` ticks of
    // flight. Vanilla has no in-flight `life` increment (see the comment
    // below); the knob is Paper-only.
    let despawn_knobs = server.level_knobs(level);
    if despawn_knobs.base != beichen_paper::KnobBase::Vanilla
        && despawn_knobs.paper_world.max_arrow_despawn_invulnerability >= 0
    {
        let limit = despawn_knobs.paper_world.max_arrow_despawn_invulnerability;
        let arrow_rate = despawn_knobs.spigot.arrow_despawn_rate;
        let trident_rate = despawn_knobs.spigot.trident_despawn_rate;
        // `tickDespawn` (`AbstractArrow`): `life++`, discard at
        // the Spigot rate (`SpigotWorldConfig`). Paper's in-flight
        // call reaches `ThrownTrident.tickDespawn`
        // (`ThrownTrident`,
        // 26.3), which skips `super.tickDespawn` for an ALLOWED loyal trident.
        let discard = {
            let e = match server.entity_of_mut(eid) {
                Some(e) => e,
                None => return,
            };
            if e.tick_count() <= limit {
                false
            } else {
                match &mut e.data {
                    EntData::Arrow { life, .. } => {
                        *life += 1;
                        *life >= arrow_rate
                    }
                    EntData::Trident { life, pickup, loyalty, .. } => {
                        if *pickup != 1 || *loyalty == 0 {
                            *life += 1;
                            *life >= trident_rate
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            }
        };
        if discard {
            mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Despawn);
            return;
        }
    }

    // Face along motion (`AbstractArrow.tick`): the targets come from the tick-start movement and each stored
    // rotation LERPS 20% toward its target (`mc_rules::projectile::facing`), vanilla never snaps. The store value is
    // what `send_changes`/`encode_add_entity` put on the wire.
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        (e.x_rot, e.y_rot) = mc_rules::projectile::facing(e.x_rot, e.y_rot, pre_vel);
    }

    // Resolve the entity leg before sampling fluid: it can shorten the
    // move, discard the arrow or consume its impact/deflection draws.
    let hit_entity = arrow_entity_leg(server, eid, pre_pos, pre_vel, None, is_trident);
    crate::fluid_push::projectile(server, eid, true, pre_pos);
    if hit_entity {
        return;
    }
    if let Some(cart) = arrow_minecart_hit(server, eid, pre_pos) {
        notify_projectile_impact(server, eid, Some(cart), None);
        let on_fire = server
            .entity_of(eid)
            .map(|e| e.remaining_fire_ticks > 0)
            .unwrap_or(false);
        let speed_sqr = server
            .entity_of(eid)
            .map(|e| e.vel.x * e.vel.x + e.vel.y * e.vel.y + e.vel.z * e.vel.z)
            .unwrap_or(0.0);
        let arrow_owner = server.entity_of(eid).and_then(|e| e.owner);
        let src = mk_env_source("minecraft:arrow");
        if on_fire {
            // `MinecartTNT.hurtServer` flaming arrow → instant explode
            // (`MinecartTNT`).
            hurt_minecart_tnt(server, cart, &src, Some(speed_sqr), arrow_owner);
        } else {
            hurt_minecart_tnt(server, cart, &src, None, None);
        }
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
        return;
    }

    // No `life` increment in flight: vanilla `life` only advances in
    // `tickDespawn` (ground ticks) — the 1200-tick discard runs on the
    // stuck path above.

    // The pickup scan also runs on the flight path: vanilla's touch is
    // player-side (`Player` intersects then calls
    // `entity.playerTouch`), and `AbstractArrow.playerTouch`
    // (`AbstractArrow`) accepts `isInGround() || isNoPhysics()`
    // — a RETURNING loyalty trident (`ThrownTrident.tryPickup`) is
    // reclaimed mid-flight when the owner's box touches it. A flying arrow
    // or non-returning trident exits inside `arrow_try_pickup` (`stuck`
    // false), so this is a no-op for them.
    arrow_try_pickup(server, eid, is_trident);
}


/// `Projectile.checkLeftOwner` (`Projectile`): once per tick, on the box of the projectile
/// at `pos` swept along `vel` and inflated by 1. Arrows run it before their move
/// (`AbstractArrow`); throwables, wind charges and firework rockets run it after theirs
/// (`super.tick()` after the hit query, `ThrowableProjectile`); a fishing hook runs it first
/// (`FishingHook`). Once the box misses every box of its owner (`isOutsideOwnerCollisionRange`,
/// `Projectile`), `leftOwner` latches for the rest of the flight.
pub fn check_left_owner(server: &mut beichen_state::ServerState, eid: i32, pre_pos: Vec3, pre_vel: Vec3) {
    let (owner, half) = match server.entity_of(eid) {
        Some(e) if !e.left_owner => (
            e.owner,
            mc_physics::Kinematics::default_half_extents(e.kind.type_name()),
        ),
        _ => return,
    };
    let arrow_box = Aabb::new(
        pre_pos.x - half.x,
        pre_pos.y - half.y,
        pre_pos.z - half.z,
        pre_pos.x + half.x,
        pre_pos.y + half.y,
        pre_pos.z + half.z,
    );
    let swept = arrow_box
        .expanded_towards_vec(pre_vel)
        .inflated_uniform(1.0);
    if owner_collision_box(server, owner).is_none_or(|b| !swept.intersects(&b)) {
        if let Some(e) = server.entity_of_mut(eid) {
            e.left_owner = true;
        }
    }
}

/// `Projectile.canHitEntity` (`Projectile`) for one query: `owner == null || leftOwner ||
/// !owner.isPassengerOfSameVehicle(entity)`, with `isPassengerOfSameVehicle` = equal root vehicles
/// (`Entity`). Built once per query from the projectile's owner and latch.
#[derive(Clone, Copy)]
pub struct OwnerBlock {
    /// The owner's root vehicle while the owner still blocks; `None` once it left or there is no owner.
    root: Option<i32>,
}

impl OwnerBlock {
    pub fn new(server: &beichen_state::ServerState, owner: Option<i32>, left_owner: bool) -> Self {
        let root = if left_owner {
            None
        } else {
            owner.map(|o| beichen_combat::host::root_vehicle(server, o))
        };
        Self { root }
    }

    /// True when the owner clause refuses `candidate` (the owner, or anything in its root vehicle).
    pub fn blocks(&self, server: &beichen_state::ServerState, candidate: i32) -> bool {
        self.root.is_some_and(|root| beichen_combat::host::root_vehicle(server, candidate) == root)
    }
}

/// Box of an arrow's owner that `isOutsideOwnerCollisionRange` tests: a
/// player's pose box (spectators are not pickable) or a store mob's box. `None`
/// when the owner is gone, which vanilla reads as outside (`getOwner() == null`).
pub(super) fn owner_collision_box(server: &beichen_state::ServerState, owner: Option<i32>) -> Option<Aabb> {
    let owner = owner?;
    if let Some(p) = server.players().players.get(&owner) {
        if p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            return None;
        }
        return Some(beichen_player::movement::player_box(p.pose, p.pos));
    }
    match server.entity_of(owner) {
        Some(e) => match &e.data {
            EntData::Mob(m) if !m.living.dead => {
                let (w, h) = m.dims();
                Some(mob_hit_box(e.pos, w as f64, h as f64))
            }
            _ => None,
        },
        None => None,
    }
}

/// Store-centre mob box (`Entity.getBoundingBox` from the centre, the store convention).
pub(super) fn mob_hit_box(centre: Vec3, w: f64, h: f64) -> Aabb {
    let (w2, h2) = (w / 2.0, h / 2.0);
    Aabb::new(
        centre.x - w2,
        centre.y - h2,
        centre.z - w2,
        centre.x + w2,
        centre.y + h2,
        centre.z + w2,
    )
}

pub(super) fn arrow_dist_sq(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `AbstractArrow.findHitEntities` (`AbstractArrow`) →
/// `ProjectileUtil.getManyEntityHitResult` (`ProjectileUtil`):
/// every player and store mob the segment `from → to` touches, filtered by
/// `AbstractArrow.canHitEntity` (`AbstractArrow`): the owner is
/// skipped until `leftOwner` (`Projectile.canHitEntity`, `Projectile`)
/// and a player owner's arrow passes teammates whose team has friendly fire
/// off (`Player.canHarmPlayer`, via the server scoreboard). Sorted by the
/// target's feet distance from `from` (`AbstractArrow`). Returns
/// `(eid, clip point)` in that order.
pub(super) fn arrow_entity_hits(
    server: &mut beichen_state::ServerState,
    eid: i32,
    from: Vec3,
    to: Vec3,
    project_surface: bool,
) -> Vec<(i32, Vec3)> {
    let (owner, left_owner, tick_count, level) = match server.entity_of(eid) {
        Some(e) => (e.owner, e.left_owner, e.tick_count(), e.level),
        None => return Vec::new(),
    };
    // `ProjectileUtil.computeMargin` on the post-increment tick count
    // (`ServerLevel.tickNonPassenger` bumps `tickCount` before `entity.tick()`).
    let margin = mc_physics::spawn_margin(tick_count) as f64;
    let sweep = Aabb::new(
        from.x.min(to.x),
        from.y.min(to.y),
        from.z.min(to.z),
        from.x.max(to.x),
        from.y.max(to.y),
        from.z.max(to.z),
    )
    .inflated_uniform(margin + mc_physics::EPS);
    let nearby_eids = server.level_mut(level).entities.nearby_entity_eids_in_order(sweep);
    let mut nearby_players: Vec<i32> = Vec::new();
    crate::host::find_nearby_player_position(
        server,
        level,
        (sweep.min_x - 0.5, sweep.min_z - 0.5),
        (sweep.max_x + 0.5, sweep.max_z + 0.5),
        |pid, _, _, _| {
            nearby_players.push(pid);
            None::<()>
        },
    );
    let srv = &*server;
    let getter = ProjectileWorld {
        world: &srv.level(level).world,
        border: srv.level(level).border.bounds(),
    };
    let block_clip = |a: Vec3, b: Vec3| {
        mc_physics::clip_including_border(
            a,
            b,
            &getter,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
        .map(|hit| hit.location)
    };
    let blocked = OwnerBlock::new(srv, owner, left_owner);
    let excluded = |id: i32| blocked.blocks(srv, id);
    let owner_name = owner
        .and_then(|o| srv.players().players.get(&o))
        .map(|p| p.identity.name.as_str());
    let mut hits: Vec<(f64, i32, Vec3)> = Vec::new();
    for pid in nearby_players {
        let Some(p) = srv.players().players.get(&pid) else { continue };
        if p.level != level
            || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
            || p.dead
            || p.pos.y + 2.0 < sweep.min_y
            || p.pos.y > sweep.max_y
            || excluded(pid)
        {
            continue;
        }
        // `AbstractArrow.canHitEntity` (`AbstractArrow`): a player owner's
        // arrow passes a teammate whose team has friendly fire off (`Player.canHarmPlayer`).
        if owner_name.is_some_and(|name| !srv.players().scoreboard.can_harm(name, &p.identity.name)) {
            continue;
        }
        let bb = beichen_player::movement::player_box(p.pose, p.pos);
        if let Some(loc) = margin_hit_point(bb, margin, from, to, project_surface, &block_clip) {
            hits.push((arrow_dist_sq(from, p.pos), pid, loc));
        }
    }
    let entities = &srv.level(level).entities;
    for id in nearby_eids {
        let Some(e) = entities.get(id) else { continue };
        if e.removed || e.eid == eid {
            continue;
        }
        // The target's box and feet (`Entity.position()`), per kind. A mob's feet sit half
        // a box below the store centre.
        let (bb, feet) = match &e.data {
            EntData::Mob(mob) => {
                if mob.living.dead || excluded(e.eid) {
                    continue;
                }
                let (w, h) = mob.dims();
                (
                    mob_hit_box(e.pos, w as f64, h as f64),
                    Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z),
                )
            }
            // `ArmorStand.isPickable` = `super.isPickable() && !isMarker()` (`ArmorStand`).
            EntData::ArmorStand { marker: false, .. } if !excluded(e.eid) => {
                let (w, h) = e.kind.dims();
                (
                    mob_hit_box(e.pos, w as f64, h as f64),
                    Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z),
                )
            }
            // `BlockAttachedEntity.isPickable` is true (`BlockAttachedEntity`): a
            // painting or item frame is hit on its wall box.
            EntData::Painting { .. } | EntData::ItemFrame { .. } if !excluded(e.eid) => {
                let bb = beichen_player::entity::hanging::box_of(&e.data);
                (bb, beichen_player::entity::hanging::center_of(&bb))
            }
            // `EndCrystal.isPickable` is true: the crystal is hit on its store box.
            EntData::Crystal(_) if !excluded(e.eid) => {
                (beichen_state::entity_util::store_box(e), e.feet_pos())
            }
            // `ShulkerBullet.isPickable` is true: arrows and tridents destroy the bullet.
            EntData::ShulkerBullet { .. } if !excluded(e.eid) => {
                (beichen_state::entity_util::store_box(e), e.feet_pos())
            }
            // Pickable vehicles (TNT minecarts, minecarts, boats): swept on `[from, block_loc]`
            // before `arrow_hit_block` embeds the arrow into the rail or support block beneath.
            EntData::MinecartTnt { .. } | EntData::Minecart(_) | EntData::Boat(_)
                if !excluded(e.eid) =>
            {
                (beichen_state::entity_util::store_box(e), e.feet_pos())
            }
            // The dragon is hit through its `EnderDragonPart` boxes (`EnderDragon.getSubEntities`),
            // never the root box: clip every part and keep the nearest hit.
            EntData::Dragon(d) if !d.dead && !excluded(e.eid) => {
                let mut best: Option<(f64, Vec3)> = None;
                for p in d.parts.iter() {
                    let (hw, hh) = (p.half_width as f64, p.height as f64 / 2.0);
                    let pb = Aabb::new(
                        p.center.x - hw,
                        p.center.y - hh,
                        p.center.z - hw,
                        p.center.x + hw,
                        p.center.y + hh,
                        p.center.z + hw,
                    );
                    if let Some(loc) = margin_hit_point(pb, margin, from, to, project_surface, &block_clip) {
                        let dsq = arrow_dist_sq(from, loc);
                        if best.is_none_or(|(b, _)| dsq < b) {
                            best = Some((dsq, loc));
                        }
                    }
                }
                if let Some((_, loc)) = best {
                    hits.push((arrow_dist_sq(from, e.feet_pos()), e.eid, loc));
                }
                continue;
            }
            _ => continue,
        };
        if let Some(loc) = margin_hit_point(bb, margin, from, to, project_surface, &block_clip) {
            hits.push((arrow_dist_sq(from, feet), e.eid, loc));
        }
    }
    hits.sort_by(|a, b| a.0.total_cmp(&b.0));
    hits.into_iter().map(|(_, id, loc)| (id, loc)).collect()
}

/// `ProjectileUtil.getManyEntityHitResult`'s clip for one target box
/// (`ProjectileUtil`): the exact box first. Otherwise, with a
/// positive margin, the box inflated by `margin` is clipped for an outside
/// point, and the surface point is taken on the real box along
/// `outside → centre`, cut short by any block between them (`COLLIDER` shapes).
/// `projectSurfaceHitLocation` (`ProjectileUtil`, 26.3) picks what the margin hit
/// records: the surface point (`true`, `getEntityHitResult`) or the outside point (`false`,
/// `AbstractArrow.findHitEntities`, `AbstractArrow`).
pub(super) fn margin_hit_point(
    bb: Aabb,
    margin: f64,
    from: Vec3,
    to: Vec3,
    project_surface: bool,
    block_clip: impl Fn(Vec3, Vec3) -> Option<Vec3>,
) -> Option<Vec3> {
    if let Some((p, _)) = bb.clip(from, to) {
        return Some(p);
    }
    if margin <= 0.0 {
        return None;
    }
    let (outside, _) = bb.inflated_uniform(margin).clip(from, to)?;
    let centre = bb.center();
    let towards = block_clip(outside, centre).unwrap_or(centre);
    // The surface clip still gates the hit (`surfaceHit.isPresent()`, `ProjectileUtil`).
    let (surface, _) = bb.clip(outside, towards)?;
    Some(if project_surface { surface } else { outside })
}

/// `AbstractArrow.stepMoveAndHit`'s entity leg (`AbstractArrow`)
/// over `[tick-start, block_loc]`, or over the whole move when the step hit no
/// block. Returns `true` when any target was hit; the caller then skips the
/// block and flight tail handling for this tick.
pub(super) fn arrow_entity_leg(
    server: &mut beichen_state::ServerState,
    eid: i32,
    pre_pos: Vec3,
    pre_vel: Vec3,
    block_loc: Option<Vec3>,
    is_trident: bool,
) -> bool {
    let half_y = match server.entity_of(eid) {
        Some(e) => mc_physics::Kinematics::default_half_extents(e.kind.type_name()).y,
        None => return false,
    };
    let from = Vec3::new(pre_pos.x, pre_pos.y - half_y, pre_pos.z);
    let to = block_loc.unwrap_or(Vec3::new(
        from.x + pre_vel.x,
        from.y + pre_vel.y,
        from.z + pre_vel.z,
    ));
    // `ThrownTrident.findHitEntity` (`ThrownTrident`): a trident that already hit
    // something has no entity targets left.
    let dealt = is_trident
        && matches!(
            server.entity_of(eid).map(|e| &e.data),
            Some(EntData::Trident { dealt: true, .. })
        );
    // `ThrownTrident.findHitEntity` → `getEntityHitResult` (`projectSurfaceHitLocation` true, `ProjectileUtil`);
    // `AbstractArrow.findHitEntities` passes false (`AbstractArrow`).
    let hits = if dealt {
        Vec::new()
    } else {
        arrow_entity_hits(server, eid, from, to, is_trident)
    };
    let Some(&(_, first)) = hits.first() else {
        return false;
    };
    // Keep the arrow's tick-start position for the entity hit test so a
    // blocked/deflected arrow bounces from outside the victim's box rather
    // than snapping onto the top/back of the victim's hitbox (where gravity
    // could re-hit the shield on the next tick).
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = Vec3::new(first.x, first.y + half_y, first.z);
        e.vel = pre_vel;
    }
    let mut flying = true;
    for (victim, _) in hits {
        // `Projectile.hitTargetOrDeflectSelf` (`Projectile`): a deflecting breeze turns the
        // projectile around instead of being hit, and the step stops (`AbstractArrow`), so
        // the projectile keeps flying with its tail motion. Arrows and tridents are never wind charges.
        if server.breeze_deflect_entity_hit( eid, victim) {
            break;
        }
        flying = if is_trident {
            beichen_combat::tridents::trident_hit_entity(server, eid, victim)
        } else {
            arrow_hit_entity(server, eid, victim, from)
        };
        if !flying {
            break;
        }
    }
    if flying {
        arrow_post_hit_motion(server, eid);
    }
    true
}

/// `AbstractArrow.tick`'s tail after `stepMoveAndHit` (`AbstractArrow`)
/// for an arrow still flying after its target hits: drag unless in water, then gravity.
pub(super) fn arrow_post_hit_motion(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else {
        return;
    };
    let half = mc_physics::Kinematics::default_half_extents(e.kind.type_name());
    let getter = PhysicsWorld { world };
    e.vel = mc_physics::arrow_tail_velocity(e.pos, half, e.vel, &getter);
}

/// Which stuck-object count a `LivingEntity` keeps: arrows (`getArrowCount`) or stingers (`getStingerCount`),
/// `LivingEntity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StuckKind {
    Arrow,
    Stinger,
}

/// The stuck-arrow and stinger state of a living entity: a player, or a mob's `LivingState`. `None` for every other
/// entity.
pub fn stuck_counts_mut(server: &mut beichen_state::ServerState, eid: i32) -> Option<&mut beichen_player::entity::living::StuckCounts> {
    if server.players().players.contains_key(&eid) {
        return server.players_mut().players.get_mut(&eid).map(|p| &mut p.stuck);
    }
    match &mut server.entity_of_mut(eid)?.data {
        EntData::Mob(mob) => Some(&mut mob.living.stuck),
        _ => None,
    }
}

/// `LivingEntity.getArrowCount` / `getStingerCount` (`LivingEntity`); 0 for a non-living entity.
pub fn stuck_count(server: &mut beichen_state::ServerState, eid: i32, kind: StuckKind) -> i32 {
    stuck_counts_mut(server, eid).map_or(0, |s| match kind {
        StuckKind::Arrow => s.arrows,
        StuckKind::Stinger => s.stingers,
    })
}

/// `LivingEntity.setArrowCount` / `setStingerCount` (`LivingEntity`). `SynchedEntityData.set` dirties
/// the entry only when the value changes, so only a change queues the metadata entry.
pub fn set_stuck_count(server: &mut beichen_state::ServerState, eid: i32, kind: StuckKind, value: i32) {
    let changed = {
        let Some(s) = stuck_counts_mut(server, eid) else { return };
        let slot = match kind {
            StuckKind::Arrow => &mut s.arrows,
            StuckKind::Stinger => &mut s.stingers,
        };
        if *slot == value {
            false
        } else {
            *slot = value;
            true
        }
    };
    if changed {
        push_stuck_meta(server, eid, kind, value);
    }
}

/// `LivingEntity.tick`'s stuck-arrow and stinger decay (`LivingEntity`), once per tick.
pub fn tick_stuck_counts(server: &mut beichen_state::ServerState, eid: i32) {
    let (before, after) = {
        let Some(s) = stuck_counts_mut(server, eid) else { return };
        if s.arrows <= 0 && s.stingers <= 0 {
            return;
        }
        let before = (s.arrows, s.stingers);
        s.tick_arrows();
        s.tick_stingers();
        (before, (s.arrows, s.stingers))
    };
    if before.0 != after.0 {
        push_stuck_meta(server, eid, StuckKind::Arrow, after.0);
    }
    if before.1 != after.1 {
        push_stuck_meta(server, eid, StuckKind::Stinger, after.1);
    }
}

/// Queue `DATA_ARROW_COUNT_ID` / `DATA_STINGER_COUNT_ID` for the next tracker pass: a player's `meta_queue`
/// (flushed by `player_tick`) or a store mob's pending metadata (`sendChanges`).
pub(super) fn push_stuck_meta(server: &mut beichen_state::ServerState, eid: i32, kind: StuckKind, value: i32) {
    let index = match kind {
        StuckKind::Arrow => mc_data::entity_data::LivingEntity::DATA_ARROW_COUNT_ID,
        StuckKind::Stinger => mc_data::entity_data::LivingEntity::DATA_STINGER_COUNT_ID,
    };
    let item = mc_protocol::metadata::EntityDataItem::new(index, mc_protocol::metadata::EntityDataValue::Int(value));
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.meta_queue.push(item);
        p.meta_dirty = true;
    } else if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(item);
    }
}


pub(super) fn arrow_minecart_hit(
    server: &beichen_state::ServerState,
    eid: i32,
    pre_pos: Vec3,
) -> Option<i32> {
    let level = server.entity_level(eid);
    let entities = &server.level(level).entities;
    let tnt_carts = entities.tnt_minecart_eids();
    if tnt_carts.is_empty() {
        return None;
    }
    let (pos, tick_count) = {
        let e = server.entity_of(eid)?;
        (e.pos, e.tick_count())
    };
    let prev = pre_pos;
    let margin = mc_physics::spawn_margin(tick_count) as f64;
    let mut best: Option<(i32, f64)> = None;
    for &cart_eid in tnt_carts {
        let Some(e) = entities.get(cart_eid) else { continue };
        if e.removed || e.kind != EntityKind::TntMinecart {
            continue;
        }
        let bb = inflate(&entity_aabb(e.kind, e.pos), margin, margin, margin);
        if let Some((_, loc)) =
            mc_physics::entity_hit(prev, pos, [(e.eid as u64, bb)], margin as f32)
        {
            let dx = prev.x - loc.x;
            let dy = prev.y - loc.y;
            let dz = prev.z - loc.z;
            let d = dx * dx + dy * dy + dz * dz;
            if best.map(|(_, bd)| d < bd).unwrap_or(true) {
                best = Some((e.eid, d));
            }
        }
    }
    best.map(|(id, _)| id)
}

/// `AbstractArrow.onHitEntity` (`AbstractArrow`) for one target of
/// the arrow's sorted hit list (`stepMoveAndHit`, `AbstractArrow`).
/// `hit_vel` is the arrow's current velocity: the tick-start movement for the
/// first target (vanilla reads `getDeltaMovement()` for damage, and for
/// the hurt knockback direction, `Projectile`) and the reversed
/// velocity for any later target after a bounce. Returns `true` while the arrow
/// stays in flight (a failed hurt bounced it, or a piercing arrow passed
/// through) and `false` once it is discarded or stuck.
pub(super) fn arrow_hit_entity(
    server: &mut beichen_state::ServerState,
    eid: i32,
    victim: i32,
    approach_pos: Vec3,
) -> bool {
    // `Projectile.onHit` ENTITY arm (`Projectile`).
    projectile_land(server, eid, Some(victim), None);
    let (base_damage, crit, owner, pierce, potion, potion_scale, spectral, silent, hit_vel) = {
        let e = match server.entity_of(eid) {
            Some(e) => e,
            None => return false,
        };
        match &e.data {
            EntData::Arrow {
                base_damage,
                crit,
                owner,
                pierce,
                potion,
                potion_scale,
                spectral,
                ..
            } => (
                *base_damage,
                *crit,
                *owner,
                *pierce,
                potion.clone(),
                *potion_scale,
                *spectral,
                e.silent,
                e.vel,
            ),
            _ => return false,
        }
    };
    let speed = (hit_vel.x * hit_vel.x + hit_vel.y * hit_vel.y + hit_vel.z * hit_vel.z).sqrt();
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:arrow").y;
    let victim_is_mob_early = server
        .entity_of(victim)
        .map(|e| matches!(e.data, EntData::Mob(_)))
        .unwrap_or(false);
    // `AbstractArrow.onHitEntity` (`AbstractArrow`): the base
    // damage is the arrow's `baseDamage` (2.0) run through
    // `EnchantmentHelper.modifyDamage` over the FIRING WEAPON's enchantments,
    // with the arrow as the `direct_attacker` — that is how Power's
    // `add linear(1.0, 0.5)` lands. The port skipped this pass entirely, so
    // every Power V bow dealt the bare 2.0 * speed.
    let weapon_stack = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Arrow {
            fired_from_weapon, ..
        } => fired_from_weapon.clone(),
        _ => None,
    });
    let base_damage = match &weapon_stack {
        Some(weapon) => {
            let comps = beichen_combat::combat::weapon_components(&server.core().enchantments, weapon);
            let victim_query = mc_rules::enchant::EntityQuery {
                entity_type_id: mc_data::registry::protocol_id(
                    "minecraft:entity_type",
                    server
                        .entity_of(victim)
                        .map(|e| e.kind.type_name())
                        .unwrap_or("minecraft:player"),
                )
                .map(|id| id as u32),
                entity_type_name: Some(if victim_is_mob_early {
                    server
                        .entity_of(victim)
                        .map(|e| e.kind.type_name())
                        .unwrap_or("minecraft:zombie")
                } else {
                    "minecraft:player"
                }),
                is_player: !victim_is_mob_early,
                ..Default::default()
            };
            let arrow_query = mc_rules::enchant::EntityQuery {
                entity_type_id: mc_data::registry::protocol_id(
                    "minecraft:entity_type",
                    "minecraft:arrow",
                )
                .map(|id| id as u32),
                entity_type_name: Some("minecraft:arrow"),
                ..Default::default()
            };
            let dmg_query = mc_rules::enchant::DamageQuery {
                damage_type_id: damage::damage_type("minecraft:arrow").map(|t| t.id as u32),
                is_direct: Some(true),
                direct_entity: Some(arrow_query),
                attacker: owner.map(|_| mc_rules::enchant::EntityQuery::default()),
                location: None,
            };
            let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
            mc_rules::enchant::modify_damage(
                reg,
                &comps,
                victim_query,
                dmg_query,
                base_damage as f32,
                &mut beichen_combat::health::McRand(server.game_rng()),
            ) as f64
        }
        None => base_damage,
    };
    // `Mth.ceil(clamp(pow * baseDamage, 0, 2^31-1))` (`AbstractArrow`).
    let mut damage = mc_rules::projectile::arrow_damage(speed, base_damage);
    if crit {
        // `AbstractArrow` — `this.random.nextInt(damage / 2 + 2)`,
        // the arrow's own `Entity.random` stream.
        let Some(rng) = server.entity_random(eid) else {
            return false;
        };
        damage = mc_rules::projectile::arrow_crit_damage(damage, rng);
    }
    let ty = damage::damage_type("minecraft:arrow")
        .or_else(|| damage::damage_type("minecraft:generic"))
        .unwrap();
    // Derive the shield-blocking source position from the arrow's incoming
    // horizontal flight vector relative to the victim (falling back to the
    // pre-step `approach_pos` for near-vertical arrows). Using the post-clip
    // `first` point on the victim's AABB caused descending headshots and side
    // grazes landing past the victim's X/Z centre to register as >90° behind
    // the victim and bypass a raised frontal shield.
    let src_pos = if hit_vel.x * hit_vel.x + hit_vel.z * hit_vel.z > 1.0e-8 {
        let victim_pos = server
            .players()
            .players
            .get(&victim)
            .map(|p| p.pos)
            .or_else(|| server.entity_of(victim).map(|e| e.feet_pos()));
        match victim_pos {
            Some(vp) => Some(Vec3::new(vp.x - hit_vel.x, approach_pos.y, vp.z - hit_vel.z)),
            None => Some(approach_pos),
        }
    } else {
        Some(approach_pos)
    };
    let causing_is_player = owner.and_then(|o| server.players().players.get(&o)).is_some();
    let victim_is_player = server.players().players.contains_key(&victim);
    let victim_is_mob = server
        .entity_of(victim)
        .map(|e| matches!(e.data, EntData::Mob(_)))
        .unwrap_or(false);
    // `AbstractArrow.onHitEntity` (`AbstractArrow`): a burning
    // arrow ignites the victim for 5 s *before* `hurtOrSimulate`; a failed
    // hurt restores the pre-hit fire ticks.
    let prev_fire = server
        .entity_of(victim)
        .map(|e| e.remaining_fire_ticks)
        .or_else(|| server.players().players.get(&victim).map(|p| p.fire_ticks));
    if server
        .entity_of(eid)
        .map(|e| e.remaining_fire_ticks > 0)
        .unwrap_or(false)
    {
        server.ignite_entity_seconds( victim, 5.0);
    }
    // `AbstractArrow.onHitEntity` (`AbstractArrow`):
    // `DamageSource damageSource = this.damageSources().arrow(this, owner != null ? owner : this)`
    // — the source carries BOTH the projectile (`getDirectEntity`) and the shooter
    // (`getEntity`). The advancement triggers read them (`player_hurt_entity`'s
    // `damage.type.direct_entity` over `#minecraft:arrows`, `adventure/shoot_arrow`).
    let direct = mc_rules::enchant::EntityQuery {
        entity_type_id: mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:arrow")
            .map(|id| id as u32),
        entity_type_name: Some("minecraft:arrow"),
        ..Default::default()
    };
    let causing = owner.map(|o| {
        let name = if server.players().players.contains_key(&o) {
            "minecraft:player"
        } else {
            server
                .entity_of(o)
                .map(|e| e.kind.type_name())
                .unwrap_or("minecraft:player")
        };
        mc_rules::enchant::EntityQuery {
            entity_type_name: Some(name),
            is_player: causing_is_player,
            ..Default::default()
        }
    });
    let source = DamageSource {
        ty,
        causing,
        direct: Some(direct),
        source_position: None,
        direct_position: src_pos.map(|p| (p.x, p.y, p.z)),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: pierce > 0,
        direct_projectile_velocity: Some((hit_vel.x, hit_vel.z)),
        // Only mobs and the End bosses read this; the player path always passed `false`.
        causing_is_living_non_player: !victim_is_player && !causing_is_player && owner.is_some(),
        causing_is_player,
        // `DamageSource.isDirect()` is `causingEntity == directEntity`: the arrow
        // source is `arrow(this, owner != null ? owner : this)`, so it is direct
        // only when ownerless. Claiming direct for an owned arrow made the
        // advancement hurt path substitute the shooter for the arrow as the
        // `direct_entity` (`adventure/shoot_arrow` over `#minecraft:arrows`).
        is_direct: Some(owner.is_none()),
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    // `AbstractArrow.onHitEntity` (`AbstractArrow`): `livingOwner.setLastHurtMob(entity)` before the hurt.
    if let Some(o) = owner {
        server.set_last_hurt_mob( o, victim);
    }
    let hit = if matches!(
        server.entity_of(victim).map(|e| e.kind),
        Some(EntityKind::TntMinecart)
    ) {
        let on_fire = server
            .entity_of(eid)
            .map(|e| e.remaining_fire_ticks > 0)
            .unwrap_or(false);
        let speed_sqr = hit_vel.x * hit_vel.x + hit_vel.y * hit_vel.y + hit_vel.z * hit_vel.z;
        if on_fire {
            // Flaming arrow hitting a TNT minecart triggers immediate detonation.
            hurt_minecart_tnt(server, victim, &source, Some(speed_sqr), owner);
            true
        } else {
            let creative = owner
                .and_then(|o| server.players().players.get(&o))
                .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
            crate::vehicle::minecart::hurt_minecart(server, victim, damage as f32, creative, owner)
        }
    } else {
        hurt_projectile_victim(server, victim, &source, damage as f32, owner)
    };
    if hit {
        // `if (entity instanceof LivingEntity mob) { if (!this.level().isClientSide() && this.getPierceLevel() <= 0)
        // mob.setArrowCount(mob.getArrowCount() + 1); … }` (`AbstractArrow`): a landed non-piercing hit
        // leaves one more arrow stuck in a living target, player or mob.
        if pierce == 0 && (victim_is_player || victim_is_mob) {
            let arrows = stuck_count(server, victim, StuckKind::Arrow);
            set_stuck_count(server, victim, StuckKind::Arrow, arrows + 1);
        }
        // `if (entity instanceof LivingEntity mob) { … if (!entity.isAlive() &&
        // this.piercedAndKilledEntities != null) add; …
        // CriteriaTriggers.KILLED_BY_ARROW.trigger(player, list|List.of(entity),
        // firedFromWeapon) }` (`AbstractArrow`). The victim must be
        // a living entity (a player or a mob) and the shooter a player.
        let victim_dead = if server.players().players.contains_key(&victim) {
            server
                .players().players
                .get(&victim)
                .map(|p| p.dead || p.health <= 0.0)
                .unwrap_or(false)
        } else {
            server.entity_of(victim).is_some_and(|e| {
                matches!(&e.data, EntData::Mob(m) if m.living.dead || m.living.is_dead_or_dying())
            })
        };
        if victim_dead && victim_is_mob || victim_dead && victim_is_player {
            let (weapon, mut killed) = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Arrow {
                    fired_from_weapon,
                    pierced_killed,
                    ..
                }) => (fired_from_weapon.clone(), pierced_killed.clone()),
                _ => (None, Vec::new()),
            };
            let list = if pierce > 0 {
                // `piercedAndKilledEntities` is only allocated for piercing arrows.
                killed.push(victim);
                if let Some(e) = server.entity_of_mut(eid) {
                    if let EntData::Arrow { pierced_killed, .. } = &mut e.data {
                        *pierced_killed = killed.clone();
                    }
                }
                killed
            } else {
                vec![victim]
            };
            if let Some(owner) = owner.filter(|o| server.players().players.contains_key(o)) {
                crate::advancements::killed_by_arrow(
                    server,
                    owner,
                    &list,
                    weapon.as_deref(),
                );
            }
        }
    }
    if !hit {
        // `entity.projectileReceivesSideEffectsOnHit(false)` (`AbstractArrow`): only an
        // Enderman refuses (`Enderman`), so its failed hit leaves the arrow flying with no
        // fire restore, deflect or drop.
        let victim_is_enderman = server.entity_of(victim).is_some_and(
            |e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:enderman"),
        );
        if victim_is_enderman {
            return true;
        }
        // `entity.setRemainingFireTicks(remainingFireTicks)` (`AbstractArrow`).
        if let Some(prev) = prev_fire {
            restore_fire_ticks(server, victim, prev);
        }
        // Restore the pre-step position before reversing so a shield-blocked
        // arrow bounces away from outside the victim's hitbox instead of
        // remaining embedded on top of the victim's head/face and re-hitting
        // the shield on the next tick.
        if let Some(e) = server.entity_of_mut(eid) {
            e.pos = Vec3::new(approach_pos.x, approach_pos.y + half_y, approach_pos.z);
        }
        // `deflect(REVERSE, entity, owner, false, 0.2)` (`AbstractArrow`): `deflect_reverse` applies
        // the `-0.5` REVERSE factor then the 0.2 power, the same product as 26.2's deflect-then-`scale(0.2)`.
        if !deflect_reverse(server, eid, (0.2, 0.2, 0.2)) {
            return false;
        }
        let Some(e) = server.entity_of_mut(eid) else {
            return false;
        };
        // `if (getDeltaMovement().lengthSqr() < 1.0E-7)`: drop the pickup
        // item for ALLOWED pickups (`spawnAtLocation(…, 0.1F)`), discard.
        if e.vel.x * e.vel.x + e.vel.y * e.vel.y + e.vel.z * e.vel.z < 1.0e-7 {
            let pickup = matches!(e.data, EntData::Arrow { pickup: 1, .. });
            let drop_at = Vec3::new(e.pos.x, e.pos.y - half_y + 0.1, e.pos.z);
            let level = e.level;
            e.removed = true;
            if pickup {
                // `spawnAtLocation(level, getPickupItem(), 0.1F)` (`AbstractArrow`): feet at +0.1, no
                // scatter, pickup delay 10 (`setDefaultPickUpDelay`).
                if let Some(stack) = arrow_pickup_stack(server, eid) {
                    spawn_item_ctor(server, level, drop_at, mc_rules::item_entity::DEFAULT_PICKUP_DELAY, stack);
                }
            }
            return false;
        }
        // `ProjectileDeflection.REVERSE` sets `needsSync`: resend motion and yaw.
        if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
            tr.needs_sync = true;
        }
        return true;
    }
    if let Some(shooter) = owner
        && server.listens(beichen_state::hooks::EventKind::ProjectileHit)
    {
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.on_projectile_hit(server.as_host_ops_mut(), shooter, victim);
        }
        let _ = server.swap_game_slot(g);
    }
    // `AbstractArrow.doKnockback` (`AbstractArrow`): the firing
    // weapon's `knockback` effects (Punch) evaluated with the arrow as the
    // direct attacker, then `push(dir * kb * 0.6 * (1 - KB_RESIST))` with a
    // fixed 0.1 upward. Runs only on a landed hurt, before the post-attack
    // and post-hurt effect passes.
    if let Some(weapon) = &weapon_stack {
        let comps = beichen_combat::combat::weapon_components(&server.core().enchantments, weapon);
        let arrow_query = mc_rules::enchant::EntityQuery {
            entity_type_id: mc_data::registry::protocol_id(
                "minecraft:entity_type",
                "minecraft:arrow",
            )
            .map(|id| id as u32),
            entity_type_name: Some("minecraft:arrow"),
            ..Default::default()
        };
        let victim_query = mc_rules::enchant::EntityQuery {
            entity_type_name: Some(if victim_is_mob {
                server
                    .entity_of(victim)
                    .map(|e| e.kind.type_name())
                    .unwrap_or("minecraft:zombie")
            } else {
                "minecraft:player"
            }),
            is_player: !victim_is_mob,
            ..Default::default()
        };
        let dmg_query = mc_rules::enchant::DamageQuery {
            damage_type_id: damage::damage_type("minecraft:arrow").map(|t| t.id as u32),
            is_direct: Some(true),
            direct_entity: Some(arrow_query),
            attacker: None,
            location: None,
        };
        let reg: &mc_rules::enchant::Enchantments = &server.core().enchantments;
        let punch = mc_rules::enchant::modify_knockback(reg, &comps, victim_query, dmg_query, 0.0);
        if punch > 0.0 {
            let kb_res = if victim_is_mob {
                server.entity_of(victim).and_then(|e| match &e.data {
                    EntData::Mob(m) => Some(m.living.attributes.value_now("knockback_resistance")),
                    _ => None,
                })
            } else {
                Some(
                    server
                        .players().players
                        .get(&victim)
                        .map(|p| p.attributes.value_now("knockback_resistance"))
                        .unwrap_or(0.0),
                )
            }
            .unwrap_or(0.0);
            if let Some(kb) = mc_rules::projectile::arrow_knockback(hit_vel, punch, kb_res) {
                if victim_is_mob {
                    if let Some(e) = server.entity_of_mut(victim) {
                        e.vel.x += kb.x;
                        e.vel.y += kb.y;
                        e.vel.z += kb.z;
                    }
                    server.players_mut().tracker.mark_dirty(victim);
                } else if let Some(p) = server.players_mut().players.get_mut(&victim) {
                    p.delta.x += kb.x;
                    p.delta.y += kb.y;
                    p.delta.z += kb.z;
                    p.hurt_marked = true;
                    p.velocity_sync = true;
                }
            }
        }
    }
    // `Arrow.doPostHurtEffects`: tipped contents apply with duration scale
    // 1.0 on a direct hit (`Arrow`, `PotionContents.forEachEffect`).
    if let Some(pc) = potion {
        let contents = crate::items::wire_potion_contents_public(&pc);
        // Undead invert instant heal/harm (`isInvertedHealAndHarm`).
        let inverted = victim_is_mob
            && server
                .entity_of(victim)
                .map(|e| {
                    if let EntData::Mob(m) = &e.data {
                        mc_data::entity::EntityType::from_name(m.type_name())
                            .map(mc_rules::effects::is_inverted_heal_and_harm)
                            .unwrap_or(false)
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
        // `Arrow.doPostHurtEffects` (`Arrow`): the effect list is
        // `forEachEffect(apply, getPotionDurationScale())` — the tipped
        // arrow's 0.125, so a 3600-tick effect lands as 450.
        for action in mc_rules::consumables::drink_actions(&contents, potion_scale, inverted) {
            use mc_rules::consumables::PotionAction;
            match (victim_is_mob, action) {
                (true, PotionAction::Apply(inst)) => {
                    server.apply_effect_mob( victim, inst);
                }
                (true, PotionAction::Instant(out)) => {
                    server.apply_instant_mob( victim, out, owner);
                }
                (false, action) => {
                    crate::items::apply_potion_action(server, victim, action, None);
                }
            }
        }
    }
    // `SpectralArrow.doPostHurtEffects` (`SpectralArrow`):
    // Glowing 200 ticks, amplifier 0.
    if spectral {
        if let Some(glow) = mc_rules::effects::MobEffect::from_name("minecraft:glowing") {
            let inst = mc_rules::effects::MobEffectInstance::new(glow, 200);
            if victim_is_mob {
                server.apply_effect_mob( victim, inst);
            } else {
                beichen_combat::health::apply_effect(server, victim, inst);
            }
        }
    }
    // `AbstractArrow.onHitEntity`: a player target that is not the
    // shooter, hit by a ServerPlayer's arrow that is not silent, sends the
    // shooter `ClientboundGameEventPacket.PLAY_ARROW_HIT_SOUND` (event 6), which
    // their client renders as `entity.arrow.hit_player`.
    if victim_is_player && !silent && owner != Some(victim) {
        if let Some(shooter) = owner.and_then(|o| server.players_mut().players.get_mut(&o)) {
            shooter.conn.send(
                wp::GameEvent::ID,
                &wp::GameEvent {
                    event: 6,
                    param: 0.0,
                },
            );
        }
    }
    // `playSound(this.soundEvent, 1.0F, 1.2F / (random.nextFloat() * 0.2F + 0.9F))`
    // (`AbstractArrow`): `Entity.playSound` is skipped for silent entities
    // and the source is NEUTRAL. Position is the feet (`Entity.getX/Y/Z`). The
    // pitch roll is `this.random` — the arrow's own `Entity.random` stream.
    if !silent {
        let pitch = server
            .entity_random(eid)
            .map(|rng| mc_rules::projectile::arrow_hit_ground_pitch(rng))
            .unwrap_or(1.2);
        let feet = server
            .entity_of(eid)
            .map(|e| Vec3::new(e.pos.x, e.pos.y - half_y, e.pos.z))
            .unwrap_or_default();
        if let Some(level) = server.tracked_entity_level(eid) {
            broadcast_sound(server, level, "minecraft:entity.arrow.hit", feet, SoundSource::Neutral, 1.0, pitch);
        }
    }
    // Stick-or-discard: `if (this.getPierceLevel() <= 0) this.discard()`
    // (`AbstractArrow`). Piercing arrows keep flying.
    if pierce > 0 {
        return true;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    false
}

/// `ProjectileDeflection.REVERSE` (`ProjectileDeflection`) for a projectile that hit
/// an entity: `setDeltaMovement(getDeltaMovement().scale(-0.5))`, then the yaw turns by
/// `170..190` from the projectile's own `Entity.random` (`Projectile`), and the
/// velocity scales per axis by `factor` (the arrow's `scale(0.2)`, `AbstractArrow`; the
/// trident's `multiply(0.02, 0.2, 0.02)`, `ThrownTrident`). Returns `false` when the
/// projectile is gone.
pub fn deflect_reverse(server: &mut beichen_state::ServerState, eid: i32, factor: (f64, f64, f64)) -> bool {
    let turn = server
        .entity_random(eid)
        .map(|rng| mc_rules::projectile::arrow_deflect_turn(rng))
        .unwrap_or(180.0);
    let Some(e) = server.entity_of_mut(eid) else {
        return false;
    };
    let flipped = Vec3::new(e.vel.x * -0.5, e.vel.y * -0.5, e.vel.z * -0.5);
    e.vel = Vec3::new(
        flipped.x * factor.0,
        flipped.y * factor.1,
        flipped.z * factor.2,
    );
    e.y_rot += turn;
    true
}

/// Index of the dragon part whose box is nearest `pos` (0 when inside): a projectile hit on
/// the HEAD/NECK keeps full damage, any other part is quartered by `hurt_dragon`.
pub(crate) fn dragon_part_at(
    parts: &[beichen_player::entity::dragon::DragonPartBox],
    pos: Vec3,
) -> u8 {
    let mut best = (0u8, f64::INFINITY);
    for (i, p) in parts.iter().enumerate() {
        let hw = f64::from(p.half_width);
        let h = f64::from(p.height);
        let d = Aabb::new(
            p.center.x - hw,
            p.center.y - h / 2.0,
            p.center.z - hw,
            p.center.x + hw,
            p.center.y + h / 2.0,
            p.center.z + hw,
        )
        .distance_to_sqr(pos);
        if d < best.1 {
            best = (i as u8, d);
        }
    }
    best.0
}

#[cfg(test)]
mod dragon_part_tests {
    use super::*;
    use beichen_player::entity::dragon::DragonPartBox;

    fn parts() -> [DragonPartBox; 8] {
        let mut p = [DragonPartBox::default(); 8];
        for (i, b) in p.iter_mut().enumerate() {
            *b = DragonPartBox {
                center: Vec3::new(i as f64 * 20.0, 70.0, 0.0),
                half_width: 1.0,
                height: 2.0,
            };
        }
        p
    }

    #[test]
    fn head_and_neck_resolve_to_full_damage_parts() {
        let p = parts();
        assert_eq!(dragon_part_at(&p, Vec3::new(0.0, 70.0, 0.0)), 0);
        assert_eq!(dragon_part_at(&p, Vec3::new(20.5, 70.5, 0.0)), 1);
    }

    #[test]
    fn body_and_wing_resolve_to_quartered_parts() {
        let p = parts();
        assert_eq!(dragon_part_at(&p, Vec3::new(40.0, 70.0, 0.0)), 2);
        assert_eq!(dragon_part_at(&p, Vec3::new(100.0, 70.0, 1.0)), 5);
    }
}

/// The projectile's hurt on one target (`hurtOrSimulate`, `AbstractArrow`,
/// `ThrownTrident`): the End dragon and crystals take it through their own
/// `hurtServer`, other mobs through `hurt_mob`, players through `hurt_player_full`. Returns the
/// hurt's `success`.
pub fn hurt_projectile_victim(
    server: &mut beichen_state::ServerState,
    victim: i32,
    source: &DamageSource,
    damage: f32,
    owner: Option<i32>,
) -> bool {
    let kind = server.entity_of(victim).map(|e| e.kind);
    let victim_is_mob = server
        .entity_of(victim)
        .map(|e| matches!(e.data, EntData::Mob(_)))
        .unwrap_or(false);
    if matches!(kind, Some(EntityKind::EnderDragon)) {
        let part = server.entity_of(victim).and_then(|e| match &e.data {
            EntData::Dragon(d) => source
                .direct_position
                .or(source.source_position)
                .map(|(x, y, z)| dragon_part_at(&d.parts, Vec3::new(x, y, z))),
            _ => None,
        });
        server.hurt_dragon(victim, part, source, damage, owner)
    } else if matches!(kind, Some(EntityKind::EndCrystal)) {
        server.hurt_crystal( victim, source, damage, owner)
    } else if matches!(kind, Some(EntityKind::ShulkerBullet)) {
        beichen_combat::combat::hurt_shulker_bullet(server, victim, source, owner)
    } else if matches!(kind, Some(EntityKind::TntMinecart)) {
        if source.is("is_fire") || source.is("is_explosion") {
            hurt_minecart_tnt(server, victim, source, None, owner);
            true
        } else {
            let creative = owner
                .and_then(|o| server.players().players.get(&o))
                .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
            crate::vehicle::minecart::hurt_minecart(server, victim, damage, creative, owner)
        }
    } else if server
        .entity_of(victim)
        .is_some_and(|e| matches!(e.data, EntData::Minecart(_)))
    {
        let creative = owner
            .and_then(|o| server.players().players.get(&o))
            .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
        crate::vehicle::minecart::hurt_minecart(server, victim, damage, creative, owner)
    } else if server
        .entity_of(victim)
        .is_some_and(|e| matches!(e.data, EntData::Boat(_)))
    {
        let creative = owner
            .and_then(|o| server.players().players.get(&o))
            .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
        crate::vehicle::boat::hurt_boat(server, victim, damage, creative)
    } else if victim_is_mob {
        server.hurt_mob( victim, source, damage, owner)
    } else if matches!(kind, Some(EntityKind::ArmorStand)) {
        // `hurtOrSimulate` → `ArmorStand.hurtServer` (`ArmorStand`): an
        // arrow (`always_kills_armor_stands`) kills it, any other projectile breaks it
        // only on a second hit within 5 ticks.
        hurt_armor_stand(server, victim, source, owner)
    } else if matches!(kind, Some(EntityKind::Painting)) {
        // `BlockAttachedEntity.hurtServer` (`BlockAttachedEntity`): any
        // non-invulnerable projectile breaks the painting and drops its item.
        let level = server.entity_level(victim);
        crate::hanging::painting_hurt(server, level, victim, owner)
    } else if matches!(kind, Some(EntityKind::ItemFrame | EntityKind::GlowItemFrame)) {
        // `ItemFrame.hurtServer`: drops a framed item (keeping the frame) or
        // breaks an empty frame. `frame_hurt` returns whether the frame survived.
        let level = server.entity_level(victim);
        let before = server.entity_of(victim).and_then(|e| match &e.data {
            EntData::ItemFrame { fixed, item, .. } => Some((*fixed, e.removed, item.is_some())),
            _ => None,
        });
        let survived = crate::hanging::frame_hurt(server, level, victim, owner, false);
        match before {
            Some((false, false, had_item)) => {
                let after_has_item = server.entity_of(victim).is_some_and(|e| {
                    matches!(&e.data, EntData::ItemFrame { item: Some(_), .. })
                });
                !survived || (had_item && !after_has_item)
            }
            _ => false,
        }
    } else {
        // `hurtOrSimulate` on a player is the hurt's `success` (`LivingEntity.hurtServer`
        // return, `LivingEntity`). `hurt_player_full` returns `None` for the
        // early-outs vanilla reports as `hurtServer` → false (creative/abilities.invulnerable,
        // not client-loaded, Meetups or plugin cancel, vanish) and `Some(success = false)` for
        // the damage-cooldown drop (`LivingEntity`).
        beichen_combat::health::hurt_player_full(
            server,
            victim,
            source.clone(),
            damage,
            None,
            owner,
        )
        .is_some_and(|r| r.success)
    }
}

/// `entity.setRemainingFireTicks(prev)` for a target whose hurt failed
/// (`AbstractArrow`); players keep fire ticks on the `Player`.
pub(super) fn restore_fire_ticks(server: &mut beichen_state::ServerState, victim: i32, prev: i32) {
    if let Some(e) = server.entity_of_mut(victim) {
        e.remaining_fire_ticks = prev;
    } else if let Some(p) = server.players_mut().players.get_mut(&victim) {
        p.fire_ticks = prev;
    }
}

/// `Projectile.onHitBlock`'s per-block hook (`Projectile`):
/// `state.onProjectileHit(level, state, hit, projectile)` — the
/// `BlockBehaviour.onProjectileHit` default is a no-op; the ported overrides
/// are `AmethystBlock.onProjectileHit` (`AmethystBlock`) with the
/// block chime at the hit cell: `playSound(null, hitPos,
/// AMETHYST_BLOCK_CHIME, SoundSource.BLOCKS, 1.0F,
/// 0.5F + level.getRandom().nextFloat() * 1.2F)` (`Level.playSound`'s
/// `BlockPos` overload centres on the cell; `SoundSource.BLOCKS` = 4) and
/// `BigDripleafBlock.onProjectileHit` (`BigDripleafBlock`)
/// slamming the leaf straight to FULL.
/// The seam with the hit's geometry: `BlockHitResult.getLocation()`
/// (`BlockHitResult`), which `TargetBlock.getRedstoneStrength`
/// (`TargetBlock`) reads. The hit direction is derived from the
/// location (`BlockHitResult.getDirection()` is the face the ray entered, i.e.
/// the axis whose cell boundary the location sits on).
pub(super) fn block_on_projectile_hit_with_location(
    server: &mut beichen_state::ServerState,
    eid: i32,
    at: BlockPos,
    location: Option<Vec3>,
    face: Option<mc_physics::Face>,
    hit_vel: Vec3,
) {
    let level = server.entity_level(eid);
    let block = server.level(level).world.block_state(at).block();
    match block.name() {
        "minecraft:amethyst_block" => {
            // `level.getRandom()` — `server.game_rng()` is the level RNG stand-in.
            let pitch = {
                use rand::Rng;
                0.5 + server.game_rng().random::<f32>() * 1.2
            };
            broadcast_sound(
                server,
                level,
                "minecraft:block.amethyst_block.chime",
                Vec3::new(at.x as f64 + 0.5, at.y as f64 + 0.5, at.z as f64 + 0.5),
                SoundSource::Blocks,
                1.0,
                pitch,
            );
        }
        "minecraft:big_dripleaf" => {
            beichen_world::blocks::misc::big_dripleaf_projectile_tilt(
                &mut server.level_ctx(level),
                at,
            );
        }
        // `DecoratedPotBlock.onProjectileHit` (`DecoratedPotBlock`).
        "minecraft:decorated_pot" => {
            crate::decorated_pot::projectile_hit(server, level, at, eid)
        }
        // `TargetBlock.onProjectileHit` (`TargetBlock`):
        // `updateRedstoneOutput(level, state, hitResult, projectile)` sets the
        // `power` property and schedules the 20-tick (arrow) / 8-tick (other)
        // reset tick, then — for a `ServerPlayer` owner — `awardStat(
        // Stats.TARGET_HIT)` and `CriteriaTriggers.TARGET_BLOCK_HIT.trigger(
        // playerOwner, projectile, hitResult.getLocation(), outputStrength)`.
        "minecraft:target" => {
            target_block_hit(server, level, eid, at, location, face);
        }
        // `BellBlock.onProjectileHit` (`BellBlock`) → `onHit` with
        // `requireHitFromCorrectSide = true`: the projectile rings the bell (its
        // owner only matters for the stat).
        "minecraft:bell" => {
            server.mob_block_event(crate::host::MobBlockEvent::VillagerRingBell { level, pos: at });
        }
        // `ChorusFlowerBlock.onProjectileHit` (`ChorusFlowerBlock`, 26.3):
        // `level instanceof ServerLevel && projectile.mayInteract(serverLevel, pos)
        // && projectile.mayBreak(serverLevel, pos)` → `level.destroyBlock(pos, true, projectile)`.
        "minecraft:chorus_flower" => {
            if projectile_may_interact(server, eid) && projectile_may_break(server, eid) {
                server.destroy_block(level, at, true, Some(eid));
            }
        }
        // `SpeleothemBlock.onProjectileHit` (`SpeleothemBlock`):
        // `mayInteract && mayBreak && projectile instanceof ThrownTrident
        // && deltaMovement.length() > 0.6` → `level.destroyBlock(pos, true)`.
        // `deltaMovement` is the tick-start velocity (`hit_vel`): vanilla reads it
        // before the projectile's own motion update.
        "minecraft:pointed_dripstone" => {
            let is_trident = matches!(
                server.entity_of(eid).map(|e| &e.data),
                Some(EntData::Trident { .. })
            );
            let speed =
                (hit_vel.x * hit_vel.x + hit_vel.y * hit_vel.y + hit_vel.z * hit_vel.z).sqrt();
            if is_trident
                && speed > 0.6
                && projectile_may_interact(server, eid)
                && projectile_may_break(server, eid)
            {
                server.destroy_block(level, at, true, None);
            }
        }
        // `AbstractCandleBlock.onProjectileHit` (`AbstractCandleBlock`):
        // `projectile.isOnFire() && canBeLit(state)` → `setLit(true)`.
        // `isOnFire` (`Entity`) = `remainingFireTicks > 0`;
        // `canBeLit` (`AbstractCandleBlock` + the
        // `CandleBlock` `!WATERLOGGED` clause).
        _ if beichen_world::blocks::misc::is_candle_block(block)
            || beichen_world::blocks::misc::is_candle_cake(block) =>
        {
            let on_fire = server
                .entity_of(eid)
                .map(|e| e.remaining_fire_ticks > 0)
                .unwrap_or(false);
            let state = server.level(level).world.block_state(at);
            if on_fire && beichen_world::blocks::misc::candle_can_be_lit(state) {
                beichen_world::blocks::misc::candle_set_lit(
                    &mut server.level_ctx(level),
                    at,
                    state,
                    true,
                );
            }
        }
        // `CampfireBlock.onProjectileHit` (`CampfireBlock`): a server-level projectile that is on fire,
        // may interact with the block, and meets an unlit, unwaterlogged campfire (soul campfire included) sets
        // `LIT` with `setBlock(pos, …, 11)`.
        _ if block.name().ends_with("campfire") => {
            let state = server.level(level).world.block_state(at);
            let on_fire = server.entity_of(eid).is_some_and(|e| e.remaining_fire_ticks > 0);
            if on_fire
                && state.property("lit") == Some("false")
                && state.property("waterlogged") != Some("true")
                && projectile_may_interact(server, eid)
            {
                server.set_block(level, at, beichen_world::blocks::set(state, "lit", "true"), 11);
            }
        }
        _ => {}
    }
}

/// `Projectile.mayInteract` (`Projectile`): a player owner goes through
/// `ServerPlayer.mayInteract` (`ServerPlayer` = `Entity.mayInteract`, always
/// true, `Entity`, and `Level.mayInteract`, whose spawn-protection/world-border
/// body is unmodelled in this port), a missing owner passes, a mob owner is gated on
/// `mob_griefing`.
pub(super) fn projectile_may_interact(server: &beichen_state::ServerState, eid: i32) -> bool {
    let owner = server.entity_of(eid).and_then(|e| e.owner);
    match owner {
        Some(o) if server.players().players.contains_key(&o) => true,
        Some(_) => beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::MOB_GRIEFING,
        ),
        None => true,
    }
}

/// `Projectile.mayBreak` (`Projectile`): `#impact_projectiles`,
/// `projectiles_can_break_blocks` (`GameRules`), and
/// `canBreakBlockInAdventureMode`.
pub fn projectile_may_break(server: &beichen_state::ServerState, eid: i32) -> bool {
    let impact = server
        .entity_of(eid)
        .and_then(|e| mc_data::entity::EntityType::from_name(e.kind.type_name()))
        .is_some_and(|ty| {
            mc_data::tags::contains("minecraft:entity_type", "impact_projectiles", ty.0)
        });
    impact
        && beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::PROJECTILES_CAN_BREAK_BLOCKS,
        )
        && projectile_can_break_in_adventure_mode(server, eid)
}

/// `Projectile.canBreakBlockInAdventureMode` (`Projectile`). The `canBreak`
/// predicate (`Projectile`, from the item's `CAN_BREAK` component) is not
/// modelled by this port, so it is always null: the branch that tests it yields false and
/// the other branch yields true. The condition is vanilla's
/// `(owner != null || defaultGameType == ADVENTURE) && !(owner is a Player not in ADVENTURE)`,
/// with `defaultGameType` read from `config.gamemode` (`command/admin_cmds.rs:132-135`).
pub(super) fn projectile_can_break_in_adventure_mode(server: &beichen_state::ServerState, eid: i32) -> bool {
    let owner = server.entity_of(eid).and_then(|e| e.owner);
    let owner_present =
        owner.is_some_and(|o| server.players().players.contains_key(&o) || server.entity_of(o).is_some());
    let owner_player_not_adventure = owner
        .and_then(|o| server.players().players.get(&o))
        .is_some_and(|p| p.gamemode != beichen_player::GAMEMODE_ADVENTURE);
    let default_adventure = server.core().config.gamemode_id() == beichen_player::GAMEMODE_ADVENTURE;
    // `(owner != null || defaultGameType == ADVENTURE) && !(owner is a non-adventure player)`:
    // the branch that consults `canBreak`, which is null here, so it yields false.
    let consults_can_break = (owner_present || default_adventure) && !owner_player_not_adventure;
    !consults_can_break
}

/// `TargetBlock.onProjectileHit` (`TargetBlock`).
///
/// The redstone strength is `TargetBlock.getRedstoneStrength`: the
/// hit's offset from the face centre on the two axes perpendicular to the hit
/// direction, `max(1, ceil(15 * clamp((0.5 - distance) / 0.5, 0, 1)))`.
/// The port has no `BlockHitResult` at the block-hook seam (the projectile
/// lands on the cell), so the axis-agnostic value is taken at the cell centre
/// (`distance = 0` → strength 15) — see the documented divergence below.
pub(super) fn target_block_hit(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    eid: i32,
    at: BlockPos,
    location: Option<Vec3>,
    face: Option<mc_physics::Face>,
) {
    let state = server.level(level).world.block_state(at);
    if state.block().name() != "minecraft:target" {
        return;
    }
    let strength = match (location, face) {
        (Some(loc), Some(face)) => target_redstone_strength(face, loc),
        // No geometry at the seam (a caller that only knows the position —
        // the throwable path's `throwable_hit_block` has no clip result):
        // vanilla always has a `BlockHitResult` here, so the documented
        // fallback is the face-centre value 15.
        _ => 15,
    };
    // `if (!level.getBlockTicks().hasScheduledTick(...)) setOutputPower(...)`
    // : write `power` and schedule the reset. `TargetBlock.tick`
    //  clears the property after `duration`.
    let arrow = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Arrow { .. })
    );
    let duration = if arrow { 20 } else { 8 };
    let powered = state
        .with_property("power", &strength.to_string())
        .unwrap_or(state);
    server.set_block(level, at, powered, 3);
    beichen_world::access::LevelAccess::schedule_block_tick(
        &mut server.level_ctx(level),
        at,
        state.block(),
        duration,
        0,
    );
    // `playerOwner.awardStat(Stats.TARGET_HIT)` + the `TARGET_BLOCK_HIT`
    // trigger.
    let owner = server.entity_of(eid).and_then(|e| e.owner);
    let Some(owner) = owner.filter(|o| server.players().players.contains_key(o)) else {
        return;
    };
    crate::statistics::award(server, owner, beichen_world::stats::TARGET_HIT);
    // `EntityPredicate.createContext(player, projectile)` for the projectile
    // half of the criterion: the port reuses the generic entity snapshot the
    // other projectile triggers take (`resolve_entity_ref`).
    if let Some(info) = crate::advancements::any_entity_info(server, eid) {
        let event = mc_advancements::Event::TargetHit {
            projectile: &info,
            signal_strength: strength,
        };
        crate::advancements::trigger(server, owner, &event);
    }
}

/// `TargetBlock.getRedstoneStrength(BlockHitResult, Vec3)`
/// (`TargetBlock`):
///
/// ```java
/// double distX = abs(Mth.frac(hitLocation.x) - 0.5);
/// double distY = abs(Mth.frac(hitLocation.y) - 0.5);
/// double distZ = abs(Mth.frac(hitLocation.z) - 0.5);
/// Axis axis = hitDirection.getAxis();
/// double distance = axis == Y ? max(distX, distZ)
///                : axis == Z ? max(distX, distY)
///                :             max(distY, distZ);
/// return max(1, Mth.ceil(15.0 * Mth.clamp((0.5 - distance) / 0.5, 0.0, 1.0)));
/// ```
///
/// `Mth.frac` is `d - floor(d)`.
pub fn target_redstone_strength(face: mc_physics::Face, location: Vec3) -> i32 {
    let frac = |v: f64| v - v.floor();
    let dist_x = (frac(location.x) - 0.5).abs();
    let dist_y = (frac(location.y) - 0.5).abs();
    let dist_z = (frac(location.z) - 0.5).abs();
    // `hitDirection.getAxis()` (`Direction.Axis`) of the face the ray entered.
    let distance = match face {
        mc_physics::Face::Up | mc_physics::Face::Down => dist_x.max(dist_z),
        mc_physics::Face::North | mc_physics::Face::South => dist_x.max(dist_y),
        mc_physics::Face::East | mc_physics::Face::West => dist_y.max(dist_z),
    };
    let t = ((0.5 - distance) / 0.5).clamp(0.0, 1.0);
    // `Mth.ceil` (`Mth`) — Rust's `ceil` is the same for these values.
    (15.0 * t).ceil().max(1.0) as i32
}

/// `AbstractArrow.onHitBlock` (`AbstractArrow`): record the
/// hit block state, stick (`in_ground`, zero velocity), push IN_GROUND
/// (index 10) so clients stop their own flight sim, reset shake
/// (`in_ground_time = 0` → pickup allowed again after 7 ticks, mirroring
/// `shakeTime = 7`), clear crit + pierce, and play the hit sound.
pub(super) fn arrow_hit_block(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hit_pos: Option<Vec3>,
    hit_block: BlockPos,
    hit_face: Option<mc_physics::Face>,
    pre_vel: Vec3,
) {
    // `Projectile.onHit` BLOCK arm (`Projectile`).
    projectile_land(server, eid, None, Some(hit_block));
    // `super.onHitBlock` first (`AbstractArrow`) — the block's
    // `onProjectileHit` hook, with the arrow's own hit location
    // (`hit_pos` is the `BlockHitResult.getLocation()` the physics clip
    // produced; `TargetBlock.getRedstoneStrength` reads it).
    block_on_projectile_hit_with_location(server, eid, hit_block, hit_pos, hit_face, pre_vel);
    // `hitBlockEnchantmentEffects` (`AbstractArrow`): only a trident's
    // weapon carries `hit_block` effects (`ThrownTrident`).
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Trident { .. })
    ) {
        beichen_combat::tridents::trident_hit_block(server, eid, hit_block, hit_pos);
    }
    // `this.lastState = level.getBlockState(hitResult.getBlockPos())` (`AbstractArrow`).
    let hit_state = server
        .level(server.entity_level(eid))
        .world
        .block_state(hit_block);
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    {
        let e = match server.entity_of_mut(eid) {
            Some(e) => e,
            None => return,
        };
        // Physics already backed the position off the hit face and zeroed
        // the velocity (`step_arrow` mirrors `setPos` + the 0.05 offset).
        e.vel = Vec3::default();
        match &mut e.data {
            EntData::Arrow {
                in_ground,
                in_ground_time,
                crit,
                pierce,
                in_block_state,
                ..
            } => {
                *in_ground = true;
                *in_ground_time = 0;
                *crit = false;
                *pierce = 0;
                *in_block_state = Some(hit_state.0);
            }
            EntData::Trident {
                in_ground,
                in_ground_time,
                ..
            } => {
                *in_ground = true;
                *in_ground_time = 0;
            }
            _ => return,
        }
        e.push_meta(EntityDataItem::new(8, meta_flags8(e)));
        e.push_meta(EntityDataItem::new(9, EntityDataValue::Byte(0)));
        e.push_meta(EntityDataItem::new(10, EntityDataValue::Boolean(true)));
        e.meta_rev += 1;
    }
    if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&eid) {
        // `needsSync = true` (`stepMoveAndHit`): force the position +
        // motion + metadata sync this tick so the client stops its flight
        // sim at the stuck point instead of sinking into the block.
        tr.needs_sync = true;
    }
    // `playSound(getHitGroundSoundEvent(), 1.0F, 1.2F / (random.nextFloat() * 0.2F + 0.9F))`
    // (`AbstractArrow`): `getSoundSource()` is NEUTRAL (6), and the pitch roll
    // is the arrow's own `Entity.random` draw, taken even when no sound is sent.
    let pitch = server
        .entity_random(eid)
        .map(|rng| mc_rules::projectile::arrow_hit_ground_pitch(rng))
        .unwrap_or(1.0);
    if let Some(level) = server.tracked_entity_level(eid) {
        broadcast_sound(server, level, "minecraft:entity.arrow.hit", pos, SoundSource::Neutral, 1.0, pitch);
    }
}

/// FLAGS(8) byte for an arrow/trident store entry (bit 0 = crit).
pub(super) fn meta_flags8(e: &NonPlayerEntity) -> EntityDataValue {
    match &e.data {
        EntData::Arrow { crit, .. } => EntityDataValue::Byte(if *crit { 1 } else { 0 }),
        _ => EntityDataValue::Byte(0),
    }
}

/// `AbstractArrow.shouldFall` (`AbstractArrow`): a stuck arrow
/// falls out when its voxel no longer collides (`noCollision` of the arrow
/// bounding box inflated by 0.06) — e.g. the block was broken. Probe with
/// the full feet-based box, NOT a point box: a correctly-backed-off arrow
/// hovers with its box touching the face, and a point probe reads "free
/// air" and un-sticks it every tick.
pub(super) fn arrow_should_fall(server: &beichen_state::ServerState, eid: i32, pos: Vec3) -> bool {
    let level = server.entity_level(eid);
    let in_ground = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Arrow {
            in_ground: true,
            ..
        }) | Some(EntData::Trident {
            in_ground: true,
            ..
        })
    );
    if !in_ground {
        return false;
    }
    let feet_y = pos.y - 0.25;
    let probe = Aabb::new(
        pos.x - 0.25 - 0.06,
        feet_y - 0.06,
        pos.z - 0.25 - 0.06,
        pos.x + 0.25 + 0.06,
        feet_y + 0.5 + 0.06,
        pos.z + 0.25 + 0.06,
    );
    let getter = PhysicsWorld {
        world: &server.level(level).world,
    };
    !mc_physics::collide::box_collides(probe, &getter, &[], None)
}

/// `AbstractArrow.getPickupItem` (`AbstractArrow`): the stack the arrow was loaded with (opaque components
/// included), else the plain arrow a freshly fired one hands back.
pub(super) fn arrow_pickup_stack(server: &beichen_state::ServerState, eid: i32) -> Option<ItemStack> {
    if let Some(EntData::Arrow { pickup_item, spectral, potion, potion_scale, .. }) =
        server.entity_of(eid).map(|e| &e.data)
    {
        if let Some(stack) = pickup_item {
            return Some((**stack).clone());
        }
        if *spectral {
            return mc_data::item::Item::from_name("minecraft:spectral_arrow")
                .map(|item| ItemStack { item, count: 1, patch: Default::default() });
        }
        if let Some(pc) = potion {
            return mc_data::item::Item::from_name("minecraft:tipped_arrow").map(|item| {
                let mut patch = mc_protocol::item::DataComponentPatch::default();
                let _ = patch.set_named(
                    "potion_contents",
                    mc_protocol::item::DataComponent::PotionContents((**pc).clone()),
                );
                if (*potion_scale - 0.125).abs() > f32::EPSILON {
                    let _ = patch.set_named(
                        "potion_duration_scale",
                        mc_protocol::item::DataComponent::Float(*potion_scale),
                    );
                }
                ItemStack { item, count: 1, patch }
            });
        }
    }
    mc_data::item::Item::from_name("minecraft:arrow").map(|item| ItemStack { item, count: 1, patch: Default::default() })
}

/// `PlayerPickupArrowEvent` for one candidate picker (`AbstractArrow.tryPickup`): true unless a guest
/// cancels it. Only dispatched while a guest listens.
pub(super) fn arrow_pickup_allowed(server: &mut beichen_state::ServerState, player: i32, arrow: i32) -> bool {
    if !server.listens(beichen_state::hooks::EventKind::PlayerPickupArrow) {
        return true;
    }
    let mut g = server.take_game_slot();
    let allow = g.as_mut().map(|g| g.on_pickup_arrow(server.as_host_ops_mut(), player, arrow)).unwrap_or(true);
    let _ = server.swap_game_slot(g);
    allow
}

/// Stuck-arrow player pickup (`AbstractArrow.playerTouch` + `tryPickup`): when
/// in ground (and `shakeTime <= 0`, tracked here as `in_ground_time >= 7`), ALLOWED (1) gives
/// the pickup item to the player (`player.take` → `take_item_entity` + discard), while
/// CREATIVE_ONLY (2) only plays the take packet for creative pickers
/// (`player.hasInfiniteMaterials`). A trident gives back its carried stack, and only its owner
/// (or anyone, for an ownerless trident) can touch it (`ThrownTrident.playerTouch`,
/// `ThrownTrident`). A returning trident (`noPhysics`) also goes to its owner
/// whatever its pickup mode (`ThrownTrident.tryPickup`). `Player.aiStep`
/// (`Player`) queries the inflated box in the player's own level.
pub fn arrow_try_pickup(server: &mut beichen_state::ServerState, eid: i32, is_trident: bool) {
    let (stuck, pickup, shake_done, owner, returning) = match server.entity_of(eid).map(|e| &e.data)
    {
        Some(EntData::Arrow {
            in_ground,
            pickup,
            in_ground_time,
            ..
        }) => (*in_ground, *pickup, *in_ground_time >= 7, None, false),
        Some(EntData::Trident {
            in_ground,
            pickup,
            owner,
            no_physics,
            ..
        }) => (
            *in_ground || *no_physics,
            *pickup,
            true,
            *owner,
            *no_physics,
        ),
        _ => return,
    };
    if !stuck || !shake_done {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    let (level, pos) = (e.level, e.pos);
    // Arrow rest `pos` is the physics CENTER (vanilla `position` is the bbox
    // bottom = feet); probe the feet box, not the center-shifted one, so the
    // scan matches what the client renders on the block face.
    let feet = Vec3::new(pos.x, pos.y - 0.25, pos.z);
    let aabb = Aabb::new(
        feet.x - 0.25,
        feet.y,
        feet.z - 0.25,
        feet.x + 0.25,
        feet.y + 0.5,
        feet.z + 0.25,
    );
    let mut candidates: Vec<i32> = Vec::new();
    for (pid, p) in server.players().players.iter() {
        if p.level != level || p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.dead || !p.has_client_loaded() {
            continue;
        }
        if is_trident && owner.is_some_and(|o| o != *pid) {
            continue;
        }
        if aabb.intersects(&player_touch_box(server, p)) {
            candidates.push(*pid);
        }
    }
    // `PlayerPickupArrowEvent` per candidate, in player order: a cancel leaves the arrow to the next one.
    let picker = candidates.into_iter().find(|&pid| arrow_pickup_allowed(server, pid, eid));
    let Some(pid) = picker else { return };
    let picker_creative = server
        .players().players
        .get(&pid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false);
    // `AbstractArrow.tryPickup`: ALLOWED adds the item, CREATIVE_ONLY is a take for
    // a creative picker and adds nothing.
    let (mode_add, mode_take) = match pickup {
        1 => (true, false),
        2 => (false, picker_creative),
        _ => (false, false),
    };
    let returned = is_trident && returning && owner == Some(pid);
    if !(mode_add || mode_take || returned) {
        return;
    }
    let add = mode_add || (returned && !mode_take);
    let collected = if add {
        let stack = if is_trident {
            beichen_combat::tridents::trident_stack(server, eid)
        } else {
            arrow_pickup_stack(server, eid)
        };
        let Some(stack) = stack else { return };
        let taken = {
            let Some(p) = server.players_mut().players.get_mut(&pid) else {
                return;
            };
            p.inventory.give(stack)
        };
        if taken {
            crate::inventory::broadcast_current_menu(server, pid);
        }
        taken
    } else {
        // `CREATIVE_ONLY` picked by a creative player: take packet +
        // discard, no inventory change (`player.take` path with
        // `hasInfiniteMaterials`, no item added).
        true
    };
    if collected {
        // `player.take(entity, 1)` → `take_item_entity` to trackers, then `discard` (`Player` take path;
        // the removal packet follows from `e.removed`). Hidden collectors are filtered per viewer.
        send_take_item_entity_to_trackers(server, eid, pid, 1);
        // The pickup sound is the client's (`handleTakeItemEntity`), not a
        // server packet (`ItemEntity.playerTouch`: no `playSound`).
        if let Some(e) = server.entity_of_mut(eid) {
            e.removed = true;
        }
    }
}

