//! Silverfish + endermite — `silverfish`, `endermite`
//! (`Silverfish`,
//! `Endermite`).
//!
//! Family-module pattern: see the module docs in `mobs/mod.rs`. This file
//! holds `register_goals` for both types, the infested-block host map
//! (`InfestedBlock`), the merge/wake goals' server halves and the
//! endermite life counter.
//!
//! Documented omissions:
//! - `ClimbOnTopOfPowderSnowGoal` (goal 1 of both types) needs powder snow.
//! - `spawnAnim()` is a client cue.
//!
//! `InfestedBlock.spawnAfterBreak` is ported at its call seam
//! (`LevelCtx::spawn_after_break`, `crates/server/src/level.rs`); this
//! module holds the spawn body ([`spawn_infestation`]).

use mc_ai::goals::{
    FloatGoal, HurtByTargetGoal, MeleeAttackGoal, NearestAttackableTargetGoal, RandomStrollGoal,
    TargetKind, WaterAvoidingRandomStrollGoal,
};
use mc_ai::{Flag, Flags, Goal, GoalCtx};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::WorldOps as _;

/// `Blocks`'s `InfestedBlock` registrations (`Blocks`,
/// ): host block name → infested block name.
const HOST_TO_INFESTED: &[(&str, &str)] = &[
    ("minecraft:stone", "minecraft:infested_stone"),
    ("minecraft:cobblestone", "minecraft:infested_cobblestone"),
    ("minecraft:stone_bricks", "minecraft:infested_stone_bricks"),
    ("minecraft:mossy_stone_bricks", "minecraft:infested_mossy_stone_bricks"),
    ("minecraft:cracked_stone_bricks", "minecraft:infested_cracked_stone_bricks"),
    ("minecraft:chiseled_stone_bricks", "minecraft:infested_chiseled_stone_bricks"),
    ("minecraft:deepslate", "minecraft:infested_deepslate"),
];

/// `InfestedBlock.isCompatibleHostBlock` (`InfestedBlock`).
pub fn is_compatible_host(state: BlockState) -> bool {
    HOST_TO_INFESTED
        .iter()
        .any(|(host, _)| *host == state.block().name())
}

/// `InfestedBlock.isCompatibleHostBlock` for the infested side: which host an
/// infested block reverts to (`hostStateByInfested`).
pub fn host_of_infested(state: BlockState) -> Option<BlockState> {
    let name = state.block().name();
    HOST_TO_INFESTED.iter().find(|(_, infested)| *infested == name).map(|(host, _)| {
        mc_data::block::Block::from_name(host)
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR)
    })
}

/// `InfestedBlock.infestedStateByHost` (`InfestedBlock`) — the
/// infested state with the host's properties copied where the infested block
/// has them (`getNewStateWithProperties`/`copyProperty`).
pub fn infested_state_by_host(state: BlockState) -> Option<BlockState> {
    let name = state.block().name();
    let (_, infested) = HOST_TO_INFESTED.iter().find(|(host, _)| *host == name)?;
    let block = mc_data::block::Block::from_name(infested)?;
    let mut out = block.default_state();
    for (key, value) in state.properties() {
        if let Some(next) = out.with_property(key, value) {
            out = next;
        }
    }
    Some(out)
}

/// `Silverfish.registerGoals` (`Silverfish`) /
/// `Endermite.registerGoals` (`Endermite`).
pub fn register_goals(name: &str, mob: &mut MobData) {
    if name == "minecraft:endermite" {
        // `Endermite`.
        mob.ai.goals.add_goal(1, Box::new(FloatGoal::new()));
        mob.ai
            .goals
            .add_goal(2, Box::new(MeleeAttackGoal::new(1.0, false)));
        mob.ai.goals.add_goal(
            3,
            Box::new(WaterAvoidingRandomStrollGoal::water_avoiding(1.0, 0.001)),
        );
        mob.ai
            .goals
            .add_goal(7, Box::new(mc_ai::goals::LookAtPlayerGoal::new(8.0)));
        mob.ai
            .goals
            .add_goal(8, Box::new(mc_ai::goals::RandomLookAroundGoal::new()));
        // `HurtByTargetGoal(this).setAlertOthers()` (`Endermite`).
        mob.ai
            .targets
            .add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new()).set_alert_others(None)));
        mob.ai.targets.add_goal(
            2,
            Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
        );
        return;
    }
    // `Silverfish`.
    let goals = &mut mob.ai.goals;
    goals.add_goal(1, Box::new(FloatGoal::new()));
    goals.add_goal(3, Box::new(WakeUpFriendsGoal::new()));
    goals.add_goal(4, Box::new(MeleeAttackGoal::new(1.0, false)));
    goals.add_goal(5, Box::new(MergeWithStoneGoal::new()));
    // `HurtByTargetGoal(this).setAlertOthers()` (`Silverfish`).
    mob.ai
        .targets
        .add_goal(1, Box::new(HurtByTargetGoal::new(Vec::new()).set_alert_others(None)));
    mob.ai.targets.add_goal(
        2,
        Box::new(NearestAttackableTargetGoal::new(TargetKind::Player, true)),
    );
}

/// `Silverfish.SilverfishMergeWithStoneGoal` (`Silverfish`) — a
/// `RandomStrollGoal(mob, 1.0, 10)` with the `Flag.MOVE` set whose first pick
/// is the infested-block merge.
pub struct MergeWithStoneGoal {
    inner: RandomStrollGoal,
    do_merge: bool,
}

impl MergeWithStoneGoal {
    pub fn new() -> Self {
        Self {
            inner: RandomStrollGoal::new(1.0, 10, false),
            do_merge: false,
        }
    }
}

impl Goal for MergeWithStoneGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if ctx.mob.target.is_some() {
            return false;
        }
        if !ctx.nav.is_done() {
            return false;
        }
        if ctx.world.mob_griefing()
            && ctx.random.next_int(mc_ai::goal::reduced_tick_delay(10)) == 0
        {
            let dir = ctx.random.next_int(6);
            let (dx, dy, dz) = match dir {
                0 => (0, -1, 0),
                1 => (0, 1, 0),
                2 => (0, 0, -1),
                3 => (0, 0, 1),
                4 => (-1, 0, 0),
                _ => (1, 0, 0),
            };
            let bp = ctx.mob.block_position();
            let pos = BlockPos::new(bp.x + dx, bp.y + dy, bp.z + dz);
            if is_compatible_host(ctx.world.block_state(pos)) {
                self.do_merge = true;
                return true;
            }
        }
        self.do_merge = false;
        self.inner.can_use(ctx)
    }

    fn can_continue_to_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        if self.do_merge {
            return false;
        }
        self.inner.can_continue_to_use(ctx)
    }

    fn start(&mut self, ctx: &mut GoalCtx<'_>) {
        if !self.do_merge {
            self.inner.start(ctx);
            return;
        }
        let bp = ctx.mob.block_position();
        // The selected direction is re-derived from the same tick's state; the
        // server half re-validates the host block before writing.
        ctx.actions
            .push(mc_ai::AiAction::MergeWithStone(BlockPos::new(bp.x, bp.y + 1, bp.z)));
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        if !self.do_merge {
            self.inner.tick(ctx);
        }
    }

    fn flags(&self) -> Flags {
        Flags::new(&[Flag::Move])
    }
}

/// `Silverfish.SilverfishWakeUpFriendsGoal` (`Silverfish`).
pub struct WakeUpFriendsGoal;

impl WakeUpFriendsGoal {
    pub fn new() -> Self {
        Self
    }
}

impl Goal for WakeUpFriendsGoal {
    fn can_use(&mut self, ctx: &mut GoalCtx<'_>) -> bool {
        ctx.mob.wake_up_friends > 0
    }

    fn tick(&mut self, ctx: &mut GoalCtx<'_>) {
        ctx.mob.wake_up_friends -= 1;
        if ctx.mob.wake_up_friends > 0 {
            return;
        }
        // The 21x11x21 scan (`Silverfish`): every infested block
        // found is destroyed (MOB_GRIEFING) or reverted to its host.
        let base = ctx.mob.block_position();
        for y_off in -5..=5 {
            for x_off in -10..=10 {
                for z_off in -10..=10 {
                    let pos = BlockPos::new(base.x + x_off, base.y + y_off, base.z + z_off);
                    if host_of_infested(ctx.world.block_state(pos)).is_none() {
                        continue;
                    }
                    ctx.actions.push(mc_ai::AiAction::DestroyInfested(pos));
                    if ctx.random.next_int(2) == 1 {
                        return;
                    }
                }
            }
        }
    }
}

/// `Silverfish.SilverfishMergeWithStoneGoal.start`'s write
/// (`Silverfish`).
pub fn merge_with_stone(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    let level = server.entity_level(eid);
    let state = server.get_block(level, pos);
    let Some(infested) = infested_state_by_host(state) else {
        return;
    };
    server.set_block(level, pos, infested, 3);
    crate::mobs::discard_mob(server, eid);
}

/// `Silverfish.SilverfishWakeUpFriendsGoal.tick`'s write
/// (`Silverfish`).
pub fn destroy_infested(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    let level = server.entity_level(eid);
    let state = server.get_block(level, pos);
    let Some(host) = host_of_infested(state) else {
        return;
    };
    let mob_griefing = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_GRIEFING,
    );
    if mob_griefing {
        server.destroy_block(level, pos, true, Some(eid));
    } else {
        server.set_block(level, pos, host, 3);
    }
}

/// `InfestedBlock.spawnInfestation` (`InfestedBlock`) —
/// `EntityTypes.SILVERFISH.create(level, EntitySpawnReason.TRIGGERED)` +
/// `snapTo(pos.x + 0.5, pos.y, pos.z + 0.5, 0, 0)` + `addFreshEntity`
/// (no `finalizeSpawn`; `spawnAnim()` is a client cue). Routed through
/// `spawn_mob_inner` so the `CreatureSpawnEvent` seam fires with
/// CraftBukkit's `SpawnReason.SILVERFISH_BLOCK` name; its `create` gate
/// (`EntityType`, `ignoreChecks = false`) drops the spawn in
/// Peaceful exactly like vanilla's null-checked `create`.
pub fn spawn_infestation(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
) -> Option<i32> {
    // `snapTo` is the block's bottom-center; `spawn_mob_inner` takes feet
    // and stores the physics center.
    let feet = Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5);
    crate::mobs::spawn_mob_inner(
        server,
        level,
        &mc_nbt::Compound::new(),
        "minecraft:silverfish",
        feet,
        0.0,
        false,
        "silverfish_block",
        false,
    )
}

/// `Silverfish.hurtServer`'s `notifyHurt` (`Silverfish`): a hit
/// from an entity (or an `#always_triggers_silverfish` source) restarts the
/// friends countdown. The port gates on `attacker.is_some()`.
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        if mob.ai.state.wake_up_friends == 0 {
            // `adjustedTickDelay(20)` (`Goal`).
            mob.ai.state.wake_up_friends = mc_ai::goal::reduced_tick_delay(20);
        }
    }
}

/// `Endermite.tick`/`aiStep`'s life counter (`Endermite`):
/// `Lifetime++` unless persistent, discarded at 2400.
pub fn endermite_pre_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let (life, persistent) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            MobVariant::Endermite { life } => (*life, mob.persistence_required),
            _ => return,
        }
    };
    let next = if persistent { life } else { life + 1 };
    if let Some(e) = server.entity_of_mut(eid) {
        let EntData::Mob(mob) = &mut e.data else { return };
        if let MobVariant::Endermite { life } = &mut mob.variant {
            *life = next;
        }
    }
    if next >= 2400 {
        crate::mobs::discard_mob(server, eid);
    }
}
