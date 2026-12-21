//! Misc land-mob family — `bat`, `goat`, `frog`, `axolotl`, `armadillo`,
//! `turtle`, `polar_bear`, `panda`
//! (`{ambient,animal}`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Documented omissions:
//! - Goat/Frog/Axolotl/Armadillo are *brain* mobs (`Brain.provider(...)` +
//!   `XAi.getActivities()`); the port's mob runtime is goal-based, so those
//!   four register no goals (the shared ground navigation still moves them
//!   when attacked). Their `customServerAiStep` brain ticks have no port.
//! - Turtle's `TurtleLayEggGoal`/`TurtleGoToWaterGoal`/`TurtleGoHomeGoal`/
//!   `TurtleTravelGoal` need beach/home/egg-block systems; the port keeps
//!   Panic/Breed/Tempt/Look/Stroll.
//! - Panda's sit/lie/roll goals and the held-bamboo flow
//!   (`Panda`) — the feed/breed and sneeze subset is ported.
//!   `PandaHurtByTargetGoal.canContinueToUse`'s `gotBamboo`/`didBite` stop
//!   (`Panda`) needs panda bite/bamboo state, which the port does not track.
//! - PolarBear's warning-stand animation and the melee `setStanding` dance
//!   (`PolarBear`) are client cosmetics.
//! - `Armadillo`'s scute brush is ported; its roll-up state machine is brain
//!   driven and not modelled.

use beichen_world::LevelAccess as _;
use mc_ai::goals::{
    AvoidEntityGoal, BreedGoal, FloatGoal, FollowParentGoal, HurtByTargetGoal, LookAtPlayerGoal,
    MeleeAttackGoal, NearestAttackableTargetGoal, PandaSneezeGoal, PanicGoal,
    PolarBearHurtByTargetGoal, RandomLookAroundGoal,
    RandomStrollGoal, TargetKind, TemptGoal, WaterAvoidingRandomStrollGoal,
};
use mc_ai::world::PandaView;
use mc_ai::{AiAction, AlertRecipients, PathMob, RandomSource};
use mc_data::item::Item;
use beichen_player::entity::store::EntData;

use beichen_player::entity::living::{MobData, MobVariant};
use crate::mobs::interact::{self, InteractionResult};
use beichen_gameplay_world::WorldOps as _;

/// `ItemTags.TURTLE_FOOD` (`Turtle`).
fn turtle_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:turtle_food", i.0)
}

/// `ItemTags.PANDA_FOOD` (`Panda`).
fn panda_food(i: Item) -> bool {
    mc_data::tags::item_contains("minecraft:panda_food", i.0)
}

/// `EntityType` protocol id for `minecraft:<name>`.
fn type_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", name).unwrap_or(0) as u16
}

/// `X.registerGoals()` for the family.
pub fn register_goals(name: &str, mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    let targets = &mut mob.ai.targets;
    match name {
        // Bat registers no goals (`Bat`; flight comes from `aiStep`).
        "minecraft:bat" => {}
        // Brain mobs: no goal selector content in the port.
        "minecraft:goat" | "minecraft:frog" | "minecraft:axolotl" | "minecraft:armadillo" => {}
        // `Turtle.registerGoals` (`Turtle`) — the shared subset.
        "minecraft:turtle" => {
            goals.add_goal(0, Box::new(PanicGoal::new(1.2)));
            goals.add_goal(1, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(2, Box::new(TemptGoal::new(1.1, turtle_food, false)));
            goals.add_goal(8, Box::new(LookAtPlayerGoal::new(8.0)));
            goals.add_goal(9, Box::new(RandomStrollGoal::new(1.0, 100, false)));
        }
        // `PolarBear.registerGoals` (`PolarBear`).
        "minecraft:polar_bear" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(1, Box::new(MeleeAttackGoal::new(1.25, true)));
            goals.add_goal(1, Box::new(PanicGoal::new(2.0)));
            goals.add_goal(4, Box::new(FollowParentGoal::new(1.25)));
            goals.add_goal(5, Box::new(RandomStrollGoal::new(1.0, 120, false)));
            goals.add_goal(6, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(7, Box::new(RandomLookAroundGoal::new()));
            targets.add_goal(
                1,
                Box::new(
                    // `PolarBearHurtByTargetGoal` (`PolarBear`): no damage-ignore
                    // class; a baby bear alerts adult bears on start.
                    PolarBearHurtByTargetGoal::new(),
                ),
            );
            targets.add_goal(
                3,
                Box::new(
                    NearestAttackableTargetGoal::with_interval(TargetKind::Player, 10, true, false)
                        .with_neutral_anger(),
                ),
            );
            targets.add_goal(
                4,
                Box::new(NearestAttackableTargetGoal::with_interval(
                    TargetKind::TypeId(type_id("minecraft:fox")),
                    10,
                    true,
                    true,
                )),
            );
        }
        // `Panda.registerGoals` (`Panda`) — the shared subset
        // (sit/lie/roll goals omitted).
        "minecraft:panda" => {
            goals.add_goal(0, Box::new(FloatGoal::new()));
            goals.add_goal(2, Box::new(PanicGoal::new(2.0)));
            goals.add_goal(2, Box::new(BreedGoal::new(1.0)));
            goals.add_goal(3, Box::new(MeleeAttackGoal::new(1.2, true)));
            goals.add_goal(4, Box::new(TemptGoal::new(1.0, panda_food, false)));
            goals.add_goal(
                6,
                Box::new(AvoidEntityGoal::new(type_id("minecraft:player"), 8.0, 2.0, 2.0)),
            );
            // `Panda.registerGoals` (`Panda`): `addGoal(8, new PandaSneezeGoal(this))`.
            goals.add_goal(8, Box::new(PandaSneezeGoal::new()));
            goals.add_goal(9, Box::new(LookAtPlayerGoal::new(6.0)));
            goals.add_goal(10, Box::new(RandomLookAroundGoal::new()));
            goals.add_goal(13, Box::new(FollowParentGoal::new(1.25)));
            goals.add_goal(
                14,
                Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
            );
            targets.add_goal(
                1,
                Box::new(
                    // `PandaHurtByTargetGoal` (`Panda`) with no damage-ignore
                    // class (`Panda`); `alertOther` wakes aggressive pandas only.
                    HurtByTargetGoal::new(Vec::new())
                        .set_alert_others(None)
                        .with_alert_recipients(AlertRecipients::Aggressive),
                ),
            );
        }
        _ => {}
    }
}

/// The `customServerAiStep` extras for the family.
///
/// Goat's head-lowering tick, the armadillo roll state machine, frog/axolotl
/// brain activities and turtle egg laying are all either client cosmetics or
/// brain-driven; nothing server-visible is left here (see the module docs).
/// Per-tick outcome for [`bat_custom_server_ai_step`].
#[derive(Default)]
pub struct BatAiOutcome {
    /// New `DATA_ID_RESTING` (index 16) value when the resting flag toggled.
    pub meta_resting: Option<bool>,
    /// True when the bat woke up from resting and should emit level event 1025.
    pub takeoff_event: bool,
}

/// Pure, parallel-safe flight and ceiling-resting step for `minecraft:bat`.
#[allow(clippy::too_many_arguments)]
pub fn bat_custom_server_ai_step(
    mob: &mut MobData,
    feet: mc_data::math::Vec3,
    vel: &mut mc_data::math::Vec3,
    y_rot: &mut f32,
    on_ground: bool,
    block_state: impl Fn(mc_data::math::BlockPos) -> mc_data::block::BlockState,
    min_y: i32,
    max_y: i32,
    player_near_4: bool,
    rng: &mut impl RandomSource,
) -> BatAiOutcome {
    use mc_data::math::{BlockPos, Vec3};
    let mut out = BatAiOutcome::default();
    let MobVariant::Bat { resting } = &mut mob.variant else {
        return out;
    };
    let bx = feet.x.floor() as i32;
    let by = feet.y.floor() as i32;
    let bz = feet.z.floor() as i32;
    let above = BlockPos::new(bx, by + 1, bz);
    let ceiling_solid = block_state(above).physics().is_redstone_conductor;

    if *resting {
        *vel = Vec3::ZERO;
        mob.ai.state.xxa = 0.0;
        mob.ai.state.yya = 0.0;
        mob.ai.state.zza = 0.0;
        if !ceiling_solid || player_near_4 {
            *resting = false;
            out.meta_resting = Some(false);
            out.takeoff_event = true;
        } else if rng.next_int(200) == 0 {
            mob.ai.state.y_head_rot = rng.next_int(360) as f32;
        }
        return out;
    }

    // Flying: apply vertical flap damping before steering toward target.
    vel.y *= 0.6;
    if let Some(tp) = mob.ai.state.bat_target_pos {
        if !block_state(tp).is_air() || tp.y <= min_y {
            mob.ai.state.bat_target_pos = None;
        }
    }
    let need_new_target = match mob.ai.state.bat_target_pos {
        None => true,
        Some(tp) => {
            let dx = tp.x as f64 + 0.5 - feet.x;
            let dy = tp.y as f64 + 0.5 - feet.y;
            let dz = tp.z as f64 + 0.5 - feet.z;
            rng.next_int(30) == 0 || (dx * dx + dy * dy + dz * dz) < 4.0
        }
    };
    if need_new_target {
        let tx = bx + rng.next_int(7) - rng.next_int(7);
        let mut ty = by + rng.next_int(6) - 2;
        if on_ground && ty <= by {
            ty = by + 1;
        }
        ty = ty.clamp(min_y + 1, max_y - 1);
        let tz = bz + rng.next_int(7) - rng.next_int(7);
        mob.ai.state.bat_target_pos = Some(BlockPos::new(tx, ty, tz));
    }
    if let Some(tp) = mob.ai.state.bat_target_pos {
        let dx = tp.x as f64 + 0.5 - feet.x;
        let dy = tp.y as f64 + 0.1 - feet.y;
        let dz = tp.z as f64 + 0.5 - feet.z;
        vel.x += (dx.signum() * 0.5 - vel.x) * 0.1;
        vel.y += (dy.signum() * 0.7 - vel.y) * 0.1;
        vel.z += (dz.signum() * 0.5 - vel.z) * 0.1;
        let target_yaw = (mc_ai::mth::atan2(vel.z, vel.x) * 57.2957763671875) as f32 - 90.0;
        let diff = mc_ai::mth::wrap_degrees(target_yaw - *y_rot);
        *y_rot += diff;
        mob.ai.state.y_rot = *y_rot;
        mob.ai.state.y_head_rot = *y_rot;
        mob.ai.state.y_body_rot = *y_rot;
        mob.ai.state.zza = 0.5;
    }
    if rng.next_int(100) == 0 && ceiling_solid && !player_near_4 {
        *resting = true;
        *vel = Vec3::ZERO;
        mob.ai.state.zza = 0.0;
        mob.ai.state.bat_target_pos = None;
        out.meta_resting = Some(true);
    }
    out
}

pub fn custom_server_ai_step(
    _mob: &mut MobData,
    _actions: &mut Vec<AiAction>,
    _rng: &mut impl RandomSource,
) {
}

/// `Panda.SNEEZE` (`Panda`): `setFlag(2, value)`.
const PANDA_FLAG_SNEEZE: u8 = 2;
/// `Panda.SIT` (`Panda.sit`, `Panda`): flag bit 8.
const PANDA_FLAG_SIT: u8 = 8;
/// `Panda.isRolling` (`4`), `isSitting` (`8`) and `isOnBack` (`16`): the flags that bar `canPerformAction`.
const PANDA_FLAG_BLOCKING: u8 = 4 | 8 | 16;
/// `Gene.WEAK` (`Panda`).
const PANDA_GENE_WEAK: u8 = 5;
/// Synched indices of `Panda`'s `SNEEZE_COUNTER` and `DATA_ID_FLAGS` (`Panda`): after the
/// `AgeableMob` pair (16 baby, 17 age-locked), in declaration order.
const PANDA_META_SNEEZE_COUNTER: u8 = 19;
/// `UNHAPPY_COUNTER` (18) and `EAT_COUNTER` (20) — `Panda`.
const PANDA_META_UNHAPPY_COUNTER: u8 = 18;
const PANDA_META_EAT_COUNTER: u8 = 20;
const PANDA_META_FLAGS: u8 = 23;

/// The panda's species view for the goal pass (`PandaSneezeGoal` reads `isWeak` and `canPerformAction`).
pub fn fill_panda(state: &mut PathMob, mob: &MobData) {
    state.species.panda = match &mob.variant {
        MobVariant::Panda { main_gene, hidden_gene, flags, .. } => Some(PandaView {
            // `isWorried()` → `hasGene(WEAK)` (`Panda`): either gene.
            weak: panda_worried(*main_gene, *hidden_gene),
            can_perform_action: flags & PANDA_FLAG_BLOCKING == 0,
        }),
        _ => None,
    };
}

/// `Panda.sneeze(value)` (`Panda`): the `SNEEZE` flag; clearing it resets the counter.
/// Both synched values are pushed, as `setFlag` and `setSneezeCounter` sync them.
pub fn set_panda_sneeze(server: &mut beichen_state::ServerState, eid: i32, on: bool) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let MobVariant::Panda { flags, sneeze_counter, .. } = &mut mob.variant else { return };
    if on {
        *flags |= PANDA_FLAG_SNEEZE;
    } else {
        *flags &= !PANDA_FLAG_SNEEZE;
        *sneeze_counter = 0;
    }
    let (flags, counter) = (*flags, *sneeze_counter);
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        PANDA_META_FLAGS,
        mc_protocol::metadata::EntityDataValue::Byte(flags as i8),
    ));
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        PANDA_META_SNEEZE_COUNTER,
        mc_protocol::metadata::EntityDataValue::Int(counter),
    ));
}

/// `Panda.isWorried()` → `hasGene(Gene.WEAK)` (`Panda`): either gene.
fn panda_worried(main_gene: u8, hidden_gene: u8) -> bool {
    main_gene == PANDA_GENE_WEAK || hidden_gene == PANDA_GENE_WEAK
}

/// `Panda.tick`'s state block (`Panda`), in vanilla's order: the worried sit/eat switch
/// `handleEating`, the unhappy counter, the sneeze counter
///  and the breed goal's unhappy branch. Runs once per AI tick where vanilla
/// runs `Panda.tick`.
pub fn panda_pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    panda_worried_sit(server, eid);
    panda_handle_eating(server, eid);
    panda_tick_unhappy(server, eid);
    panda_breed_unhappy(server, eid);
    panda_tick_sneeze(server, eid);
}

/// `if (this.isWorried()) { if (this.level().isThundering() && !this.isInWater()) { this.sit(true);
/// this.eat(false); } else if (!this.isEating()) { this.sit(false); } }` (`Panda`):
/// `sit` is flag bit 8 and `eat(false)` is `EAT_COUNTER = 0`.
fn panda_worried_sit(server: &mut beichen_state::ServerState, eid: i32) {
    let (worried, eat_counter, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Panda { main_gene, hidden_gene, eat_counter, .. } = &mob.variant else {
            return;
        };
        (panda_worried(*main_gene, *hidden_gene), *eat_counter, e.level)
    };
    if !worried {
        return;
    }
    let thundering = {
        let world = &server.level(level).world;
        world.weather.thundering
    };
    let in_water = {
        let Some(e) = server.entity_of(eid) else { return };
        let world = &server.level(level).world;
        let getter = beichen_player::entity::store::PhysicsWorld { world };
        mc_physics::fluid::is_in_water(beichen_gameplay_world::vehicle::entity_aabb_of(e.kind, e.pos), &getter)
    };
    let (sit, eat) = if thundering && !in_water {
        (Some(true), Some(0))
    } else if eat_counter == 0 {
        (Some(false), None)
    } else {
        (None, None)
    };
    if sit.is_none() && eat.is_none() {
        return;
    }
    let flags_before = server.entity_of(eid).and_then(|e| e.meta_value_at(PANDA_META_FLAGS));
    let eat_before = server.entity_of(eid).and_then(|e| e.meta_value_at(PANDA_META_EAT_COUNTER));
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        let MobVariant::Panda { flags, eat_counter, .. } = &mut mob.variant else { return };
        match sit {
            Some(true) => *flags |= PANDA_FLAG_SIT,
            Some(false) => *flags &= !PANDA_FLAG_SIT,
            None => {}
        }
        if let Some(v) = eat {
            *eat_counter = v;
        }
        e.push_meta_if_changed(PANDA_META_FLAGS, flags_before);
        e.push_meta_if_changed(PANDA_META_EAT_COUNTER, eat_before);
    }
}

/// `Panda.handleEating` (`Panda`): the `EAT_COUNTER` machine. A sitting, un-scared panda
/// holding food starts eating on a 1-in-80 roll; a panda that stops sitting or drops the item stops
/// eating; while eating, the counter rises each tick, the eat sound plays every fifth tick and past 100
/// with ground food in hand the item is eaten, the panda sits down and the counter clears.
/// `addEatingParticles` advances `this.random` on the server too, so its draws are
/// reproduced here to keep the stream aligned; the particles themselves are client-rendered.
fn panda_handle_eating(server: &mut beichen_state::ServerState, eid: i32) {
    let (sitting, worried, eat_counter) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Panda { main_gene, hidden_gene, flags, eat_counter, .. } = &mob.variant else {
            return;
        };
        (
            *flags & PANDA_FLAG_SIT != 0,
            panda_worried(*main_gene, *hidden_gene),
            *eat_counter,
        )
    };
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let thundering = server.level(level).world.weather.thundering;
    let scared = worried && thundering;
    let held = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].clone(),
        _ => return,
    };
    let holding = !held.is_empty();
    let ground_food = !held.is_empty()
        && mc_data::tags::item_contains("panda_eats_from_ground", held.item.0);

    enum Step {
        Idle,
        Finish,
    }
    // All of the machine's randomness is `this.random` — the panda's own stream — in vanilla's order:
    // the start roll, then `addEatingParticles`' sound/particle draws, then the stop roll.
    let (step, counter, sound) =
        crate::entities::with_entity_random(server, eid, |_, rng| {
            let mut counter = eat_counter;
            if counter == 0 && sitting && !scared && holding {
                if rng.next_int(80) == 1 {
                    counter = 1; // `eat(true)`
                }
            } else if !holding || !sitting {
                counter = 0; // `eat(false)`
            }
            if counter == 0 {
                return (Step::Idle, counter, None);
            }
            // `addEatingParticles`: every fifth tick the eat sound, whose volume is
            // `0.5 + 0.5 * nextInt(2)` and pitch `(nextFloat() - nextFloat()) * 0.2 + 1`; then six
            // item particles of six float draws each (velocity and position). All from `this.random`.
            let mut sound = None;
            if counter % 5 == 0 {
                let volume = 0.5 + 0.5 * rng.next_int(2) as f32;
                let pitch = (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0;
                sound = Some((volume, pitch));
                if holding {
                    for _ in 0..6 {
                        for _ in 0..6 {
                            let _ = rng.next_f32();
                        }
                    }
                }
            }
            if counter > 80 && rng.next_int(20) == 1 {
                if counter > 100 && ground_food {
                    return (Step::Finish, 0, None);
                }
                // `this.eat(false); return;` — the tick's sound still plays.
                return (Step::Idle, 0, sound);
            }
            (Step::Idle, counter + 1, sound)
        });

    let flags_before = server.entity_of(eid).and_then(|e| e.meta_value_at(PANDA_META_FLAGS));
    let eat_before = server.entity_of(eid).and_then(|e| e.meta_value_at(PANDA_META_EAT_COUNTER));
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        let MobVariant::Panda { flags, eat_counter: stored, .. } = &mut mob.variant else { return };
        *stored = counter;
        if matches!(step, Step::Finish) {
            // `setItemSlot(MAINHAND, EMPTY); gameEvent(EAT); this.sit(false)`.
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] =
                beichen_player::entity::living::empty_stack();
            *flags &= !PANDA_FLAG_SIT;
        }
        e.push_meta_if_changed(PANDA_META_EAT_COUNTER, eat_before);
        e.push_meta_if_changed(PANDA_META_FLAGS, flags_before);
    }
    if let Some((volume, pitch)) = sound {
        interact::play_mob_sound(server, eid, "minecraft:entity.panda.eat", volume, pitch);
    }
}

/// `Panda.tick`'s unhappy counter (`Panda`): while it runs, the panda faces its target,
/// plays `PANDA_CANT_BREED` at 29 and 14 and counts down one per tick.
fn panda_tick_unhappy(server: &mut beichen_state::ServerState, eid: i32) {
    let counter = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Panda { unhappy_counter, .. } = &mob.variant else { return };
        *unhappy_counter
    };
    if counter <= 0 {
        return;
    }
    if counter == 29 || counter == 14 {
        interact::play_mob_sound_default(server, eid, "minecraft:entity.panda.cant_breed");
    }
    let before = server.entity_of(eid).and_then(|e| e.meta_value_at(PANDA_META_UNHAPPY_COUNTER));
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        let MobVariant::Panda { unhappy_counter, .. } = &mut mob.variant else { return };
        *unhappy_counter = counter - 1;
        e.push_meta_if_changed(PANDA_META_UNHAPPY_COUNTER, before);
    }
}

/// `Panda.PandaBreedGoal.canUse`'s unhappy branch (`Panda`): a panda that is in love with a
/// partner in reach, has no bamboo under it, and whose 600-tick cooldown has run out raises
/// `UNHAPPY_COUNTER` to 32. Vanilla keeps the branch in the breed goal (the `BreedGoal.canUse` half is
/// `crates/ai`'s shared `BreedGoal`); ours runs here, where the block scan is available.
fn panda_breed_unhappy(server: &mut beichen_state::ServerState, eid: i32) {
    let (in_love, unhappy, cooldown, level) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Panda { unhappy_counter, unhappy_cooldown, .. } = &mob.variant else { return };
        (mob.in_love > 0, *unhappy_counter, *unhappy_cooldown, e.level)
    };
    if !in_love || unhappy != 0 {
        return;
    }
    let Some(pos) = server.entity_of(eid).map(|e| e.pos) else { return };
    let has_partner = server.level(level).entities.iter().any(|other| {
        other.eid != eid
            && !other.removed
            && matches!(&other.data, EntData::Mob(m)
                if m.in_love > 0 && m.age >= 0 && matches!(m.variant, MobVariant::Panda { .. }))
            && (other.pos.x - pos.x).powi(2) + (other.pos.y - pos.y).powi(2) + (other.pos.z - pos.z).powi(2) <= 64.0
    });
    if !has_partner || panda_can_find_bamboo(server, level, pos) {
        return;
    }
    let tick = server.entity_of(eid).map(|e| e.tick_count()).unwrap_or(0) as i64;
    if cooldown > tick {
        return;
    }
    let before = server.entity_of(eid).and_then(|e| e.meta_value_at(PANDA_META_UNHAPPY_COUNTER));
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        let MobVariant::Panda { unhappy_counter, unhappy_cooldown, .. } = &mut mob.variant else { return };
        *unhappy_counter = 32;
        *unhappy_cooldown = tick + 600;
        e.push_meta_if_changed(PANDA_META_UNHAPPY_COUNTER, before);
    }
}

/// `Panda.PandaBreedGoal.canFindBamboo` (`Panda`): a bamboo block in the panda's own
/// 0..3 y-offset, 0..8 radius spiral.
fn panda_can_find_bamboo(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, feet: mc_data::math::Vec3) -> bool {
    let base = mc_data::math::BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    let world = &server.level(level).world;
    for y_off in 0..3 {
        for r in 0..8 {
            let mut x = 0i32;
            while x <= r {
                let mut z = if x < r && x > -r { r } else { 0 };
                while z <= r {
                    let pos = mc_data::math::BlockPos::new(base.x + x, base.y + y_off, base.z + z);
                    if world.block_state(pos).block().name() == "minecraft:bamboo" {
                        return true;
                    }
                    z = if z > 0 { -z } else { 1 - z };
                }
                x = if x > 0 { -x } else { 1 - x };
            }
        }
    }
    false
}

/// `Panda.aiStep`'s sneeze counter (`Panda`): while `SNEEZE` is set, the counter rises each
/// tick. The first tick plays `PANDA_PRE_SNEEZE`; past 20 the sneeze ends (`sneeze(false)`) and
/// `afterSneeze` runs.
fn panda_tick_sneeze(server: &mut beichen_state::ServerState, eid: i32) {
    enum Step {
        Count,
        PreSneeze,
        Finish,
    }
    let step = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let MobVariant::Panda { flags, sneeze_counter, .. } = &mut mob.variant else { return };
        if *flags & PANDA_FLAG_SNEEZE == 0 {
            return;
        }
        *sneeze_counter += 1;
        let step = if *sneeze_counter > 20 {
            *flags &= !PANDA_FLAG_SNEEZE;
            *sneeze_counter = 0;
            Step::Finish
        } else if *sneeze_counter == 1 {
            Step::PreSneeze
        } else {
            Step::Count
        };
        let (flags, counter) = (*flags, *sneeze_counter);
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            PANDA_META_FLAGS,
            mc_protocol::metadata::EntityDataValue::Byte(flags as i8),
        ));
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            PANDA_META_SNEEZE_COUNTER,
            mc_protocol::metadata::EntityDataValue::Int(counter),
        ));
        step
    };
    match step {
        Step::Count => {}
        Step::PreSneeze => interact::play_mob_sound_default(server, eid, "minecraft:entity.panda.pre_sneeze"),
        Step::Finish => panda_after_sneeze(server, eid),
    }
}

/// `Panda.afterSneeze` (`Panda`): the sneeze sound, then every adult panda within 10 blocks
/// (this one included) that is on the ground and can act jumps, then the `gameplay/panda_sneeze` gift
/// when MOB_DROPS is on. The `SNEEZE` particle is `Level.addParticle`, which only the client renders, so
/// the server sends none.
fn panda_after_sneeze(server: &mut beichen_state::ServerState, eid: i32) {
    interact::play_mob_sound_default(server, eid, "minecraft:entity.panda.sneeze");
    if let Some(level) = server.entity_of(eid).map(|e| e.level) {
        let Some(own) = panda_box(server, eid, 10.0) else { return };
        let jumpers: Vec<i32> = server
            .level(level)
            .entities
            .iter()
            .filter(|e| !e.removed)
            .filter(|e| match &e.data {
                EntData::Mob(m) => {
                    matches!(m.variant, MobVariant::Panda { flags, .. } if flags & PANDA_FLAG_BLOCKING == 0)
                        && m.age >= 0
                        && e.on_ground
                }
                _ => false,
            })
            .map(|e| e.eid)
            .filter(|&other| panda_box(server, other, 10.0).is_some_and(|b| b.intersects(&own)))
            .collect();
        for jumper in jumpers {
            jump_from_ground(server, jumper);
        }
    }
    if beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::MOB_DROPS) {
        crate::mobs::drop_gift_loot(server, eid, "minecraft:gameplay/panda_sneeze");
    }
}

/// The panda's bounding box inflated by `grow` on every side (`getBoundingBox().inflate(10)`).
fn panda_box(server: &beichen_state::ServerState, eid: i32, grow: f64) -> Option<mc_data::math::Aabb> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let (w, h) = mob.dims();
    let (hw, h) = (w as f64 / 2.0, h as f64);
    let feet_y = e.pos.y - h / 2.0;
    Some(mc_data::math::Aabb::new(
        e.pos.x - hw - grow,
        feet_y - grow,
        e.pos.z - hw - grow,
        e.pos.x + hw + grow,
        feet_y + h + grow,
        e.pos.z + hw + grow,
    ))
}

/// `LivingEntity.jumpFromGround` (`LivingEntity`): the upward velocity becomes the jump
/// power, `0.42` times the block jump factor (1.0 here) plus the jump-boost term.
fn jump_from_ground(server: &mut beichen_state::ServerState, eid: i32) {
    let power = 0.42 + crate::mobs::goat::jump_boost_power(server, eid);
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel.y = power;
    }
}

/// `X.mobInteract(player, hand)` for the family.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> InteractionResult {
    let Some(name) = interact::mob_name(server, eid) else {
        return InteractionResult::Pass;
    };
    match name {
        "minecraft:goat" => {
            // `Goat.mobInteract` (`Goat`): bucket → milk (the
            // screaming variant has its own sound).
            let screaming = matches!(
                interact::mob_ref(server, eid).map(|m| &m.variant),
                Some(MobVariant::Goat { screaming: true, .. })
            );
            let milk_sound = if screaming {
                "minecraft:entity.goat.screaming.milk"
            } else {
                "minecraft:entity.goat.milk"
            };
            if goat_milk(server, player_id, eid, hand, milk_sound) {
                return InteractionResult::Success;
            }
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:goat_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            if interact::try_golden_dandelion(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            InteractionResult::Pass
        }
        "minecraft:frog" => {
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:frog_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            InteractionResult::Pass
        }
        "minecraft:axolotl" => {
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:axolotl_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            InteractionResult::Pass
        }
        // `Armadillo.mobInteract` (`Armadillo`): brush → scute.
        "minecraft:armadillo" => {
            let stack = interact::held_stack(server, player_id, hand);
            if stack.item.name() == "minecraft:brush" && brush_scute(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:armadillo_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            InteractionResult::Pass
        }
        "minecraft:turtle" => {
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:turtle_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            if interact::try_golden_dandelion(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            InteractionResult::Pass
        }
        // `PolarBear.isFood` returns false and there is no `mobInteract`
        // override (`PolarBear`).
        "minecraft:polar_bear" => InteractionResult::Pass,
        // `Panda.mobInteract` (`Panda`) — the feed subset: a
        // baby ages up, an adult falls in love (the sit/bamboo-holding flow
        // is not modelled).
        "minecraft:panda" => {
            if interact::held_is_in_tag(server, player_id, hand, "minecraft:panda_food") {
                if let Some(r) = interact::feed_animal(server, player_id, eid, hand, None) {
                    return r;
                }
            }
            if interact::try_golden_dandelion(server, player_id, eid, hand) {
                return InteractionResult::Success;
            }
            InteractionResult::Pass
        }
        _ => InteractionResult::Pass,
    }
}

/// `Goat.mobInteract` (`Goat`):
/// an adult fills one bucket through the shared stack-preserving result path.
fn goat_milk(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8, sound: &str) -> bool {
    let stack = interact::held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:bucket" {
        return false;
    }
    let ok = matches!(
        interact::mob_ref(server, eid).map(|m| (&m.variant, m.age)),
        Some((MobVariant::Goat { .. }, age)) if age >= 0
    );
    if !ok {
        return false;
    }
    interact::play_mob_sound_default(server, eid, sound);
    if let Some(item) = Item::from_name("minecraft:milk_bucket") {
        beichen_gameplay_world::cauldron::create_filled_result(
            server,
            player_id,
            hand,
            mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
        );
    }
    true
}

/// `Armadillo.brushOffScute` (`Armadillo:...`) — a non-baby armadillo
/// drops one scute to a brush stroke (gift table `gameplay/armadillo_shed`).
fn brush_scute(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    brush_armadillo(server, eid, Some((player_id, hand)))
}

/// `Armadillo.brushOffScute` (`Armadillo`) with the `mobInteract` hurt (16 durability) when a
/// player brushes (`user`). Not for a baby. The `ARMADILLO_BRUSH` table is one `armadillo_scute` (exactly one roll,
/// `VanillaEntityInteractLoot`), dropped at the armadillo's feet (`spawnAtLocation`), then the
/// `ARMADILLO_BRUSH` sound and `ENTITY_INTERACT` at the armadillo.
pub fn brush_armadillo(server: &mut beichen_state::ServerState, eid: i32, user: Option<(i32, u8)>) -> bool {
    let (adult, alive) = match interact::mob_ref(server, eid) {
        Some(m) => (m.age >= 0, !m.living.dead && m.living.health > 0.0),
        None => return false,
    };
    if !adult || !alive {
        return false;
    }
    let Some(item) = Item::from_name("minecraft:armadillo_scute") else { return false };
    if let Some(feet) = interact::feet_pos(server, eid) {
        let level = server.entity_level(eid);
        // `Armadillo.brushOffScute` → `dropFromEntityInteractLootTable(..., this::spawnAtLocation)`
        // (`Armadillo`): `spawnAtLocation` at the feet.
        crate::entities::spawn_at_location_offset(
            server,
            eid,
            level,
            feet,
            0.0,
            mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
        );
    }
    interact::play_mob_sound_default(server, eid, "minecraft:entity.armadillo.brush");
    if let Some(feet) = interact::feet_pos(server, eid) {
        let level = server.entity_level(eid);
        let source = user.map(|(pid, _)| pid);
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::ENTITY_INTERACT,
            mc_data::math::BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32),
            beichen_world::game_event::GameEventCtx::of_source(source),
        );
    }
    if let Some((player_id, hand)) = user {
        beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 16);
    }
    true
}

/// `X.getBreedOffspring` type for the family (`EntityType.<X>` per type;
/// `Bat` does not breed).
pub fn offspring_type(name: &str) -> Option<&'static str> {
    match name {
        "minecraft:goat" => Some("minecraft:goat"),
        "minecraft:frog" => Some("minecraft:frog"),
        "minecraft:axolotl" => Some("minecraft:axolotl"),
        "minecraft:armadillo" => Some("minecraft:armadillo"),
        "minecraft:turtle" => Some("minecraft:turtle"),
        "minecraft:polar_bear" => Some("minecraft:polar_bear"),
        "minecraft:panda" => Some("minecraft:panda"),
        // `Hoglin.getBreedOffspring` (`Hoglin`), `Strider` (`Strider`), `Bee` (`Bee`),
        // `Sniffer` (`Sniffer`), `HappyGhast` (`HappyGhast`): each creates its own type.
        "minecraft:hoglin" => Some("minecraft:hoglin"),
        "minecraft:strider" => Some("minecraft:strider"),
        "minecraft:bee" => Some("minecraft:bee"),
        "minecraft:sniffer" => Some("minecraft:sniffer"),
        "minecraft:happy_ghast" => Some("minecraft:happy_ghast"),
        _ => None,
    }
}
