//! Type-specific monster goals — `Slime.*Goal` (`Slime`) and
//! `Phantom.*Goal` (`Phantom`).
//!
//! These goals exist because their vanilla classes are inner classes that
//! reach into per-type state the shared goal implementations do not model
//! (the slime's jump-delay move control, the phantom's anchor/attack phases).
//! They write that state onto [`PathMob`]; the server applies it
//! (`gameplay::mobs::slime` / `gameplay::mobs::phantom`).

use mc_data::item::Item;
use mc_data::math::Vec3;

use crate::action::AiAction;
use crate::goal::{Flag, Flags, Goal, GoalCtx};
use crate::targeting::TargetingConditions;
use crate::world::EntityRef;

/// `Slime.SlimeFloatGoal` (`Slime`).
#[derive(Default)]
pub struct SlimeFloatGoal;

impl SlimeFloatGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for SlimeFloatGoal {
    /// `canUse()`: `(isInWater() || isInLava()) && moveControl instanceof
    /// SlimeMoveControl` — the slime family always uses its own control, so
    /// the second clause is constant (`Slime`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.in_water || ctx.mob.in_lava
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `Slime`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.random.next_float() < 0.8 {
            ctx.controls.jump_control.jump();
        }
        ctx.mob.slime_move_to = true;
        ctx.mob.slime_speed_modifier = 1.2;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump, Flag::Move])
    }
}

/// `Slime.SlimeAttackGoal` (`Slime`).
pub struct SlimeAttackGoal {
    grow_tired_timer: i32,
}

impl SlimeAttackGoal {
    pub fn new() -> Self {
        Self { grow_tired_timer: 0 }
    }
}

impl Goal for SlimeAttackGoal {
    /// `Slime`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        match ctx.target() {
            None => false,
            Some(t) => ctx.can_attack(&t),
        }
    }

    /// `start()` — `growTiredTimer = reducedTickDelay(300)`
    /// (`Slime`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.grow_tired_timer = crate::goal::reduced_tick_delay(300);
        let _ = ctx;
    }

    /// `Slime`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = ctx.target() else { return false };
        if !ctx.can_attack(&t) {
            return false;
        }
        self.grow_tired_timer -= 1;
        self.grow_tired_timer > 0
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `Slime`: look at the target, then hand the current yaw to
    /// the slime move control with the `isDealsDamage()` flag.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(t) = ctx.target() {
            let t = ctx.live(&t);
            ctx.mob.look_at(&t, 10.0, 10.0);
        }
        // `isDealsDamage()` = `!isTiny() && isEffectiveAi()` (`Slime`); a magma cube's
        // `canDealDamage()` has no tiny check (`MagmaCube`).
        ctx.mob.slime_dir_rot = ctx.mob.y_rot;
        ctx.mob.slime_aggressive = (ctx.mob.slime_is_magma || ctx.mob.slime_size > 1) && !ctx.mob.no_ai;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// `Slime.SlimeRandomDirectionGoal` (`Slime`).
pub struct SlimeRandomDirectionGoal {
    chosen_degrees: f32,
    next_randomize_time: i32,
}

impl SlimeRandomDirectionGoal {
    pub fn new() -> Self {
        Self {
            chosen_degrees: 0.0,
            next_randomize_time: 0,
        }
    }
}

impl Goal for SlimeRandomDirectionGoal {
    /// `Slime`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.is_none()
            && (ctx.mob.on_ground
                || ctx.mob.in_water
                || ctx.mob.in_lava
                || ctx.mob.has_levitation)
    }

    /// `Slime`: `nextRandomizeTime = adjustedTickDelay(40 +
    /// nextInt(60))` then `chosenDegrees = nextInt(360)`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.next_randomize_time -= 1;
        if self.next_randomize_time <= 0 {
            let delay = 40 + ctx.random.next_int(60);
            self.next_randomize_time = crate::goal::reduced_tick_delay(delay);
            self.chosen_degrees = ctx.random.next_int(360) as f32;
        }
        ctx.mob.slime_dir_rot = self.chosen_degrees;
        ctx.mob.slime_aggressive = false;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// `Slime.SlimeKeepOnJumpingGoal` (`Slime`).
#[derive(Default)]
pub struct SlimeKeepOnJumpingGoal;

impl SlimeKeepOnJumpingGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for SlimeKeepOnJumpingGoal {
    /// `canUse()`: `!this.slime.isPassenger()` (`Slime`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        !ctx.mob.is_passenger
    }

    /// `Slime`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.slime_move_to = true;
        ctx.mob.slime_speed_modifier = 1.0;
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump, Flag::Move])
    }
}

// ---------------------------------------------------------------------------
// SulfurCube — `cubemob/SulfurCube`
// ---------------------------------------------------------------------------

/// `SulfurCubeTemptGoal`'s item predicate (`SulfurCube`):
/// a baby follows `#sulfur_cube_food`, an adult anything
/// `#sulfur_cube_swallowable` (`isSwallowableItem`, `SulfurCube`).
fn sulfur_cube_tempt_item(is_baby: bool, item: Item) -> bool {
    let tag = if is_baby { "sulfur_cube_food" } else { "sulfur_cube_swallowable" };
    mc_data::tags::contains("minecraft:item", tag, item.0)
}

/// `SulfurCube.ALLOWED_ITEMS` (`SulfurCube`) — item entities the
/// search goal may swallow. The vanilla predicate's `!hasPickUpDelay()` half
/// has no `EntityRef` field; the port keeps the alive + swallowable checks.
fn sulfur_cube_allowed_item(e: &EntityRef) -> bool {
    e.is_alive
        && e
            .item
            .is_some_and(|i| mc_data::tags::contains("minecraft:item", "sulfur_cube_swallowable", i.0))
}

/// `SulfurCube.SulfurCubeTemptGoal` (`SulfurCube`) —
/// `TemptGoal.ForNonPathfinders` driven by the cube move control instead of
/// navigation (`stopNavigation` → `setWantedMovement(0.0)`,
/// `navigateTowards` → `lookAt` + `setDirection(yaw, true)`), with the
/// LOOK-only flag set of the vanilla constructor.
pub struct SulfurCubeTemptGoal {
    tempt_range: f64,
    player: Option<EntityRef>,
    calm_down: i32,
    stop_distance: f64,
}

impl SulfurCubeTemptGoal {
    /// `SulfurCube.addBehaviourGoals` (`SulfurCube`): speed 1.0,
    /// `canScare = false`, stop distance 1.0; `TEMPT_RANGE` 8.0
    /// (`SulfurCube.createSulfurCubeAttributes`, `SulfurCube`).
    /// The `canScare` bookkeeping fields of `TemptGoal` (`px/py/pz`,
    /// `pRotX/pRotY`) are dead here (`canScare` is the constant false of the
    /// vanilla constructor) and are not modelled.
    pub fn new() -> Self {
        Self {
            tempt_range: 8.0,
            player: None,
            calm_down: 0,
            stop_distance: 1.0,
        }
    }

    /// `SulfurCubeTemptGoal.stopNavigation` (`SulfurCube`).
    fn stop_navigation(ctx: &mut GoalCtx<'_>) {
        ctx.mob.slime_move_to = true;
        ctx.mob.slime_speed_modifier = 0.0;
    }

    /// `SulfurCubeTemptGoal.navigateTowards` (`SulfurCube`).
    fn navigate_towards(ctx: &mut GoalCtx<'_>, player: &EntityRef) {
        ctx.mob.look_at(player, 10.0, 10.0);
        ctx.mob.slime_dir_rot = ctx.mob.y_rot;
        ctx.mob.slime_aggressive = true;
    }
}

impl Default for SulfurCubeTemptGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for SulfurCubeTemptGoal {
    /// `TemptGoal.canUse` (`TemptGoal`) — the selector is the
    /// baby-aware predicate of `SulfurCube.addBehaviourGoals`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.calm_down > 0 {
            self.calm_down -= 1;
            return false;
        }
        let conditions = TargetingConditions::for_non_combat()
            .ignore_line_of_sight()
            .range(self.tempt_range);
        let is_baby = ctx.mob.is_baby;
        self.player = super::nearest_player(ctx, &conditions, ctx.mob.pos, |p| {
            sulfur_cube_tempt_item(is_baby, p.main_hand) || sulfur_cube_tempt_item(is_baby, p.off_hand)
        });
        self.player.is_some()
    }

    /// `TemptGoal.canContinueToUse` (`TemptGoal`) — `canScare` is
    /// false (`SulfurCube.addBehaviourGoals`), so the scare bookkeeping is
    /// skipped.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.player.is_none() {
            return false;
        }
        self.can_use(ctx)
    }

    /// `TemptGoal.start` (`TemptGoal`) — only the scare
    /// bookkeeping is skipped (`canScare` is constant false).
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {}

    /// `TemptGoal.stop` (`TemptGoal`).
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        self.player = None;
        Self::stop_navigation(ctx);
        self.calm_down = crate::goal::reduced_tick_delay(100);
    }

    /// `TemptGoal.tick` (`TemptGoal`) with the
    /// `SulfurCubeTemptGoal` hooks.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(player) = self.player.as_ref().map(|p| ctx.live(p)) else {
            return;
        };
        ctx.controls.look_control.set_look_at_target(
            &player,
            ctx.mob.max_head_y_rot + 20.0,
            ctx.mob.max_head_x_rot,
        );
        if ctx.mob.distance_to_sqr_ref(&player) < self.stop_distance * self.stop_distance {
            Self::stop_navigation(ctx);
        } else {
            Self::navigate_towards(ctx, &player);
        }
    }

    /// `SulfurCubeTemptGoal`'s constructor `setFlags(EnumSet.of(LOOK))`
    /// (`SulfurCube`).
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

/// `SulfurCube.SulfurCubeSearchForItemsGoal` (`SulfurCube`) —
/// finds the nearest swallowable item entity in the box inflated by
/// `(8, 8, 8)` and steers the cube move control at it. The server applies
/// the actual pickup in `gameplay::mobs::sulfur_cube` (the goal only looks
/// and steers).
pub struct SulfurCubeSearchForItemsGoal {
    target_item: Option<EntityRef>,
}

impl SulfurCubeSearchForItemsGoal {
    pub fn new() -> Self {
        Self { target_item: None }
    }
}

impl Default for SulfurCubeSearchForItemsGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for SulfurCubeSearchForItemsGoal {
    /// `SulfurCubeSearchForItemsGoal.canUse` (`SulfurCube`):
    /// `!isBaby() && pickupTimer <= 0` then `getNearestEntity` over the
    /// inflated box (`ALLOWED_ITEMS`). The box filter is a spherical 8·√3
    /// scan plus a min-distance pick (the port's `nearby_entities` is
    /// spherical).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.is_baby || !ctx.mob.cube_pickup_ready {
            return false;
        }
        let mut best: Option<(f64, EntityRef)> = None;
        for e in ctx.world.nearby_entities(ctx.mob.pos, 8.0 * 1.7320508) {
            if e.type_name != "minecraft:item" || !sulfur_cube_allowed_item(&e) {
                continue;
            }
            let d = e.distance_to_sqr(ctx.mob.pos);
            if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, e));
            }
        }
        self.target_item = best.map(|(_, e)| e);
        self.target_item.is_some()
    }

    /// `SulfurCubeSearchForItemsGoal.tick` (`SulfurCube`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(item) = self.target_item.as_ref().map(|e| ctx.live(e)) else {
            return;
        };
        ctx.mob.look_at(&item, 10.0, 10.0);
        ctx.mob.slime_dir_rot = ctx.mob.y_rot;
        ctx.mob.slime_aggressive = true;
    }

    /// `SulfurCubeSearchForItemsGoal`'s constructor `setFlags(LOOK)`
    /// (`SulfurCube`).
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Look])
    }
}

// ---------------------------------------------------------------------------
// Phantom — `Phantom`
// ---------------------------------------------------------------------------

/// `Phantom.PhantomAttackPlayerTargetGoal` (`Phantom`): a 64-block
/// player scan every `reducedTickDelay(60)` ticks inside the mob's box
/// inflated by `(16, 64, 16)`, highest-Y player first.
pub struct PhantomAttackPlayerTargetGoal {
    next_scan_tick: i32,
}

impl PhantomAttackPlayerTargetGoal {
    pub fn new() -> Self {
        Self {
            next_scan_tick: crate::goal::reduced_tick_delay(20),
        }
    }
}

impl Default for PhantomAttackPlayerTargetGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for PhantomAttackPlayerTargetGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.next_scan_tick > 0 {
            self.next_scan_tick -= 1;
            return false;
        }
        self.next_scan_tick = crate::goal::reduced_tick_delay(60);
        let hw = ctx.mob.bb_width as f64 * 0.5;
        let hh = ctx.mob.bb_height as f64 * 0.5;
        let (x0, x1) = (ctx.mob.pos.x - hw - 16.0, ctx.mob.pos.x + hw + 16.0);
        let (y0, y1) = (ctx.mob.pos.y - hh - 64.0, ctx.mob.pos.y + hh + 64.0);
        let (z0, z1) = (ctx.mob.pos.z - hw - 16.0, ctx.mob.pos.z + hw + 16.0);
        let mut players: Vec<EntityRef> = ctx
            .world
            .nearby_players(ctx.mob.pos, 64.0)
            .into_iter()
            .filter(|p| {
                p.pos.x >= x0 && p.pos.x <= x1 && p.pos.y >= y0 && p.pos.y <= y1
                    && p.pos.z >= z0 && p.pos.z <= z1
            })
            .collect();
        // `players.sort(Comparator.comparing(Entity::getY).reversed())`.
        players.sort_by(|a, b| b.pos.y.partial_cmp(&a.pos.y).unwrap_or(std::cmp::Ordering::Equal));
        for p in players {
            if ctx.can_attack(&p) {
                ctx.set_target(Some(&p));
                return true;
            }
        }
        false
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        match ctx.target() {
            None => false,
            Some(t) => ctx.can_attack(&t),
        }
    }
}

/// `Phantom.PhantomAttackStrategyGoal` (`Phantom`): the
/// circle→swoop phase timer and the anchor placement above the target.
pub struct PhantomAttackStrategyGoal {
    next_sweep_tick: i32,
}

impl PhantomAttackStrategyGoal {
    pub fn new() -> Self {
        Self { next_sweep_tick: 0 }
    }
}

impl Default for PhantomAttackStrategyGoal {
    fn default() -> Self {
        Self::new()
    }
}

/// `Phantom.AttackPhase` (`Phantom`).
pub const PHANTOM_PHASE_CIRCLE: i32 = 0;
pub const PHANTOM_PHASE_SWOOP: i32 = 1;

impl Goal for PhantomAttackStrategyGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        match ctx.target() {
            None => false,
            Some(t) => ctx.can_attack(&t),
        }
    }

    /// `Phantom`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.next_sweep_tick = self.adjusted_tick_delay(10);
        ctx.mob.phantom_phase = PHANTOM_PHASE_CIRCLE;
        set_anchor_above_target(ctx);
    }

    /// `stop()` — `Phantom`: the next circle starts
    /// `10 + nextInt(20)` blocks above the old anchor's heightmap column.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.mob.phantom_anchor_set {
            let a = ctx.mob.phantom_anchor;
            let above = 10 + ctx.random.next_int(20);
            let y = ctx.world.get_floor_level(a) as i32 + above;
            ctx.mob.phantom_anchor = mc_data::math::BlockPos::new(a.x, y, a.z);
        }
    }

    /// `Phantom`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.mob.phantom_phase == PHANTOM_PHASE_CIRCLE {
            self.next_sweep_tick -= 1;
            if self.next_sweep_tick <= 0 {
                ctx.mob.phantom_phase = PHANTOM_PHASE_SWOOP;
                set_anchor_above_target(ctx);
                self.next_sweep_tick = self.adjusted_tick_delay((8 + ctx.random.next_int(4)) * 20);
                ctx.actions.push(AiAction::MobSound {
                    name: "minecraft:entity.phantom.swoop",
                    volume: 10.0,
                    pitch: 0.95 + ctx.random.next_float() * 0.1,
                });
            }
        }
    }
}

/// `Phantom.PhantomAttackStrategyGoal.setAnchorAboveTarget`
/// (`Phantom`).
fn set_anchor_above_target(ctx: &mut GoalCtx<'_>) {
    let Some(t) = ctx.target() else { return };
    if !ctx.mob.phantom_anchor_set {
        return;
    }
    let bp = t.block_pos();
    let mut y = bp.y + 20 + ctx.random.next_int(20);
    let sea = ctx.world.sea_level();
    if y < sea {
        y = sea + 1;
    }
    ctx.mob.phantom_anchor = mc_data::math::BlockPos::new(bp.x, y, bp.z);
}

/// `Phantom.PhantomCircleAroundAnchorGoal` (`Phantom`).
pub struct PhantomCircleAroundAnchorGoal {
    angle: f32,
    distance: f32,
    height: f32,
    clockwise: f32,
}

impl PhantomCircleAroundAnchorGoal {
    pub fn new() -> Self {
        Self {
            angle: 0.0,
            distance: 0.0,
            height: 0.0,
            clockwise: 1.0,
        }
    }

    fn select_next(&mut self, ctx: &mut GoalCtx<'_>) {
        if !ctx.mob.phantom_anchor_set {
            let bp = ctx.mob.block_position();
            ctx.mob.phantom_anchor = bp;
            ctx.mob.phantom_anchor_set = true;
        }
        // `Phantom`.
        self.angle += self.clockwise * 15.0 * 0.017453292;
        let a = ctx.mob.phantom_anchor;
        ctx.mob.phantom_move_target = Vec3::new(
            a.x as f64 + f64::from(self.distance * mc_rules::mth::cos(f64::from(self.angle))),
            a.y as f64 + (-4.0 + self.height) as f64,
            a.z as f64 + f64::from(self.distance * mc_rules::mth::sin(f64::from(self.angle))),
        );
    }

    fn touching_target(&self, ctx: &GoalCtx<'_>) -> bool {
        ctx.mob.distance_to_sqr_vec(ctx.mob.phantom_move_target) < 4.0
    }
}

impl Default for PhantomCircleAroundAnchorGoal {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for PhantomCircleAroundAnchorGoal {
    /// `Phantom`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.is_none() || ctx.mob.phantom_phase == PHANTOM_PHASE_CIRCLE
    }

    /// `Phantom`.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.distance = 5.0 + ctx.random.next_float() * 10.0;
        self.height = -4.0 + ctx.random.next_float() * 9.0;
        self.clockwise = if ctx.random.next_int(2) == 0 { 1.0 } else { -1.0 };
        self.select_next(ctx);
    }

    /// `Phantom`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if ctx.random.next_int(self.adjusted_tick_delay(350)) == 0 {
            self.height = -4.0 + ctx.random.next_float() * 9.0;
        }
        if ctx.random.next_int(self.adjusted_tick_delay(250)) == 0 {
            self.distance += 1.0;
            if self.distance > 15.0 {
                self.distance = 5.0;
                self.clockwise = -self.clockwise;
            }
        }
        if ctx.random.next_int(self.adjusted_tick_delay(450)) == 0 {
            self.angle = ctx.random.next_float() * 2.0 * std::f32::consts::PI;
            self.select_next(ctx);
        }
        if self.touching_target(ctx) {
            self.select_next(ctx);
        }
        let bp = ctx.mob.block_position();
        if ctx.mob.phantom_move_target.y < ctx.mob.pos.y
            && !ctx.world.is_air(mc_data::math::BlockPos::new(bp.x, bp.y - 1, bp.z))
        {
            self.height = self.height.max(1.0);
            self.select_next(ctx);
        }
        if ctx.mob.phantom_move_target.y > ctx.mob.pos.y
            && !ctx.world.is_air(mc_data::math::BlockPos::new(bp.x, bp.y + 1, bp.z))
        {
            self.height = self.height.min(-1.0);
            self.select_next(ctx);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Phantom.PhantomSweepAttackGoal` (`Phantom`).
#[derive(Default)]
pub struct PhantomSweepAttackGoal;

impl PhantomSweepAttackGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for PhantomSweepAttackGoal {
    /// `Phantom`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.target.is_some() && ctx.mob.phantom_phase == PHANTOM_PHASE_SWOOP
    }

    /// `Phantom` (the cat-scare branch is omitted — cats are not
    /// ported, so `isScaredOfCat` can never be set).
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(t) = ctx.target() else { return false };
        if !t.is_alive {
            return false;
        }
        if t.is_player && (t.is_spectator || t.is_creative) {
            return false;
        }
        ctx.mob.target.is_some() && ctx.mob.phantom_phase == PHANTOM_PHASE_SWOOP
    }

    /// `Phantom`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.set_target(None);
        ctx.mob.phantom_phase = PHANTOM_PHASE_CIRCLE;
    }

    /// `Phantom`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let Some(t) = ctx.target() else { return };
        let t = ctx.live(&t);
        // `moveTargetPoint = new Vec3(target.getX(), target.getY(0.5),
        // target.getZ())`.
        ctx.mob.phantom_move_target =
            Vec3::new(t.pos.x, t.pos.y + t.bb_height as f64 * 0.5, t.pos.z);
        // `getBoundingBox().inflate(0.2).intersects(target.getBoundingBox())`.
        // `wasHurtRecently()` (`LivingEntity`, 26.3) is
        // `hurtTime > 0` — the named predicate replaced the open-coded test
        // at `Phantom`.
        let mutated = ctx.mob.horizontal_collision || ctx.mob.hurt_time > 0;
        let hit = {
            let inflated = inflate(ctx.mob.bounding_box(), 0.20000000298023224);
            inflated.intersects(&crate::world::entity_box(&t))
        };
        if hit {
            ctx.actions.push(AiAction::PhantomAttack { target: t.id });
            ctx.mob.phantom_phase = PHANTOM_PHASE_CIRCLE;
            ctx.actions.push(AiAction::LevelEvent {
                event: 1039,
                pos: ctx.mob.block_position(),
                data: 0,
            });
        } else if mutated {
            ctx.mob.phantom_phase = PHANTOM_PHASE_CIRCLE;
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `AABB.inflate(d)` for the sweep bite gate.
fn inflate(a: mc_data::math::Aabb, d: f64) -> mc_data::math::Aabb {
    mc_data::math::Aabb::new(
        a.min_x - d,
        a.min_y - d,
        a.min_z - d,
        a.max_x + d,
        a.max_y + d,
        a.max_z + d,
    )
}

/// `Enderman.EndermanFreezeWhenLookedAt` (`Enderman`): a player
/// target that is staring freezes the enderman (`Flag.JUMP|Flag.MOVE`) when
/// within 16 blocks.
pub struct EndermanFreezeWhenLookedAt {
    target: Option<EntityRef>,
}

impl EndermanFreezeWhenLookedAt {
    pub fn new() -> Self {
        Self { target: None }
    }
}

impl Default for EndermanFreezeWhenLookedAt {
    fn default() -> Self {
        Self::new()
    }
}

impl Goal for EndermanFreezeWhenLookedAt {
    /// `Enderman`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        self.target = ctx.target();
        let Some(t) = self.target.clone() else { return false };
        if !t.is_player {
            return false;
        }
        if t.distance_to_sqr(ctx.mob.pos) > 256.0 {
            return false;
        }
        ctx.world.is_being_stared_by(t.id, ctx.mob.pos, ctx.mob.eye_y())
    }

    /// `start()` — `getNavigation().stop()` (`Enderman`).
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.nav.stop();
    }

    /// `tick()` — keep looking at the staring player (`Enderman`).
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if let Some(t) = self.target.clone() {
            let t = ctx.live(&t);
            ctx.mob.look_at(&t, 10.0, 10.0);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Jump, Flag::Move])
    }
}

/// `Blaze.BlazeAttackGoal` (`Blaze`): melee inside 2 blocks,
/// otherwise a 60-tick charge then a 3-shot small-fireball volley (6 ticks
/// apart) followed by a 100-tick rest, while the target is in line of sight
/// and inside the follow range.
#[derive(Default)]
pub struct BlazeAttackGoal {
    attack_step: i32,
    attack_time: i32,
    last_seen: i32,
}

impl BlazeAttackGoal {
    pub fn new() -> Self {
        Self::default()
    }

    /// `RandomSource.triangle(mode, deviation)` = `mode + deviation *
    /// (nextDouble() - nextDouble())`.
    fn triangle(ctx: &mut GoalCtx<'_>, mode: f64, deviation: f64) -> f64 {
        mode + deviation * (ctx.random.next_double() - ctx.random.next_double())
    }

    /// Harness hook (`parity-probe mob_combat`): seeds the attack timer and the sight counter, which the goal keeps from
    /// tick to tick (`BlazeAttackGoal.start` resets only `attackStep`, `Blaze`).
    pub fn seed_parity_state(&mut self, attack_time: i32, last_seen: i32) {
        self.attack_time = attack_time;
        self.last_seen = last_seen;
    }

    /// Harness hook: `(attackStep, attackTime, lastSeen)` for the trace.
    pub fn parity_state(&self) -> (i32, i32, i32) {
        (self.attack_step, self.attack_time, self.last_seen)
    }
}

impl Goal for BlazeAttackGoal {
    /// `canUse`.
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.target().is_some_and(|t| t.is_alive && ctx.can_attack(&t))
    }

    /// `start`.
    fn start(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.attack_step = 0;
    }

    /// `stop`.
    fn stop(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.actions.push(AiAction::BlazeCharged(false));
        self.last_seen = 0;
    }

    fn requires_update_every_tick(&self) -> bool {
        true
    }

    /// `tick`.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        self.attack_time -= 1;
        let Some(target) = ctx.target() else { return };
        let los = ctx.has_line_of_sight(&target);
        if los {
            self.last_seen = 0;
        } else {
            self.last_seen += 1;
        }
        let mob_pos = ctx.mob.pos;
        // `blaze.distanceToSqr(target)` (positions, not boxes).
        let distance = ctx.mob.distance_to_sqr_ref(&target);
        let follow = ctx.mob.follow_range;
        if distance < 4.0 {
            if !los {
                return;
            }
            if self.attack_time <= 0 {
                self.attack_time = 20;
                ctx.actions.push(AiAction::MeleeAttack { target: target.id });
            }
            ctx.controls
                .move_control
                .set_wanted_position(target.pos.x, target.pos.y, target.pos.z, 1.0);
        } else if distance < follow * follow && los {
            let xd = target.pos.x - mob_pos.x;
            // `target.getY(0.5) - blaze.getY(0.5)`: box mid-heights.
            let yd = (target.pos.y + target.bb_height as f64 * 0.5)
                - (mob_pos.y + ctx.mob.bb_height as f64 * 0.5);
            let zd = target.pos.z - mob_pos.z;
            if self.attack_time <= 0 {
                self.attack_step += 1;
                if self.attack_step == 1 {
                    self.attack_time = 60;
                    ctx.actions.push(AiAction::BlazeCharged(true));
                } else if self.attack_step <= 4 {
                    self.attack_time = 6;
                } else {
                    self.attack_time = 100;
                    self.attack_step = 0;
                    ctx.actions.push(AiAction::BlazeCharged(false));
                }
                if self.attack_step > 1 {
                    let sqd = distance.sqrt().sqrt() * 0.5;
                    // `if (!isSilent()) levelEvent(1018, blockPosition())` —
                    // the server drops it for silent mobs.
                    ctx.actions.push(AiAction::LevelEvent {
                        event: 1018,
                        pos: mc_data::math::BlockPos::new(
                            mob_pos.x.floor() as i32,
                            mob_pos.y.floor() as i32,
                            mob_pos.z.floor() as i32,
                        ),
                        data: 0,
                    });
                    let x = Self::triangle(ctx, xd, 2.297 * sqd);
                    let z = Self::triangle(ctx, zd, 2.297 * sqd);
                    ctx.actions.push(AiAction::ShootSmallFireball { dir: Vec3::new(x, yd, z) });
                }
            }
            ctx.controls.look_control.set_look_at_target(&target, 10.0, 10.0);
        } else if self.last_seen < 5 {
            ctx.controls
                .move_control
                .set_wanted_position(target.pos.x, target.pos.y, target.pos.z, 1.0);
        }
    }

    /// `EnumSet.of(MOVE, LOOK)`.
    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move, Flag::Look])
    }
}
