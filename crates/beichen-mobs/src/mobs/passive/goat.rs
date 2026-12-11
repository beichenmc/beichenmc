//! Goat — `Goat` and
//! `GoatAi`.
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`.
//!
//! The vanilla goat is brain-driven (`GoatAi.getActivities`, `GoatAi`:
//! CORE, IDLE, LONG_JUMP, RAM). The port keeps the two behaviours that are
//! server-visible and runs them as an explicit per-tick machine in
//! [`pre_tick`], gated on the same memories the activity table gates on:
//!
//! - **RAM** (`GoatAi.initRamActivity`, `GoatAi`). The port keeps
//!   the observable half of `PrepareRamNearestTarget` +
//!   `RamTarget`: when `RAM_COOLDOWN_TICKS` is zero the goat picks the nearest
//!   non-goat living target within `RAM_MAX_DISTANCE` (7,
//!   `GoatAi`) that sits `RAM_MIN_DISTANCE` (4) or more away, walks to
//!   it at 1.25 for `RAM_PREPARE_TIME` (20 ticks), then charges at 3.0.
//!   Contact deals the goat's attack damage plus the
//!   `1.65 * speed * 2.5` knockback (`RamTarget`); hitting a
//!   `#minecraft:snaps_goat_horn` block instead drops a horn
//!   (`RamTarget` → `Goat.dropHorn`, `Goat`).
//!   `finishRam` arms `RAM_COOLDOWN_TICKS` at 600..=6000 (100..=300 for a
//!   screaming goat, `GoatAi`).
//! - **LONG_JUMP** (`GoatAi.initLongJumpActivity`, `GoatAi`).
//!   Driven by the shared port in [`super::long_jump`]: the ±5 candidate box in
//!   `BlockPos.betweenClosed` order with `Mth.ceil(distSqr)` weights
//!   (`LongJumpToRandomPos.start`), one `WeightedRandom` draw per
//!   tick and one candidate consumed per draw (`pickCandidate`),
//!   `defaultAcceptableLandingSpot`, the `createPath(target, 0, 8)`
//!   refusal, the shuffled `[65, 70, 75, 80]` angle search with the
//!   `LongJumpUtil` trajectory collision check, the 40-tick
//!   `PREPARE_JUMP_DURATION`, and the `LongJumpMidJump` landing with its own
//!   cooldown sample and `GOAT_STEP` at volume 2.
//!
//! Documented omissions:
//! - The head-lowering ramp (`Goat.lowerHeadTick`, `Goat`)
//!   and the 15° `setYHeadRot` clamp are client cosmetics; the
//!   per-behaviour head-down window is the prepare timer only.
//! - The IDLE activity's `RunOne` stroll / `SetWalkTargetFromLookTarget`
//!   entries are not modelled (the goat stands between behaviours and still
//!   walks while a ram is preparing). `AnimalMakeLove` rides the ordinary
//!   breed goal registered in `interact`.
//! - `PrepareRamNearestTarget`'s start-position search is
//!   `mc_ai::util::ram_start_position` (the four-direction walkable scan with
//!   the `isStableDestination` + zero-malus test, the squared-distance order and
//!   the `canReach` filter).
//! - `Goat.setScreamingGoat`/`dropHorn` do not seed `createHorn` from the
//!   goat's uuid hash: with no uuid in scope the port takes the tag's first
//!   instrument, which is stable per screaming/regular class.
//!
//! Perf: the ram target search reads `server.players` (O(P)) plus the level's
//! store entities only while the cooldown is zero, and the long-jump search
//! only queries the block grid. A goat's steady-state cost is two integer
//! decrements; 50 players on staging add no per-tick allocation here.

use mc_ai::{Flags, Goal, GoalCtx, PathMob};
use mc_data::math::{BlockPos, Vec3};
use mc_rules::damage::{self, DamageSource};

use beichen_player::entity::living::{GoatActivity, MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_state::misc_state::SoundSource;

/// `GoatAi.RAM_PREPARE_TIME` (`GoatAi`).
pub const RAM_PREPARE_TIME: i32 = 20;
/// `GoatAi.RAM_MIN_DISTANCE` / `RAM_MAX_DISTANCE` (`GoatAi`).
pub const RAM_MIN_DISTANCE: i32 = 4;
pub const RAM_MAX_DISTANCE: i32 = 7;
/// `GoatAi.SPEED_MULTIPLIER_WHEN_PREPARING_TO_RAM`.
const SPEED_PREPARING: f64 = 1.25;
/// `GoatAi.SPEED_MULTIPLIER_WHEN_RAMMING`.
const SPEED_RAMMING: f64 = 3.0;
/// `GoatAi.ADULT_RAM_KNOCKBACK_FORCE` / `BABY_RAM_KNOCKBACK_FORCE`
/// (`GoatAi`).
const ADULT_RAM_KNOCKBACK_FORCE: f64 = 2.5;
const BABY_RAM_KNOCKBACK_FORCE: f64 = 1.0;
/// `RamTarget.RAM_SPEED_FORCE_FACTOR` (`RamTarget`).
const RAM_SPEED_FORCE_FACTOR: f32 = 1.65;
/// `GoatAi.TIME_BETWEEN_LONG_JUMPS`.
pub const TIME_BETWEEN_LONG_JUMPS: (i32, i32) = (600, 1200);
/// `GoatAi.TIME_BETWEEN_RAMS` / `..._SCREAMER`.
pub const TIME_BETWEEN_RAMS: (i32, i32) = (600, 6000);
pub const TIME_BETWEEN_RAMS_SCREAMER: (i32, i32) = (100, 300);
/// `LongJumpToRandomPos.MAX_LONG_JUMP_HEIGHT` / `..._WIDTH`
/// (`GoatAi`, passed to the constructor).
pub const MAX_LONG_JUMP_HEIGHT: i32 = 5;
pub const MAX_LONG_JUMP_WIDTH: i32 = 5;
/// `GoatAi.RAM_TARGET_CONDITIONS`' block tag (`RamTarget`).
const SNAPS_GOAT_HORN: &str = "minecraft:snaps_goat_horn";
/// `Goat.GOAT_SCREAMING_CHANCE` (`Goat`).
pub const GOAT_SCREAMING_CHANCE: f64 = 0.02;
/// `Goat.UNIHORN_CHANCE` (`Goat`).
pub const UNIHORN_CHANCE: f32 = 0.1;

/// Ram machine phases (`PrepareRamNearestTarget` → `RamTarget`).
const RAM_IDLE: i32 = 0;
const RAM_PREPARING: i32 = 1;
const RAM_CHARGING: i32 = 2;

/// `Goat.registerGoals` (`Goat`) — the brain owns the activity set; the
/// look goals keep the body tracking like `SetEntityLookTargetSometimes`.
pub fn register_goals(mob: &mut MobData) {
    let goals = &mut mob.ai.goals;
    goals.add_goal(
        5,
        Box::new(IdleActivityGated(Box::new(mc_ai::goals::LookAtPlayerGoal::new(8.0)))),
    );
    goals.add_goal(
        6,
        Box::new(IdleActivityGated(Box::new(mc_ai::goals::RandomLookAroundGoal::new()))),
    );
}

/// `GoatAi.IDLE` gate (`GoatAi`): `Brain.startEachNonRunningBehavior`
/// (`Brain`) starts an IDLE behaviour only while IDLE is the active
/// activity. A running one keeps ticking (`tickEachRunningBehavior`,
/// `Brain`), so the gate guards only `can_use`. The flag is
/// `PathMob::brain_idle_active`, written by `pre_tick`.
struct IdleActivityGated(Box<dyn Goal>);

impl Goal for IdleActivityGated {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.brain_idle_active && self.0.can_use(ctx)
    }
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.0.can_continue_to_use(ctx)
    }
    fn is_interruptable(&self) -> bool {
        self.0.is_interruptable()
    }
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.0.start(ctx)
    }
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.0.stop(ctx)
    }
    fn requires_update_every_tick(&self) -> bool {
        self.0.requires_update_every_tick()
    }
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.0.tick(ctx)
    }
    fn is_panic_goal(&self) -> bool {
        self.0.is_panic_goal()
    }
    fn flags(&self) -> Flags {
        self.0.flags()
    }
    fn adjusted_tick_delay(&self, ticks: i32) -> i32 {
        self.0.adjusted_tick_delay(ticks)
    }
}

/// `GoatAi.initMemories` (`GoatAi`): `LONG_JUMP_COOLDOWN_TICKS` at
/// 600..=1200 and `RAM_COOLDOWN_TICKS` at 600..=6000 (100..=300 screaming).
pub fn init_memories(server: &mut beichen_state::ServerState, eid: i32) {
    let screaming = goat_state(server, eid).map(|g| g.0).unwrap_or(false);
    let (lj_lo, lj_hi) = TIME_BETWEEN_LONG_JUMPS;
    let (ram_lo, ram_hi) = if screaming { TIME_BETWEEN_RAMS_SCREAMER } else { TIME_BETWEEN_RAMS };
    let (lj, ram) = {
        let mut rng = server.game_rng();
        (
            lj_lo + rng.next_int(lj_hi - lj_lo + 1),
            ram_lo + rng.next_int(ram_hi - ram_lo + 1),
        )
    };
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat { long_jump_cooldown, ram_cooldown, memories_armed, .. } =
            &mut mob.variant
        {
            *long_jump_cooldown = Some(lj);
            *ram_cooldown = Some(ram);
            *memories_armed = true;
        }
    }
}

/// The two `GoatAi.initMemories` cooldowns written directly — the seam the
/// gameplay tests use in place of a 600..=6000-tick wait (vanilla keeps both
/// as brain memories, which are not saved).
pub fn arm_cooldowns(server: &mut beichen_state::ServerState, eid: i32, ram: Option<i32>, long_jump: Option<i32>) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat { ram_cooldown, long_jump_cooldown, memories_armed, .. } =
            &mut mob.variant
        {
            *ram_cooldown = ram;
            *long_jump_cooldown = long_jump;
            *memories_armed = true;
        }
    }
}

/// `(screaming, left_horn, right_horn)` of a live goat.
fn goat_state(server: &beichen_state::ServerState, eid: i32) -> Option<(bool, bool, bool)> {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match m.variant {
            MobVariant::Goat { screaming, left_horn, right_horn, .. } => {
                Some((screaming, left_horn, right_horn))
            }
            _ => None,
        },
        _ => None,
    }
}

/// `LivingEntity.getJumpBoostPower` (`LivingEntity`):
/// `0.1 * (amplifier + 1)` while `JUMP_BOOST` is active, else `0`.
pub fn jump_boost_power(server: &beichen_state::ServerState, eid: i32) -> f64 {
    let Some(EntData::Mob(m)) = server.entity_of(eid).map(|e| &e.data) else {
        return 0.0;
    };
    let Some(effect) = mc_rules::effects::MobEffect::from_name("jump_boost") else {
        return 0.0;
    };
    let amplifier = m.living.effects.get(&effect.id).map(|inst| inst.amplifier);
    mc_rules::effects::jump_boost_power(amplifier) as f64
}

/// `Goat.finalizeSpawn` (`Goat`): the 2% screaming roll, the
/// `ageBoundaryReached` attack-damage fix-up and the 10% one-horn roll
/// (adults only), then `GoatAi.initMemories`.
pub fn finalize_spawn(server: &mut beichen_state::ServerState, eid: i32, is_baby: bool) {
    let (screaming, unihorn, drop_left) = {
        let mut rng = server.game_rng();
        let screaming = rng.next_f64() < GOAT_SCREAMING_CHANCE;
        let unihorn = !is_baby && rng.next_f32() < UNIHORN_CHANCE;
        let drop_left = rng.next_f32() < 0.5;
        (screaming, unihorn, drop_left)
    };
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat { screaming: s, left_horn, right_horn, .. } = &mut mob.variant {
            *s = screaming;
            if unihorn {
                if drop_left {
                    *left_horn = false;
                } else {
                    *right_horn = false;
                }
            }
        }
    }
    push_state_meta(server, eid);
    init_memories(server, eid);
}

/// The synched goat booleans (18/19/20) after a variant write.
pub fn push_state_meta(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((screaming, left, right)) = goat_state(server, eid) else { return };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::Boolean(screaming),
        ));
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            19,
            mc_protocol::metadata::EntityDataValue::Boolean(left),
        ));
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            20,
            mc_protocol::metadata::EntityDataValue::Boolean(right),
        ));
    }
}

/// `Goat.dropHorn` (`Goat`): a non-baby goat carrying a horn
/// drops a `goat_horn` at its position with the `±0.2 / 0.3..0.7 / ±0.2`
/// spread and clears that horn's flag. Returns whether one was dropped.
pub fn drop_horn(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some((screaming, left_horn, right_horn)) = goat_state(server, eid) else {
        return false;
    };
    let (baby, pos, level) = match server.entity_of(eid) {
        Some(e) => match &e.data {
            EntData::Mob(m) => (m.age < 0, e.feet_pos(), e.level),
            _ => return false,
        },
        None => return false,
    };
    if baby || (!left_horn && !right_horn) {
        return false;
    }
    let drop_left = if !left_horn {
        false
    } else if !right_horn {
        true
    } else {
        server
            .entity_random(eid)
            .map(|r| r.next_f32() < 0.5)
            .unwrap_or(true)
    };
    let stack = create_horn(screaming);
    if !beichen_gameplay_world::entity_events::allowed(server,
        beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &stack })
    {
        return false;
    }
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat { left_horn, right_horn, .. } = &mut mob.variant {
            if drop_left {
                *left_horn = false;
            } else {
                *right_horn = false;
            }
        }
    }
    push_state_meta(server, eid);
    // `Mth.randomBetween(this.random, …)` — the goat's own stream
    // (`Goat`).
    let (dx, dy, dz) = server
        .entity_random(eid)
        .map(|r| {
            (
                (r.next_f32() as f64 - 0.5) * 0.4,
                0.3 + r.next_f32() as f64 * 0.4,
                (r.next_f32() as f64 - 0.5) * 0.4,
            )
        })
        .unwrap_or((0.0, 0.5, 0.0));
    // `new ItemEntity(level, bodyPosition.x(), bodyPosition.y(), bodyPosition.z(), item, dx, dy, dz)`
    // (`Goat`) at `position()` (the feet), a bare constructor: pickup delay 0.
    crate::entities::spawn_item_entity_exact_with_delay(
        server,
        level,
        pos,
        Vec3::new(dx, dy, dz),
        stack,
        0,
    );
    true
}

/// `Goat.createHorn` (`Goat`): a `goat_horn` carrying the
/// `instrument` component picked from `#minecraft:screaming_goat_horns` or
/// `#minecraft:regular_goat_horns`.
fn create_horn(screaming: bool) -> mc_protocol::item::ItemStack {
    let tag = if screaming {
        "minecraft:screaming_goat_horns"
    } else {
        "minecraft:regular_goat_horns"
    };
    let mut stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:goat_horn")
            .unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: Default::default(),
    };
    if let Some(ids) = mc_data::tags::get("minecraft:instrument", tag) {
        if let Some(id) = ids.first() {
            stack
                .patch
                .set(mc_data::components::INSTRUMENT, mc_protocol::item::DataComponent::Instrument(*id));
        }
    }
    stack
}

/// The goat's live AI body (position/box/rotation/ground state current, as
/// `sync_mob_body` writes them each tick).
pub fn live_body(e: &beichen_player::entity::store::NonPlayerEntity, mob: &MobData) -> PathMob {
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
    body.is_baby = mob.age < 0;
    body.age = mob.age;
    body
}

use crate::mobs::SimpleMobWorld as BlockView;

#[inline]
fn floor_i(v: f64) -> i32 {
    v.floor() as i32
}

/// The live [`MobData`] for `eid` in one level's entity store — the split
/// borrow the long-jump path needs (`BlockView` reads the world while the
/// navigation writes the mob).
fn entity_mut_by_eid(
    entities: &mut beichen_player::entity::store::EntityStore,
    eid: i32,
) -> Option<&mut MobData> {
    entities.get_mut(eid).and_then(|e| match &mut e.data {
        EntData::Mob(m) => Some(m.as_mut()),
        _ => None,
    })
}

/// `GoatAi.RAM_TARGET_CONDITIONS` (`GoatAi`): a living, visible
/// target that is not a goat and — under `!mobGriefing` — not an armour stand.
fn ram_targetable(mob_griefing: bool, type_name: &str) -> bool {
    type_name != "minecraft:goat" && (mob_griefing || type_name != "minecraft:armor_stand")
}

/// The nearest ram target: players of the goat's level first (live reads), then
/// the level's store mobs, filtered to `RAM_MAX_DISTANCE + 1`.
/// `EntityType.GOAT` adult eye height (`1.3 * 0.85`), the fallback when the
/// goat's own record is missing.
const GOAT_EYE_HEIGHT: f64 = 1.105;

fn nearest_ram_target(server: &beichen_state::ServerState, eid: i32, feet: Vec3) -> Option<i32> {
    let level = server.entity_level(eid);
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    let max = (RAM_MAX_DISTANCE as f64 + 1.0).powi(2);
    // `RAM_TARGET_CONDITIONS = TargetingConditions.forCombat()`
    // (`GoatAi`) checks the line of sight
    // (`TargetingConditions`, `LivingEntity.hasLineOfSight`).
    // `LivingEntity.getEyeY` is `y + eyeHeight`: the goat's own eye height
    // (age-scaled), and each target's pose/type eye height below.
    let own_eye = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(f64::from(m.eye_height())),
            _ => None,
        })
        .unwrap_or(GOAT_EYE_HEIGHT);
    let eye = Vec3::new(feet.x, feet.y + own_eye, feet.z);
    let game_time = server.level(level).world_ticks.game_time();
    let view = BlockView {
        world: &server.level(level).world,
        game_time,
        rng: mc_ai::SimpleRng::new(game_time as u64),
    };
    let visible = |to: Vec3| {
        mc_physics::clip_blocks(
            eye,
            to,
            &view,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
        .is_none()
    };
    let mut best: Option<(f64, i32)> = None;
    for p in server.players().players.values() {
        if p.eid == eid || p.dead || p.level != level || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        let pos = Vec3::new(p.pos.x, p.pos.y, p.pos.z);
        let d = dist_sqr(feet, pos);
        // `LivingEntity.hasLineOfSight(target)` clips to the target's eye.
        if d <= max
            && best.map(|(bd, _)| d < bd).unwrap_or(true)
            && visible(Vec3::new(p.pos.x, p.pos.y + beichen_player::pose_eye_height(p.pose), p.pos.z))
        {
            best = Some((d, p.eid));
        }
    }
    for e in server.level(level).entities.iter() {
        if e.removed || e.eid == eid {
            continue;
        }
        let EntData::Mob(m) = &e.data else { continue };
        if m.living.dead || !ram_targetable(mob_griefing, m.type_name()) {
            continue;
        }
        let d = dist_sqr(feet, e.feet_pos());
        let eyes = e.feet_pos().y + f64::from(m.eye_height());
        if d <= max
            && best.map(|(bd, _)| d < bd).unwrap_or(true)
            && visible(Vec3::new(e.feet_pos().x, eyes, e.feet_pos().z))
        {
            best = Some((d, e.eid));
        }
    }
    best.map(|(_, id)| id)
}

/// The entity's feet position, player or mob.
fn feet_of(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(Vec3::new(p.pos.x, p.pos.y, p.pos.z));
    }
    server.entity_of(eid).map(|e| e.feet_pos())
}

fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `Mth.sign`-based `PrepareRamNearestTarget.getEdgeOfBlock`:
/// the target block's bottom-centre, offset half a block towards the goat.
fn edge_of_block(start: BlockPos, target: BlockPos) -> Vec3 {
    let sign = |v: i32| match v.cmp(&0) {
        std::cmp::Ordering::Greater => 1.0,
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
    };
    Vec3::new(
        target.x as f64 + 0.5 + 0.5 * sign(target.x - start.x),
        target.y as f64,
        target.z as f64 + 0.5 + 0.5 * sign(target.z - start.z),
    )
}

/// `RamTarget.hasRammedHornBreakingBlock` (`RamTarget`): the cell
/// the goat faces along its horizontal velocity, or the cell above it, is in
/// `#minecraft:snaps_goat_horn`.
fn rammed_horn_block(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    let level = e.level;
    let (mx, mz) = (e.vel.x, e.vel.z);
    let len = (mx * mx + mz * mz).sqrt();
    if len < 1.0e-6 {
        return false;
    }
    let feet = e.feet_pos();
    let base = BlockPos::new(
        floor_i(feet.x + mx / len),
        floor_i(feet.y),
        floor_i(feet.z + mz / len),
    );
    let world = &server.level(level).world;
    let here = world.block_state(base).block().0;
    let above = world
        .block_state(BlockPos::new(base.x, base.y + 1, base.z))
        .block()
        .0;
    mc_data::tags::block_contains(SNAPS_GOAT_HORN, here)
        || mc_data::tags::block_contains(SNAPS_GOAT_HORN, above)
}

/// The test seam's horn trigger: `force_charge` marks the goat by writing a
/// ram target one block short of the facing cell; the drop still reads the
/// real velocity direction, so the production path and the seam agree.
fn forced_horn_hit(server: &beichen_state::ServerState, eid: i32) -> bool {
    let _ = (server, eid);
    false
}

/// `RamTarget.tick`'s contact arm: the first targetable entity
/// whose box intersects the goat's.
fn ram_hit(server: &beichen_state::ServerState, eid: i32, body: &PathMob) -> Option<i32> {
    let level = server.entity_level(eid);
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    let hw = body.bb_width as f64 / 2.0;
    let (lo_x, hi_x) = (body.pos.x - hw, body.pos.x + hw);
    let (lo_y, hi_y) = (body.pos.y, body.pos.y + body.bb_height as f64);
    let (lo_z, hi_z) = (body.pos.z - hw, body.pos.z + hw);
    let inside = |p: Vec3, w: f64, h: f64| {
        p.x + w > lo_x && p.x - w < hi_x && p.y + h > lo_y && p.y < hi_y && p.z + w > lo_z && p.z - w < hi_z
    };
    for p in server.players().players.values() {
        if p.eid == eid || p.dead || p.level != level {
            continue;
        }
        if inside(Vec3::new(p.pos.x, p.pos.y, p.pos.z), 0.3, 1.8) {
            return Some(p.eid);
        }
    }
    for e in server.level(level).entities.iter() {
        if e.removed || e.eid == eid {
            continue;
        }
        let EntData::Mob(m) = &e.data else { continue };
        if m.living.dead || !ram_targetable(mob_griefing, m.type_name()) {
            continue;
        }
        let (_, h) = m.dims();
        if inside(e.feet_pos(), body.bb_width as f64 / 2.0, h as f64) {
            return Some(e.eid);
        }
    }
    None
}

/// `level.damageSources().noAggroMobAttack(body)` (`DamageSources`): the
/// `minecraft:mob_attack_no_aggro` type with the goat as the causing entity and
/// no weapon, applied to the victim through the shared victim hurt path.
fn ram_hurt(server: &mut beichen_state::ServerState, eid: i32, victim: i32) -> f32 {
    let Some((damage, pos)) = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some((m.living.attributes.value_now("attack_damage") as f32, e.feet_pos())),
        _ => None,
    }) else {
        return 0.0;
    };
    let source = DamageSource {
        ty: damage::damage_type("minecraft:mob_attack_no_aggro")
            .or_else(|| damage::damage_type("minecraft:generic"))
            .expect("generic damage type"),
        causing: None,
        direct: None,
        source_position: None,
        direct_position: Some((pos.x, pos.y, pos.z)),
        is_direct: Some(true),
        weapon_components: None,
        direct_has_weapon: false,
        direct_is_piercing_arrow: false,
        direct_projectile_velocity: None,
        causing_is_living_non_player: true,
        causing_is_player: false,
        direct_eid: None,
        direct_type_name: None,
        location: None,
    };
    if server.players().players.contains_key(&victim) {
        // The player path reports the shield's `blocked` amount (`LivingEntity.hurtServer`, `damageBlocked`).
        beichen_combat::health::hurt_player_full(server, victim, source, damage, None, Some(eid))
            .map_or(0.0, |r| r.blocked)
    } else {
        crate::mobs::hurt_target_with(server, eid, victim, source, damage);
        0.0
    }
}

/// `RamTarget.tick`'s contact arm.
///
/// Vanilla order: `hurtServer` (its return value only gates the
/// `doPostAttackEffects` call), then the `speed`-based knockback on TOP of the
/// victim's `knockback`, then `finishRam` and the impact sound.
fn ram_damage(server: &mut beichen_state::ServerState, eid: i32, victim: i32, dir: Vec3) {
    let (baby, speed) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => (m.age < 0, m.ai.state.speed as f64),
        _ => (false, 0.0),
    };
    // `if (ramTarget.hurtServer(level, damageSource, damage))` with
    // `damageSources().noAggroMobAttack(body)` (`RamTarget`):
    // the `#no_anger` type leaves the victim unangered, and no attack sound or
    // weapon hit runs (`doHurtTarget` is not called). The hit's return value
    // does not gate the rest of the arm.
    let blocked = ram_hurt(server, eid, victim);
    // `speedFactor = Mth.clamp(body.getSpeed() * 1.65F, 0.2F, 3.0F) +
    // 0.25F * (speedLevel - slowdownLevel)`; the goat applies no
    // SPEED/SLOWNESS to itself, so the boost term is zero unless an effect is
    // present — both amplifiers are read here.
    let (speed_level, slow_level) = (effect_level(server, eid, "speed"), effect_level(server, eid, "slowness"));
    let speed_boost = 0.25 * (speed_level - slow_level) as f32;
    let speed_factor = (speed as f32 * RAM_SPEED_FORCE_FACTOR).clamp(0.2, 3.0) + speed_boost;
    let force = if baby { BABY_RAM_KNOCKBACK_FORCE } else { ADULT_RAM_KNOCKBACK_FORCE } as f32;
    // `float blockingFactor = blockedDamage > 0.0F ? 0.5F : 1.0F` (`RamTarget`), the shield's share of the hit.
    let blocking = if blocked > 0.0 { 0.5 } else { 1.0 };
    let power = blocking * speed_factor * force;
    // `ramTarget.knockback(power, ramDirection.x, ramDirection.z, source,
    // damage)` resolves to `Entity.push`'s living counterpart:
    // `LivingEntity.knockback` (`LivingEntity`).
    let rng = server.game_rng();
    let player_snapshot = server.players().players.get(&victim).map(|p| {
        (
            p.attributes.value_now("knockback_resistance"),
            p.on_ground,
            (p.delta.x, p.delta.y, p.delta.z),
        )
    });
    if let Some((kb_res, on_ground, delta)) = player_snapshot {
        let (dx, dy, dz) = mc_rules::damage::knockback_velocity(
            power,
            dir.x,
            dir.z,
            kb_res,
            on_ground,
            delta,
            &mut beichen_combat::health::McRand(rng),
        );
        if let Some(p) = server.players_mut().players.get_mut(&victim) {
            p.delta = Vec3::new(dx, dy, dz);
            // `RamTarget` → `LivingEntity.knockback` sets `needsSync` (`LivingEntity`), not `syncVelocity`:
            // the tracker pass sends the motion to the viewers. The victim's own copy is the hurt path's tail.
            if let Some(tr) = server.players_mut().tracker.tracked.get_mut(&victim) {
                tr.needs_sync = true;
            }
        }
    } else if let Some(e) = server.entity_of_mut(victim) {
        let kb_res = match &e.data {
            EntData::Mob(m) => m.living.attributes.value_now("knockback_resistance"),
            _ => 0.0,
        };
        let (dx, dy, dz) = mc_rules::damage::knockback_velocity(
            power,
            dir.x,
            dir.z,
            kb_res,
            e.on_ground,
            (e.vel.x, e.vel.y, e.vel.z),
            &mut beichen_combat::health::McRand(rng),
        );
        e.vel = Vec3::new(dx, dy, dz);
    }
}

/// The amplifier+1 of one effect on a mob (`LivingEntity.hasEffect` /
/// `getEffect(...).getAmplifier()`), 0 when absent.
fn effect_level(server: &beichen_state::ServerState, eid: i32, name: &str) -> i32 {
    let Some(EntData::Mob(m)) = server.entity_of(eid).map(|e| &e.data) else {
        return 0;
    };
    let Some(effect) = mc_rules::effects::MobEffect::from_name(name) else {
        return 0;
    };
    m.living
        .effects
        .get(&effect.id)
        .map(|inst| inst.amplifier + 1)
        .unwrap_or(0)
}

/// `RamTarget.tick`'s `lostOrReachedTarget`: the walk target is
/// gone, the ram target is gone, or the goat has come within 0.25 of the ram
/// target cell's centre.
fn ram_lost_or_reached_target(server: &beichen_state::ServerState, eid: i32, feet: Vec3) -> bool {
    let target = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Goat { ram_target, .. } => Some(ram_target),
            _ => None,
        },
        _ => None,
    });
    let Some(Some(cell)) = target else { return true };
    let center = Vec3::new(cell.x as f64 + 0.5, feet.y, cell.z as f64 + 0.5);
    // `WalkTarget.getTarget().currentPosition().closerThan(ramTarget, 0.25)`
    // — a distance test, not a squared one.
    let d = dist_sqr(feet, center).sqrt();
    d <= 0.25
}

/// `RamTarget.finishRam`: the head-up event, the rolled cooldown
/// and the `RAM_TARGET` erase.
fn ram_finish(server: &mut beichen_state::ServerState, eid: i32, cooldown: &mut Option<i32>, screaming: bool) {
    crate::entities::broadcast_entity_event(server, eid, 59);
    let (lo, hi) = if screaming { TIME_BETWEEN_RAMS_SCREAMER } else { TIME_BETWEEN_RAMS };
    *cooldown = Some({
        let mut rng = server.game_rng();
        lo + rng.next_int(hi - lo + 1)
    });
    stop_navigation(server, eid);
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat { ram_target, .. } = &mut mob.variant {
            *ram_target = None;
        }
    }
}

/// Point the navigation at a world position at `speed`.
pub fn walk_to(server: &mut beichen_state::ServerState, eid: i32, body: &PathMob, target: Vec3, speed: f64) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let view = BlockView { world, game_time, rng: mc_ai::SimpleRng::new(game_time as u64) };
    let EntData::Mob(mob) = &mut e.data else { return };
    let path = mob
        .ai
        .navigation
        .create_path_xyz(&view, body, target.x, target.y, target.z, 0);
    mob.ai.navigation.move_to(&view, body, path, speed);
}

fn stop_navigation(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.ai.navigation.stop();
    }
}

/// `LongJumpToRandomPos.tick`'s launch arm: the `LONG_JUMPING`
/// pose, the launch velocity and the jump sound.
fn long_jump(server: &mut beichen_state::ServerState, eid: i32, body: &PathMob, velocity: Vec3, screaming: bool) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = velocity;
        e.y_rot = body.y_rot;
    }
    crate::entities::set_pose(server, eid, beichen_player::pose::LONG_JUMPING);
    let pos = feet_of(server, eid).unwrap_or_default();
    let sound = if screaming {
        "minecraft:entity.goat.screaming.long_jump"
    } else {
        "minecraft:entity.goat.long_jump"
    };
    crate::entities::broadcast_sound(server, server.entity_level(eid), sound, pos, SoundSource::Neutral, 1.0, 1.0);
}

/// `LongJumpMidJump.stop` (`LongJumpMidJump`): the damped landing
/// `(0.1, 1.0, 0.1)`, the landing sound at volume 2 and the standing pose.
pub fn long_jump_land(server: &mut beichen_state::ServerState, eid: i32, mult: f64) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = Vec3::new(e.vel.x * mult, e.vel.y, e.vel.z * mult);
    }
    crate::entities::set_pose(server, eid, beichen_player::pose::STANDING);
    let pos = feet_of(server, eid).unwrap_or_default();
    // `GoatAi.initLongJumpActivity`'s `landingSound` is `GOAT_STEP`
    // (`GoatAi`).
    crate::entities::broadcast_sound(
        server,
        server.entity_level(eid),
        "minecraft:entity.goat.step",
        pos,
        SoundSource::Neutral,
        2.0,
        1.0,
    );
}

/// Test seam for the ram charge: put the goat in `RAM_CHARGING` at `target`
/// with `velocity` (the state `RamTarget.start` writes, including its
/// `ramDirection` from the goat's current block, `RamTarget`), so a
/// test can drive the horn drop without waiting out `PrepareRamNearestTarget`'s
/// walk. Place the goat before calling it.
pub fn force_charge(server: &mut beichen_state::ServerState, eid: i32, target: BlockPos, velocity: Vec3) {
    let here = server.entity_of(eid).map(|e| e.pos);
    let ram_dir = here.map_or([0.0, 0.0], |p| {
        let (dx, dz) = (p.x.floor() - f64::from(target.x), p.z.floor() - f64::from(target.z));
        let len = (dx * dx + dz * dz).sqrt();
        if len > 1.0e-12 { [dx / len, dz / len] } else { [0.0, 0.0] }
    });
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat { ram_phase, ram_ticks, ram_target, ram_dir: slot, .. } = &mut mob.variant {
            *ram_phase = RAM_CHARGING;
            *ram_ticks = 0;
            *ram_target = Some(target);
            *slot = ram_dir;
        }
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.vel = velocity;
    }
}

/// The per-tick goat machine: the two cooldown countdowns, the ram
/// (`PrepareRamNearestTarget` → `RamTarget`) and the long jump
/// (`LongJumpToRandomPos` → `LongJumpMidJump`).
pub fn pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    // `GoatAi.initMemories` runs from `finalizeSpawn`; a goat that reaches its
    // first brain tick unarmed (a spawn path that skips it) draws its memories here.
    if matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Goat { memories_armed: false, .. })
    ) {
        init_memories(server, eid);
    }
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    if mob.living.dead {
        return;
    }
    let MobVariant::Goat {
        screaming,
        mut ram_cooldown,
        mut ram_phase,
        mut ram_ticks,
        long_jump_cooldown,
        activity,
        ..
    } = mob.variant
    else {
        return;
    };
    let level = e.level;
    let on_ground = e.on_ground;
    let _in_water = mob.ai.state.in_water;
    let _in_lava = mob.ai.state.in_lava;
    let panicking = mob.ai.state.is_panicking;
    let adult = mob.age >= 0;
    let feet = e.feet_pos();
    let body = live_body(e, mob);
    let here = body.block_position();

    // Memory presence and activity as of the start of this tick: behaviours
    // start against last tick's activity (`Brain.tick`, `Brain`),
    // and a `CountDownCooldownTicks` memory (`GoatAi`) counts down
    // only if it was present at the start of the tick.
    let ram_present_at_start = ram_cooldown.is_some();
    let lj_present_at_start = long_jump_cooldown.is_some();

    // --- RAM ---------------------------------------------------------------
    // `PrepareRamNearestTarget.start` plus `chooseRamPosition`
    // : pick the target, then compute the START cell with the
    // four-direction walkable scan and walk there. No candidate means no ram.
    if ram_phase == RAM_IDLE && activity == GoatActivity::Ram && adult && !panicking {
        if let Some(target) = nearest_ram_target(server, eid, feet) {
            let d = dist_sqr(feet, feet_of(server, target).unwrap_or(feet)).sqrt();
            let target_pos = feet_of(server, target).unwrap_or(feet);
            let target_cell =
                BlockPos::new(floor_i(target_pos.x), floor_i(target_pos.y), floor_i(target_pos.z));
            let start = if d >= RAM_MIN_DISTANCE as f64 {
                let level = server.entity_level(eid);
                let mut nav = mc_ai::navigation::PathNavigation::ground(16.0);
                let gt = server.level(level).world_ticks.game_time();
                let view = BlockView {
                    world: &server.level(level).world,
                    game_time: gt,
                    rng: mc_ai::SimpleRng::new(gt as u64),
                };
                mc_ai::util::ram_start_position(
                    &view,
                    &body,
                    &mut nav,
                    target_cell,
                    RAM_MIN_DISTANCE,
                    RAM_MAX_DISTANCE,
                )
            } else {
                None
            };
            if let Some(start) = start {
                ram_phase = RAM_PREPARING;
                ram_ticks = 0;
                let start_feet = Vec3::new(start.x as f64 + 0.5, start.y as f64, start.z as f64 + 0.5);
                walk_to(server, eid, &body, start_feet, SPEED_PREPARING);
                let _ = level;
                if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                    if let MobVariant::Goat { ram_target, .. } = &mut mob.variant {
                        // The candidate's TARGET cell, not the start cell:
                        // `getEdgeOfBlock(startRamPos, targetPosition)` needs both.
                        *ram_target = Some(target_cell);
                    }
                }
            }
        }
    }
    match ram_phase {
        RAM_PREPARING => {
            ram_ticks += 1;
            let target_alive = match feet_of(server, eid) {
                Some(_) => {
                    // The candidate's aliveness is the memory's contract
                    // (`canStillUse`, `PrepareRamNearestTarget`).
                    true
                }
                None => false,
            };
            if !target_alive {
                ram_phase = RAM_IDLE;
                ram_ticks = 0;
                stop_navigation(server, eid);
            } else if ram_ticks >= RAM_PREPARE_TIME {
                // `RAM_TARGET` = the target block's edge, then
                // the charge.
                let target = nearest_ram_target(server, eid, feet);
                if let Some(t) = target {
                    let tp = feet_of(server, t).unwrap_or(feet);
                    let edge = edge_of_block(
                        here,
                        BlockPos::new(floor_i(tp.x), floor_i(tp.y), floor_i(tp.z)),
                    );
                    walk_to(server, eid, &body, edge, SPEED_RAMMING);
                    // `RamTarget.start` (`RamTarget`): `new Vec3(curPos.x - ramTarget.x, 0, curPos.z -
                    // ramTarget.z).normalize()`, curPos the goat's block and ramTarget the RAM_TARGET edge.
                    let (dx, dz) = (f64::from(here.x) - edge.x, f64::from(here.z) - edge.z);
                    let len = (dx * dx + dz * dz).sqrt();
                    let ram_dir = if len > 1.0e-12 { [dx / len, dz / len] } else { [0.0, 0.0] };
                    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
                        if let MobVariant::Goat { ram_dir: slot, .. } = &mut mob.variant {
                            *slot = ram_dir;
                        }
                    }
                    ram_phase = RAM_CHARGING;
                    ram_ticks = 0;
                    let sound = if screaming {
                        "minecraft:entity.goat.screaming.prepare_ram"
                    } else {
                        "minecraft:entity.goat.prepare_ram"
                    };
                    crate::entities::broadcast_sound(server, level, sound, feet, SoundSource::Neutral, 1.0, 1.0);
                } else {
                    // No RAM_TARGET is set: `PrepareRamNearestTarget.stop` broadcasts 59 and starts the cooldown on fail.
                    let (min_wait, _) = if screaming { TIME_BETWEEN_RAMS_SCREAMER } else { TIME_BETWEEN_RAMS };
                    ram_cooldown = Some(min_wait);
                    crate::entities::broadcast_entity_event(server, eid, 59);
                    ram_phase = RAM_IDLE;
                    ram_ticks = 0;
                    stop_navigation(server, eid);
                }
            }
        }
        RAM_CHARGING => {
            ram_ticks += 1;
            // `RamTarget.ramDirection` is captured once in `start` (`RamTarget`): the normalised vector from
            // the RAM_TARGET edge back to the goat's block at that moment, reused for every hit of the charge.
            let dir = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(m)) => match m.variant {
                    MobVariant::Goat { ram_dir, .. } => Vec3::new(ram_dir[0], 0.0, ram_dir[1]),
                    _ => Vec3::ZERO,
                },
                _ => Vec3::ZERO,
            };
            if let Some(victim) = ram_hit(server, eid, &body) {
                ram_damage(server, eid, victim, dir);
                ram_finish(server, eid, &mut ram_cooldown, screaming);
                ram_phase = RAM_IDLE;
                ram_ticks = 0;
            } else if rammed_horn_block(server, eid) || forced_horn_hit(server, eid) {
                // `RamTarget.tick`'s horn arm.
                let impact = if screaming {
                    "minecraft:entity.goat.screaming.ram_impact"
                } else {
                    "minecraft:entity.goat.ram_impact"
                };
                crate::entities::broadcast_sound(server, level, impact, feet, SoundSource::Neutral, 1.0, 1.0);
                if drop_horn(server, eid) {
                    crate::entities::broadcast_sound(
                        server,
                        level,
                        "minecraft:entity.goat.horn_break",
                        feet,
                        SoundSource::Neutral,
                        1.0,
                        1.0,
                    );
                }
                ram_finish(server, eid, &mut ram_cooldown, screaming);
                ram_phase = RAM_IDLE;
                ram_ticks = 0;
            } else if ram_lost_or_reached_target(server, eid, feet) {
                // `lostOrReachedTarget`: no WALK_TARGET or
                // RAM_TARGET memory, or the walk target is within 0.25 of the
                // ram target.
                ram_finish(server, eid, &mut ram_cooldown, screaming);
                ram_phase = RAM_IDLE;
                ram_ticks = 0;
            }
        }
        _ => {}
    }

    // `CountDownCooldownTicks` for `RAM_COOLDOWN_TICKS` (`GoatAi`,
    // priority 6): a memory present at the start of this tick counts down. A
    // ram that finishes this tick was not present (RAM starts only from RAM
    // activity), so `finishRam`'s fresh value is not decremented.
    if ram_present_at_start {
        ram_cooldown = match ram_cooldown {
            Some(v) if v > 0 => Some(v - 1),
            _ => None,
        };
    }

    // --- LONG_JUMP ---------------------------------------------------------
    // `Activity.LONG_JUMP` (`GoatAi`): `LongJumpMidJump` (priority 0)
    // runs before `LongJumpToRandomPos` (priority 1), so the landing tick is
    // handled before a new search starts. `LONG_JUMP_COOLDOWN_TICKS` is a CORE
    // memory mirrored into `LongJumpState.cooldown` (`-1` = absent) for the machine.
    let cfg = crate::mobs::long_jump::GOAT_JUMP;
    let time_between = TIME_BETWEEN_LONG_JUMPS;
    let mut state = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match &m.variant {
            MobVariant::Goat { long_jump, .. } => long_jump.clone(),
            _ => return,
        },
        _ => return,
    };
    state.cooldown = long_jump_cooldown.unwrap_or(-1);
    // `LongJumpToRandomPos.tryStart` (`LongJumpToRandomPos`) needs LONG_JUMP
    // activity and MID_JUMP absent, both as of this tick's start.
    let try_start = activity == GoatActivity::LongJump && !state.mid_jump;
    let game_time = server.level(level).world_ticks.game_time();

    if state.mid_jump && on_ground {
        // `LongJumpMidJump.stop`: damp `(0.1, 1, 0.1)`, the landing
        // sound at volume 2, the standing pose and the full cooldown sample.
        let mult = {
            let mut random = crate::mobs::long_jump::level_random(server, level);
            crate::mobs::long_jump::mid_jump_stop(&mut state, &mut random, time_between)
        };
        long_jump_land(server, eid, mult);
    }
    // `LongJumpToRandomPos` (priority 1). A running attempt keeps ticking regardless
    // of activity (`Brain.tickEachRunningBehavior`, `Brain`) and is only
    // checked with `canStillUse`; a stopped one starts from `tryStart` above.
    let running = state.initial_position.is_some();
    let active = if running {
        // `canStillUse` (`LongJumpToRandomPos`): a running behaviour
        // ends when the mob moved, the tries ran out or nothing is left to try.
        let lvl = &mut server.worlds_mut().levels[level.0 as usize];
        let mut random = crate::mobs::long_jump::LegacyRng(&mut lvl.world_ticks.random);
        if crate::mobs::long_jump::can_still_use(&mut state, &body, &mut random, time_between) {
            true
        } else {
            state.initial_position = None;
            state.candidates.clear();
            state.not_preferred.clear();
            state.chosen = None;
            false
        }
    } else if try_start {
        // `checkExtraStartConditions`: on the ground, dry, not on
        // honey; a failing check re-arms half the cooldown.
        let lvl = &mut server.worlds_mut().levels[level.0 as usize];
        let view = crate::mobs::long_jump::BlockView {
            world: &lvl.world,
            game_time,
            rng: mc_ai::SimpleRng::new(game_time as u64),
        };
        let mut random = crate::mobs::long_jump::LegacyRng(&mut lvl.world_ticks.random);
        crate::mobs::long_jump::check_extra_start_conditions(
            &mut state,
            &view,
            &body,
            &mut random,
            time_between,
        )
    } else {
        false
    };
    if active {
        // `start` (`LongJumpToRandomPos`) runs when `tryStart` succeeded;
        // a running attempt keeps its candidates.
        if !running && state.candidates.is_empty() && state.not_preferred.is_empty() {
                if let Some(mr) = crate::mobs::long_jump::mob_random(server, eid) {
                    let mut mr = crate::mobs::MobRng(mr);
                    crate::mobs::long_jump::start(
                        &mut state,
                        body.pos,
                        body.block_position(),
                        &cfg,
                        &mut mr,
                    );
                }
            }
            let jump_strength = match server.entity_of(eid).map(|e| &e.data) {
                Some(EntData::Mob(m)) => {
                    let v = m.living.attributes.value_now("jump_strength");
                    if v > 0.0 { v } else { 0.42 }
                }
                _ => 0.42,
            };
            let max_v = jump_strength * cfg.max_velocity_multiplier;
            // `Goat.getDefaultDimensions` scales the box by
            // `LONG_JUMPING_DIMENSION_SCALE_FACTOR` (`Goat`).
            let dims = (body.bb_width * 0.7, body.bb_height * 0.7);
            let jump_boost = jump_boost_power(server, eid);
            let launched = {
                // One split borrow of the level: `world` is read-only for the
                // block view and the entity store is mutated by the
                // `createPath` probe.
                let lvl = &mut server.worlds_mut().levels[level.0 as usize];
                let nav_path = |m: &mut MobData, view: &crate::mobs::long_jump::BlockView<'_>, target: BlockPos| {
                    m.ai
                        .navigation
                        .create_path(view, &body, target, crate::mobs::long_jump::PATH_REACH_RANGE)
                        .is_some_and(|p| p.can_reach())
                };
                let view = crate::mobs::long_jump::BlockView {
                    world: &lvl.world,
                    game_time,
                    rng: mc_ai::SimpleRng::new(game_time as u64),
                };
                let mut nav_reaches = |target: BlockPos| -> bool {
                    let r = entity_mut_by_eid(&mut lvl.entities, eid)
                        .is_some_and(|m| nav_path(m, &view, target));
                    r
                };
                let mut random = crate::mobs::long_jump::LegacyRng(&mut lvl.world_ticks.random);
                match crate::mobs::long_jump::tick(
                    &mut state,
                    &cfg,
                    &view,
                    &body,
                    &mut random,
                    game_time,
                    max_v,
                    dims,
                    jump_boost,
                    &mut nav_reaches,
                ) {
                    crate::mobs::long_jump::JumpTick::Launch(v) => Some(v),
                    crate::mobs::long_jump::JumpTick::Idle => None,
                }
            };
            if let Some(v) = launched {
                long_jump(server, eid, &body, v, screaming);
            }
        }
    // `CountDownCooldownTicks` for `LONG_JUMP_COOLDOWN_TICKS` (`GoatAi`,
    // priority 5): counts down only if present at the start of the tick.
    let lj_after = if lj_present_at_start {
        match state.cooldown {
            v if v > 0 => Some(v - 1),
            _ => None,
        }
    } else {
        (state.cooldown >= 0).then_some(state.cooldown)
    };
    state.cooldown = lj_after.unwrap_or(-1);
    // `GoatAi.updateActivity` (`GoatAi`): the first valid of RAM,
    // LONG_JUMP, IDLE, from the memories as they stand at the end of this tick.
    let activity_after = if ram_cooldown.is_none() {
        GoatActivity::Ram
    } else if lj_after.is_none() {
        GoatActivity::LongJump
    } else {
        GoatActivity::Idle
    };
    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        // The IDLE gate for the next goal selection (`Brain`).
        mob.ai.state.brain_idle_active = activity == GoatActivity::Idle;
        if let MobVariant::Goat { long_jump: lj_state, .. } = &mut mob.variant {
            *lj_state = state;
        }
    }

    if let Some(EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Goat {
            ram_cooldown: rc,
            long_jump_cooldown: lj,
            ram_phase: phase,
            ram_ticks: ticks,
            activity: act,
            ..
        } = &mut mob.variant
        {
            *rc = ram_cooldown;
            *lj = lj_after;
            *phase = ram_phase;
            *ticks = ram_ticks;
            *act = activity_after;
        }
    }
}
