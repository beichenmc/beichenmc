//! All 11 `EnderDragonPhase` instances — `phases/* Java` (26.1.2).
//!
//! Each phase's `doServerTick` body is ported 1:1; the `doClientTick`
//! particle/sound halves are client rendering and have no server port.
//! Vanilla keeps one lazily-created `DragonPhaseInstance` per phase id; the
//! port keeps the (identical) per-phase fields in one
//! `beichen_player::entity::dragon::DragonPhaseState` slot per dragon — every phase's
//! `begin()` clears the fields it uses before they run.
//!
//! `dragon.horizontalCollision`/`verticalCollision` are always false here:
//! `noPhysics` (`EnderDragon`) makes `Entity.move` clear both flags
//! (`Entity`), so the collision terms of the retarget
//! conditions are inert in vanilla too.
//!
//! `getY(0.5)` reads in the vanilla phase code are partial-tick
//! interpolations; the port approximates them with the current position
//! (parts keep no `yOld` — only the server-visible state is ported).

use mc_ai::mth::wrap_degrees;
use mc_data::math::{BlockPos, Vec3};
use mc_world::heightmap::HeightmapKind;

use beichen_state::level::LevelId;

use super::{
    alive_crystals_of, dragon_feet, egg_height, head_center, level_of, nearest_player, path_done,
    path_has, set_phase, view_vector, with_data,
};

/// `EnderDragonPhase` registry ids (`EnderDragonPhase`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    HoldingPattern,
    StrafePlayer,
    LandingApproach,
    Landing,
    Takeoff,
    SittingFlaming,
    SittingScanning,
    SittingAttacking,
    ChargingPlayer,
    Dying,
    Hovering,
}

impl Phase {
    /// `EnderDragonPhase.getById` — out-of-range falls back to
    /// HOLDING_PATTERN (`EnderDragonPhase`).
    pub fn from_id(id: u8) -> Phase {
        match id {
            1 => Phase::StrafePlayer,
            2 => Phase::LandingApproach,
            3 => Phase::Landing,
            4 => Phase::Takeoff,
            5 => Phase::SittingFlaming,
            6 => Phase::SittingScanning,
            7 => Phase::SittingAttacking,
            8 => Phase::ChargingPlayer,
            9 => Phase::Dying,
            10 => Phase::Hovering,
            _ => Phase::HoldingPattern,
        }
    }

    #[inline]
    pub fn id(self) -> u8 {
        self as u8
    }

    /// `DragonPhaseInstance.isSitting` — the sitting subclasses
    /// (`AbstractDragonSittingPhase`) plus `DragonHoverPhase`
    /// (`DragonHoverPhase`).
    #[inline]
    pub fn is_sitting(self) -> bool {
        matches!(
            self,
            Phase::SittingFlaming
                | Phase::SittingScanning
                | Phase::SittingAttacking
                | Phase::Hovering
        )
    }

    /// `AbstractDragonPhaseInstance.getFlySpeed` + the overrides.
    #[inline]
    pub fn fly_speed(self) -> f32 {
        match self {
            Phase::Landing => 1.5,
            Phase::Hovering => 1.0,
            Phase::ChargingPlayer | Phase::Dying => 3.0,
            _ => 0.6,
        }
    }

    /// `AbstractDragonPhaseInstance.getTurnSpeed` +
    /// `DragonLandingPhase.getTurnSpeed`.
    #[inline]
    pub fn turn_speed(self, horizontal_speed: f32) -> f32 {
        let rot_speed = horizontal_speed + 1.0;
        let dist = rot_speed.min(40.0);
        match self {
            Phase::Landing => dist / rot_speed,
            _ => 0.7 / dist / rot_speed,
        }
    }
}

/// `DragonPhaseInstance.begin()` — run by `EnderDragonPhaseManager.setPhase`
/// on every phase switch.
pub fn begin(phase: Phase, d: &mut beichen_player::entity::dragon::DragonData) {
    let st = &mut d.phase_state;
    match phase {
        Phase::HoldingPattern | Phase::LandingApproach => {
            st.path.clear();
            st.path_pos = 0;
            st.target = None;
        }
        Phase::StrafePlayer => {
            st.fireball_charge = 0;
            st.target = None;
            st.path.clear();
            st.path_pos = 0;
            st.attack_target = None;
        }
        Phase::Landing => st.target = None,
        Phase::Takeoff => {
            st.first_tick = true;
            st.path.clear();
            st.path_pos = 0;
            st.target = None;
        }
        Phase::SittingFlaming => {
            st.target = None;
            st.flame_ticks = 0;
            st.flame_count += 1;
        }
        Phase::SittingScanning => {
            st.target = None;
            st.scanning_time = 0;
        }
        Phase::SittingAttacking => {
            st.target = None;
            st.attacking_ticks = 0;
        }
        Phase::ChargingPlayer => {
            st.target = None;
            st.time_since_charge = 0;
        }
        Phase::Dying => {
            st.target = None;
            st.death_time = 0;
        }
        Phase::Hovering => st.target = None,
    }
}

/// `DragonPhaseInstance.end()` — only `DragonSittingFlamingPhase.end`
///  does anything: discard the breath cloud. Returns the cloud
/// eid so the caller (which owns `Server`) can remove it.
pub fn end(phase: Phase, d: &mut beichen_player::entity::dragon::DragonData) -> Option<i32> {
    match phase {
        Phase::SittingFlaming => d.phase_state.flame_eid.take(),
        _ => None,
    }
}

/// `DragonPhaseInstance.doServerTick(level)` dispatch.
pub fn server_tick(server: &mut beichen_state::ServerState, eid: i32, phase: Phase) {
    if server.entity_of(eid).is_none() {
        return;
    }
    match phase {
        Phase::HoldingPattern => holding_pattern(server, eid),
        Phase::StrafePlayer => strafe_player_tick(server, eid),
        Phase::LandingApproach => landing_approach(server, eid),
        Phase::Landing => landing(server, eid),
        Phase::Takeoff => takeoff(server, eid),
        Phase::SittingFlaming => sitting_flaming(server, eid),
        Phase::SittingScanning => sitting_scanning(server, eid),
        Phase::SittingAttacking => sitting_attacking(server, eid),
        Phase::ChargingPlayer => charging_player(server, eid),
        Phase::Dying => dying(server, eid),
        Phase::Hovering => hovering(server, eid),
    }
}

// ---------------------------------------------------------------------------
// shared path navigation (`*Phase.navigateToNextPathNode`)
// ---------------------------------------------------------------------------

/// The common `navigateToNextPathNode` body: read the next node, advance,
/// then `y = node.y + rand * 20` (the `do/while (y < node.y)` loop is a
/// no-op — `nextFloat() * 20 >= 0`) (`DragonHoldingPatternPhase`
/// and its four copies).
fn navigate_to_next_path_node(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(node) = with_data(server, eid, |d| {
        let st = &mut d.phase_state;
        if st.path_pos >= st.path.len() {
            return None;
        }
        let n = st.path[st.path_pos];
        st.path_pos += 1;
        Some(n)
    })
    .flatten()
    else {
        return;
    };
    // The path-node y jitter is `this.random` — the dragon's own
    // `Entity.random` stream.
    let y = node[1] as f64
        + server
            .entity_random(eid)
            .map(|rng| rng.next_f32() as f64 * 20.0)
            .unwrap_or(0.0);
    with_data(server, eid, |d| {
        d.phase_state.target = Some(Vec3::new(node[0] as f64, y, node[2] as f64));
    });
}

/// Store a freshly built path with `Path.advance()` applied — every caller
/// advances once right after `findPath` (`currentPath.advance()`), which
/// skips the `from` node.
fn store_path_advanced(server: &mut beichen_state::ServerState, eid: i32, path: Option<Vec<[i32; 3]>>) {
    with_data(server, eid, |d| {
        let st = &mut d.phase_state;
        match path {
            Some(p) => {
                st.path = p;
                st.path_pos = 1;
            }
            None => {
                st.path.clear();
                st.path_pos = 0;
            }
        }
    });
}

/// `dragon.getDragonFight() != null` — the `aliveCrystals() >= 0` half of the
/// condition is always true (`DragonHoldingPatternPhase`).
fn has_fight(server: &beichen_state::ServerState, eid: i32) -> bool {
    server
        .entity_of(eid)
        .map(|e| matches!(&e.data, beichen_player::entity::store::EntData::Dragon(d) if d.fight))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// HOLDING_PATTERN (`DragonHoldingPatternPhase`)
// ---------------------------------------------------------------------------

fn holding_pattern(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let dist = with_data(server, eid, |d| d.phase_state.target)
        .flatten()
        .map(|t| dist_sq(t, feet))
        .unwrap_or(0.0);
    if dist < 100.0 || dist > 22500.0 {
        holding_find_new_target(server, eid, level);
    }
}

/// `DragonHoldingPatternPhase.findNewTarget`.
fn holding_find_new_target(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    if path_done(server, eid) {
        let Some(egg) = egg_height(server, level, HeightmapKind::MotionBlockingNoLeaves) else {
            return;
        };
        let crystals = alive_crystals_of(server, eid);
        // `HoldingPatternPhase.findNewTarget`'s rolls are `this.dragon.getRandom()`
        // — the dragon's own `Entity.random` stream.
        let roll = server.entity_random(eid).map(|rng| rng.next_int(crystals + 3)).unwrap_or(1);
        if roll == 0 {
            set_phase(server, eid, Phase::LandingApproach);
            return;
        }
        // `getNearestPlayer(NEW_TARGET_TARGETING, dragon, egg.x, egg.y,
        // egg.z)` — the anchor only orders distances; the conditions are
        // combat + `ignoreLineOfSight` with no range, so every player the
        // dragon `canAttack` (`canBeSeenAsEnemy`: alive, not creative or
        // spectator) qualifies (`TargetingConditions`).
        let egg_anchor = Vec3::new(egg.x as f64, egg.y as f64, egg.z as f64);
        let nearest = nearest_player(server, level, egg_anchor, None, None, false);
        let dist_sqr = match nearest {
            Some(pid) => server
                .players().players
                .get(&pid)
                .map(|p| {
                    dist_sq(
                        Vec3::new(egg.x as f64 + 0.5, egg.y as f64 + 0.5, egg.z as f64 + 0.5),
                        p.pos,
                    ) / 512.0
                })
                .unwrap_or(64.0),
            None => 64.0,
        };
        if let Some(pid) = nearest {
            // Same `this.dragon.getRandom()` stream as above; the second roll
            // only fires when the first misses (vanilla `||` short-circuit).
            let hit = server
                .entity_random(eid)
                .map(|rng| {
                    if rng.next_int(dist_sqr as i32 + 2) == 0 {
                        true
                    } else {
                        rng.next_int(crystals + 2) == 0
                    }
                })
                .unwrap_or(false);
            if hit {
                strafe_target(server, eid, pid);
                return;
            }
        }
    }

    if !path_has(server, eid) || path_done(server, eid) {
        let current = super::flight::find_closest_node(server, eid);
        let mut target = current;
        let clockwise = with_data(server, eid, |d| d.phase_state.clockwise).unwrap_or(false);
        // `this.dragon.getRandom().nextInt(8)` — the dragon's own
        // `Entity.random` stream.
        let flip = server.entity_random(eid).map(|rng| rng.next_int(8)).unwrap_or(1);
        let clockwise = if flip == 0 {
            let c = !clockwise;
            target += 6;
            with_data(server, eid, |d| d.phase_state.clockwise = c);
            c
        } else {
            clockwise
        };
        if clockwise {
            target += 1;
        } else {
            target -= 1;
        }
        if has_fight(server, eid) && alive_crystals_of(server, eid) > 0 {
            target %= 12;
            if target < 0 {
                target += 12;
            }
        } else {
            target -= 12;
            target &= 7;
            target += 12;
        }
        let path = super::flight::find_path(server, eid, current, target, None);
        store_path_advanced(server, eid, path);
    }

    navigate_to_next_path_node(server, eid);
}

/// `DragonHoldingPatternPhase.strafePlayer`.
pub fn strafe_target(server: &mut beichen_state::ServerState, eid: i32, player: i32) {
    set_phase(server, eid, Phase::StrafePlayer);
    strafe_set_target(server, eid, player);
}

// ---------------------------------------------------------------------------
// STRAFE_PLAYER (`DragonStrafePlayerPhase`)
// ---------------------------------------------------------------------------

/// `DragonStrafePlayerPhase.setTarget`.
fn strafe_set_target(server: &mut beichen_state::ServerState, eid: i32, player: i32) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let Some((p_pos, bx, bz)) = server.players().players.get(&player).map(|p| {
        (
            p.pos,
            p.pos.x.floor() as i32,
            p.pos.z.floor() as i32,
        )
    }) else {
        return;
    };
    with_data(server, eid, |d| d.phase_state.attack_target = Some(player));
    let current = super::flight::find_closest_node(server, eid);
    let target_node = super::flight::find_closest_node_at(server, eid, level, p_pos.x, p_pos.y, p_pos.z);
    let xd = bx as f64 - feet.x;
    let zd = bz as f64 - feet.z;
    let sd = (xd * xd + zd * zd).sqrt();
    let ho = (0.4 + sd / 80.0 - 1.0).min(10.0);
    let final_y = (p_pos.y + ho).floor() as i32;
    let final_node = [bx, final_y, bz];
    let path = super::flight::find_path(server, eid, current, target_node, Some(final_node));
    let had_path = path.is_some();
    store_path_advanced(server, eid, path);
    if had_path {
        navigate_to_next_path_node(server, eid);
    }
}

fn strafe_player_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let target = with_data(server, eid, |d| d.phase_state.attack_target).flatten();
    let Some(player) = target else {
        // `LOGGER.warn("Skipping player strafe phase because no player was
        // found")` + HOLDING_PATTERN.
        set_phase(server, eid, Phase::HoldingPattern);
        return;
    };
    let Some((p_pos, p_eye)) = server
        .players()
        .players
        .get(&player)
        .map(|p| (p.pos, beichen_player::pose_eye_height(p.pose)))
    else {
        // The credited target left the server — the port's stand-in for a
        // dead target reference.
        set_phase(server, eid, Phase::HoldingPattern);
        return;
    };
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);

    if path_done(server, eid) {
        let x_target = p_pos.x;
        let z_target = p_pos.z;
        let xd = x_target - feet.x;
        let zd = z_target - feet.z;
        let dist = (xd * xd + zd * zd).sqrt();
        let height_offset = (0.4 + dist / 80.0 - 1.0).min(10.0);
        with_data(server, eid, |d| {
            d.phase_state.target = Some(Vec3::new(x_target, p_pos.y + height_offset, z_target));
        });
    }

    let dist_to_target = with_data(server, eid, |d| d.phase_state.target)
        .flatten()
        .map(|t| dist_sq(t, feet))
        .unwrap_or(0.0);
    if dist_to_target < 100.0 || dist_to_target > 22500.0 {
        strafe_find_new_target(server, eid);
    }

    if dist_sq(p_pos, feet) < 4096.0 {
        if super::has_line_of_sight_between(server, level, feet, p_pos, Some(p_eye)) {
            let charge = with_data(server, eid, |d| {
                d.phase_state.fireball_charge += 1;
                d.phase_state.fireball_charge
            })
            .unwrap_or(0);
            let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
            let aim = normalize(Vec3::new(p_pos.x - feet.x, 0.0, p_pos.z - feet.z));
            let rot = y_rot * 0.017_453_292_f32;
            let dir = normalize(Vec3::new(f64::from(super::mth_sin(rot)), 0.0, -f64::from(super::mth_cos(rot))));
            let dot = dir.x * aim.x + dir.y * aim.y + dir.z * aim.z;
            let angle_degs = (dot.acos() * 57.2957763671875) as f32 + 0.5;
            if charge >= 5 && angle_degs >= 0.0 && angle_degs < 10.0 {
                strafe_fire(server, eid, player, p_pos);
            }
        } else if with_data(server, eid, |d| d.phase_state.fireball_charge > 0).unwrap_or(false) {
            with_data(server, eid, |d| d.phase_state.fireball_charge -= 1);
        }
    } else if with_data(server, eid, |d| d.phase_state.fireball_charge > 0).unwrap_or(false) {
        with_data(server, eid, |d| d.phase_state.fireball_charge -= 1);
    }
}

/// `DragonStrafePlayerPhase.doServerTick`'s fireball branch.
fn strafe_fire(server: &mut beichen_state::ServerState, eid: i32, _player: i32, p_pos: Vec3) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let Some(head) = head_center(server, eid) else { return };
    let x_rot = server.entity_of(eid).map(|e| e.x_rot).unwrap_or(0.0);
    let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
    let view = view_vector(x_rot, y_rot);
    let starting = Vec3::new(head.x - view.x, head.y, head.z - view.z);
    let dir = normalize(Vec3::new(
        p_pos.x - starting.x,
        p_pos.y - starting.y,
        p_pos.z - starting.z,
    ));
    let silent = server.entity_of(eid).map(|e| e.silent).unwrap_or(false);
    if !silent {
        let bp = BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        server.broadcast_level_event_at(level, 1017, bp, 0);
    }
    // `new DragonFireball(level, dragon, direction.normalize())` then
    // `snapTo(startingX, startingY, startingZ, 0, 0)`: position = the head
    // shot point, velocity = `direction.normalize() * accelerationPower`
    // (0.1) (`AbstractHurtingProjectile`).
    crate::entities::spawn_entity(
        server,
        level,
        beichen_player::entity::store::EntData::DragonFireball {
            owner: Some(eid),
            life: 0,
        },
        Vec3::new(starting.x, starting.y + 0.5, starting.z),
        Vec3::new(dir.x * 0.1, dir.y * 0.1, dir.z * 0.1),
        0.0,
        0.0,
        Some(eid),
    );
    // `fireballCharge = 0; while (!currentPath.isDone()) advance();
    // setPhase(HOLDING_PATTERN)`.
    with_data(server, eid, |d| {
        d.phase_state.fireball_charge = 0;
        d.phase_state.path_pos = d.phase_state.path.len();
    });
    set_phase(server, eid, Phase::HoldingPattern);
}

/// `DragonStrafePlayerPhase.findNewTarget`.
fn strafe_find_new_target(server: &mut beichen_state::ServerState, eid: i32) {
    if !path_has(server, eid) || path_done(server, eid) {
        let current = super::flight::find_closest_node(server, eid);
        let mut target = current;
        let clockwise = with_data(server, eid, |d| d.phase_state.clockwise).unwrap_or(false);
        // `this.dragon.getRandom().nextInt(8)` — the dragon's own
        // `Entity.random` stream.
        let flip = server.entity_random(eid).map(|rng| rng.next_int(8)).unwrap_or(1);
        let clockwise = if flip == 0 {
            let c = !clockwise;
            target += 6;
            with_data(server, eid, |d| d.phase_state.clockwise = c);
            c
        } else {
            clockwise
        };
        if clockwise {
            target += 1;
        } else {
            target -= 1;
        }
        // `dragonFight != null && aliveCrystals() > 0`.
        if has_fight(server, eid) && alive_crystals_of(server, eid) > 0 {
            target %= 12;
            if target < 0 {
                target += 12;
            }
        } else {
            target -= 12;
            target &= 7;
            target += 12;
        }
        let path = super::flight::find_path(server, eid, current, target, None);
        store_path_advanced(server, eid, path);
    }
    navigate_to_next_path_node(server, eid);
}

// ---------------------------------------------------------------------------
// LANDING_APPROACH (`DragonLandingApproachPhase`)
// ---------------------------------------------------------------------------

fn landing_approach(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let dist = with_data(server, eid, |d| d.phase_state.target)
        .flatten()
        .map(|t| dist_sq(t, feet))
        .unwrap_or(0.0);
    if dist < 100.0 || dist > 22500.0 {
        landing_approach_find_new_target(server, eid, level);
    }
}

fn landing_approach_find_new_target(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    if !path_has(server, eid) || path_done(server, eid) {
        let Some(egg) = egg_height(server, level, HeightmapKind::MotionBlockingNoLeaves) else {
            return;
        };
        let current = super::flight::find_closest_node(server, eid);
        let egg_anchor = Vec3::new(egg.x as f64, egg.y as f64, egg.z as f64);
        let nearest = nearest_player(server, level, egg_anchor, None, None, false);
        let target = match nearest.and_then(|pid| server.players().players.get(&pid).map(|p| p.pos)) {
            Some(p_pos) => {
                let aim = normalize(Vec3::new(p_pos.x, 0.0, p_pos.z));
                super::flight::find_closest_node_at(
                    server,
                    eid,
                    level,
                    -aim.x * 40.0,
                    105.0,
                    -aim.z * 40.0,
                )
            }
            None => {
                super::flight::find_closest_node_at(server, eid, level, 40.0, egg.y as f64, 0.0)
            }
        };
        let final_node = [egg.x, egg.y, egg.z];
        let path = super::flight::find_path(server, eid, current, target, Some(final_node));
        store_path_advanced(server, eid, path);
    }
    navigate_to_next_path_node(server, eid);
    if path_done(server, eid) {
        set_phase(server, eid, Phase::Landing);
    }
}

// ---------------------------------------------------------------------------
// LANDING (`DragonLandingPhase`)
// ---------------------------------------------------------------------------

fn landing(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let target = with_data(server, eid, |d| d.phase_state.target).flatten();
    let target = match target {
        Some(t) => t,
        None => {
            let Some(egg) = egg_height(server, level, HeightmapKind::MotionBlockingNoLeaves) else {
                return;
            };
            let t = Vec3::new(egg.x as f64 + 0.5, egg.y as f64, egg.z as f64 + 0.5);
            with_data(server, eid, |d| d.phase_state.target = Some(t));
            t
        }
    };
    if dist_sq(target, feet) < 1.0 {
        // `getPhase(SITTING_FLAMING).resetFlameCount()` then
        // `setPhase(SITTING_SCANNING)` (`DragonLandingPhase`).
        with_data(server, eid, |d| d.phase_state.flame_count = 0);
        set_phase(server, eid, Phase::SittingScanning);
    }
}

// ---------------------------------------------------------------------------
// TAKEOFF (`DragonTakeoffPhase`)
// ---------------------------------------------------------------------------

fn takeoff(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let first_tick = with_data(server, eid, |d| d.phase_state.first_tick).unwrap_or(true);
    let has_path = path_has(server, eid);
    if !first_tick && has_path {
        if let Some(egg) = egg_height(server, level, HeightmapKind::MotionBlockingNoLeaves) {
            let center = Vec3::new(egg.x as f64 + 0.5, egg.y as f64 + 0.5, egg.z as f64 + 0.5);
            // `!egg.closerToCenterThan(dragon.position(), 10.0)` —
            // `closerToCenterThan` compares the block *center*.
            if dist_sq(center, feet).sqrt() > 10.0 {
                set_phase(server, eid, Phase::HoldingPattern);
            }
        }
    } else {
        with_data(server, eid, |d| d.phase_state.first_tick = false);
        takeoff_find_new_target(server, eid, level);
    }
}

fn takeoff_find_new_target(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let current = super::flight::find_closest_node(server, eid);
    let x_rot = server.entity_of(eid).map(|e| e.x_rot).unwrap_or(0.0);
    let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
    let look = view_vector(x_rot, y_rot);
    let mut target = super::flight::find_closest_node_at(
        server,
        eid,
        level,
        -look.x * 40.0,
        105.0,
        -look.z * 40.0,
    );
    if has_fight(server, eid) && alive_crystals_of(server, eid) > 0 {
        target %= 12;
        if target < 0 {
            target += 12;
        }
    } else {
        target -= 12;
        target &= 7;
        target += 12;
    }
    let path = super::flight::find_path(server, eid, current, target, None);
    store_path_advanced(server, eid, path);
    // `DragonTakeoffPhase.navigateToNextPathNode`: advance once,
    // then — when the path is not done — read the node and advance again.
    let node = with_data(server, eid, |d| {
        let st = &mut d.phase_state;
        st.path_pos += 1;
        if st.path_pos >= st.path.len() {
            return None;
        }
        let n = st.path[st.path_pos];
        st.path_pos += 1;
        Some(n)
    })
    .flatten();
    if let Some(n) = node {
        // `this.random` y jitter — the dragon's own `Entity.random` stream.
        let y = n[1] as f64
            + server
                .entity_random(eid)
                .map(|rng| rng.next_f32() as f64 * 20.0)
                .unwrap_or(0.0);
        with_data(server, eid, |d| {
            d.phase_state.target = Some(Vec3::new(n[0] as f64, y, n[2] as f64));
        });
    }
}

// ---------------------------------------------------------------------------
// SITTING_FLAMING (`DragonSittingFlamingPhase`)
// ---------------------------------------------------------------------------

fn sitting_flaming(server: &mut beichen_state::ServerState, eid: i32) {
    let ticks = with_data(server, eid, |d| {
        d.phase_state.flame_ticks += 1;
        d.phase_state.flame_ticks
    })
    .unwrap_or(0);
    if ticks >= 200 {
        let count = with_data(server, eid, |d| d.phase_state.flame_count).unwrap_or(0);
        if count >= 4 {
            set_phase(server, eid, Phase::Takeoff);
        } else {
            set_phase(server, eid, Phase::SittingScanning);
        }
        return;
    }
    if ticks != 10 {
        return;
    }
    // `flameTicks == 10` → spawn the breath cloud.
    let Some(head) = head_center(server, eid) else { return };
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let look = normalize(Vec3::new(head.x - feet.x, 0.0, head.z - feet.z));
    let x = head.x + look.x * 5.0 / 2.0;
    let z = head.z + look.z * 5.0 / 2.0;
    let initial_y = head.y;
    let mut y = initial_y;
    let mut pos = BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
    loop {
        let air = server.level(level).world.block_state(pos).is_air();
        if !air {
            break;
        }
        y -= 1.0;
        if y < 0.0 {
            y = initial_y;
            break;
        }
        pos = BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
    }
    let y_final = y.floor() + 1.0;
    // `new AreaEffectCloud(level, x, y, z)` + `setOwner(this.dragon)`,
    // radius 5, duration 200, instant damage, custom dragon-breath particle,
    // potion duration scale 0.25 (`DragonSittingFlamingPhase`).
    // The scale is inert for an instantaneous effect (its damage ignores the
    // instance duration), so the shared cloud spawner is used as-is.
    let effects = match mc_rules::effects::MobEffect::from_name("instant_damage") {
        Some(e) => vec![mc_rules::effects::MobEffectInstance::new(e, 1)],
        None => Vec::new(),
    };
    let cloud = crate::entities::spawn_area_effect_cloud(
        server,
        level,
        Vec3::new(x, y_final + 0.25, z),
        effects,
        5.0,
        200,
        Some(eid),
    );
    with_data(server, eid, |d| d.phase_state.flame_eid = Some(cloud));
}

// ---------------------------------------------------------------------------
// SITTING_SCANNING (`DragonSittingScanningPhase`)
// ---------------------------------------------------------------------------

fn sitting_scanning(server: &mut beichen_state::ServerState, eid: i32) {
    let scanning_time = with_data(server, eid, |d| {
        d.phase_state.scanning_time += 1;
        d.phase_state.scanning_time
    })
    .unwrap_or(0);
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    // `scanTargeting` = combat + range 20 + `|target.y - dragon.y| <= 10`
    // (`DragonSittingScanningPhase`), line of sight included.
    let scan = nearest_player(server, level, feet, Some(20.0), Some(10.0), true);
    if let Some(pid) = scan {
        if scanning_time > 25 {
            set_phase(server, eid, Phase::SittingAttacking);
        } else {
            let Some(p_pos) = server.players().players.get(&pid).map(|p| p.pos) else {
                return;
            };
            let Some(head) = head_center(server, eid) else { return };
            let y_rot = server.entity_of(eid).map(|e| e.y_rot).unwrap_or(0.0);
            let aim = normalize(Vec3::new(p_pos.x - feet.x, 0.0, p_pos.z - feet.z));
            let rot = y_rot * 0.017_453_292_f32;
            let dir = normalize(Vec3::new(f64::from(super::mth_sin(rot)), 0.0, -f64::from(super::mth_cos(rot))));
            let dot = (dir.x * aim.x + dir.y * aim.y + dir.z * aim.z).clamp(-1.0, 1.0);
            let angle = (dot.acos() * 57.2957763671875) as f32 + 0.5;
            if angle < 0.0 || angle > 10.0 {
                let x_dist = p_pos.x - head.x;
                let z_dist = p_pos.z - head.z;
                let mut dist = (x_dist * x_dist + z_dist * z_dist).sqrt() as f32 + 1.0;
                let rot_speed = dist;
                if dist > 40.0 {
                    dist = 40.0;
                }
                let raw = 180.0
                    - mc_ai::mth::atan2(x_dist, z_dist) * 57.2957763671875
                    - y_rot as f64;
                let y_rot_delta =
                    wrap_degrees(raw as f32).clamp(-100.0, 100.0);
                let y_rot_a = with_data(server, eid, |d| {
                    d.y_rot_a *= 0.8;
                    d.y_rot_a += y_rot_delta * (0.7 / dist / rot_speed);
                    d.y_rot_a
                })
                .unwrap_or(0.0);
                if let Some(e) = server.entity_of_mut(eid) {
                    e.y_rot = wrap_degrees(e.y_rot + y_rot_a);
                }
            }
        }
    } else if scanning_time >= 100 {
        // `getNearestPlayer(CHARGE_TARGETING, …)` (range 150, line of sight)
        // then TAKEOFF — and CHARGING_PLAYER with the target when found
        // .
        let charge = nearest_player(server, level, feet, Some(150.0), None, true);
        set_phase(server, eid, Phase::Takeoff);
        if let Some(pid) = charge {
            if let Some(p_pos) = server.players().players.get(&pid).map(|p| p.pos) {
                set_phase(server, eid, Phase::ChargingPlayer);
                with_data(server, eid, |d| d.phase_state.target = Some(p_pos));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SITTING_ATTACKING (`DragonSittingAttackingPhase`)
// ---------------------------------------------------------------------------

fn sitting_attacking(server: &mut beichen_state::ServerState, eid: i32) {
    // `if (this.attackingTicks++ >= 40)` — post-increment compares the
    // pre-increment value (`DragonSittingAttackingPhase`).
    let previous = with_data(server, eid, |d| {
        let prev = d.phase_state.attacking_ticks;
        d.phase_state.attacking_ticks = prev + 1;
        prev
    })
    .unwrap_or(0);
    if previous >= 40 {
        set_phase(server, eid, Phase::SittingFlaming);
    }
}

// ---------------------------------------------------------------------------
// CHARGING_PLAYER (`DragonChargePlayerPhase`)
// ---------------------------------------------------------------------------

fn charging_player(server: &mut beichen_state::ServerState, eid: i32) {
    let target = with_data(server, eid, |d| d.phase_state.target).flatten();
    let Some(target) = target else {
        // `LOGGER.warn("Aborting charge player as no target was set.")`.
        set_phase(server, eid, Phase::HoldingPattern);
        return;
    };
    let time_since = with_data(server, eid, |d| d.phase_state.time_since_charge).unwrap_or(0);
    if time_since > 0 {
        // `this.timeSinceCharge++ >= 10` on the pre-increment value — the
        // increment only runs when the counter is already positive.
        if time_since >= 10 {
            set_phase(server, eid, Phase::HoldingPattern);
            return;
        }
        with_data(server, eid, |d| d.phase_state.time_since_charge += 1);
    }
    let Some(feet) = dragon_feet(server, eid) else { return };
    let dist = dist_sq(target, feet);
    if dist < 100.0 || dist > 22500.0 {
        with_data(server, eid, |d| d.phase_state.time_since_charge += 1);
    }
}

// ---------------------------------------------------------------------------
// DYING (`DragonDeathPhase`)
// ---------------------------------------------------------------------------

fn dying(server: &mut beichen_state::ServerState, eid: i32) {
    with_data(server, eid, |d| d.phase_state.death_time += 1);
    let Some(feet) = dragon_feet(server, eid) else { return };
    let level = level_of(server, eid);
    let target = with_data(server, eid, |d| d.phase_state.target).flatten();
    let target = match target {
        Some(t) => t,
        None => {
            // `Heightmap.Types.MOTION_BLOCKING` (not NO_LEAVES) for the death
            // flight target (`DragonDeathPhase`).
            let Some(egg) = egg_height(server, level, HeightmapKind::MotionBlocking) else {
                return;
            };
            let t = Vec3::new(egg.x as f64 + 0.5, egg.y as f64, egg.z as f64 + 0.5);
            with_data(server, eid, |d| d.phase_state.target = Some(t));
            t
        }
    };
    let dist = dist_sq(target, feet);
    // Inside `[10, 150]` blocks of the egg (and not colliding) the dragon
    // keeps its second life; outside, the phase kills it for real
    //  — which starts `tickDeath`.
    let in_arena = dist >= 100.0 && dist <= 22500.0;
    with_data(server, eid, |d| {
        d.health = if in_arena { 1.0 } else { 0.0 };
    });
}

// ---------------------------------------------------------------------------
// HOVERING (`DragonHoverPhase`)
// ---------------------------------------------------------------------------

fn hovering(server: &mut beichen_state::ServerState, eid: i32) {
    let already = with_data(server, eid, |d| d.phase_state.target.is_some()).unwrap_or(true);
    if already {
        return;
    }
    if let Some(feet) = dragon_feet(server, eid) {
        with_data(server, eid, |d| d.phase_state.target = Some(feet));
    }
}

// ---------------------------------------------------------------------------
// small vector helpers (`mc_data::math::Vec3` has no operator impls)
// ---------------------------------------------------------------------------

/// `Vec3.normalize()` — zero below 1e-4 length (`Vec3`).
pub fn normalize(v: Vec3) -> Vec3 {
    let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if len < 1.0e-4 {
        Vec3::ZERO
    } else {
        Vec3::new(v.x / len, v.y / len, v.z / len)
    }
}

/// `Vec3.distanceToSqr(x, y, z)`.
pub fn dist_sq(a: Vec3, b: Vec3) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}
