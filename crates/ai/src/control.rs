//! Move / look / jump / body-rotation controls.
//! Vanilla `{MoveControl,LookControl,JumpControl,BodyRotationControl,FlyingMoveControl}`.

use mc_data::math::{Aabb, BlockPos, Vec3};

use crate::mth;
use crate::pathfinder::PathType;
use crate::world::{MobWorld, PathMob};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveOp {
    Wait,
    MoveTo,
    Strafe,
    Jumping,
}

/// `MoveControl` — `MoveControl`.
pub struct MoveControl {
    pub wanted_x: f64,
    pub wanted_y: f64,
    pub wanted_z: f64,
    pub speed_modifier: f64,
    pub strafe_forwards: f32,
    pub strafe_right: f32,
    pub operation: MoveOp,
}

impl Default for MoveControl {
    fn default() -> Self {
        Self {
            wanted_x: 0.0,
            wanted_y: 0.0,
            wanted_z: 0.0,
            speed_modifier: 0.0,
            strafe_forwards: 0.0,
            strafe_right: 0.0,
            operation: MoveOp::Wait,
        }
    }
}

impl MoveControl {
    pub fn has_wanted(&self) -> bool {
        self.operation == MoveOp::MoveTo
    }

    /// `MoveControl.setWantedPosition` — `MoveControl`.
    pub fn set_wanted_position(&mut self, x: f64, y: f64, z: f64, speed: f64) {
        self.wanted_x = x;
        self.wanted_y = y;
        self.wanted_z = z;
        self.speed_modifier = speed;
        if self.operation != MoveOp::Jumping {
            self.operation = MoveOp::MoveTo;
        }
    }

    pub fn strafe(&mut self, forwards: f32, right: f32) {
        self.operation = MoveOp::Strafe;
        self.strafe_forwards = forwards;
        self.strafe_right = right;
        self.speed_modifier = 0.25;
    }

    pub fn set_wait(&mut self) {
        self.operation = MoveOp::Wait;
    }

    /// `MoveControl.rotlerp` — `MoveControl`.
    pub fn rotlerp(a: f32, b: f32, max: f32) -> f32 {
        let mut diff = mth::wrap_degrees(b - a);
        if diff > max {
            diff = max;
        }
        if diff < -max {
            diff = -max;
        }
        let mut result = a + diff;
        if result < 0.0 {
            result += 360.0;
        } else if result > 360.0 {
            result -= 360.0;
        }
        result
    }

    /// `MoveControl.tick` — `MoveControl`.
    pub fn tick(&mut self, world: &dyn MobWorld, mob: &mut PathMob, jump_ctrl: &mut JumpControl) {
        match self.operation {
            MoveOp::Strafe => {
                let speed = mob.movement_speed as f32;
                let speed_mod = self.speed_modifier as f32 * speed;
                let mut xa = self.strafe_forwards;
                let mut za = self.strafe_right;
                let mut dist = mth::sqrt(xa * xa + za * za);
                if dist < 1.0 {
                    dist = 1.0;
                }
                dist = speed_mod / dist;
                xa *= dist;
                za *= dist;
                let rad = mob.y_rot * mth::DEG_TO_RAD;
                let sin = mc_rules::mth::sin(f64::from(rad));
                let cos = mc_rules::mth::cos(f64::from(rad));
                let dx = xa * cos - za * sin;
                let dz = za * cos + xa * sin;
                if !self.is_walkable(world, mob, dx, dz) {
                    self.strafe_forwards = 1.0;
                    self.strafe_right = 0.0;
                }
                mob.set_speed(speed_mod);
                mob.zza = self.strafe_forwards;
                mob.xxa = self.strafe_right;
                self.operation = MoveOp::Wait;
            }
            MoveOp::MoveTo => {
                self.operation = MoveOp::Wait;
                let xd = self.wanted_x - mob.pos.x;
                let zd = self.wanted_z - mob.pos.z;
                let yd = self.wanted_y - mob.pos.y;
                let dd = xd * xd + yd * yd + zd * zd;
                if dd < mth::MIN_SPEED_SQR {
                    mob.zza = 0.0;
                    return;
                }
                let y_rot_d = ((mth::atan2(zd, xd) * 57.2957763671875) as f32) - 90.0;
                mob.y_rot = Self::rotlerp(mob.y_rot, y_rot_d, 90.0);
                mob.set_speed((self.speed_modifier * mob.movement_speed) as f32);
                let pos = mob.block_position();
                let st = world.block_state(pos);
                let shape = st.collision_shape();
                let max_y = shape.iter().map(|a| a.max_y).fold(0.0_f64, f64::max);
                let should_jump = yd > mob.max_up_step as f64
                    && xd * xd + zd * zd < 1.0f64.max(mob.bb_width as f64)
                    || (!shape.is_empty()
                        && mob.pos.y < max_y + pos.y as f64
                        && !st.is_in_tag("minecraft:doors")
                        && !st.is_in_tag("minecraft:fences"));
                if should_jump {
                    jump_ctrl.jump();
                    self.operation = MoveOp::Jumping;
                }
            }
            MoveOp::Jumping => {
                mob.set_speed((self.speed_modifier * mob.movement_speed) as f32);
                // `LivingEntity.isAffectedByFluids()` is `true` — `LivingEntity`.
                if mob.on_ground || mob.in_liquid {
                    self.operation = MoveOp::Wait;
                }
            }
            MoveOp::Wait => {
                mob.zza = 0.0;
            }
        }
    }

    /// `MoveControl.isWalkable(float, float)` — `MoveControl`: the
    /// target block's mob-aware path type must be `WALKABLE`.
    fn is_walkable(&mut self, world: &dyn MobWorld, mob: &PathMob, dx: f32, dz: f32) -> bool {
        thread_local! {
            static WALK_EVAL: std::cell::RefCell<crate::pathfinder::WalkNodeEvaluator> =
                std::cell::RefCell::new(crate::pathfinder::WalkNodeEvaluator::new());
        }
        WALK_EVAL.with(|cell| {
            let mut eval = cell.borrow_mut();
            eval.prepare(mob);
            let pos = mob.block_position();
            let x = mth::floor_f64(mob.pos.x + dx as f64);
            let z = mth::floor_f64(mob.pos.z + dz as f64);
            let ty = eval.get_path_type_of_mob(world, mob, x, pos.y, z);
            eval.done();
            ty == PathType::Walkable
        })
    }
}

/// The four vanilla `Control`s owned by a mob, ticked in `Mob.serverAiStep`
/// order (`Mob`: move, look, jump).
pub struct Controls {
    pub move_control: MoveControl,
    pub look_control: LookControl,
    pub jump_control: JumpControl,
    pub body_control: BodyRotationControl,
    /// `Ghast.GhastMoveControl` (`Ghast`) — the
    /// collision-checked flight control. `None` for every other mob
    /// type; when `Some`, it replaces `move_control` in the
    /// `serverAiStep` control tick.
    pub ghast_move_control: Option<GhastMoveControl>,
    /// `FlyingMoveControl` (`FlyingMoveControl`) — the vanilla
    /// `this.moveControl` replacement installed by the mobs that fly:
    /// `Parrot` (`Parrot`), `Allay` (`Allay`), `Bee`
    /// (`Bee`), `HappyGhast` (`HappyGhast`) and
    /// `WitherBoss` (`WitherBoss`). `None` for every other type; when
    /// `Some`, it replaces `move_control` in the `serverAiStep` control tick.
    /// Only the parrot installs it today — the others are listed as gaps in
    /// the slice report.
    pub flying_move_control: Option<FlyingMoveControl>,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            move_control: MoveControl::default(),
            look_control: LookControl::default(),
            jump_control: JumpControl::default(),
            body_control: BodyRotationControl::default(),
            ghast_move_control: None,
            flying_move_control: None,
        }
    }
}

impl Controls {
    /// `Mob.serverAiStep` controls block — `Mob`.
    pub fn tick(
        &mut self,
        world: &dyn MobWorld,
        mob: &mut PathMob,
        nav_done: bool,
        random: &mut dyn crate::random::RandomSource,
    ) {
        match (&mut self.ghast_move_control, &mut self.flying_move_control) {
            (Some(ctrl), _) => ctrl.tick(world, mob, random),
            (None, Some(ctrl)) => ctrl.tick(mob),
            (None, None) => self.move_control.tick(world, mob, &mut self.jump_control),
        }
        self.look_control.tick(mob, nav_done);
        self.jump_control.tick(mob);
        // `Mob.tick` → `bodyRotationControl.clientTick()`: runs after the AI
        // step's look control so the persistent body yaw follows the head.
        self.body_control.tick(mob, false);
    }

    /// The move control the goals should steer — the vanilla
    /// `mob.getMoveControl()`. In vanilla the control is polymorphic
    /// (`Ghast` sets `moveControl = new GhastMoveControl(...)`), so
    /// goals call `setWantedPosition` on whichever control the mob
    /// installed; this accessor is the same indirection.
    pub fn move_control_mut(&mut self) -> &mut MoveControl {
        match (&mut self.ghast_move_control, &mut self.flying_move_control) {
            (Some(ctrl), _) => ctrl.move_control_mut(),
            (None, Some(ctrl)) => &mut ctrl.inner,
            (None, None) => &mut self.move_control,
        }
    }

    /// Read-only [`Self::move_control_mut`] (`Ghast.RandomFloatAroundGoal
    /// .canUse` reads `hasWanted()` + the wanted position,
    /// `Ghast`).
    pub fn move_control_ref(&self) -> &MoveControl {
        match (&self.ghast_move_control, &self.flying_move_control) {
            (Some(ctrl), _) => &ctrl.inner,
            (None, Some(ctrl)) => &ctrl.inner,
            (None, None) => &self.move_control,
        }
    }
}

/// `Ghast.GhastMoveControl` (`Ghast`) — the flying move
/// control used by ghasts (and later happy ghasts): it adds velocity
/// towards the wanted position instead of steering `xxa`/`zza`, and
/// refuses paths whose collision box intersects terrain
/// (`canReach` → `BlockGetter.forEachBlockIntersectedBetween`).
///
/// The `careful`/`shouldBeStopped` constructor parameters
/// (`Ghast`) are fields so the same type can serve the
/// happy-ghast variant later.
pub struct GhastMoveControl {
    /// The vanilla superclass state (`MoveControl.setWantedPosition`
    /// writes here; `GhastMoveControl` only *reads* the wanted
    /// position — `Ghast`).
    pub inner: MoveControl,
    /// `GhastMoveControl.floatDuration` (`Ghast`) — ticks
    /// until the next velocity impulse (`--floatDuration <= 0`).
    pub float_duration: i32,
    /// `GhastMoveControl.careful` (`Ghast`) — ghasts are
    /// `false` (they fly through the crud); happy ghasts `true`.
    pub careful: bool,
    /// `GhastMoveControl.shouldBeStopped` (`Ghast`) — the
    /// happy ghast's "stays still" predicate; `None` for ghasts.
    pub should_be_stopped: Option<fn(&PathMob) -> bool>,
}

impl GhastMoveControl {
    pub fn new(careful: bool, should_be_stopped: Option<fn(&PathMob) -> bool>) -> Self {
        Self {
            inner: MoveControl::default(),
            float_duration: 0,
            careful,
            should_be_stopped,
        }
    }

    pub fn move_control_mut(&mut self) -> &mut MoveControl {
        &mut self.inner
    }

    /// `GhastMoveControl.tick` (`Ghast`).
    pub fn tick(
        &mut self,
        world: &dyn MobWorld,
        mob: &mut PathMob,
        random: &mut dyn crate::random::RandomSource,
    ) {
        if let Some(stop) = self.should_be_stopped {
            if stop(mob) {
                self.inner.operation = MoveOp::Wait;
                mob.stop_in_place();
            }
        }
        if self.inner.operation != MoveOp::MoveTo {
            return;
        }
        // `if (this.floatDuration-- <= 0)` — post-decrement: the
        // value *before* the decrement is the test, then it is
        // restored by the `floatDuration = floatDuration + n + 2`
        // assignment (`Ghast`).
        let before = self.float_duration;
        self.float_duration -= 1;
        if before > 0 {
            return;
        }
        self.float_duration += random.next_int(5) + 2;
        let travel = Vec3::new(
            self.inner.wanted_x - mob.pos.x,
            self.inner.wanted_y - mob.pos.y,
            self.inner.wanted_z - mob.pos.z,
        );
        if self.can_reach(world, mob, travel) {
            // `setDeltaMovement(delta.add(travel.normalize().scale(
            //  FLYING_SPEED * 5 / 3)))` (`Ghast`).
            let len = (travel.x * travel.x + travel.y * travel.y + travel.z * travel.z).sqrt();
            let scale = mob.flying_speed * 5.0 / 3.0;
            if len > 0.0 {
                mob.delta_movement = Vec3::new(
                    mob.delta_movement.x + travel.x / len * scale,
                    mob.delta_movement.y + travel.y / len * scale,
                    mob.delta_movement.z + travel.z / len * scale,
                );
            }
        } else {
            self.inner.operation = MoveOp::Wait;
        }
    }

    /// `GhastMoveControl.canReach(Vec3)` (`Ghast`).
    fn can_reach(&self, world: &dyn MobWorld, mob: &PathMob, travel: Vec3) -> bool {
        let aabb = mob.bounding_box();
        let aabb_at_destination = Aabb::new(
            aabb.min_x + travel.x,
            aabb.min_y + travel.y,
            aabb.min_z + travel.z,
            aabb.max_x + travel.x,
            aabb.max_y + travel.y,
            aabb.max_z + travel.z,
        );
        if self.careful {
            let inflated = Aabb::new(
                aabb_at_destination.min_x - 1.0,
                aabb_at_destination.min_y - 1.0,
                aabb_at_destination.min_z - 1.0,
                aabb_at_destination.max_x + 1.0,
                aabb_at_destination.max_y + 1.0,
                aabb_at_destination.max_z + 1.0,
            );
            for pos in mc_physics::between_closed(inflated) {
                if !self.block_traversal_possible(world, mob, None, None, pos, false, false) {
                    return false;
                }
            }
        }
        let is_in_water = mob.in_water;
        let is_in_lava = mob.in_lava;
        let start = mob.pos;
        let end = Vec3::new(start.x + travel.x, start.y + travel.y, start.z + travel.z);
        mc_physics::for_each_block_intersected_between(start, end, aabb_at_destination, |block_pos, _i| {
            // `aabb.intersects(blockPos)` → the ghast's own current box
            // skips cells it already occupies (`Ghast`).
            if aabb.intersects(&unit_cube(block_pos)) {
                return true;
            }
            self.block_traversal_possible(world, mob, Some(start), Some(end), block_pos, is_in_water, is_in_lava)
        })
    }

    /// `GhastMoveControl.blockTraversalPossible(level, start, end,
    /// pos, canPathThroughWater, canPathThroughLava)`
    /// (`Ghast`).
    fn block_traversal_possible(
        &self,
        world: &dyn MobWorld,
        mob: &PathMob,
        start: Option<Vec3>,
        end: Option<Vec3>,
        pos: BlockPos,
        can_path_through_water: bool,
        can_path_through_lava: bool,
    ) -> bool {
        let state = world.block_state(pos);
        if state.is_air() {
            return true;
        }
        let precise = start.is_some() && end.is_some();
        // The shape is visited at its real column (block offset applied);
        // only the precise branch still materializes world boxes, as before.
        let path_no_collisions = state.with_collision_shape_at(pos.x, pos.z, |shape| match (precise, start, end) {
            (true, Some(s), Some(e)) => {
                // `state.getCollisionShape(level, pos).move(new Vec3(pos))
                //  .toAabbs()`.
                let world_shapes: Vec<Aabb> = shape
                    .iter()
                    .map(|b| {
                        Aabb::new(
                            b.min_x + pos.x as f64,
                            b.min_y + pos.y as f64,
                            b.min_z + pos.z as f64,
                            b.max_x + pos.x as f64,
                            b.max_y + pos.y as f64,
                            b.max_z + pos.z as f64,
                        )
                    })
                    .collect();
                // `this.ghast.collidedWithShapeMovingFrom(start, end, …)`
                // = `makeBoundingBox(start).collidedAlongVector(end-start, …)`.
                !mc_physics::collided_along_vector(
                    mob.bounding_box(),
                    Vec3::new(e.x - s.x, e.y - s.y, e.z - s.z),
                    &world_shapes,
                )
            }
            _ => shape.is_empty(),
        });
        if !self.careful {
            return path_no_collisions;
        }
        if state.is_in_tag("minecraft:happy_ghast_avoids") {
            return false;
        }
        // `FluidState fluidState = level.getFluidState(pos); if
        //  (!fluidState.isEmpty() && (!preciseBlockCollisions ||
        //  this.ghast.collidedWithFluid(fluidState, pos, start, end)))`.
        if state.physics().has_fluid {
            if let (Some(s), Some(e)) = (start, end) {
                if mc_physics::collided_with_fluid(world, pos, s, e, mob.bounding_box()) {
                    let p = state.physics();
                    if crate::world::is_water_fluid(p.fluid_type) {
                        return can_path_through_water;
                    }
                    if crate::world::is_lava_fluid(p.fluid_type) {
                        return can_path_through_lava;
                    }
                }
            }
        }
        path_no_collisions
    }
}

/// `AABB.intersects(BlockPos)` (`AABB`) — the block's
/// unit cube.
#[inline]
fn unit_cube(pos: BlockPos) -> Aabb {
    Aabb::new(
        pos.x as f64,
        pos.y as f64,
        pos.z as f64,
        pos.x as f64 + 1.0,
        pos.y as f64 + 1.0,
        pos.z as f64 + 1.0,
    )
}

/// `LookControl` — `LookControl`.
pub struct LookControl {
    pub y_max_rot_speed: f32,
    pub x_max_rot_angle: f32,
    pub look_at_cooldown: i32,
    pub wanted_x: f64,
    pub wanted_y: f64,
    pub wanted_z: f64,
    /// `SulfurCubeLookControl` (`SulfurCube`): set while the cube
    /// carries a body item; the tick then snaps the yaw instead of looking.
    pub collapse_body_yaw: bool,
}

impl Default for LookControl {
    fn default() -> Self {
        Self {
            y_max_rot_speed: 10.0,
            x_max_rot_angle: 40.0,
            look_at_cooldown: 0,
            wanted_x: 0.0,
            wanted_y: 0.0,
            wanted_z: 0.0,
            collapse_body_yaw: false,
        }
    }
}

impl LookControl {
    pub fn set_look_at(&mut self, x: f64, y: f64, z: f64, y_speed: f32, x_angle: f32) {
        self.wanted_x = x;
        self.wanted_y = y;
        self.wanted_z = z;
        self.y_max_rot_speed = y_speed;
        self.x_max_rot_angle = x_angle;
        self.look_at_cooldown = 2;
    }

    /// `LookControl.setLookAt(Entity, float, float)` — `LookControl`.
    pub fn set_look_at_target(&mut self, target: &crate::world::EntityRef, y_speed: f32, x_angle: f32) {
        self.set_look_at(target.pos.x, target.eye_y, target.pos.z, y_speed, x_angle);
    }

    /// `LookControl.setLookAt(double, double, double)` — `LookControl`.
    pub fn set_look_at_pos(&mut self, x: f64, y: f64, z: f64, mob: &PathMob) {
        self.set_look_at(x, y, z, mob.head_rot_speed, mob.max_head_x_rot);
    }

    /// `LookControl.tick` — `LookControl`.
    pub fn tick(&mut self, mob: &mut PathMob, nav_done: bool) {
        if self.collapse_body_yaw {
            // `SulfurCubeLookControl.tick` (`SulfurCube`): the
            // collapse replaces `super.tick()`, so the pitch is left alone.
            let close_angle = mth::wrap_degrees_90(mob.y_rot);
            mob.y_rot -= close_angle;
            mob.y_head_rot = mob.y_rot;
            return;
        }
        if self.look_at_cooldown > 0 {
            self.look_at_cooldown -= 1;
            if let Some(y) = self.y_rot_d(mob) {
                mob.y_head_rot =
                    mth::wrap_degrees(mth::rotate_towards(mob.y_head_rot, y, self.y_max_rot_speed));
            }
            // Rotate from the current pitch toward the target at no more than
            // `xMaxRotAngle` per tick (the previous pitch carries over).
            if let Some(x) = self.x_rot_d(mob) {
                mob.x_rot = mth::rotate_towards(mob.x_rot, x, self.x_max_rot_angle);
            }
        } else {
            // Idle: `resetXRotOnTick()` levels the pitch and the head returns
            // to the body yaw.
            mob.x_rot = 0.0;
            mob.y_head_rot = mth::wrap_degrees(mth::rotate_towards(mob.y_head_rot, mob.y_body_rot, 10.0));
        }
        if !nav_done {
            mob.y_head_rot = mth::wrap_degrees(mth::rotate_if_necessary(
                mob.y_head_rot,
                mob.y_body_rot,
                mob.max_head_y_rot,
            ));
        }
    }

    fn x_rot_d(&self, mob: &PathMob) -> Option<f32> {
        let xd = self.wanted_x - mob.pos.x;
        let yd = self.wanted_y - mob.eye_y();
        let zd = self.wanted_z - mob.pos.z;
        let sd = (xd * xd + zd * zd).sqrt();
        if yd.abs() > 9.999999747378752e-6 || sd > 9.999999747378752e-6 {
            Some((-(mth::atan2(yd, sd) * 57.2957763671875)) as f32)
        } else {
            None
        }
    }

    fn y_rot_d(&self, mob: &PathMob) -> Option<f32> {
        let xd = self.wanted_x - mob.pos.x;
        let zd = self.wanted_z - mob.pos.z;
        if zd.abs() > 9.999999747378752e-6 || xd.abs() > 9.999999747378752e-6 {
            Some(((mth::atan2(zd, xd) * 57.2957763671875) as f32) - 90.0)
        } else {
            None
        }
    }

    pub fn is_looking_at_target(&self) -> bool {
        self.look_at_cooldown > 0
    }
}

/// `JumpControl` — `JumpControl`.
#[derive(Default)]
pub struct JumpControl {
    pub jump: bool,
}

impl JumpControl {
    pub fn jump(&mut self) {
        self.jump = true;
    }
    pub fn tick(&mut self, mob: &mut PathMob) {
        mob.jumping = self.jump;
        self.jump = false;
    }
}

/// `BodyRotationControl` — `BodyRotationControl`.
#[derive(Default)]
pub struct BodyRotationControl {
    head_stable_time: i32,
    last_stable_y_head_rot: f32,
}

impl BodyRotationControl {
    /// `BodyRotationControl.tick` — `BodyRotationControl`: the per-tick entry
    /// point `Controls::tick` calls. `mob_ai_step` skips dying mobs before the
    /// controls run, which is where vanilla's `mob.isAlive()` gate lives.
    pub fn tick(&mut self, mob: &mut PathMob, carrying_mob_passenger: bool) {
        self.client_tick(mob, carrying_mob_passenger);
    }

    /// `BodyRotationControl.clientTick` — `BodyRotationControl`.
    pub fn client_tick(&mut self, mob: &mut PathMob, carrying_mob_passenger: bool) {
        let xd = mob.pos.x - mob.xo;
        let zd = mob.pos.z - mob.zo;
        let moving = xd * xd + zd * zd > mth::MIN_SPEED_SQR;
        if moving {
            mob.y_body_rot = mth::wrap_degrees(mob.y_rot);
            mob.y_head_rot = mth::wrap_degrees(mth::rotate_if_necessary(
                mob.y_head_rot,
                mob.y_body_rot,
                mob.max_head_y_rot,
            ));
            self.last_stable_y_head_rot = mob.y_head_rot;
            self.head_stable_time = 0;
        } else if !carrying_mob_passenger {
            if mth::degrees_difference(self.last_stable_y_head_rot, mob.y_head_rot).abs() > 15.0 {
                self.head_stable_time = 0;
                self.last_stable_y_head_rot = mob.y_head_rot;
                mob.y_body_rot = mth::wrap_degrees(mth::rotate_if_necessary(
                    mob.y_body_rot,
                    mob.y_head_rot,
                    mob.max_head_y_rot,
                ));
            } else {
                self.head_stable_time += 1;
                if self.head_stable_time > 10 {
                    let t = (self.head_stable_time - 10) as f32;
                    let frac = mth::clamp_f32(t / 10.0, 0.0, 1.0);
                    let remain = mob.max_head_y_rot * (1.0 - frac);
                    mob.y_body_rot = mth::wrap_degrees(mth::rotate_if_necessary(
                        mob.y_body_rot,
                        mob.y_head_rot,
                        remain,
                    ));
                }
            }
        }
    }
}

/// `FlyingMoveControl` — `FlyingMoveControl`.
pub struct FlyingMoveControl {
    pub inner: MoveControl,
    pub max_turn: i32,
    pub hovers_in_place: bool,
}

impl FlyingMoveControl {
    pub fn new(max_turn: i32, hovers: bool) -> Self {
        Self {
            inner: MoveControl::default(),
            max_turn,
            hovers_in_place: hovers,
        }
    }

    pub fn tick(&mut self, mob: &mut PathMob) {
        if self.inner.operation == MoveOp::MoveTo {
            self.inner.operation = MoveOp::Wait;
            mob.no_gravity = true;
            let xd = self.inner.wanted_x - mob.pos.x;
            let yd = self.inner.wanted_y - mob.pos.y;
            let zd = self.inner.wanted_z - mob.pos.z;
            let dd = xd * xd + yd * yd + zd * zd;
            if dd < mth::MIN_SPEED_SQR {
                mob.yya = 0.0;
                mob.zza = 0.0;
                return;
            }
            let y_rot_d = ((mth::atan2(zd, xd) * 57.2957763671875) as f32) - 90.0;
            mob.y_rot = MoveControl::rotlerp(mob.y_rot, y_rot_d, 90.0);
            let speed = if mob.on_ground {
                (self.inner.speed_modifier * mob.movement_speed) as f32
            } else {
                (self.inner.speed_modifier * mob.flying_speed) as f32
            };
            // `this.mob.setSpeed(speed)` (`FlyingMoveControl`) —
            // `Mob.setSpeed` also writes `zza` (`Mob`), which is
            // what `moveRelative` turns into horizontal motion. Writing the
            // `speed` field alone left `zza` at 0, so a flying mob steered
            // towards its target but never translated.
            mob.set_speed(speed);
            let sd = (xd * xd + zd * zd).sqrt();
            if yd.abs() > 9.999999747378752e-6 || sd > 9.999999747378752e-6 {
                let x_rot_d = (-(mth::atan2(yd, sd) * 57.2957763671875)) as f32;
                mob.x_rot = MoveControl::rotlerp(mob.x_rot, x_rot_d, self.max_turn as f32);
                mob.yya = if yd > 9.999999747378752e-6 {
                    speed
                } else if yd < -9.999999747378752e-6 {
                    -speed
                } else {
                    0.0
                };
            }
        } else {
            if !self.hovers_in_place {
                mob.no_gravity = false;
            }
            mob.yya = 0.0;
            mob.zza = 0.0;
        }
    }
}

/// Unused import placeholder for PathType in walkable probe.
#[allow(dead_code)]
fn _walkable(ty: PathType, _p: BlockPos) -> bool {
    ty == PathType::Walkable
}

#[cfg(test)]
mod look_control_tests {
    use super::*;

    /// `SulfurCubeLookControl.tick` (`SulfurCube`): with a body item
    /// the yaw snaps to `Mth.wrapDegrees90` (`Mth`) and the head
    /// follows; `super.tick()` is skipped, so the pitch is not reset.
    #[test]
    fn collapse_body_yaw_snaps_yaw_to_a_quarter_turn() {
        let mut mob = PathMob::default();
        mob.y_rot = 170.0;
        mob.x_rot = 12.0;
        let mut look = LookControl { collapse_body_yaw: true, ..LookControl::default() };
        look.tick(&mut mob, true);
        assert!((mob.y_rot - 180.0).abs() < 1e-4);
        assert_eq!(mob.y_head_rot, mob.y_rot);
        assert_eq!(mob.x_rot, 12.0);
    }

    #[test]
    fn without_body_item_the_super_tick_resets_pitch() {
        let mut mob = PathMob::default();
        mob.y_rot = 170.0;
        mob.x_rot = 12.0;
        let mut look = LookControl::default();
        look.tick(&mut mob, true);
        assert_eq!(mob.x_rot, 0.0);
        assert_eq!(mob.y_rot, 170.0);
    }

    #[test]
    fn body_rotation_across_180_degree_seam_stays_stable_and_wrapped() {
        let mut mob = PathMob::default();
        mob.pos = Vec3::new(0.0, 64.0, 0.0);
        mob.xo = 0.0;
        mob.zo = 0.0;
        mob.y_rot = 178.0;
        mob.y_body_rot = 178.0;
        mob.y_head_rot = 178.0;
        let mut body = BodyRotationControl::default();
        // Establish initial stable heading at +178°.
        body.tick(&mut mob, false);
        assert_eq!(body.head_stable_time, 0);
        // Turn 4° across the ±180° seam to -178° (shortest arc = +4° <= 15°).
        mob.y_head_rot = -178.0;
        for _ in 0..12 {
            body.tick(&mut mob, false);
        }
        assert!(
            body.head_stable_time >= 12,
            "4° wrap across ±180° must not reset head_stable_time (got {})",
            body.head_stable_time
        );
        assert!(
            mob.y_body_rot >= -180.0 && mob.y_body_rot < 180.0,
            "body yaw must stay wrapped in [-180, 180), got {}",
            mob.y_body_rot
        );
        assert!(
            mth::degrees_difference(mob.y_body_rot, mob.y_head_rot).abs() <= 75.0 + 1e-3,
            "body yaw must converge smoothly toward head yaw across seam"
        );
    }
}
