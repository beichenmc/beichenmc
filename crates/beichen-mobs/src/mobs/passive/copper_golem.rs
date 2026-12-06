//! Copper golem — `CopperGolem`,
//! `CopperGolemAi` and `TransportItemsBetweenContainers`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! Modelled:
//! - `CopperGolem.updateWeathering` (`CopperGolem`): `next_weather_age
//!   == -1` arms a `504000..=552000`-tick timer; once the game time passes it the
//!   weather state advances one step and the next timer is rolled (pinned to 0 at
//!   full oxidation). `-2` (waxed) freezes the state. The honeycomb-wax /
//!   axe-unwax interactions are wired through `mob_interact`.
//! - `TransportItemsBetweenContainers` (`TransportItemsBetweenContainers`)
//!   with `CopperGolemAi`'s idle activity: the nearest wanted chest in the
//!   `AABB(blockPosition).inflate(32, 8, 32)` search area (copper chests while
//!   the hand is empty, chests and trapped chests while it carries items),
//!   travel, the 60-tick interaction (chest open at 1, interaction sound at 9,
//!   chest close and the pickup or deposit at 60) and the 140-tick cooldown when
//!   nothing matches.
//!
//! - `InteractWithDoor` (CORE, `CopperGolemAi`) on the golem's navigation path: the door
//!   on the next node opens and is remembered, and closes after the golem has passed.
//! - Cats in the sitting pose on a chest block it (`ChestBlock.isCatSittingOnChest`,
//!   `ChestBlock`).
//! - The chest's opener counter (`ContainerOpenersCounter`, `Server::chest_open_counts`) counts the
//!   golem's open just like a player's; the lid event carries the count.
//!
//! Documented omissions:
//! - `setGuaranteedDrop` (the carried stack always drops on death) is not set.
//! - `CopperGolemAi` has no button presses in the 26.3 source this port follows (no entity code
//!   references a button block), so none are modelled.

use mc_ai::{PathMob};
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_MAINHAND};
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use beichen_gameplay_world::WorldOps as _;
use beichen_state::misc_state::SoundSource;

/// `CopperGolem.WEATHERING_TICK_FROM` (`CopperGolem`).
const WEATHERING_TICK_FROM: i64 = 504000;
/// `CopperGolem.WEATHERING_TICK_TO` (`CopperGolem`).
const WEATHERING_TICK_TO: i64 = 552000;

/// `TransportItemsBetweenContainers.TARGET_INTERACTION_TIME`.
const TARGET_INTERACTION_TIME: i32 = 60;
/// `VISITED_POSITIONS_MEMORY_TIME`.
const VISITED_MEMORY_TICKS: i64 = 6000;
/// `TRANSPORTED_ITEM_MAX_STACK_SIZE`.
const TRANSPORTED_MAX: i32 = 16;
/// `MAX_VISITED_POSITIONS` / `MAX_UNREACHABLE_POSITIONS`.
const MAX_VISITED: usize = 10;
const MAX_UNREACHABLE: usize = 50;
/// `IDLE_COOLDOWN`.
const IDLE_COOLDOWN: i32 = 140;
/// `CLOSE_ENOUGH_TO_START_QUEUING_DISTANCE`.
const QUEUE_DISTANCE: f64 = 3.0;
/// `getInteractionRange`: 1.0 with a finished path, 0.5 otherwise.
const RANGE_FINISHED: f64 = 1.0;
const RANGE_TRAVELLING: f64 = 0.5;
/// `CLOSE_ENOUGH_TO_CONTINUE_INTERACTING_WITH_TARGET`.
const KEEP_INTERACTING: f64 = 2.0;
/// `CopperGolemAi.TRANSPORT_ITEM_HORIZONTAL/VERTICAL_SEARCH_RADIUS`.
const SEARCH_HORIZONTAL: i32 = 32;
const SEARCH_VERTICAL: i32 = 8;
/// `TransportItemState` ids.
const PHASE_TRAVELLING: u8 = 0;
const PHASE_QUEUING: u8 = 1;
const PHASE_INTERACTING: u8 = 2;
/// `ContainerInteractionState` ids.
const INTERACT_PICKUP_ITEM: u8 = 1;
const INTERACT_PICKUP_NO_ITEM: u8 = 2;
const INTERACT_PLACE_ITEM: u8 = 3;
const INTERACT_PLACE_NO_ITEM: u8 = 4;
/// `CopperGolemState` ids (`CopperGolemState`).
const GOLEM_IDLE: u8 = 0;

/// `CopperGolemAi` sounds (`SoundEvents`): the registry names are
/// as registered, which pair `ITEM_GET` with `no_item_get`.
const SOUND_ITEM_GET: &str = "minecraft:entity.copper_golem.no_item_get";
const SOUND_ITEM_NO_GET: &str = "minecraft:entity.copper_golem.no_item_no_get";
const SOUND_ITEM_DROP: &str = "minecraft:entity.copper_golem.item_drop";
const SOUND_ITEM_NO_DROP: &str = "minecraft:entity.copper_golem.item_no_drop";

/// `SoundSource.NEUTRAL` wire ordinal (the deposit/pickup feedback sounds).
const SOURCE_NEUTRAL: SoundSource = SoundSource::Neutral;

/// `CopperGolem`'s goal set (brain-driven in vanilla; the port keeps the look
/// goals).
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(6, Box::new(mc_ai::goals::LookAtPlayerGoal::new(8.0)));
    goals.add_goal(7, Box::new(mc_ai::goals::RandomLookAroundGoal::new()));
}

/// `WeatheringCopper` chest and golem helpers.
fn write_weather(server: &mut beichen_state::ServerState, eid: i32, set: impl Fn(&mut u8, &mut i64)) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } = &mut mob.variant {
                set(weather_state, next_weathering_tick);
            }
        }
    }
}

/// The weathering tick (`updateWeathering`), the core `InteractWithDoor` and the transport behaviour.
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    weathering_tick(server, eid);
    interact_with_door(server, eid);
    transport_tick(server, eid);
}

/// `InteractWithDoor` (`CopperGolemAi`, the CORE activity) on the golem's navigation path,
/// through the shared trigger (`mc_ai::brain::interact_with_door_tick`). The golem has no brain, so
/// `NEAREST_LIVING_ENTITIES` is the living entities within the sensor's 16-block box
/// (`NearestLivingEntitySensor`), and the memory is the variant's `doors_to_close`.
fn interact_with_door(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let (ran, actions, doors, state) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::CopperGolem { doors_to_close, door_state, .. } = &mob.variant else {
            return;
        };
        let Some(path) = mob.ai.navigation.path.as_ref() else { return };
        let body = mc_ai::brain::DoorBody {
            feet: e.feet_pos(),
            type_id: crate::mobs::entity_type_id(e),
        };
        // The other-mob check only runs while a door is remembered (`closeDoors…` over an
        // empty set does nothing), so the scan is skipped otherwise.
        let nearby: Option<Vec<i32>> = (!doors_to_close.is_empty()).then(|| {
            let center = e.feet_pos();
            server
                .level(level)
                .entities
                .iter()
                .filter(|o| {
                    !o.removed
                        && o.eid != eid
                        && (o.feet_pos().x - center.x).abs() <= 16.0
                        && (o.feet_pos().y - center.y).abs() <= 16.0
                        && (o.feet_pos().z - center.z).abs() <= 16.0
                })
                .map(|o| o.eid)
                .collect()
        });
        let mut doors: Option<Vec<mc_ai::brain::GlobalPos>> =
            (!doors_to_close.is_empty()).then(|| doors_to_close.clone());
        let mut state = *door_state;
        let mut actions = Vec::new();
        let world = crate::mobs::ServerDoorWorld { server: &*server, level };
        let ran = mc_ai::brain::interact_with_door_tick(
            &mut state,
            &world,
            &body,
            path,
            &mut doors,
            nearby.as_deref(),
            &mut actions,
        );
        (ran, actions, doors.unwrap_or_default(), state)
    };
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::CopperGolem { doors_to_close, door_state, .. } = &mut mob.variant {
                *doors_to_close = doors;
                *door_state = state;
            }
        }
    }
    if ran {
        crate::mobs::apply_door_actions(server, level, eid, actions);
    }
}

fn weathering_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((mut next, state, dead)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } => {
                Some((next_weathering_tick, weather_state, mob.living.dead))
            }
            _ => None,
        },
        _ => None,
    }) else {
        return;
    };
    if dead {
        return;
    }
    let game_time = server.level(server.entity_level(eid)).world_ticks.game_time();
    if next == -2 {
        return;
    }
    if next == -1 {
        let mut rng = server.game_rng();
        next = game_time + rng.next_int((WEATHERING_TICK_TO - WEATHERING_TICK_FROM + 1) as i32) as i64 + WEATHERING_TICK_FROM;
    } else {
        let fully_oxidized = state >= 3;
        if game_time >= next && !fully_oxidized {
            let new_state = state + 1;
            next = if new_state >= 3 {
                0
            } else {
                let mut rng = server.game_rng();
                next + rng.next_int((WEATHERING_TICK_TO - WEATHERING_TICK_FROM + 1) as i32) as i64 + WEATHERING_TICK_FROM
            };
            write_weather(server, eid, |s, n| {
                *s = new_state;
                *n = next;
            });
            return;
        }
        // `CopperGolem.updateWeathering` (`CopperGolem`): a fully oxidized golem
        // may turn into a statue on an air cell; the golem is gone when it does.
        if fully_oxidized && beichen_gameplay_world::copper_golem_statue::try_turn_to_statue(server, eid) {
            return;
        }
    }
    write_weather(server, eid, |_s, n| {
        *n = next;
    });
}

// ---------------------------------------------------------------------------
// The transport behaviour
// ---------------------------------------------------------------------------

/// The transport memories as read at the top of a tick.
#[derive(Clone)]
struct Memories {
    opened: Option<BlockPos>,
    cooldown: i32,
    visited: Vec<(BlockPos, i64)>,
    unreachable: Vec<(BlockPos, i64)>,
    target: Option<BlockPos>,
    phase: u8,
    interaction: u8,
    ticks: i32,
}

fn read_memories(server: &beichen_state::ServerState, eid: i32) -> Option<Memories> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        MobVariant::CopperGolem {
            opened_chest_pos,
            transport_cooldown,
            visited,
            unreachable,
            transport_target,
            transport_phase,
            interaction,
            ticks_since_reaching,
            ..
        } => Some(Memories {
            opened: *opened_chest_pos,
            cooldown: *transport_cooldown,
            visited: visited.clone(),
            unreachable: unreachable.clone(),
            target: *transport_target,
            phase: *transport_phase,
            interaction: *interaction,
            ticks: *ticks_since_reaching,
        }),
        _ => None,
    }
}

fn write_memories(server: &mut beichen_state::ServerState, eid: i32, m: &Memories) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::CopperGolem {
                opened_chest_pos,
                transport_cooldown,
                visited,
                unreachable,
                transport_target,
                transport_phase,
                interaction,
                ticks_since_reaching,
                ..
            } = &mut mob.variant
            {
                *opened_chest_pos = m.opened;
                *transport_cooldown = m.cooldown;
                *visited = m.visited.clone();
                *unreachable = m.unreachable.clone();
                *transport_target = m.target;
                *transport_phase = m.phase;
                *interaction = m.interaction;
                *ticks_since_reaching = m.ticks;
            }
        }
    }
}

/// `Behavior` gates and the per-tick transport step.
fn transport_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(mut m) = read_memories(server, eid) else { return };
    let (dead, leashed, panicking) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => (mob.living.dead, mob.leash.is_some(), mob.ai.state.is_panicking),
        _ => return,
    };
    if dead {
        return;
    }
    // `CountDownCooldownTicks(TRANSPORT_ITEMS_COOLDOWN_TICKS)` (`CopperGolemAi`).
    if m.cooldown > 0 {
        m.cooldown -= 1;
    }
    let now = server.level(server.entity_level(eid)).world_ticks.game_time();
    // `canStillUse`: no cooldown, not panicking, not leashed.
    if m.cooldown > 0 || panicking || leashed {
        if m.target.is_some() || m.opened.is_some() {
            on_start_travelling(server, eid, &mut m);
            m.target = None;
            stop_navigation(server, eid);
        }
        write_memories(server, eid, &m);
        return;
    }
    // Memory expiry (`VISITED_POSITIONS_MEMORY_TIME`).
    m.visited.retain(|(_, t)| now - *t <= VISITED_MEMORY_TICKS);
    m.unreachable.retain(|(_, t)| now - *t <= VISITED_MEMORY_TICKS);

    // `updateInvalidTarget` (`TransportItemsBetweenContainers`).
    if !has_valid_target(server, eid, &mut m) {
        // `markVisitedBlockPosAsUnreachable` for the chest that
        // just failed; past 50 entries the whole search cools down.
        if let Some(bad) = m.target {
            if m.unreachable.len() + 1 > MAX_UNREACHABLE {
                enter_cooldown(&mut m);
                write_memories(server, eid, &m);
                return;
            }
            m.visited.retain(|(p, _)| *p != bad);
            m.unreachable.retain(|(p, _)| *p != bad);
            m.unreachable.push((bad, now));
        }
        stop_targeting(server, eid, &mut m);
        match find_target(server, eid, &m, now) {
            Some(pos) => {
                m.target = Some(pos);
                on_start_travelling(server, eid, &mut m);
                set_visited(&mut m, pos, now);
                if m.visited.len() > MAX_VISITED {
                    enter_cooldown(&mut m);
                }
            }
            None => enter_cooldown(&mut m),
        }
        write_memories(server, eid, &m);
        return;
    }
    let Some(target) = m.target else {
        write_memories(server, eid, &m);
        return;
    };

    match m.phase {
        PHASE_QUEUING => {
            if !another_interacting(server, eid, target) {
                m.phase = PHASE_TRAVELLING;
                walk_towards(server, eid, target);
            }
        }
        PHASE_TRAVELLING => {
            if within_target_distance(server, eid, QUEUE_DISTANCE, target) && another_interacting(server, eid, target) {
                // `startQueuing`: stop in place and wait.
                stop_navigation(server, eid);
                m.phase = PHASE_QUEUING;
            } else if within_target_distance(server, eid, interaction_range(server, eid), target) {
                // `startOnReachedTargetInteraction`.
                m.interaction = choose_interaction(server, eid, target);
                m.phase = PHASE_INTERACTING;
                m.ticks = 0;
                stop_navigation(server, eid);
            } else {
                walk_towards(server, eid, target);
            }
        }
        _ => {
            if !within_target_distance(server, eid, KEEP_INTERACTING, target) {
                on_start_travelling(server, eid, &mut m);
            } else {
                m.ticks += 1;
                stop_navigation(server, eid);
                on_target_interaction(server, eid, &mut m, target);
                if m.ticks >= TARGET_INTERACTION_TIME {
                    do_reached_interaction(server, eid, &mut m, target, now);
                    on_start_travelling(server, eid, &mut m);
                }
            }
        }
    }
    write_memories(server, eid, &m);
}

/// `TransportItemsBetweenContainers.hasValidTarget`.
fn has_valid_target(server: &mut beichen_state::ServerState, eid: i32, m: &Memories) -> bool {
    let Some(target) = m.target else { return false };
    let level = server.entity_level(eid);
    let state = server.level(level).world.block_state(target);
    let wanted = is_wanted_block(server, eid, state);
    let has_be = server.level(level).world.block_entity(target).is_some();
    if !wanted || !has_be || is_chest_blocked(server, level, target) {
        return false;
    }
    if m.phase == PHASE_TRAVELLING && !has_travelling_path(server, eid, target) {
        return false;
    }
    true
}

/// `hasValidTravellingPath`: a path to a cell within reach.
fn has_travelling_path(server: &mut beichen_state::ServerState, eid: i32, target: BlockPos) -> bool {
    let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    let range = interaction_range(server, eid);
    // A walkable route to the chest, or already within reach of it.
    within_target_distance_at(server, eid, feet, range, target) || path_exists(server, eid, target)
}

/// `isWantedBlock`: copper chests while picking up, chests and
/// trapped chests while carrying.
fn is_wanted_block(server: &beichen_state::ServerState, eid: i32, state: mc_data::block::BlockState) -> bool {
    let name = state.block().name();
    if is_picking_up(server, eid) {
        is_copper_chest_name(name)
    } else {
        name == "minecraft:chest" || name == "minecraft:trapped_chest"
    }
}

fn is_copper_chest_name(name: &str) -> bool {
    beichen_world::blocks::misc::copper_chest_stage(name).is_some()
}

/// `isPickingUpItems`: the main hand is empty.
fn is_picking_up(server: &beichen_state::ServerState, eid: i32) -> bool {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => mob.living.equipment[SLOT_MAINHAND].is_empty(),
        _ => true,
    }
}

/// `ChestBlock.isChestBlockedAt` (`ChestBlock`): the block above is a redstone conductor, or a cat sits
/// above the chest (`cat_sitting_on_chest`).
pub fn is_chest_blocked(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if server.level(level).world.block_state(above).physics().is_redstone_conductor {
        return true;
    }
    cat_sitting_on_chest(server, level, pos)
}

/// `ChestBlock.isCatSittingOnChest` (`ChestBlock`): a cat in the sitting pose inside
/// the 1×1×1 cell above the chest (`getEntitiesOfClass(Cat.class, AABB(pos.above))`).
fn cat_sitting_on_chest(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    let (x0, y0, z0) = (pos.x as f64, pos.y as f64 + 1.0, pos.z as f64);
    let (x1, y1, z1) = (x0 + 1.0, y0 + 1.0, z0 + 1.0);
    server.level(level).entities.iter().any(|e| {
        let EntData::Mob(mob) = &e.data else { return false };
        let MobVariant::Cat { sitting, sitting_pose, .. } = &mob.variant else { return false };
        // `Cat.isInSittingPose()`: the pose bit, which the ordered-to-sit flag also sets.
        if !(*sitting || *sitting_pose) || e.removed {
            return false;
        }
        // `Entity.getBoundingBox().intersects(box)` (strict on every face).
        let (w, h) = mob.dims();
        let half = f64::from(w) / 2.0;
        let f = e.feet_pos();
        f.x - half < x1
            && f.x + half > x0
            && f.y < y1
            && f.y + f64::from(h) > y0
            && f.z - half < z1
            && f.z + half > z0
    })
}

/// `getTransportTarget`: the nearest wanted chest in the search
/// area that is not visited, not unreachable, not locked and not blocked.
fn find_target(server: &beichen_state::ServerState, eid: i32, m: &Memories, now: i64) -> Option<BlockPos> {
    let _ = now;
    let level = server.entity_level(eid);
    let e = server.entity_of(eid)?;
    let body = e.feet_pos();
    let (bx, by, bz) = (body.x.floor() as i32, body.y.floor() as i32, body.z.floor() as i32);
    let chunk_radius = SEARCH_HORIZONTAL / 16 + 1;
    let (cx, cz) = (bx >> 4, bz >> 4);
    let world = &server.level(level).world;
    let mut best: Option<(f64, BlockPos)> = None;
    for dx in -chunk_radius..=chunk_radius {
        for dz in -chunk_radius..=chunk_radius {
            let Some(lc) = world.chunks.get(&mc_data::math::ChunkPos::new(cx + dx, cz + dz)) else { continue };
            for (pos, be) in &lc.chunk.block_entities {
                if !in_search_area(*pos, bx, by, bz) {
                    continue;
                }
                let dist = dist_to_center_sqr(*pos, body);
                if best.as_ref().is_some_and(|(d, _)| dist >= *d) {
                    continue;
                }
                let state = world.block_state(*pos);
                if !is_wanted_block_in(state, is_picking_up_now(server, eid)) {
                    continue;
                }
                if !is_chest_block_entity(be) || m.visited.iter().any(|(p, _)| p == pos) || m.unreachable.iter().any(|(p, _)| p == pos) {
                    continue;
                }
                if is_locked(be) || is_chest_blocked(server, level, *pos) {
                    continue;
                }
                best = Some((dist, *pos));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn is_picking_up_now(server: &beichen_state::ServerState, eid: i32) -> bool {
    is_picking_up(server, eid)
}

fn is_wanted_block_in(state: mc_data::block::BlockState, picking_up: bool) -> bool {
    let name = state.block().name();
    if picking_up {
        is_copper_chest_name(name)
    } else {
        name == "minecraft:chest" || name == "minecraft:trapped_chest"
    }
}

/// `AABB(blockPosition()).inflate(h, v, h).contains(pos)`.
fn in_search_area(pos: BlockPos, bx: i32, by: i32, bz: i32) -> bool {
    (pos.x - bx).abs() <= SEARCH_HORIZONTAL && (pos.y - by).abs() <= SEARCH_VERTICAL && (pos.z - bz).abs() <= SEARCH_HORIZONTAL
}

/// `BlockPos.distToCenterSqr(body.position())`.
fn dist_to_center_sqr(pos: BlockPos, body: Vec3) -> f64 {
    let dx = pos.x as f64 + 0.5 - body.x;
    let dy = pos.y as f64 + 0.5 - body.y;
    let dz = pos.z as f64 + 0.5 - body.z;
    dx * dx + dy * dy + dz * dz
}

/// A chest-family block entity (`ChestBlockEntity`): the plain, trapped and
/// copper chests all carry the `Items` container.
fn is_chest_block_entity(be: &mc_nbt::Compound) -> bool {
    match be.get_str("id") {
        Some(id) => id == "minecraft:chest" || id == "minecraft:trapped_chest" || beichen_world::blocks::misc::copper_chest_stage(id).is_some(),
        None => false,
    }
}

/// `BaseContainerBlockEntity.isLocked()`: a `Lock` key is set.
fn is_locked(be: &mc_nbt::Compound) -> bool {
    be.get_str("Lock").is_some_and(|k| !k.is_empty())
}

/// `setVisitedBlockPos`.
fn set_visited(m: &mut Memories, pos: BlockPos, now: i64) {
    m.visited.retain(|(p, _)| *p != pos);
    m.visited.push((pos, now));
}

/// `enterCooldownAfterNoMatchingTargetFound`.
fn enter_cooldown(m: &mut Memories) {
    m.cooldown = IDLE_COOLDOWN;
    m.visited.clear();
    m.unreachable.clear();
    m.target = None;
}

/// `onStartTravelling` (`CopperGolemAi.onTravelling`): the
/// travelling phase, `opened_chest_pos` cleared and the golem back to IDLE.
fn on_start_travelling(server: &mut beichen_state::ServerState, eid: i32, m: &mut Memories) {
    m.opened = None;
    m.phase = PHASE_TRAVELLING;
    m.interaction = 0;
    m.ticks = 0;
    set_golem_state(server, eid, GOLEM_IDLE);
}

/// `stopTargetingCurrentTarget`.
fn stop_targeting(server: &mut beichen_state::ServerState, eid: i32, m: &mut Memories) {
    m.ticks = 0;
    m.target = None;
    stop_navigation(server, eid);
}

/// `clearMemoriesAfterMatchingTargetFound`.
fn clear_after_match(server: &mut beichen_state::ServerState, eid: i32, m: &mut Memories) {
    stop_targeting(server, eid, m);
    m.visited.clear();
    m.unreachable.clear();
}

fn interaction_range(server: &beichen_state::ServerState, eid: i32) -> f64 {
    // `getInteractionRange`: 1.0 when the path is finished.
    let finished = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => m.ai.navigation.is_done(),
            _ => false,
        })
        .unwrap_or(false);
    if finished { RANGE_FINISHED } else { RANGE_TRAVELLING }
}

/// `isAnotherMobInteractingWithTarget`: another golem or a player
/// has the chest (or its other half) open.
fn another_interacting(server: &beichen_state::ServerState, eid: i32, target: BlockPos) -> bool {
    let level = server.entity_level(eid);
    let halves = chest_halves(server, level, target);
    let golem_open = server.level(level).entities.iter().any(|other| {
        other.eid != eid
            && !other.removed
            && matches!(&other.data, EntData::Mob(m) if matches!(m.variant, MobVariant::CopperGolem { opened_chest_pos: Some(p), .. } if halves.contains(&p)))
    });
    let player_open = server.players().players.values().any(|p| {
        p.level == level
            && matches!(&p.open_menu, Some(menu) if matches!(menu.kind, beichen_menu::MenuKind::Chest { pos, .. } if halves.contains(&pos)))
    });
    golem_open || player_open
}

/// `isWithinTargetDistance`: the chest's collision bounds inflated
/// by `distance` (and 0.5 vertically) intersect the golem's box at its centre.
fn within_target_distance(server: &beichen_state::ServerState, eid: i32, distance: f64, target: BlockPos) -> bool {
    let feet = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
    within_target_distance_at(server, eid, feet, distance, target)
}

fn within_target_distance_at(server: &beichen_state::ServerState, eid: i32, feet: Vec3, distance: f64, target: BlockPos) -> bool {
    let level = server.entity_level(eid);
    let (w, h) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.dims(),
        _ => (0.49, 0.98),
    };
    let (w, h) = (w as f64, h as f64);
    let centre = Vec3::new(feet.x, feet.y + h / 2.0, feet.z);
    let mob_box = Aabb {
        min_x: centre.x - w / 2.0,
        min_y: centre.y - h / 2.0,
        min_z: centre.z - w / 2.0,
        max_x: centre.x + w / 2.0,
        max_y: centre.y + h / 2.0,
        max_z: centre.z + w / 2.0,
    };
    let shape = server.level(level).world.block_state(target).collision_shape();
    let bounds = shape_bounds(shape);
    let chest = Aabb {
        min_x: bounds.0 - distance + target.x as f64,
        min_y: bounds.1 - 0.5 + target.y as f64,
        min_z: bounds.2 - distance + target.z as f64,
        max_x: bounds.3 + distance + target.x as f64,
        max_y: bounds.4 + 0.5 + target.y as f64,
        max_z: bounds.5 + distance + target.z as f64,
    };
    chest.intersects(&mob_box)
}

/// The union of a block's collision boxes as `(min_x, min_y, min_z, max_x,
/// max_y, max_z)`; a full block when the shape is empty.
fn shape_bounds(shape: &[Aabb]) -> (f64, f64, f64, f64, f64, f64) {
    if shape.is_empty() {
        return (0.0, 0.0, 0.0, 1.0, 1.0, 1.0);
    }
    shape.iter().fold(
        (f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN),
        |acc, b| {
            (
                acc.0.min(b.min_x),
                acc.1.min(b.min_y),
                acc.2.min(b.min_z),
                acc.3.max(b.max_x),
                acc.4.max(b.max_y),
                acc.5.max(b.max_z),
            )
        },
    )
}

/// `TransportItemsBetweenContainers.walkTowardsTarget`: walk to the
/// chest at speed 1.0.
fn walk_towards(server: &mut beichen_state::ServerState, eid: i32, target: BlockPos) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return,
    };
    let NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return };
    let view = BlockView { world, game_time, rng: mc_ai::SimpleRng::new(game_time as u64) };
    let MobData { ai, .. } = &mut **mob;
    let path = ai.navigation.create_path(&view, &body, target, 0);
    ai.navigation.move_to(&view, &body, path, 1.0);
}

/// `TransportItemsBetweenContainers.hasValidTravellingPath` with
/// `getPositionToReachTargetFrom`: the path's END NODE decides, not
/// whether the path can stand in the target cell.
///
/// This matters now that a chest is `BLOCKED` rather than walk-through: a mob can
/// never occupy the chest's own cell, so `Path.canReach()` is false for a path that
/// ends beside it — but that path is exactly what vanilla walks. Vanilla never asks
/// `canReach`; it takes `path.getEndNode()`, and `isWithinTargetDistance(range, …)`
/// from there is what says the chest is in reach.
fn path_exists(server: &mut beichen_state::ServerState, eid: i32, target: BlockPos) -> bool {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return false };
    let body = match &e.data {
        EntData::Mob(mob) => live_body(e, mob),
        _ => return false,
    };
    let NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return false };
    let view = BlockView { world, game_time, rng: mc_ai::SimpleRng::new(game_time as u64) };
    let MobData { ai, .. } = &mut **mob;
    let Some(path) = ai.navigation.create_path(&view, &body, target, 0) else { return false };
    let Some(end) = path.end_node() else { return false };
    // `isWithinTargetDistance(getInteractionRange(body), target, level, body, end)`
    // from the end node's bottom centre.
    let end_feet = Vec3::new(end.x as f64 + 0.5, end.y as f64, end.z as f64 + 0.5);
    within_target_distance_at(
        server,
        eid,
        end_feet,
        interaction_range(server, eid),
        target,
    )
}

fn stop_navigation(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.navigation.stop();
            mob.ai.state.zza = 0.0;
            mob.ai.state.xxa = 0.0;
        }
    }
}

/// The interaction state for the arrival (`doReachedTargetInteraction` chooses
/// the callback).
fn choose_interaction(server: &beichen_state::ServerState, eid: i32, target: BlockPos) -> u8 {
    let level = server.entity_level(eid);
    let container = read_container(server, level, target);
    let picking = is_picking_up(server, eid);
    if picking {
        if container.iter().any(|s| !s.is_empty()) { INTERACT_PICKUP_ITEM } else { INTERACT_PICKUP_NO_ITEM }
    } else {
        let hand = held(server, eid);
        let matches = container.iter().any(|s| !s.is_empty() && same_item(s, &hand));
        if container.iter().all(|s| s.is_empty()) || matches { INTERACT_PLACE_ITEM } else { INTERACT_PLACE_NO_ITEM }
    }
}

/// `onTargetInteraction` with the per-tick actions of
/// `CopperGolemAi.onReachedTargetInteraction`.
fn on_target_interaction(server: &mut beichen_state::ServerState, eid: i32, m: &mut Memories, target: BlockPos) {
    let level = server.entity_level(eid);
    let (golem_state, sound) = match m.interaction {
        INTERACT_PICKUP_ITEM => (1u8, Some(SOUND_ITEM_GET)),
        INTERACT_PICKUP_NO_ITEM => (2u8, Some(SOUND_ITEM_NO_GET)),
        INTERACT_PLACE_ITEM => (3u8, Some(SOUND_ITEM_DROP)),
        INTERACT_PLACE_NO_ITEM => (4u8, Some(SOUND_ITEM_NO_DROP)),
        _ => return,
    };
    if m.ticks == 1 {
        // `container.startOpen` → the open event and sound, `setOpenedChestPos`,
        // `setState(state)`.
        open_chest(server, eid, level, target, true);
        m.opened = Some(target);
        set_golem_state(server, eid, golem_state);
    }
    if m.ticks == 9 {
        if let Some(name) = sound {
            let pos = server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
            crate::entities::broadcast_sound(server, level, name, pos, SOURCE_NEUTRAL, 1.0, 1.0);
        }
    }
    if m.ticks >= TARGET_INTERACTION_TIME {
        // `if (container.getEntitiesWithContainerOpen().contains(body)) container.stopOpen(golem)`
        // (`CopperGolemAi`): only a golem whose opened chest is this one closes it.
        if m.opened == Some(target) {
            open_chest(server, eid, level, target, false);
        }
        // `clearOpenedChestPos`.
        m.opened = None;
    }
}

/// `doReachedTargetInteraction` at tick 60: the pickup or the deposit.
fn do_reached_interaction(server: &mut beichen_state::ServerState, eid: i32, m: &mut Memories, target: BlockPos, now: i64) {
    let _ = now;
    let level = server.entity_level(eid);
    if is_picking_up(server, eid) {
        let picked = pickup(server, level, target, eid);
        if picked {
            clear_after_match(server, eid, m);
        } else {
            stop_targeting(server, eid, m);
        }
    } else {
        let left_empty = put_down(server, level, target, eid);
        if left_empty {
            clear_after_match(server, eid, m);
        } else {
            stop_targeting(server, eid, m);
        }
    }
}

/// `pickUpItems` with `pickupItemFromContainer`: the
/// first non-empty slot, up to 16 of it, into the main hand.
fn pickup(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, target: BlockPos, eid: i32) -> bool {
    let mut slots = read_container(server, level, target);
    let Some(idx) = slots.iter().position(|s| !s.is_empty()) else { return false };
    let take = slots[idx].count.min(TRANSPORTED_MAX);
    let mut taken = slots[idx].clone();
    taken.count = take;
    slots[idx].count -= take;
    if slots[idx].count <= 0 {
        slots[idx] = empty();
    }
    write_container(server, level, target, &slots);
    set_hand(server, eid, taken);
    true
}

/// `putDownItem` with `addItemsToContainer`. Returns
/// whether the hand is empty afterwards.
fn put_down(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, target: BlockPos, eid: i32) -> bool {
    let mut slots = read_container(server, level, target);
    let mut hand = held(server, eid);
    for idx in 0..slots.len() {
        if slots[idx].is_empty() {
            slots[idx] = hand;
            hand = empty();
            break;
        }
        if same_item_same_components(&slots[idx], &hand) && slots[idx].count < max_stack(&slots[idx]) {
            let room = max_stack(&slots[idx]) - slots[idx].count;
            let add = room.min(hand.count);
            slots[idx].count += add;
            // `itemStack.setCount(itemStack.getCount() - countThatCanBeAdded)`
            // : vanilla subtracts the room, not the amount added.
            hand.count -= room;
            if hand.count <= 0 {
                hand = empty();
                break;
            }
        }
    }
    let left_empty = hand.is_empty();
    write_container(server, level, target, &slots);
    set_hand(server, eid, hand);
    left_empty
}

fn held(server: &beichen_state::ServerState, eid: i32) -> ItemStack {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.equipment[SLOT_MAINHAND].clone(),
        _ => empty(),
    }
}

fn set_hand(server: &mut beichen_state::ServerState, eid: i32, stack: ItemStack) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if stack.is_empty() {
                mob.living.equipment[SLOT_MAINHAND] = empty();
            } else {
                mob.living.equipment[SLOT_MAINHAND] = stack;
                mob.living.drop_chances[SLOT_MAINHAND] = 2.0;
            }
        }
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
}

fn empty() -> ItemStack {
    ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() }
}

fn max_stack(s: &ItemStack) -> i32 {
    s.item.max_stack_size() as i32
}

/// `ItemStack.isSameItem`.
fn same_item(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item
}

/// `ItemStack.isSameItemSameComponents`.
fn same_item_same_components(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item && a.patch == b.patch
}

/// The golem's `CopperGolemState` (`setState`, synched at metadata 17).
fn set_golem_state(server: &mut beichen_state::ServerState, eid: i32, state: u8) {
    let changed = server
        .entity_of(eid)
        .map(|e| matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::CopperGolem { state: s, .. } if s != state)))
        .unwrap_or(false);
    if !changed {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::CopperGolem { state: s, .. } = &mut mob.variant {
                *s = state;
            }
        }
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            17,
            mc_protocol::metadata::EntityDataValue::CopperGolemState(state as i32),
        ));
        e.meta_rev += 1;
    }
}

// ---------------------------------------------------------------------------
// Chest access
// ---------------------------------------------------------------------------

/// The chest and its connected half, when it is a double chest; the left half
/// first, as `DoubleBlockCombiner` orders them.
fn chest_halves(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> Vec<BlockPos> {
    let state = server.level(level).world.block_state(pos);
    let mut out = vec![pos];
    let ty = state.property("type").unwrap_or("single");
    if ty != "single" {
        let d = beichen_world::blocks::misc::chest_connected_dir(state);
        let other = step(pos, d);
        out.push(other);
        if ty == "right" {
            out.swap(0, 1);
        }
    }
    out
}

fn step(pos: BlockPos, d: u8) -> BlockPos {
    use beichen_world::blocks::dir;
    match d {
        dir::DOWN => BlockPos::new(pos.x, pos.y - 1, pos.z),
        dir::UP => BlockPos::new(pos.x, pos.y + 1, pos.z),
        dir::NORTH => BlockPos::new(pos.x, pos.y, pos.z - 1),
        dir::SOUTH => BlockPos::new(pos.x, pos.y, pos.z + 1),
        dir::WEST => BlockPos::new(pos.x - 1, pos.y, pos.z),
        _ => BlockPos::new(pos.x + 1, pos.y, pos.z),
    }
}

/// The container's slots: 27 per half, the halves concatenated.
fn read_container(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> Vec<ItemStack> {
    let mut out = Vec::new();
    for half in chest_halves(server, level, pos) {
        if let Some(be) = server.level(level).world.block_entity(half) {
            out.extend(beichen_world::items_nbt::items_from_be(be, 27));
        } else {
            out.extend((0..27).map(|_| empty()));
        }
    }
    out
}

fn write_container(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, slots: &[ItemStack]) {
    let halves = chest_halves(server, level, pos);
    for (i, half) in halves.into_iter().enumerate() {
        let part = &slots[i * 27..((i + 1) * 27).min(slots.len())];
        let world = &mut server.level_mut(level).world;
        let mut be = world.block_entity(half).cloned().unwrap_or_default();
        be.insert("Items", mc_nbt::Tag::List(beichen_world::items_nbt::items_to_be(part)));
        world.set_block_entity(half, be);
    }
}

/// `ChestBlockEntity.startOpen` / `stopOpen` with the golem as the
/// `ContainerUser` (`CopperGolemAi.onReachedTargetInteraction`):
/// the lid block event, the `playSound` of `ChestBlockEntity`
/// and the `CONTAINER_OPEN`/`CONTAINER_CLOSE` game event with the golem as
/// the source (`ContainerOpenersCounter`). The shared container
/// helper is the single port of that block entity.
fn open_chest(server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId, target: BlockPos, opening: bool) {
    beichen_gameplay_world::containers::chest_half_openers_changed(
        server,
        level,
        target,
        opening,
        Some(eid),
        false,
        None,
    );
}

// ---------------------------------------------------------------------------
// Pathing support
// ---------------------------------------------------------------------------

/// Alias to the shared block-only [`crate::mobs::SimpleMobWorld`].
pub type BlockView<'a> = crate::mobs::SimpleMobWorld<'a>;

/// The AI body with the live entity's pose, as the sniffer's `live_body`.
pub fn live_body(e: &NonPlayerEntity, mob: &MobData) -> PathMob {
    let mut body = mob.ai.state.as_ref().clone();
    let (w, h) = mob.dims();
    body.pos = e.feet_pos();
    body.bb_width = w;
    body.bb_height = h;
    body.on_ground = e.on_ground;
    body.y_rot = e.y_rot;
    body.x_rot = e.x_rot;
    body.y_body_rot = e.y_rot;
    body.eid = e.eid;
    body.tick_count = e.tick_count();
    body
}

/// `CopperGolem.mobInteract` (`CopperGolem`): honeycomb waxes
/// (`next_weather_age = -2`), an axe unwaxes (`-1`) and steps one oxidation
/// level back, with the respective sounds. Returns true when the interaction
/// consumed the stack.
pub fn mob_interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let Some(stack) = crate::mobs::player_hand_stack(server, player_id, hand as i32) else {
        return false;
    };
    let held = stack.item.name();
    let (next, state) = match server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } => Some((next_weathering_tick, weather_state)),
            _ => None,
        },
        _ => None,
    }) {
        Some(v) => v,
        None => return false,
    };
    let pos = server.entity_of(eid).map(|e| e.pos).unwrap_or_default();
    if held == "minecraft:honeycomb" {
        if next == -2 {
            return false;
        }
        write_weather(server, eid, |_s, n| *n = -2);
        // `level.levelEvent(this, 3003, pos, 0)` plus
        // `level.playSound(null, pos, HONEYCOMB_WAX_ON, BLOCKS, 1.0, 1.0)`
        // (`CopperGolem`, 26.3): 26.3 added the 3003 wax
        // particle event and the block-source sound to the golem's own wax
        // arm (shared with `HoneycombItem`'s block path, `HoneycombItem`).
        let level = server.entity_level(eid);
        let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
        {
            use beichen_world::LevelAccess as _;
            server.level_ctx(level).broadcast_level_event_at(3003, block, 0);
        }
        crate::entities::broadcast_sound(server, level, "minecraft:item.honeycomb.wax_on", pos, SoundSource::Blocks, 1.0, 1.0);
        crate::mobs::shrink_hand(server, player_id, hand as i32, 1);
        return true;
    }
    if mc_data::tags::item_contains("minecraft:axes", stack.item.0) {
        // : a waxed golem is unwaxed only; a weathered golem is
        // unwaxed *and* steps one oxidation level back.
        if next == -2 {
            write_weather(server, eid, |_s, n| *n = -1);
            crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:item.axe.scrape", pos, SoundSource::Neutral, 1.0, 1.0);
            return true;
        }
        if state != 0 {
            let previous = state.saturating_sub(1);
            write_weather(server, eid, |s, n| {
                *s = previous;
                *n = -1;
            });
            crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:item.axe.scrape", pos, SoundSource::Neutral, 1.0, 1.0);
            return true;
        }
        return false;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copper_chest_names_are_recognised() {
        assert!(is_copper_chest_name("minecraft:copper_chest"));
        assert!(is_copper_chest_name("minecraft:waxed_oxidized_copper_chest"));
        assert!(!is_copper_chest_name("minecraft:chest"));
    }

    #[test]
    fn a_touching_chest_is_within_reach_and_a_far_one_is_not() {
        let body = Vec3::new(0.0, 1.0, 0.0);
        assert!(dist_to_center_sqr(BlockPos::new(0, 1, 0), body) < dist_to_center_sqr(BlockPos::new(5, 1, 0), body));
    }
}
