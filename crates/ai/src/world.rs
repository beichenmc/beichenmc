//! World access for AI / pathfinding. The crate stays pure — no `beichen-server`.
//!
//! Vanilla pathfinding reads `BlockGetter` + collision / fluid / `isPathfindable`.
//! `WalkNodeEvaluator`

use mc_data::block::BlockState;
use mc_data::item::Item;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::BlockGetter;

use crate::mth;
use crate::pathfinder::PathComputationType;
use crate::random::RandomSource;

/// `SectionPos` — a 16³ section coordinate triple (`SectionPos`).
///
/// Only the parts the village goals read are ported: `of(BlockPos)`, the cube
/// walk and `center()`. `SectionPos` packs the three values with
/// `Mth.sectionToBlockCoord`, which is `<< 4` for a non-negative value and the
/// same bit pattern as an arithmetic shift for negatives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl SectionPos {
    pub fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// `SectionPos.of(BlockPos)` (`SectionPos`) — the block
    /// coordinate shifted right by 4 (arithmetic, so negative sections round
    /// down).
    pub fn of(pos: BlockPos) -> Self {
        Self {
            x: pos.x >> 4,
            y: pos.y >> 4,
            z: pos.z >> 4,
        }
    }

    /// `SectionPos.center()` (`SectionPos`):
    /// `new BlockPos(x * 16 + 8, y * 16 + 8, z * 16 + 8)`.
    pub fn center(&self) -> BlockPos {
        BlockPos::new(self.x * 16 + 8, self.y * 16 + 8, self.z * 16 + 8)
    }

    /// `SectionPos.x()`/`y()`/`z()` block origins
    /// (`SectionPos` — `sectionToBlockCoord`).
    pub fn min_block_x(&self) -> i32 {
        self.x << 4
    }
    pub fn min_block_y(&self) -> i32 {
        self.y << 4
    }
    pub fn min_block_z(&self) -> i32 {
        self.z << 4
    }
}

/// One head item's `minecraft:mob_visibility` component (26.3 `items.json`): the mob types the
/// head hides from (a piglin head lists two) and the factor applied against them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MobVisibility {
    pub targeting: [Option<u16>; 2],
    pub visibility: f64,
}

impl EntityRef {
    /// `LivingEntity.getVisibilityPercent(level, targetingEntity)` (`LivingEntity`):
    /// the discrete and invisibility factors, then the head's `mob_visibility` when the targeter's
    /// type is listed, clamped to `[0, 10]`.
    pub fn visibility_percent_for(&self, targeter_type: u16) -> f64 {
        let mut pct = self.visibility_percent;
        if let Some(mv) = self.mob_visibility {
            if mv.targeting.contains(&Some(targeter_type)) {
                pct *= mv.visibility;
            }
        }
        pct.clamp(0.0, 10.0)
    }
}

/// Nearby living / player snapshot for sensors and targeting.
#[derive(Clone, Copy, Debug)]
pub struct EntityRef {
    pub id: i32,
    pub pos: Vec3,
    pub eye_y: f64,
    pub is_player: bool,
    pub is_alive: bool,
    /// `LivingEntity.canBeSeenByAnyone`.
    pub can_be_seen_by_anyone: bool,
    /// `LivingEntity.canBeSeenAsEnemy`.
    pub can_be_seen_as_enemy: bool,
    pub invisible: bool,
    /// `LivingEntity.getVisibilityPercent` without the `mob_visibility` walk: the discrete (x0.8)
    /// and invisibility (x0.7 * armor cover, floored at 0.1) factors. 1.0 when fully visible.
    pub visibility_percent: f64,
    /// The head slot's `minecraft:mob_visibility` component (`LivingEntity`). Only
    /// head items carry it in the 26.3 item data, so one entry covers every equipment slot.
    pub mob_visibility: Option<MobVisibility>,
    pub is_spectator: bool,
    pub is_allied: bool,
    /// `Cat.isLying() || Cat.isRelaxStateOne()` (`Cat`): a cat resting on a bed, which
    /// keeps other cats off that bed. False for every other entity.
    pub cat_resting: bool,
    /// `Llama.getStrength()` — 1..=5, the caravan/chest strength a wolf weighs in `WolfAvoidEntityGoal`
    /// (`Wolf`). `None` for every type that is not a llama.
    pub llama_strength: Option<i32>,
    /// `EntityType` protocol id (`mc_data::registry::protocol_id`), used by
    /// goal code that compares entity kinds (alerting, same-type filters).
    pub type_id: u16,
    /// `TamableAnimal` state for a tamable mob: `(isTame(), getOwner() uuid)`. `None` for every other
    /// entity. `Wolf.wantsToAttack` reads it (`Wolf`).
    pub tame: Option<(bool, Option<u128>)>,
    /// Entity type resource name (`minecraft:piglin`), used by brain sensors
    /// that compare classes (`PiglinSpecificSensor`, `HoglinSpecificSensor`).
    pub type_name: &'static str,
    /// `LivingEntity.getHealth() > 0` (`isAlive` for living entities).
    pub health: f32,
    /// `Player.getAbilities().invulnerable` proxy: creative/spectator
    /// players (`EntitySelector.NO_CREATIVE_OR_SPECTATOR`).
    pub is_creative: bool,
    /// `Entity.isDiscrete()` (sneaking): `Fox`'s `AVOID_PLAYERS` skips a discrete player (`Fox`).
    pub discrete: bool,
    /// The hurt half of `TRUSTED_TARGET_SELECTOR` (`Fox`): `getLastHurtMob() != null` and
    /// `getLastHurtMobTimestamp() < tickCount + 600`, both read from the entity's own tick count.
    pub has_last_hurt_mob: bool,
    /// `Mob.getTarget()` — used by alert/anger goals.
    pub target_id: Option<i32>,
    /// `Player.getMainHandItem()` / `getOffhandItem()` — `TemptGoal`.
    pub main_hand: Item,
    pub off_hand: Item,
    /// `LivingEntity.getItemBySlot` for `EquipmentSlotGroup.ARMOR` in
    /// head→feet order — `PiglinAi.isWearingSafeArmor`.
    pub armor: [Item; 4],
    /// `Entity.getXRot()` / `getYRot()` — `TemptGoal.canScare`.
    pub x_rot: f32,
    pub y_rot: f32,
    /// `AgeableMob.getAge()` (0 adult, negative baby) — `BreedGoal`,
    /// `FollowParentGoal`.
    pub age: i32,
    /// `AgeableMob.isBaby()` / the type's synched baby flag (Zoglin, Piglin
    /// carry their own) — brain sensors (`PiglinSpecificSensor`).
    pub is_baby: bool,
    /// `Animal.isInLove()` — `BreedGoal`.
    pub is_in_love: bool,
    /// `Mob.isPanicking()` — `BreedGoal`.
    pub is_panicking: bool,
    /// `Hoglin.canBeHunted()` — adult and !`CannotBeHunted`
    /// (`Hoglin`); `PiglinSpecificSensor` picks the hunt target with
    /// it. False for every non-hoglin.
    pub hoglin_can_be_hunted: bool,
    /// `ItemEntity.getItem().getItem()` for item entities
    /// (`type_name == "minecraft:item"`); `None` otherwise. The item sensors
    /// read the stack's item.
    pub item: Option<Item>,
    pub can_attack: bool,
    pub bb_width: f32,
    pub bb_height: f32,
    /// `Sheep.getColor() == DyeColor.BLUE` — the
    /// `EvokerWololoSpellGoal.wololoTargeting` selector
    /// (`Evoker`). False for every non-sheep.
    pub sheep_blue: bool,
    /// `ItemEntity.hasPickUpDelay()` (`ItemEntity`): `pickupDelay > 0`.
    /// `Dolphin.ALLOWED_ITEMS` (`Dolphin`) rejects a delayed item. Only
    /// meaningful for `minecraft:item`; false for every other type.
    pub item_has_pickup_delay: bool,
    /// `Entity.isInWater()` (`Entity`, `wasTouchingWater`): the
    /// `Dolphin.ALLOWED_ITEMS` water test (`Dolphin`). Only meaningful
    /// for `minecraft:item`; false for every other type.
    pub item_in_water: bool,
}

impl EntityRef {
    pub fn block_pos(&self) -> BlockPos {
        BlockPos::new(
            crate::mth::floor_f64(self.pos.x),
            crate::mth::floor_f64(self.pos.y),
            crate::mth::floor_f64(self.pos.z),
        )
    }

    pub fn distance_to_sqr(&self, other: Vec3) -> f64 {
        let dx = self.pos.x - other.x;
        let dy = self.pos.y - other.y;
        let dz = self.pos.z - other.z;
        dx * dx + dy * dy + dz * dz
    }
}

/// The fox's goal view (`Fox`), set by the server for foxes and `None` for every other mob. The synched
/// flags are the variant's (`Fox.setFlag`, `Fox`: sitting 1, crouching 4, interested 8, sleeping 32,
/// faceplanted 64). The rest are the world reads the sleep, perch and shelter goals make, answered by the server
/// once per brain tick: `alertable` is `FoxBehaviorGoal.alertable` (`Fox`), `in_village` is
/// `ServerLevel.isVillage`, `is_thundering` is `Level.isThundering`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FoxView {
    pub sitting: bool,
    pub crouching: bool,
    pub interested: bool,
    pub sleeping: bool,
    pub faceplanted: bool,
    pub alertable: bool,
    pub in_village: bool,
    pub is_thundering: bool,
    pub in_powder_snow: bool,
    /// `Fox.isPouncing` (flag 16, `Fox`).
    pub pouncing: bool,
    /// `Fox.isFullyCrouched` (`Fox`): the crouch ramp has reached 5.
    pub fully_crouched: bool,
    /// `FoxSearchForItemsGoal` (`Fox`): the first `ItemEntity` within 8 blocks that the fox may take
    /// (`ALLOWED_ITEMS`: no pick-up delay), or `None`.
    pub item_pos: Option<mc_data::math::Vec3>,
    /// `Fox.isDefending` (flag 128, `Fox`).
    pub defending: bool,
    /// `DATA_TRUSTED_ID_0/1` (`Fox`), slot 0 then slot 1. Each entry is the trusted player's uuid
    /// and, when that player is loaded in the fox's level, its entity id (`EntityReference.getEntity`).
    pub trusted: [Option<(u128, Option<i32>)>; 2],
}

impl FoxView {
    /// `Fox.trusts(entity)` (`Fox`): some trusted entry matches the entity. The id comparison is the
    /// loaded-player form of `EntityReference.matches` (same uuid, in this level).
    pub fn trusts(&self, e: &EntityRef) -> bool {
        self.trusted.iter().flatten().any(|(_, eid)| *eid == Some(e.id))
    }
}

/// The warden's anger snapshot for one brain tick (`Warden.getAngerLevel`,
/// `Warden.getEntityAngryAt`, `Warden`). Anger only moves in
/// server actions, which run after the brain tick, so one snapshot is exact
/// for the whole tick. `None` on [`PathMob`] for every other mob.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WardenAngerView {
    /// `getAngerLevel().isAngry()`.
    pub angry: bool,
    /// `getEntityAngryAt()` — the top targetable suspect while angry.
    pub angry_at: Option<i32>,
    /// The brain's `ATTACK_TARGET` at the tick start as `(eid,
    /// canTargetEntity(target))` — the fight's `canTargetEntity` checks
    /// (`WardenAi`; `SonicBoom`).
    pub attack_target: Option<(i32, bool)>,
}

impl WardenAngerView {
    /// `canTargetEntity(target)` for the tick-start attack target; `None`
    /// when `target` is not that entity.
    pub fn can_target(&self, target: i32) -> Option<bool> {
        match self.attack_target {
            Some((id, can)) if id == target => Some(can),
            _ => None,
        }
    }
}

/// The species state a goal reads, snapshotted from the mob's persisted variant before the goal
/// pass (`PathMob.species`). Each species fills its own slot; a goal of another species sees
/// `None`. Writes go back through `AiAction`, never through this view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpeciesView {
    /// `Bee` hive state (`Bee`).
    pub bee: Option<BeeView>,
    /// The `TamableAnimal` base (wolves, cats, parrots): owner, tame, and the ordered-to-sit flag.
    /// Each tamed species fills it; the next species reuses it without widening `GoalCtx`.
    pub tamable: Option<TamableView>,
    /// `Cat`'s pose state (`IS_LYING`, `RELAX_STATE_ONE`, the sitting pose).
    pub cat: Option<CatView>,
    /// `Panda`'s state a goal reads (the sneeze goal's gates).
    pub panda: Option<PandaView>,
}

/// `Panda`'s fields a goal reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PandaView {
    /// `Panda.isWeak()` (`Panda`): the main gene is `Gene.WEAK`.
    pub weak: bool,
    /// `Panda.canPerformAction()` (`Panda`): not on its back, scared, eating, rolling or
    /// sitting. The port models the back, roll and sit flags; scared and eating are not modelled.
    pub can_perform_action: bool,
 }

/// `TamableAnimal`'s fields a goal reads: `isTame()`, `getOwnerUUID()` (as an integer),
/// `isOrderedToSit()` (`TamableAnimal`), and `unableToMoveToOwner()`:
/// ordered to sit, a passenger, or leashed (`Leashable.mayBeLeashed`). The owner-spectator arm is
/// read from the owner's view by the goal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TamableView {
    pub tame: bool,
    pub owner: Option<u128>,
    pub ordered_to_sit: bool,
    pub unable_to_move_to_owner: bool,
}

/// `Cat`'s pose fields a goal reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatView {
    /// `Cat.isLying()` (`IS_LYING`, metadata 21).
    pub lying: bool,
    /// `Cat.isRelaxStateOne()` (`RELAX_STATE_ONE`, metadata 22).
    pub relaxed: bool,
    /// `TamableAnimal.isInSittingPose()` (the `DATA_FLAGS_ID` bit `0x04`, metadata 18).
    pub sitting_pose: bool,
}

/// An owner player as a goal reads it at `MobWorld::owner_view`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OwnerView {
    /// `Player.isSleeping()`.
    pub sleeping: bool,
    /// `Player.getSleepTimer()`.
    pub sleep_timer: i32,
    /// `Player.blockPosition()`.
    pub block: BlockPos,
    /// `Player.position()` (the feet), for the goal's distance to the cat.
    pub feet: mc_data::math::Vec3,
    /// `Player.isSpectator()` — `LandOnOwnersShoulderGoal.canUse` rejects it
    /// (`LandOnOwnersShoulderGoal`).
    pub spectator: bool,
    /// `Player.getAbilities().flying`.
    pub flying: bool,
    /// `LivingEntity.lastHurtByMob` and its timestamp (`OwnerHurtByTargetGoal`,
    /// `SitWhenOrderedToGoal`): the attacker's entity id and the tick it hit.
    pub last_hurt_by_mob: Option<(i32, i32)>,
    /// `LivingEntity.lastHurtMob` and its timestamp (`OwnerHurtTargetGoal`).
    pub last_hurt_mob: Option<(i32, i32)>,
    /// `owner.getLastDamageSource(100) != null && !damageSource.is(NO_WOLF_RETALIATION)`
    /// (`OwnerHurtByTargetGoal`): the owner took a retaliable hit within 100 ticks.
    pub damage_retaliable: bool,
    /// `Player.isInWater()`.
    pub in_water: bool,
    /// `Player.isInPowderSnow`.
    pub in_powder_snow: bool,
    /// `Player.getBoundingBox()` as `(half_width, height)` at `feet`, for the
    /// `intersects` test.
    pub bb: (f32, f32),
}

/// `Bee`'s hive fields as a goal reads them (`hivePos`, `hasNectar()`, `hasStung()`,
/// `cannotEnterHiveTicks`, `ticksWithoutNectarSinceExitingHive`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeeView {
    pub hive_pos: Option<BlockPos>,
    pub has_nectar: bool,
    pub has_stung: bool,
    pub cannot_enter_hive_ticks: i32,
    pub ticks_without_nectar: i32,
    /// `Bee.isAngry()` (`NeutralMob.isAngry`, `NeutralMob`): the persistent anger
    /// timer is running (`anger_end_time > gameTime`).
    pub angry: bool,
    /// `remainingCooldownBeforeLocatingNewHive` (`Bee.canBeeUse` of `BeeLocateHiveGoal`).
    pub locate_cooldown: i32,
    /// `savedFlowerPos` (`Bee`).
    pub flower_pos: Option<BlockPos>,
    /// `remainingCooldownBeforeLocatingNewFlower` (`BeePollinateGoal.canBeeUse`, `Bee`).
    pub flower_cooldown: i32,
    /// `numCropsGrownSincePollination` (`Bee`).
    pub crops_grown: i32,
}

/// A hive block entity as a goal reads it at `MobWorld::hive_view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiveView {
    /// `BeehiveBlockEntity.isFull()`.
    pub full: bool,
    /// `BeehiveBlockEntity.isFireNearby()`.
    pub near_fire: bool,
}

/// `Llama`'s caravan view for a llama in the world (`Llama`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LlamaCaravanView {
    /// `Llama.getCaravanHead()` (the llama this one follows), `None` when not in a caravan.
    pub head: Option<i32>,
    /// `Llama.hasCaravanTail()`.
    pub has_tail: bool,
    /// `Entity.isLeashed()`.
    pub leashed: bool,
}

/// A player's follow view (`Entity.hasMovedHorizontallyRecently`, `Entity`;
/// `Entity.isPassenger`; `Entity.getDirection`, `Entity`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerFollowView {
    /// The feet position (`Entity.position()`).
    pub pos: Vec3,
    /// `Entity.isPassenger()`.
    pub is_passenger: bool,
    /// `hasMovedHorizontallyRecently()`: the horizontal `lastKnownSpeed` is above `1e-5`.
    pub moved_horizontally: bool,
    /// `Entity.getYRot()`.
    pub y_rot: f32,
}

/// Mutable mob body used by evaluators, navigation and controls.
/// Fields mirror the `Mob` subset those systems touch.
#[derive(Clone, Debug)]
pub struct PathMob {
    pub pos: Vec3,
    /// `Entity.random` as the path search reads it: the start-node candidate scan draws from it
    /// (`FlyNodeEvaluator.iteratePathfindingStartNodeCandidatePositions`). The search advances it.
    pub path_random: crate::random::AtomicLegacyRandom,
    pub bb_width: f32,
    pub bb_height: f32,
    /// `ShoulderRidingEntity.rideCooldownCounter` (`ShoulderRidingEntity`).
    pub ride_cooldown: i32,
    /// `TamableAnimal.isInSittingPose()` — `DATA_FLAGS_ID` bit `0x04`.
    pub in_sitting_pose: bool,
    /// `Entity.isLeashed()` (`LandOnOwnersShoulderGoal`).
    pub is_leashed: bool,
    /// `Llama.caravanHead` (`Llama`): the llama this one follows.
    pub llama_caravan_head: Option<i32>,
    /// `Llama.caravanTail` (`Llama`): the llama following this one.
    pub llama_caravan_tail: Option<i32>,
    /// `LeashFenceKnotEntity` holder (`getLeashHolder() instanceof LeashFenceKnotEntity`,
    /// `LlamaFollowCaravanGoal:tick`).
    pub leashed_to_knot: bool,
    /// `Dolphin.gotFish()` (`Dolphin`), mirrored from the `MobVariant::Dolphin` state.
    pub dolphin_got_fish: bool,
    /// `Dolphin.treasurePos` (`Dolphin`): the treasure target the goal owns (not saved).
    pub dolphin_treasure_pos: Option<BlockPos>,
    pub on_ground: bool,
    pub in_water: bool,
    pub in_liquid: bool,
    pub is_passenger: bool,
    pub max_up_step: f32,
    pub max_fall_distance: i32,
    pub can_stand_on_fluid: bool,
    pub y_rot: f32,
    pub x_rot: f32,
    pub y_head_rot: f32,
    pub y_body_rot: f32,
    pub xo: f64,
    pub zo: f64,
    pub speed: f32,
    pub movement_speed: f64,
    pub flying_speed: f64,
    pub follow_range: f64,
    pub zza: f32,
    pub xxa: f32,
    pub yya: f32,
    pub jumping: bool,
    pub no_gravity: bool,
    pub eid: i32,
    pub tick_count: i32,
    /// This mob's `mob.getNavigation()` kind, mirrored from
    /// `mob.ai.navigation` by the server before each AI step.
    ///
    /// `GoalUtils`/`LandRandomPos`/`HoverRandomPos` receive only a `&PathMob`,
    /// but vanilla's `GoalUtils.isNotStable(navigation, pos)` reaches the
    /// navigation through the mob — `FlyingPathNavigation` overrides
    /// `isStableDestination` (`FlyingPathNavigation`), so the
    /// behaviour is mob-kind dependent. Carrying the kind here keeps that
    /// dispatch without threading a `&PathNavigation` through every helper.
    pub nav_kind: crate::navigation::NavKind,
    /// Per-`PathType` override; `f32::NAN` sentinel → `PathType.getMalus` (128 B vs 256 B `[Option<f32>; 32]`).
    pub malus: [f32; 32],
    pub head_rot_speed: f32,
    pub max_head_x_rot: f32,
    pub max_head_y_rot: f32,
    // --- goal-facing `Mob`/`LivingEntity` state (M1) --------------------
    /// `Mob.getTarget()` snapshot. Positions in it are the values at the
    /// last `MobWorld::entity_ref` refresh; goals re-resolve via
    /// `ctx.world.entity_ref(id)` when they need a live position.
    pub target: Option<EntityRef>,
    /// `LivingEntity.lastHurtByMob` (`LivingEntity`).
    pub last_hurt_by_mob: Option<EntityRef>,
    /// `Llama.didSpit` (`Llama`) — mirrored from the entity by the
    /// server's `spit_at` so `LlamaHurtByTargetGoal.canContinueToUse`
    ///  can stop the chase (the goal has no entity access).
    pub did_spit: bool,
    /// `LivingEntity.lastHurtMob` (`LivingEntity`): the living entity this mob last hit (`Mob`),
    /// refreshed by the server's melee path; forgotten once it is dead (`LivingEntity`).
    pub last_hurt_mob: Option<EntityRef>,
    /// `LivingEntity.lastHurtMobTimestamp` (`LivingEntity`).
    pub last_hurt_mob_timestamp: i32,
    /// `LivingEntity.lastHurtByMobTimestamp` (`LivingEntity`).
    pub last_hurt_by_mob_timestamp: i32,
    /// `Mob.homePosition`/`homeRadius` (`Mob`) — `-1` radius
    /// means "no home" (`hasHome() == false`).
    pub home_pos: BlockPos,
    pub home_radius: i32,
    /// `Zombie.isBaby()`/`AgeableMob` — melee reach + speed modifiers.
    pub is_baby: bool,
    /// `Mob.aggressive` (`Mob.DATA_MOB_FLAGS_ID` bit 4).
    pub aggressive: bool,
    /// `Mob.noActionTime` (`Mob`).
    pub no_action_time: i32,
    /// `LivingEntity.isUsingItem()` + `getTicksUsingItem()` + `getUseItem()`.
    pub is_using_item: bool,
    pub use_item_ticks: i32,
    pub use_item: Item,
    /// The hand of the last `startUsingItem` (`LivingEntity.LIVING_ENTITY_FLAG_OFF_HAND`,
    /// `LivingEntity`). `stopUsingItem` clears only the using bit
    /// (`LivingEntity`), so this hand survives the stop.
    pub use_item_hand: crate::action::Hand,
    /// `Mob.getItemInHand`/`getItemBySlot` subset the goals read.
    pub main_hand: Item,
    pub off_hand: Item,
    pub head_item: Item,
    /// `Entity.isOnFire()`.
    pub is_on_fire: bool,
    pub in_lava: bool,
    /// The warden's anger snapshot ([`WardenAngerView`]), set by the server
    /// before each brain tick.
    pub warden_anger: Option<WardenAngerView>,
    /// `LivingEntity.isInWaterOrRain()` (water or the rain level check).
    pub in_water_or_rain: bool,
    /// `Level.isBrightOutside()` (`skyDarken < 4`, `Level`).
    pub is_bright_outside: bool,
    /// The fox's goal view (`Fox`); `None` for every other mob (see [`FoxView`]).
    pub fox: Option<FoxView>,
    /// `Entity.horizontalCollision` — `DoorInteractGoal` gate.
    pub horizontal_collision: bool,
    /// `Ravager.hasLineOfSight` (`Ravager`): a stunned or
    /// roaring Ravager sees nothing; the server sets it before each brain tick.
    pub line_of_sight_blocked: bool,
    /// `LivingEntity.swinging`.
    pub swinging: bool,
    /// `Entity.getFluidHeight(FluidTags.WATER)` + `getFluidJumpThreshold()`
    /// (`Entity`) — `FloatGoal` gate.
    pub fluid_height: f32,
    pub fluid_jump_threshold: f32,
    /// `Mob.canPickUpLoot()` (`Mob`).
    pub can_pick_up_loot: bool,
    /// Mounted `Mob.chargeSpeedModifier()` for `SpearUseGoal`; 1.0 when not
    /// riding a charging mob.
    pub vehicle_charge_speed: f32,
    /// `Entity.hasControllingPassenger()` (`Entity`); the server keeps
    /// this in sync with the real passenger list.
    pub has_controlling_passenger: bool,
    /// `Entity.getDeltaMovement()`/`setDeltaMovement`: goals write the intended
    /// velocity here and the server applies it to the real entity
    /// (`LeapAtTargetGoal`, `RemoveBlockGoal`).
    pub delta_movement: Vec3,
    /// `EntityType` protocol id (`mc_data::registry::protocol_id`) — same-type
    /// filters (`HurtByTargetGoal.alertOthers`, `FollowParentGoal`, ...).
    pub type_id: u16,
    /// `AgeableMob.getAge()` — 0 = adult, negative = baby (`BreedGoal`,
    /// `FollowParentGoal`).
    pub age: i32,
    /// `Animal.isInLove()` — `Animal`.
    pub is_in_love: bool,
    /// `Mob.isPanicking()` — `isPanicking` set while a `PanicGoal` runs.
    pub is_panicking: bool,
    /// `LivingEntity.getLastDamageSource().is(DamageTypeTags.PANIC_CAUSES)`,
    /// computed by the server from the damage type of the last hit (`PanicGoal`).
    pub last_damage_panics: bool,
    /// `LivingEntity.lastDamageStamp` (`LivingEntity`) as game time —
    /// `getLastDamageSource()` returns `null` once
    /// `level.getGameTime() - lastDamageStamp > 40` (`LivingEntity`),
    /// so the server clears [`PathMob::last_damage_panics`] from this stamp.
    pub last_damage_stamp: i64,
    /// `Entity.isAlive()` — `!isRemoved() && !isDeadOrDying()`. Read by
    /// `TradeWithPlayerGoal.canUse` (`TradeWithPlayerGoal`).
    pub is_alive: bool,
    /// `IronGolem.isPlayerCreated()` (`IronGolem`) — a
    /// player-built golem never attacks a player
    /// (`IronGolem.canAttack`, `IronGolem`). False for every
    /// other mob. On `PathMob`: the goals read the mob's own flag.
    pub player_created: bool,
    /// `WanderingTrader.wanderTarget` (`WanderingTrader`) —
    /// the `WanderToPositionGoal` destination. Persistent across the
    /// per-tick body swap (the goal clears it through
    /// [`crate::AiAction::SetWanderTarget`]).
    pub wander_target: Option<BlockPos>,
    /// `Entity.getPassengers()` ids, for `TemptingSensor`'s `!body.hasPassenger(player)`
    /// filter (`TemptingSensor`). Empty for every mob without riders.
    pub passenger_ids: Vec<i32>,
    /// `HappyGhast.isOnStillTimeout()` (`HappyGhast`): the body is
    /// held still by its server still timeout or the stays-still flag. Read by
    /// the flight move control's `shouldBeStopped` and the float goal.
    pub stays_still: bool,
    /// `HappyGhast.isWearingBodyArmor()` (`Mob.getItemBySlot(BODY)` non-empty): the
    /// harness gate of the adult tempt predicate (`HappyGhast`).
    pub has_body_armour: bool,
    /// `Entity.syncVelocity` (`Entity`; set by `markHurt`,
    /// `Entity`; cleared by `ServerEntity.sendChanges`,
    /// `ServerEntity`) — the velocity resend flag after a hit or a
    /// throw. The 26.3 hurt gates (`TradeWithPlayerGoal`,
    /// `LookAndFollowTradingPlayerSink`) read `wasHurtRecently()`, i.e.
    /// `hurt_time`, not this flag.
    pub hurt_marked: bool,
    /// `GoatAi.IDLE` gate: whether `Brain.startEachNonRunningBehavior` would
    /// start an IDLE behaviour this tick (`Brain`, active only
    /// while IDLE is the brain's activity). Set by the goat's pre-tick; only
    /// goats read it.
    pub brain_idle_active: bool,
    /// `DifficultyInstance.getEffectiveDifficulty()` at the mob's position
    /// (the server computes it once per tick from the world difficulty).
    pub difficulty_effective: f32,
    // --- M2 hostile families ---------------------------------------------
    /// `Creeper.getSwellDir()` — `DATA_SWELL_DIR` snapshot for `SwellGoal`
    /// (`Creeper`, `SwellGoal`).
    pub swell_dir: i32,
    /// `Entity.onClimbable()` — `getBlockState(blockPosition()).is(CLIMBABLE)`
    /// (`Entity`), or `Spider.isClimbing()` for the spider
    /// family (it overrides the method, `Spider`).
    pub on_climbable: bool,
    /// `Slime.getSize()` — the synched size drives the jump delay and the
    /// squish damage (`Slime`).
    pub slime_size: i32,
    /// `MagmaCube.canDealDamage()` is `isEffectiveAi()` alone (`MagmaCube`): a tiny magma
    /// cube still deals damage and divides its jump delay (`Slime` move control).
    pub slime_is_magma: bool,
    /// `Enderman.getCarriedBlock() != null` — `EndermanTakeBlockGoal.canUse`
    /// and `EndermanLeaveBlockGoal.canUse` gates (`Enderman`).
    pub has_carried_block: bool,
    /// `Silverfish.SilverfishWakeUpFriendsGoal` — the "look for friends"
    /// countdown (`Silverfish`).
    pub wake_up_friends: i32,
    /// The species state a goal reads (`SpeciesView`). The host fills it from the mob's persisted
    /// variant before the goal pass; goals never write it, they push `AiAction`s, which the host
    /// applies to the variant. One snapshot channel for every species, so `GoalCtx` stays fixed.
    pub species: SpeciesView,
    /// `NeutralMob.getPersistentAngerTarget()` (`NeutralMob`) as a live entity id, for the
    /// `isAngryAt` predicate of a neutral mob's player target (`NeutralMob`).
    pub persistent_anger_target: Option<i32>,
    /// `NeutralMob.isAngryAtAllPlayers` (`NeutralMob`): `UNIVERSAL_ANGER`, the anger timer is
    /// running and there is no persistent target. The server sets it per tick (`neutral::anger_at_all_players`).
    pub persistent_anger_all: bool,
    /// `ResetUniversalAngerTargetGoal.lastHurtByPlayerTimestamp` (`ResetUniversalAngerTargetGoal`):
    /// the hurt timestamp the last universal reset handled. Server-side state, kept across ticks.
    pub universal_reset_timestamp: i32,
    /// `Phantom.getPhantomSize()` — the synched circle height
    /// (`Phantom`).
    pub phantom_size: i32,
    /// `Phantom.anchorPoint` (Vec3i) + whether it is set yet
    /// (`Phantom`).
    pub phantom_anchor: mc_data::math::BlockPos,
    /// `Phantom.attackPhase` (`Phantom`: 0 circling, 1 swooping,
    /// 2 landing approach, 3 landing).
    pub phantom_phase: i32,
    /// `Phantom.anchorPoint == null` gate (`Phantom`) — the
    /// anchor is only meaningful once `finalizeSpawn`/load has set it.
    pub phantom_anchor_set: bool,
    /// `Phantom.moveTargetPoint` (`Phantom`) — the current point the
    /// `PhantomMoveControl` steers towards (set by the circle/sweep goals).
    pub phantom_move_target: Vec3,
    /// Transient flight target position for `minecraft:bat` (not persisted).
    pub bat_target_pos: Option<mc_data::math::BlockPos>,
    /// Transient flag set by `allay::pre_tick` while dancing or actively
    /// chasing/depositing items so idle wandering yields cleanly.
    pub allay_busy: bool,
    /// `Mob.getLightLevelDependentMagicValue()` at the mob's block position
    /// (`LevelReader.getLightLevelDependentMagicValue`, `LevelReader`)
    /// — the spider's `>= 0.5F` target/attack gates
    /// (`Spider`).
    pub light_level_magic: f32,
    /// `Slime.SlimeMoveControl` state (`Slime`):
    /// `operation == MOVE_TO` (`setWantedMovement`), the speed modifier, the
    /// `setDirection` yaw + aggressive flag and the jump-delay counter.
    pub slime_move_to: bool,
    pub slime_speed_modifier: f64,
    pub slime_dir_rot: f32,
    pub slime_aggressive: bool,
    pub slime_jump_delay: i32,
    /// `SulfurCube.pickupTimer <= 0` (`SulfurCube`) — the
    /// `SulfurCubeSearchForItemsGoal.canUse` gate (also shearing's 100-tick
    /// cooldown).
    pub cube_pickup_ready: bool,
    /// `LivingEntity.hurtTime` (`LivingEntity`) — read by
    /// `Phantom.PhantomSweepAttackGoal.canContinueToUse` (`Phantom`).
    pub hurt_time: i32,
    /// `LivingEntity.airSupply` (`LivingEntity`; max 300). Read by
    /// `BreathAirGoal.canUse` (`BreathAirGoal`, `< 140`). The server
    /// seeds it from `living.air_supply` before the AI tick, as with `hurt_time`.
    pub air_supply: i32,
    /// `LivingEntity.hasEffect(LEVITATION)` — the `Slime.SlimeRandomDirectionGoal`
    /// gate (`Slime`).
    pub has_levitation: bool,
    /// `Mob.isNoAi()` (`Mob`) — `isEffectiveAi()` (`Slime.isDealsDamage`).
    pub no_ai: bool,
    /// `Phantom.PhantomMoveControl.speed` (`Phantom`, starts at
    /// `0.1F`) — the control's speed ramp state.
    pub phantom_control_speed: f32,
    /// `Enderman.targetChangeTime` (`Enderman`) — the last tick
    /// `setTarget` ran (the bright-day teleport gate).
    pub target_change_tick: i32,
    /// The tick the current target was acquired (None -> Some, or a different
    /// target), stamped by `GoalCtx::set_target`. `EndermanLookForPlayerGoal.tick`'s
    /// pending arm skips the stare/teleport arm that tick (`Enderman`),
    /// while `setTarget` itself is re-invoked every `canContinueToUse` (`TargetGoal`).
    pub target_acquired_tick: i32,
    /// `Hoglin.attackAnimationRemainingTicks` /
    /// `Zoglin.attackAnimationRemainingTicks` (`Hoglin`,
    /// `Zoglin`) — the 10-tick attack-animation countdown
    /// set by `doHurtTarget`'s entity-event 4 (`Hoglin`,
    /// `Zoglin`) and decremented in `aiStep`
    /// (`Hoglin`, `Zoglin`). The port
    /// owns the shared `aiStep`, so `custom_server_ai_step`
    /// (`crates/server/.../mobs/hoglin.rs`) decrements it.
    pub hoglin_attack_ticks: i32,
    // --- M5 illager / guardian / shulker / golem families -----------------
    /// `SpellcasterIllager.spellCastingTickCount`
    /// (`SpellcasterIllager`) — mirror of the `MobVariant` field the
    /// goals read and `SpellcasterIllager.customServerAiStep`
    /// decrements.
    pub spell_casting_tick_count: i32,
    /// `SpellcasterIllager.currentSpell` (the `IllagerSpell` id).
    pub current_spell: u8,
    /// `PatrollingMonster.isPatrolling()` (`PatrollingMonster`).
    pub patrolling: bool,
    /// `PatrollingMonster.isPatrolLeader()`.
    pub patrol_leader: bool,
    /// `PatrollingMonster.getPatrolTarget()` — `LongDistancePatrolGoal`
    /// reads and rewrites it.
    pub patrol_target: Option<BlockPos>,
    /// `Vindicator.isJohnny` (`Vindicator`) — the
    /// `VindicatorJohnnyAttackGoal` gate.
    pub johnny: bool,
    /// `Witch.healRaidersGoal.decrementCooldown()`'s counter
    /// (`Witch`, `NearestHealableRaiderTargetGoal`): the
    /// goal object lives in the selector (which the server cannot reach while
    /// the goal tick holds it), so `Witch.aiStep`'s
    /// `decrementCooldown()`/`getCooldown()` pair runs over this mirror, and
    /// the goal drives it through [`crate::Action::…`] writes below.
    pub witch_heal_cooldown: i32,
    /// `NearestAttackableWitchTargetGoal.canAttack`
    /// (`NearestAttackableWitchTargetGoal`) — the flag
    /// `Witch.aiStep` (`Witch`) sets from the heal cooldown and
    /// the goal's `canUse` reads.
    pub witch_can_attack_players: bool,
    /// `Vex.isCharging()` (`Vex`, `DATA_FLAGS_ID` bit 0).
    pub vex_charging: bool,
    /// `Vex.getBoundOrigin()` (`Vex`).
    pub vex_bound_origin: Option<BlockPos>,
    /// `Squid.movementVector` (`Squid`): written by `SquidRandomMovementGoal` and
    /// `SquidFleeGoal`; the server mirrors it from and back to the squid's `SquidMotion`.
    pub squid_movement_vector: mc_data::math::Vec3,
    /// `Pufferfish.inflateCounter` (`Pufferfish`), written by `PufferfishPuffGoal`.
    pub pufferfish_inflate_counter: i32,
    /// `Pufferfish.deflateTimer` (`Pufferfish`), reset by `PufferfishPuffGoal.start`.
    pub pufferfish_deflate_timer: i32,
    /// `Vex.owner` (`Vex`) as a live entity id —
    /// `VexCopyOwnerTargetGoal` reads the owner's target.
    pub owner_id: Option<i32>,
    /// `LivingEntity.hasEffect(MobEffects.INVISIBILITY)` — the
    /// `IllusionerMirrorSpellGoal` gate (`Illusioner`).
    pub has_invisibility: bool,
    /// `Evoker.wololoTarget` (`Evoker`) as a live entity id — the
    /// evoker's wololo goal picks a blue sheep within
    /// `inflate(16, 4, 16)` (`Evoker`) and its casting goal
    /// looks at it (`Evoker`).
    pub wololo_target_id: Option<i32>,
    // --- raids (`Raider`, `PathfindToRaidGoal`, `RaiderCelebration`) ------
    /// `Raider.getCurrentRaid() != null` (`Raider`). The goals
    /// that only test for a raid reference use this (`HoldGroundAttackGoal`,
    /// `RaiderCelebration`).
    pub has_raid: bool,
    /// `Raider.hasActiveRaid()` — the raid exists and `isActive()`
    /// (`Raider`).
    pub raid_active: bool,
    /// `getCurrentRaid().isOver()` (`Raider`).
    pub raid_over: bool,
    /// `getCurrentRaid().isLoss()` (`RaiderCelebration.canUse`).
    pub raid_loss: bool,
    /// `getCurrentRaid().getCenter()` — the `PathfindToRaidGoal` attraction
    /// point (`PathfindToRaidGoal`).
    pub raid_center: Option<BlockPos>,
    /// `ServerLevel.isVillage(mob.blockPosition())`
    /// (`PathfindToRaidGoal`).
    pub raid_in_village: bool,
    /// `raid.getLeader(wave) != null && leader.isAlive()` — the
    /// `ObtainRaidLeaderBannerGoal.cannotPickUpBanner` gate
    /// (`Raider`).
    pub raid_has_live_leader: bool,
    /// `Raider.IS_CELEBRATING` (`Raider`) — metadata 16.
    pub celebrating: bool,
    /// `Villager.getInventory().countItem(BONE_MEAL)` — the bone-meal stock
    /// `UseBonemeal` spends (`UseBonemeal`); the server fills this in.
    pub villager_bone_meal: i32,
    /// `VillagerData.profession().is(FARMER)` — `HarvestFarmland`'s start gate
    /// (`HarvestFarmland`). `UseBonemeal` has no such gate: the WORK
    /// `RunOne` only changes its weight (`VillagerGoalPackages`).
    pub villager_is_farmer: bool,
    /// `Villager.hasFarmSeeds()` (`Villager`): the inventory has a
    /// `#minecraft:villager_plantable_seeds` stack. Gates the replant write.
    pub villager_has_farm_seeds: bool,
    /// The profession's `secondaryPoi` block set (`VillagerProfession`): only the
    /// farmer has one (`Blocks.FARMLAND`, `VillagerProfession`).
    /// `SecondaryPoiSensor` scans for these to fill `SECONDARY_JOB_SITE`.
    pub villager_secondary_blocks: &'static [&'static str],
    /// The `GiveGiftToHero` loot table for this villager's profession
    /// (`GiveGiftToHero.getLootTableToThrow`, `GiveGiftToHero`);
    /// empty for non-villagers. The server resolves the table from the
    /// villager data because `MobWorld` has no profession registry.
    pub villager_gift_table: &'static str,
}

impl Default for PathMob {
    fn default() -> Self {
        Self {
            pos: Vec3::new(0.5, 1.0, 0.5),
            bb_width: 0.6,
            bb_height: 1.95,
            nav_kind: crate::navigation::NavKind::Ground,
            ride_cooldown: 0,
            in_sitting_pose: false,
            is_leashed: false,
            llama_caravan_head: None,
            llama_caravan_tail: None,
            leashed_to_knot: false,
            dolphin_got_fish: false,
            dolphin_treasure_pos: None,
            on_ground: true,
            in_water: false,
            in_liquid: false,
            warden_anger: None,
            is_passenger: false,
            max_up_step: 0.6,
            max_fall_distance: 3,
            can_stand_on_fluid: false,
            y_rot: 0.0,
            x_rot: 0.0,
            y_head_rot: 0.0,
            y_body_rot: 0.0,
            xo: 0.5,
            zo: 0.5,
            speed: 0.23,
            movement_speed: 0.25,
            flying_speed: 0.4,
            follow_range: 16.0,
            zza: 0.0,
            xxa: 0.0,
            yya: 0.0,
            jumping: false,
            no_gravity: false,
            eid: 1,
            tick_count: 0,
            malus: [f32::NAN; 32],
            path_random: crate::random::AtomicLegacyRandom::new(crate::random::LegacyRandom::new(0)),
            head_rot_speed: 10.0,
            max_head_x_rot: 40.0,
            max_head_y_rot: 75.0,
            target: None,
            last_hurt_by_mob: None,
            did_spit: false,
            last_hurt_by_mob_timestamp: 0,
            last_hurt_mob: None,
            last_hurt_mob_timestamp: 0,
            home_pos: BlockPos::new(0, 0, 0),
            home_radius: -1,
            is_baby: false,
            aggressive: false,
            no_action_time: 0,
            is_using_item: false,
            use_item_ticks: 0,
            use_item: Item::AIR,
            use_item_hand: crate::action::Hand::MainHand,
            main_hand: Item::AIR,
            off_hand: Item::AIR,
            head_item: Item::AIR,
            is_on_fire: false,
            in_lava: false,
            in_water_or_rain: false,
            is_bright_outside: false,
            fox: None,
            horizontal_collision: false,
            line_of_sight_blocked: false,
            swinging: false,
            fluid_height: 0.0,
            fluid_jump_threshold: 0.4,
            can_pick_up_loot: false,
            vehicle_charge_speed: 1.0,
            has_controlling_passenger: false,
            delta_movement: Vec3::ZERO,
            type_id: 0,
            age: 0,
            is_in_love: false,
            is_panicking: false,
            last_damage_panics: false,
            last_damage_stamp: i64::MIN / 2,
            is_alive: true,
            player_created: false,
            wander_target: None,
            passenger_ids: Vec::new(),
            stays_still: false,
            has_body_armour: false,
            hurt_marked: false,
            brain_idle_active: false,
            difficulty_effective: 0.0,
            swell_dir: -1,
            on_climbable: false,
            slime_size: 1,
            slime_is_magma: false,
            has_carried_block: false,
            wake_up_friends: 0,
            species: SpeciesView::default(),
            persistent_anger_target: None,
            persistent_anger_all: false,
            universal_reset_timestamp: 0,
            phantom_size: 0,
            phantom_anchor: BlockPos::new(0, 0, 0),
            phantom_phase: 0,
            phantom_anchor_set: false,
            phantom_move_target: Vec3::new(0.0, 0.0, 0.0),
            bat_target_pos: None,
            allay_busy: false,
            light_level_magic: 0.0,
            slime_move_to: false,
            slime_speed_modifier: 0.0,
            slime_dir_rot: 0.0,
            slime_aggressive: false,
            slime_jump_delay: 0,
            cube_pickup_ready: true,
            hurt_time: 0,
            air_supply: 300,
            has_levitation: false,
            no_ai: false,
            phantom_control_speed: 0.1,
            target_change_tick: 0,
            target_acquired_tick: -1,
            hoglin_attack_ticks: 0,
            spell_casting_tick_count: 0,
            current_spell: 0,
            patrolling: false,
            patrol_leader: false,
            patrol_target: None,
            johnny: false,
            witch_heal_cooldown: 0,
            witch_can_attack_players: true,
            vex_charging: false,
            vex_bound_origin: None,
            squid_movement_vector: mc_data::math::Vec3::ZERO,
            pufferfish_inflate_counter: 0,
            pufferfish_deflate_timer: 0,
            owner_id: None,
            has_invisibility: false,
            wololo_target_id: None,
            has_raid: false,
            raid_active: false,
            raid_over: false,
            raid_loss: false,
            raid_center: None,
            raid_in_village: false,
            raid_has_live_leader: false,
            celebrating: false,
            villager_gift_table: "",
            villager_bone_meal: 0,
            villager_is_farmer: false,
            villager_has_farm_seeds: false,
            villager_secondary_blocks: &[],
        }
    }
}

impl PathMob {
    pub fn block_position(&self) -> BlockPos {
        BlockPos::new(
            crate::mth::floor_f64(self.pos.x),
            crate::mth::floor_f64(self.pos.y),
            crate::mth::floor_f64(self.pos.z),
        )
    }

    pub fn block_y(&self) -> i32 {
        crate::mth::floor_f64(self.pos.y)
    }

    pub fn bounding_box(&self) -> Aabb {
        let hw = self.bb_width as f64 * 0.5;
        Aabb::new(
            self.pos.x - hw,
            self.pos.y,
            self.pos.z - hw,
            self.pos.x + hw,
            self.pos.y + self.bb_height as f64,
            self.pos.z + hw,
        )
    }

    /// `Mob.getPathfindingMalus` — `Mob`.
    #[inline]
    pub fn pathfinding_malus(&self, ty: crate::pathfinder::PathType) -> f32 {
        let v = self.malus[ty as usize];
        if v.is_nan() { ty.malus() } else { v }
    }

    #[inline]
    pub fn set_pathfinding_malus(&mut self, ty: crate::pathfinder::PathType, cost: f32) {
        self.malus[ty as usize] = cost;
    }

    /// `Entity.getEyeY()` = `getY() + getEyeHeight()` (`Entity`). The eye height is the entity type's `eyeHeight`
    /// (`EntityTypes`, the `eyeHeight(...)` builder, e.g. zombie 1.74, villager 1.62), scaled by the body's box
    /// over the adult box (`EntityDimensions.scale`, so a baby's eye is its scaled eye). A type with no table entry
    /// uses the `EntityDimensions` default of `0.85 × height`.
    pub fn eye_y(&self) -> f64 {
        let record = mc_data::registry::entry_name("minecraft:entity_type", self.type_id as i32)
            .and_then(mc_data::entity::EntityType::from_name)
            .map(|t| t.record());
        match record {
            // `EntityDimensions.scale` multiplies the eye height with the box: an adult's scale is exactly 1.
            Some(r) if r.height > 0.0 => self.pos.y + r.eye_height as f64 * (self.bb_height as f64 / r.height as f64),
            _ => self.pos.y + self.bb_height as f64 * 0.85,
        }
    }

    /// `Entity.distanceToSqr(double, double, double)`.
    pub fn distance_to_sqr_xyz(&self, x: f64, y: f64, z: f64) -> f64 {
        let dx = self.pos.x - x;
        let dy = self.pos.y - y;
        let dz = self.pos.z - z;
        dx * dx + dy * dy + dz * dz
    }

    /// `Entity.distanceToSqr(Vec3)`.
    pub fn distance_to_sqr_vec(&self, v: Vec3) -> f64 {
        self.distance_to_sqr_xyz(v.x, v.y, v.z)
    }

    /// `Entity.distanceToSqr(Entity)`.
    pub fn distance_to_sqr_ref(&self, other: &EntityRef) -> f64 {
        self.distance_to_sqr_vec(other.pos)
    }

    /// `Mob.hasHome()` — `Mob` (`homeRadius != -1`).
    pub fn has_home(&self) -> bool {
        self.home_radius != -1
    }

    /// `Mob.isWithinHome(BlockPos)` — `Mob`.
    pub fn is_within_home_block(&self, pos: BlockPos) -> bool {
        if self.home_radius == -1 {
            return true;
        }
        let dx = (self.home_pos.x - pos.x) as f64;
        let dy = (self.home_pos.y - pos.y) as f64;
        let dz = (self.home_pos.z - pos.z) as f64;
        let r = self.home_radius as f64;
        dx * dx + dy * dy + dz * dz < r * r
    }

    /// `Mob.isWithinHome(Vec3)` — `Mob` (`distToCenterSqr`: the
    /// position is the block's bottom-center).
    pub fn is_within_home_vec(&self, pos: Vec3) -> bool {
        if self.home_radius == -1 {
            return true;
        }
        let cx = self.home_pos.x as f64 + 0.5;
        let cy = self.home_pos.y as f64 + 0.5;
        let cz = self.home_pos.z as f64 + 0.5;
        let dx = cx - pos.x;
        let dy = cy - pos.y;
        let dz = cz - pos.z;
        let r = self.home_radius as f64;
        dx * dx + dy * dy + dz * dz < r * r
    }

    /// `Mob.isWithinHome()` — `Mob`.
    pub fn is_within_home(&self) -> bool {
        self.is_within_home_block(self.block_position())
    }

    /// `Mob.isWithinMeleeAttackRange(LivingEntity)` — `Mob` with no
    /// `ATTACK_RANGE` component, i.e. `[0, DEFAULT_ATTACK_REACH]`:
    /// `getAttackBoundingBox(range).intersects(target.getHitbox())`,
    /// `DEFAULT_ATTACK_REACH = sqrt(2.04) - 0.6` (`Mob`).
    pub fn is_within_melee_attack_range(&self, target: &EntityRef) -> bool {
        const DEFAULT_ATTACK_REACH: f64 = 0.828_285_648_512_600_4; // sqrt(2.0399999618530273) - 0.6000000238418579
        self.attack_bounding_box(DEFAULT_ATTACK_REACH)
            .intersects(&entity_box(target))
    }

    /// `Mob.getAttackBoundingBox(double)` — `Mob` (mount union box
    /// omitted: `PathMob` has no vehicle box).
    pub fn attack_bounding_box(&self, horizontal_expansion: f64) -> Aabb {
        let b = self.bounding_box();
        Aabb::new(
            b.min_x - horizontal_expansion,
            b.min_y,
            b.min_z - horizontal_expansion,
            b.max_x + horizontal_expansion,
            b.max_y,
            b.max_z + horizontal_expansion,
        )
    }

    /// `Mob.setSpeed(float)` — `Mob`: `LivingEntity.setSpeed` plus
    /// `setZza(speed)`, which is what makes the mob actually travel.
    pub fn set_speed(&mut self, speed: f32) {
        self.speed = speed;
        self.zza = speed;
    }

    /// `Mob.lookAt(Entity, float, float)` — `Mob`.
    pub fn look_at(&mut self, target: &EntityRef, y_max: f32, x_max: f32) {
        let xd = target.pos.x - self.pos.x;
        let zd = target.pos.z - self.pos.z;
        let yd = target.eye_y - self.eye_y();
        let sd = (xd * xd + zd * zd).sqrt();
        let y_rot_d = (mth::atan2(zd, xd) as f32 * mth::RAD_TO_DEG) - 90.0;
        let x_rot_d = -(mth::atan2(yd, sd) as f32 * mth::RAD_TO_DEG);
        self.x_rot = mth::rotate_towards(self.x_rot, x_rot_d, x_max);
        self.y_rot = mth::rotate_towards(self.y_rot, y_rot_d, y_max);
    }

    /// `Mob.stopInPlace()` (`Mob`): stop navigation,
    /// zero the move inputs/speed and the delta movement.
    /// (`resetAngularLeashMomentum` has no port; leashes are not
    /// modeled yet.)
    pub fn stop_in_place(&mut self) {
        self.xxa = 0.0;
        self.yya = 0.0;
        self.set_speed(0.0);
        self.delta_movement = Vec3::default();
    }

    /// Minimal `EntityRef` view of this body for targeting-condition tests
    /// (`TargetingConditions.test` reads `can_attack`, `is_allied` and the
    /// position, plus the id for the self-check).
    pub fn self_ref(&self) -> EntityRef {
        EntityRef {
            id: self.eid,
            pos: self.pos,
            eye_y: self.eye_y(),
            is_player: false,
            is_alive: true,
            can_be_seen_by_anyone: true,
            can_be_seen_as_enemy: true,
            invisible: false,
            visibility_percent: 1.0,
            mob_visibility: None,
            is_spectator: false,
            is_allied: false,
            cat_resting: false,
            llama_strength: None,
            type_id: self.type_id,
            tame: None,
            type_name: "",
            health: 1.0,
            is_creative: false,
            discrete: false,
            has_last_hurt_mob: false,
            target_id: None,
            main_hand: self.main_hand,
            off_hand: self.off_hand,
            armor: [Item::AIR; 4],
            x_rot: self.x_rot,
            y_rot: self.y_rot,
            age: self.age,
            is_baby: self.is_baby,
            is_in_love: false,
            is_panicking: self.is_panicking,
            hoglin_can_be_hunted: false,
            item: None,
            can_attack: !self.no_ai,
            bb_width: self.bb_width,
            bb_height: self.bb_height,
            sheep_blue: false,
            item_has_pickup_delay: false,
            item_in_water: false,
        }
    }
}

/// `LivingEntity.getHitbox()` — `Entity.getBoundingBox()` for a snapshot.
pub fn entity_box(e: &EntityRef) -> Aabb {
    let hw = e.bb_width as f64 * 0.5;
    Aabb::new(
        e.pos.x - hw,
        e.pos.y,
        e.pos.z - hw,
        e.pos.x + hw,
        e.pos.y + e.bb_height as f64,
        e.pos.z + hw,
    )
}

/// `Difficulty`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Difficulty {
    Peaceful = 0,
    Easy = 1,
    Normal = 2,
    Hard = 3,
}

impl Difficulty {
    /// `Difficulty.getId()`.
    pub fn id(self) -> i32 {
        self as i32
    }
}

/// `Raid` state a brain behavior reads through [`MobWorld::nearby_raid`]
/// (`ServerLevel.getRaidAt` → `Raids.getNearbyRaid`, `Raids`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RaidView {
    /// `Raid.isActive()` (`Raid`) — the `active` flag
    /// `Raid.tick` refreshes from the center chunk's loaded state
    /// (`Raid`).
    pub active: bool,
    /// `Raid.hasFirstWaveSpawned()` (`Raid`).
    pub first_wave_spawned: bool,
    /// `Raid.isBetweenWaves()` (`Raid`).
    pub between_waves: bool,
    /// `Raid.isStopped()` (`Raid`).
    pub stopped: bool,
    /// `Raid.isVictory()` (`Raid`) — the
    /// `CelebrateVillagersSurvivedRaid` and
    /// `VillagerGoalPackages.raidExistsAndNotVictory` gate.
    pub victory: bool,
    /// `Raid.isLoss()` (`Raid`).
    pub loss: bool,
}

/// One villager offer as the trade display reads it: `MerchantOffer.getCostA`,
/// `getCostB` and `isOutOfStock` (`MerchantOffer`). The result stack is
/// resolved server-side from the same offer index.
#[derive(Clone, Copy, Debug)]
pub struct DisplayOffer {
    pub cost_a: mc_data::item::Item,
    pub cost_b: Option<mc_data::item::Item>,
    pub in_stock: bool,
}

/// How far an entity's bounding box can reach past its position on x and z (half the widest ported mob plus margin).
/// Box queries widen their candidate search by this; the exact box test follows.
pub const ENTITY_SEARCH_MARGIN: f64 = 2.0;

/// `AABB.intersects` of an entity's bounding box with `center ± (dx, dy, dz)`: the box at `pos` (feet) with the
/// entity's width and height (`Entity.getBoundingBox`), strict overlap as in `AABB.intersects`.
pub fn entity_box_meets(e: &EntityRef, center: Vec3, dx: f64, dy: f64, dz: f64) -> bool {
    let hw = f64::from(e.bb_width) / 2.0;
    e.pos.x + hw > center.x - dx
        && e.pos.x - hw < center.x + dx
        && e.pos.y < center.y + dy
        && e.pos.y + f64::from(e.bb_height) > center.y - dy
        && e.pos.z + hw > center.z - dz
        && e.pos.z - hw < center.z + dz
}

/// Block + entity + RNG surface. Implementors back this with a loaded region
/// or a synthetic grid. Default methods derive pathfinding properties from
/// `mc-data` physics / tags.
pub trait MobWorld: BlockGetter {
    fn min_y(&self) -> i32 {
        -64
    }
    /// The level's dimension key (`Level.dimension()`), the `GlobalPos` dimension of the
    /// `Set<GlobalPos>` memories (`InteractWithDoor`), read by `DoorWorld`.
    fn dimension_key(&self) -> u8 {
        0
    }
    /// `Mob.getBrain().getMemory(PATH)` for `InteractWithDoor.isMobComingThroughDoor`
    /// (`InteractWithDoor`): `(previous node, next node)` of an active path that is
    /// not done. `None` when the entity has no such path (or is not a mob).
    fn door_walker_path(&self, _id: i32) -> Option<(Option<BlockPos>, BlockPos)> {
        None
    }
    fn max_y(&self) -> i32 {
        319
    }
    fn sea_level(&self) -> i32 {
        63
    }
    fn game_time(&self) -> i64 {
        0
    }

    /// `PoiManager.sectionsToVillage(section)` (`PoiManager`):
    /// the section-BFS distance to the nearest village POI section, `7` being
    /// "no village in reach" (`SectionTracker`'s level count).
    ///
    /// Read by the iron golem's `MoveBackToVillageGoal` and
    /// `GolemRandomStrollInVillageGoal`. The default `7` means "no
    /// village", so a world without a POI manager keeps both goals inert.
    fn sections_to_village(&self, _section: SectionPos) -> i32 {
        7
    }

    /// Occupied POIs within `radius` blocks of `center`, in POSITION order —
    /// `PoiManager.getInRange(p -> true, center, radius, Occupancy.IS_OCCUPIED)`
    /// (`GolemRandomStrollInVillageGoal`). The goal draws one index
    /// from it with its own RNG.
    fn pois_in_range(&self, _center: BlockPos, _radius: i32) -> Vec<BlockPos> {
        Vec::new()
    }

    /// Paper `tick-rates.sensor.<mob>.<sensor>` override (ticks; `None` = vanilla default).
    fn paper_sensor_rate(&self, _mob_type: &str, _sensor: &str) -> Option<i64> {
        None
    }

    /// Paper `misc.update-pathfinding-on-block-update` (default `true`).
    fn update_pathfinding_on_block_update(&self) -> bool {
        true
    }

    /// Paper `entities.behavior.zombies-target-turtle-eggs` (default `true`).
    fn zombies_target_turtle_eggs(&self) -> bool {
        true
    }

    /// Purpur `mobs.dolphin.disable-treasure-searching` (default `false`).
    fn dolphin_disable_treasure_searching(&self) -> bool {
        false
    }

    /// Purpur `mobs.zombie.aggressive-towards-villager-when-lagging`:
    /// returns `false` when the server is lagging and the knob disables villager targeting.
    fn zombie_aggressive_towards_villager(&self) -> bool {
        true
    }

    /// `Villager.wantsToSpawnGolem(level.getGameTime())` (`Villager`):
    /// slept recently and no `GOLEM_DETECTED_RECENTLY` memory. Read by
    /// `GolemRandomStrollInVillageGoal`.
    fn villager_wants_golem(&self, _villager: i32) -> bool {
        false
    }

    /// `Villager.getPlayerReputation(player)` (`Villager`):
    /// `getGossips().getReputation(player.getUUID(), gossip -> true)`. Read by
    /// `DefendVillageTargetGoal` (`DefendVillageTargetGoal`).
    fn player_villager_reputation(&self, _villager: i32, _player: i32) -> i32 {
        0
    }

    /// `PoiManager.getInRange(HOME, radius)` for the mob's section, shared by
    /// the raider's village walk (`RaiderMoveThroughVillageGoal.hasSuitablePoi`,
    /// `Raider`) and the villager hiding-place search
    /// (`LocateHidingPlace`, `LocateHidingPlace`). The server
    /// pre-resolves the section's HOME POIs; the behavior shuffles and filters
    /// the slice with its own RNG exactly as vanilla's `PoiManager.getRandom`
    /// does.
    fn home_pois(&self) -> &[BlockPos] {
        &[]
    }

    /// The activity the mob's schedule is in right now
    /// (`Villager.getSchedule` → `Schedule.getActivityAt`), the value
    /// `Brain.updateActivityFromSchedule(level.environmentAttributes(),
    /// getGameTime(), position())` applies from inside `SetHiddenState`
    /// (`SetHiddenState`) and `ResetRaidStatus`
    /// (`ResetRaidStatus`). `None` for mobs without a schedule.
    fn scheduled_activity(&self) -> Option<crate::brain::Activity> {
        None
    }

    /// `AbstractVillager.getTradingPlayer` (`Merchant.getTradingPlayer`): the
    /// player whose merchant menu is open on this villager. `None` for mobs
    /// that trade with nobody (the port tracks it through the open menu).
    fn trading_player(&self) -> Option<i32> {
        None
    }

    /// This villager's offers as `ShowTradesToPlayer.updateDisplayItems` reads
    /// them (`ShowTradesToPlayer`): the cost items and the stock
    /// flag, in offer order. Filled only while a player is the interaction
    /// target, so it is empty otherwise.
    fn display_offers(&self) -> &[DisplayOffer] {
        &[]
    }

    /// `Player.hasEffect(MobEffects.HERO_OF_THE_VILLAGE)`
    /// (`GiveGiftToHero.isHero`, `GiveGiftToHero`).
    fn player_has_hero_of_the_village(&self, _player: i32) -> bool {
        false
    }

    /// `ServerLevel.getRaidAt(pos)` (`ServerLevel` → `Raids.getNearbyRaid`,
    /// `Raids`): the nearest active raid within 96 blocks.
    fn nearby_raid(&self, _pos: BlockPos) -> Option<RaidView> {
        None
    }

    fn is_pathfindable(&self, pos: BlockPos, ty: PathComputationType) -> bool {
        is_pathfindable(self.block_state(pos), ty)
    }

    /// `CollisionGetter.noCollision` over an AABB (no entity-entity). The cells walked are one block wider than the box on
    /// every side (`BlockCollisions`' cursor, `BlockCollisions`): a shape that reaches into the box from the
    /// neighbouring cell (a 1.5-high fence or wall in the cell below) counts.
    fn no_collision(&self, aabb: Aabb) -> bool {
        let min_x = crate::mth::floor_f64(aabb.min_x - 1.0E-7) - 1;
        let max_x = crate::mth::floor_f64(aabb.max_x + 1.0E-7) + 1;
        let min_y = crate::mth::floor_f64(aabb.min_y - 1.0E-7) - 1;
        let max_y = crate::mth::floor_f64(aabb.max_y + 1.0E-7) + 1;
        let min_z = crate::mth::floor_f64(aabb.min_z - 1.0E-7) - 1;
        let max_z = crate::mth::floor_f64(aabb.max_z + 1.0E-7) + 1;
        for x in min_x..=max_x {
            for y in min_y..=max_y {
                for z in min_z..=max_z {
                    let pos = BlockPos::new(x, y, z);
                    // Per-column block offset (bamboo / pointed dripstone)
                    // applied via the stack-buffered visitor: no allocation.
                    let hit = self.block_state(pos).with_collision_shape_at(pos.x, pos.z, |shape| {
                        shape.iter().any(|box_| {
                            let world_box = Aabb::new(
                                box_.min_x + x as f64,
                                box_.min_y + y as f64,
                                box_.min_z + z as f64,
                                box_.max_x + x as f64,
                                box_.max_y + y as f64,
                                box_.max_z + z as f64,
                            );
                            aabb_overlap(aabb, world_box)
                        })
                    });
                    if hit {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn nearby_entities(&self, _origin: Vec3, _range: f64) -> Vec<EntityRef> {
        Vec::new()
    }
    fn nearby_players(&self, origin: Vec3, range: f64) -> Vec<EntityRef> {
        self.nearby_entities(origin, range)
            .into_iter()
            .filter(|e| e.is_player)
            .collect()
    }

    /// Visits players in level-list order without building a candidate vector.
    /// `ServerEntityGetter.getNearestPlayer` scans players, not the entity index.
    /// The radius is only a broad-phase bound; targeting conditions still decide
    /// eligibility. Live worlds override this to avoid allocation and mob scans.
    fn for_each_player(&self, origin: Vec3, range: f64, visit: &mut dyn FnMut(&EntityRef)) {
        for player in self.nearby_players(origin, range) {
            visit(&player);
        }
    }
    fn has_line_of_sight(&self, _from: Vec3, _to: Vec3) -> bool {
        true
    }

    /// `Enderman.EndermanTakeBlockGoal.tick`'s reach (`Enderman`): `level.clip(ClipContext(from, to,
    /// OUTLINE, Fluid.NONE, enderman))` reaches `target` when it misses (a miss returns the `to` cell, which is the
    /// target's centre) or hits the target block itself. Any other hit blocks the pickup.
    fn can_reach_block_outline(&self, _from: Vec3, _to: Vec3, _target: BlockPos) -> bool {
        true
    }

    /// `Enderman.isBeingStaredBy(player)` (`Enderman`) for the player `player`, against an enderman at `feet`
    /// whose gaze height is `gaze_y` (`getEyeY`): the player wears no gaze disguise and looks at it
    /// (`LivingEntity.isLookingAtMe`). The level answers from the player's view; a world without players says no.
    fn is_being_stared_by(&self, _player: i32, _feet: Vec3, _gaze_y: f64) -> bool {
        false
    }

    /// Live entity lookup by network id; `None` when the entity unloaded or
    /// died. Goals re-resolve [`PathMob::target`] through this every tick.
    fn entity_ref(&self, _id: i32) -> Option<EntityRef> {
        None
    }

    /// Whether player `id` is no longer in this level: in another dimension, or logged out.
    /// `false` for a world that does not track players (the test worlds), so a goal there keeps the
    /// snapshot it holds.
    fn player_left_level(&self, _id: i32) -> bool {
        false
    }

    /// Whether non-player entity `id` is gone from this level: unloaded with its chunk or discarded, so
    /// [`Self::entity_ref`] can no longer resolve it. Vanilla's `Entity.isAlive()` is `!isRemoved()`
    /// (`Entity`), so a removed target fails every `canAttack` (`LivingEntity.canBeSeenByAnyone`,
    /// `LivingEntity`). `false` for a world that does not track its entities (the test worlds),
    /// so a goal there keeps the snapshot it holds.
    fn mob_removed(&self, _id: i32) -> bool {
        false
    }

    /// `Player.isSwimming()` (`Entity.isSwimming`, the `DATA_SHARED_FLAGS` swimming bit):
    /// `DolphinSwimWithPlayerGoal` reads it (`Dolphin`). `false` for unknown ids.
    fn player_is_swimming(&self, _id: i32) -> bool {
        false
    }

    /// `Level.getEntitiesOfClass(cls, AABB)`: entities whose bounding box intersects `center ± (dx, dy, dz)`
    /// (`EntitySection.getEntities`, `EntitySection`).
    fn entities_in_box(&self, center: Vec3, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
        let r = (dx * dx + dy * dy + dz * dz).sqrt() + ENTITY_SEARCH_MARGIN;
        self.nearby_entities(center, r)
            .into_iter()
            .filter(|e| entity_box_meets(e, center, dx, dy, dz))
            .collect()
    }

    /// `Level.getEntitiesOfClass(AbstractBoat.class, AABB)` (`FollowPlayerRiddenEntityGoal`):
    /// boats inside `center ± (dx, dy, dz)`, the same box test as [`Self::entities_in_box`].
    /// Boats are not mobs, so the mob snapshot does not carry them.
    fn vehicles_in_box(&self, _center: Vec3, _dx: f64, _dy: f64, _dz: f64) -> Vec<EntityRef> {
        Vec::new()
    }

    /// The caravan view of a llama (`Llama`), `None` for other entities.
    fn llama_caravan(&self, _id: i32) -> Option<LlamaCaravanView> {
        None
    }

    /// `ServerLevel.findNearestMapStructure(tag, from, radius, false)` (`Dolphin`):
    /// the nearest structure of the `#namespace:tag` set from `from`, `None` when none is found.
    fn nearest_map_structure(&self, _tag: &str, _from: BlockPos, _radius: i32) -> Option<BlockPos> {
        None
    }

    /// `Entity.getControllingPassenger()` of a vehicle (boat, nautilus) when it is a player.
    fn controlling_player_of(&self, _vehicle: i32) -> Option<i32> {
        None
    }

    /// The follow view of a player: `Entity.hasMovedHorizontallyRecently` (`Entity`),
    /// `Entity.isPassenger`, `Entity.getDirection` (`Entity`).
    fn player_follow_view(&self, _id: i32) -> Option<PlayerFollowView> {
        None
    }

    /// `Level.canSeeSky(BlockPos)` — `pos.y >= getHeight(MOTION_BLOCKING, x, z)`.
    /// Synthetic worlds that do not model a heightmap return `true`.
    fn can_see_sky(&self, _pos: BlockPos) -> bool {
        true
    }

    /// `ChunkAccess.getHeight(Heightmap.Types.MOTION_BLOCKING, x, z)`
    /// (`ChunkAccess`: `firstAvailable(x & 15, z & 15) - 1`).
    /// Synthetic worlds without a heightmap report the bottom of the
    /// world, which fails the `> getMinY()` guard callers use.
    fn motion_blocking_height(&self, _x: i32, _z: i32) -> i32 {
        self.min_y()
    }

    /// `PathfinderMob.getWalkTargetValue(BlockPos, LevelReader)` —
    /// `PathfinderMob`. Monsters override with
    /// `-level.getPathfindingCostFromLightLevels(pos)` (`Monster`).
    fn walk_target_value(&self, _pos: BlockPos) -> f32 {
        0.0
    }

    /// `Level.getDifficulty()`.
    fn difficulty(&self) -> Difficulty {
        Difficulty::Normal
    }

    /// `GameRules.MOB_GRIEFING`.
    fn mob_griefing(&self) -> bool {
        true
    }

    /// `GameRules.UNIVERSAL_ANGER` (default false) — `HurtByTargetGoal`.
    fn universal_anger(&self) -> bool {
        false
    }

    /// `Level.isOutsideBuildHeight(int)`.
    fn is_outside_build_height(&self, y: i32) -> bool {
        y < self.min_y() || y >= self.max_y()
    }

    /// `BlockState.isSolid()` — `BlockBehaviour.BlockStateBase.isSolid`.
    fn is_solid(&self, pos: BlockPos) -> bool {
        self.block_state(pos).physics().solid
    }

    /// `LevelReader.getFluidState(pos).is(FluidTags.WATER)`.
    fn is_water(&self, pos: BlockPos) -> bool {
        is_water_state(self.block_state(pos))
    }

    /// `BlockState.isAir()`.
    fn is_air(&self, pos: BlockPos) -> bool {
        self.block_state(pos).is_air()
    }

    /// The hive block entity at `pos` (`level.getBlockEntity(pos)` as a `BeehiveBlockEntity`):
    /// `None` when there is none. `full` is `isFull()` (`BeehiveBlockEntity`, three
    /// occupants) and `near_fire` is `isFireNearby()` (`BeehiveBlockEntity`).
    fn hive_view(&self, _pos: BlockPos) -> Option<HiveView> {
        None
    }

    /// `EnvironmentAttributes.BEES_STAY_IN_HIVE` at `pos` (`Bee`).
    fn bees_stay_in_hive(&self, _pos: BlockPos) -> bool {
        false
    }

    /// `Level.isRaining()` (`BeePollinateGoal.canBeeUse`, `Bee`).
    fn is_raining(&self) -> bool {
        false
    }

    /// The owner of a tamed mob, by its UUID as an integer (`TamableAnimal.getOwner`): the owner's
    /// sleep and place. `None` when the owner is not in this level or not online.
    fn owner_view(&self, _owner: u128) -> Option<OwnerView> {
        None
    }

    /// The entity id of the player with this UUID in this level (`TamableAnimal.getOwner`, `isOwnedBy`):
    /// the owner's identity for the `canAttack` check. `None` when the owner is not in this level.
    fn owner_eid(&self, _owner: u128) -> Option<i32> {
        None
    }

    /// `Wolf.wantsToAttack`'s `playerOwner.canHarmPlayer(playerTarget)` (`Wolf`) for a tamed mob's owner and a
    /// candidate target. The default answers yes: an owner that is not a player of this level forbids nothing.
    fn owner_can_harm(&self, _owner: u128, _target: &EntityRef) -> bool {
        true
    }

    /// `ChestBlockEntity.getOpenCount(level, pos) >= 1`: some player has this chest open. The port
    /// tracks one open flag per player, so "open" and "count at least one" agree.
    fn chest_open(&self, _pos: BlockPos) -> bool {
        false
    }

    /// `EnvironmentAttributes.CAT_WAKING_UP_GIFT_CHANCE` at `pos` (`Cat`).
    fn cat_waking_up_gift_chance(&self, _pos: BlockPos) -> f32 {
        0.0
    }

    /// `PathNavigation.isStableDestination(BlockPos)` — `PathNavigation`:
    /// the block below `pos` is solid render.
    ///
    /// `FlyingPathNavigation.isStableDestination`
    /// (`FlyingPathNavigation`) OVERRIDES this with
    /// `level.getBlockState(pos).entityCanStandOn(level, pos, mob)` — the block
    /// AT `pos` must have a full collision face upward, not the block below it.
    /// For a flying mob that is the difference between "a perch exists here" and
    /// "there is ground somewhere below": the base rule rejects every mid-air
    /// cell, so `LandRandomPos`/`HoverRandomPos` throw away all the candidates a
    /// flying mob actually wants, and `ParrotWanderGoal` ends up with no
    /// destination.
    ///
    /// The navigation kind travels on the mob (`PathMob::nav_kind`, mirrored
    /// from `mob.ai.navigation` by the server) so this trait — which the
    /// `util` helpers call with only a `&PathMob` — can answer the way vanilla's
    /// virtual `mob.getNavigation().isStableDestination` does.
    fn is_stable_destination(&self, mob: &PathMob, pos: BlockPos) -> bool {
        match mob.nav_kind {
            crate::navigation::NavKind::Flying => {
                // `BlockBehaviour.entityCanStandOn` = `isFaceFull(collisionShape, UP)`.
                return self.block_state(pos).physics().solid;
            }
            // `WaterBoundPathNavigation.isStableDestination`: anything but a solid-render block.
            crate::navigation::NavKind::WaterBound => return !self.block_state(pos).physics().solid_render,
            // `AmphibiousPathNavigation.isStableDestination`: anything but air below.
            crate::navigation::NavKind::Amphibious => {
                return !self.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z)).is_air();
            }
            _ => {}
        }
        if mob.can_stand_on_fluid && is_lava_fluid(self.block_state(pos).physics().fluid_type) {
            return true;
        }
        self.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z))
            .physics()
            .solid_render
    }

    /// `WalkNodeEvaluator.getFloorLevel(BlockGetter, BlockPos)` —
    /// `WalkNodeEvaluator`.
    fn get_floor_level(&self, pos: BlockPos) -> f64 {
        let target = BlockPos::new(pos.x, pos.y - 1, pos.z);
        self.block_state(target).with_collision_shape_at(target.x, target.z, |shape| {
            let max_y = shape.iter().map(|a| a.max_y).fold(0.0_f64, f64::max);
            if shape.is_empty() {
                target.y as f64
            } else {
                target.y as f64 + max_y
            }
        })
    }

    fn random(&mut self) -> &mut dyn RandomSource;
}

/// `FluidState.is(FluidTags.WATER)` for a block state (flowing or source).
#[inline]
pub fn is_water_state(state: BlockState) -> bool {
    let p = state.physics();
    p.waterlogged || is_water_fluid(p.fluid_type)
}

/// `BlockState.is(Blocks.WATER)` — the water *block* (not a waterlogged block).
#[inline]
pub fn is_water_block(state: BlockState) -> bool {
    let p = state.physics();
    !p.waterlogged && is_water_fluid(p.fluid_type)
}

#[inline]
fn aabb_overlap(a: Aabb, b: Aabb) -> bool {
    a.min_x < b.max_x
        && a.max_x > b.min_x
        && a.min_y < b.max_y
        && a.max_y > b.min_y
        && a.min_z < b.max_z
        && a.max_z > b.min_z
}

/// `state.isPathfindable(type)` — `BlockBehaviour` plus every block override that
/// changes the answer. The per-state values come from the extractor (`isPathfindable` on the real
/// block state), not from a hand-written class list: a chest, a fence, a closed door, a stair and
/// the other `false` overrides all report non-pathfindable, which is what makes the pathfinder
/// treat them as BLOCKED (and therefore jump on them) instead of walking through them.
///
/// The vanilla default is `!isCollisionShapeFullBlock` for LAND/AIR and the fluid test for WATER;
/// the data already folds both the default and the overrides per state.
pub fn is_pathfindable(state: BlockState, ty: PathComputationType) -> bool {
    let p = state.physics();
    match ty {
        PathComputationType::Land => p.pathfindable_land,
        // AIR is not queried by this port's pathfinders (only LAND and WATER are); it keeps the
        // vanilla default so a future caller gets the documented answer.
        PathComputationType::Air => !p.is_collision_shape_full_block,
        PathComputationType::Water => p.pathfindable_water,
    }
}

#[inline]
pub fn is_water_fluid(fluid_type: u16) -> bool {
    fluid_type == 1
}

#[inline]
pub fn is_lava_fluid(fluid_type: u16) -> bool {
    fluid_type == 2
}

/// Collision shape max Y (local to the block), 0 if empty.
/// Used by `WalkNodeEvaluator.getFloorLevel` — `WalkNodeEvaluator`.
pub fn collision_max_y(state: BlockState) -> f64 {
    state
        .collision_shape()
        .iter()
        .map(|a| a.max_y)
        .fold(f64::NEG_INFINITY, f64::max)
        .max(0.0)
}

/// In-test `MobWorld`: sparse block map, everything else air.
pub struct GridWorld {
    pub blocks: rustc_hash::FxHashMap<(i32, i32, i32), BlockState>,
    pub entities: Vec<EntityRef>,
    pub rng: crate::random::SimpleRng,
    pub min_y: i32,
    pub max_y: i32,
    pub sea_level: i32,
    pub game_time: i64,
    /// Per-position `MobWorld::walk_target_value` overrides (`0.0` elsewhere).
    pub walk_values: rustc_hash::FxHashMap<(i32, i32, i32), f32>,
    pub difficulty: Difficulty,
    pub mob_griefing: bool,
    /// `MobWorld::trading_player` for tests (the merchant menu's trader).
    pub trading_player: Option<i32>,
    /// `PoiManager.sectionsToVillage` for tests: a section missing here reports 7 (no village in reach).
    pub village_sections: rustc_hash::FxHashMap<(i32, i32, i32), i32>,
    /// Test-only sight model: when set, every stored block is an opaque full cube and `has_line_of_sight` tests the
    /// segment against them (the clip of `LivingEntity.hasLineOfSight`, for the targeting harness). Off, sight is open.
    pub blocks_block_sight: bool,
    /// Players that stare at the test enderman (`MobWorld::is_being_stared_by`); the stare itself is the server's.
    pub stared_players: Vec<i32>,
    /// Ids `MobWorld::mob_removed` reports gone (an unloaded or discarded mob), for tests.
    pub removed_entities: Vec<i32>,
}

impl GridWorld {
    pub fn new() -> Self {
        Self {
            blocks: rustc_hash::FxHashMap::default(),
            entities: Vec::new(),
            stared_players: Vec::new(),
            removed_entities: Vec::new(),
            rng: crate::random::SimpleRng::new(1),
            min_y: -64,
            max_y: 319,
            sea_level: 63,
            game_time: 0,
            walk_values: rustc_hash::FxHashMap::default(),
            difficulty: Difficulty::Normal,
            mob_griefing: true,
            trading_player: None,
            village_sections: rustc_hash::FxHashMap::default(),
            blocks_block_sight: false,
        }
    }

    /// Set `PathfinderMob.getWalkTargetValue` for one block column position.
    pub fn set_walk_value(&mut self, x: i32, y: i32, z: i32, value: f32) {
        self.walk_values.insert((x, y, z), value);
    }

    pub fn set(&mut self, x: i32, y: i32, z: i32, name: &str) {
        let st = mc_data::block::state_from_name_and_props(name, &[])
            .unwrap_or_else(|| panic!("unknown block {name}"));
        self.blocks.insert((x, y, z), st);
    }

    pub fn set_props(&mut self, x: i32, y: i32, z: i32, name: &str, props: &[(&str, &str)]) {
        let st = mc_data::block::state_from_name_and_props(name, props)
            .unwrap_or_else(|| panic!("unknown block/prop {name} {props:?}"));
        self.blocks.insert((x, y, z), st);
    }

    /// Fill y=`floor_y` with stone over `[x0..=x1] × [z0..=z1]`.
    pub fn stone_floor(&mut self, x0: i32, z0: i32, x1: i32, z1: i32, floor_y: i32) {
        for x in x0..=x1 {
            for z in z0..=z1 {
                self.set(x, floor_y, z, "minecraft:stone");
            }
        }
    }
}

impl Default for GridWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockGetter for GridWorld {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.blocks
            .get(&(pos.x, pos.y, pos.z))
            .copied()
            .unwrap_or(BlockState::AIR)
    }
}

/// Whether the segment `from`→`to` meets the unit cube of the block at `(x, y, z)`: the slab test on each axis, for
/// [`GridWorld::blocks_block_sight`].
fn segment_meets_cube(from: Vec3, to: Vec3, x: i32, y: i32, z: i32) -> bool {
    let d = [to.x - from.x, to.y - from.y, to.z - from.z];
    let o = [from.x, from.y, from.z];
    let lo = [f64::from(x), f64::from(y), f64::from(z)];
    let (mut enter, mut exit) = (0.0f64, 1.0f64);
    for axis in 0..3 {
        if d[axis] == 0.0 {
            if o[axis] < lo[axis] || o[axis] > lo[axis] + 1.0 {
                return false;
            }
            continue;
        }
        let (a, b) = ((lo[axis] - o[axis]) / d[axis], (lo[axis] + 1.0 - o[axis]) / d[axis]);
        enter = enter.max(a.min(b));
        exit = exit.min(a.max(b));
        if enter > exit {
            return false;
        }
    }
    true
}

impl MobWorld for GridWorld {
    fn sections_to_village(&self, section: SectionPos) -> i32 {
        self.village_sections.get(&(section.x, section.y, section.z)).copied().unwrap_or(7)
    }
    fn has_line_of_sight(&self, from: Vec3, to: Vec3) -> bool {
        !self.blocks_block_sight || !self.blocks.keys().any(|&(x, y, z)| segment_meets_cube(from, to, x, y, z))
    }
    fn is_being_stared_by(&self, player: i32, _feet: Vec3, _gaze_y: f64) -> bool {
        self.stared_players.contains(&player)
    }
    fn min_y(&self) -> i32 {
        self.min_y
    }
    fn max_y(&self) -> i32 {
        self.max_y
    }
    fn sea_level(&self) -> i32 {
        self.sea_level
    }
    fn game_time(&self) -> i64 {
        self.game_time
    }
    fn nearby_entities(&self, origin: Vec3, range: f64) -> Vec<EntityRef> {
        let r2 = range * range;
        self.entities
            .iter()
            .filter(|e| e.distance_to_sqr(origin) <= r2)
            .cloned()
            .collect()
    }
    fn for_each_player(&self, origin: Vec3, range: f64, visit: &mut dyn FnMut(&EntityRef)) {
        let r2 = range * range;
        for player in &self.entities {
            if player.is_player && player.distance_to_sqr(origin) <= r2 {
                visit(player);
            }
        }
    }
    fn entity_ref(&self, id: i32) -> Option<EntityRef> {
        self.entities.iter().find(|e| e.id == id).cloned()
    }
    fn mob_removed(&self, id: i32) -> bool {
        self.removed_entities.contains(&id)
    }
    fn trading_player(&self) -> Option<i32> {
        self.trading_player
    }
    /// `Heightmap.Types.MOTION_BLOCKING` scan: the first air y above the
    /// topmost motion-blocking / fluid block in the column.
    fn can_see_sky(&self, pos: BlockPos) -> bool {
        let mut height = self.min_y;
        for (&(x, y, z), state) in &self.blocks {
            if x != pos.x || z != pos.z || y > self.max_y {
                continue;
            }
            let p = state.physics();
            if (p.blocks_motion || p.has_fluid) && y + 1 > height {
                height = y + 1;
            }
        }
        pos.y >= height
    }
    fn walk_target_value(&self, pos: BlockPos) -> f32 {
        self.walk_values
            .get(&(pos.x, pos.y, pos.z))
            .copied()
            .unwrap_or(0.0)
    }
    fn difficulty(&self) -> Difficulty {
        self.difficulty
    }
    fn mob_griefing(&self) -> bool {
        self.mob_griefing
    }
    fn random(&mut self) -> &mut dyn RandomSource {
        &mut self.rng
    }
}
