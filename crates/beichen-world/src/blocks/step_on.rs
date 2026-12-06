//! `Block.stepOn` (`Block`) and the per-block overrides a
//! moving entity hits — the one shared table for players and mobs.
//!
//! Vanilla calls it from `Entity.applyEffectsFromBlocks` (`Entity`)
//! once per move while the entity is on the ground: the supporting cell
//! (`getOnPosLegacy`, = feet − 0.2) has its block's `stepOn`
//! run with `(level, pos, onState, entity)`. `isSpectator`
//! (`isAffectedByBlocks`) gates the whole call; `isSteppingCarefully`
//! (`Entity`, the sneak key) gates only the arms that test it
//! themselves (magma, redstone ore, slime, turtle egg), not the sculk sensor or shrieker.
//!
//! The overrides (`grep 'void stepOn' vanilla-reference`):
//! - `MagmaBlock.stepOn` (`MagmaBlock`) — 1.0 `hot_floor` on a
//!   `LivingEntity` that is not stepping carefully;
//! - `RedStoneOreBlock.stepOn` (`RedStoneOreBlock`) —
//!   `interact` lights the ore and spawns particles;
//! - `SlimeBlock.stepOn` (`SlimeBlock`) — a nearly-horizontal
//!   landing is damped to `0.4 + |dy| * 0.2` horizontally;
//! - `TurtleEggBlock.stepOn` (`TurtleEggBlock`) — `destroyEgg`
//!   with 1/100 odds;
//! - `SculkSensorBlock.stepOn` (`SculkSensorBlock`) — a
//!   `forceScheduleVibration(STEP)` while the sensor can activate, never for
//!   a warden;
//! - `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`) — the
//!   player standing on it runs `tryShriek`.
//!
//! `SoundListener`-style arms are absent because vanilla has none: the table
//! is exhaustive over the `stepOn` overrides above.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use crate::access::LevelAccess;
use crate::game_event::{GameEvent, GameEventCtx, SourceFlags};
use crate::update::EntityId;

/// Who is stepping: the gates differ per kind (`LivingEntity` for the magma
/// burn, a `ServerPlayer` for the shrieker's `tryGetPlayer`), and the warden
/// never reaches the sensor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stepper {
    /// `Entity.isSteppingCarefully` (`Entity`).
    pub stepping_carefully: bool,
    /// `Entity instanceof LivingEntity` — the magma and slime arms.
    pub living: bool,
    /// `Entity instanceof Player` — the shrieker's `tryGetPlayer`.
    pub player: bool,
    /// `Entity.is(EntityTypes.WARDEN)` — the sensor's exclusion.
    pub warden: bool,
    /// `Entity.getDeltaMovement()`.
    pub delta: Vec3,
    /// `Entity.position()`.
    pub position: Vec3,
    /// The entity itself, for the events that carry it as the source.
    pub entity: EntityId,
}

/// `Entity.getOnPosLegacy()` (`Entity`): the cell supporting
/// the entity, i.e. `getOnPos(0.2F)` — feet minus 0.2, floored.
#[inline]
pub fn on_pos_legacy(position: Vec3) -> BlockPos {
    BlockPos::new(
        position.x.floor() as i32,
        (position.y - 0.2).floor() as i32,
        position.z.floor() as i32,
    )
}

/// The arms of the table that need the host: `hurt` (magma) and the delta
/// write (slime) live on the server's entity stores, which the world crate
/// does not own. Exactly one arm runs per call — vanilla picks the block's
/// own `stepOn` override, and each override's `super.stepOn` is a no-op.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StepOnEffect {
    /// Nothing outside the world crate.
    Nothing,
    /// `MagmaBlock.stepOn` (`MagmaBlock`): `entity.hurt(hotFloor,
    /// 1.0F)`.
    HotFloor,
    /// `SlimeBlock.stepOn` (`SlimeBlock`): the horizontal scale
    /// `0.4 + |dy| * 0.2` to apply to the entity's delta.
    DampHorizontal(f64),
}

/// `Block.stepOn` for the cell `entity` stands on — `applyEffectsFromBlocks`'s
/// `effectState.getBlock().stepOn(level, effectPos, effectState, entity)`
/// (`Entity`).
///
/// `on_state` is the supporting cell's state. Every arm runs in vanilla's
/// order; each override ends with `super.stepOn`, which is a no-op here.
#[inline(always)]
pub fn step_on<A: LevelAccess>(
    access: &mut A,
    pos: BlockPos,
    on_state: BlockState,
    stepper: Stepper,
) -> StepOnEffect {
    step_on_dyn(access, pos, on_state, stepper)
}

/// Non-generic core of [`step_on`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn step_on_dyn(
    mut access: &mut dyn LevelAccess,
    pos: BlockPos,
    on_state: BlockState,
    stepper: Stepper,
) -> StepOnEffect {
    let access = &mut access;
    // `Entity.isSteppingCarefully` gates only the overrides that test it themselves (magma, redstone ore, slime,
    // turtle egg). `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`) and `SculkSensorBlock.stepOn`
    //  have no sneak check: a sneaking player still shrieks / activates them.
    let careful = stepper.stepping_carefully;
    let name = on_state.block().name();
    match name {
        // `MagmaBlock.stepOn` (`MagmaBlock`).
        "minecraft:magma_block" => {
            if stepper.living && !careful {
                return StepOnEffect::HotFloor;
            }
        }
        // `RedStoneOreBlock.stepOn` (`RedStoneOreBlock`) →
        // `interact`: spawn particles, then LIT=true when unlit.
        "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore" => {
            if !careful && on_state.property("lit") != Some("true") {
                if let Some(lit) = on_state.with_property("lit", "true") {
                    let _ = access.set_block(pos, lit, 3);
                }
            }
        }
        // `SlimeBlock.stepOn` (`SlimeBlock`).
        "minecraft:slime_block" => {
            let abs_dy = stepper.delta.y.abs();
            if abs_dy < 0.1 && !careful {
                return StepOnEffect::DampHorizontal(0.4 + abs_dy * 0.2);
            }
        }
        // `TurtleEggBlock.stepOn` (`TurtleEggBlock`).
        "minecraft:turtle_egg" if !careful => {
            // `destroyEgg(level, onState, pos, entity, 100)` then `canDestroyEgg` (`TurtleEggBlock`): a
            // player always passes, any other living entity needs `mob_griefing`, a non-living entity never does. A
            // `Turtle` or `Bat` never breaks one: the mob tick (`mobs::living_base_tick`) does not enter the table
            // for them over an egg.
            let breaker = if stepper.player {
                crate::blocks::turtle_egg::EggBreaker::Player
            } else if stepper.living {
                crate::blocks::turtle_egg::EggBreaker::Living { zombie: false }
            } else {
                crate::blocks::turtle_egg::EggBreaker::NotLiving
            };
            if crate::blocks::turtle_egg::can_destroy_egg(breaker, access.gamerule_int("mob_griefing") != 0) {
                crate::blocks::turtle_egg::step_on(access, pos, on_state, breaker);
            }
        }
        // `SculkSensorBlock.stepOn` (`SculkSensorBlock`).
        "minecraft:sculk_sensor" | "minecraft:calibrated_sculk_sensor" => {
            step_on_sculk_sensor(*access, pos, on_state, stepper);
        }
        // `SculkShriekerBlock.stepOn` (`SculkShriekerBlock`).
        "minecraft:sculk_shrieker" => {
            if stepper.player {
                crate::sculk_shrieker::try_shriek(access, pos, Some(stepper.entity));
            }
        }
        _ => {}
    }
    StepOnEffect::Nothing
}

/// `SculkSensorBlock.stepOn`'s `forceScheduleVibration` arm
/// (`SculkSensorBlock`): `canActivate(onState)`, never for a
/// warden, the sensor BE present and its `canReceiveVibration(STEP)` true,
/// then `getListener().forceScheduleVibration(STEP, Context.of(entity),
/// entity.position())` — no validity or occlusion pass, since the entity is
/// standing on the sensor itself.
#[inline(never)]
fn step_on_sculk_sensor(
    mut access: &mut dyn LevelAccess,
    pos: BlockPos,
    on_state: BlockState,
    stepper: Stepper,
) {
    let access = &mut access;
    use crate::sculk_sensor::{can_activate, SensorUser};
    use crate::vibration;

    if stepper.warden || !can_activate(on_state) {
        return;
    }
    let calibrated = on_state.block().name() == "minecraft:calibrated_sculk_sensor";
    let back_signal = if calibrated {
        crate::sculk_sensor::calibrated_back_signal(access, pos, on_state)
    } else {
        0
    };
    let user = SensorUser { pos, calibrated, back_signal };
    let ctx = GameEventCtx::of_source(Some(stepper.entity));
    {
        let world = access.world();
        if !crate::vibration::User::can_receive_vibration(&user, world, pos, GameEvent::STEP, &ctx) {
            return;
        }
    }
    // `Context.of(entity)` for the scheduled vibration and `Context.of(onState)`
    // for the gate above — the two differ, so build them separately.
    let Some(mut data) = access
        .world_mut()
        .sculk_sensor_mut(pos)
        .map(|s| std::mem::take(&mut s.vibration))
    else {
        return;
    };
    let source = source_flags(access, stepper.entity);
    let game_time = access.world_ticks().game_time();
    vibration::force_schedule_vibration(
        &mut data,
        &user,
        GameEvent::STEP,
        &ctx,
        stepper.position,
        source,
        game_time,
    );
    if let Some(entry) = access.world_mut().sculk_sensor_mut(pos) {
        entry.vibration = data;
    }
}

/// `LevelAccess::game_event_source` (`VibrationInfo`'s captured flags).
fn source_flags<A: LevelAccess>(access: &A, eid: EntityId) -> Option<SourceFlags> {
    access.game_event_source(eid)
}
