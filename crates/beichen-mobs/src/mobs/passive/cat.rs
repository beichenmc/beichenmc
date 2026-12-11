//! Cat — `Cat`.
//!
//! The owner-bed goals, each a `Goal` whose writes are `AiAction`s the host applies here:
//! - `Cat.CatRelaxOnOwnerGoal` (priority 3, `Cat`): a tame cat whose owner sleeps on a
//!   bed walks to the spot beside the bed's head, relaxes there, and lies down after 16 ticks. Leaving
//!   the bed pays the morning gift (`CatMorningGift`).
//! - `Cat.CatLieOnBlockGoal` (priority 5, `CatLieOnBlockGoal`, 26.3 —
//!   renamed from `CatLieOnBedGoal`): a tame cat that is not lying walks to an
//!   empty bed and lies on it.
//! - `Cat.CatSitOnBlockGoal` (priority 7, `CatSitOnBlockGoal`): a tame cat sits on a nearby block:
//!   an empty chest, a lit furnace, or a bed's foot.
//!
//! The state the goals read is the species snapshot (`PathMob.species`, see [`fill_species`]). The
//! tamable part (`TamableView`) is `TamableAnimal`'s, shared with wolves and parrots: they fill it the
//! same way, so this module's goals read tame and ordered-to-sit without any per-species `GoalCtx`.
//!
//! `SitWhenOrderedToGoal` (priority 2) and `FollowOwnerGoal` (6) are the shared goals in `pets`
//! (`Cat`); `OcelotAttackGoal` (9) is a documented omission of that module.

use beichen_player::entity::leash::LeashHolder;
use mc_ai::goal::reduced_tick_delay;
use mc_ai::goals::MoveToBlockGoal;
use mc_ai::world::{CatView, TamableView};
use mc_ai::{AiAction, Flag, Flags, Goal, GoalCtx, GoalSelector, MobWorld, PathMob};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `Cat.CatRelaxOnOwnerGoal.canUse`: the owner's feet within 10 blocks (`distanceToSqr <= 100`).
const RELAX_RANGE_SQR: f64 = 100.0;
/// `Cat`: the cat lies down once it has been on the bed longer than `adjustedTickDelay(16)`.
const LIE_AFTER_TICKS: i32 = 16;
/// `Cat`: the owner must have slept this long for a morning gift.
const GIFT_SLEEP_TICKS: i32 = 100;

/// Registers the cat's owner-bed goals (`Cat.registerGoals`, `Cat`).
pub fn add_goals(goals: &mut GoalSelector) {
    goals.add_goal(3, Box::new(CatRelaxOnOwnerGoal::default()));
    goals.add_goal(5, Box::new(CatLieOnBlockGoal::new()));
    goals.add_goal(7, Box::new(CatSitOnBlockGoal::new()));
}

/// Snapshots the cat's pose state into `state.species.cat` before the goal pass; `None` for every
/// other species. The `TamableAnimal` half (`state.species.tamable`) is filled for every tamed
/// species by [`super::pets::fill_tamable`], called beside this one.
pub fn fill_species(state: &mut PathMob, mob: &MobData) {
    state.species.cat = match &mob.variant {
        MobVariant::Cat { lying, relaxed, sitting_pose, .. } => {
            Some(CatView { lying: *lying, relaxed: *relaxed, sitting_pose: *sitting_pose })
        }
        _ => None,
    };
}

/// The cat's tamable snapshot (`TamableAnimal`), `None` for a non-tamable mob.
fn tamable(ctx: &GoalCtx<'_>) -> Option<TamableView> {
    ctx.mob.species.tamable
}

/// The cat's pose snapshot, `None` for a non-cat.
fn cat_pose(ctx: &GoalCtx<'_>) -> Option<CatView> {
    ctx.mob.species.cat
}

/// `Vec3.distanceToSqr` between two feet positions.
fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `BedBlock.FACING` read as the step to the cell opposite the head (`ownerPos.relative(dir.opposite())`).
fn opposite_step(facing: &str) -> Option<(i32, i32)> {
    Some(match facing {
        "north" => (0, 1),
        "south" => (0, -1),
        "west" => (1, 0),
        "east" => (-1, 0),
        _ => return None,
    })
}

/// `CatRelaxOnOwnerGoal.canUse`'s spot: the owner's block must be a bed (`BlockTags.BEDS`), and the spot is
/// the cell beside its head, opposite `FACING`. `None` when the owner is not on a bed.
fn bed_spot(world: &dyn MobWorld, owner_block: BlockPos) -> Option<BlockPos> {
    let state = world.block_state(owner_block);
    if !state.is_in_tag("minecraft:beds") {
        return None;
    }
    Some(match state.property("facing").as_deref().and_then(opposite_step) {
        Some((dx, dz)) => BlockPos::new(owner_block.x + dx, owner_block.y, owner_block.z + dz),
        None => owner_block,
    })
}

/// `CatRelaxOnOwnerGoal.spaceIsOccupied` (`Cat`): another cat lying or relaxed within the
/// spot's box inflated by 2 (`AABB(goalPos).inflate(2.0)`, a 2.5 half-extent about the cell centre).
fn bed_spot_occupied(ctx: &GoalCtx<'_>, spot: BlockPos) -> bool {
    let center = Vec3::new(spot.x as f64 + 0.5, spot.y as f64 + 0.5, spot.z as f64 + 0.5);
    ctx.world
        .entities_in_box(center, 2.5, 2.5, 2.5)
        .iter()
        .any(|e| e.cat_resting && e.id != ctx.mob.eid)
}

/// `CatRelaxOnOwnerGoal` (`Cat`).
#[derive(Default)]
struct CatRelaxOnOwnerGoal {
    owner: Option<u128>,
    goal_pos: Option<BlockPos>,
    on_bed_ticks: i32,
}

impl Goal for CatRelaxOnOwnerGoal {
    /// `CatRelaxOnOwnerGoal.canUse`: a tame cat not ordered to sit, whose owner sleeps within 10 blocks on
    /// a bed, and whose spot is not taken.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = tamable(ctx) else { return false };
        if !t.tame || t.ordered_to_sit {
            return false;
        }
        let Some(uuid) = t.owner else { return false };
        let Some(owner) = ctx.world.owner_view(uuid) else { return false };
        if !owner.sleeping || dist_sqr(ctx.mob.pos, owner.feet) > RELAX_RANGE_SQR {
            return false;
        }
        let Some(spot) = bed_spot(ctx.world, owner.block) else { return false };
        self.owner = Some(uuid);
        self.goal_pos = Some(spot);
        !bed_spot_occupied(ctx, spot)
    }

    /// `CatRelaxOnOwnerGoal.canContinueToUse`: the same gates, with the owner still asleep.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = tamable(ctx) else { return false };
        if !t.tame || t.ordered_to_sit {
            return false;
        }
        let Some(uuid) = self.owner else { return false };
        let Some(owner) = ctx.world.owner_view(uuid) else { return false };
        owner.sleeping && self.goal_pos.is_some_and(|spot| !bed_spot_occupied(ctx, spot))
    }

    /// `CatRelaxOnOwnerGoal.start`: stand up, then walk to the spot at speed 1.1.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(spot) = self.goal_pos {
            ctx.actions.push(AiAction::SetCatSittingPose(false));
            ctx.nav.move_to_xyz(ctx.world, ctx.mob, spot.x as f64, spot.y as f64, spot.z as f64, 1.1);
        }
    }

    /// `CatRelaxOnOwnerGoal.tick` (`Cat`): keep walking to the spot; once beside the owner,
    /// relax, look at the owner, and lie down after `adjustedTickDelay(16)` ticks on the bed.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let (Some(uuid), Some(spot)) = (self.owner, self.goal_pos) else { return };
        let Some(owner) = ctx.world.owner_view(uuid) else { return };
        ctx.actions.push(AiAction::SetCatSittingPose(false));
        ctx.nav.move_to_xyz(ctx.world, ctx.mob, spot.x as f64, spot.y as f64, spot.z as f64, 1.1);
        if dist_sqr(ctx.mob.pos, owner.feet) < 2.5 {
            self.on_bed_ticks += 1;
            if self.on_bed_ticks > reduced_tick_delay(LIE_AFTER_TICKS) {
                ctx.actions.push(AiAction::SetCatLying(true));
                ctx.actions.push(AiAction::SetCatRelaxed(false));
            } else {
                // `Cat.lookAt(ownerPlayer, 45.0F, 45.0F)`: toward the owner's eyes, which sit at
                // the sleeping pose height while the owner is in bed.
                let eye_h = super::pets::owner_eye_height(&owner);
                ctx.controls.look_control.set_look_at(owner.feet.x, owner.feet.y + eye_h, owner.feet.z, 45.0, 45.0);
                ctx.actions.push(AiAction::SetCatRelaxed(true));
            }
        } else {
            ctx.actions.push(AiAction::SetCatLying(false));
        }
    }

    /// `CatRelaxOnOwnerGoal.stop` (`Cat`): stop lying; with the owner asleep at least 100
    /// ticks, the host may pay the morning gift (`CatMorningGift`); then the relax state and the path end.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetCatLying(false));
        if let Some(owner) = self.owner.and_then(|uuid| ctx.world.owner_view(uuid)) {
            if owner.sleep_timer >= GIFT_SLEEP_TICKS {
                let chance = ctx.world.cat_waking_up_gift_chance(ctx.mob.block_position());
                ctx.actions.push(AiAction::CatMorningGift { chance });
            }
        }
        self.on_bed_ticks = 0;
        ctx.actions.push(AiAction::SetCatRelaxed(false));
        ctx.nav.stop();
    }
}

/// `CatLieOnBlockGoal.isValidTarget` (`CatLieOnBlockGoal`, 26.3):
/// the cell above is empty and the cell is in `#minecraft:cats_can_lie_on`
/// (26.3 renamed the goal from `CatLieOnBedGoal` and replaced its
/// `BlockTags.BEDS` test with the tag, which currently holds
/// `#minecraft:beds` only — `data/minecraft/tags/block/cats_can_lie_on.json`).
fn is_cat_lie_target(world: &dyn MobWorld, pos: BlockPos) -> bool {
    world.is_air(BlockPos::new(pos.x, pos.y + 1, pos.z))
        && world.block_state(pos).is_in_tag("minecraft:cats_can_lie_on")
}

/// `CatLieOnBlockGoal` (`CatLieOnBlockGoal`, 26.3):
/// `MoveToBlockGoal(cat, 1.1, 8, 6)` with the search from -2, and the start
/// delay of 40 ticks (`nextStartTick`, which the base's random interval
/// replaces).
struct CatLieOnBlockGoal {
    inner: MoveToBlockGoal,
}

impl CatLieOnBlockGoal {
    fn new() -> Self {
        Self { inner: MoveToBlockGoal::new(1.1, 8, 6).with_vertical_search_start(-2) }
    }
}

impl Goal for CatLieOnBlockGoal {
    /// `CatLieOnBlockGoal.canUse`: tame, not ordered to sit, not lying, and the base `MoveToBlockGoal.canUse`
    /// with the 40-tick start delay.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = tamable(ctx) else { return false };
        if !t.tame || t.ordered_to_sit || cat_pose(ctx).is_some_and(|c| c.lying) {
            return false;
        }
        if self.inner.next_start_tick > 0 {
            self.inner.next_start_tick -= 1;
            return false;
        }
        self.inner.next_start_tick = 40;
        self.inner.find_nearest_block(ctx, |c, pos| is_cat_lie_target(c.world, pos))
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.base_can_continue_to_use(ctx, |c, pos| is_cat_lie_target(c.world, pos))
    }

    /// `MoveToBlockGoal.requiresUpdateEveryTick` (`MoveToBlockGoal`)
    /// returns TRUE, and `CatLieOnBlockGoal` does not override it — so vanilla
    /// ticks this goal on EVERY mob tick, including the odd `(tickCount + id)`
    /// ones where `Mob.serverAiStep` only runs `tickRunningGoals(false)`
    /// (`Mob`).
    ///
    /// Inheriting the `Goal` default (`false`) instead would tick it on roughly
    /// half the ticks: `tryTicks` grows at half rate, `shouldRecalculatePath`'s
    /// `tryTicks % 40` cadence lands on different ticks, and `reachedTarget`
    /// can stay stale across the skipped tick — a goal that reached the bed
    /// keeps trying to walk one tick in two.
    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `CatLieOnBlockGoal.start`: stand up, then the base start.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.base_start(ctx);
        ctx.actions.push(AiAction::SetCatSittingPose(false));
    }

    /// `CatLieOnBlockGoal.stop`: no longer lying.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetCatLying(false));
    }

    /// `CatLieOnBlockGoal.tick`: once on the bed the cat lies, and off it the cat does not.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.base_tick(ctx);
        ctx.actions.push(AiAction::SetCatSittingPose(false));
        if !self.inner.is_reached_target() {
            ctx.actions.push(AiAction::SetCatLying(false));
        } else if !cat_pose(ctx).is_some_and(|c| c.lying) {
            ctx.actions.push(AiAction::SetCatLying(true));
        }
    }

    /// `MoveToBlockGoal`'s flags: `MOVE` and `JUMP` (`MoveToBlockGoal`).
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Jump])
    }
}

/// `CatSitOnBlockGoal.isValidTarget` (`CatSitOnBlockGoal`, 26.3):
/// the cell above is empty, the block is in the new `#minecraft:cats_can_sit_on`
/// tag (`CatSitOnBlockGoal`; the tag lists furnace, chest and
/// `#minecraft:beds`, `data/minecraft/tags/block/cats_can_sit_on.json`), and
/// the per-type validation table agrees: a chest nobody has open, a lit
/// furnace, or a bed's foot (`part != head`). Before 26.3 the tag read was
/// absent and the type dispatch was the whole gate.
fn is_sit_spot(world: &dyn MobWorld, pos: BlockPos) -> bool {
    if !world.is_air(BlockPos::new(pos.x, pos.y + 1, pos.z)) {
        return false;
    }
    let state = world.block_state(pos);
    if !state.is_in_tag("minecraft:cats_can_sit_on") {
        return false;
    }
    match state.block().name() {
        "minecraft:chest" => !world.chest_open(pos),
        "minecraft:furnace" => state.property("lit").as_deref() == Some("true"),
        _ => state.is_in_tag("minecraft:beds") && state.property("part").as_deref() != Some("head"),
    }
}

/// `CatSitOnBlockGoal` (`CatSitOnBlockGoal`): `MoveToBlockGoal(cat, 0.8, 8)`, whose vertical range is 1.
struct CatSitOnBlockGoal {
    inner: MoveToBlockGoal,
}

impl CatSitOnBlockGoal {
    fn new() -> Self {
        Self { inner: MoveToBlockGoal::new(0.8, 8, 1) }
    }
}

impl Goal for CatSitOnBlockGoal {
    /// `CatSitOnBlockGoal.canUse`: tame, not ordered to sit, and the base `canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = tamable(ctx) else { return false };
        if !t.tame || t.ordered_to_sit {
            return false;
        }
        self.inner.base_can_use(ctx, |c, pos| is_sit_spot(c.world, pos))
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.inner.base_can_continue_to_use(ctx, |c, pos| is_sit_spot(c.world, pos))
    }

    /// `CatSitOnBlockGoal.start`: stand up, then the base start.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.base_start(ctx);
        ctx.actions.push(AiAction::SetCatSittingPose(false));
    }

    /// `CatSitOnBlockGoal.stop`: stand up.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::SetCatSittingPose(false));
    }

    /// `CatSitOnBlockGoal.tick`: sitting exactly while on the block.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.inner.base_tick(ctx);
        ctx.actions.push(AiAction::SetCatSittingPose(self.inner.is_reached_target()));
    }

    /// `MoveToBlockGoal.requiresUpdateEveryTick` (`MoveToBlockGoal`)
    /// returns TRUE and `CatSitOnBlockGoal` does not override it. Every mob
    /// tick, then — the sit pose this goal pushes each tick
    /// (`CatSitOnBlockGoal`) has to follow `isReachedTarget` on both
    /// parities, or the pose goes stale for a tick each time the selector
    /// takes its `tickRunningGoals(false)` branch (`Mob`).
    fn requires_update_every_tick(&self) -> bool {
        true
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Jump])
    }
}

/// Applies a cat's `AiAction`s to its variant and to the metadata the clients see. A state write
/// pushes its metadata only when the value changes, as `SynchedEntityData.set` does.
pub fn apply_action(server: &mut beichen_state::ServerState, eid: i32, action: &AiAction) {
    match *action {
        AiAction::SetCatLying(value) => set_lying(server, eid, value),
        AiAction::SetCatRelaxed(value) => set_relaxed(server, eid, value),
        AiAction::SetCatSittingPose(value) => set_sitting_pose(server, eid, value),
        AiAction::CatMorningGift { chance } => morning_gift(server, eid, chance),
        _ => {}
    }
}

/// The cat's variant, mutably; `None` for a non-cat.
fn cat_variant_mut(server: &mut beichen_state::ServerState, eid: i32) -> Option<&mut MobVariant> {
    match &mut server.entity_of_mut(eid)?.data {
        EntData::Mob(mob) if matches!(mob.variant, MobVariant::Cat { .. }) => Some(&mut mob.variant),
        _ => None,
    }
}

fn push_meta(server: &mut beichen_state::ServerState, eid: i32, index: u8, value: EntityDataValue) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(index, value));
    }
}

/// `Cat.setLying` — `IS_LYING` (metadata 21).
fn set_lying(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let changed = match cat_variant_mut(server, eid) {
        Some(MobVariant::Cat { lying, .. }) if *lying != value => {
            *lying = value;
            true
        }
        _ => false,
    };
    if changed {
        push_meta(server, eid, 21, EntityDataValue::Boolean(value));
    }
}

/// `Cat.setRelaxStateOne` — `RELAX_STATE_ONE` (metadata 22).
fn set_relaxed(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let changed = match cat_variant_mut(server, eid) {
        Some(MobVariant::Cat { relaxed, .. }) if *relaxed != value => {
            *relaxed = value;
            true
        }
        _ => false,
    };
    if changed {
        push_meta(server, eid, 22, EntityDataValue::Boolean(value));
    }
}

/// `TamableAnimal.setInSittingPose` — the `DATA_FLAGS_ID` byte (metadata 18): bit `0x01` is the sitting
/// pose and bit `0x04` the tame flag (`TamableAnimal`). The pose is the ordered-to-sit flag
/// or the block-sitting pose.
fn set_sitting_pose(server: &mut beichen_state::ServerState, eid: i32, value: bool) {
    let bits = match cat_variant_mut(server, eid) {
        Some(MobVariant::Cat { sitting_pose, sitting, tame, .. }) if *sitting_pose != value => {
            *sitting_pose = value;
            Some(((*sitting || *sitting_pose) as i8) | if *tame { 4 } else { 0 })
        }
        _ => None,
    };
    if let Some(bits) = bits {
        push_meta(server, eid, 18, EntityDataValue::Byte(bits));
    }
}

/// `Cat.CatRelaxOnOwnerGoal.stop` → `giveMorningGift` (`Cat`). The gift is paid when the
/// level's random falls under `chance` (`Cat`). The cat's own random then draws the teleport
/// (`nextInt(11) - 5`, `nextInt(5) - 2`, `nextInt(11) - 5`, `Cat`). The cat drops one
/// `gameplay/cat_morning_gift` roll in front of itself, at its yaw. When leashed, the teleport is
/// centred on the leash holder's block (`Cat`), not the cat's own.
pub fn morning_gift(server: &mut beichen_state::ServerState, eid: i32, chance: f32) {
    let level = server.entity_level(eid);
    if server.level_mut(level).world_ticks.random.next_float() >= chance {
        return;
    }
    let offset = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let r = &mut e.random;
        let x = r.next_int(11) - 5;
        let y = r.next_int(5) - 2;
        let z = r.next_int(11) - 5;
        (x, y, z)
    };
    // `Cat.giveMorningGift` (`Cat`, 26.3): the teleport is centred on the leash holder's
    // `blockPosition()` when leashed, else on the cat's own. A knot holder's block is its pos.
    let Some(own) = server.entity_of(eid).map(|e| {
        BlockPos::new(e.pos.x.floor() as i32, e.pos.y.floor() as i32, e.pos.z.floor() as i32)
    }) else {
        return;
    };
    let holder = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => mob.leash.as_ref().and_then(|l| l.holder),
        _ => None,
    };
    let block = match holder {
        Some(LeashHolder::Knot(pos)) => pos,
        Some(LeashHolder::Entity(h)) => {
            match server.players().players.get(&h).map(|p| p.pos).or_else(|| server.entity_of(h).map(|e| e.pos)) {
                Some(p) => BlockPos::new(p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32),
                None => own,
            }
        }
        None => own,
    };
    crate::mobs::random_teleport(
        server,
        eid,
        (block.x + offset.0) as f64,
        (block.y + offset.1) as f64,
        (block.z + offset.2) as f64,
        // `Cat` (26.3): `randomTeleport(..., false,
        // BlockTags.CAT_DOES_NOT_TELEPORT_TO)`.
        false,
        Some("minecraft:cat_does_not_teleport_to"),
    );
    let Some((cat_block, y_body)) = server.entity_of(eid).map(|e| {
        let block = BlockPos::new(e.pos.x.floor() as i32, e.pos.y.floor() as i32, e.pos.z.floor() as i32);
        let y_body = match &e.data {
            EntData::Mob(mob) => mob.ai.state.y_body_rot,
            _ => 0.0,
        };
        (block, y_body)
    }) else {
        return;
    };
    // `Mth.sin/cos(yBodyRot * 0.017453292F)` (`Cat`): the sine table on the float product.
    let radians = y_body * 0.017_453_292;
    let (sin, cos) = (f64::from(mc_rules::mth::sin(f64::from(radians))), f64::from(mc_rules::mth::cos(f64::from(radians))));
    let at = Vec3::new(cat_block.x as f64 - sin, cat_block.y as f64, cat_block.z as f64 + cos);
    for stack in roll_gift(server, level, eid) {
        // `Cat`: `level.addFreshEntity(new ItemEntity(level, x, y, z, itemStack))`, a bare
        // constructor (pickup delay 0), no scatter.
        crate::entities::spawn_item_ctor(server, level, at, 0, stack);
    }
}

/// One roll of `gameplay/cat_morning_gift` for the cat (the `Cat` as `this_entity`).
fn roll_gift(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, eid: i32) -> Vec<mc_protocol::item::ItemStack> {
    let Some(info) = crate::mobs::mob_entity_info(server, eid) else { return Vec::new() };
    let tables = server.core().loot_tables.clone();
    let Some(table) = tables.get("minecraft:gameplay/cat_morning_gift") else { return Vec::new() };
    let origin = server.entity_of(eid).map(|e| {
        let p = e.feet_pos();
        [p.x, p.y, p.z]
    });
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence("minecraft:gameplay/cat_morning_gift");
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let loot_ctx = mc_loot::LootContext {
        this_entity: Some(&info),
        origin,
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let drops = mc_loot::eval_table_with_tables_and_enchantments(
        table,
        &loot_ctx,
        Some(&tables),
        &enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(level, stream);
    drops
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `BedBlock.FACING` is the head's direction. The spot is the cell opposite it
    /// (`ownerPos.relative(bedDir.getOpposite())`, `Cat`).
    #[test]
    fn the_bed_spot_is_the_cell_opposite_the_head() {
        assert_eq!(opposite_step("east"), Some((-1, 0)), "a bed facing east: the spot is west of the head");
        assert_eq!(opposite_step("west"), Some((1, 0)));
        assert_eq!(opposite_step("north"), Some((0, 1)));
        assert_eq!(opposite_step("south"), Some((0, -1)));
        assert_eq!(opposite_step("bogus"), None);
    }

    /// `MoveToBlockGoal.requiresUpdateEveryTick` (`MoveToBlockGoal`)
    /// is TRUE and neither cat subclass overrides it, so BOTH of the cat's
    /// `MoveToBlockGoal` goals must report `true`.
    ///
    /// This is what `Mob.serverAiStep` consults on the odd
    /// `(tickCount + id)` ticks: `if (idBasedTickCount % 2 != 0 && tickCount > 1)
    /// tickRunningGoals(false)` (`Mob`). A goal that answers
    /// `false` is ticked on only the even parities, so its `tryTicks` advances
    /// at half rate, its `tryTicks % 40` path-recalculation cadence moves to
    /// different ticks, and — for the sit goal, which pushes
    /// `setInSittingPose(isReachedTarget())` from its own `tick` — the pose
    /// stays stale through every skipped tick.
    ///
    /// Both goals answered the `Goal` default (`false`) before this test, which
    /// is exactly the kind of quiet drift that makes a goal "sometimes not
    /// start within the budget" under load.
    #[test]
    fn the_cat_block_goals_tick_every_mob_tick_like_vanilla() {
        let mut goals = GoalSelector::new();
        add_goals(&mut goals);
        let mut seen = Vec::new();
        for w in &goals.available {
            seen.push((w.priority, w.goal.requires_update_every_tick()));
        }
        // Priorities from `Cat.registerGoals` (`Cat`): p3 relax
        // (a plain `Goal`, correctly every-other-tick), p5 lie-on-bed and p7
        // sit-on-block (both `MoveToBlockGoal`).
        assert_eq!(
            seen,
            vec![(3, false), (5, true), (7, true)],
            "p5/p7 inherit MoveToBlockGoal.requiresUpdateEveryTick == true; p3 is a plain Goal"
        );
    }
}
