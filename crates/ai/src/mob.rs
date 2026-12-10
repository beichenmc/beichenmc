//! Owned `Mob` AI state, separate from living health/equipment.
//! Mob.
use crate::action::AiAction;
use crate::brain::{Brain, BrainEnv};
use crate::control::Controls;
use crate::goal::{GoalCtx, GoalSelector};
use crate::navigation::PathNavigation;
use crate::random::RandomSource;
use crate::sensing::Sensing;
use crate::world::{MobWorld, PathMob};

pub struct MobAi {
    pub goals: GoalSelector,
    pub targets: GoalSelector,
    pub navigation: PathNavigation,
    pub controls: Controls,
    pub sensing: Sensing,
    /// Brain-driven mobs (piglins, hoglins, zoglins, …) tick this instead of
    /// the goal selectors. `None` → the goal runtime (`MobAi::server_ai_step`
    /// dispatches to the goal selectors exactly as before).
    pub brain: Option<Brain>,
    /// AI-owned mob body state. Kept so callers can seed per-entity AI state
    /// (`beichen-player` sets `follow_range`/`movement_speed` here);
    /// [`MobAi::server_ai_step`] takes the body as a parameter so the server
    /// can keep it in its own entity struct instead.
    /// Boxed once at construction so the server exchanges ownership with its
    /// scratch slot by swapping pointers, not the entire multi-KiB body.
    pub state: Box<PathMob>,
}

impl Default for MobAi {
    fn default() -> Self {
        Self {
            goals: GoalSelector::new(),
            targets: GoalSelector::new(),
            navigation: PathNavigation::ground(16.0),
            controls: Controls::default(),
            sensing: Sensing::new(),
            brain: None,
            state: Box::default(),
        }
    }
}

impl MobAi {
    /// `Mob.serverAiStep` — `Mob`, in order:
    ///
    /// 1. `noActionTime++`
    /// 2. `sensing.tick()`
    /// 3. odd `(tickCount + id)` with `tickCount > 1` → `tickRunningGoals(false)`
    ///    on the target selector then the goal selector, else full `tick()` on both
    /// 4. `navigation.tick()`
    /// 5. (`customServerAiStep` — done by the server, which owns world effects)
    /// 6. move / look / jump control ticks
    ///
    /// Brain mobs take the other branch: `Brain.tick` (fine + memory +
    /// sensors + behaviors) replaces the goal selectors; the navigation and
    /// control ticks are identical, and every behavior mutation that needs
    /// `&mut Server` is appended to `actions` for the caller's drain.
    ///
    /// Goals cannot reach `&mut Server` (the world is `&self`) so their entity
    /// and level mutations are appended to `actions`, which the server drains
    /// after this call. Control output (`xxa`/`zza`/`yRot`/`jumping`/`speed`)
    /// lands directly on `mob` for the caller's travel step.
    pub fn server_ai_step(
        &mut self,
        mob: &mut PathMob,
        world: &dyn MobWorld,
        random: &mut dyn RandomSource,
        actions: &mut Vec<AiAction>,
    ) {
        // Mob.
        mob.no_action_time += 1;
        // Mob.
        self.sensing.tick();

        if self.brain.is_some() {
            let MobAi {
                brain,
                navigation,
                controls,
                ..
            } = self;
            let brain = brain.as_mut().unwrap();
            let mut env = BrainEnv {
                world,
                nav: navigation,
                controls,
                actions,
                rng: random,
            };
            // `Piglin.customServerAiStep`'s `brain.tick(level, this)`
            // (`Piglin:...`), inside `Mob.serverAiStep`.
            brain.tick(mob, &mut env);
        } else {
            let tick_count = mob.tick_count;
            let entity_id = mob.eid;
            let sensing_cell = std::cell::RefCell::new(std::mem::take(&mut self.sensing));
            {
                let mut ctx = GoalCtx {
                    mob,
                    world,
                    nav: &mut self.navigation,
                    controls: &mut self.controls,
                    actions,
                    random,
                    sensing: Some(&sensing_cell),
                };
                // Mob (the target then goal selectors, with the odd-tick cadence).
                self.targets.server_ai_step(tick_count, entity_id, &mut ctx);
                self.goals.server_ai_step(tick_count, entity_id, &mut ctx);
            }
            self.sensing = sensing_cell.into_inner();
            // `PathfinderMob.isPanicking` (`PathfinderMob`) is computed
            // on demand from the goal selector; snapshot it here so goals that
            // filter on it (`BreedGoal`) read the live value.
            mob.is_panicking = self.goals.is_panicking();
        }

        // Mob.
        self.navigation.tick(world, mob, &mut self.controls);
        // Mob: move, look, jump.
        let nav_done = self.navigation.is_done();
        self.controls.tick(world, mob, nav_done, random);
    }

    /// `Mob.serverAiStep` controls block on its own (for callers that need to
    /// run `customServerAiStep` work between navigation and controls).
    pub fn tick_controls(
        &mut self,
        world: &dyn MobWorld,
        mob: &mut PathMob,
        random: &mut dyn RandomSource,
    ) {
        let nav_done = self.navigation.is_done();
        self.controls.tick(world, mob, nav_done, random);
    }
}
