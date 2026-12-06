//! `AbstractCubeMob` semantics — the shared body of the cube-mob family
//! (`slime`, `magma_cube`, `sulfur_cube`):
//! `AbstractCubeMob` (26.2
//! hoisted the shared body out of `Slime`/`MagmaCube` into this
//! class; `SulfurCube` extends it too).
//!
//! Extracted from `mobs/slime.rs` (which keeps the Slime/MagmaCube family
//! entry points) so `mobs/sulfur_cube.rs` can reuse the same semantics:
//! size (`setSize`/`ID_SIZE`), jump (`CubeMobMoveControl` + `getJumpDelay`),
//! split-on-death (`remove`) and attack (`CubeMobAttackGoal` glue). Each
//! subclass override (`getJumpSound`, `getSquishSound`, `getJumpDelay`,
//! `setSize`, `getSplitCount`, `setcubeMobHealth`) is a [`CubeKind`] hook
//! citing its vanilla class.
//!
//! Documented omissions (shared with the slime port):
//! - The squash *animation* values (`squish`/`targetSquish`/`oSquish`) are
//!   client-side only (not synched); the server keeps the landing/takeoff
//!   bookkeeping for the squish sound and `wasOnGround` save flag.
//! - `Level.addParticle` bursts (`AbstractCubeMob.tick`'s landing particles)
//!   — the port has no server-side particle broadcast.
//! - `getMaxHeadXRot() = 0` and the passenger attachment points are
//!   client/model concerns.
//! - `AbstractCubeMob.playerTouch` contact damage (`AbstractCubeMob`, 26.3)
//!   runs from the cube's side in [`touch_players`], as the pufferfish sting does
//!   (`water.rs`), because the port runs no player-side touch pass
//!   (`Player.aiStep`, `Player`). Only `Slime` and `MagmaCube` deal it;
//!   `SulfurCube.canDealDamage` is `false` (`SulfurCube`) and its module owns
//!   its own touch.

use mc_ai::MoveControl;
use mc_data::math::{Aabb, Vec3};

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use crate::entities::{broadcast_sound, SoundSource};
use crate::host::MobOps as _;

/// The cube-mob subclasses: `Slime`, `MagmaCube` (`cubemob/Slime`,
/// `cubemob/MagmaCube`) and `SulfurCube` (`cubemob/SulfurCube`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CubeKind {
    Slime,
    MagmaCube,
    SulfurCube,
}

impl CubeKind {
    /// The `EntityType` registry name → kind.
    pub fn of(name: &str) -> Option<Self> {
        match name.strip_prefix("minecraft:").unwrap_or(name) {
            "slime" => Some(Self::Slime),
            "magma_cube" => Some(Self::MagmaCube),
            "sulfur_cube" => Some(Self::SulfurCube),
            _ => None,
        }
    }

    /// `Slime.isTiny()` (`Slime`) — `getSize() <= 1`, shared
    /// verbatim by `AbstractCubeMob.isTiny` (`AbstractCubeMob`).
    pub fn is_tiny(size: i32) -> bool {
        size <= 1
    }

    /// `AbstractCubeMob.getJumpDelay` (`AbstractCubeMob`:
    /// `random.nextInt(20) + 10`) with `MagmaCube.getJumpDelay`'s `* 4`
    /// (`MagmaCube`).
    pub fn jump_delay(self, rng: &mut mc_random::GameRng) -> i32 {
        let base = rng.next_int(20) + 10;
        if self == Self::MagmaCube {
            base * 4
        } else {
            base
        }
    }

    /// `AbstractCubeMob.getSoundVolume` (`AbstractCubeMob`).
    pub fn sound_volume(size: i32) -> f32 {
        0.4 * size as f32
    }

    /// `AbstractCubeMob.getSoundPitch` (`AbstractCubeMob`).
    pub fn sound_pitch(size: i32, rng: &mut mc_random::GameRng) -> f32 {
        let adjuster = if Self::is_tiny(size) { 1.4 } else { 0.8 };
        ((rng.next_f32() - rng.next_f32()) * 0.2 + 1.0) * adjuster
    }

    /// `AbstractCubeMob.getSoundSource` (`AbstractCubeMob`:
    /// HOSTILE) with `SulfurCube.getSoundSource`'s NEUTRAL
    /// (`SulfurCube`).
    pub fn sound_source(self) -> SoundSource {
        if self == Self::SulfurCube {
            SoundSource::Neutral
        } else {
            SoundSource::Hostile
        }
    }

    /// `AbstractCubeMob.getJumpSound` — `Slime.getJumpSound`
    /// (`Slime`, tiny/regular), `MagmaCube.getJumpSound`
    /// (`MagmaCube`, always the big one) and
    /// `SulfurCube.getJumpSound` (`SulfurCube`; the small
    /// variant lives under the `entity.small_sulfur_cube.*` prefix,
    /// `SoundEvents`).
    pub fn jump_sound(self, size: i32) -> &'static str {
        let tiny = Self::is_tiny(size);
        match (self, tiny) {
            (Self::MagmaCube, _) => "minecraft:entity.magma_cube.jump",
            (Self::SulfurCube, true) => "minecraft:entity.small_sulfur_cube.jump",
            (Self::SulfurCube, false) => "minecraft:entity.sulfur_cube.jump",
            (Self::Slime, true) => "minecraft:entity.slime.jump_small",
            (Self::Slime, false) => "minecraft:entity.slime.jump",
        }
    }

    /// `AbstractCubeMob.getSquishSound` — `Slime.getSquishSound`
    /// (`Slime`), `MagmaCube`'s override
    /// (`MagmaCube`) and `SulfurCube.getSquishSound`
    /// (`SulfurCube`: the `bounce` sound when the cube carries a
    /// body item).
    pub fn squish_sound(self, size: i32, has_body_item: bool) -> &'static str {
        let tiny = Self::is_tiny(size);
        match (self, tiny, has_body_item) {
            (Self::MagmaCube, true, _) => "minecraft:entity.magma_cube.squish_small",
            (Self::MagmaCube, false, _) => "minecraft:entity.magma_cube.squish",
            (Self::SulfurCube, true, _) => "minecraft:entity.small_sulfur_cube.squish",
            (Self::SulfurCube, false, true) => "minecraft:entity.sulfur_cube.bounce",
            (Self::SulfurCube, false, false) => "minecraft:entity.sulfur_cube.squish",
            (Self::Slime, true, _) => "minecraft:entity.slime.squish_small",
            (Self::Slime, false, _) => "minecraft:entity.slime.squish",
        }
    }

    /// `MagmaCube.jumpFromGround`'s `getSize() * 0.1F` jump-power bonus
    /// (`MagmaCube`) — 0 for the other two
    /// (`AbstractCubeMob.jumpFromGround`, `AbstractCubeMob`).
    pub fn jump_power_bonus(self, size: i32) -> f32 {
        if self == Self::MagmaCube {
            0.1 * size as f32
        } else {
            0.0
        }
    }

    /// `MagmaCube.jumpInLiquid(LAVA)` (`MagmaCube`): `setDeltaMovement(x, 0.22F + size * 0.05F, z)`
    /// sets the vertical speed; it does not add to it. `None` for the other kinds, which take the
    /// `LivingEntity.jumpInLiquid` additive push (`LivingEntity`, +0.04).
    pub fn lava_jump_vy(self, size: i32) -> Option<f64> {
        (self == Self::MagmaCube).then(|| f64::from(0.22_f32 + size as f32 * 0.05_f32))
    }

    /// `AbstractCubeMob.getSplitCount` (`AbstractCubeMob`:
    /// `2 + random.nextInt(3)`) with `SulfurCube.getSplitCount`
    /// (`SulfurCube`: `SPLIT_COUNT` = 2, 0 while primed).
    pub fn split_count(self, primed: bool, rng: &mut mc_random::GameRng) -> i32 {
        match self {
            Self::SulfurCube => {
                if primed {
                    0
                } else {
                    2
                }
            }
            _ => 2 + rng.next_int(3),
        }
    }
}

/// `AbstractCubeMob.ID_SIZE` on a live store mob (slime / magma cube /
/// sulfur cube), or `None` for other variants.
pub fn size_of(mob: &MobData) -> Option<i32> {
    match &mob.variant {
        MobVariant::Slime { size, .. }
        | MobVariant::MagmaCube { size, .. }
        | MobVariant::SulfurCube { size, .. } => Some(*size),
        _ => None,
    }
}

/// `(ID_SIZE, wasOnGround)` mutably (`AbstractCubeMob`).
fn size_and_wog(mob: &mut MobData) -> Option<(&mut i32, &mut bool)> {
    match &mut mob.variant {
        MobVariant::Slime { size, was_on_ground }
        | MobVariant::MagmaCube { size, was_on_ground }
        | MobVariant::SulfurCube { size, was_on_ground, .. } => Some((size, was_on_ground)),
        _ => None,
    }
}

/// `SulfurCube.hasBodyItem()` (`SulfurCube`) — the swallowed
/// item rides the generic BODY equipment slot. False for the other kinds.
pub fn has_body_item(mob: &MobData) -> bool {
    matches!(mob.variant, MobVariant::SulfurCube { .. })
        && !mob.living.equipment[SLOT_BODY].is_empty()
}

/// `AbstractCubeMob.registerGoals` (`AbstractCubeMob`): the
/// shared float 1 / random-direction 4 / keep-on-jumping 5 set plus
/// `CubeMobFloatGoal`'s constructor `navigation.setCanFloat(true)`
/// (`AbstractCubeMob`). Subclass `addBehaviourGoals` /
/// `addTargetingGoals` stay in the family modules.
pub fn register_base_goals(mob: &mut MobData) {
    use mc_ai::goals::{SlimeFloatGoal, SlimeKeepOnJumpingGoal, SlimeRandomDirectionGoal};
    // `CubeMobFloatGoal`'s constructor: `navigation.setCanFloat(true)`
    // (`AbstractCubeMob`).
    mob.ai.navigation.can_float = true;
    let goals = &mut mob.ai.goals;
    goals.add_goal(1, Box::new(SlimeFloatGoal::new()));
    goals.add_goal(4, Box::new(SlimeRandomDirectionGoal::new()));
    goals.add_goal(5, Box::new(SlimeKeepOnJumpingGoal::new()));
}

/// Order the goal set by priority (stable within equal priorities).
/// `GoalSelector.tick` (`GoalSelector`, `ObjectLinkedOpenHashSet`
/// iteration) evaluates insertion order and lets
/// `WrappedGoal.canBeReplacedBy`'s priority check (`WrappedGoal`)
/// resolve conflicts, so evaluation order is priority-equivalent; the
/// families keep their established insertion order sorted (the
/// `cube_goals_match_262_priorities` assertions).
pub fn sort_goals(mob: &mut MobData) {
    mob.ai.goals.available.sort_by_key(|g| g.priority);
}

/// `Mob.setSpeed` (`Mob`): `LivingEntity.setSpeed` + `setZza`.
fn set_speed(state: &mut mc_ai::PathMob, speed: f32) {
    state.speed = speed;
    state.zza = speed;
}

/// `AbstractCubeMob.CubeMobMoveControl.tick` (`AbstractCubeMob`,
/// 26.2; was `Slime.SlimeMoveControl.tick` (`Slime`) before the
/// hoist) — applied at the top of `travel` (vanilla runs it in
/// `Mob.serverAiStep`'s control block; the port has no per-type control
/// slot). `SulfurCube.SulfurCubeMobMoveControl.tick` (`SulfurCube`)
/// skips the whole body while the cube carries a body item.
///
/// Reads the goal-written direction/speed fields and drives the shared body:
/// yaw rotation, `setSpeed`/`zza`, and the jump-delay countdown that fires
/// `getJumpControl().jump()` plus the jump sound.
pub fn move_control_step(server: &mut beichen_state::ServerState, eid: i32) {
    // The control writes the shared body and reports the optional jump sound
    // so the borrow ends before the sound broadcast.
    let mut jump_sound_play: Option<(&'static str, Vec3, f32, f32, SoundSource)> = None;
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        // `AbstractCubeMob`'s move-control rolls are `this.random`
        // (`AbstractCubeMob`) — the cube's own `Entity.random`
        // stream (split borrow: `e.random` beside `e.data`).
        let rng = &mut e.random;
        let Some(kind) = CubeKind::of(mob.type_name()) else { return };
        if kind == CubeKind::SulfurCube && has_body_item(mob) {
            // `SulfurCubeMobMoveControl.tick` (`SulfurCube`).
            return;
        }
        let size = mob.ai.state.slime_size;

        // `this.mob.setYRot(this.rotlerp(this.mob.getYRot(), this.yRot, 90.0F));
        //  this.mob.yHeadRot = this.mob.getYRot();
        //  this.mob.yBodyRot = this.mob.getYRot();`
        let y = MoveControl::rotlerp(e.y_rot, mob.ai.state.slime_dir_rot, 90.0);
        e.y_rot = y;
        mob.ai.state.y_rot = y;
        mob.ai.state.y_head_rot = y;
        mob.ai.state.y_body_rot = y;

        if !mob.ai.state.slime_move_to {
            // `this.mob.setZza(0.0F)`.
            mob.ai.state.zza = 0.0;
            return;
        }
        // `this.operation = MoveControl.Operation.WAIT`.
        mob.ai.state.slime_move_to = false;
        let wanted =
            (mob.ai.state.slime_speed_modifier * mob.ai.state.movement_speed) as f32;
        if e.on_ground {
            set_speed(&mut mob.ai.state, wanted);
            // `if (this.jumpDelay-- <= 0)` — the test reads the pre-decrement
            // value, and the counter always ticks down.
            let ready = mob.ai.state.slime_jump_delay <= 0;
            mob.ai.state.slime_jump_delay -= 1;
            if ready {
                let mut delay = kind.jump_delay(rng);
                if mob.ai.state.slime_aggressive {
                    delay /= 3;
                }
                mob.ai.state.slime_jump_delay = delay;
                // `this.slime.getJumpControl().jump()` → `jumping`, resolved
                // by the `aiStep` jump block in `travel`
                // (`AbstractCubeMob.jumpFromGround`'s `getJumpPower()` is the
                // same).
                mob.ai.state.jumping = true;
                // `if (this.slime.doPlayJumpSound())` — `getSize() > 0` always.
                let pitch = CubeKind::sound_pitch(size, rng);
                jump_sound_play = Some((
                    kind.jump_sound(size),
                    Vec3::new(e.pos.x, e.pos.y - mob.dims().1 as f64 / 2.0, e.pos.z),
                    CubeKind::sound_volume(size),
                    pitch,
                    kind.sound_source(),
                ));
            } else {
                // `this.slime.xxa = 0.0F; this.slime.zza = 0.0F;
                //  this.mob.setSpeed(0.0F);`
                mob.ai.state.xxa = 0.0;
                mob.ai.state.zza = 0.0;
                mob.ai.state.speed = 0.0;
            }
        } else {
            set_speed(&mut mob.ai.state, wanted);
        }
    }
    if let Some((name, pos, volume, pitch, source)) = jump_sound_play {
        broadcast_sound(server, server.entity_level(eid), name, pos, source, volume, pitch);
    }
}

/// `AbstractCubeMob.tick`'s landing/takeoff pass (`AbstractCubeMob`)
/// — the sound half only (the squash values are client-side). Kind-aware
/// through [`CubeKind::squish_sound`] (`SulfurCube` plays `bounce` when it
/// carries a body item).
pub fn post_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let mut squish_play: Option<(&'static str, Vec3, f32, f32, SoundSource)> = None;
    {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        // The squish-sound pitch is `this.random`
        // (`AbstractCubeMob`) — the cube's own `Entity.random` stream.
        let rng = &mut e.random;
        let Some(kind) = CubeKind::of(mob.type_name()) else { return };
        let on_ground = e.on_ground;
        let Some((size, was_on_ground)) = size_and_wog(mob) else { return };
        let size = *size;
        let was = *was_on_ground;
        let has_body = has_body_item(mob);
        if on_ground && !was {
            // `playSound(getSquishSound(), getSoundVolume(),
            //  ((random.nextFloat() - random.nextFloat()) * 0.2F + 1.0F) / 0.8F)`.
            let pitch = ((rng.next_f32() - rng.next_f32()) * 0.2 + 1.0) / 0.8;
            squish_play = Some((
                kind.squish_sound(size, has_body),
                Vec3::new(e.pos.x, e.pos.y - mob.dims().1 as f64 / 2.0, e.pos.z),
                CubeKind::sound_volume(size),
                pitch,
                kind.sound_source(),
            ));
        }
        // `this.wasOnGround = this.onGround();` (the `targetSquish`
        // bookkeeping is client-side; the save flag is the server-visible
        // half).
        if let Some((_, was_on_ground)) = size_and_wog(mob) {
            *was_on_ground = on_ground;
        }
    }
    if let Some((name, pos, volume, pitch, source)) = squish_play {
        broadcast_sound(server, server.entity_level(eid), name, pos, source, volume, pitch);
    }
}

/// `Mob.isWithinMeleeAttackRange`'s reach with no `ATTACK_RANGE` component (`Mob`):
/// `DEFAULT_ATTACK_REACH = sqrt(2.04) - 0.6` (`Mob`).
const DEFAULT_ATTACK_REACH: f64 = 0.828_285_648_512_600_4;
/// `Entity.getEyeHeight(Pose.STANDING)` for a player.
const PLAYER_EYE_HEIGHT: f64 = 1.62;

/// `AbstractCubeMob.canDealDamage` (`AbstractCubeMob`): `!isTiny() && isEffectiveAi()`.
/// `MagmaCube` overrides it to `isEffectiveAi()` alone (`MagmaCube`), so a tiny magma
/// cube hits. `SulfurCube` never does (`SulfurCube`).
pub fn can_deal_damage(kind: CubeKind, size: i32, no_ai: bool) -> bool {
    if no_ai {
        return false;
    }
    match kind {
        CubeKind::Slime => !CubeKind::is_tiny(size),
        CubeKind::MagmaCube => true,
        CubeKind::SulfurCube => false,
    }
}

/// `Player.aiStep`'s pickup touch (`Player`) → `AbstractCubeMob.playerTouch`
/// (`AbstractCubeMob`) → `dealDamage`, run from the cube's side as the
/// pufferfish sting is (`water.rs`), because the port runs no player-side touch pass. A survival
/// player whose pickup box (`inflate(1.0, 0.5, 1.0)`) meets the cube is touched; the cube hits it
/// when `doTeamsAllowDamage` (`Entity`), `isWithinMeleeAttackRange` and
/// `hasLineOfSight` all hold. The damage is `getAttackDamage()` (`AbstractCubeMob`,
/// plus `MagmaCube.getAttackDamage`'s `+ 2.0F`, `MagmaCube`) through `mobAttack(this)`.
pub fn touch_players(server: &mut beichen_state::ServerState, eid: i32) {
    let (kind, size, no_ai, feet, w, h, eye, attack) = {
        let Some(e) = server.entity_of(eid) else { return };
        if e.removed {
            return;
        }
        let EntData::Mob(mob) = &e.data else { return };
        let Some(kind) = CubeKind::of(mob.type_name()) else { return };
        if !matches!(kind, CubeKind::Slime | CubeKind::MagmaCube) || mob.living.dead || mob.living.health <= 0.0 {
            return;
        }
        let Some(size) = size_of(mob) else { return };
        let (w, h) = mob.dims();
        let bonus = if kind == CubeKind::MagmaCube { 2.0 } else { 0.0 };
        let attack = mob.living.attributes.value_now("attack_damage") as f32 + bonus;
        (kind, size, mob.no_ai, e.feet_pos(), f64::from(w), f64::from(h), f64::from(mob.eye_height()), attack)
    };
    if !can_deal_damage(kind, size, no_ai) {
        return;
    }
    let level = server.entity_level(eid);
    let cube_box = crate::mobs::water::feet_box(feet, w, h);
    let reach = Aabb::new(
        cube_box.min_x - DEFAULT_ATTACK_REACH,
        cube_box.min_y,
        cube_box.min_z - DEFAULT_ATTACK_REACH,
        cube_box.max_x + DEFAULT_ATTACK_REACH,
        cube_box.max_y,
        cube_box.max_z + DEFAULT_ATTACK_REACH,
    );
    // `Player.aiStep`'s `getEntities(this, pickupArea)` (`Player`): the players whose box
    // inflated by (1.0, 0.5, 1.0) meets the cube's box, alive and not spectating.
    let mut touched = std::mem::take(&mut server.mob_ai_mut().player_touches);
    // One block of pickup inflation plus the player's half-width (0.3), rounded outward.
    crate::mobs::find_nearby_player(
        server, level,
        (cube_box.min_x - 1.301, cube_box.min_z - 1.301),
        (cube_box.max_x + 1.301, cube_box.max_z + 1.301),
        |p, _| {
            if p.dead || p.health <= 0.0 || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
                return None::<()>;
            }
            let pb = beichen_player::movement::player_box(p.pose, p.pos);
            if Aabb::new(pb.min_x - 1.0, pb.min_y - 0.5, pb.min_z - 1.0, pb.max_x + 1.0, pb.max_y + 0.5, pb.max_z + 1.0)
                .intersects(&cube_box)
            {
                touched.push(p.eid);
            }
            None
        },
    );
    for &pid in &touched {
        let Some((target_box, target_pos)) = server.players().players.get(&pid).map(|p| (beichen_player::movement::player_box(p.pose, p.pos), p.pos)) else {
            continue;
        };
        // `AbstractCubeMob.dealDamage`'s gates in order (`AbstractCubeMob`).
        if !crate::entities::do_teams_allow_damage(server, eid, pid) {
            continue;
        }
        if !reach.intersects(&target_box) {
            continue;
        }
        let eye_from = Vec3::new(feet.x, feet.y + eye, feet.z);
        let eye_to = Vec3::new(target_pos.x, target_pos.y + PLAYER_EYE_HEIGHT, target_pos.z);
        if !has_line_of_sight(server, level, eye_from, eye_to) {
            continue;
        }
        // `hurtServer(level, mobAttack(this), getAttackDamage())` (`AbstractCubeMob`); a landed
        // hit plays `SLIME_ATTACK` at `(random - random) * 0.2 + 1`.
        if crate::mobs::hurt_target_with(server, eid, pid, cube_attack_source(feet), attack) {
            let pitch = server
                .entity_random(eid)
                .map(|rng| (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0)
                .unwrap_or(1.0);
            crate::mobs::interact::play_mob_sound(server, eid, "minecraft:entity.slime.attack", 1.0, pitch);
        }
    }
    touched.clear();
    server.mob_ai_mut().player_touches = touched;
}

/// `DamageSources.mobAttack(this)` for a cube (`AbstractCubeMob`): a living, non-player attacker.
/// The builder sets no raw source position (`DamageSources`); the cube is the direct entity,
/// so its feet are the effective position that the shield and knockback read.
fn cube_attack_source(feet: Vec3) -> mc_rules::damage::DamageSource<'static> {
    let mut src = beichen_combat::health::mk_simple_source("minecraft:mob_attack");
    src.direct_position = Some((feet.x, feet.y, feet.z));
    src.causing_is_living_non_player = true;
    src
}

/// `LivingEntity.hasLineOfSight(Entity)` (`LivingEntity`): eye to eye, within 128
/// blocks, and no collider block in the way.
fn has_line_of_sight(server: &beichen_state::ServerState, level: beichen_world::LevelId, from: Vec3, to: Vec3) -> bool {
    let dist_sq = (to.x - from.x).powi(2) + (to.y - from.y).powi(2) + (to.z - from.z).powi(2);
    if dist_sq > 128.0 * 128.0 {
        return false;
    }
    let world = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
    mc_physics::clip_blocks(from, to, &world, mc_physics::ShapeMode::Collider, mc_physics::FluidMode::None).is_none()
}

/// `AbstractCubeMob.remove`'s split (`AbstractCubeMob`): a dead
/// cube of size > 1 splits into `getSplitCount()` children of `size / 2`,
/// offset by `(i % 2 - 0.5, 0, i / 2 - 0.5) * width / 2` and snapped with a
/// random yaw (`setUpSplitCube`, `AbstractCubeMob`);
/// `SulfurCube.setUpSplitCube` (`SulfurCube`) also sets the
/// child baby.
///
/// Called from the death-removal path in `living_base_tick` (the port's
/// `remove(KILLED)`), for the `isDeadOrDying()` half of the vanilla guard.
pub fn on_remove(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, pos, name, kind, size, width, primed) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let Some(kind) = CubeKind::of(mob.type_name()) else { return };
        let (w, _) = mob.dims();
        let Some(size) = size_of(mob) else { return };
        // `SulfurCube.getSplitCount` reads `isPrimed()` (`fuse >= 0`).
        let primed = matches!(
            &mob.variant,
            MobVariant::SulfurCube { fuse, .. } if *fuse >= 0
        );
        (e.level, e.feet_pos(), mob.type_name(), kind, size, w, primed)
    };
    if size <= 1 {
        return;
    }
    // `AbstractCubeMob`'s split rolls are `this.random`
    // (`AbstractCubeMob`) — the dying cube's own
    // `Entity.random` stream.
    let Some(count) = server
        .entity_random(eid)
        .map(|rng| kind.split_count(primed, rng))
    else {
        return;
    };
    let half = size / 2;
    let offset = width / 2.0;
    for i in 0..count {
        let xd = (i % 2) as f64 - 0.5;
        let zd = (i / 2) as f64 - 0.5;
        let child_pos = Vec3::new(
            pos.x + xd * offset as f64,
            pos.y + 0.5,
            pos.z + zd * offset as f64,
        );
        let yaw = server
            .entity_random(eid)
            .map(|rng| rng.next_f32() * 360.0)
            .unwrap_or(0.0);
        let Some(child) = crate::mobs::summon_mob_raw(server, level, name, child_pos)
        else {
            continue;
        };
        // `cubeMob.setSize(halfSize, true)` (`AbstractCubeMob`).
        set_size(server, child, half);
        // `SulfurCube.setUpSplitCube` (`SulfurCube`).
        if kind == CubeKind::SulfurCube {
            if let Some(e) = server.entity_of_mut(child) {
                if let EntData::Mob(mob) = &mut e.data {
                    mob.age = -24000;
                }
            }
        }
        if let Some(e) = server.entity_of_mut(child) {
            e.y_rot = yaw;
            e.x_rot = 0.0;
        }
    }
}

/// `AbstractCubeMob.setSize(size, updateHealth = true)`
/// (`AbstractCubeMob`) on a live store mob: clamps, writes the
/// synched size, applies the attributes and refills health. Kind overrides:
/// `Slime.setSize` (`Slime`: ATTACK_DAMAGE + xpReward),
/// `MagmaCube.setSize` (`MagmaCube`: + ARMOR = size * 3),
/// `SulfurCube.setSize` (`SulfurCube`: baby at size 1).
pub fn set_size(server: &mut beichen_state::ServerState, eid: i32, size: i32) {
    let clamped = size.clamp(1, 127);
    // The store keeps the physics centre, and the box scales with the size, so a size change moves
    // the centre by half the height change: the feet stay put and the box grows up, as
    // `Entity.refreshDimensions` keeps the position (the 26.3 `setSize` path, `AbstractCubeMob`).
    let (kind, old_h) = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let Some(kind) = CubeKind::of(mob.type_name()) else { return };
        let old_h = f64::from(mob.dims().1);
        let Some((slot, _)) = size_and_wog(mob) else { return };
        *slot = clamped;
        (kind, old_h)
    };
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        apply_size_attributes(kind, mob, clamped, size);
        let new_h = f64::from(mob.dims().1);
        let hp = mob.living.health;
        // `SulfurCube.setSize` (`SulfurCube`): `updateHealth &&
        // size == 1 && !isBaby()` flips the baby flag (the synched write is
        // index 16).
        let mut baby_flip = false;
        if kind == CubeKind::SulfurCube && clamped == 1 && mob.age >= 0 {
            mob.age = -24000;
            baby_flip = true;
        }
        e.pos.y += (new_h - old_h) / 2.0;
        // `refreshDimensions` + the synched size + health. `ID_SIZE` is index 18
        // (`AbstractCubeMob`, INT). Index 16 is `AgeableMob.DATA_BABY_ID`
        // (BOOLEAN): the client's `assignValue` throws on a serializer mismatch
        // (`SynchedEntityData`), so an INT there drops the connection.
        let item = mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::Int(clamped),
        );
        e.push_meta(item);
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            9,
            mc_protocol::metadata::EntityDataValue::Float(hp),
        ));
        if baby_flip {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Boolean(true),
            ));
        }
    }
}

/// The attribute half of `AbstractCubeMob.setSize` (`AbstractCubeMob`:
/// `setcubeMobHealth` + MOVEMENT_SPEED `0.2 + 0.1 * size`) plus the subclass
/// `setSize` overrides (Slime/MagmaCube ATTACK_DAMAGE, MagmaCube ARMOR,
/// SulfurCube's `setcubeMobHealth` = `4 * size`, `SulfurCube`).
/// Shared with the NBT load path (`apply_slime_size` in
/// beichen-player/src/entity/living.rs mirrors this for loaded mobs). `raw_size` is the unclamped
/// argument: `MagmaCube.setSize` reads its own `size` parameter for ARMOR (`MagmaCube`).
pub fn apply_size_attributes(kind: CubeKind, mob: &mut MobData, size: i32, raw_size: i32) {
    use mc_rules::attributes as attr;
    let size_f = size as f32;
    // `AbstractCubeMob.setcubeMobHealth` (`AbstractCubeMob`) vs
    // `SulfurCube.setcubeMobHealth` (`SulfurCube`).
    let max_health = if kind == CubeKind::SulfurCube {
        (4 * size) as f64
    } else {
        (size * size) as f64
    };
    mob.living
        .attributes
        .ensure(&attr::MAX_HEALTH)
        .set_base_value(max_health);
    mob.living
        .attributes
        .ensure(&attr::MOVEMENT_SPEED)
        .set_base_value((0.2 + 0.1 * size_f) as f64);
    match kind {
        // `Slime.setSize` (`Slime`).
        CubeKind::Slime => {
            mob.living
                .attributes
                .ensure(&attr::ATTACK_DAMAGE)
                .set_base_value(size as f64);
        }
        // `MagmaCube.setSize` (`MagmaCube`).
        CubeKind::MagmaCube => {
            mob.living
                .attributes
                .ensure(&attr::ATTACK_DAMAGE)
                .set_base_value(size as f64);
            mob.living
                .attributes
                .ensure(&attr::ARMOR)
            .set_base_value(f64::from(raw_size.wrapping_mul(3)));
        }
        // `SulfurCube.setSize` sets no attack damage (`createSulfurCubeAttributes`
        // keeps `Mob.createMobAttributes`' 2.0).
        CubeKind::SulfurCube => {}
    }
    // `setSize(…, true)` refills health (`AbstractCubeMob`).
    mob.living.health = max_health as f32;
}

#[cfg(test)]
mod tests {
    use super::CubeKind;

    /// `MagmaCube.jumpInLiquid(LAVA)` (`MagmaCube`) sets the vertical speed to `0.22F + size * 0.05F`.
    /// Slime and sulfur cubes take the `LivingEntity` push instead (`LivingEntity`), so they give `None`.
    #[test]
    fn magma_lava_jump_sets_the_vertical_speed_and_the_other_cubes_add() {
        assert_eq!(CubeKind::MagmaCube.lava_jump_vy(3), Some(f64::from(0.22_f32 + 3.0_f32 * 0.05_f32)));
        assert!((CubeKind::MagmaCube.lava_jump_vy(1).unwrap_or(0.0) - 0.27).abs() < 1e-6);
        assert_eq!(CubeKind::Slime.lava_jump_vy(3), None);
        assert_eq!(CubeKind::SulfurCube.lava_jump_vy(3), None);
    }
}
