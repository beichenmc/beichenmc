//! `LivingEntity` + `Mob` state shared by mob ticking, damage and death.
//!
//! Vanilla anchors (26.1.2): `LivingEntity` (fields),
//! `308-315` (`defineSynchedData`), `318-340` (`createLivingAttributes`),
//! `Mob` (`createMobAttributes`), `Monster`
//! (`createMonsterAttributes`), `Animal` (`createAnimalAttributes`),
//! per-type `createAttributes` (Zombie, Drowned,
//! ZombifiedPiglin, Creeper, Slime,
//! AbstractSkeleton, Bogged, Sheep,
//! AbstractCow, Pig).
//!
//! `Player` keeps its own state fields; only mobs use this.

use mc_protocol::item::{DataComponentPatch, ItemStack, MerchantOffers};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};
use mc_rules::attributes::{self as attr, AttributeMap};
use mc_rules::effects::{EffectMap, MobEffectInstance};
use uuid::Uuid;

use crate::entity::gossip::{GossipContainer, GossipType};
use crate::entity::store::MetaOut;
use beichen_world::list_container::ListBackedContainer;

/// Equipment slot order — `EquipmentSlot.VALUES`
/// (`EquipmentSlot`: mainhand, offhand, feet, legs, chest, head,
/// body, saddle).
pub const SLOT_MAINHAND: usize = 0;
pub const SLOT_OFFHAND: usize = 1;
pub const SLOT_FEET: usize = 2;
pub const SLOT_LEGS: usize = 3;
pub const SLOT_CHEST: usize = 4;
pub const SLOT_HEAD: usize = 5;
pub const SLOT_BODY: usize = 6;
pub const SLOT_SADDLE: usize = 7;

/// `ItemStack.EMPTY`.
pub fn empty_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::AIR,
        count: 0,
        patch: DataComponentPatch::default(),
    }
}

static EMPTY_EQUIPMENT: std::sync::LazyLock<[ItemStack; 8]> =
    std::sync::LazyLock::new(|| std::array::from_fn(|_| empty_stack()));

/// Lazily heap-allocated 8-slot mob equipment array (`Option<Box<[ItemStack; 8]>>`).
///
/// Saves 440 bytes inline per field (880 bytes per `LivingState` across `equipment`
/// + `last_equipment`) for unequipped mobs (95%+ of passive/ambient/hostile mobs)
/// while preserving `Deref`/`DerefMut`/`Index`/`IndexMut` source compatibility.
#[derive(Clone, Debug, Default)]
pub struct LazyEquipment(Option<Box<[ItemStack; 8]>>);

impl LazyEquipment {
    #[inline]
    pub const fn empty() -> Self {
        Self(None)
    }

    /// True when no equipment array has been allocated yet (all 8 slots are empty).
    #[inline]
    pub fn is_unallocated(&self) -> bool {
        self.0.is_none()
    }

    /// Write `stack` into `idx`, avoiding allocation when writing an empty stack
    /// into an unallocated array.
    #[inline]
    pub fn set_slot(&mut self, idx: usize, stack: ItemStack) {
        if self.0.is_none() && stack.is_empty() {
            return;
        }
        self.0
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| empty_stack())))[idx] = stack;
    }

    /// O(1) equality fast-path for `(equipment, last_equipment)` diffing: two
    /// unallocated arrays are immediately equal without touching memory.
    #[inline]
    pub fn eq_pair(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            (Some(a), None) => a.iter().all(ItemStack::is_empty),
            (None, Some(b)) => b.iter().all(ItemStack::is_empty),
        }
    }
}

impl PartialEq for LazyEquipment {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.eq_pair(other)
    }
}

impl Eq for LazyEquipment {}

impl std::ops::Deref for LazyEquipment {
    type Target = [ItemStack; 8];

    #[inline]
    fn deref(&self) -> &[ItemStack; 8] {
        match &self.0 {
            Some(arr) => arr,
            None => &EMPTY_EQUIPMENT,
        }
    }
}

impl std::ops::DerefMut for LazyEquipment {
    #[inline]
    fn deref_mut(&mut self) -> &mut [ItemStack; 8] {
        self.0
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| empty_stack())))
    }
}

/// `LivingEntity.arrowCount`/`stingerCount` and the countdowns `LivingEntity.tick` decays them with
/// (`LivingEntity`, the setters, the decay). Players and mobs both hold one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StuckCounts {
    /// `DATA_ARROW_COUNT_ID` (`LivingEntity`).
    pub arrows: i32,
    /// `DATA_STINGER_COUNT_ID` (`LivingEntity`).
    pub stingers: i32,
    /// `removeArrowTime` (`LivingEntity`).
    pub remove_arrow_time: i32,
    /// `removeStingerTime` (`LivingEntity`).
    pub remove_stinger_time: i32,
}

impl StuckCounts {
    /// One tick of the arrow half of `LivingEntity.tick` (`LivingEntity`); `true` when an arrow fell out.
    pub fn tick_arrows(&mut self) -> bool {
        decay_stuck(&mut self.arrows, &mut self.remove_arrow_time)
    }

    /// One tick of the stinger half of `LivingEntity.tick` (`LivingEntity`); `true` when a stinger fell out.
    pub fn tick_stingers(&mut self) -> bool {
        decay_stuck(&mut self.stingers, &mut self.remove_stinger_time)
    }
}

/// `if (count > 0) { if (time <= 0) time = 20 * (30 - count); time--; if (time <= 0) count--; }`
/// (`LivingEntity`; the stinger block has the same shape).
fn decay_stuck(count: &mut i32, remove_time: &mut i32) -> bool {
    if *count <= 0 {
        return false;
    }
    if *remove_time <= 0 {
        *remove_time = 20 * (30 - *count);
    }
    *remove_time -= 1;
    if *remove_time <= 0 {
        *count -= 1;
        return true;
    }
    false
}

/// The `Bee` flags byte (`DATA_FLAGS_ID`, `Bee`): roll (2, `setRolling` from `Bee.aiStep`,
/// `Bee`), has-stung (4), has-nectar (8).
pub fn bee_flags_byte(rolling: bool, has_stung: bool, has_nectar: bool) -> i8 {
    (if rolling { 2 } else { 0 }) | (if has_stung { 4 } else { 0 }) | (if has_nectar { 8 } else { 0 })
}

/// `LivingEntity` state (`LivingEntity`).
pub struct LivingState {
    /// `DATA_HEALTH_ID` (`LivingEntity`).
    pub health: f32,
    /// `absorptionAmount` (`LivingEntity`).
    pub absorption: f32,
    /// `attributes` — `AttributeMap` with the type's `createAttributes`.
    pub attributes: AttributeMap,
    /// `activeEffects` — registry id → instance (`LivingEntity`).
    pub effects: EffectMap,
    /// The effect metadata last queued for this mob (particle colours, ambience, invisible and glowing bits).
    /// `None` = nothing sent yet, which compares equal to the empty state. Shadow for `push_effect_meta`.
    pub effect_meta_shadow: Option<(Vec<i32>, bool, bool, bool)>,
    /// `equipment` (`LivingEntity`) in `EquipmentSlot.VALUES` order.
    pub equipment: LazyEquipment,
    /// `swingState` (`LivingEntity`): the current swing's duration and
    /// tick count. `baseTick` ticks it (`LivingEntity`); `swing` posts the
    /// broadcast only when `startIfAble` accepts (`LivingEntity`).
    pub swing_state: crate::SwingState,
    /// `hurtTime` (`LivingEntity`).
    pub hurt_time: i32,
    /// `damageCooldownTime` (`LivingEntity`): the hurt-window countdown.
    /// `hurtServer` opens it at 20 (`LivingEntity`), `handleDamageEvent`
    /// too (`LivingEntity`); `baseTick` counts it down (`LivingEntity`).
    pub damage_cooldown_time: i32,
    /// `lastHurt` — damage of the last registered hit
    /// (`LivingEntity`).
    pub last_hurt: f32,
    /// `Entity.dead` (`Entity`) — set by `die`, gates re-entry.
    pub dead: bool,
    /// `deathTime` (`LivingEntity`).
    pub death_time: i32,
    /// `lastHurtByPlayer` + `lastHurtByPlayerMemoryTime`
    /// (`LivingEntity`, `PLAYER_HURT_EXPERIENCE_TIME` = 100).
    pub last_hurt_by_player: Option<(i32, u64)>,
    /// `LivingEntity.lastHurtMob` + `lastHurtMobTimestamp` (`LivingEntity`): the living target this
    /// mob last hit (`doHurtTarget`) and the mob's own tick count at that hit. Read by `TRUSTED_TARGET_SELECTOR`.
    pub last_hurt_mob: Option<(i32, i32)>,
    /// `lastHurtByMob`'s UUID (`EntityReference`, `LivingEntity`). Kept after a load until the
    /// attacker is resolved again (`mobs/mod.rs`); saved as `last_hurt_by_mob` (`LivingEntity`).
    pub last_hurt_by_mob_uuid: Option<Uuid>,
    /// `tickCount - lastHurtByMobTimestamp` (`LivingEntity`): the ticks since the mob's last
    /// `setLastHurtByMob`, counted per tick while `last_hurt_by_mob_uuid` is set.
    pub last_hurt_by_mob_ticks: i32,
    /// `fallDistance` (`double`, `Entity`).
    pub fall_distance: f64,
    /// `airSupply` (`LivingEntity`), max 300.
    pub air_supply: i32,
    /// `dropChances` (`LivingEntity`; `EquipmentDropChances.DEFAULT`
    /// = 0.085 for natural equipment).
    pub drop_chances: [f32; 8],
    /// `LivingEntity.fallFlyTicks` (`LivingEntity`) — ticks spent
    /// gliding; cleared when the shared flag drops
    /// (`LivingEntity`) and read by `updateFallFlying`'s
    /// durability/`ELYTRA_GLIDE` cadence.
    pub fall_fly_ticks: i32,
    /// `Entity.getSharedFlag(7)` (`Entity`) — the gliding flag, i.e.
    /// vanilla `isFallFlying()`. Stored separately from the pose because the
    /// pose is derived (`Player.getDesiredPose`, `Player`) while
    /// the flag drives `travelFallFlying` and `updateFallFlying`.
    pub fall_flying: bool,
    /// `LivingEntity.lastEquipmentItems` (`LivingEntity`,
    /// `Map<EquipmentSlot, ItemStack>` seeded with EMPTY for every slot) —
    /// `detectEquipmentUpdates`' comparison copy, indexed by
    /// `EquipmentSlot.VALUES` ordinal. A mob's equipment pass
    /// (`gameplay::mobs::mob_equipment_attributes`) diffs against it so each
    /// changed slot's `ItemAttributeModifiers` land in `attributes` exactly
    /// once, as vanilla's `collectEquipmentChanges` does.
    pub last_equipment: LazyEquipment,
    /// Arrows and stingers stuck in this entity, with their decay countdowns.
    pub stuck: StuckCounts,
    /// `LivingEntity.DATA_LIVING_ENTITY_FLAGS` (`LivingEntity`,
    /// default 0): STORED entity data, written only through
    /// [`LivingState::set_living_entity_flag`]. Bit 1 = `isUsingItem`, bit 2 =
    /// `getUsedItemHand() == OFF_HAND` (survives `stopUsingItem`, which clears
    /// only bit 1), bit 4 = `isAutoSpinAttack`.
    pub living_flags: i8,
}

impl LivingState {
    /// `LivingEntity.setLivingEntityFlag` (`LivingEntity`):
    /// read-modify-write the STORED `DATA_LIVING_ENTITY_FLAGS` byte. Returns
    /// the new byte when the write changed it — the caller queues the one
    /// dirty metadata entry (`SynchedEntityData.set` marks the accessor dirty
    /// only on a value change, and `dirtyMetadata` packs the accessor once).
    pub fn set_living_entity_flag(&mut self, flag: i8, value: bool) -> Option<i8> {
        let current = self.living_flags;
        let next = if value { current | flag } else { current & !flag };
        if next == current {
            return None;
        }
        self.living_flags = next;
        Some(next)
    }
    /// `getMaxHealth()`.
    pub fn max_health(&mut self) -> f32 {
        self.attributes.value_of_now(&attr::MAX_HEALTH) as f32
    }

    /// `isDeadOrDying()` (`LivingEntity`): health at or below zero
    /// or `dead` set by `die()`.
    pub fn is_dead_or_dying(&self) -> bool {
        self.health <= 0.0 || self.dead
    }
}

/// `Sniffer.State.DIGGING` ordinal (`Sniffer`): the state whose
/// `DIGGING_DIMENSIONS` box and 0.81 eye height replace the standing ones.
pub const SNIFFER_DIGGING_STATE: i32 = 5;
/// `AbstractVillager`'s `SimpleContainer(8)` inventory (`Villager`
/// inherits it; `InventoryCarrier`). Slots hold the stacks in vanilla's
/// `addItem` order and are saved as the `Inventory` list of non-empty stacks
/// (`InventoryCarrier`, `SimpleContainer.storeAsItemList`).
#[derive(Clone, Debug)]
pub struct VillagerInventory {
    pub items: Vec<ItemStack>,
}

impl Default for VillagerInventory {
    fn default() -> Self {
        Self { items: (0..8).map(|_| beichen_world::items_nbt::empty_stack()).collect() }
    }
}

impl beichen_world::list_container::ListBackedContainer for VillagerInventory {
    fn items(&self) -> &Vec<ItemStack> {
        &self.items
    }
    fn items_mut(&mut self) -> &mut Vec<ItemStack> {
        &mut self.items
    }
}

impl VillagerInventory {
    /// A `SimpleContainer(slots)` (the allay's is one slot, `Allay`).
    pub fn with_slots(slots: usize) -> Self {
        Self { items: (0..slots).map(|_| beichen_world::items_nbt::empty_stack()).collect() }
    }
}

/// `GoatAi.updateActivity` (`GoatAi`): the activity the goat's
/// brain was last set to. `Unset` until the first brain tick. Brain memories
/// are not saved, so this is not saved either.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoatActivity {
    Unset,
    Ram,
    LongJump,
    Idle,
}

/// Per-type synched state beyond `LivingEntity`/`Mob` (one arm per type; the
/// fields mirror each class's `defineSynchedData`).
pub enum MobVariant {
    /// `Zombie` (26.3) — `DATA_BABY_ID`,
    /// `DATA_SPECIAL_TYPE_ID` (0 = normal), `DATA_DROWNED_CONVERSION_ID` (the
    /// synched `drowningTracker.isConverting()`); `CanBreakDoors` is the
    /// `Zombie.canBreakDoors` save flag (`Zombie`). The two plain
    /// fields are the tracked counters (`MobData::conversion_time` /
    /// `MobData::affliction_time`, `ConversionTracker`): `conversion`
    /// is the synched `conversionTime` (`-1` = not converting).
    Zombie { baby: bool, conversion: i32, can_break_doors: bool },
    /// `Husk` — no synched data beyond `Zombie`'s (baby flag at 16).
    Husk { baby: bool },
    /// `Drowned` — no synched data beyond `Zombie`'s.
    Drowned { baby: bool },
    /// `ZombieVillager` — `DATA_CONVERTING_ID` (19),
    /// `DATA_VILLAGER_DATA` (20) and `DATA_VILLAGER_DATA_FINALIZED` (21) on
    /// top of `Zombie`'s 16-18, plus the plain conversion fields
    /// (`ZombieVillager`): `villagerConversionTime` (`-1` when not
    /// converting), the `conversionStarter` player, the gossips/offers/xp
    /// carried into the cured villager, and the `VillagerData` triple.
    ZombieVillager {
        baby: bool,
        /// `villagerConversionTime` — ticks left (`-1` = not converting,
        /// `ZombieVillager`).
        conversion_time: i32,
        /// `conversionStarter` — the player who used the golden apple
        /// (`ConversionPlayer` uuid).
        conversion_starter: Option<uuid::Uuid>,
        /// `gossips` / `tradeOffers` / `villagerXp`.
        gossips: GossipContainer,
        offers: MerchantOffers,
        xp: i32,
        /// `DATA_VILLAGER_DATA` — type / profession / level
        /// .
        kind: String,
        profession: String,
        level: i32,
        /// `DATA_VILLAGER_DATA_FINALIZED` (21) — `getVillagerDataFinalized`
        /// (`ZombieVillager`). NBT `VillagerDataFinalized`, which
        /// `readAdditionalSaveData` also derives from a present `VillagerData`
        /// a villager→zombie conversion copies it from the
        /// villager (`Zombie`).
        finalized: bool,
    },
    /// `ZombifiedPiglin` — `persistentAngerEndTime` /
    /// `persistentAngerTarget` are plain (not synched) fields on top of
    /// `Zombie`'s 16-18.
    ZombifiedPiglin { baby: bool, anger_end_time: i64, anger_target: Option<i32> },
    /// `Skeleton` — `DATA_STRAY_CONVERSION_ID` at 16.
    Skeleton,
    /// `Stray` — no synched data beyond `AbstractSkeleton`.
    Stray,
    /// `Bogged` — `DATA_SHEARED` at 16 (`AbstractSkeleton` adds
    /// no ids of its own).
    Bogged { sheared: bool },
    /// `WitherSkeleton` — no synched data beyond `AbstractSkeleton`.
    WitherSkeleton,
    /// `Creeper` — swell direction, powered, ignited;
    /// `Fuse`/`ExplosionRadius` are the saved `maxSwell`/`explosionRadius`
    /// (`Creeper`). `fuse` is the plain `swell` counter
    /// (`Creeper`, `tick` at `120-140`) — it is neither synched nor
    /// saved.
    Creeper { swell: i32, fuse: i32, ignited: bool, powered: bool, max_swell: i32, explosion_radius: i32 },
    /// `Slime` — `ID_SIZE` and the derived attributes;
    /// `wasOnGround` is the movement squash flag (`Slime`).
    Slime { size: i32, was_on_ground: bool },
    /// `Sheep` — wool byte (color | 16 when sheared).
    Sheep { color: u8, sheared: bool },
    /// `Cow` — variant + sound variant holders; `AgeableMob`
    /// baby flag at index 16.
    Cow { variant: Option<String>, sound_variant: Option<String> },
    /// `MushroomCow` — `DATA_TYPE` (18, INT): 0 =
    /// red, 1 = brown (`MushroomCow.Variant`); `stew_effects`
    /// (`SuspiciousStewEffects`, `(effect id, duration)` entries) is the
    /// flower a brown mooshroom ate. `last_lightning_bolt` is the bolt that
    /// last flipped it (`lastLightningBoltUUID`, `MushroomCow`);
    /// it is transient, never saved.
    Mooshroom { variant: u8, stew_effects: Option<Vec<(String, i32)>>, last_lightning_bolt: Option<uuid::Uuid> },
    /// `Pig` — `DATA_BOOST_TIME` (18, INT) over
    /// the AgeableMob ids; the variant/sound-variant holders are
    /// 19/20. `boostTime` is the `ItemBasedSteering` boost counter
    /// (`Pig`).
    Pig { boost_time: i32, boost_total: i32, boosting: bool, variant: Option<String>, sound_variant: Option<String> },
    /// `Spider` — `DATA_FLAGS_ID` byte; bit 0 (`isClimbing`)
    /// is the only flag. `CaveSpider` inherits the synched data unchanged
    /// (`CaveSpider`).
    Spider { climbing: bool },
    CaveSpider { climbing: bool },
    /// `Enderman` (26.3) — `DATA_CARRY_STATE` (16), `DATA_CREEPY`
    /// (17), `DATA_STARED_AT` (18); the persistent-anger pair is plain
    /// `NeutralMob` state (`Enderman`, saved as
    /// `AngerTime`/`AngryAt`).
    Enderman {
        carried: Option<mc_data::block::BlockState>,
        creepy: bool,
        stared_at: bool,
        anger_end_time: i64,
        anger_target: Option<i32>,
        /// `angry_at` (`NeutralMob`): the anger target's UUID, saved; resolved to
        /// `anger_target` after a load (`enderman::resolve_angry_at`).
        angry_at: Option<Uuid>,
        /// `teleport_time` (`EndermanLookForPlayerGoal.teleportTime`, `Enderman`): the ticks a far, unstaring
        /// target has been followed without a `teleportTowards`; transient goal state, not saved.
        teleport_time: i32,
    },
    /// `Witch` — Raider's `DATA_CELEBRATING` (16) then
    /// `DATA_USING_ITEM` (17); `usingTime` is the plain drink counter. The
    /// witch is a `Raider` (`Witch`), so it carries the shared raid
    /// bookkeeping (`wave`/`canJoinRaid`/patrol/celebrating).
    Witch { using_item: bool, using_time: i32, raider: RaiderState },
    /// Slime's `ID_SIZE` save format (see `Slime` above) plus the
    /// size-scaled armor (`MagmaCube.setSize`, `MagmaCube`).
    MagmaCube { size: i32, was_on_ground: bool },
    /// `cubemob/SulfurCube` — the cube family's `ID_SIZE` +
    /// `wasOnGround` (`AbstractCubeMob`) plus the sulfur cube's
    /// own state: `MAX_FUSE` (synched INT, `SulfurCube`) mirrors the
    /// plain `fuse` counter (`NO_FUSE` = −1; `isPrimed()` =
    /// `fuse >= 0`), `FROM_BUCKET` (synched BOOLEAN), and the plain
    /// `pickupTimer` (shearing/item-pickup gate). The swallowed item
    /// rides `living.equipment[SLOT_BODY]` (`hasBodyItem`,
    /// `SulfurCube`).
    SulfurCube {
        size: i32,
        was_on_ground: bool,
        from_bucket: bool,
        pickup_timer: i32,
        fuse: i32,
        max_fuse: i32,
        /// `SulfurCube.pushSoundCooldown` (`SulfurCube`; not saved).
        push_sound_cooldown: i32,
    },
    /// `Silverfish` — no synched data of its own (the friends countdown
    /// is goal state, not synched/saved).
    Silverfish,
    /// `Endermite` — the plain `life` counter (`Lifetime`);
    /// no synched data.
    Endermite { life: i32 },
    /// `Phantom` — `ID_SIZE` (16); `anchorPoint` (saved
    /// `anchor_pos`) and the attack phase are plain fields (kept in
    /// `ai.state`, saved through `mob_to_nbt`).
    Phantom { size: i32 },
    /// `Chicken` — `DATA_VARIANT_ID` (18) +
    /// `DATA_SOUND_VARIANT_ID` (19) holders, the plain `eggTime` field
    ///  and `isChickenJockey`.
    Chicken { variant: Option<String>, sound_variant: Option<String>, egg_time: i32, jockey: bool },
    /// `Rabbit` — `DATA_TYPE_ID` (18, INT) and the
    /// plain `moreCarrotTicks` field.
    Rabbit { variant: i32, more_carrot_ticks: i32 },
    /// `Wolf` — `DATA_INTERESTED_ID` (18),
    /// `DATA_COLLAR_COLOR` (19), `DATA_REMAINING_ANGER_TIME` (20), the
    /// `DATA_ANGER_END_TIME` (21) long, plus the tame/order booleans
    /// (`DATA_TAME_ID` 22, `DATA_ORDERED_TO_SIT` 23) and the variant holders
    /// (`DATA_VARIANT_ID` 24, sound variant 25).
    Wolf {
        variant: Option<String>,
        sound_variant: Option<String>,
        tame: bool,
        owner: Option<Uuid>,
        /// `NeutralMob.persistentAngerTarget` (`Wolf`) as a live entity id.
        anger_target: Option<i32>,
        /// `angry_at` (`NeutralMob`): the persistent anger target's UUID, saved.
        angry_at: Option<Uuid>,
        collar: u8,
        sitting: bool,
        interested: bool,
        anger_end_time: i64,
        remaining_anger_time: i32,
    },
    /// `Cat:...` — `DATA_VARIANT_ID`, tame/order flags, collar colour,
    /// the lying/relaxed/head-roll cosmetic state.
    Cat {
        variant: Option<String>,
        sound_variant: Option<String>,
        tame: bool,
        owner: Option<Uuid>,
        collar: u8,
        sitting: bool,
        lying: bool,
        relaxed: bool,
        head_roll: f32,
        /// `TamableAnimal.isInSittingPose()` (the `DATA_FLAGS_ID` bit `0x01`, metadata 18) set by the
        /// cat's block-sitting goal (`Cat.CatSitOnBlockGoal`). Distinct from `sitting` (the
        /// ordered-to-sit flag, saved as `Sitting`): the pose bit is `sitting || sitting_pose`.
        sitting_pose: bool,
    },
    /// `Ocelot` — `DATA_TRUSTING` (18).
    Ocelot { trusting: bool, sitting: bool },
    /// `Fox` — `DATA_TYPE_ID` (18) and `DATA_FLAGS_ID` (19). The flag bits are `Fox.setFlag`'s:
    /// sitting 1, crouching 4, interested 8, pouncing 16, sleeping 32, faceplanted 64, defending 128
    /// (`Fox`). `crouch_amount` is `Fox.crouchAmount` (the 0-5 ramp of `Fox.tick`, `Fox`),
    /// and it, `pouncing` and `defending` are not saved. `trusted` is `DATA_TRUSTED_ID_0/1` (`Fox`):
    /// slot 0 then slot 1, the players the fox trusts (`addTrustedEntity`, `Fox`), saved as `Trusted`.
    /// `ticks_since_eaten` is `Fox.ticksSinceEaten` (`Fox`), not saved (no `TicksSinceEaten` key in
    /// `Fox.addAdditionalSaveData`).
    Fox {
        kind: i32,
        sitting: bool,
        sleeping: bool,
        crouching: bool,
        interested: bool,
        faceplanted: bool,
        crouch_amount: f32,
        pouncing: bool,
        defending: bool,
        trusted: [Option<Uuid>; 2],
        ticks_since_eaten: i32,
    },
    /// `Parrot:...` — `DATA_VARIANT_ID` (18) + the tame/order flags.
    Parrot { variant: i32, tame: bool, owner: Option<Uuid>, sitting: bool },
    /// `Bat:...` — `DATA_ID_RESTING` (16; `Bat extends AmbientCreature`
    /// so it has no AgeableMob ids).
    Bat { resting: bool },
    /// `Goat:...` — `DATA_IS_SCREAMING_GOAT` (18), `DATA_HAS_LEFT_HORN`
    /// (19), `DATA_HAS_RIGHT_HORN` (20).
    Goat {
        screaming: bool,
        left_horn: bool,
        right_horn: bool,
        /// `RAM_COOLDOWN_TICKS` (`GoatAi.initMemories`, `GoatAi`)
        /// — plain brain memory, not saved. `None` = absent.
        ram_cooldown: Option<i32>,
        /// `LONG_JUMP_COOLDOWN_TICKS` (`GoatAi`); `None` = absent.
        long_jump_cooldown: Option<i32>,
        /// `GoatAi.initMemories` has run (`finalizeSpawn`, or the first brain
        /// tick for a goat spawned without it).
        memories_armed: bool,
        /// The activity `GoatAi.updateActivity` set at the end of the last brain tick.
        activity: GoatActivity,
        /// The `PrepareRamNearestTarget`/`RamTarget` phase
        /// (`PrepareRamNearestTarget`, `RamTarget`):
        /// 0 idle, 1 preparing (walking to the ram start), 2 charging.
        ram_phase: i32,
        /// Ticks spent in the current ram phase.
        ram_ticks: i32,
        /// The rammed target's block (`RamCandidate.targetPosition`).
        ram_target: Option<mc_data::math::BlockPos>,
        /// `RamTarget.ramDirection` (`RamTarget`): the horizontal unit vector from the RAM_TARGET edge back to the
        /// goat's block at the start of the charge, fixed for the whole charge (x, z).
        ram_dir: [f64; 2],
        /// `LongJumpToRandomPos`'s own state for the goat's jump
        /// (`GoatAi`): candidates, the chosen vector, the
        /// prepare clock and `LONG_JUMP_MID_JUMP`.
        long_jump: crate::entity::long_jump_state::LongJumpState,
    },
    /// `Frog:...` — `DATA_VARIANT_ID` (18).
    Frog {
        variant: i32,
        /// `LONG_JUMP_COOLDOWN_TICKS` (`FrogAi.initMemories`,
        /// `FrogAi`).
        long_jump_cooldown: i32,
        /// `Activity.TONGUE`'s `ShootTongue` state (`ShootTongue`):
        /// 0 idle, 1 move-to-target, 2 catch animation, 3 eat animation.
        tongue_state: i32,
        tongue_ticks: i32,
        /// `DATA_TONGUE_TARGET_ID` (`Frog`) as a live entity id.
        tongue_target: Option<i32>,
        /// `IS_PREGNANT` (`Frog.spawnChildFromBreeding`, `Frog`)
        /// — plain brain memory, not saved.
        pregnant: bool,
        /// `Croak`'s pose timer (`Croak`).
        croak_ticks: i32,
        /// `LongJumpToPreferredBlock`'s state (`FrogAi`).
        long_jump: crate::entity::long_jump_state::LongJumpState,
        /// `TryFindLandNearLiquid`'s `nextOkStartTime` (`TryFindLandNearLiquid`). Transient.
        try_find_land_next_ok: i64,
    },
    /// `Axolotl:...` — `DATA_VARIANT_ID` (18), `DATA_PLAYING_DEAD` (19),
    /// `FROM_BUCKET` (20).
    Axolotl {
        variant: i32,
        playing_dead: bool,
        from_bucket: bool,
        /// `PLAY_DEAD_TICKS` (`PlayDead`, set to 200 by
        /// `Axolotl.hurtServer`, `Axolotl`).
        play_dead_ticks: i32,
        /// `HAS_HUNTING_COOLDOWN` (`AxolotlAi.updateActivity`,
        /// `AxolotlAi`) as an absolute game time.
        hunting_cooldown_until: i64,
        /// `ATTACK_TARGET` (`AxolotlAi.initFightActivity`,
        /// `AxolotlAi`) as a live entity id — plain brain memory,
        /// not saved.
        target: Option<i32>,
        /// `TryFindLiquid`'s `nextOkStartTime` (`TryFindLiquid`). Transient.
        try_find_liquid_next_ok: i64,
    },
    /// `Armadillo:...` — `DATA_STATE` (18, the 0..3 state machine).
    Armadillo {
        state: i32,
        /// `Armadillo.inStateTicks` (`Armadillo`) — reset on every
        /// state switch (`onSyncedDataUpdated`).
        in_state_ticks: i64,
        /// `Armadillo.scuteTime` (`Armadillo`, saved as
        /// `scute_time`).
        scute_time: i32,
        /// `DANGER_DETECTED_RECENTLY`'s remaining ticks
        /// (`ArmadilloAi`: an 80-tick memory the ball-up
        /// behaviour reads as a countdown).
        danger_ticks: i32,
        /// `ArmadilloBallUp.nextPeekTimer` (`ArmadilloAi`).
        peek_timer: i32,
        /// `ArmadilloBallUp`'s remaining ticks (`Behavior` with `BALL_UP_STAY_IN_STATE`, `ArmadilloAi`).
        /// Zero while the behaviour is not running. Runtime only: the brain's `endTimestamp` is not saved.
        ball_up_ticks: i32,
    },
    /// `Turtle:...` — `DATA_HAS_EGG` (18), `DATA_LAYING_EGG` (19) plus
    /// the home/travel positions.
    Turtle { has_egg: bool, laying_egg: bool },
    /// `PolarBear:...` — `DATA_STANDING_ID` (18).
    PolarBear {
        standing: bool,
        /// `NeutralMob`'s persistent anger end time (`AngerTime`, `PolarBear`, `NeutralMob`).
        anger_end_time: i64,
        /// `NeutralMob.getPersistentAngerTarget()` as a live entity id; the session-only target, as for golems.
        anger_target: Option<i32>,
    },
    /// `Panda` — the synched `UNHAPPY_COUNTER` (18), `SNEEZE_COUNTER` (19), `EAT_COUNTER` (20),
    /// `MAIN_GENE_ID` (21), `HIDDEN_GENE_ID` (22) and `DATA_ID_FLAGS` (23), all sent at spawn and on change
    /// (`entity_data.json`). The eat counter is not modelled, so it stays 0.
    Panda {
        main_gene: u8,
        hidden_gene: u8,
        flags: u8,
        unhappy_counter: i32,
        sneeze_counter: i32,
        /// `Panda.EAT_COUNTER` (20, INT; `Panda`): the eating
        /// animation's tick counter, `> 0` while `isEating()` and driven by
        /// `handleEating`. Not saved (vanilla keeps it synched-only).
        eat_counter: i32,
        /// `Panda.PandaBreedGoal.unhappyCooldown` (`Panda`) — the
        /// goal's 600-tick gate on re-raising the unhappy counter. Transient:
        /// vanilla keeps it on the goal object, never saves it.
        unhappy_cooldown: i64,
    },
    /// `Squid:...` — `DATA_DARK` is not synched (`isDark` is a plain
    /// field ...); the port keeps it for the glow-squid dark roll.
    Squid { dark: bool, motion: SquidMotion },
    /// `GlowSquid` — inherits Squid's state; no own ids.
    GlowSquid { dark: bool, motion: SquidMotion },
    /// `Dolphin:...` — `DATA_GOT_FISH` (18) + the plain `moistness` field.
    Dolphin { moistness: i32, got_fish: bool },
    /// `AbstractFish`/`Bucketable`: `FromBucket` save flag per fish
    /// (`AbstractFish`).
    Cod { from_bucket: bool },
    Salmon { size: i32, from_bucket: bool },
    /// `TropicalFish.isSchool` (`TropicalFish`): cleared when the fish leaves its school.
    TropicalFish { variant: i32, from_bucket: bool, is_school: bool },
    /// `Pufferfish:...` — `PUFF_STATE` (17, int: 0 small, 1 mid, 2 full). The two plain
    /// counters are `inflateCounter` and `deflateTimer` (`Pufferfish`): unsynched,
    /// unsaved, owned by `PufferfishPuffGoal` and `Pufferfish.tick`.
    Pufferfish { puff: i32, from_bucket: bool, inflate_counter: i32, deflate_timer: i32 },
    /// `Blaze` — `DATA_FLAGS_ID` (16, byte); bit 0 is
    /// `isCharged`. Monster: no AgeableMob ids. `allowedHeightOffset`
    /// (0.5) / `nextHeightOffsetChangeTick` are plain unsaved fields.
    Blaze { charged: bool, allowed_height_offset: f32, next_height_offset_change_tick: i32 },
    /// `Ghast` — `DATA_IS_CHARGING` (16, bool);
    /// `ExplosionPower` save byte (default 1).
    Ghast { charging: bool, explosion_power: i32 },
    /// `HappyGhast` — Animal, so AgeableMob's
    /// baby (16) and age-locked (17) come first; `IS_LEASH_HOLDER` (18),
    /// `STAYS_STILL` (19); `still_timeout` is a save-only int.
    HappyGhast { leash_holder: bool, stays_still: bool, still_timeout: i32 },
    /// `AbstractPiglin` + `Piglin`
    /// — `DATA_IMMUNE_TO_ZOMBIFICATION` (16), `DATA_BABY_ID` (17),
    /// `DATA_IS_CHARGING_CROSSBOW` (18), `DATA_IS_DANCING` (19). Saves
    /// `IsImmuneToZombification`, `TimeInOverworld`, `IsBaby`, `CannotHunt`.
    Piglin {
        baby: bool,
        immune_to_zombification: bool,
        time_in_overworld: i32,
        cannot_hunt: bool,
        charging_crossbow: bool,
        dancing: bool,
    },
    /// `PiglinBrute` — only AbstractPiglin's immune flag (16) and
    /// save keys.
    PiglinBrute { immune_to_zombification: bool, time_in_overworld: i32 },
    /// `Hoglin` — Animal: AgeableMob 16-17, then
    /// `DATA_IMMUNE_TO_ZOMBIFICATION` (18). `TimeInOverworld` and
    /// `CannotBeHunted` are save-only fields.
    Hoglin { immune_to_zombification: bool, time_in_overworld: i32, cannot_be_hunted: bool },
    /// `Zoglin` — Monster with its own
    /// `DATA_BABY_ID` (16) and `IsBaby` save key.
    Zoglin { baby: bool },
    /// `Strider` — Animal: AgeableMob 16-17, then
    /// `DATA_BOOST_TIME` (18, int) and `DATA_SUFFOCATING` (19, bool).
    /// No save data beyond Animal (the saddle is equipment).
    Strider { boost_time: i32, boost_total: i32, boosting: bool, suffocating: bool },
    /// The whole equine rideable family. `AbstractHorse`
    /// carries the shared plain fields (`temper`,
    /// `playerJumpPendingScale`, `allowStandSliding`, the counters)
    /// over the shared synched `DATA_ID_FLAGS` byte:
    /// bit 2 tamed, bit 8 bred, bit 16 eating, bit 32 standing,
    /// bit 64 mouth-open. The `inventory` is `AbstractHorse.inventory`
    ///  — `getInventorySize` = `columns * 3`
    /// (`AbstractMountInventoryMenu.getInventorySize`,
    /// `AbstractMountInventoryMenu`), with the SADDLE and
    /// BODY equipment slots in `living.equipment` (the menu reads
    /// them via `createEquipmentSlotContainer`, `HorseInventoryMenu`).
    Horse {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        /// `AbstractHorse.playerJumpPendingScale` — the
        /// pending rider-jump scale (`PlayerRideableJumping`,
        /// `PlayerRideableJumping`).
        jump_pending: f32,
        /// SADDLE-slot item presence (`AbstractHorse.isSaddled`).
        // (The saddle lives in `living.equipment[SLOT_SADDLE]`; this
        //  comment documents why no separate field exists.)
        bred: bool,
        /// `Horse.DATA_ID_TYPE_VARIANT` (19, INT) — the packed
        /// `variant & 0xFF | markings << 8` (`Horse`).
        variant: i32,
    },
    /// `AbstractChestedHorse` — `DATA_ID_CHEST` (19,
    /// BOOL) on top of the horse flags. `getInventoryColumns` = 5
    /// when chested (`AbstractChestedHorse`).
    Donkey {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        chested: bool,
        /// `SimpleContainer` contents (`AbstractChestedHorse`
        /// saves them as the `Items` list of `ItemStackWithSlot`).
        items: Vec<ItemStack>,
    },
    /// `Mule` — donkey save format, mule sounds
    /// (`Mule`).
    Mule {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        chested: bool,
        items: Vec<ItemStack>,
    },
    /// `SkeletonHorse` — plain `AbstractHorse` (no own
    /// synched data). `trap`/`trap_time` are its plain fields
    /// (`SkeletonHorse`): a thunder trap horse springs
    /// `SkeletonTrapGoal` (see `mobs::skeleton_trap`) and decays
    /// after `TRAP_MAX_LIFE` ticks (`SkeletonHorse.aiStep`).
    SkeletonHorse {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        /// `SkeletonHorse.isTrap` (`SkeletonHorse`).
        trap: bool,
        /// `SkeletonHorse.trapTime` (`SkeletonHorse`).
        trap_time: i32,
    },
    /// `ZombieHorse` — plain `AbstractHorse`.
    ZombieHorse {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
    },
    /// `Llama` — `DATA_STRENGTH_ID` (20, INT) and
    /// `DATA_VARIANT_ID` (21, INT) on top of the chested-horse
    /// ids. `getInventoryColumns` = `hasChest() ? strength : 0`
    /// (`Llama`); `getMaxTemper` = 30.
    Llama {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        chested: bool,
        strength: i32,
        llama_variant: i32,
        items: Vec<ItemStack>,
    },
    /// `TraderLlama` — llama save format
    /// (`TraderLlama` extends `Llama`; `isTraderLlama` is a
    /// runtime-only override).
    TraderLlama {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        chested: bool,
        strength: i32,
        llama_variant: i32,
        items: Vec<ItemStack>,
    },
    /// `Camel` — `DASH` (19, BOOL) and
    /// `LAST_POSE_CHANGE_TICK` (20, LONG) on top of the horse ids;
    /// `dashCooldown` is a plain unsaved field. `createAttributes`
    /// (`Camel`) overrides MAX_HEALTH 32, speed
    /// 0.09, jump 0.42, step 1.5 on `createBaseHorseAttributes`.
    Camel {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        /// `RunAroundLikeCrazyGoal`'s own `adjustedTickDelay(50)`
        /// countdown (the goal's internal `tickDelay` —
        /// `RunAroundLikeCrazyGoal`).
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        dashing: bool,
        last_pose_change_tick: i64,
        dash_cooldown: i32,
    },
    /// `Villager` — `AgeableMob` 16/17, then
    /// `AbstractVillager.DATA_UNHAPPY_COUNTER` (18), `DATA_VILLAGER_DATA`
    /// (19, serializer 18) and `DATA_VILLAGER_DATA_FINALIZED` (20). The
    /// profession/type are registry names, `offers` is the persisted
    /// `MerchantOffers` list (`AbstractVillager`).
    Villager {
        profession: String,
        kind: String,
        level: i32,
        xp: i32,
        /// `Villager.foodLevel` (`Villager`), an `int` in memory; saved as a byte
        /// (`putByte("FoodLevel")`, `Villager`).
        food_level: i32,
        /// `AbstractVillager.inventory` (`SimpleContainer(8)`); see [`VillagerInventory`].
        inventory: VillagerInventory,
        unhappy: i32,
        finalized: bool,
        offers: MerchantOffers,
        /// `AbstractVillager.getOffers`' lazy-init flag
        /// (`AbstractVillager`): `offers == null` in vanilla —
        /// the first `getOffers()` fills the list from `updateTrades` (the
        /// profession's current-level `TradeSet`). A loaded `Offers` NBT
        /// compound sets it (`orElse(null)`).
        offers_init: bool,
        /// `Villager.addAdditionalSaveData`'s `LastRestock` (game time).
        last_restock: i64,
        /// `RestocksToday` (at most two per day).
        restocks_today: i32,
        /// The `JOB_SITE` brain memory (`MemoryModuleType.JOB_SITE`) —
        /// claimed by `AcquirePoi`, dropped by `Villager.releasePoi`
        /// (`Villager`) and NOT part of the villager's saved
        /// data (vanilla brain memories are transient; `AcquirePoi` claims a
        /// fresh site after load).
        job_site: Option<(i32, i32, i32)>,
        /// `AcquirePoi`'s `nextScheduledStart` — game time of the next
        /// job-site scan (`AcquirePoi` reschedules `20 + r(20)`
        /// ticks apart). Transient like `job_site`.
        next_job_site_scan: i64,
        /// `WorkAtPoi.lastCheck` (`WorkAtPoi`) — game time of
        /// the last work-step attempt; the step is throttled to one try per
        /// 300 game ticks behind a 50% roll. Transient (behavior state).
        last_work_check: i64,
        /// `Villager.lastRestockCheckDay` — the day counter of the
        /// last `shouldRestock` check (`Timelines.OVERWORLD_DAY` period
        /// count). Transient (not saved).
        last_restock_check_day: i64,
        /// The `HOME` brain memory — the claimed bed's head position
        /// (`VillagerGoalPackages` `AcquirePoi` on `PoiTypes.HOME`
        /// with the `validateBedPoi` filter). Transient like
        /// `job_site`; released by `Villager.releasePoi`
        /// (`Villager`).
        home: Option<(i32, i32, i32)>,
        /// The dimension key of the `HOME` memory's `GlobalPos` (`SleepInBed`).
        home_dimension: u8,
        /// The `MEETING_POINT` brain memory — the claimed bell
        /// (`VillagerGoalPackages`). Transient.
        meeting_point: Option<(i32, i32, i32)>,
        /// `AcquirePoi`'s `nextScheduledStart` for the HOME scan.
        next_home_scan: i64,
        /// `AcquirePoi`'s `nextScheduledStart` for the MEETING scan.
        next_meeting_scan: i64,
        /// `Villager.gossips` — persisted as the `Gossips` list
        /// (`Villager`; `GossipContainer.CODEC`).
        gossips: GossipContainer,
        /// `Villager.lastGossipDecayTime` (`Villager`).
        last_gossip_decay: i64,
        /// `Villager.lastGossipTime` (`Villager`).
        last_gossip_time: i64,
        /// `LivingEntity.sleeping` — the villager lies in its `home` bed
        /// (`SleepInBed`); the bed block's `occupied` property is
        /// kept in sync by the per-tick extra.
        sleeping: bool,
        /// The `LAST_SLEPT` / `LAST_WOKEN` memories (`SleepInBed`,
        /// `Villager.stopSleeping` `Villager`) — game times.
        last_slept: i64,
        last_woken: i64,
        /// `GOLEM_DETECTED_RECENTLY` (`GolemSensor`, TTL 599):
        /// absolute game time until which the memory lives; `0` = unset.
        golem_detected_until: i64,
        /// `VillagerMakeLove.birthTimestamp` (`VillagerMakeLove`) —
        /// the game time the love window ends and the birth runs.
        breed_birth_at: i64,
        /// `MemoryModuleType.POTENTIAL_JOB_SITE` (`VillagerGoalPackages`,
        /// `AcquirePoi`): the POI the villager has already taken
        /// a ticket on but not accepted yet. `AssignProfessionFromJobSite`
        /// (`AssignProfessionFromJobSite`) moves it into
        /// `JOB_SITE` only when the villager stands within 2.0 blocks of the
        /// site — or unconditionally for a structure spawn
        /// (`assignProfessionWhenSpawned`). A brain memory, so it is never
        /// saved: the ticket dies with the villager, exactly as in vanilla.
        potential_job_site: Option<(i32, i32, i32)>,
    },
    /// `WanderingTrader` — `AbstractVillager`
    /// (`DATA_UNHAPPY_COUNTER` 18, no villager data), `Offers` +
    /// `DespawnDelay` + `wander_target` in NBT; the trade sets are the three
    /// `wandering_trader/*` ones.
    WanderingTrader {
        offers: MerchantOffers,
        /// `AbstractVillager.getOffers`' lazy-init flag — like the villager,
        /// a wandering trader without an `Offers` tag generates its three
        /// `updateTrades` sets on first access.
        offers_init: bool,
        /// `DespawnDelay` — ticks until the trader discards itself.
        despawn_delay: i32,
        /// `WanderingTrader.wanderTarget` (`WanderingTrader`) — the
        /// `WanderToPositionGoal` destination the spawner sets to the
        /// reference position (`WanderingTraderSpawner`,
        /// `setWanderTarget`). `None` = no target (`getWanderTarget()` null).
        wander_target: Option<mc_data::math::BlockPos>,
        /// `AbstractVillager.inventory` (`SimpleContainer(8)`); see [`VillagerInventory`].
        /// A wandering trader picks nothing up (`canPickUpLoot` false), but
        /// `AbstractVillager.getSlot`/`InventoryCarrier` give it the same
        /// eight slots and `Inventory` NBT key (`AbstractVillager`).
        inventory: VillagerInventory,
    },
    /// `Vindicator` over `AbstractIllager`/`Raider`: `Raider`'s
    /// `DATA_IS_CELEBRATING` (16) plus the plain `isJohnny` flag
    /// (`Vindicator`, saved as `Johnny`).
    Vindicator { johnny: bool, raider: RaiderState },
    /// `Pillager` — `DATA_IS_CHARGING_CROSSBOW` (17; 16 is
    /// `Raider.IS_CELEBRATING`, `AbstractIllager` defines none). The 5-slot
    /// inventory is not modelled (documented omission), so its save keys are
    /// not written.
    Pillager { charging_crossbow: bool, raider: RaiderState },
    /// `Evoker` over `SpellcasterIllager`:
    /// `DATA_SPELL_CASTING_ID` (17, byte — the `IllagerSpell` id; 16 is
    /// `Raider.IS_CELEBRATING`) plus the plain `spellCastingTickCount`
    /// (saved as `SpellTicks`). `xpReward` is 10 (`Evoker`).
    Evoker { spell_casting_tick_count: i32, current_spell: u8, raider: RaiderState },
    /// `Illusioner` — same `SpellcasterIllager` state as the evoker;
    /// the mirror illusions are client-side (`aiStep`).
    Illusioner { spell_casting_tick_count: i32, current_spell: u8, raider: RaiderState },
    /// `Vex` — `DATA_FLAGS_ID` (16, byte; bit 0 =
    /// `isCharging`). `boundOrigin`, `hasLimitedLife` and `limitedLifeTicks` are
    /// plain fields. The owner is an `EntityReference` (`Vex`):
    /// `owner` is the live entity id, resolved from `owner_uuid` (the saved
    /// `owner` UUID, `Vex`) by `illager::resolve_vex_owner`.
    Vex {
        charging: bool,
        bound_origin: Option<mc_data::math::BlockPos>,
        has_limited_life: bool,
        limited_life_ticks: i32,
        owner: Option<i32>,
        owner_uuid: Option<Uuid>,
    },
    /// `Guardian` — `DATA_ID_MOVING` (16, bool) and
    /// `DATA_ID_ATTACK_TARGET` (17, int; 0 = none). Monster: no AgeableMob
    /// ids. `xpReward` is 10 (`Guardian`).
    Guardian { moving: bool, attack_target: i32 },
    /// `ElderGuardian` — same synched state as `Guardian` (no own ids).
    ElderGuardian { moving: bool, attack_target: i32 },
    /// `Shulker` — `DATA_ATTACH_FACE_ID` (16, direction),
    /// `DATA_PEEK_ID` (17, byte) and `DATA_COLOR_ID` (18, byte; 16 = no
    /// dye). `currentPeekAmount`/`currentPeekAmountO` are plain client+server
    /// fields kept here as `peek_amount`.
    Shulker { attach_face: u8, peek: u8, color: u8, peek_amount: f32 },
    /// `SnowGolem` — `DATA_PUMPKIN_ID` (16, byte; bit 4 =
    /// pumpkin).
    SnowGolem { pumpkin: bool },
    /// `IronGolem` — `DATA_FLAGS_ID` (16, byte; bit 0
    /// `PLAYER_CREATED`), the plain `attackAnimationTick`/`offerFlowerTick`
    /// counters (saved only as the golem's persistent anger is not
    /// part of the counters) and `NeutralMob`'s persistent anger end time
    /// (`AngerTime`).
    IronGolem {
        player_created: bool,
        attack_animation_tick: i32,
        offer_flower_tick: i32,
        anger_end_time: i64,
        /// `NeutralMob.getPersistentAngerTarget()` (`NeutralMob`) as a live entity id.
        anger_target: Option<i32>,
        /// `angry_at` (`NeutralMob`): the persistent anger target's UUID, saved and resolved back to a live id on
        /// a load (`NeutralMob.readPersistentAngerSaveData`).
        angry_at: Option<Uuid>,
    },
    /// `WitherBoss` — `DATA_TARGET_A/B/C` (16-18, INT;
    /// the three heads' attack targets) and `DATA_ID_INV` (19, INT; the
    /// spawn invulnerability countdown). The plain (unsaved)
    /// `nextHeadUpdate`/`idleHeadUpdates`/`destroyBlocksTick` counters
    ///  ride along; `bossEvent` state lives on the server, not in
    /// the variant.
    Wither {
        target_a: i32,
        target_b: i32,
        target_c: i32,
        invulnerable_ticks: i32,
        /// `nextHeadUpdate[2]` — per-head shot countdowns.
        next_head_update: [i32; 2],
        /// `idleHeadUpdates[2]` — per-head idle-shot counters.
        idle_head_updates: [i32; 2],
        /// `destroyBlocksTick`.
        destroy_blocks_tick: i32,
        /// `nextHeadUpdate` slot for the main head's `RangedAttackGoal`
        /// shot (folded into the step; the goal itself is interval 40).
        main_head_update: i32,
    },
    /// `Ravager` — Raider's `IS_CELEBRATING` (16) plus the
    /// plain `attackTick`/`stunnedTick`/`roarTick` trip (`AttackTick`,
    /// `StunTick`, `RoarTick`).
    Ravager {
        attack_tick: i32,
        stunned_tick: i32,
        roar_tick: i32,
        raider: RaiderState,
    },
    /// `Warden` — `CLIENT_ANGER_LEVEL` (16, INT) and
    /// the `AngerManagement`/vibration-listener save pair. The port keeps the
    /// active anger value + its end time (the `anger` codec's observable
    /// fields); the vibration listener keeps only the pending queue (see
    /// `gameplay::mobs::warden`).
    Warden {
        client_anger_level: i32,
        /// `AngerManagement` (`Warden`) — the suspect anger
        /// table, persisted as the `anger` codec compound
        /// (`{suspects: [{uuid, anger}]}`).
        anger: crate::anger_management::AngerManagement,
        /// `DATA_POSE` (`Warden`) — the behaviour poses
        /// (`Pose.EMERGING`/`DIGGING`/`ROARING`/`SNIFFING`, `Pose`);
        /// STANDING between them. Transient behaviour state, like vanilla's
        /// unsaved pose for these animations.
        pose: i32,
        /// `Warden.vibrationData` (`Warden`): the listener's `VibrationSystem.Data`, saved as
        /// the `listener` node with its queued vibration (`warden::pre_tick` drives it).
        vibration: beichen_world::vibration::VibrationData,
    },
    /// `Breeze` — no synched data of its own (the animation states
    /// are client-only), no saved data. The brain's jump/shoot state is live
    /// AI state, not persisted.
    Breeze {
        /// The `Shoot` behavior's charge countdown (`Breeze.Shoot`:
        /// `SHOOT_INITIAL_DELAY_TICKS` 15 + 1 + recover 4; plain, unsaved).
        charge_ticks: i32,
        /// `BREEZE_SHOOT_COOLDOWN` (10 ticks; plain, unsaved).
        cooldown: i32,
        /// `LongJump` memories and the jump pose (`BreezeAi` FIGHT activity).
        jump: BreezeJump,
    },
    /// `Bee` — `DATA_FLAGS_ID` (16, byte) and
    /// `DATA_ANGER_END_TIME` (17, long) plus the plain
    /// `hasNectar`/`hasStung`/`ticksWithoutNectarSinceExitingHive`/
    /// `stayOutOfHiveCountdown`/`numCropsGrownSincePollination` fields
    /// (`HasNectar`, `HasStung`, `TicksSincePollination`,
    /// `CannotEnterHiveTicks`, `CropsGrownSincePollination`).
    Bee {
        has_nectar: bool,
        has_stung: bool,
        ticks_since_pollination: i32,
        cannot_enter_hive_ticks: i32,
        crops_grown_since_pollination: i32,
        /// `timeSinceSting` (`Bee`): the plain, unsaved countdown a stung bee runs to its
        /// death (`Bee.customServerAiStep`, `Bee`). Zero on a fresh or loaded bee.
        time_since_sting: i32,
        /// `isRolling()` (`Bee`, `setRolling` in `Bee.aiStep`): the angry dive at a
        /// target within two blocks. `DATA_FLAGS_ID` bit 1; plain, unsaved state.
        rolling: bool,
        anger_end_time: i64,
        /// `NeutralMob.persistentAngerTarget` as a live entity id (`Bee.setTarget`,
        /// `BeehiveBlock.angerNearbyBees`). Resolved from `angry_at` after a load.
        anger_target: Option<i32>,
        /// `angry_at` (`NeutralMob`): the persistent anger target's UUID, saved.
        angry_at: Option<Uuid>,
        /// `hive_pos` (`Bee`) — the nest the bee tries to return to.
        hive_pos: Option<mc_data::math::BlockPos>,
        /// `flower_pos` (`Bee`).
        flower_pos: Option<mc_data::math::BlockPos>,
        /// `remainingCooldownBeforeLocatingNewHive` (`Bee`): ticks before the bee looks for a
        /// hive again. Set to 200 by `dropHive` and by `BeeLocateHiveGoal.start`. Not saved.
        locate_hive_cooldown: i32,
        /// `BeeGoToHiveGoal.blacklistedTargets` (`Bee`): the last three hives the bee gave up
        /// on, which `BeeLocateHiveGoal` skips while another hive has room. Not saved.
        hive_blacklist: Vec<mc_data::math::BlockPos>,
        /// `remainingCooldownBeforeLocatingNewFlower` (`Bee`): ticks before the bee looks for a
        /// flower again (`BeePollinateGoal.canBeeUse`). Not saved.
        flower_cooldown: i32,
    },
    /// `Allay` — `DATA_DANCING` (16, BOOL) and
    /// `DATA_CAN_DUPLICATE` (17, BOOL) plus the plain `duplicationCooldown`
    /// (`DuplicationCooldown`).
    Allay {
        dancing: bool,
        can_duplicate: bool,
        duplication_cooldown: i64,
        /// `LIKED_PLAYER` (`Allay.mobInteract`, `Allay`): the uuid of the
        /// player the allay took an item from. Plain state, not saved (vanilla keeps
        /// it in the brain's NBT).
        liked_player: Option<uuid::Uuid>,
        /// `LIKED_NOTEBLOCK_POSITION` (`AllayAi.hearNoteblock`, `AllayAi`):
        /// the level and cell of the note block the allay liked. Plain state.
        liked_noteblock: Option<(beichen_world::level::LevelId, mc_data::math::BlockPos)>,
        /// `LIKED_NOTEBLOCK_COOLDOWN_TICKS` (600 after hearing the liked note block).
        liked_noteblock_cooldown: Option<i32>,
        /// `ITEM_PICKUP_COOLDOWN_TICKS` (60 after a throw, `GoAndGiveItemsToTarget`).
        item_pickup_cooldown: Option<i32>,
        /// `Allay.jukeboxPos` — the jukebox the allay dances for (`setJukeboxPlaying`).
        jukebox_pos: Option<mc_data::math::BlockPos>,
        /// `Allay.vibrationData` — the allay's `VibrationSystem.Data`.
        vibration: beichen_world::vibration::VibrationData,
        /// `Allay.inventory` (`SimpleContainer(1)`, `Allay`): the items the allay collects, which it
        /// delivers and drops. The given item is the main-hand equipment, not this container.
        inventory: VillagerInventory,
    },
    /// `Sniffer` — `DATA_STATE` (16, the `Sniffer.State`
    /// enum ordinal) and `DATA_DROP_SEED_AT_TICK` (17, INT). The brain's
    /// exploring/digging/rising memories are live AI state.
    Sniffer {
        state: i32,
        drop_seed_at_tick: i32,
        /// Ticks spent in the current `Sniffer.State` (plain, unsaved).
        state_timer: i32,
        /// The rolled length of the current timed state (`Behavior.tryStart`
        /// draws `min + nextInt(max + 1 - min)`, `Behavior`).
        state_duration: i32,
        /// `SNIFF_COOLDOWN` ticks left (`SnifferAi`: 9600 after
        /// a dig that ran to its timeout). While non-zero no new sniff starts.
        sniff_cooldown: i32,
        /// `SNIFFER_HAPPY` (`SnifferAi.FinishedDigging.stop`): set once a dig
        /// completes, consumed by `FeelingHappy`.
        happy: bool,
        /// `SNIFFER_SNIFFING_TARGET` — the dig cell the sniffer walks to.
        sniffing_target: Option<mc_data::math::BlockPos>,
        /// `SNIFFER_EXPLORED_POSITIONS` (`Sniffer`), newest
        /// first, capped at 20. Plain memory (vanilla keeps it in the brain).
        explored: Vec<mc_data::math::BlockPos>,
    },
    /// `Tadpole` — an `AbstractFish` (so `FROM_BUCKET` 16)
    /// that is also an `AgeableMob`: `DATA_BABY_ID`/`AGE_LOCKED` sit at 17/18
    /// and `Age`/`AgeLocked` save keys are re-written explicitly
    /// (`Tadpole`). `Frog`-growth target is picked on age-up.
    Tadpole { from_bucket: bool },
    /// `Creaking` — synched `CAN_MOVE` (16),
    /// `IS_ACTIVE` (17), `IS_TEARING_DOWN` (18) and `HOME_POS` (19, optional
    /// block pos); `home_pos` (the creaking-heart cell) is saved, the
    /// animation counters are plain.
    Creaking {
        home_pos: Option<mc_data::math::BlockPos>,
        can_move: bool,
        is_active: bool,
        is_tearing_down: bool,
        /// `invulnerabilityAnimationRemainingTicks` (plain, unsaved).
        invulnerability_ticks: i32,
        /// `attackAnimationRemainingTicks` (plain, unsaved).
        attack_ticks: i32,
    },
    /// `CopperGolem` — `DATA_WEATHER_STATE` (16, the
    /// `WeatheringCopper.WeatherState` ordinal: 0 unaffected … 3 oxidized) and
    /// `DATA_WEATHER_STATE`-followed `COPPER_GOLEM_STATE` (17, the
    /// `CopperGolemState` ordinal); the plain `nextWeatheringTick`
    /// (`next_weather_age`).
    CopperGolem {
        weather_state: u8,
        state: u8,
        next_weathering_tick: i64,
        /// `openedChestPos` (`CopperGolem`): the chest the golem holds
        /// open during an interaction; cleared on travel and after the close.
        opened_chest_pos: Option<mc_data::math::BlockPos>,
        /// `TRANSPORT_ITEMS_COOLDOWN_TICKS` (`TransportItemsBetweenContainers:
        /// IDLE_COOLDOWN` = 140): the countdown after no target was found.
        transport_cooldown: i32,
        /// `VISITED_BLOCK_POSITIONS` (`TransportItemsBetweenContainers:
        /// MAX_VISITED_POSITIONS` 10) with the game time each was visited, for
        /// the 6000-tick memory expiry (`VISITED_POSITIONS_MEMORY_TIME`).
        visited: Vec<(mc_data::math::BlockPos, i64)>,
        /// `UNREACHABLE_TRANSPORT_BLOCK_POSITIONS` (`MAX_UNREACHABLE_POSITIONS`
        /// 50), same expiry as `visited`.
        unreachable: Vec<(mc_data::math::BlockPos, i64)>,
        /// The current `TransportItemTarget` chest, if any.
        transport_target: Option<mc_data::math::BlockPos>,
        /// `TransportItemState` (0 TRAVELLING, 1 QUEUING, 2 INTERACTING).
        transport_phase: u8,
        /// `ContainerInteractionState` (0 none, 1 PICKUP_ITEM, 2 PICKUP_NO_ITEM,
        /// 3 PLACE_ITEM, 4 PLACE_NO_ITEM).
        interaction: u8,
        /// `ticksSinceReachingTarget`.
        ticks_since_reaching: i32,
        /// `DOORS_TO_CLOSE` (`InteractWithDoor`, `CopperGolemAi`); empty is no memory.
        /// Transient, like the brain memories.
        doors_to_close: Vec<mc_ai::brain::GlobalPos>,
        /// `InteractWithDoor`'s `lastCheckedNode`/`remainingCooldown`. Transient.
        door_state: mc_ai::brain::InteractWithDoorState,
    },
    /// `CamelHusk` — `Camel`'s synched ids with husk behaviour: never a
    /// baby (`isBaby` false), never breeding, `removeWhenFarAway` true, and
    /// `interact` pins `PersistenceRequired`.
    CamelHusk {
        tame: bool,
        owner: Option<Uuid>,
        temper: i32,
        eating: bool,
        standing: bool,
        mouth_open: bool,
        allow_stand_sliding: bool,
        stand_counter: i32,
        taming_counter: i32,
        gallop_sound_counter: i32,
        jump_pending: f32,
        bred: bool,
        dashing: bool,
        last_pose_change_tick: i64,
        dash_cooldown: i32,
    },
    /// `Parched` — `AbstractSkeleton` with MAX_HEALTH 16; no synched
    /// data beyond the skeleton family. Its arrows carry weakness 600
    /// (`Parched.getArrow`).
    Parched,
    /// `Giant` — a plain `Monster` (no synched data, no save data).
    /// MAX_HEALTH 100 / MOVEMENT_SPEED 0.5 / ATTACK_DAMAGE 50 /
    /// CAMERA_DISTANCE 16.
    Giant,
    /// `AbstractNautilus` and `ZombieNautilus:
    /// 43-52,122-136` — the rideable nautilus; the zombie variant adds
    /// `DATA_VARIANT_ID` (16, holder) on top of the base (no own ids).
    /// `tame`/`owner` are `TamableAnimal`'s save pair (the metadata flags are
    /// 18/19 under the `Animal` ids).
    /// `AbstractNautilus.DASH` (synched BOOLEAN, index 20) and the plain
    /// `dashCooldown` (`AbstractNautilus`, not saved).
    Nautilus { tame: bool, owner: Option<Uuid>, dash: NautilusDash },
    ZombieNautilus { variant: Option<String>, dash: NautilusDash },
}

/// `Squid`'s server-side body state (`Squid`): the tentacle cycle, the
/// body-rotation eases and the `movementVector` the random-move and flee goals write.
/// None of it is synched; `GlowSquid` inherits the same fields (`GlowSquid`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SquidMotion {
    pub x_body_rot: f32,
    pub x_body_rot_o: f32,
    pub z_body_rot: f32,
    pub z_body_rot_o: f32,
    /// `LivingEntity.yBodyRotO` as the ink spray reads it (`Squid.rotateVector`,
    /// `Squid`): the yaw at the start of the tail.
    pub y_body_rot_o: f32,
    pub tentacle_movement: f32,
    pub old_tentacle_movement: f32,
    pub tentacle_angle: f32,
    pub old_tentacle_angle: f32,
    /// `tentacleSpeed`. `-1.0` means the constructor's draw
    /// (`Squid`, `1 / (nextFloat() + 1) * 0.2`) is still pending: the
    /// constructor has no entity RNG (as the armadillo's `scuteTime`), so the
    /// first tick draws it.
    pub tentacle_speed: f32,
    pub rotate_speed: f32,
    /// `Squid.movementVector` (`Squid`).
    pub movement_vector: mc_data::math::Vec3,
}

impl SquidMotion {
    /// `Squid`'s field initialisers: every float `0`, `movementVector = Vec3.ZERO`,
    /// `tentacleSpeed` drawn later (see [`SquidMotion::tentacle_speed`]).
    pub const fn new() -> Self {
        Self {
            x_body_rot: 0.0,
            x_body_rot_o: 0.0,
            z_body_rot: 0.0,
            z_body_rot_o: 0.0,
            y_body_rot_o: 0.0,
            tentacle_movement: 0.0,
            old_tentacle_movement: 0.0,
            tentacle_angle: 0.0,
            old_tentacle_angle: 0.0,
            tentacle_speed: -1.0,
            rotate_speed: 0.0,
            movement_vector: mc_data::math::Vec3::ZERO,
        }
    }
}

/// `AbstractNautilus`'s dash state: the synched `DASH` flag and the plain
/// `dashCooldown` countdown (`AbstractNautilus`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NautilusDash {
    pub dashing: bool,
    pub cooldown: i32,
}

/// `Raider` + `PatrollingMonster` — the state the four
/// illagers share: the raid bookkeeping (no raids are ported, so `wave` and
/// `can_join_raid` are carried for save round-trips only), the celebration
/// flag (`Raider.DATA_IS_CELEBRATING`, metadata 16) and the patrol fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RaiderState {
    /// `Raider.wave` (`Raider`).
    pub wave: i32,
    /// `Raider.canJoinRaid` (`Raider`).
    pub can_join_raid: bool,
    /// The `RaidId` this raider belongs to (vanilla keeps a `Raid` reference;
    /// the port stores the saved-data id, resolved by the raid module).
    pub raid_id: Option<i32>,
    /// `Raider.ticksOutsideRaid` (`Raider`).
    pub ticks_outside_raid: i32,
    /// `Raider.IS_CELEBRATING` (`Raider`) — metadata 16.
    pub celebrating: bool,
    /// `PatrollingMonster.patrolTarget` (`PatrollingMonster`).
    pub patrol_target: Option<mc_data::math::BlockPos>,
    /// `PatrollingMonster.patrolLeader`.
    pub patrol_leader: bool,
    /// `PatrollingMonster.patrolling`.
    pub patrolling: bool,
}

impl Default for RaiderState {
    fn default() -> Self {
        Self {
            wave: 0,
            can_join_raid: false,
            raid_id: None,
            ticks_outside_raid: 0,
            celebrating: false,
            patrol_target: None,
            patrol_leader: false,
            patrolling: false,
        }
    }
}

impl MobVariant {
    /// `Zombie.isBaby()` (`Zombie`) — true for the baby
    /// zombie-family variants (`Zombie`, `Husk`, `Drowned`, `ZombieVillager`
    /// and `ZombifiedPiglin`), which all scale to `Zombie.BABY_DIMENSIONS`
    /// (`Zombie`: `EntityDimensions.scalable(0.49F, 0.98F)`); false
    /// for everything else.
    pub fn is_baby(&self) -> bool {
        match self {
            MobVariant::Zombie { baby, .. }
            | MobVariant::Husk { baby }
            | MobVariant::Drowned { baby }
            | MobVariant::ZombieVillager { baby, .. }
            | MobVariant::ZombifiedPiglin { baby, .. }
            // `Piglin.BABY_DIMENSIONS` = `scalable(0.49F, 0.98F)`
            // (`Piglin`) — the zombie baby box. Zoglin's
            // baby is NOT here: it carries its own synched flag and
            // `Zoglin.BABY_DIMENSIONS` (`Zoglin`).
            | MobVariant::Piglin { baby, .. } => *baby,
            _ => false,
        }
    }
}

/// `VariantUtils.TAG_VARIANT` — the NBT key holding a variant's registry id
/// (`VariantUtils`).
pub const VARIANT_TAG: &str = "variant";
/// `Cow`/`Pig` sound-variant key (`Cow`, `Pig`).
pub const SOUND_VARIANT_TAG: &str = "sound_variant";

/// Pre-resolved `AttributeMap` indices for the attributes the mob body sync
/// (`gameplay::mobs::sync_mob_body`) reads per mob per tick —
/// `movement_speed`, `follow_range`, `flying_speed`, `step_height`.
/// Each slot is an `instances` index, or `u8::MAX` when the type's
/// `createAttributes` never added the attribute (readers fall back to the
/// registry default). Filled once at construction by [`AttrIdx::from_map`];
/// every read re-validates the definition (`AttributeMap::value_at_now`), so
/// a stale slot degrades to the name scan instead of a wrong value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttrIdx {
    movement_speed: u8,
    follow_range: u8,
    flying_speed: u8,
    step_height: u8,
    gravity: u8,
    jump_strength: u8,
    water_movement_efficiency: u8,
    friction_modifier: u8,
    air_drag_modifier: u8,
}

impl AttrIdx {
    /// Resolve the hot-path attribute indices for a freshly built `AttributeMap`
    /// (called from the mob constructor, before the map is stored).
    pub fn from_map(attrs: &AttributeMap) -> Self {
        Self {
            movement_speed: idx_or_none(attrs, &attr::MOVEMENT_SPEED),
            follow_range: idx_or_none(attrs, &attr::FOLLOW_RANGE),
            flying_speed: idx_or_none(attrs, &attr::FLYING_SPEED),
            step_height: idx_or_none(attrs, &attr::STEP_HEIGHT),
            gravity: idx_or_none(attrs, &attr::GRAVITY),
            jump_strength: idx_or_none(attrs, &attr::JUMP_STRENGTH),
            water_movement_efficiency: idx_or_none(attrs, &attr::WATER_MOVEMENT_EFFICIENCY),
            friction_modifier: idx_or_none(attrs, &attr::FRICTION_MODIFIER),
            air_drag_modifier: idx_or_none(attrs, &attr::AIR_DRAG_MODIFIER),
        }
    }

    /// `AttributeMap::value_now("movement_speed")` through the cached index.
    #[inline]
    pub fn movement_speed(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.movement_speed, &attr::MOVEMENT_SPEED)
    }

    /// `AttributeMap::value_now("follow_range")` through the cached index.
    #[inline]
    pub fn follow_range(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.follow_range, &attr::FOLLOW_RANGE)
    }

    /// `AttributeMap::value_now("flying_speed")` through the cached index.
    #[inline]
    pub fn flying_speed(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.flying_speed, &attr::FLYING_SPEED)
    }

    /// `AttributeMap::value_now("step_height")` through the cached index.
    #[inline]
    pub fn step_height(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.step_height, &attr::STEP_HEIGHT)
    }

    /// `AttributeMap::value_now("gravity")` through the cached index.
    #[inline]
    pub fn gravity(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.gravity, &attr::GRAVITY)
    }

    /// `AttributeMap::value_now("jump_strength")` through the cached index.
    #[inline]
    pub fn jump_strength(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.jump_strength, &attr::JUMP_STRENGTH)
    }

    /// `AttributeMap::value_now("water_movement_efficiency")` through the cached index.
    #[inline]
    pub fn water_movement_efficiency(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.water_movement_efficiency, &attr::WATER_MOVEMENT_EFFICIENCY)
    }

    /// `AttributeMap::value_now("friction_modifier")` through the cached index.
    #[inline]
    pub fn friction_modifier(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.friction_modifier, &attr::FRICTION_MODIFIER)
    }

    /// `AttributeMap::value_now("air_drag_modifier")` through the cached index.
    #[inline]
    pub fn air_drag_modifier(&self, attrs: &AttributeMap) -> f64 {
        read_attr(attrs, self.air_drag_modifier, &attr::AIR_DRAG_MODIFIER)
    }
}

/// Index of a definition-less attribute — the `u8::MAX` sentinel.
fn idx_or_none(attrs: &AttributeMap, def: &'static attr::AttributeDef) -> u8 {
    match attrs.index_of_now(def) {
        Some(i) if i <= u8::MAX as usize => i as u8,
        _ => u8::MAX,
    }
}

/// Read through a cached slot, degrading to the definition read (or the registry
/// default) when the slot is unset or the map was rebuilt.
fn read_attr(attrs: &AttributeMap, idx: u8, def: &'static attr::AttributeDef) -> f64 {
    if idx != u8::MAX {
        if let Some(v) = attrs.value_at_now(idx as usize, def) {
            return v;
        }
    }
    attrs.value_of_now(def)
}

/// `Fox.addTrustedEntity` (`Fox`): the first empty slot takes the player, and once slot 0 is taken
/// the player overwrites slot 1 (`DATA_TRUSTED_ID_1`).
pub fn fox_add_trusted(trusted: &mut [Option<Uuid>; 2], uuid: Uuid) {
    if trusted[0].is_some() {
        trusted[1] = Some(uuid);
    } else {
        trusted[0] = Some(uuid);
    }
}

/// One mob (`Mob` = `LivingEntity` + AI + type variant).
pub struct MobData {
    pub living: LivingState,
    pub ai: mc_ai::MobAi,
    /// `LivingEntity.combatTracker` (`LivingEntity`) — lazily built on
    /// the first recorded hit.
    pub combat: Option<mc_rules::combat_tracker::CombatTracker>,
    /// `Entity.lastClimbablePos` — `FallLocation.getCurrentFallLocation`.
    pub last_climbable: Option<mc_data::math::BlockPos>,
    pub variant: MobVariant,
    /// Cached `type_id()`, filled on first use (`u16::MAX` = not yet). The variant's
    /// entity type is fixed at spawn; code that changes a mob's type must reset this.
    type_id_cache: std::sync::atomic::AtomicU16,
    /// Pre-resolved attribute indices for the per-tick body sync (the
    /// string-keyed `AttributeMap` lookup was ~4 × 21 string compares per
    /// mob per tick). Filled at construction; reads re-validate.
    pub attr_idx: AttrIdx,
    /// `Mob.persistenceRequired` (`Mob`) — blocks `checkDespawn`.
    pub persistence_required: bool,
    /// `Mob.ambientSoundTime` (`Mob`) — the ambient-sound roll's
    /// counter (`Mob.baseTick`): `nextInt(1000) < counter` fires
    /// the type's ambient sound and resets the counter to `-interval`.
    pub ambient_sound_time: i32,
    /// `AbstractHorse.gallopSoundCounter` (`AbstractHorse`) — the steps of a horse with a passenger that can
    /// gallop, counted in `playStepSound`. Only horses have it; other mobs leave it at 0.
    pub gallop_sound_counter: i32,
    /// `Entity.crystalSoundIntensity` (`Entity`): the amethyst step chime's loudness, decayed between chimes.
    pub crystal_sound_intensity: f32,
    /// `Entity.lastCrystalSoundPlayTick` (`Entity`): the tick of the last amethyst step chime.
    pub last_crystal_sound_tick: i32,
    /// `Mob.noActionTime` (`Mob`) — despawn grace counter.
    pub no_action_time: i32,
    /// The 26.3 `ConversionTracker`'s two plain counters
    /// (`ConversionTracker`):
    /// `affliction_time` is `afflictionTime` (`InWaterTime`/`FreezingTime`,
    /// `-1` outside the afflicting block) and `conversion_time` is
    /// `conversionTime` (`DrownedConversionTime`/`StrayConversionTime`, `-1`
    /// when not converting). `ConversionTracker` is a generic helper shared by
    /// `Zombie` (`Zombie`) and `Skeleton` (`Skeleton`);
    /// the port keeps one pair per mob because a mob owns at most one tracker.
    pub affliction_time: i32,
    pub conversion_time: i32,
    /// The tracker's synched flag (`ConversionTracker.isConverting`,
    /// `ConversionTracker`): mirrors `DATA_DROWNED_CONVERSION_ID`
    /// on a zombie and `DATA_STRAY_CONVERSION_ID` on a skeleton, and is what
    /// `setConverting` writes both to.
    pub converting: bool,
    /// `LivingEntity.noJumpDelay` (`LivingEntity`; decremented in
    /// `aiStep`, set to 10 by `jumpFromGround`) —
    /// gates repeat jumps.
    pub no_jump_delay: i32,
    /// Paper `Entity.activatedTick` (ActivationRange 2.0): the server tick
    /// until which the entity is active. Vanilla-only profiles never read
    /// it. Java initializes to `Integer.MIN_VALUE`; the port uses the same
    /// value so the `(now - activatedTick - 1) % 20 == 0` cadence never
    /// fires early.
    pub activated_tick: i64,
    /// Paper `Entity.activatedImmunityTick` (`0005-Entity-Activation-Range-2.0.patch`'s
    /// `Entity` hunk) — stamped by piston pushes and hopper carts
    /// (`immunize()`), read by `checkEntityImmunities` → 1 tick of immunity.
    pub activated_immunity_tick: i64,
    /// Paper `Entity.defaultActivationState` — true when the category's
    /// activation range is `<= 0` (never sleep). Computed on the first EAR
    /// pass; the knob set is constant for the server's lifetime.
    pub default_activation_state: bool,
    /// Paper `Entity.isTemporarilyActive` — the probe tick of an otherwise
    /// inactive entity (the entity still ticks that tick).
    pub is_temporarily_active: bool,
    /// The tick (`Server.tick_count`) this mob's `checkIfActive` decision was
    /// last resolved for, and the decision. A passenger's tick and its root
    /// vehicle's tick both read the root's decision, so the 1-in-20 probe
    /// (and its `checkEntityImmunities` side effects) runs once per tick.
    pub ear_checked_tick: i64,
    pub ear_checked_active: bool,
    /// `Mob.canPickUpLoot` (`Mob`; plain field, saved as
    /// `CanPickUpLoot`, not synched) — set by `finalizeSpawn`
    /// (`Zombie`, `AbstractSkeleton`:
    /// `random.nextFloat() < 0.55F * special`).
    pub can_pick_up_loot: bool,
    /// `Mob.leftHanded` (`Mob`).
    pub left_handed: bool,
    /// `Mob.isNoAi` (`Mob`) — the `NoAI` flag.
    pub no_ai: bool,
    /// `Mob.lootTable` (`Mob`) — the `DeathLootTable` override of the death roll (`Mob.getLootTable`,
    /// `Mob`), cleared once that roll has run (`Mob.dropFromLootTable`, `Mob`).
    pub death_loot_table: Option<String>,
    /// `Mob.lootTableSeed` (`Mob`) — the `DeathLootTableSeed` of the death roll (`LivingEntity`).
    pub death_loot_table_seed: i64,
    /// `AgeableMob.age` (`AgeableMob`) — negative = baby.
    pub age: i32,
    /// `AgeableMob.forcedAge` (`AgeableMob`).
    pub forced_age: i32,
    /// `AgeableMob.ageLocked` (`AgeableMob`).
    pub age_locked: bool,
    /// `AgeableMob.forcedAgeTimer` (`AgeableMob`, 26.3) — the
    /// 40-tick happy-villager particle window a forced `ageUp` opens.
    /// Server-only state (the client derives its own), not saved.
    pub forced_age_timer: i32,
    /// `AgeableMob.ageLockParticleTimer` (`AgeableMob`, 26.3) — the
    /// pause/reset mob-growth particle countdown. Server-only, not saved.
    pub age_lock_particle_timer: i32,
    /// `Animal.inLove` (`Animal`) — breed cooldown (0 = not in love).
    pub in_love: i32,
    /// `Animal.loveCause` (`Animal`, an `EntityReference` to the feeding player,
    /// ) — `finalizeSpawnChildFromBreeding` reads it for `BRED_ANIMALS`.
    pub love_cause: Option<uuid::Uuid>,
    /// `Creeper.droppedSkulls` (`Creeper`) — the charged-creeper
    /// head drop fires once per creeper (`killedEntity`).
    pub dropped_skulls: bool,
    /// `Entity.horizontalCollision` (`Entity`, written by every
    /// `move`) — persists from the end of one tick's move into the next
    /// tick's `aiStep`/goal pass (`Spider.tick`'s climb flag, the
    /// `LeapAtTargetGoal`/`DoorInteractGoal` gates).
    pub horizontal_collision: bool,
    /// `Mob.leashData` (`Mob`) — `Leashable` state; `None` = never
    /// leashed. The `leash` NBT node round-trips it
    /// (`Leashable`).
    pub leash: Option<crate::entity::leash::LeashData>,
}

impl MobData {
    /// `EntityType` registry name.
    pub fn type_name(&self) -> &'static str {
        match self.variant {
            MobVariant::Zombie { .. } => "minecraft:zombie",
            MobVariant::Husk { .. } => "minecraft:husk",
            MobVariant::Drowned { .. } => "minecraft:drowned",
            MobVariant::ZombieVillager { .. } => "minecraft:zombie_villager",
            MobVariant::ZombifiedPiglin { .. } => "minecraft:zombified_piglin",
            MobVariant::Skeleton => "minecraft:skeleton",
            MobVariant::Stray => "minecraft:stray",
            MobVariant::Bogged { .. } => "minecraft:bogged",
            MobVariant::WitherSkeleton => "minecraft:wither_skeleton",
            MobVariant::Creeper { .. } => "minecraft:creeper",
            MobVariant::Slime { .. } => "minecraft:slime",
            MobVariant::Sheep { .. } => "minecraft:sheep",
            MobVariant::Cow { .. } => "minecraft:cow",
            MobVariant::Mooshroom { .. } => "minecraft:mooshroom",
            MobVariant::Pig { .. } => "minecraft:pig",
            MobVariant::Spider { .. } => "minecraft:spider",
            MobVariant::CaveSpider { .. } => "minecraft:cave_spider",
            MobVariant::Enderman { .. } => "minecraft:enderman",
            MobVariant::Witch { .. } => "minecraft:witch",
            MobVariant::MagmaCube { .. } => "minecraft:magma_cube",
            MobVariant::SulfurCube { .. } => "minecraft:sulfur_cube",
            MobVariant::Silverfish => "minecraft:silverfish",
            MobVariant::Endermite { .. } => "minecraft:endermite",
            MobVariant::Phantom { .. } => "minecraft:phantom",
            MobVariant::Chicken { .. } => "minecraft:chicken",
            MobVariant::Rabbit { .. } => "minecraft:rabbit",
            MobVariant::Wolf { .. } => "minecraft:wolf",
            MobVariant::Cat { .. } => "minecraft:cat",
            MobVariant::Ocelot { .. } => "minecraft:ocelot",
            MobVariant::Fox { .. } => "minecraft:fox",
            MobVariant::Parrot { .. } => "minecraft:parrot",
            MobVariant::Bat { .. } => "minecraft:bat",
            MobVariant::Goat { .. } => "minecraft:goat",
            MobVariant::Frog { .. } => "minecraft:frog",
            MobVariant::Axolotl { .. } => "minecraft:axolotl",
            MobVariant::Armadillo { .. } => "minecraft:armadillo",
            MobVariant::Turtle { .. } => "minecraft:turtle",
            MobVariant::PolarBear { .. } => "minecraft:polar_bear",
            MobVariant::Panda { .. } => "minecraft:panda",
            MobVariant::Squid { .. } => "minecraft:squid",
            MobVariant::GlowSquid { .. } => "minecraft:glow_squid",
            MobVariant::Dolphin { .. } => "minecraft:dolphin",
            MobVariant::Cod { .. } => "minecraft:cod",
            MobVariant::Salmon { .. } => "minecraft:salmon",
            MobVariant::TropicalFish { .. } => "minecraft:tropical_fish",
            MobVariant::Pufferfish { .. } => "minecraft:pufferfish",
            MobVariant::Blaze { .. } => "minecraft:blaze",
            MobVariant::Ghast { .. } => "minecraft:ghast",
            MobVariant::HappyGhast { .. } => "minecraft:happy_ghast",
            MobVariant::Piglin { .. } => "minecraft:piglin",
            MobVariant::PiglinBrute { .. } => "minecraft:piglin_brute",
            MobVariant::Hoglin { .. } => "minecraft:hoglin",
            MobVariant::Zoglin { .. } => "minecraft:zoglin",
            MobVariant::Strider { .. } => "minecraft:strider",
            MobVariant::Vindicator { .. } => "minecraft:vindicator",
            MobVariant::Pillager { .. } => "minecraft:pillager",
            MobVariant::Evoker { .. } => "minecraft:evoker",
            MobVariant::Illusioner { .. } => "minecraft:illusioner",
            MobVariant::Vex { .. } => "minecraft:vex",
            MobVariant::Guardian { .. } => "minecraft:guardian",
            MobVariant::ElderGuardian { .. } => "minecraft:elder_guardian",
            MobVariant::Shulker { .. } => "minecraft:shulker",
            MobVariant::SnowGolem { .. } => "minecraft:snow_golem",
            MobVariant::Villager { .. } => "minecraft:villager",
            MobVariant::WanderingTrader { .. } => "minecraft:wandering_trader",
            MobVariant::Horse { .. } => "minecraft:horse",
            MobVariant::Donkey { .. } => "minecraft:donkey",
            MobVariant::Mule { .. } => "minecraft:mule",
            MobVariant::SkeletonHorse { .. } => "minecraft:skeleton_horse",
            MobVariant::ZombieHorse { .. } => "minecraft:zombie_horse",
            MobVariant::Llama { .. } => "minecraft:llama",
            MobVariant::TraderLlama { .. } => "minecraft:trader_llama",
            MobVariant::Camel { .. } => "minecraft:camel",
            MobVariant::IronGolem { .. } => "minecraft:iron_golem",
            MobVariant::Wither { .. } => "minecraft:wither",
            MobVariant::Ravager { .. } => "minecraft:ravager",
            MobVariant::Warden { .. } => "minecraft:warden",
            MobVariant::Breeze { .. } => "minecraft:breeze",
            MobVariant::Bee { .. } => "minecraft:bee",
            MobVariant::Allay { .. } => "minecraft:allay",
            MobVariant::Sniffer { .. } => "minecraft:sniffer",
            MobVariant::Tadpole { .. } => "minecraft:tadpole",
            MobVariant::Creaking { .. } => "minecraft:creaking",
            MobVariant::CopperGolem { .. } => "minecraft:copper_golem",
            MobVariant::CamelHusk { .. } => "minecraft:camel_husk",
            MobVariant::Parched => "minecraft:parched",
            MobVariant::Giant => "minecraft:giant",
            MobVariant::Nautilus { .. } => "minecraft:nautilus",
            MobVariant::ZombieNautilus { .. } => "minecraft:zombie_nautilus",
        }
    }

    /// `Entity instanceof AgeableMob` — every animal family except the
    /// `AmbientCreature` bat and the `WaterAnimal` fish (`AgeableMob`
    /// subclass list; `Squid`/`GlowSquid`/`Dolphin` are
    /// `AgeableWaterCreature`s).
    pub fn is_ageable(&self) -> bool {
        !matches!(
            self.variant,
            MobVariant::Zombie { .. }
                | MobVariant::Husk { .. }
                | MobVariant::Drowned { .. }
                | MobVariant::ZombieVillager { .. }
                | MobVariant::ZombifiedPiglin { .. }
                | MobVariant::Skeleton
                | MobVariant::Stray
                | MobVariant::Bogged { .. }
                | MobVariant::WitherSkeleton
                | MobVariant::Creeper { .. }
                | MobVariant::Slime { .. }
                // Non-ageable hostile classes: Spider,
                // Enderman, Witch, Slime,
                // Silverfish, Endermite, Phantom
                // (`monster`; MagmaCube inherits Slime).
                | MobVariant::Spider { .. }
                | MobVariant::CaveSpider { .. }
                | MobVariant::Enderman { .. }
                | MobVariant::Witch { .. }
                | MobVariant::MagmaCube { .. }
                | MobVariant::Silverfish
                | MobVariant::Endermite { .. }
                | MobVariant::Phantom { .. }
                | MobVariant::Bat { .. }
                | MobVariant::Cod { .. }
                | MobVariant::Salmon { .. }
                | MobVariant::TropicalFish { .. }
                | MobVariant::Pufferfish { .. }
                // Monster/Mob subclasses (not AgeableMob): Blaze,
                // Ghast (Mob), AbstractPiglin (Piglin, PiglinBrute),
                // Zoglin. Hoglin, Strider and HappyGhast are Animals.
                | MobVariant::Blaze { .. }
                | MobVariant::Ghast { .. }
                | MobVariant::Piglin { .. }
                | MobVariant::PiglinBrute { .. }
                | MobVariant::Zoglin { .. }
                // Raider/AbstractIllager (Vindicator, Pillager,
                // Evoker, Illusioner), Vex (Monster),
                // Guardian (Guardian), Shulker (AbstractGolem) and
                // SnowGolem (AbstractGolem) are all non-AgeableMob.
                | MobVariant::Vindicator { .. }
                | MobVariant::Pillager { .. }
                | MobVariant::Evoker { .. }
                | MobVariant::Illusioner { .. }
                | MobVariant::Vex { .. }
                | MobVariant::Guardian { .. }
                | MobVariant::ElderGuardian { .. }
                | MobVariant::Shulker { .. }
                | MobVariant::SnowGolem { .. }
                // Non-AgeableMob additions: IronGolem/CopperGolem extend
                // `AbstractGolem`, the Wither/Ravager/Warden/Breeze/Creaking/
                // Parched/Giant are Monsters, Allay extends `PathfinderMob`
                // (`Allay`) and Tadpole extends `AbstractFish`
                // (`Tadpole`) with its own growing age field.
                | MobVariant::IronGolem { .. }
                | MobVariant::Wither { .. }
                | MobVariant::Ravager { .. }
                | MobVariant::Warden { .. }
                | MobVariant::Breeze { .. }
                | MobVariant::Allay { .. }
                | MobVariant::Tadpole { .. }
                | MobVariant::Creaking { .. }
                | MobVariant::CopperGolem { .. }
                | MobVariant::Parched
                | MobVariant::Giant
        )
    }

    /// `AgeableMob.canAgeUp()` (`AgeableMob`).
    pub fn can_age_up(&self) -> bool {
        self.age < 0 && !self.age_locked
    }

    /// `minecraft:entity_type` protocol id (`getType()`).
    pub fn type_id(&self) -> u16 {
        let cached = self.type_id_cache.load(std::sync::atomic::Ordering::Relaxed);
        if cached != u16::MAX {
            return cached;
        }
        let id = mc_data::registry::protocol_id("minecraft:entity_type", self.type_name()).unwrap_or(0) as u16;
        self.type_id_cache.store(id, std::sync::atomic::Ordering::Relaxed);
        id
    }

    /// `Camel.getDefaultDimensions` (`Camel`) with the
    /// `withEyeHeight` pairs of `Camel`, as `(width, height, eye)`.
    /// Adult sitting is `CAMEL.height - 1.43` (`Camel`).
    pub fn camel_dims(baby: bool, sitting: bool) -> (f32, f32, f32) {
        match (baby, sitting) {
            (true, false) => (0.95, 1.4, 1.38),
            (true, true) => (0.95, 0.425, 0.41),
            (false, true) => (1.7, 2.375 - 1.43, 0.845),
            (false, false) => (1.7, 2.375, 2.375 * 0.85),
        }
    }

    /// `EntityDimensions` (`EntityType.Builder.sized`, scaled by the slime
    /// size — `Slime.getDimensions`; baby zombie family scaled by
    /// `Zombie.getDefaultDimensions`).
    pub fn dims(&self) -> (f32, f32) {
        // `Zombie.getDefaultDimensions` (`Zombie`; overridden
        // the same way by Husk/Drowned/ZombieVillager/ZombifiedPiglin): babies
        // use `BABY_DIMENSIONS` = `EntityDimensions.scalable(0.49F, 0.98F)`
        // (`Zombie`, `ZombifiedPiglin`, `Husk`,
        // `Drowned`, `ZombieVillager`; 0.99F before 26.2).
        if self.variant.is_baby() {
            return (0.49, 0.98);
        }
        let (w, h) = match self.variant {
            MobVariant::Zombie { .. } => (0.6, 1.95),
            // Adult zombie family (`EntityType.Builder.sized(0.6F, 1.95F)`):
            MobVariant::Husk { .. }
            | MobVariant::Drowned { .. }
            | MobVariant::ZombieVillager { .. }
            | MobVariant::ZombifiedPiglin { .. } => (0.6, 1.95),
            // Skeleton family: 0.6 x 1.99; 0.7 x 2.4 for the wither skeleton.
            MobVariant::Skeleton | MobVariant::Stray | MobVariant::Bogged { .. } => (0.6, 1.99),
            MobVariant::WitherSkeleton => (0.7, 2.4),
            MobVariant::Creeper { .. } => (0.6, 1.7),
            MobVariant::Slime { .. } => (0.52, 0.52),
            // `Sheep` registration 0.9 x 1.3 (`EntityType`);
            // babies scale by `getAgeScale()` 0.5 (`LivingEntity`).
            MobVariant::Sheep { .. } => (0.9, 1.3),
            // `EntityType`; babies: `AbstractCow.BABY_DIMENSIONS`
            // = COW dims scale 0.5 (`AbstractCow`).
            MobVariant::Cow { .. } | MobVariant::Mooshroom { .. } => (0.9, 1.4),
            // `EntityType` (0.6 x 1.95); AgeableMob babies
            // scale by `getAgeScale()` 0.5.
            MobVariant::Villager { .. } => (0.6, 1.95),
            // `EntityType` — the wandering trader shares the villager
            // box (0.6 x 1.95), babies scale by 0.5.
            MobVariant::WanderingTrader { .. } => (0.6, 1.95),
            // `EntityType`; babies scale by 0.5.
            MobVariant::Pig { .. } => (0.9, 0.9),
            // `EntityType.Builder.sized`: spider 1.4 x 0.9, cave spider
            // 0.7 x 0.5, enderman 0.6 x 2.9, witch 0.6 x 1.95, silverfish and
            // endermite 0.4 x 0.3, phantom 0.9 x 0.5 (sized by
            // `Phantom.getDefaultDimensions`).
            MobVariant::Spider { .. } => (1.4, 0.9),
            MobVariant::CaveSpider { .. } => (0.7, 0.5),
            MobVariant::Enderman { .. } => (0.6, 2.9),
            MobVariant::Witch { .. } => (0.6, 1.95),
            MobVariant::MagmaCube { .. } => (0.52, 0.52),
            // `EntityType` sulfur cube `.sized(0.49F, 0.49F)`
            // (`crates/data/assets/entities.json`); scaled by the size below
            // (`AbstractCubeMob.getDefaultDimensions`).
            MobVariant::SulfurCube { .. } => (0.49, 0.49),
            MobVariant::Silverfish => (0.4, 0.3),
            MobVariant::Endermite { .. } => (0.4, 0.3),
            MobVariant::Phantom { .. } => (0.9, 0.5),
            // `EntityType`; babies: `Chicken.BABY_DIMENSIONS`
            // = 0.3 x 0.4 (`Chicken`).
            MobVariant::Chicken { .. } => (0.4, 0.7),
            // `EntityType`; babies: 0.24 x 0.4
            // (`Rabbit`).
            MobVariant::Rabbit { .. } => (0.49, 0.6),
            MobVariant::Wolf { .. } => (0.6, 0.85),
            MobVariant::Cat { .. } => (0.6, 0.7),
            MobVariant::Ocelot { .. } => (0.6, 0.7),
            MobVariant::Fox { .. } => (0.6, 0.7),
            MobVariant::Parrot { .. } => (0.5, 0.9),
            MobVariant::Bat { .. } => (0.5, 0.9),
            MobVariant::Goat { .. } => (0.9, 1.3),
            MobVariant::Frog { .. } => (0.5, 0.5),
            MobVariant::Axolotl { .. } => (0.75, 0.42),
            MobVariant::Armadillo { .. } => (0.7, 0.65),
            MobVariant::Turtle { .. } => (1.2, 0.4),
            MobVariant::PolarBear { .. } => (1.4, 1.4),
            MobVariant::Panda { .. } => (1.3, 1.25),
            MobVariant::Squid { .. } | MobVariant::GlowSquid { .. } => {
                (0.8, 0.8)
            }
            MobVariant::Dolphin { .. } => (0.9, 0.6),
            MobVariant::Cod { .. } => (0.5, 0.3),
            MobVariant::Salmon { .. } => (0.7, 0.4),
            MobVariant::TropicalFish { .. } => (0.5, 0.4),
            MobVariant::Pufferfish { .. } => (0.7, 0.7),
            // `EntityType` builders (`sized`).
            MobVariant::Blaze { .. } => (0.6, 1.8),
            MobVariant::Ghast { .. } | MobVariant::HappyGhast { .. } => {
                (4.0, 4.0)
            }
            MobVariant::Piglin { .. } | MobVariant::PiglinBrute { .. } => {
                (0.6, 1.95)
            }
            MobVariant::Hoglin { .. } | MobVariant::Zoglin { .. } => {
                (1.3964844, 1.4)
            }
            MobVariant::Strider { .. } => (0.9, 1.7),
            // Registry-backed sizes: the four illagers 0.6 x 1.95
            // (`EntityType` `.sized(0.6F, 1.95F)`), vex 0.4 x 0.8,
            // guardian 0.85 x 0.85, elder guardian 1.9975 x 1.9975
            // (`ElderGuardian.ELDER_SIZE_SCALE` = 2.35 / 0.85), shulker
            // 1.0 x 1.0 (`Shulker.getDefaultDimensions` is plain
            // `sized(1.0F)`), snow golem 0.7 x 1.9.
            MobVariant::Vindicator { .. }
            | MobVariant::Pillager { .. }
            | MobVariant::Evoker { .. }
            | MobVariant::Illusioner { .. } => (0.6, 1.95),
            MobVariant::Vex { .. } => (0.4, 0.8),
            MobVariant::Guardian { .. } => (0.85, 0.85),
            MobVariant::ElderGuardian { .. } => {
                (1.9975, 1.9975)
            }
            MobVariant::Shulker { .. } => (1.0, 1.0),
            MobVariant::SnowGolem { .. } => (0.7, 1.9),
            // Equine family (`EntityType` builders `.sized`,
            // 26.1.2): horse/mule/skeleton/zombie 1.3964844 x 1.6,
            // donkey 1.3964844 x 1.5, llama/trader_llama 0.9 x 1.87,
            // camel 1.7 x 2.375; babies scale by
            // `AbstractHorse.BABY_SCALE` 0.7 (`AbstractHorse`)
            // and `AbstractChestedHorse`/`Llama`'s own 0.5 baby dims
            // (`AbstractChestedHorse`, `Llama`).
            MobVariant::Horse { .. }
            | MobVariant::Mule { .. }
            | MobVariant::SkeletonHorse { .. }
            | MobVariant::ZombieHorse { .. } => {
                (1.3964844, 1.6)
            }
            MobVariant::Donkey { .. } => (1.3964844, 1.5),
            MobVariant::Llama { .. } | MobVariant::TraderLlama { .. } => {
                (0.9, 1.87)
            }
            MobVariant::Camel { .. } => (1.7, 2.375),
            // Registry-backed sizes: iron golem 1.4 x 2.7, wither 0.9 x 3.5,
            // ravager 1.95 x 2.2, warden 0.9 x 2.9, breeze 0.6 x 1.77, bee
            // 0.7 x 0.6, allay 0.35 x 0.6, sniffer 1.9 x 1.75, tadpole
            // 0.4 x 0.3, creaking 0.9 x 2.7, copper golem 0.49 x 0.98,
            // camel husk (camel) 1.7 x 2.375, parched 0.6 x 1.99, giant
            // 3.6 x 12.0, nautilus 0.875 x 0.95.
            MobVariant::IronGolem { .. } => (1.4, 2.7),
            MobVariant::Wither { .. } => (0.9, 3.5),
            MobVariant::Ravager { .. } => (1.95, 2.2),
            // `Warden.getDefaultDimensions` (`Warden`):
            // `isDiggingOrEmerging() ? fixed(width, 1.0F) : super`, so a
            // warden digging or emerging is only one block tall.
            MobVariant::Warden { pose, .. } => {
                if matches!(pose, crate::pose::DIGGING | crate::pose::EMERGING) {
                    (0.9, 1.0)
                } else {
                    (0.9, 2.9)
                }
            }
            MobVariant::Breeze { .. } => (0.6, 1.77),
            MobVariant::Bee { .. } => (0.7, 0.6),
            MobVariant::Allay { .. } => (0.35, 0.6),
            // `Sniffer.getDefaultDimensions` (`Sniffer`): while
            // DIGGING the box is `DIGGING_DIMENSIONS` = `scalable(1.9, 1.75 -
            // 0.4)` (`Sniffer`), scaled by `getAgeScale()` in the
            // baby arm below.
            MobVariant::Sniffer { state: SNIFFER_DIGGING_STATE, .. } => (1.9, 1.35),
            MobVariant::Sniffer { .. } => (1.9, 1.75),
            MobVariant::Tadpole { .. } => (0.4, 0.3),
            MobVariant::Creaking { .. } => (0.9, 2.7),
            MobVariant::CopperGolem { .. } => (0.49, 0.98),
            MobVariant::CamelHusk { .. } => (1.7, 2.375),
            MobVariant::Parched => (0.6, 1.99),
            MobVariant::Giant => (3.6, 12.0),
            MobVariant::Nautilus { .. } | MobVariant::ZombieNautilus { .. } => {
                (0.875, 0.95)
            }
        };
        match self.variant {
            // `Zoglin.isBaby` is its own synched flag; since 26.2 babies
            // carry `Zoglin.BABY_DIMENSIONS` 0.75 x 0.85
            // (`Zoglin`) instead of `getAgeScale` (0.5)
            // scaling.
            MobVariant::Zoglin { baby: true } => (0.75, 0.85),
            // `Slime.getDimensions` scales by the size; `MagmaCube` inherits
            // and `AbstractCubeMob.getDefaultDimensions`
            // (`AbstractCubeMob`) is the same `scale(size)` for
            // `SulfurCube` (no `getAgeScale()` factor: the override drops it,
            // so a baby sulfur cube keeps its size box).
            MobVariant::Slime { size, .. }
            | MobVariant::MagmaCube { size, .. }
            | MobVariant::SulfurCube { size, .. } => {
                (w * size as f32, h * size as f32)
            }
            // `Phantom.getDefaultDimensions` (Phantom):
            // `scale(1.0F + 0.15F * size)`.
            MobVariant::Phantom { size } => {
                let s = 1.0 + 0.15 * size as f32;
                (w * s, h * s)
            }
            // `Pufferfish.getDefaultDimensions` (`Pufferfish`): the 0.7 box
            // scaled by `getScale`: 0.5 small, 0.7 mid, 1.0 full.
            MobVariant::Pufferfish { puff, .. } => {
                let f = match puff {
                    0 => 0.5_f32,
                    1 => 0.7_f32,
                    _ => 1.0_f32,
                };
                (w * f, h * f)
            }
            // `Camel.getDefaultDimensions` (`Camel`): babies and
            // sitting camels use their own boxes, not the age scale.
            MobVariant::Camel { last_pose_change_tick, .. }
            | MobVariant::CamelHusk { last_pose_change_tick, .. } => {
                let (w, h, _) = Self::camel_dims(self.age < 0, last_pose_change_tick < 0);
                (w, h)
            }
            // AgeableMob baby scaling: `getAgeScale()` (`LivingEntity`)
            // is 0.5 except for the types with a `BABY_SCALE` override; the
            // chicken/rabbit/cow families use explicit baby dimension
            // overrides instead (`getDefaultDimensions` per type). Since 26.2
            // every baby box is an explicit `BABY_DIMENSIONS` +
            // `getDefaultDimensions` override (`Hoglin`);
            // the ones whose box differs from the age scale return it here.
            _ if self.age < 0 && self.is_ageable() => {
                let scale = match self.variant {
                    // `Armadillo.BABY_SCALE` 0.6 (`Armadillo`),
                    // `Dolphin.BABY_SCALE` 0.65 (`Dolphin`),
                    // `Fox.BABY_SCALE` 0.6 (`Fox`),
                    // `Turtle.BABY_SCALE` 0.3 (`Turtle`).
                    MobVariant::Armadillo { .. } => 0.6,
                    MobVariant::Dolphin { .. } => 0.65,
                    MobVariant::Fox { .. } => 0.6,
                    MobVariant::Turtle { .. } => 0.3,
                    // `HappyGhast.BABY_SCALE` 0.2375 (`HappyGhast`).
                    MobVariant::HappyGhast { .. } => 0.2375,
                    // `Squid.BABY_DIMENSIONS` (`Squid`) is its
                    // own 0.5 x 0.5 pair, not a scale of the adult box (0.5 x
                    // 0.63 before 26.2).
                    MobVariant::Squid { .. } | MobVariant::GlowSquid { .. } => return (0.5, 0.5),
                    // `Chicken.BABY_DIMENSIONS` = 0.3 x 0.4
                    // (`Chicken`).
                    MobVariant::Chicken { .. } => return (0.3, 0.4),
                    // `Rabbit.BABY_DIMENSIONS` = 0.24 x 0.4
                    // (`Rabbit`).
                    MobVariant::Rabbit { .. } => return (0.24, 0.4),
                    // 26.2 baby boxes that differ from the age scale:
                    // `Hoglin.BABY_DIMENSIONS`/`Zoglin.BABY_DIMENSIONS` 0.75 x
                    // 0.85 (`Hoglin`,
                    // `Zoglin`), `Strider.BABY_DIMENSIONS`
                    // 0.45 x 0.85 (`Strider`),
                    // `Goat.BABY_DIMENSIONS` 0.45 x 0.65
                    // (`Goat`; the 0.55 `BABY_SCALE`
                    // survives for `getAgeScale` only),
                    // `Villager.BABY_DIMENSIONS` 0.49 x 0.98
                    // (`Villager`).
                    MobVariant::Hoglin { .. } | MobVariant::Zoglin { .. } => return (0.75, 0.85),
                    MobVariant::Strider { .. } => return (0.45, 0.85),
                    MobVariant::Goat { .. } => return (0.45, 0.65),
                    MobVariant::Villager { .. } => return (0.49, 0.98),
                    _ => 0.5,
                };
                (w * scale, h * scale)
            }
            _ => (w, h),
        }
    }

    /// `Entity.getEyeHeight` — `EntityDimensions.eyeHeight`. The default is
    /// `0.85 * height`; the sniffer's `DIGGING_DIMENSIONS` pins it at 0.81
    /// (`Sniffer`), scaled with the box by `getAgeScale()`.
    pub fn eye_height(&self) -> f32 {
        match self.variant {
            MobVariant::Sniffer { state: SNIFFER_DIGGING_STATE, .. } => {
                0.81 * if self.age < 0 { 0.5 } else { 1.0 }
            }
            // `Camel`: explicit eye heights for the baby and
            // sitting boxes; adult standing keeps `0.85 * height`.
            MobVariant::Camel { last_pose_change_tick, .. }
            | MobVariant::CamelHusk { last_pose_change_tick, .. } => {
                Self::camel_dims(self.age < 0, last_pose_change_tick < 0).2
            }
            _ => {
                // The type's `eyeHeight(...)` (`EntityTypes`, e.g. zombie 1.74, villager 1.62) as a fraction of its
                // height, applied to the current box (a baby's scaled height gives a scaled eye, `EntityDimensions.scale`).
                let h = self.dims().1;
                let t = mc_data::entity::EntityType(self.type_id());
                let th = t.height();
                if th > 0.0 {
                    h * (t.record().eye_height / th)
                } else {
                    h * 0.85
                }
            }
        }
    }

    /// `createAttributes` for the type — the base `LivingEntity` set plus the
    /// `Mob`/`Monster`/`Animal` and type-specific entries.
    pub fn new(name: &str) -> Option<Self> {
        // `Mob.createMobAttributes` (Mob): living + FOLLOW_RANGE
        // 16.0 (the registry default 32.0 is overridden to 16.0 only via the
        // `.add(...)` for monsters below; plain `Mob`s keep 16.0).
        let mut attrs = AttributeMap::living();
        attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(16.0);
        let variant = match name.strip_prefix("minecraft:").unwrap_or(name) {
            // Zombie.
            "zombie" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(35.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs.ensure(&attr::ARMOR).set_base_value(2.0);
                attrs.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE);
                MobVariant::Zombie { baby: false, conversion: -1, can_break_doors: false }
            }
            // Husk — inherits Zombie.createAttributes() unchanged
            // (Zombie).
            "husk" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(35.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs.ensure(&attr::ARMOR).set_base_value(2.0);
                attrs.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE);
                MobVariant::Husk { baby: false }
            }
            // Drowned — Zombie.createAttributes() + STEP_HEIGHT.
            "drowned" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(35.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs.ensure(&attr::ARMOR).set_base_value(2.0);
                attrs.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::Drowned { baby: false }
            }
            // ZombieVillager — inherits Zombie.createAttributes()
            // unchanged (Zombie).
            "zombie_villager" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(35.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs.ensure(&attr::ARMOR).set_base_value(2.0);
                attrs.ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE);
                MobVariant::ZombieVillager {
                    baby: false,
                    // `NOT_CONVERTING` (`ZombieVillager`).
                    conversion_time: -1,
                    conversion_starter: None,
                    gossips: GossipContainer::new(),
                    offers: MerchantOffers::new(),
                    xp: 0,
                    // `Villager.createDefaultVillagerData`
                    // (`Villager`): plains / none / level 1.
                    kind: "minecraft:plains".to_string(),
                    profession: "minecraft:none".to_string(),
                    level: 1,
                    finalized: false,
                }
            }
            // ZombifiedPiglin — Zombie.createAttributes() with
            // reinforcements pinned to 0.0 and its own speed/damage.
            "zombified_piglin" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(35.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(5.0);
                attrs.ensure(&attr::ARMOR).set_base_value(2.0);
                attrs
                    .ensure(&attr::SPAWN_REINFORCEMENTS_CHANCE)
                    .set_base_value(0.0);
                MobVariant::ZombifiedPiglin {
                    baby: false,
                    anger_end_time: 0,
                    anger_target: None,
                }
            }
            // AbstractSkeleton over Monster
            // (Monster adds ATTACK_DAMAGE, base 2.0).
            "skeleton" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Skeleton
            }
            // Stray — inherits AbstractSkeleton.createAttributes().
            "stray" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Stray
            }
            // Bogged — the skeleton set + MAX_HEALTH 16.0.
            "bogged" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(16.0);
                MobVariant::Bogged { sheared: false }
            }
            // WitherSkeleton — inherits
            // AbstractSkeleton.createAttributes().
            "wither_skeleton" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::WitherSkeleton
            }
            // Creeper over Monster (ATTACK_DAMAGE 2.0);
            // `Fuse` default 30 / `ExplosionRadius` default 3
            // (Creeper).
            "creeper" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Creeper {
                    swell: -1,
                    fuse: -1,
                    ignited: false,
                    powered: false,
                    max_swell: 30,
                    explosion_radius: 3,
                }
            }
            // Slime (`setSize(1)` at the default size).
            "slime" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(1.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(1.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.30000001192092896);
                MobVariant::Slime { size: 1, was_on_ground: false }
            }
            // Sheep over Animal.
            "sheep" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(8.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                MobVariant::Sheep { color: 0, sheared: false }
            }
            // AbstractCow.
            "cow" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.20000000298023224);
                MobVariant::Cow { variant: None, sound_variant: None }
            }
            // Pig.
            "pig" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Pig { boost_time: 0, boost_total: 0, boosting: false, variant: None, sound_variant: None }
            }
            // `Spider.createAttributes` (`Spider`) over
            // `Monster.createMonsterAttributes` (`Monster`,
            // ATTACK_DAMAGE at its 2.0 default).
            "spider" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(16.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.30000001192092896);
                MobVariant::Spider { climbing: false }
            }
            // `CaveSpider.createCaveSpider` (`CaveSpider`).
            "cave_spider" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(12.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.30000001192092896);
                MobVariant::CaveSpider { climbing: false }
            }
            // `Enderman.createAttributes` (`Enderman`).
            "enderman" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(7.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(40.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.30000001192092896);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(64.0);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::Enderman {
                    carried: None,
                    creepy: false,
                    stared_at: false,
                    anger_end_time: 0,
                    anger_target: None,
                    angry_at: None,
                    teleport_time: 0,
                }
            }
            // `Witch.createAttributes` (`Witch`).
            "witch" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(26.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Witch { using_item: false, using_time: 0, raider: RaiderState::default() }
            }
            // `MagmaCube.createAttributes` (`MagmaCube`) — unlike
            // `Slime.createAttributes` it adds neither health nor attack
            // damage: those come from `setSize` (`MagmaCube`) at
            // `finalizeSpawn`/load.
            "magma_cube" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.20000000298023224);
                MobVariant::MagmaCube { size: 1, was_on_ground: false }
            }
            // `SulfurCube.createSulfurCubeAttributes` (`SulfurCube`)
            // — `Mob.createMobAttributes().add(Attributes.TEMPT_RANGE, 8.0)`;
            // the default size 1 writes MAX_HEALTH 4
            // (`SulfurCube.setcubeMobHealth`, `SulfurCube`) and
            // MOVEMENT_SPEED `0.2 + 0.1 * 1` (`AbstractCubeMob.setSize`).
            "sulfur_cube" => {
                attrs.ensure(&attr::TEMPT_RANGE).set_base_value(8.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(4.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                MobVariant::SulfurCube {
                    size: 1,
                    was_on_ground: false,
                    from_bucket: false,
                    pickup_timer: 0,
                    // `SulfurCube.NO_FUSE` = −1 (`SulfurCube`).
                    fuse: -1,
                    max_fuse: -1,
                    // `pushSoundCooldown` starts at 0 (`SulfurCube`).
                    push_sound_cooldown: 0,
                }
            }
            // `Silverfish.createAttributes` (`Silverfish`).
            "silverfish" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(1.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(8.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Silverfish
            }
            // `Endermite.createAttributes` (`Endermite`).
            "endermite" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(8.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Endermite { life: 0 }
            }
            // `Phantom` overrides no `createAttributes` (`Phantom`):
            // `Mob.createMobAttributes` + the size-scaled ATTACK_DAMAGE
            // (`updatePhantomSizeInfo`, `Phantom`).
            "phantom" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                MobVariant::Phantom { size: 0 }
            }
            // MushroomCow inherits AbstractCow.createAttributes
            // (`AbstractCow`); variant defaults to RED
            // (`MushroomCow`).
            "mooshroom" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.20000000298023224);
                MobVariant::Mooshroom { variant: 0, stew_effects: None, last_lightning_bolt: None }
            }
            // Chicken; `eggTime = random.nextInt(6000) + 6000`
            // (`Chicken`).
            "chicken" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(4.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                MobVariant::Chicken {
                    variant: None,
                    sound_variant: None,
                    egg_time: 6000,
                    jockey: false,
                }
            }
            // Rabbit.
            "rabbit" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(3.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                MobVariant::Rabbit { variant: 0, more_carrot_ticks: 0 }
            }
            // Wolf.
            "wolf" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(8.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(4.0);
                MobVariant::Wolf {
                    variant: None,
                    sound_variant: None,
                    tame: false,
                    owner: None,
                    anger_target: None,
                    angry_at: None,
                    collar: 14,
                    sitting: false,
                    interested: false,
                    anger_end_time: 0,
                    remaining_anger_time: 0,
                }
            }
            // Cat (Ocelot shares the values).
            "cat" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                MobVariant::Cat {
                    variant: None,
                    sound_variant: None,
                    tame: false,
                    owner: None,
                    collar: 14,
                    sitting: false,
                    lying: false,
                    relaxed: false,
                    head_roll: 0.0,
                    sitting_pose: false,
                }
            }
            "ocelot" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                MobVariant::Ocelot { trusting: false, sitting: false }
            }
            // Fox.
            "fox" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::SAFE_FALL_DISTANCE).set_base_value(5.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(32.0);
                MobVariant::Fox {
                    kind: 0,
                    sitting: false,
                    sleeping: false,
                    crouching: false,
                    interested: false,
                    faceplanted: false,
                    crouch_amount: 0.0,
                    pouncing: false,
                    defending: false,
                    trusted: [None, None],
                    ticks_since_eaten: 0,
                }
            }
            // Parrot.
            "parrot" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(6.0);
                attrs.ensure(&attr::FLYING_SPEED).set_base_value(0.4000000059604645);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.20000000298023224);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                MobVariant::Parrot { variant: 0, tame: false, owner: None, sitting: false }
            }
            // Bat:createAttributes — `Mob.createMobAttributes()
            // .add(MAX_HEALTH, 6.0)`.
            "bat" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(6.0);
                MobVariant::Bat { resting: false }
            }
            // Goat.
            "goat" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.20000000298023224);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                // `GoatAi.initMemories` (`GoatAi`): the long-jump
                // cooldown is 600..1200 and the ram cooldown 600..6000
                // (100..300 for a screaming goat), drawn from the level
                // stream — the constructor has none, so the memories start
                // unarmed (`memories_armed: false`) and the first tick draws them.
                MobVariant::Goat {
                    screaming: false,
                    left_horn: true,
                    right_horn: true,
                    ram_cooldown: None,
                    long_jump_cooldown: None,
                    memories_armed: false,
                    activity: GoatActivity::Unset,
                    ram_phase: 0,
                    ram_ticks: 0,
                    ram_target: None,
                    ram_dir: [0.0, 0.0],
                    long_jump: Default::default(),
                }
            }
            // Frog.
            "frog" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(1.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(10.0);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::Frog {
                    variant: 0,
                    long_jump_cooldown: 0,
                    tongue_state: 0,
                    tongue_ticks: 0,
                    tongue_target: None,
                    pregnant: false,
                    croak_ticks: 0,
                    long_jump: Default::default(),
                    try_find_land_next_ok: 0,
                }
            }
            // Axolotl.
            "axolotl" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(14.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(1.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::Axolotl {
                    variant: 0,
                    playing_dead: false,
                    from_bucket: false,
                    play_dead_ticks: 0,
                    hunting_cooldown_until: 0,
                    target: None,
                    try_find_liquid_next_ok: 0,
                }
            }
            // Armadillo:createAttributes.
            "armadillo" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(12.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.14);
                // `Armadillo.<init>`: `scuteTime = pickNextScuteDropTime()`
                // (`Armadillo`) — 6000..12000 ticks drawn
                // from the entity stream, which the constructor cannot reach;
                // `-1` means "not armed" and the first tick draws it.
                MobVariant::Armadillo {
                    state: 0,
                    in_state_ticks: 0,
                    scute_time: -1,
                    danger_ticks: 0,
                    peek_timer: 0,
                    ball_up_ticks: 0,
                }
            }
            // Turtle:createAttributes.
            "turtle" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(30.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::Turtle { has_egg: false, laying_egg: false }
            }
            // PolarBear:createAttributes.
            "polar_bear" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(30.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(20.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                MobVariant::PolarBear { standing: false, anger_end_time: 0, anger_target: None }
            }
            // Panda:createAttributes.
            "panda" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.15000000596046448);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                MobVariant::Panda {
                    main_gene: 0,
                    hidden_gene: 0,
                    flags: 0,
                    unhappy_counter: 0,
                    sneeze_counter: 0,
                    eat_counter: 0,
                    unhappy_cooldown: 0,
                }
            }
            // Squid (`Mob.createMobAttributes`); GlowSquid
            // inherits it (`GlowSquid`).
            "squid" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                MobVariant::Squid { dark: false, motion: SquidMotion::new() }
            }
            "glow_squid" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                MobVariant::GlowSquid { dark: false, motion: SquidMotion::new() }
            }
            // Dolphin:createAttributes.
            "dolphin" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(1.2000000476837158);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                MobVariant::Dolphin { moistness: 2400, got_fish: false }
            }
            // AbstractFish.createAttributes (`AbstractFish`).
            "cod" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(3.0);
                MobVariant::Cod { from_bucket: false }
            }
            "salmon" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(3.0);
                MobVariant::Salmon { size: 0, from_bucket: false }
            }
            "tropical_fish" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(3.0);
                MobVariant::TropicalFish { variant: 0, from_bucket: false, is_school: true }
            }
            "pufferfish" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(3.0);
                MobVariant::Pufferfish { puff: 0, from_bucket: false, inflate_counter: 0, deflate_timer: 0 }
            }
            // Blaze — Monster.createAttributes + own
            // follow range/speed/damage.
            "blaze" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(48.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.23000000417232513);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                MobVariant::Blaze { charged: false, allowed_height_offset: 0.5, next_height_offset_change_tick: 0 }
            }
            // Ghast — Mob.createMobAttributes + own
            // health/follow range/camera distance/flying speed.
            "ghast" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(100.0);
                attrs.ensure(&attr::CAMERA_DISTANCE).set_base_value(8.0);
                attrs.ensure(&attr::FLYING_SPEED).set_base_value(0.06);
                MobVariant::Ghast { charging: false, explosion_power: 1 }
            }
            // HappyGhast — Animal.createAttributes + own
            // health/tempt range/flying speed/movement speed/follow
            // range/camera distance.
            "happy_ghast" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(20.0);
                attrs.ensure(&attr::TEMPT_RANGE).set_base_value(16.0);
                attrs.ensure(&attr::FLYING_SPEED).set_base_value(0.05);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.05);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(16.0);
                attrs.ensure(&attr::CAMERA_DISTANCE).set_base_value(8.0);
                MobVariant::HappyGhast { leash_holder: false, stays_still: false, still_timeout: 0 }
            }
            // Piglin — Monster.createAttributes + own
            // health/speed/damage.
            "piglin" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(16.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(16.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.3499999940395355);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(5.0);
                MobVariant::Piglin {
                    baby: false,
                    immune_to_zombification: false,
                    time_in_overworld: 0,
                    cannot_hunt: false,
                    charging_crossbow: false,
                    dancing: false,
                }
            }
            // PiglinBrute — Monster.createAttributes with
            // its own health/speed/damage/short follow range.
            "piglin_brute" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(12.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(50.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.3499999940395355);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(7.0);
                MobVariant::PiglinBrute { immune_to_zombification: false, time_in_overworld: 0 }
            }
            // Hoglin — Monster.createAttributes + health,
            // speed, knockback resistance, attack knockback, damage.
            "hoglin" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(16.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(40.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(0.6000000238418579);
                attrs.ensure(&attr::ATTACK_KNOCKBACK).set_base_value(1.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                MobVariant::Hoglin { immune_to_zombification: false, time_in_overworld: 0, cannot_be_hunted: false }
            }
            // Zoglin — same attribute set as hoglin.
            "zoglin" => {
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(16.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(40.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(0.6000000238418579);
                attrs.ensure(&attr::ATTACK_KNOCKBACK).set_base_value(1.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                MobVariant::Zoglin { baby: false }
            }
            // Strider — Animal.createAttributes + speed.
            "strider" => {
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.17499999701976776);
                MobVariant::Strider { boost_time: 0, boost_total: 0, boosting: false, suffocating: false }
            }
            // AbstractHorse — createBaseHorseAttributes
            // over Animal: JUMP_STRENGTH 0.7, MAX_HEALTH 53,
            // MOVEMENT_SPEED 0.22499999403953552, STEP_HEIGHT 1.0,
            // SAFE_FALL_DISTANCE 6.0, FALL_DAMAGE_MULTIPLIER 0.5.
            // (Per-type `randomizeAttributes` at spawn would randomize
            // horse health/speed/jump — kept at the base defaults here;
            // `Tameb`-summoned test horses rely on the deterministic
            // base values.)
            "horse" | "skeleton_horse" | "zombie_horse" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(53.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.22499999403953552);
                attrs.ensure(&attr::JUMP_STRENGTH).set_base_value(0.7);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                attrs
                    .ensure(&attr::SAFE_FALL_DISTANCE)
                    .set_base_value(6.0);
                attrs
                    .ensure(&attr::FALL_DAMAGE_MULTIPLIER)
                    .set_base_value(0.5);
                let kind = name.strip_prefix("minecraft:").unwrap_or(name);
                if kind == "skeleton_horse" {
                    MobVariant::SkeletonHorse {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                        trap: false,
                        trap_time: 0,
                    }
                } else if kind == "zombie_horse" {
                    MobVariant::ZombieHorse {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                    }
                } else {
                    MobVariant::Horse {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                        variant: 0,
                    }
                }
            }
            // AbstractChestedHorse — chested-horse base
            // = createBaseHorseAttributes with MOVEMENT_SPEED
            // 0.17499999701976776 and JUMP_STRENGTH 0.5.
            "donkey" | "mule" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(53.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.17499999701976776);
                attrs.ensure(&attr::JUMP_STRENGTH).set_base_value(0.5);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                attrs
                    .ensure(&attr::SAFE_FALL_DISTANCE)
                    .set_base_value(6.0);
                attrs
                    .ensure(&attr::FALL_DAMAGE_MULTIPLIER)
                    .set_base_value(0.5);
                let kind = name.strip_prefix("minecraft:").unwrap_or(name);
                if kind == "mule" {
                    MobVariant::Mule {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                        chested: false,
                        items: Vec::new(),
                    }
                } else {
                    MobVariant::Donkey {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                        chested: false,
                        items: Vec::new(),
                    }
                }
            }
            // Llama — createAttributes =
            // createBaseChestedHorseAttributes (chested-horse base).
            "llama" | "trader_llama" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(53.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.17499999701976776);
                attrs.ensure(&attr::JUMP_STRENGTH).set_base_value(0.5);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                attrs
                    .ensure(&attr::SAFE_FALL_DISTANCE)
                    .set_base_value(6.0);
                attrs
                    .ensure(&attr::FALL_DAMAGE_MULTIPLIER)
                    .set_base_value(0.5);
                let kind = name.strip_prefix("minecraft:").unwrap_or(name);
                if kind == "trader_llama" {
                    MobVariant::TraderLlama {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                        chested: false,
                        strength: 3,
                        llama_variant: 0,
                        items: Vec::new(),
                    }
                } else {
                    MobVariant::Llama {
                        tame: false,
                        owner: None,
                        temper: 0,
                        eating: false,
                        standing: false,
                        mouth_open: false,
                        allow_stand_sliding: false,
                        stand_counter: 0,
                        taming_counter: 0,
                        gallop_sound_counter: 0,
                        jump_pending: 0.0,
                        bred: false,
                        chested: false,
                        strength: 3,
                        llama_variant: 0,
                        items: Vec::new(),
                    }
                }
            }
            // Camel — camel base = createBaseHorseAttributes
            // with MAX_HEALTH 32, MOVEMENT_SPEED 0.09, JUMP_STRENGTH
            // 0.41999998688697815, STEP_HEIGHT 1.5.
            "camel" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(32.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.09000000357627869);
                attrs
                    .ensure(&attr::JUMP_STRENGTH)
                    .set_base_value(0.41999998688697815);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.5);
                attrs
                    .ensure(&attr::SAFE_FALL_DISTANCE)
                    .set_base_value(6.0);
                attrs
                    .ensure(&attr::FALL_DAMAGE_MULTIPLIER)
                    .set_base_value(0.5);
                MobVariant::Camel {
                    tame: false,
                    owner: None,
                    temper: 0,
                    eating: false,
                    standing: false,
                    mouth_open: false,
                    allow_stand_sliding: false,
                    stand_counter: 0,
                    taming_counter: 0,
                    gallop_sound_counter: 0,
                    jump_pending: 0.0,
                    bred: false,
                    dashing: false,
                    last_pose_change_tick: 0,
                    dash_cooldown: 0,
                }
            }
            // Vindicator.createAttributes (`Vindicator`) over
            // Monster.createMonsterAttributes.
            "vindicator" => {
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.3499999940395355);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(12.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(24.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(5.0);
                MobVariant::Vindicator { johnny: false, raider: RaiderState::default() }
            }
            // Pillager.createAttributes (`Pillager`).
            "pillager" => {
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.3499999940395355);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(24.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(5.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(32.0);
                MobVariant::Pillager { charging_crossbow: false, raider: RaiderState::default() }
            }
            // Evoker.createAttributes (`Evoker`).
            "evoker" => {
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.5);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(12.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(24.0);
                MobVariant::Evoker {
                    spell_casting_tick_count: 0,
                    current_spell: 0,
                    raider: RaiderState::default(),
                }
            }
            // Illusioner.createAttributes (`Illusioner`).
            "illusioner" => {
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.5);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(18.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(32.0);
                MobVariant::Illusioner {
                    spell_casting_tick_count: 0,
                    current_spell: 0,
                    raider: RaiderState::default(),
                }
            }
            // Vex.createAttributes (`Vex`).
            "vex" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(14.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(4.0);
                MobVariant::Vex {
                    charging: false,
                    bound_origin: None,
                    has_limited_life: false,
                    limited_life_ticks: 0,
                    owner: None,
                    owner_uuid: None,
                }
            }
            // Guardian.createAttributes (`Guardian`).
            "guardian" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(6.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.5);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(30.0);
                MobVariant::Guardian { moving: false, attack_target: 0 }
            }
            // ElderGuardian.createAttributes (`ElderGuardian`) over
            // Guardian's.
            "elder_guardian" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(8.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(80.0);
                MobVariant::ElderGuardian { moving: false, attack_target: 0 }
            }
            // Shulker.createAttributes (`Shulker`) — a plain Mob.
            "shulker" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(30.0);
                MobVariant::Shulker {
                    attach_face: 0,
                    peek: 0,
                    color: 16,
                    peek_amount: 0.0,
                }
            }
            // SnowGolem.createAttributes (`SnowGolem`) — a plain Mob.
            "snow_golem" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(4.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.20000000298023224);
                MobVariant::SnowGolem { pumpkin: true }
            }
            // `Villager.createAttributes` (`Villager`):
            // `Mob.createMobAttributes` + movement speed 0.5.
            "villager" => {
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.5);
                MobVariant::Villager {
                    profession: "minecraft:none".to_string(),
                    kind: "minecraft:plains".to_string(),
                    level: 1,
                    xp: 0,
                    food_level: 0,
                    inventory: VillagerInventory::default(),
                    unhappy: 0,
                    finalized: false,
                    offers: MerchantOffers::new(),
                    offers_init: false,
                    last_restock: 0,
                    restocks_today: 0,
                    // Re-acquired by `AcquirePoi` on the first tick.
                    job_site: None,
                    next_job_site_scan: 0,
                    last_work_check: 0,
                    last_restock_check_day: 0,
                    // `AcquirePoi` HOME/MEETING scans re-run on the first
                    // tick (transient like the job-site memory).
                    home: None,
                    home_dimension: 0,
                    meeting_point: None,
                    next_home_scan: 0,
                    next_meeting_scan: 0,
                    gossips: GossipContainer::new(),
                    last_gossip_decay: 0,
                    last_gossip_time: 0,
                    sleeping: false,
                    last_slept: 0,
                    last_woken: 0,
                    golem_detected_until: 0,
                    breed_birth_at: 0,
                    // `Villager.assignProfessionWhenSpawned = false`
                    // (`Villager`); only `finalizeSpawn(STRUCTURE)`
                    // sets it.
                    // `MemoryModuleType.POTENTIAL_JOB_SITE` starts absent
                    // (`VillagerGoalPackages` acquires it later).
                    potential_job_site: None,
                }
            }
            // `WanderingTrader` — `Mob.createMobAttributes` + 0.5 movement
            // (`WanderingTrader`).
            "wandering_trader" => {
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.5);
                MobVariant::WanderingTrader {
                    offers: MerchantOffers::new(),
                    offers_init: false,
                    despawn_delay: 0,
                    wander_target: None,
                    inventory: VillagerInventory::default(),
                }
            }
            // `IronGolem.createAttributes` (`IronGolem`) over
            // `Mob.createMobAttributes`.
            "iron_golem" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(100.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(1.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(15.0);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::IronGolem {
                    player_created: false,
                    attack_animation_tick: 0,
                    offer_flower_tick: 0,
                    anger_end_time: 0,
                    anger_target: None,
                    angry_at: None,
                }
            }
            // `WitherBoss.createAttributes` (`WitherBoss`).
            "wither" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(300.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.6000000238418579);
                attrs
                    .ensure(&attr::FLYING_SPEED)
                    .set_base_value(0.6000000238418579);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(40.0);
                attrs.ensure(&attr::ARMOR).set_base_value(4.0);
                MobVariant::Wither {
                    target_a: 0,
                    target_b: 0,
                    target_c: 0,
                    invulnerable_ticks: 0,
                    next_head_update: [0; 2],
                    idle_head_updates: [0; 2],
                    destroy_blocks_tick: 0,
                    main_head_update: 0,
                }
            }
            // `Ravager.createAttributes` (`Ravager`).
            "ravager" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(100.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.3);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(0.75);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(12.0);
                attrs.ensure(&attr::ATTACK_KNOCKBACK).set_base_value(1.5);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(32.0);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                MobVariant::Ravager {
                    attack_tick: 0,
                    stunned_tick: 0,
                    roar_tick: 0,
                    raider: RaiderState::default(),
                }
            }
            // `Warden.createAttributes` (`Warden`).
            "warden" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(500.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(1.0);
                attrs.ensure(&attr::ATTACK_KNOCKBACK).set_base_value(1.5);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(30.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(24.0);
                MobVariant::Warden {
                    client_anger_level: 0,
                    anger: crate::anger_management::AngerManagement::default(),
                    pose: crate::pose::STANDING,
                    vibration: Default::default(),
                }
            }
            // `Breeze.createAttributes` (`Breeze`).
            "breeze" => {
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.6299999952316284);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(30.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(24.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                MobVariant::Breeze {
                    charge_ticks: 0,
                    cooldown: 0,
                    jump: BreezeJump::default(),
                }
            }
            // `Bee.createAttributes` (`Bee`).
            "bee" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(10.0);
                attrs
                    .ensure(&attr::FLYING_SPEED)
                    .set_base_value(0.6000000238418579);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.30000001192092896);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                MobVariant::Bee {
                    has_nectar: false,
                    has_stung: false,
                    ticks_since_pollination: 0,
                    cannot_enter_hive_ticks: 0,
                    crops_grown_since_pollination: 0,
                    time_since_sting: 0,
                    rolling: false,
                    anger_end_time: 0,
                    anger_target: None,
                    angry_at: None,
                    hive_pos: None,
                    flower_pos: None,
                    locate_hive_cooldown: 0,
                    hive_blacklist: Vec::new(),
                    flower_cooldown: 0,
                }
            }
            // `Allay.createAttributes` (`Allay`).
            "allay" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(20.0);
                attrs
                    .ensure(&attr::FLYING_SPEED)
                    .set_base_value(0.10000000149011612);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.10000000149011612);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                MobVariant::Allay {
                    dancing: false,
                    // `Allay.defineSynchedData` (`Allay`): `DATA_CAN_DUPLICATE` starts true.
                    can_duplicate: true,
                    duplication_cooldown: 0,
                    liked_player: None,
                    liked_noteblock: None,
                    liked_noteblock_cooldown: None,
                    item_pickup_cooldown: None,
                    jukebox_pos: None,
                    vibration: Default::default(),
                    // `Allay.inventory = new SimpleContainer(1)` (`Allay`).
                    inventory: VillagerInventory::with_slots(1),
                }
            }
            // `Sniffer.createAttributes` (`Sniffer`).
            "sniffer" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.10000000149011612);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(14.0);
                MobVariant::Sniffer {
                    state: 0,
                    drop_seed_at_tick: 0,
                    state_timer: 0,
                    state_duration: 0,
                    sniff_cooldown: 0,
                    happy: false,
                    sniffing_target: None,
                    explored: Vec::new(),
                }
            }
            // `Tadpole.createAttributes` (`Tadpole`) over
            // `Animal.createAnimalAttributes`.
            "tadpole" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(1.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(6.0);
                MobVariant::Tadpole { from_bucket: false }
            }
            // `Creaking.createAttributes` (`Creaking`).
            "creaking" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(1.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.4000000059604645);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs.ensure(&attr::FOLLOW_RANGE).set_base_value(32.0);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0625);
                MobVariant::Creaking {
                    home_pos: None,
                    can_move: true,
                    is_active: false,
                    is_tearing_down: false,
                    invulnerability_ticks: 0,
                    attack_ticks: 0,
                }
            }
            // `CopperGolem.createAttributes` (`CopperGolem`).
            "copper_golem" => {
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.20000000298023224);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.0);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(12.0);
                MobVariant::CopperGolem {
                    weather_state: 0,
                    state: 0,
                    next_weathering_tick: -1,
                    opened_chest_pos: None,
                    transport_cooldown: 0,
                    visited: Vec::new(),
                    unreachable: Vec::new(),
                    transport_target: None,
                    transport_phase: 0,
                    interaction: 0,
                    ticks_since_reaching: 0,
                    doors_to_close: Vec::new(),
                    door_state: Default::default(),
                }
            }
            // `CamelHusk` inherits `Camel.createAttributes`
            // (`Camel`).
            "camel_husk" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(32.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(0.09000000357627869);
                attrs
                    .ensure(&attr::JUMP_STRENGTH)
                    .set_base_value(0.41999998688697815);
                attrs.ensure(&attr::STEP_HEIGHT).set_base_value(1.5);
                attrs
                    .ensure(&attr::SAFE_FALL_DISTANCE)
                    .set_base_value(6.0);
                attrs
                    .ensure(&attr::FALL_DAMAGE_MULTIPLIER)
                    .set_base_value(0.5);
                MobVariant::CamelHusk {
                    tame: false,
                    owner: None,
                    temper: 0,
                    eating: false,
                    standing: false,
                    mouth_open: false,
                    allow_stand_sliding: false,
                    stand_counter: 0,
                    taming_counter: 0,
                    gallop_sound_counter: 0,
                    jump_pending: 0.0,
                    bred: false,
                    dashing: false,
                    last_pose_change_tick: 0,
                    dash_cooldown: 0,
                }
            }
            // `Parched.createAttributes` (`Parched`) —
            // `AbstractSkeleton.createAttributes` + MAX_HEALTH 16.
            "parched" => {
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(2.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.25);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(16.0);
                MobVariant::Parched
            }
            // `Giant.createAttributes` (`Giant`).
            "giant" => {
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(100.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(0.5);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(50.0);
                attrs.ensure(&attr::CAMERA_DISTANCE).set_base_value(16.0);
                MobVariant::Giant
            }
            // `AbstractNautilus.createAttributes` (`AbstractNautilus:
            // 111-116`) over `Animal.createAnimalAttributes`.
            "nautilus" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(15.0);
                attrs.ensure(&attr::MOVEMENT_SPEED).set_base_value(1.0);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(0.30000001192092896);
                MobVariant::Nautilus { tame: false, owner: None, dash: NautilusDash::default() }
            }
            // `ZombieNautilus.createAttributes` (`ZombieNautilus`).
            "zombie_nautilus" => {
                attrs.ensure(&attr::TEMPT_RANGE);
                attrs.ensure(&attr::MAX_HEALTH).set_base_value(15.0);
                attrs
                    .ensure(&attr::MOVEMENT_SPEED)
                    .set_base_value(1.100000023841858);
                attrs.ensure(&attr::ATTACK_DAMAGE).set_base_value(3.0);
                attrs
                    .ensure(&attr::KNOCKBACK_RESISTANCE)
                    .set_base_value(0.30000001192092896);
                MobVariant::ZombieNautilus { variant: None, dash: NautilusDash::default() }
            }
            _ => return None,
        };
        // `createAttributes` is complete: these bases are the supplier bases `/attribute base reset` restores.
        attrs.mark_supplier_bases();
        // ... and the entries are the TYPE's template, not the entity's map: vanilla's
        // `createAttributes` returns an `AttributeSupplier` (`LivingEntity`),
        // so nothing here is materialized until a runtime `getInstance`/write touches it
        // — which is what `ServerEntity.sendPairingData` reports
        // (`getSyncableAttributes`, `ServerEntity`).
        attrs.seal_supplier();
        let health = attrs.value("max_health") as f32;
        let follow_range = attrs.value("follow_range");
        let mut ai = mc_ai::MobAi::default();
        // `createNavigation` overrides: `Spider` uses
        // WallClimberNavigation; `Phantom` uses FlyingPathNavigation.
        // `Squid`/`AbstractFish` use water-bound navigation;
        // dolphins can breach, frogs/axolotls/turtles use amphibious navigation.
        ai.navigation = match variant {
            MobVariant::Spider { .. } | MobVariant::CaveSpider { .. } => {
                mc_ai::PathNavigation::wall_climber(follow_range)
            }
            MobVariant::Phantom { .. } => mc_ai::PathNavigation::flying(follow_range),
            // `WitherBoss.createNavigation` (`WitherBoss`) —
            // `FlyingPathNavigation`; `Bee.createNavigation` (`Bee:
            // 543-560`) and `Allay.createNavigation`
            // (`Allay`) fly too, and `Parrot.createNavigation`
            // (`Parrot`) does as well.
            MobVariant::Wither { .. }
            | MobVariant::Bee { .. }
            | MobVariant::Allay { .. }
            | MobVariant::Parrot { .. } => mc_ai::PathNavigation::flying(follow_range),
            // `Tadpole.createNavigation` (`Tadpole`) —
            // `WaterBoundPathNavigation`; `AbstractNautilus` navigates in
            // water (`AbstractNautilus.createNavigation`).
            MobVariant::Tadpole { .. }
            | MobVariant::Nautilus { .. }
            | MobVariant::ZombieNautilus { .. } => {
                mc_ai::PathNavigation::water_bound(follow_range, false)
            }
            MobVariant::Squid { .. }
            | MobVariant::GlowSquid { .. }
            | MobVariant::Cod { .. }
            | MobVariant::Salmon { .. }
            | MobVariant::TropicalFish { .. }
            | MobVariant::Pufferfish { .. } => mc_ai::PathNavigation::water_bound(follow_range, false),
            MobVariant::Dolphin { .. } => mc_ai::PathNavigation::water_bound(follow_range, true),
            // `Guardian.createNavigation` (`Guardian`) —
            // `WaterBoundPathNavigation`; the elder inherits it.
            MobVariant::Guardian { .. } | MobVariant::ElderGuardian { .. } => {
                mc_ai::PathNavigation::water_bound(follow_range, false)
            }
            MobVariant::Frog { .. } | MobVariant::Axolotl { .. } | MobVariant::Turtle { .. } => {
                mc_ai::PathNavigation::amphibious(follow_range)
            }
            _ => mc_ai::PathNavigation::ground(follow_range),
        };
        ai.state.follow_range = follow_range;
        ai.state.movement_speed = attrs.value("movement_speed");
        let attr_idx = AttrIdx::from_map(&attrs);
        // `Villager`, `Dolphin` and `Fox` constructors: `setCanPickUpLoot(true)` (`Villager`, `Dolphin`,
        // `Fox`). `AbstractPiglin` does the same for piglin and piglin brute
        // (`AbstractPiglin`, and the save read defaults the key to true).
        let can_pick_up_loot = matches!(variant, MobVariant::Villager { .. } | MobVariant::Piglin { .. } | MobVariant::PiglinBrute { .. })
            || matches!(name.strip_prefix("minecraft:").unwrap_or(name), "dolphin" | "fox");
        Some(Self {
            living: LivingState {
                health,
                absorption: 0.0,
                attributes: attrs,
                effects: EffectMap::new(),
                effect_meta_shadow: None,
                equipment: LazyEquipment::empty(),
                swing_state: Default::default(),
                hurt_time: 0,
                damage_cooldown_time: 0,
                last_hurt: 0.0,
                dead: false,
                death_time: 0,
                last_hurt_by_player: None,
                last_hurt_mob: None,
                last_hurt_by_mob_uuid: None,
                last_hurt_by_mob_ticks: 0,
                fall_distance: 0.0,
                air_supply: 300,
                drop_chances: [0.085; 8],
                fall_fly_ticks: 0,
                fall_flying: false,
                last_equipment: LazyEquipment::empty(),
                stuck: StuckCounts::default(),
                living_flags: 0,
            },
            ai,
            variant,
            // `setPersistenceRequired()` in the type's constructor:
            // `ElderGuardian` (`ElderGuardian`) and `CopperGolem`
            // (`CopperGolem`). The NBT load overwrites it
            // (`mob_from_nbt`'s `PersistenceRequired`), like vanilla's
            // `Mob.readAdditionalSaveData` (`Mob`).
            persistence_required: matches!(
                name.strip_prefix("minecraft:").unwrap_or(name),
                "elder_guardian" | "copper_golem"
            ),
            ambient_sound_time: 0,
            gallop_sound_counter: 0,
            crystal_sound_intensity: 0.0,
            last_crystal_sound_tick: 0,
            type_id_cache: std::sync::atomic::AtomicU16::new(u16::MAX),
            attr_idx,
            no_action_time: 0,
            affliction_time: 0,
            conversion_time: -1,
            converting: false,
            no_jump_delay: 0,
            activated_tick: i32::MIN as i64,
            activated_immunity_tick: i32::MIN as i64,
            default_activation_state: false,
            is_temporarily_active: false,
            ear_checked_tick: i32::MIN as i64,
            ear_checked_active: false,
            can_pick_up_loot,
            left_handed: false,
            no_ai: false,
            death_loot_table: None,
            death_loot_table_seed: 0,
            age: 0,
            forced_age: 0,
            age_locked: false,
            forced_age_timer: 0,
            age_lock_particle_timer: 0,
            in_love: 0,
            love_cause: None,
            dropped_skulls: false,
            horizontal_collision: false,
            leash: None,
            combat: None,
            last_climbable: None,
        })
    }

    /// `Mob.removeWhenFarAway` (Mob) — true unless overridden.
    /// `Animal.removeWhenFarAway` returns false for the whole animal
    /// hierarchy (`Animal`); the exceptions are `Chicken`
    /// (jockeys), `Cat`/`Ocelot` (untamed after 2400 ticks) and `Axolotl`
    /// (not from a bucket, not named). Water mobs (squid, dolphin) and the
    /// bat keep the `Mob` default; the fish family also keeps named or
    /// bucket-caught mobs (`AbstractFish`).
    /// `has_custom_name` is `Entity.hasCustomName()` (`Entity`).
    pub fn remove_when_far_away(&self, tick_count: i32, dist_sqr: f64, has_custom_name: bool) -> bool {
        match self.variant {
            // `Raider.removeWhenFarAway` (`Raider`):
            // `getCurrentRaid() == null ? super.removeWhenFarAway(distSqr) : false`.
            // Every `Raider` subclass takes it — the `AbstractIllager`s, `Witch`
            // (`Witch`) and `Ravager` (`Ravager`) — and their
            // `super` is `PatrollingMonster.removeWhenFarAway`
            // (`PatrollingMonster`): `!this.patrolling || distSqr > 16384.0`.
            // `raid_id` is `getCurrentRaid()`.
            MobVariant::Vindicator { raider, .. }
            | MobVariant::Pillager { raider, .. }
            | MobVariant::Evoker { raider, .. }
            | MobVariant::Illusioner { raider, .. }
            | MobVariant::Witch { raider, .. }
            | MobVariant::Ravager { raider, .. } => {
                raider.raid_id.is_none() && (!raider.patrolling || dist_sqr > 16384.0)
            }
            // `Chicken.removeWhenFarAway` (`Chicken`).
            MobVariant::Chicken { jockey, .. } => jockey,
            // `Cat.removeWhenFarAway` (`Cat`).
            MobVariant::Cat { tame, .. } => !tame && tick_count > 2400,
            // `Ocelot.removeWhenFarAway` (`Ocelot`).
            MobVariant::Ocelot { trusting, .. } => !trusting && tick_count > 2400,
            // `Axolotl.removeWhenFarAway` (`Axolotl`):
            // `!this.fromBucket() && !this.hasCustomName()`.
            MobVariant::Axolotl { from_bucket, .. } => !from_bucket && !has_custom_name,
            // `AbstractFish.removeWhenFarAway` (`AbstractFish`) —
            // the same `!fromBucket() && !hasCustomName()` for every fish.
            MobVariant::Cod { from_bucket }
            | MobVariant::Salmon { from_bucket, .. }
            | MobVariant::TropicalFish { from_bucket, .. }
            | MobVariant::Pufferfish { from_bucket, .. } => !from_bucket && !has_custom_name,
            // `Animal.removeWhenFarAway` (`Animal`).
            MobVariant::Sheep { .. }
            | MobVariant::Cow { .. }
            | MobVariant::Mooshroom { .. }
            | MobVariant::Pig { .. }
            | MobVariant::Rabbit { .. }
            | MobVariant::Wolf { .. }
            | MobVariant::Fox { .. }
            | MobVariant::Parrot { .. }
            | MobVariant::Goat { .. }
            | MobVariant::Frog { .. }
            | MobVariant::Armadillo { .. }
            | MobVariant::Turtle { .. }
            | MobVariant::PolarBear { .. }
            | MobVariant::Panda { .. } => false,
            // `Villager.removeWhenFarAway` (`Villager`) — false.
            MobVariant::Villager { .. } => false,
            // `ZombieVillager.removeWhenFarAway` (`ZombieVillager`):
            // `!this.isConverting() && this.villagerXp == 0` — a converting
            // zombie villager (or one carrying villager XP) survives the
            // despawn sweep; a plain one keeps the `Mob` default. The port's
            // `isConverting()` is `conversion_time >= 0` (`DATA_CONVERTING_ID`,
            // ), next to `conversion_tick`'s `conversion_time < 0`
            // guard.
            MobVariant::ZombieVillager { conversion_time, xp, .. } => {
                conversion_time < 0 && xp == 0
            }
            // `Animal.removeWhenFarAway` (`Animal`) — the bee and sniffer.
            MobVariant::Bee { .. } | MobVariant::Sniffer { .. } => false,
            // `AbstractGolem.removeWhenFarAway` (`AbstractGolem`) — iron, snow and
            // copper golems never despawn on distance. `Shulker extends AbstractGolem` (`Shulker`),
            // so it takes the same override and is never removed by distance either.
            MobVariant::IronGolem { .. }
            | MobVariant::SnowGolem { .. }
            | MobVariant::CopperGolem { .. }
            | MobVariant::Shulker { .. } => false,
            // `AbstractNautilus.removeWhenFarAway` (`AbstractNautilus`) — true. The nautilus
            // family is a `TamableAnimal`, not an `Animal`, so it takes no `Animal` override; a tame
            // nautilus is persistent instead (`requiresCustomPersistence`, `AbstractNautilus`).
            MobVariant::Nautilus { .. } | MobVariant::ZombieNautilus { .. } => true,
            MobVariant::CamelHusk { .. } => true,
            // `ZombieHorse.removeWhenFarAway` (`ZombieHorse`) — true, so the
            // undead horse despawns like a monster.
            MobVariant::ZombieHorse { .. } => true,
            // `WanderingTrader.removeWhenFarAway` — false.
            MobVariant::WanderingTrader { .. } => false,
            // `Warden.removeWhenFarAway` (`Warden`) — false, so a
            // warden never despawns on distance however far the players go.
            MobVariant::Warden { .. } => false,
            // `Allay.removeWhenFarAway` (`Allay`) — false.
            MobVariant::Allay { .. } => false,
            // The equine rideables are `Animal`s
            // (`AbstractHorse extends Animal`, `AbstractHorse`;
            // `Camel extends Animal`, `Camel`) →
            // `Animal.removeWhenFarAway` false
            // (`Animal`).
            MobVariant::Horse { .. }
            | MobVariant::Donkey { .. }
            | MobVariant::Mule { .. }
            | MobVariant::SkeletonHorse { .. }
            | MobVariant::Llama { .. }
            | MobVariant::TraderLlama { .. }
            | MobVariant::Camel { .. } => false,
            // Monsters, the bat and the water mobs keep the `true` default.
            _ => true,
        }
    }

    /// `Mob.DATA_MOB_FLAGS_ID` (`Mob`, defined to 0):
    /// NO_AI 1, LEFTHANDED 2, AGGRESSIVE 4. The byte is STORED and
    /// `setNoAi`/`setLeftHanded`/`setAggressive` read-modify-write it
    /// (`Mob`), so every push must carry all three bits — the
    /// port keeps the three stored sources and builds the byte from them.
    pub fn mob_flags_byte(&self) -> i8 {
        (if self.no_ai { 1 } else { 0 })
            | (if self.left_handed { 2 } else { 0 })
            | (if self.ai.state.aggressive { 4 } else { 0 })
    }

    /// `DATA_POSE` (id 6, `Entity.defineSynchedData`, `Entity`).
    /// The port models the villager's `Pose.SLEEPING` (`startSleeping`,
    /// `LivingEntity`), the warden's behaviour poses
    /// (`Warden`), and `Pose.DYING` once the mob is dead: `LivingEntity.die` ends with
    /// `setPose(Pose.DYING)` (`LivingEntity`). Everything else stays `STANDING`.
    pub fn pose(&self) -> i32 {
        if self.living.dead {
            return crate::pose::DYING;
        }
        match &self.variant {
            MobVariant::Villager { sleeping: true, .. } => 2,
            MobVariant::Warden { pose, .. } => *pose,
            _ => crate::pose::STANDING,
        }
    }

    /// Synced-data items from `LivingEntity`/`Mob`/the type's
    /// `defineSynchedData`. Ids 0 (shared flags) and 1 (air supply) are
    /// pushed by `NonPlayerEntity::full_meta`; the AI flag byte (15) here.
    pub fn metadata(&self, out: &mut MetaOut) {
        let l = &self.living;
        // `LivingEntity.DATA_POSE` (id 6) is `NonPlayerEntity::full_meta`'s
        // base slot (fed by [`MobData::pose`]); the sleeping pos follows.
        let sleeping_pos = match &self.variant {
            MobVariant::Villager { sleeping: true, home: Some((x, y, z)), .. } => {
                Some(mc_data::math::BlockPos::new(*x, *y, *z))
            }
            _ => None,
        };
        // Ids are assigned by `SynchedEntityData.defineId` through the global
        // `ClassTreeIdRegistry` (superclass chain registered first), which for
        // Entity(0-7) → LivingEntity(8-14) → Mob(15) yields:
        //
        // `DATA_LIVING_ENTITY_FLAGS` (`LivingEntity`, default 0 at
        // ) is STORED entity data: this list carries every declared
        // accessor (the layout guard pins it) at its stored value, and the
        // dirty path only pushes it when `LivingState::set_living_entity_flag`
        // changes the byte.
        out.push(EntityDataItem::new(8, EntityDataValue::Byte(l.living_flags)));
        out.push(EntityDataItem::new(9, EntityDataValue::Float(l.health))); // DATA_HEALTH_ID
        // `synchronizeVisibleEffects` (`LivingEntity`): one
        // `entity_effect` color particle per visible effect.
        let particles: Vec<ParticleOptions> = l
            .effects
            .values()
            .filter(|e| e.visible)
            .map(|e| {
                ParticleOptions::named(
                    "minecraft:entity_effect",
                    ParticleData::Color(effect_particle_color(e)),
                )
            })
            .collect();
        out.push(EntityDataItem::new(10, EntityDataValue::Particles(particles)));
        out.push(EntityDataItem::new(
            11,
            // `LivingEntity.areAllEffectsAmbient` (`LivingEntity`)
            // — but the synched value is only written by
            // `updateSynchronizedMobEffectParticles` (an effects-changed
            // event), so an effect-less entity keeps the `false` default.
            EntityDataValue::Boolean(
                !l.effects.is_empty()
                    && mc_rules::effects::all_effects_ambient(l.effects.values()),
            ),
        ));
        // `LivingEntity.DATA_ARROW_COUNT_ID` (12) and `DATA_STINGER_COUNT_ID` (13) are stored entity data
        // (`LivingEntity`); the pairing carries them at their current value.
        out.push(EntityDataItem::new(12, EntityDataValue::Int(l.stuck.arrows)));
        out.push(EntityDataItem::new(13, EntityDataValue::Int(l.stuck.stingers)));
        out.push(EntityDataItem::new(14, EntityDataValue::OptionalBlockPos(sleeping_pos))); // SLEEPING_POS_ID
        // `Mob.DATA_MOB_FLAGS_ID` (`Mob`): NO_AI 1,
        // LEFTHANDED 2, AGGRESSIVE 4 — one stored byte, all bits.
        out.push(EntityDataItem::new(15, EntityDataValue::Byte(self.mob_flags_byte())));
        // `AgeableMob.isBaby()` = `getAge() < 0` (`AgeableMob`).
        let is_baby = self.age < 0;
        let age_locked = self.age_locked;
        match self.variant {
            // 26.4 Zombie ids 16-19: DATA_BABY_ID (16), DATA_SPECIAL_TYPE_ID (17),
            // DATA_DROWNED_CONVERSION_ID (18), DATA_FROSTBITE_CONVERSION_ID (19).
            MobVariant::Zombie { baby, conversion, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(0)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(conversion >= 0)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(false)));
            }
            // Husk/Drowned share Zombie's synched data (16-19).
            MobVariant::Husk { baby } | MobVariant::Drowned { baby } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(0)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(false)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(false)));
            }
            // 26.4 ZombieVillager: Zombie's 16-19 then DATA_CONVERTING_ID (20),
            // DATA_VILLAGER_DATA (21) and DATA_VILLAGER_DATA_FINALIZED (22).
            MobVariant::ZombieVillager {
                baby,
                conversion_time,
                ref kind,
                ref profession,
                level,
                finalized,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(0)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(false)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(false)));
                out.push(EntityDataItem::new(
                    20,
                    EntityDataValue::Boolean(conversion_time != -1),
                ));
                out.push(EntityDataItem::new(
                    21,
                    EntityDataValue::VillagerData {
                        villager_type: villager_type_id(kind),
                        profession: villager_profession_id(profession),
                        level,
                    },
                ));
                out.push(EntityDataItem::new(22, EntityDataValue::Boolean(finalized)));
            }
            // ZombifiedPiglin shares Zombie's 16-19.
            MobVariant::ZombifiedPiglin { baby, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(0)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(false)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(false)));
            }
            // Skeleton — DATA_STRAY_CONVERSION_ID (16). `ConversionTracker.setConverting`
            // keeps it equal to `converting` (`ConversionTracker`).
            MobVariant::Skeleton => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(self.converting)));
            }
            // Stray / WitherSkeleton — no synched data beyond
            // AbstractSkeleton, which defines none.
            MobVariant::Stray | MobVariant::WitherSkeleton => {}
            // Bogged — DATA_SHEARED (16); AbstractSkeleton adds
            // no ids of its own, so it is Bogged's first id.
            MobVariant::Bogged { sheared } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(sheared)));
            }
            // Creeper.
            MobVariant::Creeper { swell, ignited, powered, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Int(swell)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(powered)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(ignited)));
            }
            // Slime now extends AbstractCubeMob (26.2): the chain runs
            // PathfinderMob → AgeableMob (DATA_BABY 16 + AGE_LOCKED 17,
            // both defined false — `AgeableMob`) →
            // AbstractCubeMob.ID_SIZE (18).
            MobVariant::Slime { size, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(size)));
            }
            // AgeableMob.DATA_BABY_ID (16) + AGE_LOCKED (17)
            // (AgeableMob — `isBaby()` = `getAge() < 0`)
            // then Sheep.
            MobVariant::Sheep { color, sheared } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte((color & 15 | if sheared { 16 } else { 0 }) as i8),
                ));
            }
            // AgeableMob(16 baby, 17 age-locked); Cow variant(18)
            // + sound(19); Pig boost(18), variant(19), sound(20).
            // Spider — DATA_FLAGS_ID (16), bit 0 = climbing.
            MobVariant::Spider { climbing } | MobVariant::CaveSpider { climbing } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Byte(if climbing { 1 } else { 0 }),
                ));
            }
            // Enderman — DATA_CARRY_STATE (16),
            // DATA_CREEPY (17), DATA_STARED_AT (18).
            MobVariant::Enderman { carried, creepy, stared_at, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::OptionalBlockState(carried)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(creepy)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(stared_at)));
            }
            // Raider IS_CELEBRATING (16) + Witch
            // DATA_USING_ITEM (17).
            MobVariant::Witch { using_item, raider, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(raider.celebrating)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(using_item)));
            }
            // `MagmaCube` inherits the 26.2 cube chain too (AgeableMob 16-17,
            // AbstractCubeMob.ID_SIZE 18 — same as Slime).
            MobVariant::MagmaCube { size, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(size)));
            }
            // SulfurCube: the cube ids above plus `MAX_FUSE` (19, INT,
            // `SulfurCube`) and `FROM_BUCKET` (20, BOOLEAN)
            // — `defineSynchedData` (`SulfurCube`) registers
            // them in that order after `AbstractCubeMob.ID_SIZE` (18).
            MobVariant::SulfurCube { size, from_bucket, max_fuse, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(size)));
                out.push(EntityDataItem::new(19, EntityDataValue::Int(max_fuse)));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(from_bucket)));
            }
            // Silverfish/Endermite define no synched data of their own
            // (`Silverfish`, `Endermite`).
            MobVariant::Silverfish | MobVariant::Endermite { .. } => {}
            // Phantom — ID_SIZE (16).
            MobVariant::Phantom { size } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Int(size)));
            }
            MobVariant::Cow { ref variant, ref sound_variant } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                push_variant_pair(
                    out,
                    18,
                    19,
                    23,
                    24,
                    "minecraft:cow_variant",
                    "minecraft:cow_sound_variant",
                    variant,
                    sound_variant,
                    "minecraft:temperate",
                    "minecraft:classic",
                );
            }
            MobVariant::Pig { boost_total, ref variant, ref sound_variant, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(boost_total))); // DATA_BOOST_TIME
                push_variant_pair(
                    out,
                    19,
                    20,
                    28,
                    29,
                    "minecraft:pig_variant",
                    "minecraft:pig_sound_variant",
                    variant,
                    sound_variant,
                    "minecraft:temperate",
                    "minecraft:classic",
                );
            }
            // MushroomCow — `DATA_TYPE` 18.
            MobVariant::Mooshroom { variant, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(variant as i32)));
            }
            // Chicken — variant(18) + sound variant(19).
            MobVariant::Chicken { ref variant, ref sound_variant, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                push_variant_pair(
                    out,
                    18,
                    19,
                    30,
                    31,
                    "minecraft:chicken_variant",
                    "minecraft:chicken_sound_variant",
                    variant,
                    sound_variant,
                    "minecraft:temperate",
                    "minecraft:classic",
                );
            }
            // Rabbit — `DATA_TYPE_ID` 18.
            MobVariant::Rabbit { variant, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(variant)));
            }
            // TamableAnimal flags(18: bit0 sitting,
            // bit2 tame) + owner(19); Wolf —
            // interested(20), collar(21), anger-end-time(22),
            // variant(23), sound-variant(24) in declaration
            // order.
            MobVariant::Wolf {
                ref variant, ref sound_variant, tame, owner, collar, sitting, interested, anger_end_time, ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Byte(tame_flags(sitting, tame))));
                out.push(EntityDataItem::new(
                    19,
                    EntityDataValue::OptionalLivingEntity(0, owner),
                ));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(interested)));
                out.push(EntityDataItem::new(21, EntityDataValue::Int(collar as i32)));
                out.push(EntityDataItem::new(22, EntityDataValue::Long(anger_end_time)));
                push_variant_pair(
                    out,
                    23,
                    24,
                    25,
                    26,
                    "minecraft:wolf_variant",
                    "minecraft:wolf_sound_variant",
                    variant,
                    sound_variant,
                    "minecraft:pale",
                    "minecraft:classic",
                );
            }
            // Cat — variant(20), lying(21),
            // relaxed(22), collar(23), sound-variant(24) in
            // declaration order. The two holders are pushed
            // inline (not `push_variant_pair`) so the emitted
            // list stays index-sorted.
            MobVariant::Cat {
                ref variant, ref sound_variant, tame, owner, collar, sitting, lying, relaxed, sitting_pose, ..
            } => {
                let holder = |reg: &str, name: &str| {
                    mc_data::synced::entry_id(reg, name).unwrap_or(0) as i32
                };
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(tame_flags(sitting || sitting_pose, tame)),
                ));
                out.push(EntityDataItem::new(
                    19,
                    EntityDataValue::OptionalLivingEntity(0, owner),
                ));
                out.push(EntityDataItem::new(
                    20,
                    EntityDataValue::VariantHolder {
                        kind: 21, // CAT_VARIANT
                        holder: holder(
                            "minecraft:cat_variant",
                            // `Cat.DEFAULT_VARIANT` is `CatVariants.BLACK`
                            // (`Cat`), the value
                            // `VariantUtils.getDefaultOrAny` registers and a
                            // wild spawn re-picks (`finalizeSpawn`).
                            variant.as_deref().unwrap_or("minecraft:black"),
                        ),
                    },
                ));
                out.push(EntityDataItem::new(21, EntityDataValue::Boolean(lying)));
                out.push(EntityDataItem::new(22, EntityDataValue::Boolean(relaxed)));
                out.push(EntityDataItem::new(23, EntityDataValue::Int(collar as i32)));
                out.push(EntityDataItem::new(
                    24,
                    EntityDataValue::VariantHolder {
                        kind: 22, // CAT_SOUND_VARIANT
                        holder: holder("minecraft:cat_sound_variant", "minecraft:classic"),
                    },
                ));
                let _ = sound_variant;
            }
            // Ocelot — `DATA_TRUSTING` 18.
            MobVariant::Ocelot { trusting, sitting } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(trusting)));
                let _ = sitting;
            }
            // Fox — type(18), flags(19: bit0
            // sitting, bit2 sleeping, bit3 crouching, bit4
            // interested — `Fox.setSitting/...` bit order),
            // trusted0(20)/trusted1(21) unmodelled, in
            // declaration order.
            MobVariant::Fox {
                kind,
                sitting,
                sleeping,
                crouching,
                interested,
                faceplanted,
                pouncing,
                defending,
                trusted,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(kind)));
                // `Fox.DATA_FLAGS_ID` (`Fox`, `setFlag`).
                let flags = fox_flags_byte(sitting, crouching, interested, pouncing, sleeping, faceplanted, defending);
                out.push(EntityDataItem::new(19, EntityDataValue::Byte(flags)));
                out.push(EntityDataItem::new(20, EntityDataValue::OptionalLivingEntity(0, trusted[0])));
                out.push(EntityDataItem::new(21, EntityDataValue::OptionalLivingEntity(0, trusted[1])));
            }
            // TamableAnimal flags(18)/owner(19) + Parrot variant(20).
            MobVariant::Parrot { variant, tame, owner, sitting } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Byte(tame_flags(sitting, tame))));
                out.push(EntityDataItem::new(
                    19,
                    EntityDataValue::OptionalLivingEntity(0, owner),
                ));
                out.push(EntityDataItem::new(20, EntityDataValue::Int(variant)));
            }
            // `Bat extends AmbientCreature` — no AgeableMob ids; the flags
            // byte is Bat's first id at 16 (`Bat:defineSynchedData`).
            MobVariant::Bat { resting } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Byte(if resting { 1 } else { 0 }),
                ));
            }
            // Goat — screaming(18), left horn(19), right horn(20).
            MobVariant::Goat { screaming, left_horn, right_horn, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(screaming)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(left_horn)));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(right_horn)));
            }
            // Frog — variant(18) + the tongue target(19, unmodelled).
            MobVariant::Frog { variant, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::VariantHolder {
                        kind: 27,
                        holder: frog_variant_id(variant),
                    },
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::OptionalUnsignedInt(None)));
            }
            // Axolotl — variant(18), playing dead(19), from bucket(20).
            MobVariant::Axolotl { variant, playing_dead, from_bucket, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(variant)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(playing_dead)));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(from_bucket)));
            }
            // Armadillo — `ARMADILLO_STATE`(18).
            MobVariant::Armadillo { state, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::ArmadilloState(state)));
            }
            // Turtle — has egg(18), laying egg(19).
            MobVariant::Turtle { has_egg, laying_egg } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(has_egg)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(laying_egg)));
            }
            // PolarBear — standing(18).
            MobVariant::PolarBear { standing, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(standing)));
            }
            // Panda — unhappy(18), sneeze(19),
            // eat(20), main-gene(21), hidden-gene(22),
            // flags(23) in declaration order.
            MobVariant::Panda { main_gene, hidden_gene, flags, unhappy_counter, sneeze_counter, eat_counter, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(unhappy_counter)));
                out.push(EntityDataItem::new(19, EntityDataValue::Int(sneeze_counter)));
                out.push(EntityDataItem::new(20, EntityDataValue::Int(eat_counter)));
                out.push(EntityDataItem::new(21, EntityDataValue::Byte(main_gene as i8)));
                out.push(EntityDataItem::new(22, EntityDataValue::Byte(hidden_gene as i8)));
                out.push(EntityDataItem::new(23, EntityDataValue::Byte(flags as i8)));
            }
            // Squid — AgeableWaterCreature ids only.
            MobVariant::Squid { .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
            }
            // GlowSquid — `DATA_DARK_TICKS_REMAINING`
            // (18, INT; 0 = not dark).
            MobVariant::GlowSquid { dark, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(if dark { 1 } else { 0 })));
            }
            // Dolphin — got fish(18), moistness(19).
            MobVariant::Dolphin { moistness, got_fish } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(got_fish)));
                out.push(EntityDataItem::new(19, EntityDataValue::Int(moistness)));
            }
            // `WaterAnimal` is not an `AgeableMob`: the first own id is 16.
            // AbstractFish's `FROM_BUCKET` (16) then Cod adds nothing,
            // Salmon `DATA_TYPE`(17), TropicalFish variant(17), Pufferfish
            // `PUFF_STATE`(17).
            MobVariant::Cod { from_bucket } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(from_bucket)));
            }
            MobVariant::Salmon { size, from_bucket } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(from_bucket)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(size)));
            }
            MobVariant::TropicalFish { variant, from_bucket, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(from_bucket)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(variant)));
            }
            MobVariant::Pufferfish { puff, from_bucket, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(from_bucket)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(puff)));
            }
            MobVariant::Blaze { charged, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Byte(i8::from(charged))));
            }
            MobVariant::Ghast { charging, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(charging)));
            }
            MobVariant::HappyGhast { leash_holder, stays_still, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(leash_holder)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(stays_still)));
            }
            MobVariant::Piglin { baby, immune_to_zombification, charging_crossbow, dancing, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(immune_to_zombification)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(baby)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(charging_crossbow)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(dancing)));
            }
            MobVariant::PiglinBrute { immune_to_zombification, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(immune_to_zombification)));
            }
            MobVariant::Hoglin { immune_to_zombification, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(immune_to_zombification)));
            }
            MobVariant::Zoglin { baby } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(baby)));
            }
            MobVariant::Strider { boost_total, suffocating, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(boost_total)));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(suffocating)));
            }
            // `Raider.IS_CELEBRATING` (`Raider`, id 16) is defined by
            // Raider for every subclass; `AbstractIllager` adds none.
            MobVariant::Vindicator { raider, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Boolean(raider.celebrating),
                ));
            }
            // `Pillager.IS_CHARGING_CROSSBOW` (`Pillager`) — the first
            // id after Raider's.
            MobVariant::Pillager { charging_crossbow, raider } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Boolean(raider.celebrating),
                ));
                out.push(EntityDataItem::new(
                    17,
                    EntityDataValue::Boolean(charging_crossbow),
                ));
            }
            // `SpellcasterIllager.DATA_SPELL_CASTING_ID` — id 17.
            MobVariant::Evoker { current_spell, raider, .. }
            | MobVariant::Illusioner { current_spell, raider, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Boolean(raider.celebrating),
                ));
                out.push(EntityDataItem::new(
                    17,
                    EntityDataValue::Byte(current_spell as i8),
                ));
            }
            // `Vex.DATA_FLAGS_ID` (`Vex`) — bit 0 `FLAG_IS_CHARGING`.
            MobVariant::Vex { charging, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Byte(if charging { 1 } else { 0 }),
                ));
            }
            // `Guardian.DATA_ID_MOVING` (16) / `DATA_ID_ATTACK_TARGET` (17)
            // (`Guardian`); the elder inherits both.
            MobVariant::Guardian { moving, attack_target }
            | MobVariant::ElderGuardian { moving, attack_target } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(moving)));
                out.push(EntityDataItem::new(
                    17,
                    EntityDataValue::Int(attack_target),
                ));
            }
            // `Shulker.DATA_ATTACH_FACE_ID` (16) / `DATA_PEEK_ID` (17) /
            // `DATA_COLOR_ID` (18) (`Shulker`).
            MobVariant::Shulker { attach_face, peek, color, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Direction(mc_protocol::Direction(attach_face)),
                ));
                out.push(EntityDataItem::new(
                    17,
                    EntityDataValue::Byte(peek as i8),
                ));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(color as i8),
                ));
            }
            // `SnowGolem.DATA_PUMPKIN_ID` (`SnowGolem`) — bit 4.
            MobVariant::SnowGolem { pumpkin } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Byte(if pumpkin { 16 } else { 0 }),
                ));
            }
            // `Villager` — AgeableMob 16-17, then the
            // unhappy counter (18), `DATA_VILLAGER_DATA` (19) and
            // `DATA_VILLAGER_DATA_FINALIZED` (20).
            MobVariant::Villager { ref kind, ref profession, level, unhappy, finalized, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(unhappy)));
                out.push(EntityDataItem::new(19, villager_data_value(kind, profession, level)));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(finalized)));
            }
            // `WanderingTrader` — `AbstractVillager`'s synched data only
            // (AgeableMob 16/17 + the unhappy counter 18).
            MobVariant::WanderingTrader { .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(0)));
            }
            // `AbstractHorse.DATA_ID_FLAGS` (18, BYTE): bit 2 tamed,
            // bit 8 bred, bit 16 eating, bit 32 standing,
            // bit 64 mouth-open (`AbstractHorse`).
            MobVariant::Horse {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                variant,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(horse_flags(tame, bred, eating, standing, mouth_open)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::Int(variant)));
            }
            MobVariant::Donkey {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                chested,
                ..
            }
            | MobVariant::Mule {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                chested,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(horse_flags(tame, bred, eating, standing, mouth_open)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(chested)));
            }
            MobVariant::SkeletonHorse {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                ..
            }
            | MobVariant::ZombieHorse {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(horse_flags(tame, bred, eating, standing, mouth_open)),
                ));
            }
            // `Llama.DATA_STRENGTH_ID` (20, INT) and
            // `DATA_VARIANT_ID` (21, INT) (`Llama`).
            MobVariant::Llama {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                chested,
                strength,
                llama_variant,
                ..
            }
            | MobVariant::TraderLlama {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                chested,
                strength,
                llama_variant,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(horse_flags(tame, bred, eating, standing, mouth_open)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(chested)));
                out.push(EntityDataItem::new(20, EntityDataValue::Int(strength)));
                // `Llama.DATA_VARIANT_ID` (21) — the vanilla
                // class registers it with
                // `EntityDataSerializers.INT`
                // (`Llama`); the registry enum id
                // rides in the plain int.
                out.push(EntityDataItem::new(21, EntityDataValue::Int(llama_variant)));
            }
            // `Camel.DASH` (19, BOOL) and `LAST_POSE_CHANGE_TICK`
            // (20, LONG) (`Camel`).
            MobVariant::Camel {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                dashing,
                last_pose_change_tick,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(horse_flags(tame, bred, eating, standing, mouth_open)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(dashing)));
                out.push(EntityDataItem::new(
                    20,
                    EntityDataValue::Long(last_pose_change_tick),
                ));
            }
            // `CamelHusk` inherits `Camel`'s synched data; `isBaby()` is
            // always false (`CamelHusk`), so 16 is constant.
            MobVariant::CamelHusk {
                tame,
                bred,
                eating,
                standing,
                mouth_open,
                dashing,
                last_pose_change_tick,
                ..
            } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(false)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(false)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(horse_flags(tame, bred, eating, standing, mouth_open)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::Boolean(dashing)));
                out.push(EntityDataItem::new(
                    20,
                    EntityDataValue::Long(last_pose_change_tick),
                ));
            }
            // `IronGolem.DATA_FLAGS_ID` (16, byte; bit 0 `PLAYER_CREATED`)
            // (`IronGolem`).
            MobVariant::IronGolem { player_created, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Byte(if player_created { 1 } else { 0 }),
                ));
            }
            // `WitherBoss` — `DATA_TARGET_A/B/C` (16-18) and
            // `DATA_ID_INV` (19).
            MobVariant::Wither { target_a, target_b, target_c, invulnerable_ticks, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Int(target_a)));
                out.push(EntityDataItem::new(17, EntityDataValue::Int(target_b)));
                out.push(EntityDataItem::new(18, EntityDataValue::Int(target_c)));
                out.push(EntityDataItem::new(
                    19,
                    EntityDataValue::Int(invulnerable_ticks),
                ));
            }
            // `Raider.IS_CELEBRATING` (16) — `Ravager` adds no ids
            // (`Ravager`).
            MobVariant::Ravager { raider, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Boolean(raider.celebrating),
                ));
            }
            // `Warden.CLIENT_ANGER_LEVEL` (`Warden`).
            MobVariant::Warden { client_anger_level, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::Int(client_anger_level),
                ));
            }
            // `Breeze` defines no synched data (`Breeze`).
            MobVariant::Breeze { .. } => {}
            // `Bee` — AgeableMob 16/17, then
            // the flags byte (18: bit 1 roll(2), bit 2
            // has-stung(4), bit 3 has-nectar(8)) and the
            // anger end time (19, LONG).
            MobVariant::Bee { has_nectar, has_stung, rolling, anger_end_time, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                let flags = bee_flags_byte(rolling, has_stung, has_nectar);
                out.push(EntityDataItem::new(18, EntityDataValue::Byte(flags)));
                out.push(EntityDataItem::new(19, EntityDataValue::Long(anger_end_time)));
            }
            // `Allay` — `DATA_DANCING` (16) and
            // `DATA_CAN_DUPLICATE` (17).
            MobVariant::Allay { dancing, can_duplicate, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(dancing)));
                out.push(EntityDataItem::new(
                    17,
                    EntityDataValue::Boolean(can_duplicate),
                ));
            }
            // `Sniffer` — AgeableMob 16/17, then
            // `DATA_STATE` (18) and `DATA_DROP_SEED_AT_TICK`
            // (19).
            MobVariant::Sniffer { state, drop_seed_at_tick, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(18, EntityDataValue::SnifferState(state)));
                out.push(EntityDataItem::new(
                    19,
                    EntityDataValue::Int(drop_seed_at_tick),
                ));
            }
            // `Tadpole`: AbstractFish's `FROM_BUCKET` (16) then
            // the tadpole's own `AGE_LOCKED` (17).
            MobVariant::Tadpole { from_bucket } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(from_bucket)));
                // `Tadpole.defineSynchedData` defines its own `AGE_LOCKED` (17)
                // after `AbstractFish`'s `FROM_BUCKET` (16) — the tadpole is not
                // an `AgeableMob`, so its accessor sits one id lower than theirs
                // (`Tadpole`). `aiStep` only ages an
                // unlocked tadpole.
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
            }
            // `Creaking` — `CAN_MOVE` (16), `IS_ACTIVE` (17),
            // `IS_TEARING_DOWN` (18) and `HOME_POS` (19).
            MobVariant::Creaking { can_move, is_active, is_tearing_down, home_pos, .. } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(can_move)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(is_active)));
                out.push(EntityDataItem::new(18, EntityDataValue::Boolean(is_tearing_down)));
                out.push(EntityDataItem::new(19, EntityDataValue::OptionalBlockPos(home_pos)));
            }
            // `CopperGolem` — `DATA_WEATHER_STATE` (16) and
            // `COPPER_GOLEM_STATE` (17).
            MobVariant::CopperGolem { weather_state, state, .. } => {
                out.push(EntityDataItem::new(
                    16,
                    EntityDataValue::WeatheringCopperState(filtered_copper_weather(weather_state)),
                ));
                out.push(EntityDataItem::new(
                    17,
                    EntityDataValue::CopperGolemState(filtered_copper_state(state)),
                ));
            }
            // `Parched`/`Giant` define no synched data.
            MobVariant::Parched | MobVariant::Giant => {}
            // `AbstractNautilus extends TamableAnimal`
            // (`AbstractNautilus`): AgeableMob
            // 16/17, `TamableAnimal.DATA_FLAGS_ID` (18) + the
            // owner reference (19), then `DASH` (20, BOOLEAN).
            MobVariant::Nautilus { tame, owner, dash } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(tame_flags(false, tame)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::OptionalLivingEntity(0, owner)));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(dash.dashing)));
            }
            // `ZombieNautilus` — AbstractNautilus
            // ids (16-19 + `DASH` at 20), then
            // `DATA_VARIANT_ID` (21) as a
            // `ZOMBIE_NAUTILUS_VARIANT` holder.
            MobVariant::ZombieNautilus { ref variant, dash } => {
                out.push(EntityDataItem::new(16, EntityDataValue::Boolean(is_baby)));
                out.push(EntityDataItem::new(17, EntityDataValue::Boolean(age_locked)));
                out.push(EntityDataItem::new(
                    18,
                    EntityDataValue::Byte(tame_flags(false, false)),
                ));
                out.push(EntityDataItem::new(19, EntityDataValue::OptionalLivingEntity(0, None)));
                out.push(EntityDataItem::new(20, EntityDataValue::Boolean(dash.dashing)));
                out.push(EntityDataItem::new(
                    21,
                    EntityDataValue::VariantHolder {
                        kind: 32, // ZOMBIE_NAUTILUS_VARIANT serializer id
                        holder: variant
                            .as_deref()
                            .and_then(|n| {
                                mc_data::synced::entry_id("minecraft:zombie_nautilus_variant", n)
                            })
                            .unwrap_or(0) as i32,
                    },
                ));
            }
        }
    }
}

/// `CopperGolemState` ids (`CopperGolemState`: IDLE 0, GETTING_ITEM 1,
/// GETTING_NO_ITEM 2, DROPPING_ITEM 3, DROPPING_NO_ITEM 4).
fn filtered_copper_state(state: u8) -> i32 {
    (state as i32).clamp(0, 4)
}

/// `WeatheringCopper.WeatherState` ids: UNAFFECTED 0, EXPOSED 1, WEATHERED
/// 2, OXIDIZED 3.
fn filtered_copper_weather(state: u8) -> i32 {
    (state as i32).clamp(0, 3)
}

/// `AbstractHorse.DATA_ID_FLAGS` byte (`AbstractHorse`):
/// bit 1 (2) tamed, bit 3 (8) bred, bit 4 (16) eating, bit 5 (32)
/// standing, bit 6 (64) mouth-open. `setFlag`
/// (`AbstractHorse`).
fn horse_flags(tame: bool, bred: bool, eating: bool, standing: bool, mouth_open: bool) -> i8 {
    (if tame { 2 } else { 0 })
        | (if bred { 8 } else { 0 })
        | (if eating { 16 } else { 0 })
        | (if standing { 32 } else { 0 })
        | (if mouth_open { 64 } else { 0 })
}

/// `TamableAnimal.DATA_FLAGS_ID` byte: bit 0 in-sitting-pose, bit 2 tamed
/// (`TamableAnimal`).
fn tame_flags(sitting: bool, tame: bool) -> i8 {
    (if sitting { 1 } else { 0 }) | (if tame { 4 } else { 0 })
}

/// `Frog.Variant` registry id (`minecraft:frog_variant`): temperate 0,
/// warm 1, cold 2 — the registry order in `FrogVariants`.
fn frog_variant_id(variant: i32) -> i32 {
    match variant {
        1 => mc_data::synced::entry_id("minecraft:frog_variant", "minecraft:warm").unwrap_or(1) as i32,
        2 => mc_data::synced::entry_id("minecraft:frog_variant", "minecraft:cold").unwrap_or(2) as i32,
        _ => mc_data::synced::entry_id("minecraft:frog_variant", "minecraft:temperate").unwrap_or(0) as i32,
    }
}

/// The `Fox.DATA_FLAGS_ID` byte (`Fox`): `Fox.setFlag`'s bits, sitting 1, crouching 4,
/// interested 8, pouncing 16, sleeping 32, faceplanted 64, defending 128. The server pushes it on every
/// change (`Fox.setFlag` → `entityData.set`), and the spawn metadata carries the same byte.
#[allow(clippy::too_many_arguments)]
pub fn fox_flags_byte(
    sitting: bool,
    crouching: bool,
    interested: bool,
    pouncing: bool,
    sleeping: bool,
    faceplanted: bool,
    defending: bool,
) -> i8 {
    let flags = (if sitting { 1 } else { 0 })
        | (if crouching { 4 } else { 0 })
        | (if interested { 8 } else { 0 })
        | (if pouncing { 16 } else { 0 })
        | (if sleeping { 32 } else { 0 })
        | (if faceplanted { 64 } else { 0 })
        | (if defending { 128u8 as i32 } else { 0 });
    flags as i8
}

/// One variant + sound-variant holder pair (`VariantUtils.getDefaultOrAny`).
#[allow(clippy::too_many_arguments)]
fn push_variant_pair(
    out: &mut MetaOut,
    variant_at: u8,
    sound_at: u8,
    variant_kind: u8,
    sound_kind: u8,
    variant_reg: &str,
    sound_reg: &str,
    variant: &Option<String>,
    sound_variant: &Option<String>,
    variant_default: &str,
    sound_default: &str,
) {
    let holder = |reg: &str, name: &str| mc_data::synced::entry_id(reg, name).unwrap_or(0) as i32;
    out.push(EntityDataItem::new(
        variant_at,
        EntityDataValue::VariantHolder {
            kind: variant_kind,
            holder: holder(variant_reg, variant.as_deref().unwrap_or(variant_default)),
        },
    ));
    out.push(EntityDataItem::new(
        sound_at,
        EntityDataValue::VariantHolder {
            kind: sound_kind,
            holder: holder(sound_reg, sound_default),
        },
    ));
    let _ = sound_variant;
}

/// `MobEffect`'s default particle factory (`MobEffect`):
/// `ARGB.color(ambient ? AMBIENT_ALPHA : 255, color)`.
pub fn effect_particle_color(inst: &MobEffectInstance) -> i32 {
    const AMBIENT_ALPHA: u32 = 38;
    let alpha = if inst.ambient { AMBIENT_ALPHA } else { 255 };
    ((alpha << 24) | (inst.effect_data().color & 0x00FF_FFFF)) as i32
}

// ---------------------------------------------------------------------------
// Mob NBT — `Entity.load`'s `LivingEntity`/`Mob`/type-specific half and
// `Entity.saveWithoutId`'s counterpart.
//
// The common `Entity` fields (`Pos`, `Motion`, `UUID`, …) live in
// `super::nbt`; this pair covers `LivingEntity.read/addAdditionalSaveData`
// (LivingEntity), `Mob.read/addAdditionalSaveData`
// (Mob) and one arm per ported type.
// ---------------------------------------------------------------------------

/// `EntityType.create(...)` + `load(...)` for the ported mob types: the
/// `LivingEntity`/`Mob`/type half of the NBT, on top of `MobData::new`'s
/// `createAttributes` defaults. `None` = an id this build has no model for.
pub fn mob_from_nbt(name: &str, tag: &mc_nbt::Compound) -> Option<MobData> {
    let mut mob = MobData::new(name)?;
    // `Slime.setSize(size, false)`'s attribute half is applied after the
    // variant match (it touches `living`, which the match borrows).
    let mut slime_size: Option<(i32, i32)> = None;
    // --- LivingEntity.readAdditionalSaveData (LivingEntity)
    mob.living.absorption = num(tag, "AbsorptionAmount").unwrap_or(0.0) as f32;
    if let Some(list) = tag.get_list("attributes") {
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            let Some(id) = c.get_str("id") else { continue };
            let Some(def) = attr_by_save_name(id) else { continue };
            let inst = mob.living.attributes.ensure(def);
            if let Some(base) = num(c, "base") {
                inst.set_base_value(base);
            }
            if let Some(mods) = c.get_list("modifiers") {
                for m in mods.iter() {
                    let Some(mc) = m.as_compound() else { continue };
                    let (Some(mid), Some(amount), Some(op)) = (
                        mc.get_str("id"),
                        num(mc, "amount"),
                        mc.get_str("operation").and_then(attr::ModifierOp::from_name),
                    ) else {
                        continue;
                    };
                    // Saves written before the transient split carry the engine's transient ids as permanent
                    // (see `save::load_attribute`): their source re-applies them, so a permanent copy must not load.
                    if crate::save::is_engine_transient_modifier(mid) {
                        continue;
                    }
                    inst.add_permanent_modifier(attr::AttributeModifier {
                        id: mid.to_string(),
                        amount,
                        operation: op,
                    });
                }
            }
        }
    } else if let Some(list) = tag.get_list("Attributes") {
        // Pre-1.20.5 `Attributes` (structure templates, old saves / datapacks).
        load_legacy_attributes(&mut mob.living.attributes, list);
    }
    mob.living.effects.clear();
    if let Some(list) = tag.get_list("active_effects") {
        for entry in list.iter() {
            if let Some(inst) = effect_from_nbt(entry) {
                mob.living.effects.insert(inst.effect, inst);
            }
        }
    } else if let Some(list) = tag.get_list("ActiveEffects") {
        for entry in list.iter() {
            if let Some(inst) = legacy_effect_from_nbt(entry) {
                mob.living.effects.insert(inst.effect, inst);
            }
        }
    }
    // `this.setSharedFlag(7, input.getBooleanOr("FallFlying", false))`
    // (`LivingEntity`).
    mob.living.fall_flying = tag
        .get_bool("FallFlying")
        .unwrap_or(false);
    // `setHealth(getFloatOr("Health", getMaxHealth()))`.
    let max_health = mob.living.max_health();
    mob.living.health = num(tag, "Health").unwrap_or(max_health as f64) as f32;
    mob.living.hurt_time = num(tag, "HurtTime").unwrap_or(0.0) as i32;
    mob.living.death_time = num(tag, "DeathTime").unwrap_or(0.0) as i32;
    // `LivingEntity.readAdditionalSaveData` (`LivingEntity`): the attacker's reference and its age
    // (`tickCount - ticks_since_last_hurt_by_mob`); the timestamp is rebuilt once the attacker resolves.
    mob.living.last_hurt_by_mob_uuid = crate::entity::nbt::read_uuid(tag.get("last_hurt_by_mob"));
    mob.living.last_hurt_by_mob_ticks = num(tag, "ticks_since_last_hurt_by_mob").unwrap_or(0.0) as i32;
    // `Entity.load`: `setAirSupply(input.getIntOr("Air", getMaxAirSupply()))` (`Entity`). An absent key keeps the
    // mob's own default here: the per-type maximum is applied by the spawn finalize, not by the loader.
    mob.living.air_supply = num(tag, "Air").map_or(mob.living.air_supply, |air| air as i32);
    if let Some(equip) = tag.get_compound("equipment") {
        for (key, value) in equip.iter() {
            let Some(slot) = equipment_slot_index(key) else { continue };
            let Some(c) = value.as_compound() else { continue };
            if let Some(stack) = beichen_world::items_nbt::stack_from_nbt(c) {
                mob.living.equipment[slot] = stack;
            }
        }
    } else {
        // Pre-1.21.5 per-slot keys (`HandItems`, `ArmorItems`, horse/llama
        // slots) — structure templates and saves written before `equipment`.
        for (slot, stack) in legacy_equipment_from(tag) {
            mob.living.equipment[slot] = stack;
        }
    }
    // --- Mob.readAdditionalSaveData (Mob)
    // `/summon` merges the given NBT over the entity's constructor state (vanilla
    // saves always carry `CanPickUpLoot`), so an absent key keeps the default
    // (a villager's `setCanPickUpLoot(true)`, `Villager`).
    if let Some(pick) = bool_of(tag, "CanPickUpLoot") {
        mob.can_pick_up_loot = pick;
    }
    mob.persistence_required = bool_of(tag, "PersistenceRequired").unwrap_or(false);
    if let Some(chances) = tag.get_compound("drop_chances") {
        for (key, value) in chances.iter() {
            let Some(slot) = equipment_slot_index(key) else { continue };
            if let Some(v) = value.as_f64() {
                mob.living.drop_chances[slot] = v as f32;
            }
        }
    } else {
        for (slot, chance) in legacy_drop_chances_from(tag) {
            mob.living.drop_chances[slot] = chance;
        }
    }
    mob.left_handed = bool_of(tag, "LeftHanded").unwrap_or(false);
    mob.no_ai = bool_of(tag, "NoAI").unwrap_or(false);
    // --- Mob.readAdditionalSaveData: DeathLootTable / DeathLootTableSeed (Mob)
    mob.death_loot_table = tag
        .get_str("DeathLootTable")
        .map(|t| if t.contains(':') { t.to_string() } else { format!("minecraft:{t}") });
    mob.death_loot_table_seed = tag.get_long("DeathLootTableSeed").unwrap_or(0);
    // --- AgeableMob / Animal (AgeableMob, Animal)
    mob.age = num(tag, "Age").unwrap_or(0.0) as i32;
    mob.forced_age = num(tag, "ForcedAge").unwrap_or(0.0) as i32;
    mob.age_locked = bool_of(tag, "AgeLocked").unwrap_or(false);
    mob.in_love = num(tag, "InLove").unwrap_or(0.0) as i32;
    // `Animal.addAdditionalSaveData` stores `LoveCause` as an `EntityReference` (a UUID).
    mob.love_cause = tag.get_int_array("LoveCause").and_then(uuid_from_int_array);
    // --- type-specific
    match &mut mob.variant {
        // Zombie.
        MobVariant::Zombie { baby, conversion, can_break_doors } => {
            *baby = bool_of(tag, "IsBaby").unwrap_or(false);
            *can_break_doors = bool_of(tag, "CanBreakDoors").unwrap_or(false);
            // `drowningTracker.readAdditionalSaveData`
            // (`ConversionTracker`, 26.3): `InWaterTime` defaults
            // to 0 and `DrownedConversionTime` to -1 (`!= -1` → converting).
            mob.affliction_time = num(tag, "InWaterTime").unwrap_or(0.0) as i32;
            let time = num(tag, "DrownedConversionTime").unwrap_or(-1.0) as i32;
            *conversion = if time != -1 { time } else { -1 };
            mob.conversion_time = *conversion;
        }
        // Creeper.
        MobVariant::Creeper { powered, ignited, max_swell, explosion_radius, .. } => {
            *powered = bool_of(tag, "powered").unwrap_or(false);
            *max_swell = num(tag, "Fuse").unwrap_or(30.0) as i32;
            *explosion_radius = num(tag, "ExplosionRadius").unwrap_or(3.0) as i32;
            // `if (input.getBooleanOr("ignited", false)) this.ignite()`
            // (`Creeper`) — only the flag; the fuse counter
            // stays at -1 until `tick` starts swelling.
            *ignited = bool_of(tag, "ignited").unwrap_or(false);
        }
        // Slime (`setSize(Size + 1, false)`).
        MobVariant::Slime { size, was_on_ground } => {
            // `setSize(Size + 1, false)` clamps to 1..127 (`AbstractCubeMob`); the raw value stays for
            // `MagmaCube.setSize`'s own ARMOR (`MagmaCube`).
            let raw = (num(tag, "Size").unwrap_or(0.0) as i32).wrapping_add(1);
            let loaded = raw.clamp(1, 127);
            slime_size = Some((loaded, raw));
            *size = loaded;
            *was_on_ground = bool_of(tag, "wasOnGround").unwrap_or(false);
        }
        // Sheep.
        MobVariant::Sheep { color, sheared } => {
            *sheared = bool_of(tag, "Sheared").unwrap_or(false);
            *color = num(tag, "Color").unwrap_or(0.0) as u8;
        }
        // Cow / Pig (`VariantUtils.readVariant`).
        MobVariant::Cow { variant, sound_variant } => {
            *variant = tag.get_str(VARIANT_TAG).map(|s| qualify_variant(s, "minecraft:cow_variant"));
            *sound_variant = tag
                .get_str(SOUND_VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:cow_sound_variant"));
        }
        MobVariant::Pig { variant, sound_variant, .. } => {
            *variant = tag.get_str(VARIANT_TAG).map(|s| qualify_variant(s, "minecraft:pig_variant"));
            *sound_variant = tag
                .get_str(SOUND_VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:pig_sound_variant"));
        }
        // Zombie's other subclasses share its save format
        // (`Zombie.addAdditionalSaveData`, Zombie); only the
        // modelled `IsBaby` is read — `CanBreakDoors` and the conversion
        // timers live on the `Zombie` arm only.
        MobVariant::Husk { baby }
        | MobVariant::Drowned { baby }
        | MobVariant::ZombifiedPiglin { baby, .. } => {
            *baby = bool_of(tag, "IsBaby").unwrap_or(false);
        }
        // `ZombieVillager.readAdditionalSaveData`
        // (`ZombieVillager`): Zombie's keys plus `VillagerData`,
        // `VillagerDataFinalized`, `Offers`, `Gossips` (`ConversionTime` ==
        // `-1` means not converting) and `Xp`.
        MobVariant::ZombieVillager {
            baby,
            conversion_time,
            conversion_starter,
            gossips,
            offers,
            xp,
            kind,
            profession,
            level,
            finalized,
        } => {
            *baby = bool_of(tag, "IsBaby").unwrap_or(false);
            if let Some(data) = tag.get_compound("VillagerData") {
                if let Some(t) = data.get_str("type") {
                    *kind = qualify_variant(t, "minecraft:villager_type");
                }
                if let Some(p) = data.get_str("profession") {
                    *profession = qualify_variant(p, "minecraft:villager_profession");
                }
                *level = data.get_int("level").unwrap_or(1).max(1);
            }
            *conversion_time = tag.get_int("ConversionTime").unwrap_or(-1);
            *conversion_starter = if *conversion_time != -1 {
                crate::entity::nbt::read_uuid(tag.get("ConversionPlayer"))
            } else {
                None
            };
            // `readAdditionalSaveData` (`ZombieVillager`): the flag is
            // true when the key says so **or** a `VillagerData` is present.
            *finalized = bool_of(tag, "VillagerDataFinalized").unwrap_or(false)
                || tag.get_compound("VillagerData").is_some();
            *gossips = read_gossips(tag);
            *offers = read_offers(tag);
            *xp = tag.get_int("Xp").unwrap_or(0);
        }
        // `Skeleton.readAdditionalSaveData` → `freezingTracker.readAdditionalSaveData`
        // (`ConversionTracker`, 26.3): `FreezingTime` defaults to 0 and
        // `StrayConversionTime` to -1 (`!= -1` starts the conversion).
        MobVariant::Skeleton => {
            mob.affliction_time = num(tag, "FreezingTime").unwrap_or(0.0) as i32;
            let time = num(tag, "StrayConversionTime").unwrap_or(-1.0) as i32;
            if time != -1 {
                mob.converting = true;
                mob.conversion_time = time;
            } else {
                mob.converting = false;
            }
        }
        // `Stray`, `Bogged` and `WitherSkeleton` have no tracker and add no save data.
        MobVariant::Stray | MobVariant::Bogged { .. } | MobVariant::WitherSkeleton => {}
        // Spider/CaveSpider save nothing beyond the common set (the climb
        // flag is synched only, `Spider`).
        MobVariant::Spider { .. } | MobVariant::CaveSpider { .. } => {}
        // `Enderman.readAdditionalSaveData` (`Enderman`):
        // `carriedBlockState` + the persistent-anger pair
        // (`NeutralMob.readPersistentAngerSaveData`: `AngerTime`). The
        // `AngryAt` UUID cannot be resolved to an entity id without the
        // world, so only the end time is restored (documented omission).
        MobVariant::Enderman { carried, anger_end_time, angry_at, .. } => {
            *angry_at = crate::entity::nbt::read_uuid(tag.get("angry_at"));
            *carried = tag
                .get("carriedBlockState")
                .and_then(mc_data::block::block_state_from_tag);
            // `NeutralMob.readPersistentAngerSaveData` (`NeutralMob`): `anger_end_time`.
            *anger_end_time = num(tag, "anger_end_time").unwrap_or(-1.0) as i64;
        }
        // `Raider.readAdditionalSaveData` for the witch (`Witch` adds no
        // fields of its own; `Raider`).
        MobVariant::Witch { raider, .. } => {
            read_raider_save(tag, raider);
        }
        // `Slime.readAdditionalSaveData` (`Slime`) — shared by
        // `MagmaCube` (`Size` + `wasOnGround`).
        MobVariant::MagmaCube { size, was_on_ground } => {
            let raw = (num(tag, "Size").unwrap_or(0.0) as i32).wrapping_add(1);
            let loaded = raw.clamp(1, 127);
            slime_size = Some((loaded, raw));
            *size = loaded;
            *was_on_ground = bool_of(tag, "wasOnGround").unwrap_or(false);
        }
        // `SulfurCube.readAdditionalSaveData` (`SulfurCube`):
        // its own keys, then `AbstractCubeMob.readAdditionalSaveData`
        // (`Size` + `wasOnGround`, `AbstractCubeMob`).
        MobVariant::SulfurCube {
            size,
            was_on_ground,
            from_bucket,
            pickup_timer,
            fuse,
            max_fuse,
            ..
        } => {
            let raw = (num(tag, "Size").unwrap_or(0.0) as i32).wrapping_add(1);
            let loaded = raw.clamp(1, 127);
            slime_size = Some((loaded, raw));
            *size = loaded;
            *was_on_ground = bool_of(tag, "wasOnGround").unwrap_or(false);
            *pickup_timer = num(tag, "pickup_timer").unwrap_or(0.0) as i32;
            *from_bucket = bool_of(tag, "from_bucket").unwrap_or(false);
            *fuse = num(tag, "fuse").unwrap_or(-1.0) as i32;
            // `this.entityData.set(MAX_FUSE, this.getFuse())`.
            *max_fuse = *fuse;
        }
        // `Silverfish` saves nothing of its own.
        MobVariant::Silverfish => {}
        // `Endermite.readAdditionalSaveData` (`Endermite`).
        MobVariant::Endermite { life } => {
            *life = num(tag, "Lifetime").unwrap_or(0.0) as i32;
        }
        // `Phantom.readAdditionalSaveData` (`Phantom`):
        // `anchor_pos` + `size`; the attack phase is runtime state.
        MobVariant::Phantom { size } => {
            *size = num(tag, "size").unwrap_or(0.0) as i32;
            if let Some(pos) = tag.get("anchor_pos").and_then(int_array_pos) {
                mob.ai.state.phantom_anchor = pos;
                mob.ai.state.phantom_anchor_set = true;
            }
        }
        // MushroomCow — `Type` = `red`/`brown`, plus the
        // nullable `stew_effects` (`SuspiciousStewEffects.CODEC`: a list of
        // `{id, duration}` with `duration` defaulting to 160,
        // `SuspiciousStewEffects`).
        MobVariant::Mooshroom { variant, stew_effects, .. } => {
            *variant = match tag.get_str("Type") {
                Some("brown") => 1,
                _ => 0,
            };
            *stew_effects = tag.get_list("stew_effects").map(|list| {
                list.iter()
                    .filter_map(|e| {
                        let c = e.as_compound()?;
                        let id = c.get_str("id")?;
                        let id = if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") };
                        let duration = num(c, "duration").map(|d| d as i32).unwrap_or(160);
                        Some((id, duration))
                    })
                    .collect()
            });
        }
        // Chicken — `IsChickenJockey`, `EggLayTime`, variant
        // holders.
        MobVariant::Chicken { variant, sound_variant, egg_time, jockey } => {
            *jockey = bool_of(tag, "IsChickenJockey").unwrap_or(false);
            *egg_time = num(tag, "EggLayTime").unwrap_or(6000.0) as i32;
            *variant = tag
                .get_str(VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:chicken_variant"));
            *sound_variant = tag
                .get_str(SOUND_VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:chicken_sound_variant"));
        }
        // Rabbit — `RabbitType` (int) + `MoreCarrotTicks`.
        MobVariant::Rabbit { variant, more_carrot_ticks } => {
            *variant = num(tag, "RabbitType").unwrap_or(0.0) as i32;
            *more_carrot_ticks = num(tag, "MoreCarrotTicks").unwrap_or(0.0) as i32;
        }
        // TamableAnimal — `Owner` (UUID) + `Sitting`; Wolf:
        // `CollarColor`, variant holders, persistent anger.
        MobVariant::Wolf {
            variant, sound_variant, tame, owner, collar, sitting, anger_end_time, angry_at, ..
        } => {
            *angry_at = crate::entity::nbt::read_uuid(tag.get("angry_at"));
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = owner.is_some();
            *sitting = bool_of(tag, "Sitting").unwrap_or(false);
            *collar = num(tag, "CollarColor").unwrap_or(14.0) as u8;
            *variant = tag
                .get_str(VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:wolf_variant"));
            *sound_variant = tag
                .get_str(SOUND_VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:wolf_sound_variant"));
            *anger_end_time = num(tag, "anger_end_time").unwrap_or(-1.0) as i64;
        }
        MobVariant::Cat { variant, sound_variant, tame, owner, collar, sitting, .. } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = owner.is_some();
            *sitting = bool_of(tag, "Sitting").unwrap_or(false);
            *collar = num(tag, "CollarColor").unwrap_or(14.0) as u8;
            *variant = tag
                .get_str(VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:cat_variant"));
            *sound_variant = tag
                .get_str(SOUND_VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:cat_sound_variant"));
        }
        // Ocelot: `Trusting`.
        MobVariant::Ocelot { trusting, .. } => {
            *trusting = bool_of(tag, "Trusting").unwrap_or(false);
        }
        // Fox.readAdditionalSaveData (`Fox`): `clearTrusted()`, each `Trusted` entry through
        // `addTrustedEntity`, then `Sleeping`, `Type` (red/snow), `Sitting`, `Crouching`.
        MobVariant::Fox { kind, sitting, sleeping, crouching, trusted, .. } => {
            *trusted = [None, None];
            if let Some(mc_nbt::Tag::List(list)) = tag.get("Trusted") {
                for t in list.iter() {
                    if let Some(uuid) = crate::entity::nbt::read_uuid(Some(t)) {
                        fox_add_trusted(trusted, uuid);
                    }
                }
            }
            *sleeping = bool_of(tag, "Sleeping").unwrap_or(false);
            *sitting = bool_of(tag, "Sitting").unwrap_or(false);
            *crouching = bool_of(tag, "Crouching").unwrap_or(false);
            *kind = match tag.get_str("Type") {
                Some("snow") => 1,
                _ => 0,
            };
        }
        // TamableAnimal keys + Parrot `Variant` (int legacy id).
        MobVariant::Parrot { variant, tame, owner, sitting } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = owner.is_some();
            *sitting = bool_of(tag, "Sitting").unwrap_or(false);
            *variant = num(tag, "Variant").unwrap_or(0.0) as i32;
        }
        // Bat — `BatFlags` byte (bit 0 resting).
        MobVariant::Bat { resting } => {
            *resting = num(tag, "BatFlags").unwrap_or(0.0) as i32 & 1 != 0;
        }
        // Goat — screaming + horn flags.
        MobVariant::Goat { screaming, left_horn, right_horn, .. } => {
            *screaming = bool_of(tag, "IsScreamingGoat").unwrap_or(false);
            *left_horn = bool_of(tag, "HasLeftHorn").unwrap_or(true);
            *right_horn = bool_of(tag, "HasRightHorn").unwrap_or(true);
        }
        // Frog (wait) + `Frog.addAdditionalSaveData`'s `variant` holder.
        MobVariant::Frog { variant, .. } => {
            *variant = match tag.get_str(VARIANT_TAG) {
                Some("minecraft:warm") | Some("warm") => 1,
                Some("minecraft:cold") | Some("cold") => 2,
                _ => 0,
            };
        }
        // Axolotl — `Variant` (legacy int) + `FromBucket`.
        MobVariant::Axolotl { variant, from_bucket, .. } => {
            *variant = num(tag, "Variant").unwrap_or(0.0) as i32;
            *from_bucket = bool_of(tag, "FromBucket").unwrap_or(false);
        }
        // Armadillo — `state` (enum name) + `scute_time`
        // (`Armadillo`).
        MobVariant::Armadillo { state, scute_time, .. } => {
            *state = match tag.get_str("state") {
                Some("rolling") => 1,
                Some("scared") => 2,
                Some("unrolling") => 3,
                _ => 0,
            };
            if let Some(t) = num(tag, "scute_time") {
                *scute_time = t as i32;
            }
        }
        // Turtle — `has_egg` (home_pos is not modelled).
        MobVariant::Turtle { has_egg, .. } => {
            *has_egg = bool_of(tag, "has_egg").unwrap_or(false);
        }
        // `PolarBear.readAdditionalSaveData` → `NeutralMob.readPersistentAngerSaveData` (`NeutralMob`): the
        // `anger_end_time` key, falling back to the legacy int `AngerTime`.
        MobVariant::PolarBear { anger_end_time, .. } => {
            *anger_end_time = num(tag, "anger_end_time").or_else(|| num(tag, "AngerTime")).unwrap_or(-1.0) as i64;
        }
        // Panda — `MainGene`/`HiddenGene` enum names + `UnhappyCounter`.
        MobVariant::Panda { main_gene, hidden_gene, unhappy_counter, .. } => {
            *main_gene = tag.get_str("MainGene").and_then(panda_gene).unwrap_or(0);
            *hidden_gene = tag.get_str("HiddenGene").and_then(panda_gene).unwrap_or(0);
            *unhappy_counter = num(tag, "UnhappyCounter").unwrap_or(0.0) as i32;
        }
        // Squid adds no save data.
        MobVariant::Squid { .. } | MobVariant::GlowSquid { .. } => {}
        // Dolphin — `GotFish`, `Moistness`.
        MobVariant::Dolphin { moistness, got_fish } => {
            *got_fish = bool_of(tag, "GotFish").unwrap_or(false);
            *moistness = num(tag, "Moistness").unwrap_or(2400.0) as i32;
        }
        // AbstractFish — `FromBucket`; Salmon `type`, TropicalFish
        // `Variant` (packed id), Pufferfish `PuffState`.
        MobVariant::Cod { from_bucket } => {
            *from_bucket = bool_of(tag, "FromBucket").unwrap_or(false);
        }
        MobVariant::Salmon { size, from_bucket } => {
            *from_bucket = bool_of(tag, "FromBucket").unwrap_or(false);
            *size = match tag.get_str("type") {
                Some("small") => 0,
                Some("large") => 2,
                _ => num(tag, "type").unwrap_or(1.0) as i32,
            };
        }
        MobVariant::TropicalFish { variant, from_bucket, .. } => {
            *from_bucket = bool_of(tag, "FromBucket").unwrap_or(false);
            *variant = num(tag, "Variant").unwrap_or(0.0) as i32;
        }
        MobVariant::Pufferfish { puff, from_bucket, .. } => {
            *from_bucket = bool_of(tag, "FromBucket").unwrap_or(false);
            // `Pufferfish.readAdditionalSaveData` (`Pufferfish`): `Math.min(getIntOr("PuffState", 0), 2)`.
            *puff = (num(tag, "PuffState").unwrap_or(0.0) as i32).min(2);
        }
        // Blaze/Strider: synched-only state (Blaze, Strider save
        // nothing beyond their supertypes).
        MobVariant::Blaze { .. } | MobVariant::Strider { .. } => {}
        // `Ghast.readAdditionalSaveData` (`Ghast`).
        MobVariant::Ghast { explosion_power, .. } => {
            *explosion_power = num(tag, "ExplosionPower").unwrap_or(1.0) as i32;
        }
        // `HappyGhast.readAdditionalSaveData` (`HappyGhast`).
        MobVariant::HappyGhast { still_timeout, stays_still, .. } => {
            *still_timeout = num(tag, "still_timeout").unwrap_or(0.0) as i32;
            // `setServerStillTimeout` (`HappyGhast`) syncs the STAYS_STILL flag on load as well.
            *stays_still = *still_timeout > 0;
        }
        // `AbstractPiglin` + `Piglin`.
        MobVariant::Piglin { baby, immune_to_zombification, time_in_overworld, cannot_hunt, .. } => {
            *immune_to_zombification = bool_of(tag, "IsImmuneToZombification").unwrap_or(false);
            *time_in_overworld = num(tag, "TimeInOverworld").unwrap_or(0.0) as i32;
            *baby = bool_of(tag, "IsBaby").unwrap_or(false);
            *cannot_hunt = bool_of(tag, "CannotHunt").unwrap_or(false);
        }
        MobVariant::PiglinBrute { immune_to_zombification, time_in_overworld } => {
            *immune_to_zombification = bool_of(tag, "IsImmuneToZombification").unwrap_or(false);
            *time_in_overworld = num(tag, "TimeInOverworld").unwrap_or(0.0) as i32;
        }
        // `Hoglin.readAdditionalSaveData` (`Hoglin`).
        MobVariant::Hoglin { immune_to_zombification, time_in_overworld, cannot_be_hunted } => {
            *immune_to_zombification = bool_of(tag, "IsImmuneToZombification").unwrap_or(false);
            *time_in_overworld = num(tag, "TimeInOverworld").unwrap_or(0.0) as i32;
            *cannot_be_hunted = bool_of(tag, "CannotBeHunted").unwrap_or(false);
        }
        // `Zoglin.readAdditionalSaveData` (`Zoglin`): `setBaby(getBooleanOr("IsBaby", false))`,
        // which also sets `ATTACK_DAMAGE` base 0.5 for a baby (`Zoglin`).
        MobVariant::Zoglin { baby } => {
            *baby = bool_of(tag, "IsBaby").unwrap_or(false);
            if *baby {
                mob.living.attributes.ensure(&attr::ATTACK_DAMAGE).set_base_value(0.5);
            }
        }
        // `Vindicator.readAdditionalSaveData` (`Vindicator`).
        MobVariant::Vindicator { johnny, raider } => {
            *johnny = bool_of(tag, "Johnny").unwrap_or(false);
            read_raider_save(tag, raider);
        }
        // `Pillager.readAdditionalSaveData` (`Pillager`): the
        // 5-slot inventory is not modelled, but the pickup flag is part of
        // the load path.
        MobVariant::Pillager { raider, .. } => {
            mob.can_pick_up_loot = true;
            read_raider_save(tag, raider);
        }
        // `SpellcasterIllager.readAdditionalSaveData`.
        MobVariant::Evoker { spell_casting_tick_count, current_spell, raider }
        | MobVariant::Illusioner { spell_casting_tick_count, current_spell, raider } => {
            *spell_casting_tick_count = num(tag, "SpellTicks").unwrap_or(0.0) as i32;
            *current_spell = 0;
            read_raider_save(tag, raider);
        }
        // `Vex.readAdditionalSaveData` (`Vex`): `bound_pos`,
        // `life_ticks` (absent → no limited life) and the owner UUID, resolved to a
        // live entity later (`illager::resolve_vex_owner`).
        MobVariant::Vex { bound_origin, has_limited_life, limited_life_ticks, owner, owner_uuid, .. } => {
            *owner = None;
            *owner_uuid = crate::entity::nbt::read_uuid(tag.get("owner"));
            *bound_origin = tag.get("bound_pos").and_then(int_array_pos);
            match num(tag, "life_ticks") {
                Some(ticks) => {
                    *has_limited_life = true;
                    *limited_life_ticks = ticks as i32;
                }
                None => {
                    *has_limited_life = false;
                    *limited_life_ticks = 0;
                }
            }
        }
        // `Guardian` adds no save data.
        MobVariant::Guardian { .. } | MobVariant::ElderGuardian { .. } => {}
        // `Shulker.readAdditionalSaveData` (`Shulker`).
        MobVariant::Shulker { attach_face, peek, color, .. } => {
            *attach_face = num(tag, "AttachFace").unwrap_or(0.0).clamp(0.0, 5.0) as u8;
            *peek = num(tag, "Peek").unwrap_or(0.0) as u8;
            *color = num(tag, "Color").unwrap_or(16.0) as u8;
        }
        // `SnowGolem.readAdditionalSaveData` (`SnowGolem`) —
        // `Pumpkin` defaults to true.
        MobVariant::SnowGolem { pumpkin } => {
            *pumpkin = bool_of(tag, "Pumpkin").unwrap_or(true);
        }
        // `Villager.readAdditionalSaveData` (`Villager`) +
        // `AbstractVillager.readAdditionalSaveData` (the
        // `Offers` list).
        MobVariant::Villager {
            profession,
            kind,
            level,
            xp,
            food_level,
            finalized,
            offers,
            offers_init,
            last_restock,
            restocks_today,
            gossips,
            last_gossip_decay,
            inventory,
            ..
        } => {
            if let Some(data) = tag.get_compound("VillagerData") {
                if let Some(t) = data.get_str("type") {
                    *kind = qualify_variant(t, "minecraft:villager_type");
                }
                if let Some(p) = data.get_str("profession") {
                    *profession = qualify_variant(p, "minecraft:villager_profession");
                }
                *level = data.get_int("level").unwrap_or(1).max(1);
            }
            *finalized = bool_of(tag, "VillagerDataFinalized").unwrap_or(false);
            *food_level = tag
                .get_byte("FoodLevel")
                .map(i32::from)
                .or_else(|| tag.get_int("FoodLevel"))
                .unwrap_or(0);
            *xp = tag.get_int("Xp").unwrap_or(0);
            *last_restock = tag.get_long("LastRestock").unwrap_or(0);
            // `Villager.readAdditionalSaveData` (`Villager`).
            *last_gossip_decay = tag.get_long("LastGossipDecay").unwrap_or(0);
            *restocks_today = tag.get_int("RestocksToday").unwrap_or(0);
            *offers = read_offers(tag);
            // `AbstractVillager.readAdditionalSaveData`:
            // `orElse(null)` — only a present `Offers` list counts as
            // initialized.
            *offers_init = tag.get_compound("Offers").is_some();
            // `Villager.readAdditionalSaveData` → `Gossips`
            // (`Villager`, `GossipContainer.CODEC`).
            *gossips = read_gossips(tag);
            // `InventoryCarrier.readInventoryFromTag` (`InventoryCarrier`):
            // `Inventory` list → `SimpleContainer.fromItemList` (addItem each stack).
            *inventory = read_villager_inventory(tag);
        }
        // `WanderingTrader.readAdditionalSaveData`
        // (`WanderingTrader`).
        MobVariant::WanderingTrader {
            offers,
            offers_init,
            despawn_delay,
            wander_target,
            inventory,
            ..
        } => {
            *offers = read_offers(tag);
            // `readAdditionalSaveData`: `offers = input.read("Offers", …)
            // .orElse(null)` (`AbstractVillager`) — a missing
            // list leaves the lazy init armed.
            *offers_init = tag.get_compound("Offers").is_some();
            *despawn_delay = tag.get_int("DespawnDelay").unwrap_or(0);
            // `input.<BlockPos>read("wander_target", BlockPos.CODEC)
            // .orElse(null)` (`WanderingTrader`).
            *wander_target = tag.get("wander_target").and_then(int_array_pos);
            // `InventoryCarrier.readInventoryFromTag` (`InventoryCarrier`):
            // the trader inherits `AbstractVillager`'s `SimpleContainer(8)`.
            *inventory = read_villager_inventory(tag);
        }
        // `AbstractHorse.readAdditionalSaveData`
        // (`AbstractHorse`): `EatingHaystack`,
        // `Bred`, `Temper`, `Tame`, `Owner`. The SADDLE/BODY
        // slots come through the common `equipment` map
        // (`LivingEntity.readAdditionalSaveData`,
        // `LivingEntity`).
        MobVariant::Horse {
            tame,
            owner,
            temper,
            eating,
            bred,
            variant,
            ..
        } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = bool_of(tag, "Tame").unwrap_or(false);
            *temper = num(tag, "Temper").unwrap_or(0.0) as i32;
            *eating = bool_of(tag, "EatingHaystack").unwrap_or(false);
            *bred = bool_of(tag, "Bred").unwrap_or(false);
            // `Horse.readAdditionalSaveData`
            // (`Horse`) — the packed
            // `variant | markings << 8` int.
            *variant = num(tag, "Variant").unwrap_or(0.0) as i32;
        }
        MobVariant::Donkey {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            items,
            ..
        }
        | MobVariant::Mule {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            items,
            ..
        } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = bool_of(tag, "Tame").unwrap_or(false);
            *temper = num(tag, "Temper").unwrap_or(0.0) as i32;
            *eating = bool_of(tag, "EatingHaystack").unwrap_or(false);
            *bred = bool_of(tag, "Bred").unwrap_or(false);
            // `AbstractChestedHorse.readAdditionalSaveData`
            // (`AbstractChestedHorse`): the
            // `ChestedHorse` bool gates the `Items` list.
            *chested = bool_of(tag, "ChestedHorse").unwrap_or(false);
            items.clear();
            if *chested {
                if let Some(list) = tag.get_list("Items") {
                    for entry in list.iter() {
                        let Some(c) = entry.as_compound() else { continue };
                        if let Some(stack) = beichen_world::items_nbt::stack_from_nbt(c) {
                            items.push(stack);
                        }
                    }
                }
            }
        }
        MobVariant::SkeletonHorse {
            tame,
            owner,
            temper,
            eating,
            bred,
            ..
        }
        | MobVariant::ZombieHorse {
            tame,
            owner,
            temper,
            eating,
            bred,
            ..
        } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = bool_of(tag, "Tame").unwrap_or(false);
            *temper = num(tag, "Temper").unwrap_or(0.0) as i32;
            *eating = bool_of(tag, "EatingHaystack").unwrap_or(false);
            *bred = bool_of(tag, "Bred").unwrap_or(false);
        }
        // `Llama.readAdditionalSaveData` (`Llama`)
        // — the chested-horse keys plus `Strength` and the
        // `Variant` holder string.
        MobVariant::Llama {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            strength,
            llama_variant,
            items,
            ..
        }
        | MobVariant::TraderLlama {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            strength,
            llama_variant,
            items,
            ..
        } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = bool_of(tag, "Tame").unwrap_or(false);
            *temper = num(tag, "Temper").unwrap_or(0.0) as i32;
            *eating = bool_of(tag, "EatingHaystack").unwrap_or(false);
            *bred = bool_of(tag, "Bred").unwrap_or(false);
            *chested = bool_of(tag, "ChestedHorse").unwrap_or(false);
            *strength = num(tag, "Strength").unwrap_or(0.0).max(1.0) as i32;
            *llama_variant = match tag.get_str("Variant") {
                // `Llama.Variant` registry order (`Llama`).
                Some("minecraft:creamy") | Some("creamy") => 0,
                Some("minecraft:white") | Some("white") => 1,
                Some("minecraft:brown") | Some("brown") => 2,
                Some("minecraft:grey") | Some("grey") => 3,
                _ => 0,
            };
            items.clear();
            if *chested {
                if let Some(list) = tag.get_list("Items") {
                    for entry in list.iter() {
                        let Some(c) = entry.as_compound() else { continue };
                        if let Some(stack) = beichen_world::items_nbt::stack_from_nbt(c) {
                            items.push(stack);
                        }
                    }
                }
            }
        }
        // `Camel.readAdditionalSaveData` (`Camel`) —
        // the horse keys plus `LastPoseTick` and the dash flag.
        MobVariant::Camel {
            tame,
            owner,
            temper,
            eating,
            bred,
            dashing,
            last_pose_change_tick,
            ..
        } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = bool_of(tag, "Tame").unwrap_or(false);
            *temper = num(tag, "Temper").unwrap_or(0.0) as i32;
            *eating = bool_of(tag, "EatingHaystack").unwrap_or(false);
            *bred = bool_of(tag, "Bred").unwrap_or(false);
            *last_pose_change_tick = num(tag, "LastPoseTick").unwrap_or(0.0) as i64;
            let _ = dashing;
        }
        // `CamelHusk` shares `Camel`'s save format
        // (`Camel.readAdditionalSaveData`, `Camel`).
        MobVariant::CamelHusk {
            tame,
            owner,
            temper,
            eating,
            bred,
            last_pose_change_tick,
            ..
        } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = bool_of(tag, "Tame").unwrap_or(false);
            *temper = num(tag, "Temper").unwrap_or(0.0) as i32;
            *eating = bool_of(tag, "EatingHaystack").unwrap_or(false);
            *bred = bool_of(tag, "Bred").unwrap_or(false);
            *last_pose_change_tick = num(tag, "LastPoseTick").unwrap_or(0.0) as i64;
        }
        // `IronGolem.readAdditionalSaveData` (`IronGolem`) +
        // `NeutralMob` persistent anger (`NeutralMob`): `anger_end_time`, the legacy int `AngerTime` as fallback.
        MobVariant::IronGolem { player_created, anger_end_time, angry_at, .. } => {
            *player_created = bool_of(tag, "PlayerCreated").unwrap_or(false);
            *anger_end_time = num(tag, "anger_end_time").or_else(|| num(tag, "AngerTime")).unwrap_or(-1.0) as i64;
            *angry_at = crate::entity::nbt::read_uuid(tag.get("angry_at"));
        }
        // `WitherBoss.readAdditionalSaveData` (`WitherBoss`).
        MobVariant::Wither { invulnerable_ticks, .. } => {
            *invulnerable_ticks = num(tag, "Invul").unwrap_or(0.0) as i32;
        }
        // `Ravager.readAdditionalSaveData` (`Ravager`).
        MobVariant::Ravager { attack_tick, stunned_tick, roar_tick, raider } => {
            *attack_tick = num(tag, "AttackTick").unwrap_or(0.0) as i32;
            *stunned_tick = num(tag, "StunTick").unwrap_or(0.0) as i32;
            *roar_tick = num(tag, "RoarTick").unwrap_or(0.0) as i32;
            read_raider_save(tag, raider);
        }
        // `Warden.readAdditionalSaveData` (`Warden`): the `anger` codec
        // (`AngerManagement.codec`, `{suspects: [{uuid, anger}]}`) and the vibration `listener`
        // (`VibrationSystem.Data.CODEC`), its queued vibration included.
        MobVariant::Warden { anger, vibration, .. } => {
            if let Some(a) = tag.get_compound("anger") {
                *anger = crate::anger_management::AngerManagement::from_nbt(a);
            }
            *vibration = tag
                .get_compound("listener")
                .map(beichen_world::vibration::VibrationData::from_nbt)
                .unwrap_or_default();
        }
        // `Breeze` saves nothing of its own (`Breeze`).
        MobVariant::Breeze { .. } => {}
        // `Bee.readAdditionalSaveData` (`Bee`).
        MobVariant::Bee {
            has_nectar,
            has_stung,
            ticks_since_pollination,
            cannot_enter_hive_ticks,
            crops_grown_since_pollination,
            anger_end_time,
            anger_target: _,
            angry_at,
            hive_pos,
            flower_pos,
            ..
        } => {
            *angry_at = crate::entity::nbt::read_uuid(tag.get("angry_at"));
            *has_nectar = bool_of(tag, "HasNectar").unwrap_or(false);
            *has_stung = bool_of(tag, "HasStung").unwrap_or(false);
            *ticks_since_pollination = num(tag, "TicksSincePollination").unwrap_or(0.0) as i32;
            *cannot_enter_hive_ticks = num(tag, "CannotEnterHiveTicks").unwrap_or(0.0) as i32;
            *crops_grown_since_pollination =
                num(tag, "CropsGrownSincePollination").unwrap_or(0.0) as i32;
            // `NeutralMob.readPersistentAngerSaveData` (`NeutralMob`): `anger_end_time`.
            *anger_end_time = num(tag, "anger_end_time").unwrap_or(-1.0) as i64;
            *hive_pos = tag.get("hive_pos").and_then(int_array_pos);
            *flower_pos = tag.get("flower_pos").and_then(int_array_pos);
        }
        // `Allay.readAdditionalSaveData` (`Allay`): `readInventoryFromTag`, the `listener`
        // (`input.read("listener", VibrationSystem.Data.CODEC)`) and
        // `setDuplicationCooldown(getIntOr("DuplicationCooldown", 0))`, which (`Allay`) makes
        // `DATA_CAN_DUPLICATE` follow the cooldown on load as well as at runtime.
        MobVariant::Allay { duplication_cooldown, can_duplicate, vibration, inventory, .. } => {
            *inventory = VillagerInventory::with_slots(1);
            read_inventory_into(inventory, tag);
            *vibration = tag
                .get_compound("listener")
                .map(beichen_world::vibration::VibrationData::from_nbt)
                .unwrap_or_default();
            *duplication_cooldown = num(tag, "DuplicationCooldown").unwrap_or(0.0) as i64;
            *can_duplicate = *duplication_cooldown == 0;
        }
        // `Sniffer` saves nothing beyond the common set (`Sniffer`
        // overrides no save data; the state is synched only).
        MobVariant::Sniffer { .. } => {}
        // `Tadpole.readAdditionalSaveData` (`Tadpole`).
        MobVariant::Tadpole { .. } => {}
        // `Creaking.readAdditionalSaveData` (`Creaking`) —
        // `home_pos` (the creaking heart cell).
        MobVariant::Creaking { home_pos, .. } => {
            *home_pos = tag.get("home_pos").and_then(int_array_pos);
        }
        // `CopperGolem.readAdditionalSaveData` (`CopperGolem`).
        MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } => {
            // `input.getLongOr("next_weather_age", -1L)` — lenient like the
            // other numeric reads (`getLongOr` accepts shorter tags).
            *next_weathering_tick = num(tag, "next_weather_age").map(|v| v as i64).unwrap_or(-1);
            *weather_state = match tag.get_str("weather_state") {
                Some("exposed") => 1,
                Some("weathered") => 2,
                Some("oxidized") => 3,
                _ => 0,
            };
        }
        // `AbstractSkeleton`/`Giant` save nothing beyond the common set.
        MobVariant::Parched | MobVariant::Giant => {}
        // `AbstractNautilus`/`Nautilus` add no save data of their own.
        MobVariant::Nautilus { tame, owner, .. } => {
            *owner = crate::entity::nbt::read_uuid(tag.get("Owner"));
            *tame = owner.is_some();
        }
        // `ZombieNautilus.readAdditionalSaveData`
        // (`ZombieNautilus`) — the `Variant` holder.
        MobVariant::ZombieNautilus { variant, .. } => {
            *variant = tag
                .get_str(VARIANT_TAG)
                .map(|s| qualify_variant(s, "minecraft:zombie_nautilus_variant"));
        }
    }
    // `SkeletonHorse.readAdditionalSaveData`: `SkeletonTrap` (default false) and `SkeletonTrapTime` (default 0).
    if let MobVariant::SkeletonHorse { trap, trap_time, .. } = &mut mob.variant {
        *trap = bool_of(tag, "SkeletonTrap").unwrap_or(false);
        *trap_time = num(tag, "SkeletonTrapTime").unwrap_or(0.0) as i32;
    }
    if let Some((size, raw)) = slime_size {
        apply_slime_size(&mut mob, size, raw);
    }
    // `Leashable.readLeashData` (`Leashable`) — the `leash` node
    // (UUID int-array or X/Y/Z knot cell); resolution happens on the first
    // tick via `restoreLeashFromSave`.
    if let Some(c) = tag.get_compound("leash") {
        mob.leash = Some(crate::entity::leash::leash_from_nbt(c));
    }
    Some(mob)
}

/// `Panda.Gene` name → id (`Panda`).
fn panda_gene(name: &str) -> Option<u8> {
    Some(match name.strip_prefix("minecraft:").unwrap_or(name) {
        "normal" => 0,
        "lazy" => 1,
        "worried" => 2,
        "playful" => 3,
        "brown" => 4,
        "weak" => 5,
        "aggressive" => 6,
        _ => return None,
    })
}

/// `Entity.saveWithoutId`'s `LivingEntity`/`Mob`/type-specific half.
pub fn mob_to_nbt(mob: &MobData, tag: &mut mc_nbt::Compound) {
    use mc_nbt::{Compound, List, Tag};
    let l = &mob.living;
    // --- LivingEntity.addAdditionalSaveData (LivingEntity)
    tag.put_float("Health", l.health);
    tag.put_short("HurtTime", l.hurt_time as i16);
    tag.put_short("DeathTime", l.death_time as i16);
    tag.put_float("AbsorptionAmount", l.absorption);
    // `LivingEntity.addAdditionalSaveData` (`LivingEntity`): written only while a `lastHurtByMob` is set.
    if let Some(uuid) = l.last_hurt_by_mob_uuid {
        tag.insert("last_hurt_by_mob", crate::entity::nbt::uuid_tag(uuid));
        tag.put_int("ticks_since_last_hurt_by_mob", l.last_hurt_by_mob_ticks);
    }
    let mut attrs = Vec::with_capacity(l.attributes.instances().len());
    for inst in l.attributes.instances() {
        let mut c = Compound::new();
        c.put_str("id", inst.def.name);
        c.put_double("base", inst.base_value());
        let mods: Vec<Tag> = inst
            .permanent_modifiers()
            .map(|m| {
                let mut mc = Compound::new();
                mc.put_str("id", m.id.clone());
                mc.put_double("amount", m.amount);
                mc.put_str("operation", m.operation.name());
                Tag::Compound(mc)
            })
            .collect();
        if !mods.is_empty() {
            c.put_list("modifiers", List::from_vec(mods));
        }
        attrs.push(Tag::Compound(c));
    }
    tag.put_list("attributes", List::from_vec(attrs));
    if !l.effects.is_empty() {
        tag.put_list(
            "active_effects",
            List::from_vec(l.effects.values().map(effect_to_nbt).collect()),
        );
    }
    // `output.putBoolean("FallFlying", this.isFallFlying())`
    // (`LivingEntity`) — always written.
    tag.put_bool("FallFlying", l.fall_flying);
    // `equipment` — an unbounded map keyed by the slot name, empties dropped
    // (`EntityEquipment.CODEC`).
    let mut equip = Compound::new();
    for (i, stack) in l.equipment.iter().enumerate() {
        if stack.is_empty() {
            continue;
        }
        if let Some(name) = equipment_slot_name(i) {
            equip.insert(
                name,
                Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)),
            );
        }
    }
    if !equip.is_empty() {
        tag.insert("equipment", Tag::Compound(equip));
    }
    // --- Mob.addAdditionalSaveData (Mob)
    tag.put_bool("CanPickUpLoot", mob.can_pick_up_loot);
    tag.put_bool("PersistenceRequired", mob.persistence_required);
    if l.drop_chances.iter().any(|c| *c != DROP_CHANCE_DEFAULT) {
        let mut chances = Compound::new();
        for (i, chance) in l.drop_chances.iter().enumerate() {
            if *chance == DROP_CHANCE_DEFAULT {
                continue;
            }
            if let Some(name) = equipment_slot_name(i) {
                chances.put_float(name, *chance);
            }
        }
        tag.insert("drop_chances", Tag::Compound(chances));
    }
    tag.put_bool("LeftHanded", mob.left_handed);
    if mob.no_ai {
        tag.put_bool("NoAI", true);
    }
    // --- Mob.addAdditionalSaveData: DeathLootTable / DeathLootTableSeed (Mob)
    if let Some(table) = &mob.death_loot_table {
        tag.put_str("DeathLootTable", table.clone());
    }
    if mob.death_loot_table_seed != 0 {
        tag.put_long("DeathLootTableSeed", mob.death_loot_table_seed);
    }
    // --- AgeableMob / Animal
    tag.put_int("Age", mob.age);
    tag.put_int("ForcedAge", mob.forced_age);
    if mob.age_locked {
        tag.put_bool("AgeLocked", true);
    }
    tag.put_int("InLove", mob.in_love);
    if let Some(cause) = mob.love_cause {
        tag.put_int_array("LoveCause", uuid_to_int_array(cause));
    }
    // --- type-specific
    match &mob.variant {
        MobVariant::Zombie { baby, conversion, can_break_doors } => {
            tag.put_bool("IsBaby", *baby);
            tag.put_bool("CanBreakDoors", *can_break_doors);
            // `drowningTracker.addAdditionalSaveData`
            // (`ConversionTracker`, 26.3): the conversion timer
            // only while converting, and the affliction timer only while the
            // zombie is actually afflicted (the eye is in water).
            tag.put_int(
                "InWaterTime",
                if mob.affliction_time >= 0 { mob.affliction_time } else { -1 },
            );
            tag.put_int("DrownedConversionTime", if *conversion != -1 { *conversion } else { -1 });
        }
        MobVariant::Creeper { powered, max_swell, explosion_radius, ignited, .. } => {
            tag.put_bool("powered", *powered);
            tag.put_short("Fuse", *max_swell as i16);
            tag.put_byte("ExplosionRadius", *explosion_radius as i8);
            tag.put_bool("ignited", *ignited);
        }
        MobVariant::Slime { size, was_on_ground } => {
            tag.put_int("Size", *size - 1);
            tag.put_bool("wasOnGround", *was_on_ground);
        }
        MobVariant::Sheep { color, sheared } => {
            tag.put_bool("Sheared", *sheared);
            tag.put_byte("Color", *color as i8);
        }
        MobVariant::Cow { variant, sound_variant } => {
            write_variant(tag, VARIANT_TAG, variant);
            write_variant(tag, SOUND_VARIANT_TAG, sound_variant);
        }
        MobVariant::Pig { variant, sound_variant, .. } => {
            write_variant(tag, VARIANT_TAG, variant);
            write_variant(tag, SOUND_VARIANT_TAG, sound_variant);
        }
        // Zombie — the other zombie-family types share
        // Zombie's save keys; only `IsBaby` is modelled (`CanBreakDoors`
        // persists only on the `Zombie` arm).
        MobVariant::Husk { baby }
        | MobVariant::Drowned { baby }
        | MobVariant::ZombifiedPiglin { baby, .. } => {
            tag.put_bool("IsBaby", *baby);
            tag.put_int("InWaterTime", -1);
            tag.put_int("DrownedConversionTime", -1);
        }
        // `ZombieVillager.addAdditionalSaveData`
        // (`ZombieVillager`).
        MobVariant::ZombieVillager {
            baby,
            conversion_time,
            conversion_starter,
            gossips,
            offers,
            xp,
            kind,
            profession,
            level,
            finalized,
        } => {
            tag.put_bool("IsBaby", *baby);
            tag.put_int("InWaterTime", -1);
            tag.put_int("DrownedConversionTime", -1);
            let mut data = mc_nbt::Compound::new();
            data.put_str("type", kind);
            data.put_str("profession", profession);
            data.put_int("level", *level);
            tag.put_compound("VillagerData", data);
            // `output.putBoolean("VillagerDataFinalized", getVillagerDataFinalized())`
            // (`ZombieVillager`): the stored flag, not a constant.
            tag.put_bool("VillagerDataFinalized", *finalized);
            // `output.storeNullable("Offers", …)` (`ZombieVillager`)
            // — a missing (null) list stores nothing; the port's empty list
            // stands in for null.
            if !offers.is_empty() {
                write_offers(tag, offers);
            }
            write_gossips(tag, gossips);
            //  — `isConverting() ? villagerConversionTime : -1`.
            tag.put_int(
                "ConversionTime",
                if *conversion_time != -1 { *conversion_time } else { -1 },
            );
            if let Some(u) = conversion_starter {
                tag.insert("ConversionPlayer", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_int("Xp", *xp);
        }
        // `Skeleton.addAdditionalSaveData` → `freezingTracker` (`ConversionTracker`,
        // 26.3). `FreezingTime` is `isAfflicted ? afflictionTime : -1`; `freezing_tick` clears
        // `affliction_time` to -1 outside powder snow, so `>= 0` is the zombie arm's test.
        MobVariant::Skeleton => {
            tag.put_int("StrayConversionTime", if mob.converting { mob.conversion_time } else { -1 });
            tag.put_int("FreezingTime", if mob.affliction_time >= 0 { mob.affliction_time } else { -1 });
        }
        // `Stray`, `Bogged` and `WitherSkeleton` have no tracker and write no save data.
        MobVariant::Stray | MobVariant::Bogged { .. } | MobVariant::WitherSkeleton => {}
        // `Spider`/`CaveSpider` write nothing beyond the common set.
        MobVariant::Spider { .. } | MobVariant::CaveSpider { .. } => {}
        // `Enderman.addAdditionalSaveData` (`Enderman`) +
        // `NeutralMob` anger (`AngerTime`; the target id has no UUID here).
        MobVariant::Enderman { carried, anger_end_time, angry_at, .. } => {
            if let Some(state) = carried {
                tag.insert("carriedBlockState", mc_data::block::block_state_to_tag(*state));
            }
            if let Some(u) = angry_at {
                tag.insert("angry_at", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_long("anger_end_time", *anger_end_time);
        }
        // `Raider.addAdditionalSaveData` for the witch (`Raider`).
        MobVariant::Witch { raider, .. } => {
            write_raider_save(tag, raider);
        }
        // `Slime.addAdditionalSaveData` (`Slime`).
        MobVariant::MagmaCube { size, was_on_ground } => {
            tag.put_int("Size", *size - 1);
            tag.put_bool("wasOnGround", *was_on_ground);
        }
        // `SulfurCube.addAdditionalSaveData` (`SulfurCube`) plus
        // the cube keys from `AbstractCubeMob.addAdditionalSaveData`
        // (`AbstractCubeMob`).
        MobVariant::SulfurCube {
            size,
            was_on_ground,
            from_bucket,
            pickup_timer,
            fuse,
            ..
        } => {
            tag.put_int("Size", *size - 1);
            tag.put_bool("wasOnGround", *was_on_ground);
            tag.put_int("pickup_timer", *pickup_timer);
            tag.put_bool("from_bucket", *from_bucket);
            tag.put_int("fuse", *fuse);
        }
        MobVariant::Silverfish => {}
        // `Endermite.addAdditionalSaveData` (`Endermite`).
        MobVariant::Endermite { life } => {
            tag.put_int("Lifetime", *life);
        }
        // `Phantom.addAdditionalSaveData` (`Phantom`).
        MobVariant::Phantom { size } => {
            tag.put_int("size", *size);
            if mob.ai.state.phantom_anchor_set {
                let a = mob.ai.state.phantom_anchor;
                tag.put_list(
                    "anchor_pos",
                    List::from_vec(vec![
                        Tag::Int(a.x),
                        Tag::Int(a.y),
                        Tag::Int(a.z),
                    ]),
                );
            }
        }
        // MushroomCow.
        MobVariant::Mooshroom { variant, stew_effects, .. } => {
            tag.put_str("Type", if *variant == 1 { "brown" } else { "red" });
            // `output.storeNullable("stew_effects", …)`; the codec omits a
            // `duration` equal to the 160 default (`lenientOptionalFieldOf`).
            if let Some(entries) = stew_effects {
                let list = entries
                    .iter()
                    .map(|(id, duration)| {
                        let mut c = Compound::new();
                        c.put_str("id", id);
                        if *duration != 160 {
                            c.put_int("duration", *duration);
                        }
                        Tag::Compound(c)
                    })
                    .collect();
                tag.put_list("stew_effects", List::from_vec(list));
            }
        }
        // Chicken.
        MobVariant::Chicken { variant, sound_variant, egg_time, jockey } => {
            tag.put_bool("IsChickenJockey", *jockey);
            tag.put_int("EggLayTime", *egg_time);
            write_variant(tag, VARIANT_TAG, variant);
            write_variant(tag, SOUND_VARIANT_TAG, sound_variant);
        }
        // Rabbit.
        MobVariant::Rabbit { variant, more_carrot_ticks } => {
            tag.put_int("RabbitType", *variant);
            tag.put_int("MoreCarrotTicks", *more_carrot_ticks);
        }
        // TamableAnimal (`Owner` UUID array + `Sitting`);
        // Wolf.
        MobVariant::Wolf {
            variant, sound_variant, tame, owner, collar, sitting, anger_end_time, angry_at, ..
        } => {
            if let Some(u) = angry_at {
                tag.insert("angry_at", crate::entity::nbt::uuid_tag(*u));
            }
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Sitting", *sitting);
            tag.put_byte("CollarColor", *collar as i8);
            tag.put_long("anger_end_time", *anger_end_time);
            write_variant(tag, VARIANT_TAG, variant);
            write_variant(tag, SOUND_VARIANT_TAG, sound_variant);
            let _ = tame;
        }
        MobVariant::Cat { variant, sound_variant, tame, owner, collar, sitting, .. } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Sitting", *sitting);
            tag.put_byte("CollarColor", *collar as i8);
            write_variant(tag, VARIANT_TAG, variant);
            write_variant(tag, SOUND_VARIANT_TAG, sound_variant);
            let _ = tame;
        }
        // Ocelot.
        MobVariant::Ocelot { trusting, .. } => {
            tag.put_bool("Trusting", *trusting);
        }
        // Fox.addAdditionalSaveData (`Fox`): `Trusted` = `getTrustedEntities()` (slot 0, then slot 1).
        MobVariant::Fox { kind, sitting, sleeping, crouching, trusted, .. } => {
            tag.put_bool("Sleeping", *sleeping);
            tag.put_bool("Sitting", *sitting);
            tag.put_bool("Crouching", *crouching);
            tag.put_str("Type", if *kind == 1 { "snow" } else { "red" });
            let list = trusted.iter().flatten().map(|u| crate::entity::nbt::uuid_tag(*u)).collect();
            tag.insert("Trusted", mc_nbt::Tag::List(mc_nbt::List::from_vec(list)));
        }
        // TamableAnimal keys + Parrot `Variant`.
        MobVariant::Parrot { variant, tame, owner, sitting } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Sitting", *sitting);
            tag.put_int("Variant", *variant);
            let _ = tame;
        }
        // Bat.
        MobVariant::Bat { resting } => {
            tag.put_byte("BatFlags", if *resting { 1 } else { 0 });
        }
        // Goat:addAdditionalSaveData.
        MobVariant::Goat { screaming, left_horn, right_horn, .. } => {
            tag.put_bool("IsScreamingGoat", *screaming);
            tag.put_bool("HasLeftHorn", *left_horn);
            tag.put_bool("HasRightHorn", *right_horn);
        }
        // Frog:addAdditionalSaveData.
        MobVariant::Frog { variant, .. } => {
            write_variant(
                tag,
                VARIANT_TAG,
                &Some(
                    match variant {
                        1 => "minecraft:warm",
                        2 => "minecraft:cold",
                        _ => "minecraft:temperate",
                    }
                    .to_string(),
                ),
            );
        }
        // Axolotl:addAdditionalSaveData.
        MobVariant::Axolotl { variant, from_bucket, .. } => {
            tag.put_int("Variant", *variant);
            tag.put_bool("FromBucket", *from_bucket);
        }
        // Armadillo:addAdditionalSaveData.
        MobVariant::Armadillo { state, scute_time, .. } => {
            tag.put_str(
                "state",
                match state {
                    1 => "rolling",
                    2 => "scared",
                    3 => "unrolling",
                    _ => "idle",
                },
            );
            tag.put_int("scute_time", *scute_time);
        }
        // Turtle:addAdditionalSaveData (`home_pos` not modelled).
        MobVariant::Turtle { has_egg, .. } => {
            tag.put_bool("has_egg", *has_egg);
        }
        // `PolarBear.addAdditionalSaveData` → `NeutralMob.addPersistentAngerSaveData` (`NeutralMob`, `anger_end_time`).
        MobVariant::PolarBear { anger_end_time, .. } => {
            tag.put_long("anger_end_time", *anger_end_time);
        }
        // Panda:addAdditionalSaveData.
        MobVariant::Panda { main_gene, hidden_gene, unhappy_counter, .. } => {
            const GENE_NAMES: [&str; 7] =
                ["normal", "lazy", "worried", "playful", "brown", "weak", "aggressive"];
            tag.put_str(
                "MainGene",
                GENE_NAMES[(*main_gene as usize).min(6)],
            );
            tag.put_str(
                "HiddenGene",
                GENE_NAMES[(*hidden_gene as usize).min(6)],
            );
            tag.put_int("UnhappyCounter", *unhappy_counter);
        }
        // Squid adds no save data.
        MobVariant::Squid { .. } | MobVariant::GlowSquid { .. } => {}
        // Dolphin:addAdditionalSaveData.
        MobVariant::Dolphin { moistness, got_fish } => {
            tag.put_bool("GotFish", *got_fish);
            tag.put_int("Moistness", *moistness);
        }
        // AbstractFish + per-type.
        MobVariant::Cod { from_bucket } => {
            tag.put_bool("FromBucket", *from_bucket);
        }
        MobVariant::Salmon { size, from_bucket } => {
            tag.put_bool("FromBucket", *from_bucket);
            tag.put_str(
                "type",
                match size {
                    0 => "small",
                    2 => "large",
                    _ => "medium",
                },
            );
        }
        MobVariant::TropicalFish { variant, from_bucket, .. } => {
            tag.put_bool("FromBucket", *from_bucket);
            tag.put_int("Variant", *variant);
        }
        MobVariant::Pufferfish { puff, from_bucket, .. } => {
            tag.put_bool("FromBucket", *from_bucket);
            tag.put_int("PuffState", *puff);
        }
        MobVariant::Blaze { .. } | MobVariant::Strider { .. } => {}
        // `Ghast` — a byte.
        MobVariant::Ghast { explosion_power, .. } => {
            tag.put_byte("ExplosionPower", *explosion_power as i8);
        }
        MobVariant::HappyGhast { still_timeout, .. } => {
            tag.put_int("still_timeout", *still_timeout);
        }
        MobVariant::Piglin { baby, immune_to_zombification, time_in_overworld, cannot_hunt, .. } => {
            tag.put_bool("IsImmuneToZombification", *immune_to_zombification);
            tag.put_int("TimeInOverworld", *time_in_overworld);
            tag.put_bool("IsBaby", *baby);
            tag.put_bool("CannotHunt", *cannot_hunt);
        }
        MobVariant::PiglinBrute { immune_to_zombification, time_in_overworld } => {
            tag.put_bool("IsImmuneToZombification", *immune_to_zombification);
            tag.put_int("TimeInOverworld", *time_in_overworld);
        }
        MobVariant::Hoglin { immune_to_zombification, time_in_overworld, cannot_be_hunted } => {
            tag.put_bool("IsImmuneToZombification", *immune_to_zombification);
            tag.put_int("TimeInOverworld", *time_in_overworld);
            tag.put_bool("CannotBeHunted", *cannot_be_hunted);
        }
        MobVariant::Zoglin { baby } => {
            tag.put_bool("IsBaby", *baby);
        }
        // `Vindicator.addAdditionalSaveData` (`Vindicator`).
        MobVariant::Vindicator { johnny, raider } => {
            if *johnny {
                tag.put_bool("Johnny", true);
            }
            write_raider_save(tag, raider);
        }
        // `Pillager.addAdditionalSaveData` (`Pillager`) — the
        // 5-slot inventory is not modelled (documented omission).
        MobVariant::Pillager { raider, .. } => {
            write_raider_save(tag, raider);
        }
        // `SpellcasterIllager.addAdditionalSaveData`.
        MobVariant::Evoker { spell_casting_tick_count, raider, .. }
        | MobVariant::Illusioner { spell_casting_tick_count, raider, .. } => {
            tag.put_int("SpellTicks", *spell_casting_tick_count);
            write_raider_save(tag, raider);
        }
        // `Vex.addAdditionalSaveData` (`Vex`): `bound_pos`,
        // `life_ticks` (only when limited) and the owner UUID (`EntityReference.store`).
        MobVariant::Vex { bound_origin, has_limited_life, limited_life_ticks, owner_uuid, .. } => {
            if let Some(pos) = bound_origin {
                write_pos(tag, "bound_pos", *pos);
            }
            if *has_limited_life {
                tag.put_int("life_ticks", *limited_life_ticks);
            }
            if let Some(u) = owner_uuid {
                tag.insert("owner", crate::entity::nbt::uuid_tag(*u));
            }
        }
        // `Guardian` adds no save data of its own.
        MobVariant::Guardian { .. } | MobVariant::ElderGuardian { .. } => {}
        // `Shulker.addAdditionalSaveData` (`Shulker`).
        MobVariant::Shulker { attach_face, peek, color, .. } => {
            tag.put_byte("AttachFace", *attach_face as i8);
            tag.put_byte("Peek", *peek as i8);
            tag.put_byte("Color", *color as i8);
        }
        // `SnowGolem.addAdditionalSaveData` (`SnowGolem`).
        MobVariant::SnowGolem { pumpkin } => {
            tag.put_bool("Pumpkin", *pumpkin);
        }
        // `Villager.addAdditionalSaveData` (`Villager`) — the
        // `VillagerData` record, the finalized flag, food level, XP and the
        // `MerchantOffers` list (`AbstractVillager`).
        MobVariant::Villager {
            profession,
            kind,
            level,
            xp,
            food_level,
            finalized,
            offers,
            offers_init,
            last_restock,
            restocks_today,
            gossips,
            last_gossip_decay,
            inventory,
            ..
        } => {
            let mut data = mc_nbt::Compound::new();
            data.put_str("type", kind);
            data.put_str("profession", profession);
            data.put_int("level", *level);
            tag.put_compound("VillagerData", data);
            tag.put_bool("VillagerDataFinalized", *finalized);
            tag.put_byte("FoodLevel", *food_level as i8);
            tag.put_int("Xp", *xp);
            tag.put_long("LastRestock", *last_restock);
            // `Villager.addAdditionalSaveData` (`Villager`): the keys are
            // VillagerData, VillagerDataFinalized, FoodLevel, Gossips, Xp, LastRestock, LastGossipDecay, RestocksToday, then the
            // AbstractVillager Offers and Inventory keys (`AbstractVillager`).
            tag.put_long("LastGossipDecay", *last_gossip_decay);
            tag.put_int("RestocksToday", *restocks_today);
            // `InventoryCarrier.writeInventoryToTag` (`InventoryCarrier`):
            // only non-empty stacks, in slot order (`SimpleContainer.storeAsItemList`).
            tag.put_list("Inventory", write_villager_inventory(inventory));
            // `AbstractVillager.addAdditionalSaveData` (`AbstractVillager`) stores
            // `Offers` exactly when the list is non-null (initialized) —
            // a lazy-init villager saves no `Offers` and regenerates on load.
            if *offers_init {
                write_offers(tag, offers);
            }
            // `Villager.addAdditionalSaveData` → `Gossips` (`Villager`).
            write_gossips(tag, gossips);
        }
        // `WanderingTrader.addAdditionalSaveData`
        // (`WanderingTrader`).
        MobVariant::WanderingTrader { offers, offers_init, despawn_delay, wander_target, inventory, .. } => {
            // `InventoryCarrier.writeInventoryToTag` (`InventoryCarrier`,
            // from `AbstractVillager.addAdditionalSaveData`, `AbstractVillager`).
            tag.put_list("Inventory", write_villager_inventory(inventory));
            // `AbstractVillager.addAdditionalSaveData` — only
            // an initialized offer list is stored.
            if *offers_init {
                write_offers(tag, offers);
            }
            tag.put_int("DespawnDelay", *despawn_delay);
            // `output.storeNullable("wander_target", BlockPos.CODEC, this
            // .wanderTarget)` (`WanderingTrader`).
            if let Some(pos) = wander_target {
                write_pos(tag, "wander_target", *pos);
            }
        }
        // `AbstractHorse.addAdditionalSaveData`
        // (`AbstractHorse`).
        MobVariant::Horse {
            tame,
            owner,
            temper,
            eating,
            bred,
            variant,
            ..
        } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Tame", *tame);
            tag.put_int("Temper", *temper);
            tag.put_bool("EatingHaystack", *eating);
            tag.put_bool("Bred", *bred);
            // `Horse.addAdditionalSaveData` (`Horse`).
            tag.put_int("Variant", *variant);
        }
        MobVariant::Donkey {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            items,
            ..
        }
        | MobVariant::Mule {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            items,
            ..
        } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Tame", *tame);
            tag.put_int("Temper", *temper);
            tag.put_bool("EatingHaystack", *eating);
            tag.put_bool("Bred", *bred);
            // `AbstractChestedHorse.addAdditionalSaveData`
            // (`AbstractChestedHorse`): the
            // `ChestedHorse` bool plus the `Items` list of
            // `ItemStackWithSlot` compounds (slot = index).
            if *chested {
                tag.put_bool("ChestedHorse", true);
                let list = items
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(i, s)| {
                        let mut c = beichen_world::items_nbt::stack_to_nbt(s);
                        c.put_int("Slot", i as i32);
                        Tag::Compound(c)
                    })
                    .collect::<Vec<_>>();
                if !list.is_empty() {
                    tag.put_list("Items", List::from_vec(list));
                }
            }
        }
        MobVariant::SkeletonHorse {
            tame,
            owner,
            temper,
            eating,
            bred,
            ..
        }
        | MobVariant::ZombieHorse {
            tame,
            owner,
            temper,
            eating,
            bred,
            ..
        } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Tame", *tame);
            tag.put_int("Temper", *temper);
            tag.put_bool("EatingHaystack", *eating);
            tag.put_bool("Bred", *bred);
        }
        MobVariant::Llama {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            strength,
            llama_variant,
            items,
            ..
        }
        | MobVariant::TraderLlama {
            tame,
            owner,
            temper,
            eating,
            bred,
            chested,
            strength,
            llama_variant,
            items,
            ..
        } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Tame", *tame);
            tag.put_int("Temper", *temper);
            tag.put_bool("EatingHaystack", *eating);
            tag.put_bool("Bred", *bred);
            if *chested {
                tag.put_bool("ChestedHorse", true);
                let list = items
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.is_empty())
                    .map(|(i, s)| {
                        let mut c = beichen_world::items_nbt::stack_to_nbt(s);
                        c.put_int("Slot", i as i32);
                        Tag::Compound(c)
                    })
                    .collect::<Vec<_>>();
                if !list.is_empty() {
                    tag.put_list("Items", List::from_vec(list));
                }
            }
            // `Llama.addAdditionalSaveData` (`Llama`).
            tag.put_int("Strength", *strength);
            tag.put_str(
                "Variant",
                match *llama_variant {
                    1 => "minecraft:white",
                    2 => "minecraft:brown",
                    3 => "minecraft:grey",
                    _ => "minecraft:creamy",
                },
            );
        }
        MobVariant::Camel {
            tame,
            owner,
            temper,
            eating,
            bred,
            last_pose_change_tick,
            ..
        } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Tame", *tame);
            tag.put_int("Temper", *temper);
            tag.put_bool("EatingHaystack", *eating);
            tag.put_bool("Bred", *bred);
            // `Camel.addAdditionalSaveData` (`Camel`).
            tag.put_long("LastPoseTick", *last_pose_change_tick);
        }
        // `CamelHusk` shares `Camel`'s save format.
        MobVariant::CamelHusk {
            tame,
            owner,
            temper,
            eating,
            bred,
            last_pose_change_tick,
            ..
        } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            tag.put_bool("Tame", *tame);
            tag.put_int("Temper", *temper);
            tag.put_bool("EatingHaystack", *eating);
            tag.put_bool("Bred", *bred);
            tag.put_long("LastPoseTick", *last_pose_change_tick);
        }
        // `IronGolem.addAdditionalSaveData` (`IronGolem`).
        MobVariant::IronGolem { player_created, anger_end_time, angry_at, .. } => {
            tag.put_bool("PlayerCreated", *player_created);
            // `NeutralMob.addPersistentAngerSaveData` (`NeutralMob`): `anger_end_time`, then `angry_at`.
            tag.put_long("anger_end_time", *anger_end_time);
            if let Some(u) = angry_at {
                tag.insert("angry_at", crate::entity::nbt::uuid_tag(*u));
            }
        }
        // `WitherBoss.addAdditionalSaveData` (`WitherBoss`).
        MobVariant::Wither { invulnerable_ticks, .. } => {
            tag.put_int("Invul", *invulnerable_ticks);
        }
        // `Ravager.addAdditionalSaveData` (`Ravager`).
        MobVariant::Ravager { attack_tick, stunned_tick, roar_tick, raider } => {
            tag.put_int("AttackTick", *attack_tick);
            tag.put_int("StunTick", *stunned_tick);
            tag.put_int("RoarTick", *roar_tick);
            write_raider_save(tag, raider);
        }
        // `Warden.addAdditionalSaveData` (`Warden`) — the `anger` codec
        // (`createUuidAngerPairs`) and the `listener` (`VibrationSystem.Data.CODEC`, the queue
        // included: `Data.CODEC`, `VibrationSystem`).
        MobVariant::Warden { anger, vibration, .. } => {
            tag.put_compound("anger", anger.to_nbt());
            tag.put_compound("listener", vibration.to_nbt());
        }
        // `Breeze` writes nothing of its own (`Breeze`).
        MobVariant::Breeze { .. } => {}
        // `Bee.addAdditionalSaveData` (`Bee`).
        MobVariant::Bee {
            has_nectar,
            has_stung,
            ticks_since_pollination,
            cannot_enter_hive_ticks,
            crops_grown_since_pollination,
            anger_end_time,
            anger_target: _,
            angry_at,
            hive_pos,
            flower_pos,
            // The locate cooldown and the blacklist are runtime state, not saved.
            ..
        } => {
            if let Some(u) = angry_at {
                tag.insert("angry_at", crate::entity::nbt::uuid_tag(*u));
            }
            if let Some(p) = hive_pos {
                write_pos(tag, "hive_pos", *p);
            }
            if let Some(p) = flower_pos {
                write_pos(tag, "flower_pos", *p);
            }
            tag.put_bool("HasNectar", *has_nectar);
            tag.put_bool("HasStung", *has_stung);
            tag.put_int("TicksSincePollination", *ticks_since_pollination);
            tag.put_int("CannotEnterHiveTicks", *cannot_enter_hive_ticks);
            tag.put_int("CropsGrownSincePollination", *crops_grown_since_pollination);
            tag.put_long("anger_end_time", *anger_end_time);
        }
        // `Allay.addAdditionalSaveData` (`Allay`): `writeInventoryToTag` (the one-slot
        // `SimpleContainer`, `InventoryCarrier`), the `listener` node
        // (`output.store("listener", VibrationSystem.Data.CODEC, this.vibrationData)`) and
        // `DuplicationCooldown`. The held stack is the main-hand equipment, saved with the common set.
        MobVariant::Allay { duplication_cooldown, vibration, inventory, .. } => {
            tag.put_list("Inventory", write_villager_inventory(inventory));
            tag.put_compound("listener", vibration.to_nbt());
            tag.put_long("DuplicationCooldown", *duplication_cooldown);
        }
        // `Sniffer` writes nothing beyond the common set.
        MobVariant::Sniffer { .. } => {}
        // `Tadpole.addAdditionalSaveData` (`Tadpole`) writes its
        // own `Age`/`AgeLocked`; the common `AgeableMob` writes above already
        // emit both from `mob.age`/`mob.age_locked`.
        MobVariant::Tadpole { .. } => {}
        // `Creaking.addAdditionalSaveData` (`Creaking`).
        MobVariant::Creaking { home_pos, .. } => {
            if let Some(p) = home_pos {
                write_pos(tag, "home_pos", *p);
            }
        }
        // `CopperGolem.addAdditionalSaveData` (`CopperGolem`).
        MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } => {
            tag.put_long("next_weather_age", *next_weathering_tick);
            tag.put_str(
                "weather_state",
                match weather_state {
                    1 => "exposed",
                    2 => "weathered",
                    3 => "oxidized",
                    _ => "unaffected",
                },
            );
        }
        // `AbstractSkeleton`/`Giant` write nothing beyond the common set.
        MobVariant::Parched | MobVariant::Giant => {}
        // `AbstractNautilus`/`Nautilus` add no save data of their own.
        MobVariant::Nautilus { tame, owner, .. } => {
            if let Some(u) = owner {
                tag.insert("Owner", crate::entity::nbt::uuid_tag(*u));
            }
            let _ = tame;
        }
        // `ZombieNautilus.addAdditionalSaveData`
        // (`ZombieNautilus`).
        MobVariant::ZombieNautilus { variant, .. } => {
            write_variant(tag, VARIANT_TAG, variant);
        }
    }
    // `SkeletonHorse.addAdditionalSaveData` (`SkeletonHorse`): `SkeletonTrap`, `SkeletonTrapTime`.
    if let MobVariant::SkeletonHorse { trap, trap_time, .. } = &mob.variant {
        tag.put_bool("SkeletonTrap", *trap);
        tag.put_int("SkeletonTrapTime", *trap_time);
    }
    // `Leashable.writeLeashData` (`Leashable`): the `leash` node
    // holds the holder uuid or the knot cell.
    if let Some(data) = &mob.leash {
        if let Some(t) = crate::entity::leash::leash_to_nbt(data, None) {
            tag.insert("leash", t);
        }
    }
}

/// `MerchantOffers.CODEC` — `{Recipes: [MerchantOffer, …]}` under `Offers`
/// (`MerchantOffers`); a missing list yields an empty `MerchantOffers`.
fn read_offers(tag: &mc_nbt::Compound) -> MerchantOffers {
    let mut offers = MerchantOffers::new();
    let Some(list) = tag.get_compound("Offers").and_then(|o| o.get_list("Recipes")) else {
        return offers;
    };
    for entry in list.iter() {
        let Some(rec) = entry.as_compound() else { continue };
        if let Some(offer) = offer_from_nbt(rec) {
            offers.push(offer);
        }
    }
    offers
}

/// `MerchantOffer.CODEC` (`MerchantOffer`): `buy`,
/// `buyB`, `sell`, `uses`, `maxUses`, `rewardExp`, `specialPrice`,
/// `demand`, `priceMultiplier`, `xp`.
fn offer_from_nbt(tag: &mc_nbt::Compound) -> Option<mc_protocol::item::MerchantOffer> {
    use mc_protocol::item::ItemCost;
    // `ItemCost.CODEC` (`ItemCost`): `{id, count, components?}`, the components being a
    // `DataComponentExactPredicate` (a component map: `potion_contents` pins the wandering trader's water bottle).
    let cost = |t: &mc_nbt::Compound| -> Option<ItemCost> {
        let name = t.get_str("id")?;
        let item = mc_data::item::Item::from_name(name)?;
        let count = t.get_int("count").unwrap_or(1);
        let mut cost = ItemCost::new(item, count);
        if let Some(components) = t.get_compound("components") {
            let patch = beichen_world::item_components::patch_from_nbt(components);
            cost.components = mc_protocol::item::DataComponentExactPredicate { entries: patch.added().to_vec() };
        }
        Some(cost)
    };
    let buy = cost(tag.get_compound("buy")?)?;
    let buy_b = tag.get_compound("buyB").and_then(cost);
    let sell = tag.get_compound("sell")?;
    let result = beichen_world::items_nbt::stack_from_nbt(sell)?;
    let mut offer = mc_protocol::item::MerchantOffer::new(
        buy,
        buy_b,
        result,
        tag.get_int("maxUses").unwrap_or(4),
        tag.get_int("xp").unwrap_or(1),
        tag.get_float("priceMultiplier").unwrap_or(0.0),
    );
    offer.uses = tag.get_int("uses").unwrap_or(0);
    offer.reward_exp = tag.get_byte("rewardExp").map(|b| b != 0).unwrap_or(true);
    offer.special_price_diff = tag.get_int("specialPrice").unwrap_or(0);
    offer.demand = tag.get_int("demand").unwrap_or(0);
    Some(offer)
}

/// `write_offers` — the NBT form above.
fn write_offers(tag: &mut mc_nbt::Compound, offers: &MerchantOffers) {
    let mut list = mc_nbt::List::new();
    for offer in offers.iter() {
        let mut rec = mc_nbt::Compound::new();
        let write_cost = |out: &mut mc_nbt::Compound, key: &str, cost: &mc_protocol::item::ItemCost| {
            let mut c = mc_nbt::Compound::new();
            c.put_str("id", cost.item.name());
            if cost.count != 1 {
                c.put_int("count", cost.count);
            }
            if !cost.components.entries.is_empty() {
                let comps = beichen_world::item_components::patch_to_nbt(&cost.components.as_patch());
                if !comps.is_empty() {
                    c.put_compound("components", comps);
                }
            }
            out.put_compound(key, c);
        };
        write_cost(&mut rec, "buy", &offer.base_cost_a);
        if let Some(b) = &offer.cost_b {
            write_cost(&mut rec, "buyB", b);
        }
        rec.put_compound("sell", beichen_world::items_nbt::stack_to_nbt(&offer.result));
        if offer.uses != 0 {
            rec.put_int("uses", offer.uses);
        }
        rec.put_int("maxUses", offer.max_uses);
        if !offer.reward_exp {
            rec.put_bool("rewardExp", false);
        }
        if offer.special_price_diff != 0 {
            rec.put_int("specialPrice", offer.special_price_diff);
        }
        if offer.demand != 0 {
            rec.put_int("demand", offer.demand);
        }
        if offer.price_multiplier != 0.0 {
            rec.put_float("priceMultiplier", offer.price_multiplier);
        }
        rec.put_int("xp", offer.xp);
        list.push(mc_nbt::Tag::Compound(rec));
    }
    let mut offers_tag = mc_nbt::Compound::new();
    offers_tag.put_list("Recipes", list);
    tag.put_compound("Offers", offers_tag);
}

/// `InventoryCarrier.readInventoryFromTag` (`InventoryCarrier`): the
/// `Inventory` list is replayed through `SimpleContainer.fromItemList`, which
/// `addItem`s each stack into the empty container (`SimpleContainer`).
fn read_villager_inventory(tag: &mc_nbt::Compound) -> VillagerInventory {
    let mut inventory = VillagerInventory::default();
    read_inventory_into(&mut inventory, tag);
    inventory
}

/// [`read_villager_inventory`] into an existing (empty) container of any size.
fn read_inventory_into(inventory: &mut VillagerInventory, tag: &mc_nbt::Compound) {
    if let Some(list) = tag.get_list("Inventory") {
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            if let Some(stack) = beichen_world::items_nbt::stack_from_nbt(c) {
                inventory.add_item(&stack);
            }
        }
    }
}

/// `SimpleContainer.storeAsItemList` (`SimpleContainer`): the
/// non-empty stacks in slot order, as a plain `ItemStack` list (no `Slot`).
fn write_villager_inventory(inventory: &VillagerInventory) -> mc_nbt::List {
    mc_nbt::List::from_vec(
        inventory
            .items
            .iter()
            .filter(|stack| !stack.is_empty())
            .map(|stack| mc_nbt::Tag::Compound(beichen_world::items_nbt::stack_to_nbt(stack)))
            .collect(),
    )
}

/// `GossipContainer.CODEC` (`GossipContainer`) — the
/// `Gossips` list of `{Target: [I;4], Type: <type id>, Value: int}`.
fn read_gossips(tag: &mc_nbt::Compound) -> GossipContainer {
    let mut entries = Vec::new();
    if let Some(list) = tag.get_list("Gossips") {
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            let Some(target) = crate::entity::nbt::read_uuid(c.get("Target")) else {
                continue;
            };
            let Some(ty) = c.get_str("Type").and_then(GossipType::from_id) else {
                continue;
            };
            entries.push((target, ty, c.get_int("Value").unwrap_or(0)));
        }
    }
    GossipContainer::from_entries(entries)
}

fn write_gossips(tag: &mut mc_nbt::Compound, gossips: &GossipContainer) {
    let entries = gossips.unpack();
    if entries.is_empty() {
        return;
    }
    let mut list = mc_nbt::List::new();
    for (target, ty, value) in entries {
        let mut c = mc_nbt::Compound::new();
        c.insert("Target", crate::entity::nbt::uuid_tag(target));
        c.put_str("Type", ty.id());
        c.put_int("Value", value);
        list.push(mc_nbt::Tag::Compound(c));
    }
    tag.put_list("Gossips", list);
}

/// Plain `minecraft:villager_type` / `minecraft:villager_profession` registry
/// id for the synched `VillagerData` serializer (0 when unknown).
fn villager_type_id(name: &str) -> i32 {
    villager_registry_id("minecraft:villager_type", name)
}
fn villager_profession_id(name: &str) -> i32 {
    villager_registry_id("minecraft:villager_profession", name)
}

/// `Villager.DATA_VILLAGER_DATA` (index 19, `Villager`): the `VillagerData` holder of a villager's
/// type, profession and level. The spawn metadata and the server's runtime push share this encoding.
pub fn villager_data_value(kind: &str, profession: &str, level: i32) -> EntityDataValue {
    EntityDataValue::VillagerData {
        villager_type: villager_type_id(kind),
        profession: villager_profession_id(profession),
        level,
    }
}
fn villager_registry_id(registry: &str, name: &str) -> i32 {
    mc_data::synced::entry_id(registry, name)
        .map(|v| v as i32)
        .or_else(|| mc_data::registry::protocol_id(registry, name).map(|v| v as i32))
        .unwrap_or(0)
}

/// `Raider.readAdditionalSaveData` (`Raider`) +
/// `PatrollingMonster.readAdditionalSaveData` (`PatrollingMonster`).
/// `RaidId` cannot be resolved without the level (documented omission).
fn read_raider_save(tag: &mc_nbt::Compound, raider: &mut RaiderState) {
    raider.wave = num(tag, "Wave").unwrap_or(0.0) as i32;
    raider.can_join_raid = bool_of(tag, "CanJoinRaid").unwrap_or(false);
    raider.patrol_target = tag.get("patrol_target").and_then(int_array_pos);
    raider.patrol_leader = bool_of(tag, "PatrolLeader").unwrap_or(false);
    raider.patrolling = bool_of(tag, "Patrolling").unwrap_or(false);
    raider.raid_id = num(tag, "RaidId").map(|v| v as i32);
    raider.ticks_outside_raid = num(tag, "TicksOutsideRaid").unwrap_or(0.0) as i32;
}

/// `Raider.addAdditionalSaveData` (`Raider`) +
/// `PatrollingMonster.addAdditionalSaveData` (`PatrollingMonster`).
/// `RaidId` is not written (no raids are ported).
fn write_raider_save(tag: &mut mc_nbt::Compound, raider: &RaiderState) {
    tag.put_int("Wave", raider.wave);
    tag.put_bool("CanJoinRaid", raider.can_join_raid);
    if let Some(pos) = raider.patrol_target {
        write_pos(tag, "patrol_target", pos);
    }
    tag.put_bool("PatrolLeader", raider.patrol_leader);
    tag.put_bool("Patrolling", raider.patrolling);
    if let Some(id) = raider.raid_id {
        tag.put_int("RaidId", id);
    }
    tag.put_int("TicksOutsideRaid", raider.ticks_outside_raid);
}

/// `BlockPos.CODEC`'s int-array form (`[x, y, z]`). Vanilla writes a
/// `TAG_Int_Array`; `[I; x, y, z]`-shaped lists from hand-written NBT parse
/// the same way.
fn int_array_pos(t: &mc_nbt::Tag) -> Option<mc_data::math::BlockPos> {
    if let mc_nbt::Tag::IntArray(v) = t {
        if v.len() >= 3 {
            return Some(mc_data::math::BlockPos::new(v[0], v[1], v[2]));
        }
        return None;
    }
    let list = t.as_list()?;
    let mut it = list.iter();
    let x = it.next()?.as_f64()?;
    let y = it.next()?.as_f64()?;
    let z = it.next()?.as_f64()?;
    Some(mc_data::math::BlockPos::new(x as i32, y as i32, z as i32))
}

/// `BlockPos.CODEC` encode — the `[I; x, y, z]` int array vanilla writes.
fn write_pos(tag: &mut mc_nbt::Compound, key: &str, pos: mc_data::math::BlockPos) {
    tag.put_int_array(key, vec![pos.x, pos.y, pos.z]);
}

/// `DropChances.DEFAULT` = 0.085 for every slot (`DropChances`).
const DROP_CHANCE_DEFAULT: f32 = 0.085;

/// `dropChances`/`equipment`/`EntityEquipment` slot index → serialized name
/// (`EquipmentSlot.getSerializedName`, 8 slots incl. `saddle`).
pub(crate) fn equipment_slot_name(i: usize) -> Option<&'static str> {
    Some(match i {
        0 => "mainhand",
        1 => "offhand",
        2 => "feet",
        3 => "legs",
        4 => "chest",
        5 => "head",
        6 => "body",
        7 => "saddle",
        _ => return None,
    })
}

pub(crate) fn equipment_slot_index(name: &str) -> Option<usize> {
    (0..8).find(|i| equipment_slot_name(*i) == Some(name))
}

// ---------------------------------------------------------------------------
// Legacy mob NBT (pre-`equipment` / pre-1.20.5 keys). Structure templates
// shipped with old `DataVersion`s, datapack templates and old saves still
// carry these shapes; each reader only runs when the modern key is absent.
// ---------------------------------------------------------------------------

/// `HandItems` order: `[mainhand, offhand]`.
const LEGACY_HAND_SLOTS: [usize; 2] = [0, 1];
/// `ArmorItems` order: `[feet, legs, chest, head]`.
const LEGACY_ARMOR_SLOTS: [usize; 4] = [2, 3, 4, 5];

/// A stack under a legacy slot key: the 1.20.5+ `{id, count, components}`
/// codec, or the older `{id, Count, tag}` shape (its `tag.Damage` and
/// `tag.Enchantments` carried over to components). `None` for the empty
/// `{}` placeholder, an unknown id or a zero count.
pub(crate) fn legacy_stack_from_nbt(c: &mc_nbt::Compound) -> Option<ItemStack> {
    use mc_nbt::{Compound, Tag};
    c.get_str("id")?;
    let old_shape = !c.contains_key("count")
        && !c.contains_key("components")
        && (c.contains_key("Count") || c.contains_key("tag"));
    let stack = if old_shape {
        let mut modern = Compound::new();
        modern.insert("id", c.get("id")?.clone());
        modern.put_int("count", num(c, "Count").unwrap_or(1.0) as i32);
        if let Some(t) = c.get_compound("tag") {
            let mut comps = Compound::new();
            if let Some(damage) = num(t, "Damage").filter(|d| *d > 0.0) {
                comps.put_int("minecraft:damage", damage as i32);
            }
            if let Some(list) = t.get_list("Enchantments") {
                let mut levels = Compound::new();
                for e in list.iter() {
                    let Some(ec) = e.as_compound() else { continue };
                    let (Some(id), Some(lvl)) = (ec.get_str("id"), num(ec, "lvl")) else { continue };
                    let id = if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") };
                    levels.put_int(id, lvl as i32);
                }
                if !levels.is_empty() {
                    comps.insert("minecraft:enchantments", Tag::Compound(levels));
                }
            }
            if !comps.is_empty() {
                modern.insert("components", Tag::Compound(comps));
            }
        }
        beichen_world::items_nbt::stack_from_nbt(&modern)?
    } else {
        beichen_world::items_nbt::stack_from_nbt(c)?
    };
    (!stack.is_empty()).then_some(stack)
}

/// The legacy per-slot equipment keys as `(slot index, stack)` pairs:
/// `HandItems`, `ArmorItems`, `body_armor_item` / `ArmorItem` / `DecorItem`
/// (body slot) and `SaddleItem` / a pig-strider `Saddle: 1b` (saddle slot).
pub(crate) fn legacy_equipment_from(tag: &mc_nbt::Compound) -> Vec<(usize, ItemStack)> {
    let mut out = Vec::new();
    for (key, slots) in [("HandItems", &LEGACY_HAND_SLOTS[..]), ("ArmorItems", &LEGACY_ARMOR_SLOTS[..])] {
        let Some(list) = tag.get_list(key) else { continue };
        for (entry, &slot) in list.iter().zip(slots) {
            if let Some(stack) = entry.as_compound().and_then(legacy_stack_from_nbt) {
                out.push((slot, stack));
            }
        }
    }
    for key in ["body_armor_item", "ArmorItem", "DecorItem"] {
        if let Some(stack) = tag.get_compound(key).and_then(legacy_stack_from_nbt) {
            out.retain(|(slot, _)| *slot != SLOT_BODY);
            out.push((SLOT_BODY, stack));
            break;
        }
    }
    if let Some(stack) = tag.get_compound("SaddleItem").and_then(legacy_stack_from_nbt) {
        out.push((SLOT_SADDLE, stack));
    } else if bool_of(tag, "Saddle") == Some(true) {
        if let Some(saddle) = mc_data::item::Item::from_name("minecraft:saddle") {
            out.push((SLOT_SADDLE, ItemStack { item: saddle, count: 1, patch: DataComponentPatch::default() }));
        }
    }
    out
}

/// `HandDropChances` (`[mainhand, offhand]`), `ArmorDropChances`
/// (`[feet, legs, chest, head]`) and `body_armor_drop_chance` as
/// `(slot index, chance)` pairs.
pub(crate) fn legacy_drop_chances_from(tag: &mc_nbt::Compound) -> Vec<(usize, f32)> {
    let mut out = Vec::new();
    for (key, slots) in [("HandDropChances", &LEGACY_HAND_SLOTS[..]), ("ArmorDropChances", &LEGACY_ARMOR_SLOTS[..])] {
        let Some(list) = tag.get_list(key) else { continue };
        for (entry, &slot) in list.iter().zip(slots) {
            if let Some(v) = entry.as_f64() {
                out.push((slot, v as f32));
            }
        }
    }
    if let Some(v) = num(tag, "body_armor_drop_chance") {
        out.push((SLOT_BODY, v as f32));
    }
    out
}

/// Attribute lookup tolerant of the pre-1.21.2 `generic.` / `player.` /
/// `zombie.` / `horse.` prefixed ids (`minecraft:generic.max_health`).
fn attr_by_save_name(id: &str) -> Option<&'static attr::AttributeDef> {
    if let Some(def) = attr::by_name(id) {
        return Some(def);
    }
    let path = id.strip_prefix("minecraft:").unwrap_or(id);
    let (_, bare) = path.rsplit_once('.')?;
    attr::by_name(bare)
}

/// Pre-1.20.5 `Attributes`: `[{Name, Base, Modifiers: [{Name, Amount,
/// Operation: 0|1|2, UUID}]}]`.
fn load_legacy_attributes(attributes: &mut AttributeMap, list: &mc_nbt::List) {
    for entry in list.iter() {
        let Some(c) = entry.as_compound() else { continue };
        let Some(name) = c.get_str("Name").or_else(|| c.get_str("id")) else { continue };
        let Some(def) = attr_by_save_name(name) else { continue };
        let inst = attributes.ensure(def);
        if let Some(base) = num(c, "Base") {
            inst.set_base_value(base);
        }
        let Some(mods) = c.get_list("Modifiers") else { continue };
        for m in mods.iter() {
            let Some(mc) = m.as_compound() else { continue };
            let Some(amount) = num(mc, "Amount") else { continue };
            let operation = match num(mc, "Operation").map(|op| op as i32) {
                Some(0) => attr::ModifierOp::AddValue,
                Some(1) => attr::ModifierOp::AddMultipliedBase,
                Some(2) => attr::ModifierOp::AddMultipliedTotal,
                _ => continue,
            };
            // The old modifier identity was its UUID; keep it as the id so two
            // modifiers on one attribute stay distinct.
            let id = mc
                .get_int_array("UUID")
                .and_then(uuid_from_int_array)
                .map(|u| format!("minecraft:{u}"))
                .or_else(|| mc.get_str("Name").map(|n| n.to_ascii_lowercase()))
                .unwrap_or_else(|| format!("minecraft:legacy_{}", def.name.trim_start_matches("minecraft:")));
            if crate::save::is_engine_transient_modifier(&id) {
                continue;
            }
            inst.add_permanent_modifier(attr::AttributeModifier { id, amount, operation });
        }
    }
}

/// Pre-1.20.5 `ActiveEffects` entry: the 1.20.2\u20131.20.4 lowercase shape
/// (`{id, amplifier, duration, ambient, show_particles, show_icon}`) or the
/// older numeric one (`{Id, Amplifier, Duration, Ambient, ShowParticles,
/// ShowIcon}`, `Id` = registry id + 1).
fn legacy_effect_from_nbt(tag: &mc_nbt::Tag) -> Option<MobEffectInstance> {
    let c = tag.as_compound()?;
    let effect = match c.get_str("id") {
        Some(id) => {
            let full = if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") };
            mc_rules::effects::MobEffect::from_name(&full)?.id
        }
        None => {
            let raw = num(c, "Id")? as i64;
            let id = u16::try_from(raw - 1).ok()?;
            mc_rules::effects::MobEffect::from_id(id)?.id
        }
    };
    let pick = |a: &str, b: &str| num(c, a).or_else(|| num(c, b));
    let flag = |a: &str, b: &str| bool_of(c, a).or_else(|| bool_of(c, b));
    Some(MobEffectInstance {
        effect,
        duration: pick("duration", "Duration").unwrap_or(0.0) as i32,
        amplifier: pick("amplifier", "Amplifier").unwrap_or(0.0) as i32,
        ambient: flag("ambient", "Ambient").unwrap_or(false),
        visible: flag("show_particles", "ShowParticles").unwrap_or(true),
        show_icon: flag("show_icon", "ShowIcon").unwrap_or(true),
        hidden: Vec::new(),
    })
}

/// `VariantUtils.writeVariant` — an `Identifier` string, omitted when the
/// holder has no key (`holder.unwrapKey().ifPresent`).
fn write_variant(tag: &mut mc_nbt::Compound, key: &str, variant: &Option<String>) {
    if let Some(name) = variant {
        tag.put_str(key, name.clone());
    }
}

/// `Identifier.CODEC` — namespaced registry ids.
fn qualify_variant(name: &str, _registry: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

/// `AbstractCubeMob.setSize(size, false)`'s attribute half
/// (`AbstractCubeMob`) — the loaded size drives max health /
/// movement speed (+ the subclass `setSize` writes). Shared by `Slime`
/// (`Slime`), `MagmaCube` (`MagmaCube`) and
/// `SulfurCube` (`SulfurCube.setcubeMobHealth`, `SulfurCube`).
fn apply_slime_size(mob: &mut MobData, size: i32, raw: i32) {
    let size_f = size as f32;
    // `SulfurCube.setcubeMobHealth` = `4 * actualSize` vs the family default
    // `actualSize * actualSize` (`AbstractCubeMob`).
    let max_health = if matches!(mob.variant, MobVariant::SulfurCube { .. }) {
        (4 * size) as f64
    } else {
        (size * size) as f64
    };
    mob.living
        .attributes
        .ensure(&attr::MAX_HEALTH)
        .set_base_value(max_health);
    mob.living
        .attributes
        .ensure(&attr::MOVEMENT_SPEED)
        .set_base_value((0.2 + 0.1 * size_f) as f64);
    // `Slime.setSize` (`Slime`) — the sulfur cube sets no attack
    // damage (`SulfurCube.setSize` only adds the baby flip).
    if !matches!(mob.variant, MobVariant::SulfurCube { .. }) {
        mob.living
            .attributes
            .ensure(&attr::ATTACK_DAMAGE)
            .set_base_value(size as f64);
    }
    mob.living.health = max_health as f32;
    // `MagmaCube.setSize` (`MagmaCube`) reads its own unclamped `size` for ARMOR: `raw * 3`.
    if matches!(mob.variant, MobVariant::MagmaCube { .. }) {
        mob.living
            .attributes
            .ensure(&attr::ARMOR)
            .set_base_value(f64::from(raw.wrapping_mul(3)));
    }
}

/// `MobEffectInstance.CODEC` decode (`{id, duration, amplifier, ambient,
/// visible, show_icon, hidden_effect}`).
pub(crate) fn effect_from_nbt(tag: &mc_nbt::Tag) -> Option<MobEffectInstance> {
    let c = tag.as_compound()?;
    let id = c.get_str("id")?;
    let full = if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") };
    let effect = mc_rules::effects::MobEffect::from_name(&full)?.id;
    let mut inst = MobEffectInstance {
        effect,
        duration: num(c, "duration").unwrap_or(0.0) as i32,
        amplifier: num(c, "amplifier").unwrap_or(0.0) as i32,
        ambient: bool_of(c, "ambient").unwrap_or(false),
        visible: bool_of(c, "visible").unwrap_or(true),
        show_icon: bool_of(c, "show_icon").unwrap_or(true),
        hidden: Vec::new(),
    };
    // `hidden_effect` is a nested chain; our model keeps it as a Vec.
    if let Some(hidden) = c.get_compound("hidden_effect") {
        let mut chain = Vec::new();
        let mut cur = hidden.clone();
        loop {
            if let Some(next) = effect_from_nbt(&mc_nbt::Tag::Compound(cur.clone())) {
                chain.push(Box::new(next));
            }
            match cur.get_compound("hidden_effect") {
                Some(h) => cur = h.clone(),
                None => break,
            }
        }
        inst.hidden = chain;
    }
    Some(inst)
}

/// `MobEffectInstance.CODEC` encode.
pub(crate) fn effect_to_nbt(inst: &MobEffectInstance) -> mc_nbt::Tag {
    use mc_nbt::{Compound, Tag};
    fn write(inst: &MobEffectInstance) -> Compound {
        let mut c = Compound::new();
        if let Some(def) = mc_rules::effects::MobEffect::from_id(inst.effect) {
            c.put_str("id", def.name);
        } else {
            c.put_str("id", format!("minecraft:unknown_{}", inst.effect));
        }
        c.put_int("duration", inst.duration);
        c.put_int("amplifier", inst.amplifier);
        c.put_bool("ambient", inst.ambient);
        c.put_bool("visible", inst.visible);
        c.put_bool("show_icon", inst.show_icon);
        if let Some(hidden) = inst.hidden.first() {
            c.insert("hidden_effect", Tag::Compound(write(hidden)));
        }
        c
    }
    Tag::Compound(write(inst))
}

/// Numeric read (`getIntOr`-style tolerance for shorter tags).
fn num(c: &mc_nbt::Compound, key: &str) -> Option<f64> {
    c.get(key).and_then(|t| t.as_f64())
}

/// `UUIDUtil`/`EntityReference` NBT form: the UUID's 16 bytes as four big-endian ints.
fn uuid_from_int_array(a: &[i32]) -> Option<uuid::Uuid> {
    if a.len() != 4 {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, v) in a.iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    Some(uuid::Uuid::from_bytes(b))
}

fn uuid_to_int_array(u: uuid::Uuid) -> Vec<i32> {
    let b = u.as_bytes();
    (0..4)
        .map(|i| i32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]))
        .collect()
}

fn bool_of(c: &mc_nbt::Compound, key: &str) -> Option<bool> {
    match c.get(key)? {
        mc_nbt::Tag::Byte(b) => Some(*b != 0),
        mc_nbt::Tag::Int(i) => Some(*i != 0),
        _ => None,
    }
}


#[cfg(test)]
mod nether_tests {
    use super::*;
    use mc_protocol::metadata::EntityDataValue as V;

    fn meta(mob: &MobData) -> Vec<EntityDataItem> {
        let mut out = MetaOut::collecting();
        mob.metadata(&mut out);
        out.into_items()
    }

    fn at(items: &[EntityDataItem], index: u8) -> Option<&V> {
        items.iter().find(|i| i.index == index).map(|i| &i.value)
    }

    /// The `AttrIdx` cache must be value-identical to the string-keyed
    /// `AttributeMap::value_now` scan it replaces (the per-mob per-tick
    /// cost removed for `sync_mob_body`), for mobs that define every
    /// cached attribute and for mobs that do not.
    #[test]
    fn attr_idx_cache_matches_the_name_scan() {
        let cases = [
            "minecraft:zombie",
            "minecraft:cow",
            "minecraft:ghast",
            "minecraft:squid",
            "minecraft:bat",
            "minecraft:villager",
        ];
        for name in cases {
            let mut mob = MobData::new(name).unwrap_or_else(|| panic!("{name}"));
            let idx = mob.attr_idx;
            // Mutating a base value must flow through the cached read too.
            mob.living
                .attributes
                .ensure(&attr::MOVEMENT_SPEED)
                .set_base_value(0.123);
            assert_eq!(
                idx.movement_speed(&mob.living.attributes),
                mob.living.attributes.value_now("movement_speed"),
                "{name} movement_speed"
            );
            assert_eq!(
                idx.follow_range(&mob.living.attributes),
                mob.living.attributes.value_now("follow_range"),
                "{name} follow_range"
            );
            assert_eq!(
                idx.flying_speed(&mob.living.attributes),
                mob.living.attributes.value_now("flying_speed"),
                "{name} flying_speed"
            );
            assert_eq!(
                idx.step_height(&mob.living.attributes),
                mob.living.attributes.value_now("step_height"),
                "{name} step_height"
            );
        }
    }

    fn round_trip(mob: &MobData) -> MobData {
        let mut tag = mc_nbt::Compound::new();
        mob_to_nbt(mob, &mut tag);
        mob_from_nbt(mob.type_name(), &tag).expect("type decodes")
    }

    /// `AbstractPiglin` defines its immune flag before `Piglin`'s own ids,
    /// so a baby piglin's flag is at 17, not 16 (a client reading 16 as the
    /// baby flag would render immune piglins as babies).
    #[test]
    fn piglin_synched_ids_follow_the_class_tree() {
        let mut mob = MobData::new("minecraft:piglin").unwrap();
        if let MobVariant::Piglin { baby, immune_to_zombification, .. } = &mut mob.variant {
            *baby = true;
            *immune_to_zombification = false;
        }
        let m = meta(&mob);
        assert!(matches!(at(&m, 16), Some(V::Boolean(false))), "16 = DATA_IMMUNE_TO_ZOMBIFICATION");
        assert!(matches!(at(&m, 17), Some(V::Boolean(true))), "17 = DATA_BABY_ID");
        assert_eq!(mob.dims(), (0.49, 0.98), "Piglin.BABY_DIMENSIONS");
        assert!(!mob.is_ageable(), "AbstractPiglin is a Monster");
    }

    /// Animals (Hoglin/Strider/HappyGhast) carry AgeableMob's baby + locked
    /// flags at 16-17; their own ids start at 18.
    #[test]
    fn animal_nether_mobs_start_their_ids_after_ageable_mob() {
        let mut hoglin = MobData::new("minecraft:hoglin").unwrap();
        if let MobVariant::Hoglin { immune_to_zombification, .. } = &mut hoglin.variant {
            *immune_to_zombification = true;
        }
        hoglin.age = -24000;
        let m = meta(&hoglin);
        assert!(matches!(at(&m, 16), Some(V::Boolean(true))), "16 = AgeableMob baby");
        assert!(matches!(at(&m, 18), Some(V::Boolean(true))), "18 = hoglin immune flag");
        let (w, h) = hoglin.dims();
        assert_eq!((w, h), (0.75, 0.85), "Hoglin.BABY_DIMENSIONS");

        let mut strider = MobData::new("minecraft:strider").unwrap();
        // `ItemBasedSteering`'s accessor holds the boost TOTAL
        // (`boostTimeTotal()` reads the synched value, `boost()` writes
        // `random.nextInt(841) + 140`); the elapsed counter is local
        // (`ItemBasedSteering`).
        if let MobVariant::Strider { boost_total, suffocating, .. } = &mut strider.variant {
            *boost_total = 7;
            *suffocating = true;
        }
        let m = meta(&strider);
        assert!(matches!(at(&m, 18), Some(V::Int(7))));
        assert!(matches!(at(&m, 19), Some(V::Boolean(true))));
    }

    /// 26.2 gave every baby an explicit `BABY_DIMENSIONS` +
    /// `getDefaultDimensions` override (`Zombie`, `Piglin`,
    /// `Hoglin`, `Zoglin`, `Strider`,
    /// `Chicken`, `Squid`, `Goat`,
    /// `Villager`); `dims()` must return those boxes exactly and
    /// keep the ones the age scale reproduces unchanged.
    #[test]
    fn baby_dims_match_the_vanilla_baby_dimensions() {
        fn make_baby(mob: &mut MobData) {
            match &mut mob.variant {
                MobVariant::Zombie { baby, .. }
                | MobVariant::Husk { baby }
                | MobVariant::Drowned { baby }
                | MobVariant::ZombieVillager { baby, .. }
                | MobVariant::ZombifiedPiglin { baby, .. }
                | MobVariant::Piglin { baby, .. }
                | MobVariant::Zoglin { baby, .. } => *baby = true,
                _ => mob.age = -24000,
            }
        }
        // The zombie-family/piglin box (0.99F before 26.2).
        for name in [
            "minecraft:zombie",
            "minecraft:husk",
            "minecraft:drowned",
            "minecraft:zombie_villager",
            "minecraft:zombified_piglin",
            "minecraft:piglin",
        ] {
            let mut mob = MobData::new(name).unwrap_or_else(|| panic!("{name}"));
            make_baby(&mut mob);
            assert_eq!(mob.dims(), (0.49, 0.98), "{name} BABY_DIMENSIONS");
        }
        // Explicit 26.2 baby boxes that differ from the age scale.
        for (name, want) in [
            ("minecraft:hoglin", (0.75, 0.85)),
            ("minecraft:zoglin", (0.75, 0.85)),
            ("minecraft:strider", (0.45, 0.85)),
            ("minecraft:goat", (0.45, 0.65)),
            ("minecraft:villager", (0.49, 0.98)),
            ("minecraft:squid", (0.5, 0.5)),
            ("minecraft:glow_squid", (0.5, 0.5)),
            ("minecraft:chicken", (0.3, 0.4)),
            ("minecraft:rabbit", (0.24, 0.4)),
        ] {
            let mut mob = MobData::new(name).unwrap_or_else(|| panic!("{name}"));
            make_baby(&mut mob);
            assert_eq!(mob.dims(), want, "{name} BABY_DIMENSIONS");
        }
        // Boxes the age scale reproduces unchanged (Cow/
        // MushroomCow's explicit 0.45 x 0.7 = the 0.5 scale it
        // replaces; Axolotl's 0.375 x 0.21 likewise).
        for (name, want) in [
            ("minecraft:pig", (0.45, 0.45)),
            ("minecraft:sheep", (0.45, 0.65)),
            ("minecraft:cow", (0.45, 0.7)),
            ("minecraft:mooshroom", (0.45, 0.7)),
            ("minecraft:axolotl", (0.375, 0.21)),
        ] {
            let mut mob = MobData::new(name).unwrap_or_else(|| panic!("{name}"));
            make_baby(&mut mob);
            assert_eq!(mob.dims(), want, "{name} BABY_DIMENSIONS");
        }
    }

    #[test]
    fn nether_save_keys_round_trip() {
        let mut piglin = MobData::new("minecraft:piglin").unwrap();
        if let MobVariant::Piglin { baby, immune_to_zombification, time_in_overworld, cannot_hunt, .. } =
            &mut piglin.variant
        {
            *baby = true;
            *immune_to_zombification = true;
            *time_in_overworld = 123;
            *cannot_hunt = true;
        }
        assert!(matches!(
            round_trip(&piglin).variant,
            MobVariant::Piglin { baby: true, immune_to_zombification: true, time_in_overworld: 123, cannot_hunt: true, .. }
        ));

        let mut hoglin = MobData::new("minecraft:hoglin").unwrap();
        if let MobVariant::Hoglin { time_in_overworld, cannot_be_hunted, .. } = &mut hoglin.variant {
            *time_in_overworld = 50;
            *cannot_be_hunted = true;
        }
        assert!(matches!(
            round_trip(&hoglin).variant,
            MobVariant::Hoglin { time_in_overworld: 50, cannot_be_hunted: true, .. }
        ));

        let mut ghast = MobData::new("minecraft:ghast").unwrap();
        if let MobVariant::Ghast { explosion_power, .. } = &mut ghast.variant {
            *explosion_power = 4;
        }
        assert!(matches!(round_trip(&ghast).variant, MobVariant::Ghast { explosion_power: 4, .. }));
        // `getByteOr("ExplosionPower", 1)`: a missing key defaults to 1.
        let bare = mob_from_nbt("minecraft:ghast", &mc_nbt::Compound::new()).unwrap();
        assert!(matches!(bare.variant, MobVariant::Ghast { explosion_power: 1, .. }));

        let mut zoglin = MobData::new("minecraft:zoglin").unwrap();
        zoglin.variant = MobVariant::Zoglin { baby: true };
        assert!(matches!(round_trip(&zoglin).variant, MobVariant::Zoglin { baby: true }));

        let mut happy = MobData::new("minecraft:happy_ghast").unwrap();
        if let MobVariant::HappyGhast { still_timeout, .. } = &mut happy.variant {
            *still_timeout = 9;
        }
        assert!(matches!(round_trip(&happy).variant, MobVariant::HappyGhast { still_timeout: 9, .. }));
    }

    #[test]
    fn skeleton_freezing_tracker_save_keys_round_trip() {
        // `Skeleton.freezingTracker` (`ConversionTracker`, 26.3):
        // `FreezingTime` and `StrayConversionTime`.
        let mut skel = MobData::new("minecraft:skeleton").unwrap();
        skel.affliction_time = 90;
        skel.converting = true;
        skel.conversion_time = 42;
        let back = round_trip(&skel);
        assert_eq!((back.affliction_time, back.converting, back.conversion_time), (90, true, 42));
        // `DATA_STRAY_CONVERSION_ID` (16) follows `converting` (`ConversionTracker.setConverting`).
        assert!(meta(&back).contains(&EntityDataItem::new(16, V::Boolean(true))));

        let idle = MobData::new("minecraft:skeleton").unwrap();
        let back = round_trip(&idle);
        assert!(!back.converting);
        assert_eq!(back.conversion_time, -1);
        assert!(meta(&back).contains(&EntityDataItem::new(16, V::Boolean(false))));

        // `Stray` extends `AbstractSkeleton`, not `Skeleton`: no tracker, no save keys.
        let mut stray = MobData::new("minecraft:stray").unwrap();
        stray.affliction_time = 90;
        assert_eq!(round_trip(&stray).affliction_time, 0);
    }
}

/// Mechanical metadata-layout audit against the vanilla
/// 26.1.2 ground truth.
///
/// The fixture (`fixtures/entity_metadata.json`) is the
/// (index, wire-serializer-id) layout of every ported
/// entity type, derived mechanically from the reference
/// sources by `tools/meta_ground_truth.py` (see the
/// generator's header for the `ClassTreeIdRegistry`
/// semantics it simulates). Each entry is the accessor's
/// allocated index and its registered `EntityDataSerializers`
/// wire id in declaration order along the superclass chain
/// (`SynchedEntityData`,
/// `ClassTreeIdRegistry`).
///
/// The test builds every summonable `MobData` via
/// `MobData::new` and asserts the emitted `metadata()`
/// list matches the fixture pair-for-pair, so any
/// out-of-order or mis-typed arm (the S1 wolf/cat
/// "variant-first" class of bug) fails loudly instead
/// of reaching a real client.
#[cfg(test)]
mod metadata_layout_tests {
    use super::*;
    use mc_protocol::metadata::EntityDataValue as V;

    /// Wire serializer id of an emitted value
    /// (`EntityDataValue::serializer_id`).
    fn ser_id(v: &V) -> u8 {
        v.serializer_id()
    }

    /// Emit the full metadata list for a freshly summoned
    /// `MobData` of `type_name`.
    fn emitted(type_name: &str) -> Vec<(u8, u8)> {
        let mob = MobData::new(type_name).expect("summonable type");
        let mut out = MetaOut::collecting();
        mob.metadata(&mut out);
        out.into_items().into_iter()
            .map(|it| (it.index, ser_id(&it.value)))
            .collect()
    }

    /// Every ported mob type's `(index, serializer)`
    /// layout matches the vanilla 26.1.2 ground truth.
    ///
    /// `MobData::metadata` owns the `LivingEntity`
    /// block onward (ids 8+); the `Entity` base ids
    /// 0-7 are pushed by `NonPlayerEntity::full_meta`
    /// via `base_meta` (the shared block, audited with
    /// the non-mob encoders), so only the entries this
    /// function emits are compared.
    #[test]
    fn every_ported_mob_matches_the_vanilla_layout() {
        let fixture_path = mc_data::resolve_asset_path(
            "player/entity_metadata.json",
            Some("crates/beichen-player/assets/entity_metadata.json"),
        )
        .expect("resolve entity_metadata.json");
        let fixture_text = std::fs::read_to_string(&fixture_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", fixture_path.display()));
        let fixture: std::collections::BTreeMap<String, Vec<[u8; 2]>> =
            serde_json::from_str(&fixture_text).expect("fixture decodes");
        assert!(
            fixture.len() > 80,
            "fixture must cover every ported mob type ({} entries)",
            fixture.len()
        );
        let mut checked = 0;
        let mut failures: Vec<String> = Vec::new();
        for (name, expected) in &fixture {
            // The fixture covers non-mob entities too
            // (arrow, item_frame, ...); those are audited
            // by `NonPlayerEntity::full_meta`, not
            // `MobData`. Only types `MobData::new` can
            // build belong here.
            if MobData::new(&format!("minecraft:{name}")).is_none() {
                continue;
            }
            let got = emitted(&format!("minecraft:{name}"));
            let want: Vec<(u8, u8)> = expected
                .iter()
                .filter(|p| p[0] >= 8)
                .map(|p| (p[0], p[1]))
                .collect();
            if got != want {
                failures.push(format!(
                    "  minecraft:{name}\n    vanilla: {:?}\n    ours:    {:?}",
                    want, got
                ));
            }
            checked += 1;
        }
        assert!(
            failures.is_empty(),
            "metadata layout mismatches ({} of {} types):\n{}",
            failures.len(),
            checked,
            failures.join("\n")
        );
        assert!(
            checked > 80,
            "expected to audit 80+ mob types, checked {checked}"
        );
    }
}

#[cfg(test)]
mod dead_dying_tests {
    /// `LivingEntity.isDeadOrDying` (`LivingEntity`): true at
    /// health <= 0 or once `die()` set `dead`.
    #[test]
    fn dead_or_dying_covers_dead_flag() {
        let mut m = super::MobData::new("minecraft:zombie").unwrap();
        m.living.health = 20.0;
        assert!(!m.living.is_dead_or_dying());
        m.living.health = 0.0;
        assert!(m.living.is_dead_or_dying());
        m.living.health = 5.0;
        m.living.dead = true;
        assert!(m.living.is_dead_or_dying());
    }
}

#[cfg(test)]
mod camel_box_tests {
    use super::*;

    /// `Camel.getDefaultDimensions` (`Camel`) and the eye heights
    /// of `Camel`, for each age and pose.
    #[test]
    fn camel_boxes_follow_age_and_pose() {
        let mut camel = MobData::new("minecraft:camel").expect("camel is registered");
        assert_eq!(camel.dims(), (1.7, 2.375));
        assert_eq!(camel.eye_height(), 2.375 * 0.85);

        let set_sitting = |mob: &mut MobData, sitting: bool| {
            if let MobVariant::Camel { last_pose_change_tick, .. } = &mut mob.variant {
                *last_pose_change_tick = if sitting { -1 } else { 0 };
            }
        };
        set_sitting(&mut camel, true);
        assert_eq!(camel.dims(), (1.7, 2.375 - 1.43));
        assert_eq!(camel.eye_height(), 0.845);

        camel.age = -24_000;
        assert_eq!(camel.dims(), (0.95, 0.425));
        assert_eq!(camel.eye_height(), 0.41);
        set_sitting(&mut camel, false);
        assert_eq!(camel.dims(), (0.95, 1.4));
        assert_eq!(camel.eye_height(), 1.38);
    }
}

#[cfg(test)]
mod villager_inventory_nbt_tests {
    use super::*;

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack { item: mc_data::item::Item::from_name(name).expect("item"), count, patch: Default::default() }
    }

    /// `Inventory` keeps only the non-empty stacks in slot order and replays them
    /// through `addItem` on load (`InventoryCarrier`).
    #[test]
    fn the_inventory_list_round_trips_its_non_empty_stacks() {
        let mut inventory = VillagerInventory::default();
        inventory.add_item(&stack("minecraft:bread", 5));
        inventory.add_item(&stack("minecraft:wheat_seeds", 2));
        let mut tag = mc_nbt::Compound::new();
        tag.put_list("Inventory", write_villager_inventory(&inventory));
        let saved = tag.get_list("Inventory").expect("Inventory list");
        assert_eq!(saved.iter().count(), 2, "only the two non-empty stacks are saved");
        let back = read_villager_inventory(&tag);
        assert_eq!(back.count_item(mc_data::item::Item::from_name("minecraft:bread").expect("bread")), 5);
        assert_eq!(back.count_item(mc_data::item::Item::from_name("minecraft:wheat_seeds").expect("seeds")), 2);
    }
}
/// `BreezeAi` pose the jump behaviours drive (`Pose.STANDING`/`INHALING`/
/// `LONG_JUMPING`/`SLIDING`, `Breeze`), and the memories `LongJump`
/// reads (`BREEZE_JUMP_*`, `BREEZE_SHOOT`, `BREEZE_LEAVING_WATER`). Countdowns
/// are whole ticks, `0` = memory absent (`setMemoryWithExpiry`). Plain AI state, unsaved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BreezeJump {
    /// The breeze's pose as the jump machine sees it.
    pub pose: BreezePose,
    /// `BREEZE_JUMP_COOLDOWN` ticks left (`LongJump`).
    pub cooldown: i32,
    /// `BREEZE_JUMP_INHALING` ticks left (`LongJump`).
    pub inhaling: i32,
    /// `BREEZE_JUMP_TARGET` (`LongJump`).
    pub target: Option<mc_data::math::BlockPos>,
    /// `BREEZE_LEAVING_WATER` (`LongJump`).
    pub leaving_water: bool,
    /// `BREEZE_SHOOT` ticks left (`LongJump`, 100 ticks).
    pub shoot: i32,
}

/// `Pose` values the breeze jump machine uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BreezePose {
    #[default]
    Standing,
    Inhaling,
    LongJumping,
    Sliding,
}

/// `LivingEntity.addAdditionalSaveData`/`readAdditionalSaveData` (`LivingEntity`): the attacker
/// reference is written as an int-array UUID with `ticks_since_last_hurt_by_mob`, and loads back with its age.
#[cfg(test)]
mod hurt_by_mob_nbt_tests {
    use super::*;

    #[test]
    fn last_hurt_by_mob_saves_its_uuid_and_age_and_loads_them_back() {
        let attacker = Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let mut zombie = MobData::new("minecraft:zombie").unwrap();
        zombie.living.last_hurt_by_mob_uuid = Some(attacker);
        zombie.living.last_hurt_by_mob_ticks = 7;
        let mut tag = mc_nbt::Compound::new();
        mob_to_nbt(&zombie, &mut tag);
        assert_eq!(
            crate::entity::nbt::read_uuid(tag.get("last_hurt_by_mob")),
            Some(attacker),
            "the attacker is saved under last_hurt_by_mob"
        );
        assert_eq!(tag.get_int("ticks_since_last_hurt_by_mob"), Some(7), "the age is saved");
        let back = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        assert_eq!(back.living.last_hurt_by_mob_uuid, Some(attacker));
        assert_eq!(back.living.last_hurt_by_mob_ticks, 7);
    }

    #[test]
    fn no_attacker_writes_no_last_hurt_by_mob_keys() {
        let zombie = MobData::new("minecraft:zombie").unwrap();
        let mut tag = mc_nbt::Compound::new();
        mob_to_nbt(&zombie, &mut tag);
        assert!(tag.get("last_hurt_by_mob").is_none(), "no lastHurtByMob, no key");
        assert!(tag.get("ticks_since_last_hurt_by_mob").is_none(), "no lastHurtByMob, no age");
    }
}

#[cfg(test)]
mod mob_attribute_save_tests {
    use super::*;
    use mc_rules::attributes::{self as attr, AttributeModifier, ModifierOp};

    /// `LivingEntity.addAdditionalSaveData` writes `AttributeInstance.Packed`, which holds only the permanent modifiers:
    /// the effect layer's Speed/Weakness modifiers are rebuilt from the effect, so a save must not carry them.
    #[test]
    fn a_mob_saved_under_speed_and_weakness_loads_without_effect_modifiers() {
        let mut zombie = MobData::new("minecraft:zombie").unwrap();
        zombie.living.attributes.ensure(&attr::MOVEMENT_SPEED).add_transient_modifier(AttributeModifier {
            id: "minecraft:effect.speed".into(),
            amount: 0.2,
            operation: ModifierOp::AddMultipliedTotal,
        });
        zombie.living.attributes.ensure(&attr::ATTACK_DAMAGE).add_transient_modifier(AttributeModifier {
            id: "minecraft:effect.weakness".into(),
            amount: -4.0,
            operation: ModifierOp::AddValue,
        });
        zombie.living.attributes.ensure(&attr::ATTACK_DAMAGE).add_permanent_modifier(AttributeModifier {
            id: "minecraft:command.boost".into(),
            amount: 1.0,
            operation: ModifierOp::AddValue,
        });
        let mut tag = mc_nbt::Compound::new();
        mob_to_nbt(&zombie, &mut tag);
        let mut back = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        for inst in back.living.attributes.instances() {
            assert!(inst.modifiers().all(|m| !m.id.starts_with("minecraft:effect.")), "{}", inst.def.name);
        }
        assert!(!back.living.attributes.ensure(&attr::MOVEMENT_SPEED).has_modifier("minecraft:effect.speed"));
        assert!(back.living.attributes.ensure(&attr::ATTACK_DAMAGE).has_modifier("minecraft:command.boost"));
    }

    /// A save written before the transient split carries the engine's Weakness modifier as permanent. The loader
    /// drops it (its source re-applies the transient copy) and keeps the genuine permanent modifier.
    #[test]
    fn a_stale_transient_modifier_in_an_old_mob_save_is_dropped_on_load() {
        let mut stale = mc_nbt::Compound::new();
        stale.put_str("id", "minecraft:effect.weakness");
        stale.put_double("amount", -4.0);
        stale.put_str("operation", "add_value");
        let mut genuine = mc_nbt::Compound::new();
        genuine.put_str("id", "minecraft:command.boost");
        genuine.put_double("amount", 1.0);
        genuine.put_str("operation", "add_value");
        let mut attribute = mc_nbt::Compound::new();
        attribute.put_str("id", "minecraft:attack_damage");
        attribute.put_double("base", 3.0);
        attribute.put_list(
            "modifiers",
            mc_nbt::List::from_vec(vec![mc_nbt::Tag::Compound(stale), mc_nbt::Tag::Compound(genuine)]),
        );
        let mut tag = mc_nbt::Compound::new();
        tag.put_list("attributes", mc_nbt::List::from_vec(vec![mc_nbt::Tag::Compound(attribute)]));
        let mut back = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        let attack = back.living.attributes.ensure(&attr::ATTACK_DAMAGE);
        assert!(!attack.has_modifier("minecraft:effect.weakness"));
        assert!(attack.has_modifier("minecraft:command.boost"));
        assert_eq!(attack.modifiers().count(), 1);
    }

    #[test]
    fn lazy_equipment_stays_unallocated_and_matches_array_semantics() {
        assert_eq!(std::mem::size_of::<LazyEquipment>(), std::mem::size_of::<Option<Box<[ItemStack; 8]>>>());
        let mut a = LazyEquipment::empty();
        let mut b = LazyEquipment::empty();
        assert!(a.is_unallocated());
        assert!(a.eq_pair(&b));
        assert!(a[SLOT_MAINHAND].is_empty());
        assert!(a.is_unallocated(), "reading must not allocate");
        a.set_slot(SLOT_MAINHAND, empty_stack());
        assert!(a.is_unallocated(), "writing empty stack must not allocate");
        let sword = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:iron_sword").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        a[SLOT_MAINHAND] = sword.clone();
        assert!(!a.is_unallocated());
        assert!(!a.eq_pair(&b));
        b.set_slot(SLOT_MAINHAND, sword);
        assert!(a.eq_pair(&b));
    }
}

#[cfg(test)]
mod legacy_mob_nbt_tests {
    use super::*;
    use mc_nbt::{Compound, List, Tag};

    fn old_item(id: &str, count: i8) -> Tag {
        let mut c = Compound::new();
        c.put_str("id", id);
        c.insert("Count", Tag::Byte(count));
        Tag::Compound(c)
    }

    fn new_item(id: &str) -> Tag {
        let mut c = Compound::new();
        c.put_str("id", id);
        c.put_int("count", 1);
        Tag::Compound(c)
    }

    fn empty() -> Tag {
        Tag::Compound(Compound::new())
    }

    fn floats(v: &[f32]) -> Tag {
        Tag::List(List(v.iter().map(|f| Tag::Float(*f)).collect()))
    }

    /// A bastion piglin template written before `equipment` (`HandItems: [{id: golden_sword}, {}]`) loads armed.
    #[test]
    fn a_legacy_piglin_template_loads_its_hand_items() {
        let mut tag = Compound::new();
        tag.insert("HandItems", Tag::List(List(vec![new_item("minecraft:golden_sword"), empty()])));
        tag.insert("ArmorItems", Tag::List(List(vec![empty(), empty(), empty(), empty()])));
        let piglin = mob_from_nbt("minecraft:piglin", &tag).expect("piglin decodes");
        assert_eq!(piglin.living.equipment[0].item.name(), "minecraft:golden_sword");
        for slot in 1..8 {
            assert!(piglin.living.equipment[slot].is_empty(), "slot {slot}");
        }
    }

    /// `{id, Count, tag}` stacks: `ArmorItems` is `[feet, legs, chest, head]`, and `tag.Damage` / `tag.Enchantments`
    /// survive as components.
    #[test]
    fn legacy_armor_items_fill_feet_to_head_with_old_shaped_stacks() {
        let mut helmet = Compound::new();
        helmet.put_str("id", "minecraft:iron_helmet");
        helmet.insert("Count", Tag::Byte(1));
        let mut inner = Compound::new();
        inner.put_int("Damage", 7);
        let mut ench = Compound::new();
        ench.put_str("id", "minecraft:protection");
        ench.insert("lvl", Tag::Short(2));
        inner.insert("Enchantments", Tag::List(List(vec![Tag::Compound(ench)])));
        helmet.insert("tag", Tag::Compound(inner));
        let mut tag = Compound::new();
        tag.insert(
            "ArmorItems",
            Tag::List(List(vec![
                old_item("minecraft:iron_boots", 1),
                old_item("minecraft:iron_leggings", 1),
                old_item("minecraft:iron_chestplate", 0),
                Tag::Compound(helmet),
            ])),
        );
        let zombie = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        let eq = &zombie.living.equipment;
        assert_eq!(eq[2].item.name(), "minecraft:iron_boots");
        assert_eq!(eq[3].item.name(), "minecraft:iron_leggings");
        assert!(eq[4].is_empty(), "Count 0 is an empty slot");
        assert_eq!(eq[5].item.name(), "minecraft:iron_helmet");
        let saved = beichen_world::items_nbt::stack_to_nbt(&eq[5]);
        let comps = saved.get_compound("components").expect("helmet components");
        assert_eq!(comps.get("minecraft:damage").and_then(|t| t.as_f64()), Some(7.0));
        let levels = comps.get_compound("minecraft:enchantments").expect("enchantments");
        assert_eq!(levels.get("minecraft:protection").and_then(|t| t.as_f64()), Some(2.0));
    }

    /// Saddle / body slots: `SaddleItem` → saddle (7); `ArmorItem`, `DecorItem` and `body_armor_item` → body (6);
    /// a pig's `Saddle: 1b` is a saddle stack.
    #[test]
    fn legacy_saddle_and_body_items_land_in_their_slots() {
        let mut horse = Compound::new();
        horse.insert("SaddleItem", old_item("minecraft:saddle", 1));
        horse.insert("ArmorItem", old_item("minecraft:iron_horse_armor", 1));
        let h = mob_from_nbt("minecraft:horse", &horse).expect("horse decodes");
        assert_eq!(h.living.equipment[SLOT_SADDLE].item.name(), "minecraft:saddle");
        assert_eq!(h.living.equipment[SLOT_BODY].item.name(), "minecraft:iron_horse_armor");

        let mut llama = Compound::new();
        llama.insert("DecorItem", old_item("minecraft:red_carpet", 1));
        let l = mob_from_nbt("minecraft:llama", &llama).expect("llama decodes");
        assert_eq!(l.living.equipment[SLOT_BODY].item.name(), "minecraft:red_carpet");

        let mut wolf = Compound::new();
        wolf.insert("body_armor_item", new_item("minecraft:wolf_armor"));
        let w = mob_from_nbt("minecraft:wolf", &wolf).expect("wolf decodes");
        assert_eq!(w.living.equipment[SLOT_BODY].item.name(), "minecraft:wolf_armor");

        let mut pig = Compound::new();
        pig.insert("Saddle", Tag::Byte(1));
        let p = mob_from_nbt("minecraft:pig", &pig).expect("pig decodes");
        assert_eq!(p.living.equipment[SLOT_SADDLE].item.name(), "minecraft:saddle");
    }

    /// The modern `equipment` compound wins: legacy lists are ignored when it is present.
    #[test]
    fn modern_equipment_overrides_legacy_hand_items() {
        let mut equipment = Compound::new();
        equipment.insert("mainhand", new_item("minecraft:crossbow"));
        let mut tag = Compound::new();
        tag.insert("equipment", Tag::Compound(equipment));
        tag.insert("HandItems", Tag::List(List(vec![new_item("minecraft:golden_sword"), new_item("minecraft:shield")])));
        let piglin = mob_from_nbt("minecraft:piglin", &tag).expect("piglin decodes");
        assert_eq!(piglin.living.equipment[0].item.name(), "minecraft:crossbow");
        assert!(piglin.living.equipment[1].is_empty());
    }

    /// `HandDropChances` / `ArmorDropChances` / `body_armor_drop_chance` map onto the slot-indexed chances.
    #[test]
    fn legacy_drop_chances_map_to_slots() {
        let mut tag = Compound::new();
        tag.insert("HandDropChances", floats(&[2.0, 0.5]));
        tag.insert("ArmorDropChances", floats(&[0.1, 0.2, 0.3, 0.4]));
        tag.put_float("body_armor_drop_chance", 0.9);
        let zombie = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        assert_eq!(zombie.living.drop_chances[..7], [2.0, 0.5, 0.1, 0.2, 0.3, 0.4, 0.9]);

        let mut chances = Compound::new();
        chances.put_float("mainhand", 0.25);
        let mut modern = tag.clone();
        modern.insert("drop_chances", Tag::Compound(chances));
        let z = mob_from_nbt("minecraft:zombie", &modern).expect("zombie decodes");
        assert_eq!(z.living.drop_chances[0], 0.25);
        assert_eq!(z.living.drop_chances[1], DROP_CHANCE_DEFAULT, "legacy lists ignored next to drop_chances");
    }

    /// `ActiveEffects`: the numeric (`Id` = registry id + 1) and the lowercase string shapes.
    #[test]
    fn legacy_active_effects_load() {
        let mut numeric = Compound::new();
        numeric.insert("Id", Tag::Byte(1));
        numeric.insert("Amplifier", Tag::Byte(2));
        numeric.put_int("Duration", 200);
        numeric.insert("ShowParticles", Tag::Byte(0));
        let mut named = Compound::new();
        named.put_str("id", "minecraft:fire_resistance");
        named.insert("amplifier", Tag::Byte(0));
        named.put_int("duration", 999);
        let mut tag = Compound::new();
        tag.insert("ActiveEffects", Tag::List(List(vec![Tag::Compound(numeric), Tag::Compound(named)])));
        let piglin = mob_from_nbt("minecraft:piglin", &tag).expect("piglin decodes");
        let speed = mc_rules::effects::MobEffect::from_name("minecraft:speed").unwrap().id;
        let fire = mc_rules::effects::MobEffect::from_name("minecraft:fire_resistance").unwrap().id;
        let s = piglin.living.effects.get(&speed).expect("speed loaded");
        assert_eq!((s.amplifier, s.duration, s.visible), (2, 200, false));
        let f = piglin.living.effects.get(&fire).expect("fire resistance loaded");
        assert_eq!((f.amplifier, f.duration), (0, 999));
    }

    /// `Attributes`: `generic.`-prefixed names, `Base`, and integer `Operation` modifiers.
    #[test]
    fn legacy_attributes_load_base_and_modifiers() {
        let mut modifier = Compound::new();
        modifier.put_str("Name", "Random spawn bonus");
        modifier.put_double("Amount", 0.5);
        modifier.put_int("Operation", 1);
        modifier.insert("UUID", Tag::IntArray(vec![1, 2, 3, 4]));
        let mut max_health = Compound::new();
        max_health.put_str("Name", "generic.max_health");
        max_health.put_double("Base", 30.0);
        let mut follow = Compound::new();
        follow.put_str("Name", "minecraft:generic.follow_range");
        follow.put_double("Base", 16.0);
        follow.insert("Modifiers", Tag::List(List(vec![Tag::Compound(modifier)])));
        let mut tag = Compound::new();
        tag.insert("Attributes", Tag::List(List(vec![Tag::Compound(max_health), Tag::Compound(follow)])));
        let mut zombie = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        assert_eq!(zombie.living.attributes.ensure(&attr::MAX_HEALTH).base_value(), 30.0);
        let fr = zombie.living.attributes.ensure(&attr::FOLLOW_RANGE);
        assert_eq!(fr.base_value(), 16.0);
        let m = fr
            .get_modifier("minecraft:00000001-0000-0002-0000-000300000004")
            .expect("legacy modifier loaded under its UUID id");
        assert_eq!((m.amount, m.operation), (0.5, attr::ModifierOp::AddMultipliedBase));
        assert_eq!(zombie.living.health, 30.0, "Health defaults to the loaded max health");
    }

    /// A 1.20.5\u20131.21.1 lowercase `attributes` entry still names `minecraft:generic.*`.
    #[test]
    fn generic_prefixed_modern_attribute_ids_resolve() {
        let mut entry = Compound::new();
        entry.put_str("id", "minecraft:generic.movement_speed");
        entry.put_double("base", 0.4);
        let mut tag = Compound::new();
        tag.insert("attributes", Tag::List(List(vec![Tag::Compound(entry)])));
        let mut zombie = mob_from_nbt("minecraft:zombie", &tag).expect("zombie decodes");
        assert_eq!(zombie.living.attributes.ensure(&attr::MOVEMENT_SPEED).base_value(), 0.4);
    }
}
