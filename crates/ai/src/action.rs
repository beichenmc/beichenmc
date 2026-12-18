//! Deferred AI actions.
//!
//! Vanilla goals call back into the mob (`mob.doHurtTarget(level, target)`,
//! `mob.setTarget(..)`, `mob.performRangedAttack(..)`, `level.removeBlock(..)`).
//! [`crate::world::MobWorld`] is shared (`&self`) and mobs have no `&mut Server`
//! from inside `mc-ai`, so goals record the intent here and the server drains
//! the queue right after [`crate::MobAi::server_ai_step`] in the same tick.
//!
//! Each variant cites the vanilla call site it replaces.

use mc_data::math::{BlockPos, Vec3};

/// `InteractionHand`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hand {
    MainHand,
    OffHand,
}

/// A `Copy` stand-in for the `ItemStack` a goal wants to put in a slot.
///
/// Goals cannot hold an `mc_protocol::item::ItemStack` (it is not `Copy` and
/// carries a component patch), so the deferred [`AiAction::SetMainHand`] names
/// the stack by item and, for a potion, by the `minecraft:potion` registry
/// entry the server must attach as `potion_contents`
/// (`PotionContents.createItemStack(Items.POTION, Potions.INVISIBILITY)` —
/// `WanderingTrader`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HeldItem {
    /// `ItemStack.EMPTY`.
    Empty,
    /// A plain stack of one item.
    Item(mc_data::item::Item),
    /// `minecraft:potion` with `potion_contents = <potion>`.
    Potion(&'static str),
}

impl HeldItem {
    /// The `Item` the slot shows (the potion item for [`HeldItem::Potion`]).
    pub fn item(self) -> mc_data::item::Item {
        match self {
            HeldItem::Empty => mc_data::item::Item::AIR,
            HeldItem::Item(item) => item,
            HeldItem::Potion(_) => mc_data::item::Item::from_name("minecraft:potion")
                .unwrap_or(mc_data::item::Item::AIR),
        }
    }
}

/// The `alertOther` override filter of a `HurtByTargetGoal` subclass. `alertOther` is
/// virtual (`HurtByTargetGoal`), so each subclass decides which candidates
/// the scan may tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertRecipients {
    /// Plain `HurtByTargetGoal.alertOther`: every candidate.
    Any,
    /// `PolarBearHurtByTargetGoal.alertOther` (`PolarBear`): adult bears only.
    Adults,
    /// `PandaHurtByTargetGoal.alertOther` (`Panda`): aggressive pandas only.
    Aggressive,
    /// `Bee.BeeHurtByOtherGoal.alertOther` (`Bee`): the alerter must have line
    /// of sight to the attacker (`this.mob.hasLineOfSight(hurtByMob)`).
    AlerterSeesAttacker,
}

/// One deferred `Mob`/`Level` call emitted by a goal tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AiAction {
    /// `Mob.doHurtTarget` — `Mob`; emitted by
    /// `MeleeAttackGoal.checkAndPerformAttack` — `MeleeAttackGoal`.
    MeleeAttack { target: i32 },
    /// `RangedAttackMob.performRangedAttack(target, BowItem.getPowerForTime(pullTime))`
    /// — `RangedBowAttackGoal`.
    ShootArrow { target: i32, power: f32 },
    /// `RangedCrossbowAttackGoal` / `CrossbowAttack` charge completion:
    /// populate `minecraft:charged_projectiles` on the held crossbow and
    /// broadcast the updated equipment so watching clients switch to the
    /// loaded-crossbow pose.
    LoadCrossbow,
    /// `RangedCrossbowAttackGoal` charge release — `RangedCrossbowAttackGoal`.
    ShootCrossbow { target: i32 },
    /// `RangedAttackMob` trident throw (`ThrowTrident`). Power is derived by the
    /// server from the mob's charge (vanilla `AbstractArrow` launch velocity).
    ThrowTrident { target: i32 },
    /// `OfferFlowerGoal.stop`'s copper-golem gift
    /// (`OfferFlowerGoal`): `mob.setItemSlot(
    /// CopperGolem.EQUIPMENT_SLOT_ANTENNA, Items.POPPY.getDefaultInstance())`
    /// then `setGuaranteedDrop(ANTENNA)`, for a target that accepts the gift
    /// and has an empty antenna slot.
    GiveGolemAntenna { target: i32 },
    /// `IronGolem.offerFlower(boolean)` (`IronGolem`):
    /// `offerFlowerTick = 400` (broadcast byte 11) or `0` (byte 34). Emitted by
    /// `OfferFlowerGoal.start`/`stop` (`OfferFlowerGoal`).
    IronGolemOfferFlower(bool),
    /// `Mob.setTarget` — `Mob`; emitted by `TargetGoal` /
    /// `HurtByTargetGoal` / `NearestAttackableTargetGoal`.
    SetTarget(Option<i32>),
    /// `Llama.joinCaravan(head)` (`Llama`): the acting llama follows `head`, so
    /// `head`'s caravan tail becomes the acting llama. The acting side's head is set by the goal.
    LlamaJoinCaravan { head: i32 },
    /// `Llama.leaveCaravan()` (`Llama`): `head`'s caravan tail is cleared; the
    /// acting side's head is cleared by the goal.
    LlamaLeaveCaravan { head: i32 },
    /// `Dolphin.setGotFish(gotFish)` (`Dolphin`): the variant's `GotFish` state.
    DolphinSetGotFish(bool),
    /// `Panda.sneeze(value)` (`Panda`) from `PandaSneezeGoal.start` (`Panda`): sets
    /// the `SNEEZE` flag; clearing it resets the sneeze counter.
    PandaSneeze(bool),
    /// `Entity.moveRelative(speed, input)` (`Entity`) followed by
    /// `Entity.move(MoverType.SELF, getDeltaMovement())` (`Entity`): the input
    /// vector, rotated by the entity's yaw, joins its velocity and the entity moves through
    /// collision with it. The server applies it through the living move step.
    MoveRelativeSelf { speed: f32, input: Vec3 },
    /// `HurtByTargetGoal.alertOthers` — `HurtByTargetGoal`: tell every
    /// mob of the alerter's class family inside
    /// `AABB.unitCubeFromLowerCorner(pos).inflate(h, v, h)` (`radius.0` = horizontal,
    /// `radius.1` = vertical, vanilla `(followRange, 10)`) with no current target and
    /// no alliance with `target` to attack `target`. `ignore` is `toIgnoreAlert`
    /// (`HurtByTargetGoal`): one exact class, as a type id, the scan skips.
    /// `recipients` is the subclass `alertOther` override filter.
    AlertOthers {
        target: i32,
        radius: (f64, f64),
        ignore: Option<u16>,
        recipients: AlertRecipients,
    },
    /// `Mob.setAggressive` — `Mob.DATA_MOB_FLAGS_ID` bit 4 (`Mob`).
    SetAggressive(bool),
    /// `LivingEntity.completeUsingItem` (`LivingEntity`) for a
    /// mob: `useItem.finishUsingItem(level, this)` — the `Consumable.onConsume`
    /// effects (the invisibility potion's INVISIBILITY, the milk bucket's
    /// `clear_all_effects`), `stack.consume(1, user)`, the `use_remainder`
    /// swap (`UseRemainder.convertIntoRemainder`, the potion's empty bottle)
    /// and `stopUsingItem`. Queued by the server's use-item countdown when the
    /// stack reaches its `use_duration`. The hand is the one of the last
    /// `StartUsingItem`, so the stop tail keeps its off-hand bit.
    FinishUsingItem(Hand),
    /// `BoneMealItem.growCrop` (`UseBonemeal`) for a villager's
    /// crop: the block write and growth roll need the server's level, so the
    /// farmer's WORK behaviour defers it here (`UseBonemeal.tick`).
    GrowCropWithBonemeal { pos: BlockPos },
    /// `TradeWithVillager.tick`'s item transfer (`TradeWithVillager`):
    /// the food/seed/goods hand-out needs both inventories, so the server
    /// applies `hasExcessFood`/`wantsMoreFood`/`throwHalfStack` live.
    VillagerTradeItems { target: i32 },
    /// `level.destroyBlock(aboveFarmlandPos, true, body)` — the reap half of
    /// `HarvestFarmland.tick` (`HarvestFarmland`): a max-age crop
    /// breaks with its normal drops and the mob as the breaker.
    HarvestCrop { pos: BlockPos },
    /// `blockItem.getBlock().defaultBlockState()` + `setBlockAndUpdate` +
    /// `gameEvent(BLOCK_PLACE)` + the `CROP_PLANTED` sound + `itemStack.shrink(1)`
    /// — the replant half of `HarvestFarmland.tick`
    /// (`HarvestFarmland`).
    ReplantCrop { pos: BlockPos },
    /// `WanderingTrader.setWanderTarget(null)` from
    /// `WanderToPositionGoal.stop` (`WanderingTrader`): the goal
    /// clears the body mirror itself and the server drops the variant field.
    SetWanderTarget(Option<BlockPos>),
    /// `TradeWithPlayerGoal.stop` (`TradeWithPlayerGoal`):
    /// `this.mob.setTradingPlayer(null)`. The port tracks the trading player
    /// through the open merchant menu, so the server closes that player's
    /// menu (which is what `MerchantMenu.stillValid` does on the next tick in
    /// vanilla, `AbstractVillager`).
    ClearTradingPlayer,
    /// `LivingEntity.startUsingItem(hand)` — `RangedBowAttackGoal`.
    StartUsingItem(Hand),
    /// `LivingEntity.stopUsingItem` — `RangedBowAttackGoal`. The hand is
    /// the one of the last `StartUsingItem`: vanilla clears only the using bit
    /// (`LivingEntity`), so the off-hand bit it leaves behind must
    /// survive the server-side metadata write.
    StopUsingItem(Hand),
    /// `ShoulderRidingEntity.setEntityOnShoulder(owner)`
    /// (`LandOnOwnersShoulderGoal`): the parrot hands its NBT to the
    /// owner's free shoulder and is removed from the world.
    LandOnOwnerShoulder,
    /// `Mob.setItemSlot(EquipmentSlot.MAINHAND, stack)` —
    /// `UseItemGoal.start`/`stop` (`UseItemGoal`): the goal puts
    /// the potion / milk bucket in the main hand and empties it again.
    /// `UseItemGoal.stop`'s clear is [`HeldItem::Empty`].
    SetMainHand(HeldItem),
    /// `Dolphin.ItemGoal.drop` (`Dolphin`) and `dropItem`'s slot
    /// clear (`Dolphin`): the main-hand stack leaves the mob as an
    /// item entity thrown from the mouth, 40 ticks before it can be picked up.
    /// The goal only knows the item type, so the server takes the real stack
    /// from the hand.
    DropMainHandItem { pos: Vec3, vel: Vec3 },
    /// `Level.removeBlock(pos, false)` — `BreakDoorGoal`,
    /// `RemoveBlockGoal`.
    BreakBlock(BlockPos),
    /// `DoorBlock.setOpen(..)` — `DoorInteractGoal.setOpen`
    /// (`DoorInteractGoal`), used by `OpenDoorGoal.start`/`stop`.
    /// Added on top of the assigned action set: `OpenDoorGoal` cannot function
    /// without a door-toggling write.
    SetDoorOpen { pos: BlockPos, open: bool },
    /// `Mob.swingForAttack(hand)` — `MeleeAttackGoal`.
    Swing,
    /// `Creeper.setSwellDir(int)` — `SwellGoal` (the synched
    /// `DATA_SWELL_DIR` write; `Creeper`).
    SetSwellDir(i32),
    /// `Witch.performRangedAttack` — the thrown-potion half of
    /// `Witch.RangedAttackStrategy` (`Witch`); the server picks the
    /// potion from the target's state (`Witch`'s `PotionDispenser`).
    ThrowPotion { target: i32 },
    /// `Enderman.takeBlock`-style write from `EndermanTakeBlockGoal` /
    /// `EndermanLeaveBlockGoal`: the goal picks the position, the server
    /// resolves the carried block state (`Enderman`).
    EndermanPickUp(BlockPos),
    /// `EndermanLeaveBlockGoal` — place the carried block at `pos`
    /// (`Enderman`).
    EndermanPlace(BlockPos),
    /// `Enderman.setBeingStaredAt` (`Enderman`) from `EndermanLookForPlayerGoal.start`: the
    /// enderman's `DATA_STARED_AT` goes true.
    EndermanSetBeingStaredAt,
    /// `Silverfish.SilverfishMergeWithStoneGoal` — convert the block at
    /// `pos` into its infested variant and discard the silverfish
    /// (`Silverfish`).
    MergeWithStone(BlockPos),
    /// `Silverfish.SilverfishWakeUpFriendsGoal` — destroy the infested block
    /// next to `pos` (`InfestedBlock.destroy` + `spawnAfterBreak`,
    /// `Silverfish`).
    DestroyInfested(BlockPos),
    /// `Phantom` swoop bite — `Phantom.PhantomSweepAttackGoal` →
    /// `Mob.doHurtTarget` (`Phantom`).
    PhantomAttack { target: i32 },
    /// `Entity.playSound(name, volume, pitch)` from a goal tick (the phantom's
    /// `PHANTOM_SWOOP` cue, `Phantom`).
    MobSound { name: &'static str, volume: f32, pitch: f32 },
    /// `ServerLevel.levelEvent(event, pos, data)` from a goal tick (the
    /// phantom's `1039` bite cue, `Phantom`).
    LevelEvent { event: i32, pos: BlockPos, data: i32 },
    /// `Animal.spawnChildFromBreeding(level, partner)` — emitted by
    /// `BreedGoal.breed` (`BreedGoal`).
    Breed { partner: i32 },
    /// `EatBlockGoal`'s success path — `EatBlockGoal`. Two shapes:
    /// `grass_to_dirt` = `level.destroyBlock(pos.below())`-style conversion of
    /// the grass block under the mob to dirt (`level.levelEvent(2001, …)` +
    /// `setBlock(Blocks.DIRT)`), `grass_to_dirt: false` = `destroyBlock(pos)`
    /// of an `#edible_for_sheep` plant. Both then run `Mob.ate()`
    /// (`Sheep.eatBlock` regrows the wool — `Sheep`).
    EatBlock { pos: BlockPos, grass_to_dirt: bool },
    /// `Level.broadcastEntityEvent(mob, id)` — entity status byte. Emitted by
    /// `EatBlockGoal.start` (10, `EatBlockGoal`), `Squid.aiStep`
    /// (19), `Rabbit.jumpFromGround` (1), `DolphinSwimToTreasureGoal` (38);
    /// the server forwards it to tracking players.
    EntityEvent(u8),
    /// `Chicken.aiStep`'s `spawnAtLocation(Items.EGG)` —
    /// `Chicken` (the egg-lay roll lives in
    /// `Chicken.customServerAiStep`).
    LayEgg,
    /// `Blaze.setCharged` — `DATA_FLAGS_ID` bit 0 (`Blaze`),
    /// toggled by `BlazeAttackGoal` around a volley.
    BlazeCharged(bool),
    /// `BlazeAttackGoal`'s volley shot (`Blaze`):
    /// `new SmallFireball(level, blaze, direction.normalize())` placed at
    /// `blaze.getY(0.5) + 0.5`. `dir` is the un-normalized aim vector.
    ShootSmallFireball { dir: mc_data::math::Vec3 },
    /// `Ghast.setCharging` — `DATA_IS_CHARGING` (`Ghast`):
    /// pushed every `GhastShootFireballGoal.tick` with `chargeTime > 10`.
    GhastCharging(bool),
    /// `GhastShootFireballGoal`'s shot (`Ghast`):
    /// `new LargeFireball(level, ghast, direction.normalize(),
    /// ghast.getExplosionPower())` placed at `ghast.x + view.x * 4.0`,
    /// `ghast.getY(0.5) + 0.5`, `ghast.z + view.z * 4.0` (`dir` is the
    /// un-normalized aim vector, `view` the `getViewVector(1.0F)`
    /// result).
    ShootLargeFireball {
        dir: mc_data::math::Vec3,
        view: mc_data::math::Vec3,
    },
    /// `Piglin.setDancing` — `DATA_IS_DANCING` (metadata 19,
    /// `Piglin`); driven by `PiglinAi.updateActivity` reading
    /// the `DANCING` memory.
    SetDancing(bool),
    /// `Bee.setHivePos` (`Bee`): the nest the bee heads for, or `None` to drop it.
    SetBeeHivePos(Option<mc_data::math::BlockPos>),
    /// `BeehiveBlockEntity.addOccupant(bee)` (`BeehiveBlockEntity`): the bee enters the
    /// hive at `hive` and is removed from the level.
    BeeEnterHive { hive: mc_data::math::BlockPos },
    /// `BeeLocateHiveGoal.start` (`Bee`): the cooldown is set, then the nearest bee
    /// home with room within 20 blocks becomes `hive_pos` (the host searches the POI index).
    BeeLocateHive,
    /// `Bee.dropHive` (`Bee`), with `GoToHiveGoal.dropAndBlacklistHive` when `blacklist`: the
    /// hive is forgotten, the locate cooldown restarts at 200, and the hive joins the blacklist.
    BeeDropHive { blacklist: bool },
    /// `Bee.savedFlowerPos` (`Bee.setSavedFlowerPos`, `Bee`): the flower the bee is
    /// going to pollinate. `None` is `Bee.dropFlower` (`Bee`), which also rolls the
    /// flower-search cooldown (`BeeFlowerCooldown` follows it when the goal sets one).
    BeeSetFlower(Option<mc_data::math::BlockPos>),
    /// `Bee.remainingCooldownBeforeLocatingNewFlower = value` (`BeePollinateGoal`, `Bee`).
    BeeFlowerCooldown(i32),
    /// `Bee.setHasNectar` (`Bee`): the nectar flag; a set flag resets the tiredness count.
    BeeSetHasNectar(bool),
    /// `Bee.resetTicksWithoutNectarSinceExitingHive` (`Bee`).
    BeeResetTicksWithoutNectar,
    /// `Bee.incrementNumCropsGrownSincePollination` (`Bee`), after a crop grew.
    BeeCropGrown,
    /// A block write from a bee's goal (`Level.setBlockAndUpdate`, `BeeGrowCropGoal.tick`,
    /// `Bee`).
    SetBlockState { pos: mc_data::math::BlockPos, state: mc_data::block::BlockState },
    /// `Cat.setLying` (`IS_LYING`, metadata 21, `Cat`): the cat lies on its bed.
    SetCatLying(bool),
    /// `Cat.setRelaxStateOne` (`RELAX_STATE_ONE`, metadata 22, `Cat`): the cat is relaxed near
    /// its sleeping owner.
    SetCatRelaxed(bool),
    /// `TamableAnimal.setInSittingPose` (the `DATA_FLAGS_ID` bit `0x04`, metadata 18): the cat sits on
    /// a block.
    SetCatSittingPose(bool),
    /// `Mob.setTarget(null)`: the mob drops its current target. `Wolf.WolfAvoidEntityGoal` does this
    /// on `start` and every `tick` (`Wolf`), so a fleeing wolf abandons its fight.
    ClearTarget,
    /// `TamableAnimal.setInSittingPose` for any tamed pet (`TamableAnimal`): the
    /// `DATA_FLAGS_ID` bit `0x01`, metadata 18. The same bit `SetCatSittingPose` writes.
    SetPetSittingPose(bool),
    /// `Wolf.setIsInterested` (`Wolf`, `DATA_INTERESTED_ID`, metadata 18): the beg goal's head
    /// tilt. Only the wolf carries the flag.
    SetPetInterested(bool),
    /// `TamableAnimal.tryToTeleportToOwner` (`TamableAnimal`): the host picks a spot
    /// within ±3/±1 of the owner's block and places the pet there.
    PetTeleportToOwner,
    /// `Cat.stop` (`Cat`): the owner slept at least 100 ticks, so the cat may give a
    /// morning gift. The host rolls `chance` on the level's random (`Cat`), then the cat's
    /// own random teleports it (`Cat.giveMorningGift`) and drops one `gameplay/cat_morning_gift` roll.
    CatMorningGift { chance: f32 },
    /// `Piglin.setChargingCrossbow` — `DATA_IS_CHARGING_CROSSBOW`
    /// (metadata 18, `Piglin`).
    SetChargingCrossbow(bool),
    /// `PiglinAi.stopHoldingOffHandItem` (`PiglinAi`): clear the
    /// off-hand, then (adults) barter the gold ingot via
    /// `minecraft:gameplay/piglin_bartering` and throw the response toward the
    /// nearest visible player, or equip / inventory / throw the item.
    PiglinStopHoldingOffHand { bartering: bool },
    /// `AbstractPiglin.finishConversion` / `Hoglin.finishConversion`
    /// (`AbstractPiglin`, `Hoglin`):
    /// `EntityType.convertTo` — replace the mob's type in place, keep the
    /// equipment when asked (`ConversionParams.single(this, keepEquipment,
    /// preserveCanPickUpLoot)`: the piglin passes `(true, true)`
    /// `AbstractPiglin`, the hoglin `(true, false)` `Hoglin`)
    /// and add `MobEffects.NAUSEA` for the given ticks.
    ConvertTo {
        name: &'static str,
        keep_equipment: bool,
        preserve_can_pick_up_loot: bool,
        nausea_ticks: i32,
    },
    /// `Evoker.EvokerAttackSpellGoal.createSpellEntity` (`Evoker`):
    /// one `EvokerFangs` at the resolved ground position, with the given yaw
    /// (radians → degrees) and warmup-delay ticks.
    SummonFangs { x: f64, y: f64, z: f64, angle: f32, delay: i32 },
    /// `Evoker.EvokerSummonSpellGoal.performSpellCasting`
    /// (`Evoker`): one `Vex` at `pos`, owned by the evoker with
    /// a rolled limited life.
    SummonVex { x: f64, y: f64, z: f64 },
    /// `Vex.setIsCharging` (`Vex`) — `DATA_FLAGS_ID` bit 0.
    SetVexCharging(bool),
    /// `LivingEntity.addEffect` from a goal tick: the illusioner's mirror
    /// (INVISIBILITY 1200t, `Illusioner`) and blindness spells
    /// (BLINDNESS 400t, `Illusioner`). `target` = the affected
    /// entity (`None` = the caster).
    AddEffect { target: Option<i32>, effect: &'static str, duration: i32, amplifier: i32 },
    /// `Evoker.EvokerWololoSpellGoal.performSpellCasting`
    /// (`Evoker`): the sheep's color becomes red.
    WololoSheep { target: i32 },
    /// `SpellcasterIllager.setIsCastingSpell` — the synched
    /// `DATA_SPELL_CASTING_ID` byte.
    SetSpellCasting { spell: u8 },
    /// `Shulker.setRawPeekAmount` (`Shulker`) — `DATA_PEEK_ID`.
    SetShulkerPeek(u8),
    /// `Shulker.ShulkerAttackGoal.tick` shot (`Shulker`).
    ShootShulkerBullet { target: i32 },
    /// `Guardian.setActiveAttackTarget` (`Guardian`) —
    /// `DATA_ID_ATTACK_TARGET`.
    SetGuardianAttackTarget(i32),
    /// `Guardian.GuardianAttackGoal.tick`'s attack (`Guardian`):
    /// the difficulty/elder-scaled `indirectMagic` damage then
    /// `Mob.doHurtTarget`.
    GuardianAttack { target: i32 },
    /// `Raider.HoldGroundAttackGoal`'s shout (`Raider`): nearby
    /// raiders with no target take this target (and, on stop, the aggressive
    /// flag).
    RaiderShout { target: i32, aggressive: bool },
    /// `SnowGolem.performRangedAttack` (`SnowGolem`): a snowball
    /// thrown at `speed 1.6F`, `uncertainty 12.0F` from the golem's eye.
    ThrowSnowball { target: i32 },
    /// `Llama.performRangedAttack` → `Llama.spit` (`Llama`): a
    /// llama spit, spawned at the mouth (`bbWidth + 1) / 2` to the sides of
    /// the body yaw, `eyeY - 0.1`) and shot at `speed 1.5F`,
    /// `uncertainty 10.0F` with the `0.2 * sqrt(dx² + dz²)` lead.
    SpitAt { target: i32 },
    /// `LongDistancePatrolGoal.tick`'s leader broadcast
    /// (`PatrollingMonster`): every companion
    /// (`PatrollingMonster` within 16 blocks, not self) takes this patrol
    /// target.
    SetPatrolTargetNearby { pos: BlockPos },
    /// `Warden.setPose` (`Entity.setPose`): the warden's `DATA_POSE` rides the
    /// variant state. Brain behaviours (`Emerging.start`, `Digging.start`,
    /// `Roar.start`, `Sniffing.start`) write it through this action.
    WardenSetPose(i32),
    /// `if (hasPose(from)) setPose(STANDING)` — the `stop` arms of
    /// `Emerging` (`Emerging`), `Roar` (`Roar`) and
    /// `Sniffing` (`Sniffing`).
    WardenClearPose { from: i32 },
    /// `Fox.setFlag(flag, value)` (`Fox`): one bit of the `DATA_FLAGS_ID` byte, one of
    /// `goals::fox::flag`. The server writes the matching variant field (sitting, crouching, interested,
    /// sleeping, faceplanted).
    FoxSetFlag { flag: i32, value: bool },
    /// `Fox.clearStates()` (`Fox`): interested, crouching, sitting, sleeping, defending, faceplanted off.
    FoxClearStates,
    /// `Fox.clearStates()` on another fox (`FoxBreedGoal.start` clears `this.partner` too, `Fox`).
    FoxClearStatesOf { eid: i32 },
    /// `FoxEatBerriesGoal.onReachedTarget` → `pickSweetBerries` (`Fox`) on the bush at `pos`.
    FoxPickSweetBerries { pos: mc_data::math::BlockPos },
    /// `FoxEatBerriesGoal.onReachedTarget` → `pickGlowBerry` → `CaveVines.use` (`Fox`) on `pos`.
    FoxPickGlowBerry { pos: mc_data::math::BlockPos },
    /// `Entity.remove(RemovalReason.DISCARDED)` — `Digging.stop`
    /// (`Digging`) and the not-on-ground arm of `Digging.start`.
    /// A no-op once the entity is already gone.
    Discard,
    /// `LivingEntity.unRide()` — `ForceUnmount.start` (`ForceUnmount`).
    UnRide,
    /// `Warden.increaseAngerAt(target, amount, playSound)` (`Warden`)
    /// — `Roar.start`'s `increaseAngerAt(target, 20, false)` (`Roar`).
    WardenIncreaseAnger { target: i32, amount: i32, play_sound: bool },
    /// `Sniffing.stop`'s `NEAREST_ATTACKABLE` arm (`Sniffing`):
    /// the anger bump within `closerThan(6, 20)` and, when `set_disturbance`
    /// (no `DISTURBANCE_LOCATION` at stop time), the disturbance.
    WardenSniffEnd { target: i32, set_disturbance: bool },
    /// `Warden.clearAnger(target)` — `WardenAi.onTargetInvalid`
    /// (`WardenAi`), run when `canTargetEntity(target)` is false
    /// as the attack target is erased.
    WardenClearAnger { target: i32 },
    /// `SonicBoom.tick`'s hit (`SonicBoom`): `hurtServer` with
    /// `sonicBoom(body)` for 10.0, then the knockback `push` when it landed.
    WardenSonicBoomHit { target: i32 },
    /// `Raider.setCelebrating` — `DATA_IS_CELEBRATING` (metadata 16,
    /// `Raider`); `RaiderCelebration.start`/`stop`.
    SetCelebrating(bool),
    /// `Raider.pickUpItem`'s raid-leader arm (`Raider`): take
    /// the pursued ominous-banner item entity, drop the current head item per
    /// its drop chance, equip the banner and `raid.setLeader(wave, this)`.
    PickUpRaidBanner { item: i32 },
    /// `PathfindToRaidGoal.recruitNearby` (`PathfindToRaidGoal`):
    /// every raider inside `inflate(16)` with no active raid and
    /// `Raids.canJoinRaid` joins this mob's raid.
    RecruitRaidNearby,
    /// `VillagerGoalPackages`' PreRaid `RingBell` (`RingBell`):
    /// `BellBlock.attemptToRing` at the villager's meeting point.
    RingBell { pos: BlockPos },
    /// `GiveGiftToHero.throwGift` (`GiveGiftToHero`): roll the
    /// profession's gift table and throw the stacks toward the player.
    GiveGift { player: i32, table: &'static str },
    /// `Villager.releasePoi(memoryType)` (`Villager`) for the
    /// `SetWalkTargetFromBlockMemory` give-up path: the server
    /// releases the claim at `pos` while its block still has the POI type
    /// `POI_MEMORIES` accepts for `memory`, and clears the persisted mirror of
    /// that memory (the behavior erases the brain memory itself).
    ReleasePoi { memory: crate::brain::MemoryModuleType, pos: BlockPos },
    /// `ShowTradesToPlayer.displayAsHeldItem` (`ShowTradesToPlayer`):
    /// the main hand shows the result of the offer at `index`, drop chance 0.
    ShowTradeOffer { index: usize },
    /// `ShowTradesToPlayer.clearHeldItem` (`ShowTradesToPlayer`):
    /// the main hand is emptied, drop chance 0.085.
    ClearShownTrade,
    /// The partner half of `BehaviorUtils.lockGazeAndWalkToEachOther`
    /// (`BehaviorUtils`): `other` gets this mob as its
    /// `LOOK_TARGET` and `WALK_TARGET` (`speed`, `close`); the actor's own
    /// memories are set by the behavior.
    LockGazeAndWalk { other: i32, speed: f32, close: i32 },
    /// `LivingEntity.makeSound(SoundEvent)` at the mob's voice pitch
    /// (`LivingEntity`, `getVoicePitch`) — the
    /// pitch draw is the mob's own `Entity.random` stream, which only the
    /// server can read. Used by `AbstractVillager.playCelebrateSound`
    /// (`AbstractVillager`) and `Raider.HoldGroundAttackGoal`'s
    /// `mob.playAmbientSound()` (`Raider`).
    MobSoundVoice { name: &'static str },
    /// `CelebrateVillagersSurvivedRaid.tick`'s firework roll
    /// (`CelebrateVillagersSurvivedRaid`): build the
    /// `FireworkRocketEntity` from the rolled dye color (`DyeColor.values()`
    /// index) and flight duration and launch it from the villager's eyes.
    SpawnFirework { color: u8, flight: u8 },
}
