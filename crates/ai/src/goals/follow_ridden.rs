//! `FollowPlayerRiddenEntityGoal` (`FollowPlayerRiddenEntityGoal`): a dolphin follows a
//! player who drives a boat or a nautilus. Registered at priority 8 for `AbstractBoat` and
//! `AbstractNautilus` (`Dolphin`).

use mc_data::math::{BlockPos, Vec3};

use crate::action::AiAction;
use crate::goal::{Flags, Goal, GoalCtx};

/// The vehicle family the goal follows (`Class<? extends Entity>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiddenKind {
    /// `AbstractBoat` (oak, spruce, … boats and rafts, chest variants included).
    Boat,
    /// `AbstractNautilus` (nautilus and zombie nautilus).
    Nautilus,
}

impl RiddenKind {
    fn matches(self, type_name: &str) -> bool {
        let name = type_name.strip_prefix("minecraft:").unwrap_or(type_name);
        match self {
            RiddenKind::Boat => name.ends_with("_boat") || name.ends_with("_raft"),
            RiddenKind::Nautilus => matches!(name, "nautilus" | "zombie_nautilus"),
        }
    }
}

/// `FollowPlayerRiddenEntityGoal.FollowEntityGoal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FollowStep {
    GoToEntity,
    GoInEntityDirection,
}

pub struct FollowPlayerRiddenEntityGoal {
    kind: RiddenKind,
    following: Option<i32>,
    time_to_recalc_path: i32,
    step: FollowStep,
}

impl FollowPlayerRiddenEntityGoal {
    pub fn new(kind: RiddenKind) -> Self {
        Self {
            kind,
            following: None,
            time_to_recalc_path: 0,
            step: FollowStep::GoToEntity,
        }
    }

    /// `getEntitiesOfClass(entityTypeToFollow, mob.getBoundingBox().inflate(5.0))`, as
    /// (vehicle, controlling player) pairs in scan order. Nautilus are mobs (mob snapshot);
    /// boats come from the vehicle query.
    fn ridden_vehicles(&self, ctx: &GoalCtx<'_>) -> Vec<(i32, i32)> {
        // `getBoundingBox().inflate(5.0)` (`FollowPlayerRiddenEntityGoal`): centred on the mob's box, half its
        // height above the feet.
        let half_w = ctx.mob.bb_width as f64 / 2.0;
        let half_h = ctx.mob.bb_height as f64 / 2.0;
        let (dx, dy, dz) = (5.0 + half_w, 5.0 + half_h, 5.0 + half_w);
        let centre = mc_data::math::Vec3::new(ctx.mob.pos.x, ctx.mob.pos.y + half_h, ctx.mob.pos.z);
        let mut found = ctx.world.entities_in_box(centre, dx, dy, dz);
        found.extend(ctx.world.vehicles_in_box(centre, dx, dy, dz));
        found
            .into_iter()
            .filter(|e| self.kind.matches(e.type_name))
            .filter_map(|e| ctx.world.controlling_player_of(e.id).map(|p| (e.id, p)))
            .collect()
    }
}

/// `Direction.fromYRot(yRot)` (`Entity.getDirection`): the horizontal unit step of the
/// cardinal direction nearest `y_rot`. 2-D data values: south 0, west 1, north 2, east 3.
fn direction_step(y_rot: f32) -> (i32, i32) {
    match ((y_rot * 4.0 / 360.0 + 0.5).floor() as i32) & 3 {
        0 => (0, 1),
        1 => (-1, 0),
        2 => (0, -1),
        _ => (1, 0),
    }
}

fn block_of(pos: Vec3) -> BlockPos {
    BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32)
}

fn dist(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

impl Goal for FollowPlayerRiddenEntityGoal {
    fn class_name(&self) -> &'static str {
        "FollowPlayerRiddenEntityGoal"
    }
    /// `FollowPlayerRiddenEntityGoal` never calls `setFlags` (`FollowPlayerRiddenEntityGoal`, extends `Goal`), so
    /// it holds no flag and does not block the MOVE goals while it runs.
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    /// `canUse` (`FollowPlayerRiddenEntityGoal`).
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if let Some(p) = self.following {
            if ctx.world.player_follow_view(p).is_some_and(|v| v.moved_horizontally) {
                return true;
            }
        }
        self.ridden_vehicles(ctx).into_iter().any(|(_, p)| {
            ctx.world.player_follow_view(p).is_some_and(|v| v.moved_horizontally)
        })
    }

    /// `canContinueToUse`.
    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        let Some(p) = self.following else { return false };
        ctx.world
            .player_follow_view(p)
            .is_some_and(|v| v.is_passenger && v.moved_horizontally)
    }

    /// `start`: the first vehicle with a controlling player.
    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        self.following = self.ridden_vehicles(ctx).first().map(|&(_, p)| p);
        self.time_to_recalc_path = 0;
        self.step = FollowStep::GoToEntity;
    }

    /// `stop`.
    fn stop(&mut self, _ctx: &mut GoalCtx<'_>) {
        self.following = None;
    }

    /// `tick`: `moveRelative` plus `move(SELF)` every tick, the navigation target
    /// every ten ticks.
    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        let speed = if self.step == FollowStep::GoInEntityDirection { 0.01 } else { 0.015 };
        ctx.actions.push(AiAction::MoveRelativeSelf {
            speed,
            input: Vec3::new(ctx.mob.xxa as f64, ctx.mob.yya as f64, ctx.mob.zza as f64),
        });
        self.time_to_recalc_path -= 1;
        if self.time_to_recalc_path > 0 {
            return;
        }
        self.time_to_recalc_path = self.adjusted_tick_delay(10);
        let Some(p) = self.following else { return };
        let Some(view) = ctx.world.player_follow_view(p) else { return };
        match self.step {
            FollowStep::GoToEntity => {
                // `following.blockPosition().relative(getDirection().getOpposite()).offset(0, -1, 0)`.
                let (dx, dz) = direction_step(view.y_rot);
                let base = block_of(view.pos);
                let behind = BlockPos::new(base.x - dx, base.y - 1, base.z - dz);
                ctx.nav.move_to_xyz(
                    ctx.world,
                    ctx.mob,
                    behind.x as f64,
                    behind.y as f64,
                    behind.z as f64,
                    1.0,
                );
                if dist(ctx.mob.pos, view.pos) < 4.0 {
                    self.time_to_recalc_path = 0;
                    self.step = FollowStep::GoInEntityDirection;
                }
            }
            FollowStep::GoInEntityDirection => {
                // `following.blockPosition().relative(getMotionDirection(), 10)`, y - 1.
                let (dx, dz) = direction_step(view.y_rot);
                let base = block_of(view.pos);
                let go_to = BlockPos::new(base.x + dx * 10, base.y - 1, base.z + dz * 10);
                ctx.nav.move_to_xyz(
                    ctx.world,
                    ctx.mob,
                    go_to.x as f64,
                    go_to.y as f64,
                    go_to.z as f64,
                    1.0,
                );
                if dist(ctx.mob.pos, view.pos) > 12.0 {
                    self.time_to_recalc_path = 0;
                    self.step = FollowStep::GoToEntity;
                }
            }
        }
    }
}
