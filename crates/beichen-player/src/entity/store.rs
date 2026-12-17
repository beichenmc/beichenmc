//! Non-player entity store — dense `Vec` + generation slot ids.
//!
//! Vanilla anchors (26.1.2): `ServerLevel.entityTickList`
//! (`ServerLevel`), per-type `Entity` subclasses for tick/physics, and
//! `EntityType` builder fields (`clientTrackingRange`, `updateInterval`,
//! dims) consumed by `entity/mod.rs`.
//!
//! Each entry carries its spawn packet data (`add_entity` data-field
//! semantics per type) and per-tick physics inputs (`mc_physics::kinematics`).
//! `pos` is the physics CENTER; the wire uses `feet_pos()`.

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
use mc_protocol::Direction;
use mc_protocol::item::ItemStack;
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

/// `EntityType` names we simulate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityKind {
    Item,
    ExperienceOrb,
    Arrow,
    SpectralArrow,
    Trident,
    Snowball,
    Egg,
    EnderPearl,
    /// `ThrownSplashPotion` (`EntityType.SPLASH_POTION`).
    ThrownPotion,
    /// `ThrownLingeringPotion` (`EntityType.LINGERING_POTION`) — the same
    /// `AbstractThrownPotion` body as the splash throw; only the impact
    /// differs (`ThrownLingeringPotion.onHitAsPotion`,
    /// `ThrownLingeringPotion`).
    LingeringPotion,
    ThrownExpBottle,
    WindCharge,
    /// `IceBall` (`EntityType.ICE_BALL`, 0.25x0.25) —
    /// `EntData::Throwable { kind: IceBall }` (the frostbite's shot, 26.4).
    IceBall,
    Tnt,
    FallingBlock,
    Firework,
    AreaEffectCloud,
    TntMinecart,
    /// A bare `ArmorStand` (the plugin bridge spawns invisible marker
    /// stands) — no payload beyond its client flags.
    ArmorStand,
    /// `EnderDragon` (`EntityType.ENDER_DRAGON`, 16x8) — `EntData::Dragon`.
    EnderDragon,
    /// `EndCrystal` (`EntityType.END_CRYSTAL`, 2x2) — `EntData::Crystal`.
    EndCrystal,
    /// `DragonFireball` (`EntityType.DRAGON_FIREBALL`, 1x1) —
    /// `EntData::DragonFireball`.
    DragonFireball,
    /// `SmallFireball` (`EntityType.SMALL_FIREBALL`, 0.3125x0.3125) —
    /// `EntData::SmallFireball` (the blaze's shot).
    SmallFireball,
    /// `LargeFireball` (`EntityType.FIREBALL`, 1x1) —
    /// `EntData::LargeFireball` (the ghast's shot).
    LargeFireball,
    /// `EvokerFangs` (`EntityType.EVOKER_FANGS`, 0.5x0.8) —
    /// `EntData::EvokerFangs`.
    EvokerFangs,
    /// `ShulkerBullet` (`EntityType.SHULKER_BULLET`, 0.3125x0.3125) —
    /// `EntData::ShulkerBullet`.
    ShulkerBullet,
    /// `WitherSkull` (`EntityType.WITHER_SKULL`, 0.3125x0.3125) —
    /// `EntData::WitherSkull` (the wither's shot).
    WitherSkull,
    /// `BreezeWindCharge` (`EntityType.BREEZE_WIND_CHARGE`, 0.3125x0.3125) —
    /// `EntData::Throwable { kind: BreezeWindCharge }` (the breeze's shot).
    BreezeWindCharge,
    /// A living mob — carries the `minecraft:entity_type` protocol id
    /// (`mc_data::registry::protocol_id`). The type list is closed by
    /// `EntData::Mob`'s `MobVariant` (M0: zombie, creeper, slime, sheep,
    /// cow, pig).
    Mob(u16),
    /// A boat/raft/chest-boat/chest-raft — carries the `minecraft:entity_type`
    /// protocol id (`oak_boat`, `bamboo_chest_raft`, …). `EntData::Boat`.
    Boat(u16),
    /// A non-TNT minecart — carries the `minecraft:entity_type` protocol id
    /// (`minecart`, `chest_minecart`, `furnace_minecart`, `hopper_minecart`).
    /// `EntData::Minecart`.
    Minecart(u16),
    /// `LeashFenceKnotEntity` (`EntityType.LEASH_KNOT`, 0.375x0.5) — the
    /// fence post a lead ties to. `EntData::LeashKnot`.
    LeashKnot,
    /// `FishingHook` (`EntityType.FISHING_BOBBER`, 0.25x0.25) —
    /// `EntData::FishingBobber` (the cast rod's bobber).
    FishingBobber,
    /// `ItemFrame` (`EntityType.ITEM_FRAME`) — `EntData::ItemFrame`.
    ItemFrame,
    /// `GlowItemFrame` (`EntityType.GLOW_ITEM_FRAME`) —
    /// `EntData::ItemFrame` with `glow`.
    GlowItemFrame,
    /// `Painting` (`EntityType.PAINTING`) — `EntData::Painting`.
    Painting,
    /// `Cushion` (`EntityTypes.CUSHION`, 1.0x0.25) — `EntData::Cushion`.
    Cushion,
    /// `LightningBolt` (`EntityType.LIGHTNING_BOLT`) — `EntData::Lightning`.
    Lightning,
    /// `LlamaSpit` (`EntityType.LLAMA_SPIT`) — `EntData::LlamaSpit`.
    LlamaSpit,
    /// `Marker` (`EntityType.MARKER`, tracking range 0 — never sent).
    Marker,
    /// `OminousItemSpawner` (`EntityType.OMINOUS_ITEM_SPAWNER`).
    OminousItemSpawner,
    /// `EyeOfEnder` (`EntityType.EYE_OF_ENDER`).
    EyeOfEnder,
    /// `Interaction` (`EntityType.INTERACTION`).
    Interaction,
    /// `BlockDisplay` (`EntityType.BLOCK_DISPLAY`) — `EntData::Display`.
    BlockDisplay,
    /// `ItemDisplay` (`EntityType.ITEM_DISPLAY`) — `EntData::Display`.
    ItemDisplay,
    /// `TextDisplay` (`EntityType.TEXT_DISPLAY`) — `EntData::Display`.
    TextDisplay,
    /// `Mannequin` (`EntityType.MANNEQUIN`, 0.6x1.8) —
    /// `EntData::Mannequin`.
    Mannequin,
}

/// `minecraft:entity_type` registry name for a mob id.
pub fn mob_type_name(type_id: u16) -> &'static str {
    // Resolved once: the name search over every registry ran per mob per tick.
    static ENTITY_TYPES: std::sync::LazyLock<Option<&'static mc_data::registry::RegistryTable>> =
        std::sync::LazyLock::new(|| mc_data::registry::registry_table("minecraft:entity_type"));
    ENTITY_TYPES
        .and_then(|reg| reg.entry_name(type_id as i32))
        .unwrap_or("minecraft:pig")
}

/// Protocol ids and generated entity-table ids are separate namespaces. Resolve
/// them once, not by hashing type names for every collision box.
static TYPE_DIMS: std::sync::LazyLock<Vec<(f32, f32)>> = std::sync::LazyLock::new(|| {
    mc_data::registry::registry_table("minecraft:entity_type")
        .into_iter()
        .flat_map(|reg| reg.entries_by_id.iter())
        .map(|name| {
            mc_data::entity::EntityType::from_name(name)
                .map(|t| (t.width(), t.height()))
                .unwrap_or_else(|| {
                    let h = mc_physics::Kinematics::default_half_extents(name);
                    (h.x as f32 * 2.0, h.y as f32 * 2.0)
                })
        })
        .collect()
});

impl EntityKind {
    /// `EntityType` registry name.
    pub fn type_name(self) -> &'static str {
        match self {
            EntityKind::Item => "minecraft:item",
            EntityKind::ExperienceOrb => "minecraft:experience_orb",
            EntityKind::Arrow => "minecraft:arrow",
            EntityKind::SpectralArrow => "minecraft:spectral_arrow",
            EntityKind::Trident => "minecraft:trident",
            EntityKind::Snowball => "minecraft:snowball",
            EntityKind::Egg => "minecraft:egg",
            EntityKind::EnderPearl => "minecraft:ender_pearl",
            EntityKind::ThrownPotion => "minecraft:splash_potion",
            EntityKind::LingeringPotion => "minecraft:lingering_potion",
            EntityKind::ThrownExpBottle => "minecraft:experience_bottle",
            EntityKind::WindCharge => "minecraft:wind_charge",
            EntityKind::BreezeWindCharge => "minecraft:breeze_wind_charge",
            EntityKind::IceBall => "minecraft:ice_ball",
            EntityKind::Tnt => "minecraft:tnt",
            EntityKind::FallingBlock => "minecraft:falling_block",
            EntityKind::Firework => "minecraft:firework_rocket",
            EntityKind::AreaEffectCloud => "minecraft:area_effect_cloud",
            EntityKind::TntMinecart => "minecraft:tnt_minecart",
            EntityKind::ArmorStand => "minecraft:armor_stand",
            EntityKind::EnderDragon => "minecraft:ender_dragon",
            EntityKind::EndCrystal => "minecraft:end_crystal",
            EntityKind::DragonFireball => "minecraft:dragon_fireball",
            EntityKind::SmallFireball => "minecraft:small_fireball",
            EntityKind::LargeFireball => "minecraft:fireball",
            EntityKind::EvokerFangs => "minecraft:evoker_fangs",
            EntityKind::ShulkerBullet => "minecraft:shulker_bullet",
            EntityKind::WitherSkull => "minecraft:wither_skull",
            EntityKind::Mob(id) => mob_type_name(id),
            EntityKind::Boat(id) => mob_type_name(id),
            EntityKind::Minecart(id) => mob_type_name(id),
            EntityKind::LeashKnot => "minecraft:leash_knot",
            EntityKind::FishingBobber => "minecraft:fishing_bobber",
            EntityKind::ItemFrame => "minecraft:item_frame",
            EntityKind::GlowItemFrame => "minecraft:glow_item_frame",
            EntityKind::Painting => "minecraft:painting",
            EntityKind::Cushion => "minecraft:cushion",
            EntityKind::Lightning => "minecraft:lightning_bolt",
            EntityKind::LlamaSpit => "minecraft:llama_spit",
            EntityKind::Marker => "minecraft:marker",
            EntityKind::OminousItemSpawner => "minecraft:ominous_item_spawner",
            EntityKind::EyeOfEnder => "minecraft:eye_of_ender",
            EntityKind::Interaction => "minecraft:interaction",
            EntityKind::Mannequin => "minecraft:mannequin",
            EntityKind::BlockDisplay => "minecraft:block_display",
            EntityKind::ItemDisplay => "minecraft:item_display",
            EntityKind::TextDisplay => "minecraft:text_display",
        }
    }

    /// True for [`EntityKind::Mob`].
    pub fn is_mob(self) -> bool {
        matches!(self, EntityKind::Mob(_))
    }

    /// True for [`EntityKind::Boat`].
    pub fn is_boat(self) -> bool {
        matches!(self, EntityKind::Boat(_))
    }

    /// True for [`EntityKind::Minecart`] (the non-TNT carts; the TNT cart is
    /// its own [`EntityKind::TntMinecart`]).
    pub fn is_minecart(self) -> bool {
        matches!(self, EntityKind::Minecart(_))
    }

    /// `entity instanceof LivingEntity` (`LivingEntity`): every mob, plus the armor stand, the ender dragon and
    /// the mannequin, which are `LivingEntity` subclasses with their own variants.
    pub fn is_living(self) -> bool {
        self.is_mob() || matches!(self, EntityKind::ArmorStand | EntityKind::EnderDragon | EntityKind::Mannequin)
    }

    /// `EntityDimensions` — `EntityType` width/height (EntityType
    /// per-type `.sized(w, h)`).
    pub fn dims(self) -> (f32, f32) {
        match self {
            EntityKind::Item => (0.25, 0.25),
            EntityKind::ExperienceOrb => (0.5, 0.5),
            EntityKind::Arrow | EntityKind::SpectralArrow => (0.5, 0.5),
            EntityKind::Trident => (0.5, 0.5),
            EntityKind::Snowball | EntityKind::Egg | EntityKind::EnderPearl
            | EntityKind::ThrownPotion | EntityKind::LingeringPotion
            | EntityKind::ThrownExpBottle | EntityKind::IceBall => (0.25, 0.25),
            EntityKind::WindCharge | EntityKind::BreezeWindCharge => (0.3125, 0.3125),
            EntityKind::Tnt => (0.98, 0.98),
            EntityKind::FallingBlock => (0.98, 0.98),
            EntityKind::Firework => (0.25, 0.25),
            EntityKind::AreaEffectCloud => (1.0, 0.5),
            EntityKind::TntMinecart => (0.98, 0.7),
            // `EntityType.ARMOR_STAND` `.sized(0.5F, 1.975F)`
            // (EntityType). The static box stands even for a
            // marker stand — the client scales `MARKER_DIMENSIONS` (0×0,
            // `ArmorStand`) to zero locally; the wire
            // position (`feet_pos`) is unaffected.
            EntityKind::ArmorStand => (0.5, 1.975),
            // `EntityType.LEASH_KNOT.sized(0.375F, 0.5F)`
            // (`EntityType`; `LeashFenceKnotEntity.recalculateBoundingBox`
            // centers the 0.375 box on the knot cell).
            EntityKind::LeashKnot => (0.375, 0.5),
            // `EntityType.FISHING_BOBBER.sized(0.25F, 0.25F)`
            // (EntityType `FISHING_BOBBER` builder).
            EntityKind::FishingBobber => (0.25, 0.25),
            // `EntityType.ENDER_DRAGON.sized(16.0F, 8.0F)`
            // (EntityType).
            EntityKind::EnderDragon => (16.0, 8.0),
            // `EntityType.END_CRYSTAL.sized(2.0F, 2.0F)` (EntityType).
            EntityKind::EndCrystal => (2.0, 2.0),
            // `EntityType.DRAGON_FIREBALL.sized(1.0F, 1.0F)`
            // (EntityType).
            EntityKind::DragonFireball => (1.0, 1.0),
            // `EntityType.SMALL_FIREBALL.sized(0.3125F, 0.3125F)`.
            EntityKind::SmallFireball => (0.3125, 0.3125),
            // `EntityType.FIREBALL.sized(1.0F, 1.0F)`.
            EntityKind::LargeFireball => (1.0, 1.0),
            // `EntityType.EVOKER_FANGS.sized(0.5F, 0.8F)`.
            EntityKind::EvokerFangs => (0.5, 0.8),
            // `EntityType.SHULKER_BULLET.sized(0.3125F, 0.3125F)`.
            EntityKind::ShulkerBullet => (0.3125, 0.3125),
            // `EntityType.WITHER_SKULL.sized(0.3125F, 0.3125F)`.
            EntityKind::WitherSkull => (0.3125, 0.3125),
            // Mobs resolve through the generated entity table
            // (`EntityType.getDimensions()`), so the wire box and the
            // collision box can never disagree.
            // The hanging family resolves through the generated entity
            // table too (`EntityType.ITEM_FRAME.sized(0.5F, 0.5F)`, …):
            // the wire box is the interaction box, while the render
            // box comes from `createBoundingBox` (see
            // `gameplay::hanging`).
            EntityKind::ItemFrame | EntityKind::GlowItemFrame | EntityKind::Painting => {
                mc_data::entity::EntityType::from_name(self.type_name())
                    .map(|t| (t.width(), t.height()))
                    .unwrap_or((0.5, 0.5))
            }
            // `EntityTypes.CUSHION.sized(1.0F, 0.25F)` (`EntityTypes`).
            EntityKind::Cushion => (1.0, 0.25),
            // `EntityType.LIGHTNING_BOLT.sized(0.0F, 0.0F)` (EntityType).
            EntityKind::Lightning => (0.0, 0.0),
            // `EntityType.LLAMA_SPIT.sized(0.25F, 0.25F)` (EntityType).
            EntityKind::LlamaSpit => (0.25, 0.25),
            // `EntityType.MARKER.sized(0.0F, 0.0F)`.
            EntityKind::Marker => (0.0, 0.0),
            // `EntityType.OMINOUS_ITEM_SPAWNER.sized(0.25F, 0.25F)`.
            EntityKind::OminousItemSpawner => (0.25, 0.25),
            // `EntityType.EYE_OF_ENDER.sized(0.25F, 0.25F)`.
            EntityKind::EyeOfEnder => (0.25, 0.25),
            // `EntityType.MANNEQUIN.sized(0.6F, 1.8F)` with
            // eye height 1.62 (`EntityType`);
            // pose-dependent dims resolve through the
            // generated table client-side.
            EntityKind::Mannequin => (0.6, 1.8),
            // `EntityType.*_DISPLAY.sized(0.0F, 0.0F)` — the server keeps
            // the entity's `width`/`height` data for culling; the client
            // builds the render box from the display data.
            EntityKind::BlockDisplay | EntityKind::ItemDisplay | EntityKind::TextDisplay => (0.0, 0.0),
            // `EntityType.INTERACTION.sized(0.0F, 0.0F)` — the real box
            // comes from the entity's own `width`/`height` data
            // (`Interaction.getDimensions`), which only the client
            // renders; the server's range gates use the table box.
            EntityKind::Interaction => (0.0, 0.0),
            EntityKind::Mob(id) | EntityKind::Boat(id) | EntityKind::Minecart(id) => {
                TYPE_DIMS.get(id as usize).copied().unwrap_or_else(|| {
                    let pig = mc_data::entity::EntityType::from_name("minecraft:pig").expect("pig entity type");
                    (pig.width(), pig.height())
                })
            }
        }
    }

    /// `getAddEntityPacket` data-field semantics (`Entity` +
    /// per-type overrides): the owner's bare eid for projectiles, `0`
    /// otherwise (falling blocks carry their block state id, set by the
    /// caller).
    pub fn spawn_data_default(self, owner: Option<i32>) -> i32 {
        match self {
            // `Projectile.getAddEntityPacket` (`Projectile`):
            // `owner == null ? 0 : owner.getId()` — the bare id, read back by
            // `Projectile.recreateFromPacket` as `getEntity(packet.getData())`
            // . Only `FishingHook` overrides it. Verified against
            // the vanilla oracle: a player's snowball carries the thrower's eid.
            EntityKind::Arrow
            | EntityKind::SpectralArrow
            | EntityKind::Trident
            | EntityKind::Snowball
            | EntityKind::Egg
            | EntityKind::EnderPearl
            | EntityKind::ThrownPotion
            | EntityKind::LingeringPotion
            | EntityKind::ThrownExpBottle
            | EntityKind::WindCharge
            | EntityKind::BreezeWindCharge
            | EntityKind::IceBall
            | EntityKind::Firework
            | EntityKind::DragonFireball
            | EntityKind::SmallFireball
            // `LargeFireball` extends `Fireball` → the same bare owner id.
            | EntityKind::LargeFireball
            // `Projectile.getAddEntityPacket` (`Projectile`).
            | EntityKind::ShulkerBullet
            // `WitherSkull` inherits `AbstractHurtingProjectile` →
            // `Projectile.getAddEntityPacket` (`Projectile`).
            | EntityKind::WitherSkull => owner.unwrap_or(0),
            EntityKind::Item
            | EntityKind::ExperienceOrb
            | EntityKind::Tnt
            | EntityKind::AreaEffectCloud
            | EntityKind::TntMinecart
            | EntityKind::FallingBlock
            | EntityKind::ArmorStand
            // `EnderDragon`/`EndCrystal` `getAddEntityPacket` = the base
            // `Entity` packet, data 0 (`Entity`).
            | EntityKind::EnderDragon
            | EntityKind::EndCrystal
            // `EvokerFangs extends Entity` → the base packet, data 0.
            | EntityKind::EvokerFangs
            // `Mob.getAddEntityPacket` = the base `Entity` packet: data 0
            // (`Entity`). Boats and minecarts (both
            // `VehicleEntity`) use the base packet too.
            | EntityKind::Mob(_)
            | EntityKind::Boat(_)
            | EntityKind::Minecart(_)
            // `LeashFenceKnotEntity` uses the base `Entity` add packet
            // (`LeashFenceKnotEntity` has no `getAddEntityPacket`).
            | EntityKind::LeashKnot => 0,
            // `FishingHook.getAddEntityPacket` (`FishingHook`):
            // `owner == null ? this.getId() : owner.getId()` — the self-id
            // fallback is applied by `spawn_entity_parts` (it knows the eid).
            EntityKind::FishingBobber => owner.unwrap_or(0),
            // `ItemFrame`/`Painting.getAddEntityPacket` carry the facing's
            // 3D data value as the packet `data`; `spawn_entity_parts`
            // fills it from the store data (the value is not owner-derived).
            EntityKind::ItemFrame | EntityKind::GlowItemFrame | EntityKind::Painting => 0,
            // `Cushion` extends `BlockAttachedEntity` with no `getAddEntityPacket`
            // override (`BlockAttachedEntity`): the base packet, data 0.
            EntityKind::Cushion => 0,
            // The bolt uses the base `Entity` add packet (data 0).
            EntityKind::Lightning => 0,
            // `Projectile.getAddEntityPacket`: the owner's eid as the data
            // field (`LlamaSpit extends Projectile`).
            EntityKind::LlamaSpit => owner.unwrap_or(0),
            // The base `Entity` add packet, data 0.
            EntityKind::Marker
            | EntityKind::OminousItemSpawner
            | EntityKind::EyeOfEnder
            | EntityKind::Interaction
            | EntityKind::Mannequin
            | EntityKind::BlockDisplay
            | EntityKind::ItemDisplay
            | EntityKind::TextDisplay => 0,
        }
    }
}

/// `ItemEntity.DEFAULT_HEALTH` (`ItemEntity`).
pub const ITEM_DEFAULT_HEALTH: i32 = 5;
/// `ExperienceOrb.DEFAULT_HEALTH` (`ExperienceOrb`).
pub const ORB_DEFAULT_HEALTH: i32 = 5;
/// `Attributes.MAX_HEALTH` default (`Attributes`, 20.0): the
/// health a `LivingEntity` is built with (`LivingEntity`).
pub const ARMOR_STAND_MAX_HEALTH: f32 = 20.0;

/// `ArmorStand.ArmorStandPose.DEFAULT` (`ArmorStand`) — the six
/// `Rotations` slots in `BodyPart` order: `DATA_HEAD_POSE` (16),
/// `DATA_BODY_POSE` (17), `DATA_LEFT_ARM_POSE` (18), `DATA_RIGHT_ARM_POSE` (19),
/// `DATA_LEFT_LEG_POSE` (20), `DATA_RIGHT_LEG_POSE` (21)
/// (`ArmorStand`).
pub const ARMOR_STAND_DEFAULT_POSE: [[f32; 3]; 6] = [
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 0.0],
    [-10.0, 0.0, -10.0],
    [-15.0, 0.0, 10.0],
    [-1.0, 0.0, -1.0],
    [1.0, 0.0, 1.0],
];

/// What a non-player entity carries. Not `Clone`/`Debug`: `MobData` holds
/// the AI's boxed goals (`mc_ai::GoalSelector`), which is neither.
pub enum EntData {
    Item {
        stack: ItemStack,
        pickup_delay: i32,
        age: i32,
        thrower: Option<Uuid>,
        target: Option<Uuid>,
        /// `ItemEntity.health` (`ItemEntity`).
        health: i32,
    },
    Orb {
        /// `ExperienceOrb.getValue()` — the orb's `DATA_VALUE`, kept fixed
        /// across merges (`ExperienceOrb`).
        value: i32,
        age: i32,
        /// `ExperienceOrb.health` (`ExperienceOrb`).
        health: i32,
        /// `ExperienceOrb.count` (`ExperienceOrb`): how many orbs a
        /// merge folded into this one. `playerTouch` takes one per pickup
        /// (`count--`) and the orb only dies at 0, so a merged
        /// orb pays out its `value` several times — never `value * count`.
        count: i32,
        /// Transient `ExperienceOrb.followingPlayer` (`ExperienceOrb`).
        following_player: Option<i32>,
    },
    Arrow { base_damage: f64, crit: bool, pickup: u8, life: i32, in_ground: bool, in_ground_time: i32, pierce: u8, owner: Option<i32>, spectral: bool,
        /// `AbstractArrow.lastState` (`inBlockState`, `AbstractArrow`): the block state the
        /// arrow is stuck in, set when it first hits a block; `None` before that.
        in_block_state: Option<u16>,
        /// `Arrow` potion contents (`PotionContents`). Plain arrows carry
        /// `None` (→ COLOR -1); tipped arrows carry the fired stack's
        /// `potion_contents` (→ color + `doPostHurtEffects`).
        /// Boxed (8 B instead of 64) so `EntData` stays small.
        potion: Option<Box<mc_protocol::item::PotionContents>>,
        /// `Arrow.getPotionDurationScale` (`Arrow`) — the fired
        /// stack's `minecraft:potion_duration_scale`, which is 0.125 on
        /// `minecraft:tipped_arrow` (the "/8"). `doPostHurtEffects` passes it
        /// to `PotionContents.forEachEffect` (`Arrow`).
        potion_scale: f32,
        /// `AbstractArrow.firedFromWeapon` (`AbstractArrow`): the bow /
        /// crossbow the arrow was fired from, `None` otherwise. Read by
        /// `KILLED_BY_ARROW`'s `fired_from_weapon` predicate.
        /// Boxed (8 B instead of 56) so `EntData` stays small.
        fired_from_weapon: Option<Box<ItemStack>>,
        /// `AbstractArrow.pickupItemStack` (`AbstractArrow`) as loaded from `item`, kept whole (opaque
        /// components included, see `DataComponentPatch::opaque`) so save writes it back and pickup or an
        /// expiry drop hands it out. `None` for an arrow fired this session: its pickup stack is then the plain
        /// arrow, and a tipped arrow's `item` is rebuilt from `potion` on save.
        pickup_item: Option<Box<ItemStack>>,
        /// `AbstractArrow.piercedAndKilledEntities` (`AbstractArrow`)
        /// — only allocated for piercing arrows; not persisted.
        pierced_killed: Vec<i32> },
    /// `ThrownTrident` (`ThrownTrident`): `dealt` is `dealtDamage` (an entity was hit,
    /// ); `in_ground` is `AbstractArrow.inGround` (stuck in a block) and `in_ground_time`
    /// its `inGroundTime` (`dealtDamage` once it exceeds 4). `no_physics` is
    /// `Entity.noPhysics` set by the loyalty return; `return_ticks` is its
    /// `clientSideReturnTridentTickCount`. `stack` is the thrown trident (`pickupItemStackOrigin`,
    /// `getWeaponItem`): its enchantments and damage ride along; `loyalty` is
    /// `getLoyaltyFromItem` of that stack. Built by `EntData::new_trident`.
    Trident {
        base_damage: f64,
        pickup: u8,
        life: i32,
        loyalty: u8,
        owner: Option<i32>,
        dealt: bool,
        in_ground: bool,
        in_ground_time: i32,
        no_physics: bool,
        return_ticks: i32,
        stack: ItemStack,
    },
    /// `accel` is `AbstractHurtingProjectile.accelerationPower`: 0.0 from the wind-charge
    /// constructors, 0.1 when loaded from NBT without the key (`readAdditionalSaveData`,
    /// AbstractHurtingProjectile).
    Throwable { kind: ThrowableKind, owner: Option<i32>, life: i32, stack: ItemStack, accel: f64 },
    Tnt { fuse: i32, owner: Option<i32> },
    /// `FallingBlockEntity.cancelDrop`: set by `disableDrop()`; the
    /// landing discards the block with `onBrokenAfterFall` and no drop.
    FallingBlock { state: u16, fall_damage_per_dist: f32, max_damage: i32, drop_item: bool, hurt_entities: bool, cancel_drop: bool, fall_distance: f64, owner: Option<i32> },
    Firework {
        life: i32,
        lifetime: i32,
        owner: Option<i32>,
        attached: Option<i32>,
        /// `FireworkRocketEntity.DATA_ID_FIREWORKS_ITEM` (`FireworkRocketEntity`).
        stack: ItemStack,
        /// `FireworkRocketEntity.DATA_SHOT_AT_ANGLE` (`FireworkRocketEntity`, NBT `ShotAtAngle`): a shot
        /// rocket (crossbow, dispenser) skips the free-flight acceleration (`FireworkRocketEntity`).
        shot_at_angle: bool,
    },
    AreaCloud {
        effects: Vec<mc_rules::effects::MobEffectInstance>,
        radius: f32,
        duration: i32,
        age: i32,
        owner: Option<i32>,
        /// `AreaEffectCloud.waitTime` default 20 (`AreaEffectCloud`).
        wait_time: i32,
        /// `reapplicationDelay` default 20 (`AreaEffectCloud`).
        reapplication_delay: i32,
        /// `radiusOnUse` (`AreaEffectCloud`).
        radius_on_use: f32,
        /// `radiusPerTick` (`AreaEffectCloud`).
        radius_per_tick: f32,
        /// `durationOnUse` (`AreaEffectCloud`).
        duration_on_use: i32,
        /// `victims` map: (eid, immune_until_tick) (`AreaEffectCloud`).
        victims: Vec<(i32, i32)>,
        /// `DATA_WAITING` (9) — `setWaiting` (`AreaEffectCloud`),
        /// which `serverTick` keeps equal to `tickCount < waitTime`
        /// . Not saved (it is derived from `Age`/`WaitTime`).
        waiting: bool,
        /// Optional `DATA_PARTICLE` (10) override (e.g. `minecraft:dragon_breath`
        /// with `ParticleData::Power(1.0)` for Ender Dragon breath clouds).
        /// Boxed so `EntData` stays within its 112 B inline budget.
        /// When `None`, `metadata()` emits `minecraft:entity_effect` tinted
        /// from `effects` (standard lingering potion clouds).
        custom_particle: Option<Box<mc_protocol::metadata::ParticleOptions>>,
    },
    /// `MinecartTNT` (`MinecartTNT`): the shared `AbstractMinecart`
    /// state plus the fuse, which is all the subclass adds. `cart` is what
    /// makes the `VehicleEntity` hurt triple (8-10) and the display
    /// block/offset (11-12) reach the client, exactly as for every other
    /// cart (`MinecartTNT extends AbstractMinecart`).
    MinecartTnt {
        cart: Box<crate::entity::vehicle::MinecartData>,
        /// `MinecartTNT.fuse`: -1 = not primed, 80 on
        /// `primeFuse`.
        fuse: i32,
        /// Our ignition source — the attacker that primed the fuse, used for
        /// the explosion's damage attribution.
        owner: Option<i32>,
    },
    /// `LeashFenceKnotEntity` (`vanilla-reference
    /// decoration/LeashFenceKnotEntity`): `pos` is the fence cell the
    /// knot is attached to; the entity reads at
    /// `(x + 0.5, y + OFFSET_Y 0.375, z + 0.5)`. No synched data
    /// no own save data.
    LeashKnot { pos: BlockPos },
    /// A boat/raft (`AbstractBoat`) — `EntityKind::Boat`.
    Boat(Box<crate::entity::vehicle::BoatData>),
    /// A non-TNT minecart (`AbstractMinecart`) — `EntityKind::Minecart`.
    Minecart(Box<crate::entity::vehicle::MinecartData>),
    /// `ArmorStand` synched/appearance flags (`ArmorStand,
    /// 480-510`). `invisible` is the `Entity` shared flag (bit 5); `marker`
    /// is the client-flag bit 16 (dimensions scale to 0×0 client-side);
    /// `no_gravity` is the stand's `NoGravity` knob (base `Entity.noGravity`
    /// mirror — the tick path holds such a stand exactly where spawned).
    ArmorStand {
        invisible: bool,
        marker: bool,
        no_gravity: bool,
        /// `ArmorStand.CLIENT_FLAG_SMALL` (bit 1, `ArmorStand`), NBT `Small` (`ArmorStand`).
        small: bool,
        /// `ArmorStand.CLIENT_FLAG_SHOW_ARMS` (bit 4, `ArmorStand`), NBT `ShowArms`.
        show_arms: bool,
        /// `ArmorStand.CLIENT_FLAG_NO_BASEPLATE` (bit 8, `ArmorStand`, set while `!showBasePlate`),
        /// NBT `NoBasePlate`. Independent of `invisible`.
        no_base_plate: bool,
        /// `ArmorStand.disabledSlots` (`ArmorStand`): the equipment-slot bit mask, NBT `DisabledSlots`
        /// . Not synched.
        disabled_slots: i32,
        /// `LivingEntity` health (`DATA_HEALTH_ID`, synched index 9;
        /// `LivingEntity`). A stand is built at max
        /// health 20 (`LivingEntity`, `Attributes.MAX_HEALTH`).
        health: f32,
        /// `ArmorStand.lastHit` (`ArmorStand`): the game time of the
        /// last hit that only played the hit sound. Not saved.
        last_hit: i64,
        /// `LivingEntity.equipment` (`LivingEntity`, NBT `equipment`): the eight slots in
        /// `living::SLOT_*` order. `ArmorStand.brokenByAnything` pops them (`ArmorStand`).
        /// Boxed (448 B inline) so `EntData` stays small.
        equipment: Box<[ItemStack; 8]>,
        /// The six `Rotations` poses, in `BodyPart` order — the synched
        /// `DATA_HEAD_POSE` (16) … `DATA_RIGHT_LEG_POSE` (21)
        /// (`ArmorStand`), saved as NBT `Pose` with the
        /// `ArmorStandPose` codec's `Head`/`Body`/`LeftArm`/`RightArm`/`LeftLeg`/
        /// `RightLeg` keys. Defaults:
        /// [`ARMOR_STAND_DEFAULT_POSE`].
        pose: [[f32; 3]; 6],
        /// Unowned shared `LivingEntity` NBT the stand does not model (the
        /// `attributes` list, `active_effects`, `HurtTime`, …), captured by
        /// `nbt::entity_from_nbt` minus the common/passenger keys and the
        /// stand's own save keys, and written back verbatim on save (`None`
        /// on a freshly placed stand). Boxed like `MobData::saved_extras`
        /// so no other `EntData` variant grows.
        saved_extras: Option<Box<mc_nbt::Compound>>,
    },
    /// A living mob (`LivingEntity` state + AI + per-type synched variant).
    Mob(Box<crate::entity::living::MobData>),
    /// The End boss (`EnderDragon`). Ticked by the server's dragon
    /// module (custom flight), never by `gameplay::mobs::tick_mob`.
    Dragon(Box<crate::entity::dragon::DragonData>),
    /// `EndCrystal` (`EndCrystal`).
    Crystal(Box<crate::entity::crystal::CrystalData>),
    /// `DragonFireball` (`DragonFireball`) — an
    /// `AbstractHurtingProjectile`: acceleration 0.1, inertia 0.95, no
    /// gravity; driven by the server's fireball module.
    DragonFireball { owner: Option<i32>, life: i32 },
    /// `SmallFireball` (`SmallFireball`) — `Fireball` →
    /// `AbstractHurtingProjectile` (acceleration 0.1, inertia 0.95, no
    /// gravity, `shouldBurn`); ignites + 5 fire damage on an entity hit,
    /// places fire on a block hit.
    SmallFireball { owner: Option<i32>, life: i32 },
    /// `LargeFireball` (`LargeFireball`) — `Fireball` →
    /// `AbstractHurtingProjectile`; 6 fireball damage on an entity hit,
    /// then an explosion (`explosionPower`, `MOB` interaction) at the hit
    /// position; every hit discards. `ExplosionPower` persists
    /// (`LargeFireball`).
    LargeFireball {
        owner: Option<i32>,
        explosion_power: i32,
        /// `BidenBlastScen`'s soul fireball — the PDC
        /// `biden_blast` marker: `None` for a normal ghast
        /// shot, `Some((charged, speed))` for a Biden blast
        /// (the rally speed `KEY_SPEED`, `charged` =
        /// `KEY_CHARGED`). The damage rules and the
        /// deflection physics key off this.
        biden_blast: Option<(bool, f64)>,
    },
    /// `EvokerFangs` (`EvokerFangs`) — a static `Entity`: `warmupDelayTicks`,
    /// `lifeTicks` (22), the one-shot spike event flag and the caster. No
    /// synched data (`defineSynchedData` is empty).
    EvokerFangs {
        warmup: i32,
        life: i32,
        sent_spike_event: bool,
        owner: Option<i32>,
    },
    /// `ShulkerBullet` (`ShulkerBullet`) — a `Projectile` with
    /// `noPhysics = true`: the homing state (`flightSteps`, the per-axis
    /// target deltas and the current move direction; `0xFF` = none).
    ShulkerBullet {
        owner: Option<i32>,
        target: Option<i32>,
        move_dir: u8,
        flight_steps: i32,
        td_x: f64,
        td_y: f64,
        td_z: f64,
    },
    /// `WitherSkull` (`WitherSkull`) — an `AbstractHurtingProjectile`
    /// fired by the wither's heads: `DATA_DANGEROUS` (inertia 0.73, destroys
    /// wither-immune-filtered blocks) plus the owner.
    WitherSkull { owner: Option<i32>, dangerous: bool },
    /// `FishingHook` (`FishingHook`) — the cast rod's bobber: the
    /// state machine (`currentState`), the fishing cycle counters
    /// (`timeUntilLured`/`timeUntilHooked`/`nibble`), the open-water
    /// tracker and the hooked entity.
    FishingBobber {
        /// `FishingHook.luck` (`FishingHook`) — the rod's luck of
        /// the sea bonus, added to the owner's luck for loot rolls.
        luck: i32,
        /// `FishingHook.lureSpeed` — the rod's lure reduction in
        /// ticks.
        lure_speed: i32,
        /// `FishingHook.life` — the on-ground despawn counter
        /// (1200 ticks).
        life: i32,
        /// `FishingHook.nibble` — ticks left in the bite window.
        nibble: i32,
        /// `timeUntilLured`.
        time_until_lured: i32,
        /// `timeUntilHooked`.
        time_until_hooked: i32,
        /// `FishingHook.fishAngle`.
        fish_angle: f32,
        /// `FishingHook.openWater`.
        open_water: bool,
        /// `FishingHook.outOfWaterTime`.
        out_of_water_time: i32,
        /// `FishingHook.biting` — synced as `DATA_BITING` (id 9).
        biting: bool,
        /// `FishingHook.currentState`.
        state: FishHookState,
        /// `FishingHook.hookedIn` — synced as `DATA_HOOKED_ENTITY`
        /// (id 8, stored as `eid + 1`; 0 = none).
        hooked_in: Option<i32>,
    },
    /// `ItemFrame`/`GlowItemFrame` (`ItemFrame`) — a
    /// block-attached plaque. `block_pos` is
    /// `BlockAttachedEntity.pos` (the *attached air cell*), not the
    /// render box centre, exactly like vanilla keeps both.
    ItemFrame {
        /// `GlowItemFrame` (same class, glow sounds + item).
        glow: bool,
        /// `BlockAttachedEntity.pos` — the air cell on `facing`.
        block_pos: BlockPos,
        /// `HangingEntity.DATA_DIRECTION` — `Direction` 3D data value
        /// (0 down, 1 up, 2 north, 3 south, 4 west, 5 east).
        facing: u8,
        /// `ItemFrame.DATA_ITEM` — the framed stack (count is always 1).
        item: Option<ItemStack>,
        /// `ItemFrame.DATA_ROTATION` — 0..8, 45° steps.
        rotation: i32,
        /// `Entity` shared-flag bit 5 (`isInvisible`).
        invisible: bool,
        /// `ItemFrame.fixed` — a fixed frame ignores interact/move.
        fixed: bool,
        /// `ItemFrame.dropChance` (default 1.0).
        drop_chance: f32,
    },
    /// `Painting` (`Painting`): one `minecraft:painting_variant`
    /// id (`gameplay::painting_variants`, registry order) on a
    /// `block_pos`/`facing` wall attachment.
    Painting {
        block_pos: BlockPos,
        facing: u8,
        variant: i32,
    },
    /// `Cushion` (`Cushion`) — a block-attached, dye-coloured seat.
    /// `block_pos` is `BlockAttachedEntity.pos`, which `Entity.snapTo` →
    /// `reapplyPosition` → `setPos` sets to `BlockPos.containing(entityPos)`
    /// (`CushionItem`). `color` is `Cushion.DATA_COLOR` as a
    /// `DyeColor` id 0..=15 (default WHITE, `Cushion`).
    Cushion {
        block_pos: BlockPos,
        color: u8,
    },
    /// `EyeOfEnder` (`EyeOfEnder`) — the thrown eye: a straight
    /// steered flight to its target, an 80-tick life, then either the item
    /// back or a poof.
    EyeOfEnder {
        /// `DATA_ITEM_STACK` (8) — the stack returned on death (the eye).
        item: Option<ItemStack>,
        /// `life` — 80 ticks to live after `signalTo`.
        life: i32,
        /// `target` — the flight goal (`None` = no steertarget yet,
        /// the raw velocity flight).
        target: Option<Vec3>,
        /// `surviveAfterDeath` — `random.nextInt(5) > 0` at
        /// `signalTo`; false → the death particle event instead of a drop.
        survive_after_death: bool,
    },
    /// A display entity (`Display` + `BlockDisplay`/`ItemDisplay`/
    /// `TextDisplay`): a data-only renderer. The server half is the shared
    /// transformation/interpolation/billboard/... set plus the per-kind
    /// payload; `Display.tick` is client-side (bar the vehicle check).
    Display {
        /// The per-kind payload + the `EntityKind` discriminator.
        /// Boxed (`DisplayKind` is 456 B inline) so `EntData` stays small.
        kind: Box<DisplayKind>,
        /// `Transformation.translation()` (index 11).
        translation: [f32; 3],
        /// `Transformation.scale()` (index 12), default 1/1/1.
        scale: [f32; 3],
        /// `Transformation.rightRotation()` (index 14, `Display`).
        right_rotation: [f32; 4],
        /// `Transformation.leftRotation()` (index 13, `Display`).
        left_rotation: [f32; 4],
        /// `BillboardConstraints` id (index 15), default FIXED (0).
        billboard: u8,
        /// `brightness` override (index 16), -1 = none.
        brightness: i32,
        /// `view_range` (index 17), default 1.0.
        view_range: f32,
        /// `shadow_radius` (index 18).
        shadow_radius: f32,
        /// `shadow_strength` (index 19), default 1.0.
        shadow_strength: f32,
        /// `width` (index 20) — the culling box half-width.
        width: f32,
        /// `height` (index 21).
        height: f32,
        /// `glow_color_override` (index 22), -1 = none.
        glow_color: i32,
        /// `teleport_duration` (index 10, `POS_ROT_INTERPOLATION_DURATION_ID`, `Display`), clamped 0..=59.
        pos_rot_interpolation_duration: i32,
        /// `start_interpolation` (index 8, `TRANSFORMATION_INTERPOLATION_START_DELTA_TICKS_ID`, `Display`).
        interpolation_start: i32,
        /// `interpolation_duration` (index 9, `TRANSFORMATION_INTERPOLATION_DURATION_ID`, `Display`).
        interpolation_duration: i32,
    },
    /// `Interaction` (`Interaction`): a `noPhysics` plugin-facing
    /// hitbox that records the last player interaction / attack.
    Interaction {
        /// `DATA_WIDTH_ID` (8) — default 1.0.
        width: f32,
        /// `DATA_HEIGHT_ID` (9) — default 1.0.
        height: f32,
        /// `DATA_RESPONSE_ID` (10) — default false.
        response: bool,
        /// `attack` — `(player uuid, level game time)` of the last attack.
        attack: Option<(uuid::Uuid, i64)>,
        /// `interaction` — `(player uuid, level game time)` of the last
        /// right-click.
        interaction: Option<(uuid::Uuid, i64)>,
    },
    /// `Marker` (`Marker`): a 0x0, never-sent bookkeeping entity
    /// (no synched data, no save data, no tick).
    Marker,
    /// `OminousItemSpawner` (`OminousItemSpawner`): the trial-chamber
    /// item shower — an item (or a projectile carrying one) pops after
    /// `spawn_item_after_ticks`.
    OminousItemSpawner {
        /// `DATA_ITEM` (8) — the stack to spawn.
        item: Option<ItemStack>,
        /// `spawnItemAfterTicks` (0..=120, saved as a long).
        spawn_item_after_ticks: i64,
    },
    /// `LlamaSpit` (`LlamaSpit`) — a `Projectile` with gravity 0.06
    /// and inertia 0.99 that discards on contact with a block or water.
    LlamaSpit {
        /// `Projectile.getOwner()`.
        owner: Option<i32>,
        /// Flight age (the port's unloaded-chunk leak cap).
        life: i32,
    },
    /// `LightningBolt` (`LightningBolt`): no synched data, no
    /// additional save data — only the runtime strike state.
    Lightning {
        /// `START_LIFE` 2, counted down each tick.
        life: i32,
        /// `ServerLevel.spawnLightning(visualOnly)` — no damage/fire.
        visual_only: bool,
        /// `random.nextInt(3) + 1` flashes after the first.
        flashes: i32,
        /// The bolt's RNG seed (client-side bolt shape).
        seed: i64,
        /// `LightningBolt.cause` — the player who channeled it (advancement
        /// only; kept for parity).
        cause: Option<i32>,
        /// `hitEntities` — everyone already struck.
        hit_entities: Vec<i32>,
        /// `blocksSetOnFire`.
        blocks_set_on_fire: i32,
    },
    /// `Mannequin` (`decoration
    /// Mannequin`) — an `Avatar` (`LivingEntity` subclass)
    /// with no AI, ticking only `aiStep` + `updateSwingTime`.
    Mannequin(Box<crate::entity::mannequin::MannequinData>),
}

impl EntData {
    /// `ThrownTrident(level, owner, tridentItem)` (`ThrownTrident`): a trident in
    /// flight carrying `stack`, with `loyalty` read from it and `pickup` as the caller's mode
    /// (`0` disallowed, `1` allowed, `2` creative only).
    pub fn new_trident(stack: ItemStack, owner: Option<i32>, pickup: u8) -> EntData {
        EntData::Trident {
            base_damage: 8.0,
            pickup,
            life: 0,
            loyalty: trident_loyalty_of(&stack),
            owner,
            dealt: false,
            in_ground: false,
            in_ground_time: 0,
            no_physics: false,
            return_ticks: 0,
            stack,
        }
    }

    /// The `EntityKind` this payload spawns as: the store's spawn/packet identity.
    pub fn kind(&self) -> EntityKind {
        match self {
            EntData::Item { .. } => EntityKind::Item,
            EntData::Orb { .. } => EntityKind::ExperienceOrb,
            EntData::Arrow { spectral, .. } => {
                if *spectral { EntityKind::SpectralArrow } else { EntityKind::Arrow }
            }
            EntData::Trident { .. } => EntityKind::Trident,
            EntData::Throwable { kind, .. } => kind.kind(),
            EntData::Tnt { .. } => EntityKind::Tnt,
            EntData::FallingBlock { .. } => EntityKind::FallingBlock,
            EntData::Firework { .. } => EntityKind::Firework,
            EntData::AreaCloud { .. } => EntityKind::AreaEffectCloud,
            EntData::MinecartTnt { .. } => EntityKind::TntMinecart,
            EntData::Boat(boat) => EntityKind::Boat(boat.type_id),
            EntData::Minecart(cart) => EntityKind::Minecart(cart.type_id),
            EntData::ArmorStand { .. } => EntityKind::ArmorStand,
            EntData::LeashKnot { .. } => EntityKind::LeashKnot,
            EntData::Dragon(_) => EntityKind::EnderDragon,
            EntData::Crystal(_) => EntityKind::EndCrystal,
            EntData::DragonFireball { .. } => EntityKind::DragonFireball,
            EntData::SmallFireball { .. } => EntityKind::SmallFireball,
            EntData::LargeFireball { .. } => EntityKind::LargeFireball,
            EntData::EvokerFangs { .. } => EntityKind::EvokerFangs,
            EntData::ShulkerBullet { .. } => EntityKind::ShulkerBullet,
            EntData::WitherSkull { .. } => EntityKind::WitherSkull,
            EntData::FishingBobber { .. } => EntityKind::FishingBobber,
            EntData::ItemFrame { glow, .. } => {
                if *glow { EntityKind::GlowItemFrame } else { EntityKind::ItemFrame }
            }
            EntData::Painting { .. } => EntityKind::Painting,
            EntData::Cushion { .. } => EntityKind::Cushion,
            EntData::Mannequin(_) => EntityKind::Mannequin,
            EntData::Lightning { .. } => EntityKind::Lightning,
            EntData::LlamaSpit { .. } => EntityKind::LlamaSpit,
            EntData::Marker => EntityKind::Marker,
            EntData::OminousItemSpawner { .. } => EntityKind::OminousItemSpawner,
            EntData::EyeOfEnder { .. } => EntityKind::EyeOfEnder,
            EntData::Interaction { .. } => EntityKind::Interaction,
            EntData::Display { kind, .. } => match &**kind {
                DisplayKind::Block(_) => EntityKind::BlockDisplay,
                DisplayKind::Item(..) => EntityKind::ItemDisplay,
                DisplayKind::Text { .. } => EntityKind::TextDisplay,
            },
            EntData::Mob(mob) => EntityKind::Mob(mob.type_id()),
        }
    }
}

/// The per-kind payload of a display entity (`Display.BlockDisplay` /
/// `ItemDisplay` / `TextDisplay`).
#[derive(Clone, Debug)]
pub enum DisplayKind {
    /// `BlockDisplay`: `DATA_BLOCK_STATE_ID(23)`, default air.
    Block(mc_data::block::BlockState),
    /// `ItemDisplay`: `DATA_ITEM_STACK_ID(23)` + `DATA_ITEM_DISPLAY_ID(24)`
    /// (`ItemDisplayContext` id, default NONE).
    Item(Option<ItemStack>, u8),
    /// `TextDisplay`: `DATA_TEXT_ID(23)`, `DATA_LINE_WIDTH_ID(24)`,
    /// `DATA_BACKGROUND_COLOR_ID(25)`, `DATA_TEXT_OPACITY_ID(26)`,
    /// `DATA_STYLE_FLAGS_ID(27)`.
    Text {
        text: Option<mc_protocol::Text>,
        line_width: i32,
        background: i32,
        text_opacity: i8,
        style_flags: i8,
    },
}

/// `FishingHook.FishHookState` (`FishingHook`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FishHookState {
    /// In flight, not yet in water and not hooked.
    Flying,
    /// Hooked into an entity: the bobber is pinned to it each tick.
    HookedInEntity,
    /// Floating in water: the bobbing/force math and the fishing cycle.
    Bobbing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrowableKind {
    Snowball,
    Egg,
    EnderPearl,
    /// `ThrownSplashPotion` — the impact splashes its effects over the
    /// `inflate(4, 2, 4)` box (`ThrownSplashPotion.onHitAsPotion`).
    ThrownPotion,
    /// `ThrownLingeringPotion` — the impact leaves an `AreaEffectCloud`
    /// (`ThrownLingeringPotion.onHitAsPotion`, `ThrownLingeringPotion`).
    LingeringPotion,
    ThrownExpBottle,
    WindCharge,
    /// `BreezeWindCharge` (`BreezeWindCharge`) — the breeze's shot:
    /// power-3.0 knockback-only burst (`BREEZE_WIND_CHARGE_RADIUS`).
    BreezeWindCharge,
    /// `IceBall` (26.4) — the frostbite's thrown ice ball: speed-scaled
    /// damage (`ceil(1.3 * |velocity|)`, public 26.4 specs) plus knockback.
    IceBall,
}

impl ThrowableKind {
    pub fn kind(self) -> EntityKind {
        match self {
            ThrowableKind::Snowball => EntityKind::Snowball,
            ThrowableKind::Egg => EntityKind::Egg,
            ThrowableKind::EnderPearl => EntityKind::EnderPearl,
            ThrowableKind::ThrownPotion => EntityKind::ThrownPotion,
            ThrowableKind::LingeringPotion => EntityKind::LingeringPotion,
            ThrowableKind::ThrownExpBottle => EntityKind::ThrownExpBottle,
            ThrowableKind::WindCharge => EntityKind::WindCharge,
            ThrowableKind::BreezeWindCharge => EntityKind::BreezeWindCharge,
            ThrowableKind::IceBall => EntityKind::IceBall,
        }
    }
}

/// `AbstractHurtingProjectile.INITAL_ACCELERATION_POWER` (`AbstractHurtingProjectile`).
pub const INITIAL_ACCELERATION_POWER: f64 = 0.1;
impl EntData {
    /// `instanceof LivingEntity` on the server: mobs and armor stands, the two living kinds in the
    /// store. Living entities get `SteppedInterpolationTracker` (`LivingEntity` →
    /// `SteppedInterpolationHandler.create`); everything else keeps the `NO_OP` tracker.
    pub fn is_living(&self) -> bool {
        matches!(self, EntData::Mob(_) | EntData::ArmorStand { .. })
    }

    /// The shared `AbstractMinecart` state of either cart representation —
    /// `Minecart` and the `MinecartTnt` that carries the very same synched
    /// ids 8-12 (`MinecartTNT extends AbstractMinecart`, `MinecartTNT`).
    /// `None` for everything else, so a caller that needs the cart fields
    /// cannot silently miss one of the two variants.
    pub fn minecart(&self) -> Option<&crate::entity::vehicle::MinecartData> {
        match self {
            EntData::Minecart(cart) => Some(cart),
            EntData::MinecartTnt { cart, .. } => Some(cart),
            _ => None,
        }
    }

    /// [`Self::minecart`] for the write paths (hurt/shake, display block).
    pub fn minecart_mut(&mut self) -> Option<&mut crate::entity::vehicle::MinecartData> {
        match self {
            EntData::Minecart(cart) => Some(cart),
            EntData::MinecartTnt { cart, .. } => Some(cart),
            _ => None,
        }
    }
}

/// One entry in a vehicle's persisted `Passengers` order. A live rider whose
/// UUID insert was refused remains attached in vanilla, but the port cannot put
/// a second copy of that UUID in its store; its original compound is retained
/// here and written back by `entity_tree_to_nbt` (`Entity`).
pub enum PassengerSave {
    Live(i32),
    Raw(mc_nbt::Compound),
}

/// One non-player entity — `Entity` position/velocity/water state +
/// kind payload + spawn packet cache.
pub struct NonPlayerEntity {
    pub eid: i32,
    pub uuid: Uuid,
    pub kind: EntityKind,
    pub data: EntData,
    /// `Entity.random` (`Entity` — `protected final RandomSource
    /// random = RandomSource.create()`), the per-entity stream every
    /// `this.random`/`getRandom()` draw of the entity runs off. Vanilla seeds
    /// it from entropy (`RandomSource.create()`), so two runs diverge; the
    /// port seeds it deterministically from the server base seed and the eid
    /// (`GameRng::stream(rng_base, eid)`) so a seeded server — and every
    /// testkit run — replays identically under load. Not saved: vanilla does
    /// not persist it either, so a reloaded entity re-seeds from its new eid.
    pub random: mc_random::GameRng,
    pub pos: Vec3,
    pub vel: Vec3,
    /// The `Server::levels` index this entity lives in (mirrors
    /// `TrackedEntity.level`; `Entity.level` analogue).
    pub level: beichen_world::LevelId,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub owner: Option<i32>,
    /// Persistent projectile owner UUID (`Owner` NBT), used to resolve owners
    /// across chunk loads or dimensions when runtime `owner` EID is absent.
    /// Boxed (16 B inline) so non-projectiles only pay one pointer.
    pub owner_uuid: Option<Box<uuid::Uuid>>,
    /// `Projectile.leftOwner` (`Projectile`): once the projectile has
    /// left its owner's box, the owner can be hit by it. Transient (not saved).
    pub left_owner: bool,
    /// `Projectile.lastDeflectedBy` (`Projectile`): the entity that last deflected this
    /// projectile. `hitTargetOrDeflectSelf` (`Projectile`) skips the deflection
    /// (sound and REVERSE) while the same deflector still overlaps it. Transient (not saved).
    pub last_deflected_by: Option<i32>,
    /// `AbstractHurtingProjectile.accelerationPower` (`AbstractHurtingProjectile`): the
    /// fireball's push along its motion (`applyInertia`). A breeze deflection halves it and
    /// a player's attack resets it (`onDeflection`). Only the fireball kinds read it; saved
    /// as `acceleration_power`. Transient on the entity, persisted through `LoadedEntity`.
    pub acceleration_power: f64,
    /// `Entity.passengers` — the riders on this entity, in seat order
    /// (`Entity`; the default `canAddPassenger` allows one).
    /// Maintained by `gameplay::passengers::{mount, dismount}`.
    pub passengers: Vec<i32>,
    /// Loaded passenger order, including raw subtrees refused by the UUID
    /// gate. Empty for freshly spawned vehicles; serialization appends any
    /// passengers mounted later.
    pub passenger_save_order: Vec<PassengerSave>,
    /// `Entity.vehicle` — the entity this one rides (`None` = on foot).
    /// The reverse of the vehicle's `passengers` entry, mirrored so
    /// `gameplay::passengers::vehicle_of`/`dismount` stay O(1).
    pub vehicle: Option<i32>,
    /// Queued `EntityDataItem`s for the next `sendChanges` pass.
    pub meta_dirty: Vec<EntityDataItem>,
    /// Full metadata snapshot function tag — rebuilt on change.
    pub meta_rev: u64,
    pub removed: bool,
    /// `spawn_data` int carried in the `add_entity` packet.
    pub spawn_data: i32,
    /// `Entity.tickCount` — incremented once per tick.
    pub tick_count: i32,
    /// `Entity.remainingFireTicks` (`Entity`).
    pub remaining_fire_ticks: i32,
    /// The on-fire bit (bit 0) of the base shared-flags byte last queued to the
    /// trackers. `Entity.setSharedFlagOnFire` (`Entity`) re-sends
    /// index 0 only when the bit changes, so `mobs::sync_on_fire_flag` compares
    /// against this.
    pub fire_bit_sent: bool,
    /// `Entity.ticksFrozen` (`Entity`; NBT `TicksFrozen`,
    /// `Entity`) — the powder-snow freeze buildup
    /// (`InsideBlockEffectType.FREEZE`, `InsideBlockEffectType`).
    pub ticks_frozen: i32,
    /// `Entity.isInPowderSnow` (`Entity`) — set by the
    /// `PowderSnowBlock.entityInside` scan of this tick, consumed by the
    /// `LivingEntity.aiStep` freezing section (`LivingEntity`).
    pub is_in_powder_snow: bool,
    /// `Entity.stuckSpeedMultiplier` (`Entity`) — set by
    /// `makeStuckInBlock` (`Entity`) and consumed by the
    /// next `Entity.move` (`Entity`).
    pub stuck_speed_multiplier: mc_data::math::Vec3,
    /// `Entity.firstTick` — `isInLava` is false on the first tick
    /// (`Entity`).
    pub first_tick: bool,
    /// `Entity.finalMovementsThisTick` of an item: the last moved tick's segment `(from, to)` with its original request
    /// (`Entity.Movement`, `Entity`), replayed by a resting skip (`ItemEntity`,
    /// `applyEffectsFromBlocksForLastMovements`). `None` until the first move.
    /// Boxed (80 B inline): only a moving item ever sets it, so the other kinds pay one pointer.
    pub item_last_move: Option<Box<(Vec3, Vec3, Option<Vec3>)>>,
    /// `Entity.lastKnownSpeed` / `lastKnownPosition`
    /// (`Entity`) — the per-tick position delta
    /// `computeSpeed` records at the top of `Entity.baseTick`
    /// (`Entity`). `KineticWeapon.getMotion`
    /// (`KineticWeapon`) reads it for the spear charge's speed
    /// gates; `None` until the entity's first tick.
    pub last_known_speed: Vec3,
    pub last_known_position: Option<Vec3>,
    /// `LivingEntity.recentKineticEnemies` (`LivingEntity`) for a
    /// mob that charges a spear: eid → the game tick it was last stabbed.
    /// Boxed (8 B instead of 48 B inline) since almost no entity charges a spear.
    pub recent_kinetic_enemies: Option<Box<std::collections::HashMap<i32, i64>>>,
    /// `Entity.fallDistance` (`double`, `Entity`;
    /// `Entity.causeFallDamage` / minecart TNT).
    pub fall_distance: f64,
    /// `Entity.moveDist`/`nextStep` (`Entity`) — the
    /// `GameEvent.STEP` emission cadence (`applyMovementEmissionAndPlaySound`,
    /// ).
    pub step: beichen_world::game_event::StepTracker,
    /// `LivingEntity.skipDropExperience`/`wasExperienceConsumed`
    /// (`LivingEntity`, gate).
    pub experience_consumed: bool,
    /// `Entity.customName` (`Entity`; NBT `CustomName`) — the
    /// loaded/assigned name, re-saved verbatim.
    /// Boxed (Text is 432 B inline): almost no entity is named, so the other ones pay one pointer.
    pub custom_name: Option<Box<mc_protocol::Text>>,
    /// `Entity.customNameVisible` (NBT `CustomNameVisible`).
    pub custom_name_visible: bool,
    /// `Entity.silent` (NBT `Silent`).
    pub silent: bool,
    /// `Entity.noGravity` (NBT `NoGravity`).
    pub no_gravity: bool,
    /// `Entity.hasGlowingTag` (NBT `Glowing`).
    pub glowing: bool,
    /// Paper `LivingEntity#setCollidable`: opt out of entity pushing only.
    /// Runtime-only (the Bukkit property is not a vanilla saved field).
    pub collidable: bool,
    /// `Entity.permanentlyInvulnerable` (NBT `Invulnerable`, `Entity`).
    pub permanently_invulnerable: bool,
    /// `Entity.invulnerableTime` (`Entity`): the temporary window
    /// (NBT `invulnerable_time`, written only while > 0, `Entity`).
    /// Counted down by `commonTick` (`Entity`). `isInvulnerable()` is
    /// `permanently_invulnerable || invulnerable_time > 0` (`Entity`).
    pub invulnerable_time: i32,
    /// `Entity.portalCooldown` (NBT `PortalCooldown`).
    pub portal_cooldown: i32,
    /// `Entity.portalProcess` (`PortalProcessor`) — the portal this
    /// entity is standing in, exactly as `Player.portal_process` holds it for
    /// a player. Transient, like vanilla's (`PortalProcessor` is not saved;
    /// `Entity.restoreFrom` copies it across a dimension change, which the
    /// cross-level move op does).
    pub portal_process: Option<crate::PortalProcess>,
    /// `Entity.tags` (`Entity` `Tags` scoreboard tags).
    pub tags: Vec<String>,
    /// `BlockAttachedEntity.checkInterval` (`BlockAttachedEntity`)
    /// — the 100-tick `survives` audit (fence knots).
    pub check_interval: i32,
}

/// `Entity` `DATA_SHARED_FLAGS` (id 0) for a mob: bit 0 on fire
/// (`Entity`), bit 5 `INVISIBILITY`, bit 6 `GLOWING`
/// (`LivingEntity`).
///
/// Two `contains_key` probes instead of a walk over every active effect with a
/// `from_id` + name match per entry: this runs for every mob on every metadata
/// flush, and the map is usually empty.
#[inline]
fn mob_shared_flags(
    on_fire: bool,
    effects: &mc_rules::effects::EffectMap,
) -> i8 {
    let mut flags = if on_fire { 1i8 } else { 0 };
    if !effects.is_empty() {
        if effects.contains_key(&crate::shared_flags::INVISIBILITY_EFFECT_ID) {
            flags |= crate::shared_flags::INVISIBLE as i8;
        }
        if effects.contains_key(&crate::shared_flags::GLOWING_EFFECT_ID) {
            flags |= crate::shared_flags::GLOWING as i8;
        }
    }
    flags
}

/// Metadata sink for [`NonPlayerEntity::emit_meta`]. Every emit site keeps its
/// `out.push(EntityDataItem::new(index, value))` form; the sink decides whether
/// the item is kept:
///
/// - [`MetaOut::collecting`] keeps everything — the whole snapshot
///   ([`NonPlayerEntity::full_meta`]).
/// - [`MetaOut::at`] keeps one wire index — a per-tick change guard reads a
///   single slot ([`NonPlayerEntity::meta_value_at`]) without building the
///   `full_meta` vector (the villager unhappy counter, the wither's head
///   targets, the panda counters and the living-health writer all do this).
pub enum MetaOut {
    /// Every slot, in emit order — [`NonPlayerEntity::full_meta`].
    All(Vec<EntityDataItem>),
    /// One wire index and at most one item — [`NonPlayerEntity::meta_value_at`].
    /// No vector: a per-tick change guard must not allocate a snapshot (and
    /// when the entity has no such slot the sink stays empty).
    One(u8, Option<EntityDataItem>),
}

impl MetaOut {
    pub fn collecting() -> Self {
        Self::All(Vec::new())
    }

    fn at(index: u8) -> Self {
        Self::One(index, None)
    }

    /// The emit sites' `Vec::push`: a single-index sink drops every other wire
    /// slot.
    pub fn push(&mut self, item: EntityDataItem) {
        match self {
            Self::All(items) => items.push(item),
            Self::One(index, slot) => {
                if *index == item.index {
                    *slot = Some(item);
                }
            }
        }
    }

    /// `out[slot] = …` in the base-flag overwrite sites: replaces the item with
    /// the same wire index (or appends it when the sink filtered the base
    /// snapshot's copy out).
    pub fn replace(&mut self, item: EntityDataItem) {
        match self {
            Self::All(items) => {
                match items.iter_mut().find(|it| it.index == item.index) {
                    Some(slot) => *slot = item,
                    None => items.push(item),
                }
            }
            Self::One(index, slot) => {
                if *index == item.index {
                    *slot = Some(item);
                }
            }
        }
    }

    /// The collected list, for the debug layout guard.
    fn items(&self) -> &[EntityDataItem] {
        match self {
            Self::All(items) => items,
            Self::One(_, Some(item)) => std::slice::from_ref(item),
            Self::One(_, None) => &[],
        }
    }

    pub fn into_items(self) -> Vec<EntityDataItem> {
        match self {
            Self::All(items) => items,
            Self::One(_, item) => item.into_iter().collect(),
        }
    }

    fn into_item(self) -> Option<EntityDataItem> {
        match self {
            Self::One(_, item) => item,
            Self::All(_) => unreachable!("into_item on a collecting sink"),
        }
    }
}

impl NonPlayerEntity {
    /// Records an item's `finalMovementsThisTick` segment ([`Self::item_last_move`]). The box is
    /// allocated on the first move and rewritten in place afterwards: a moving item calls this every
    /// tick, so a fresh `Box` each time would be per-tick allocation churn.
    pub fn record_item_move(&mut self, segment: (Vec3, Vec3, Option<Vec3>)) {
        match self.item_last_move.as_deref_mut() {
            Some(slot) => *slot = segment,
            None => self.item_last_move = Some(Box::new(segment)),
        }
    }

    /// `Entity.isInvulnerable()` (`Entity`): the permanent flag, or a live
    /// temporary window (`invulnerable_time > 0`).
    pub fn is_invulnerable(&self) -> bool {
        self.permanently_invulnerable || self.invulnerable_time > 0
    }

    /// `Projectile.getOwner()` (`Projectile`), the owner `VibrationInfo.getProjectileOwner` reads
    /// (`VibrationInfo`). `None` for every entity that is not a `Projectile`, including the
    /// ones that also carry an owner (`EvokerFangs`, `AreaEffectCloud`, TNT).
    pub fn projectile_owner(&self) -> Option<i32> {
        match &self.data {
            EntData::Arrow { .. }
            | EntData::Trident { .. }
            | EntData::Throwable { .. }
            | EntData::Firework { .. }
            | EntData::DragonFireball { .. }
            | EntData::SmallFireball { .. }
            | EntData::LargeFireball { .. }
            | EntData::ShulkerBullet { .. }
            | EntData::WitherSkull { .. }
            | EntData::LlamaSpit { .. }
            | EntData::FishingBobber { .. } => self.owner,
            _ => None,
        }
    }

    /// `AbstractHurtingProjectile` is the only entity family whose
    /// `ServerEntity` motion packet travels with a power value
    /// (`ServerEntity`). For that family the value is
    /// `accelerationPower` — the field lives on the entity for the fireball
    /// kinds and inside `Throwable.accel` for the wind charges, which
    /// `AbstractWindCharge` builds at `0.0` (`AbstractWindCharge`)
    /// and a deflection raises. `None` = no `ClientboundProjectilePowerPacket`.
    pub fn hurting_projectile_power(&self) -> Option<f64> {
        match &self.data {
            EntData::DragonFireball { .. }
            | EntData::SmallFireball { .. }
            | EntData::LargeFireball { .. }
            | EntData::WitherSkull { .. } => Some(self.acceleration_power),
            EntData::Throwable {
                kind: ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge,
                accel,
                ..
            } => Some(*accel),
            _ => None,
        }
    }

    /// Wire position (`Entity.position()` = feet): physics center minus the
    /// entity's real vertical half extent. A mob's live box is its own
    /// `MobData::dims()` (babies scale, slime sizes, `HappyGhast.BABY_SCALE`,
    /// `Turtle.BABY_SCALE`), so the registry default would be wrong for every
    /// non-default box.
    pub fn feet_pos(&self) -> Vec3 {
        let half_y = match &self.data {
            EntData::Mob(mob) => f64::from(mob.dims().1) / 2.0,
            _ => mc_physics::Kinematics::default_half_extents(self.kind.type_name()).y,
        };
        // A minecart move keeps its authoritative feet Y beside the center
        // (`MinecartData::feet_y`): deriving it as `center - half` loses
        // the low bit when the center crosses a binade. Only trust it while
        // the center still is that feet Y re-centered, so a write that
        // bypassed the minecart paths (teleport, spawn) falls back to the
        // derived feet instead of a stale value.
        let feet_y = self
            .data
            .minecart()
            .and_then(|cart| cart.feet_y)
            .filter(|feet_y| feet_y + half_y == self.pos.y)
            .unwrap_or(self.pos.y - half_y);
        Vec3::new(self.pos.x, feet_y, self.pos.z)
    }

    /// The inverse of [`Self::feet_pos`]: the store's physics CENTER for an
    /// `Entity.position()` (feet) value. `Entity.teleportSetPosition` writes
    /// the entity position (`Entity`), which the store keeps
    /// centred.
    pub fn feet_to_center(&self, feet: Vec3) -> Vec3 {
        let half_y = match &self.data {
            EntData::Mob(mob) => f64::from(mob.dims().1) / 2.0,
            _ => mc_physics::Kinematics::default_half_extents(self.kind.type_name()).y,
        };
        Vec3::new(feet.x, feet.y + half_y, feet.z)
    }

    /// `ServerEntity.trackedDataValues` (`ServerEntity`):
    /// the pairing packet carries `SynchedEntityData.getNonDefaultValues()`,
    /// so only slots whose current value differs from the one
    /// `defineSynchedData` registered leave the server — base `Entity` slots
    /// 0-7 and every type accessor alike ([`crate::entity::meta_defaults::is_default`]).
    pub fn pairing_meta(&self) -> Vec<EntityDataItem> {
        self.full_meta()
            .into_iter()
            .filter(|item| !crate::entity::meta_defaults::is_default(self.kind.type_name(), item))
            .collect()
    }

    /// The slots a JUST-CREATED entity carries DIRTY (`SynchedEntityData
    /// .isDirty()`, `SynchedEntityData`): what the entity's
    /// first `sendChanges` re-sends as `set_entity_data` right after the
    /// pairing bundle (`ServerEntity` →
    /// `packDirty`, `SynchedEntityData`).
    ///
    /// Every value a constructor, `finalizeSpawn` or `Entity.load` writes goes
    /// through a synched setter, and `SynchedEntityData.set` marks the slot
    /// dirty only when the value differs from the one the item already holds
    /// (`SynchedEntityData`) — so for a fresh entity the dirty set
    /// is the non-default set [`Self::pairing_meta`] reports, with one
    /// exception: the shared-flags slot 0. `Entity.load` writes
    /// `remainingFireTicks` straight to the field (`Entity`) and
    /// `baseTick` raises the on-fire bit later (`Entity`), so a
    /// restored burning entity pairs with flags `0x01` but does not dirty the
    /// slot; that bit leaves through `mobs::sync_on_fire_flag` when it
    /// changes.
    pub fn spawn_dirty_meta(&self) -> Vec<EntityDataItem> {
        self.pairing_meta().into_iter().filter(|item| item.index != 0).collect()
    }

    /// Metadata index layout per type (26.3 `EntityDataSerializers` ids in
    /// each entity class file; base `Entity` ids 0-7 shared).
    pub fn full_meta(&self) -> Vec<EntityDataItem> {
        let mut out = MetaOut::collecting();
        self.emit_meta(&mut out);
        out.into_items()
    }

    /// The value wire index `index` carries right now, as [`Self::full_meta`]
    /// builds it — the client's view of that slot. `None` when the entity's
    /// class chain has no such slot.
    ///
    /// Builds only the wanted slot: the change guards that read one index per
    /// tick ([`Self::push_meta_if_changed`] callers) never materialize the
    /// whole `full_meta` vector.
    pub fn meta_value_at(&self, index: u8) -> Option<EntityDataValue> {
        let mut out = MetaOut::at(index);
        self.emit_meta(&mut out);
        out.into_item().map(|item| item.value)
    }

    /// The emit side of [`Self::full_meta`] / [`Self::meta_value_at`].
    fn emit_meta(&self, out: &mut MetaOut) {
        base_meta(self, out);
        match &self.data {
            EntData::Item { stack, .. } => {
                // `ItemEntity`: SLOT(8) (`ItemEntity`).
                out.push(EntityDataItem::new(8, EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(stack.clone())))));
            }
            EntData::Orb { value, .. } => {
                // `ExperienceOrb`: VALUE(8) (`ExperienceOrb`).
                out.push(EntityDataItem::new(8, EntityDataValue::Int(*value)));
            }
            EntData::Arrow { crit, pierce, potion, in_ground, .. } => {
                // `AbstractArrow`: FLAGS(8:byte), PIERCE_LEVEL(9:byte),
                // IN_GROUND(10:bool); `Arrow`: COLOR(11:int)
                // (`AbstractArrow`, `Arrow` — the old
                // COLOR(10) skipped IN_GROUND and crashed 26.2 clients with
                // Boolean-vs-Int at index 10). COLOR = potion color or -1
                // (`Arrow.updateColor`: EMPTY → NO_EFFECT_COLOR).
                // IN_GROUND is STORED entity data (`AbstractArrow`
                // default, `setInGround` writer, read by the
                // client's stuck-arrow pose), not a constant: a stuck arrow
                // re-paired after its landing must carry `true`, exactly like
                // the trident arm below.
                let flags: i8 = if *crit { 1 } else { 0 };
                out.push(EntityDataItem::new(8, EntityDataValue::Byte(flags)));
                out.push(EntityDataItem::new(9, EntityDataValue::Byte(*pierce as i8)));
                out.push(EntityDataItem::new(10, EntityDataValue::Boolean(*in_ground)));
                if !matches!(self.kind, EntityKind::SpectralArrow) {
                    out.push(EntityDataItem::new(11, EntityDataValue::Int(arrow_color(potion.as_deref()))));
                }
            }
            EntData::Trident { loyalty, in_ground, stack, .. } => {
                // `AbstractArrow`: FLAGS(8), PIERCE(9), IN_GROUND(10);
                // `ThrownTrident`: LOYALTY(11:byte), FOIL(12:bool)
                // (`ThrownTrident`) — ids 9/10 are NOT
                // loyalty/foil. FOIL is `ItemStack.hasFoil` of the thrown stack.
                out.push(EntityDataItem::new(8, EntityDataValue::Byte(0)));
                out.push(EntityDataItem::new(9, EntityDataValue::Byte(0)));
                out.push(EntityDataItem::new(10, EntityDataValue::Boolean(*in_ground)));
                out.push(EntityDataItem::new(11, EntityDataValue::Byte(*loyalty as i8)));
                out.push(EntityDataItem::new(12, EntityDataValue::Boolean(stack_has_foil(stack))));
            }
            EntData::Throwable { kind, stack, .. } => {
                // `ThrowableItemProjectile` (`ThrowableItemProjectile`; the
                // snowball, egg, pearl, potion and bottle extend it): ITEM(8), the
                // thrown stack that drives the client model and splash contents.
                // Wind charges extend `AbstractWindCharge` → `AbstractHurtingProjectile`
                // (`WindCharge`, `AbstractWindCharge`,
                // `BreezeWindCharge`), whose `defineSynchedData` is empty
                // (`AbstractHurtingProjectile`): nothing is sent for them.
                match kind {
                    ThrowableKind::WindCharge | ThrowableKind::BreezeWindCharge => {}
                    _ => out.push(EntityDataItem::new(
                        8,
                        EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(stack.clone()))),
                    )),
                }
            }
            EntData::Tnt { fuse, .. } => {
                // `PrimedTnt`: FUSE(8:int) + BLOCK_STATE(9:blockstate)
                // (`PrimedTnt`; default TNT state).
                out.push(EntityDataItem::new(8, EntityDataValue::Int(*fuse)));
                let tnt = mc_data::block::Block::from_name("minecraft:tnt")
                    .map(|b| b.default_state())
                    .unwrap_or(mc_data::block::BlockState::AIR);
                out.push(EntityDataItem::new(9, EntityDataValue::BlockState(tnt)));
            }
            EntData::FallingBlock { state, .. } => {
                // `FallingBlockEntity`: START_POS(8:BlockPos), its only
                // synched field (`FallingBlockEntity`). Index 9
                // is out of range on the client (`SynchedEntityData.assignValues`
                // throws and the client disconnects).
                let bp = mc_data::math::BlockPos {
                    x: self.pos.x.floor() as i32,
                    y: self.pos.y.floor() as i32,
                    z: self.pos.z.floor() as i32,
                };
                out.push(EntityDataItem::new(8, EntityDataValue::BlockPos(bp)));
                let _ = state;
            }
            EntData::Firework { stack, attached, shot_at_angle, .. } => {
                // `FireworkRocketEntity`: DATA_ID(8:ItemStack),
                // DATA_ATTACHED(9:OptionalInt), SHOT_AT_ANGLE(10:bool).
                out.push(EntityDataItem::new(
                    8,
                    EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(stack.clone()))),
                ));
                out.push(EntityDataItem::new(
                    9,
                    EntityDataValue::OptionalUnsignedInt(attached.map(|id| id as u32)),
                ));
                out.push(EntityDataItem::new(10, EntityDataValue::Boolean(*shot_at_angle)));
            }
            EntData::AreaCloud { radius, waiting, effects, custom_particle, .. } => {
                // `AreaEffectCloud`: RADIUS(8:float), WAITING(9:bool),
                // PARTICLE(10:particle) (`AreaEffectCloud`).
                // `updateParticle` (`AreaEffectCloud`) sets PARTICLE to `custom_particle` when set
                // (e.g. `minecraft:dragon_breath` for dragon breath clouds), or `entity_effect` tinted
                // with `ARGB.opaque(potionContents.getColor())`: the visible effects' colour (`PotionContents`),
                // water when there are none.
                out.push(EntityDataItem::new(8, EntityDataValue::Float(*radius)));
                out.push(EntityDataItem::new(9, EntityDataValue::Boolean(*waiting)));
                let particle = match custom_particle {
                    Some(particle) => (**particle).clone(),
                    None => {
                        let colour = mc_rules::effects::color_optional(effects.iter()).unwrap_or(mc_rules::consumables::WATER_COLOR);
                        mc_protocol::metadata::ParticleOptions::named(
                            "minecraft:entity_effect",
                            mc_protocol::metadata::ParticleData::Color((colour as u32 | 0xFF00_0000) as i32),
                        )
                    }
                };
                out.push(EntityDataItem::new(
                    10,
                    EntityDataValue::Particle(particle),
                ));
            }
            EntData::MinecartTnt { cart, .. } => {
                // `MinecartTNT` adds no synched data to `AbstractMinecart`
                // (`MinecartTNT`), so its 8-12 are the shared
                // `VehicleEntity` hurt triple (8-10, `VehicleEntity`)
                // and `AbstractMinecart`'s display block/offset (11-12,
                // `AbstractMinecart`): the same emit every cart uses.
                cart.metadata(out);
            }
            EntData::LeashKnot { .. } => {
                // `LeashFenceKnotEntity.defineSynchedData` is empty
                // (`LeashFenceKnotEntity`) — base flags only.
            }
            EntData::Cushion { color, .. } => {
                // `Cushion.defineSynchedData` (`Cushion`): DATA_COLOR(8)
                // as the `DYE_COLOR` serializer (`entity_data.json`, serializer 43).
                out.push(EntityDataItem::new(8, EntityDataValue::DyeColor(*color as i32)));
            }
            EntData::FishingBobber { hooked_in, biting, .. } => {
                // `FishingHook.defineSynchedData` (`FishingHook`):
                // DATA_HOOKED_ENTITY(8:int) = eid + 1 (0 = none),
                // DATA_BITING(9:bool). `Entity` owns 0-7.
                out.push(EntityDataItem::new(
                    8,
                    EntityDataValue::Int(hooked_in.map(|e| e + 1).unwrap_or(0)),
                ));
                out.push(EntityDataItem::new(9, EntityDataValue::Boolean(*biting)));
            }
            EntData::ItemFrame { glow: _, block_pos: _, facing, item, rotation, invisible, .. } => {
                // `HangingEntity.DATA_DIRECTION`(8) +
                // `ItemFrame.DATA_ITEM`(9) + `DATA_ROTATION`(10)
                // (`HangingEntity`, `ItemFrame`).
                // `Invisible` rides the base shared-flags byte (bit 5).
                if *invisible {
                    out.replace(EntityDataItem::new(
                        0,
                        EntityDataValue::Byte(crate::shared_flags::INVISIBLE as i8),
                    ));
                }
                out.push(EntityDataItem::new(8, EntityDataValue::Direction(Direction(*facing))));
                out.push(EntityDataItem::new(
                    9,
                    EntityDataValue::ItemStack(mc_protocol::item::Slot(item.clone())),
                ));
                out.push(EntityDataItem::new(10, EntityDataValue::Int(*rotation)));
            }
            EntData::Marker => {
                // `Marker.defineSynchedData` is empty (`Marker`):
                // the base `Entity` snapshot is the whole wire state (and a
                // marker is never sent at all — tracking range 0).
            }
            EntData::Display {
                kind,
                translation,
                scale,
                right_rotation,
                left_rotation,
                billboard,
                brightness,
                view_range,
                shadow_radius,
                shadow_strength,
                width,
                height,
                glow_color,
                pos_rot_interpolation_duration,
                interpolation_start,
                interpolation_duration,
            } => {
                // Wire ids are the `SynchedEntityData.defineId` declarations in order
                // (`Display`; `defineSynchedData`, `Display`,
                // only sets their defaults): 8 start-interpolation delay, 9 interpolation
                // duration, 10 pos/rot (teleport) duration, 11 translation, 12 scale,
                // 13 left rotation, 14 right rotation, 15 billboard, 16 brightness,
                // 17 view range, 18 shadow radius, 19 shadow strength, 20 width,
                // 21 height, 22 glow colour; the subclass payload follows at 23..
                // (Block 1 field, Item 2, Text 5).
                out.push(EntityDataItem::new(8, EntityDataValue::Int(*interpolation_start)));
                out.push(EntityDataItem::new(9, EntityDataValue::Int(*interpolation_duration)));
                out.push(EntityDataItem::new(10, EntityDataValue::Int(*pos_rot_interpolation_duration)));
                out.push(EntityDataItem::new(11, EntityDataValue::Vector3(translation[0], translation[1], translation[2])));
                out.push(EntityDataItem::new(12, EntityDataValue::Vector3(scale[0], scale[1], scale[2])));
                out.push(EntityDataItem::new(13, EntityDataValue::Quaternion(left_rotation[0], left_rotation[1], left_rotation[2], left_rotation[3])));
                out.push(EntityDataItem::new(14, EntityDataValue::Quaternion(right_rotation[0], right_rotation[1], right_rotation[2], right_rotation[3])));
                out.push(EntityDataItem::new(15, EntityDataValue::Byte(*billboard as i8)));
                out.push(EntityDataItem::new(16, EntityDataValue::Int(*brightness)));
                out.push(EntityDataItem::new(17, EntityDataValue::Float(*view_range)));
                out.push(EntityDataItem::new(18, EntityDataValue::Float(*shadow_radius)));
                out.push(EntityDataItem::new(19, EntityDataValue::Float(*shadow_strength)));
                out.push(EntityDataItem::new(20, EntityDataValue::Float(*width)));
                out.push(EntityDataItem::new(21, EntityDataValue::Float(*height)));
                out.push(EntityDataItem::new(22, EntityDataValue::Int(*glow_color)));
                match &**kind {
                    DisplayKind::Block(state) => {
                        out.push(EntityDataItem::new(23, EntityDataValue::BlockState(*state)));
                    }
                    DisplayKind::Item(stack, context) => {
                        out.push(EntityDataItem::new(
                            23,
                            EntityDataValue::ItemStack(mc_protocol::item::Slot(stack.clone())),
                        ));
                        out.push(EntityDataItem::new(24, EntityDataValue::Byte(*context as i8)));
                    }
                    DisplayKind::Text { text, line_width, background, text_opacity, style_flags } => {
                        out.push(EntityDataItem::new(
                            23,
                            EntityDataValue::Component(Box::new(
                                text.clone().unwrap_or_default(),
                            )),
                        ));
                        out.push(EntityDataItem::new(24, EntityDataValue::Int(*line_width)));
                        out.push(EntityDataItem::new(25, EntityDataValue::Int(*background)));
                        out.push(EntityDataItem::new(26, EntityDataValue::Byte(*text_opacity)));
                        out.push(EntityDataItem::new(27, EntityDataValue::Byte(*style_flags)));
                    }
                }
            }
            EntData::Interaction { width, height, response, .. } => {
                // `Interaction.defineSynchedData`: WIDTH(8),
                // HEIGHT(9), RESPONSE(10).
                out.push(EntityDataItem::new(8, EntityDataValue::Float(*width)));
                out.push(EntityDataItem::new(9, EntityDataValue::Float(*height)));
                out.push(EntityDataItem::new(10, EntityDataValue::Boolean(*response)));
            }
            EntData::EyeOfEnder { item, .. } => {
                // `EyeOfEnder.defineSynchedData`:
                // DATA_ITEM_STACK(8:item stack).
                out.push(EntityDataItem::new(
                    8,
                    EntityDataValue::ItemStack(mc_protocol::item::Slot(item.clone())),
                ));
            }
            EntData::OminousItemSpawner { item, .. } => {
                // `OminousItemSpawner.defineSynchedData`
                // (`OminousItemSpawner`): DATA_ITEM(8:item stack).
                out.push(EntityDataItem::new(
                    8,
                    EntityDataValue::ItemStack(mc_protocol::item::Slot(item.clone())),
                ));
            }
            EntData::LlamaSpit { .. } => {
                // `LlamaSpit.defineSynchedData` is empty: the
                // base `Entity` snapshot is the whole wire state.
            }
            EntData::Lightning { .. } => {
                // `LightningBolt.defineSynchedData` is empty:
                // the base `Entity` snapshot is the whole wire state.
            }
            EntData::Painting { facing, variant, .. } => {
                // `Painting.defineSynchedData` (`Painting`):
                // DATA_PAINTING_VARIANT_ID(9) after HangingEntity's
                // DIRECTION(8).
                out.push(EntityDataItem::new(8, EntityDataValue::Direction(Direction(*facing))));
                out.push(EntityDataItem::new(9, EntityDataValue::PaintingVariant(*variant)));
            }
            EntData::Boat(boat) => boat.metadata(out),
            EntData::Minecart(cart) => cart.metadata(out),
            EntData::ArmorStand { invisible, marker, small, show_arms, no_base_plate, health, pose, .. } => {
                // `ArmorStand` synched data: `DATA_CLIENT_FLAGS`(byte) is
                // index 15 — `Entity` owns 0-7 (order: shared flags, air,
                // custom name, custom name visible, silent, no gravity,
                // pose, ticks frozen; `Entity`) and
                // `LivingEntity` 8-14, so the stand's own accessors start at
                // 15 (`ArmorStand`).
                // Client-flag bits (`ArmorStand`): 1 small, 4 show
                // arms, 8 no base plate, 16 marker. `Invisible` is the shared
                // flag only (`ArmorStand`), not a base-plate bit.
                let mut flags: i8 = 0;
                if *small {
                    flags |= 1;
                }
                if *show_arms {
                    flags |= 4;
                }
                if *no_base_plate {
                    flags |= 8;
                }
                if *marker {
                    flags |= 16;
                }
                out.replace(EntityDataItem::new(
                    0,
                    EntityDataValue::Byte(if *invisible {
                        crate::shared_flags::INVISIBLE as i8
                    } else {
                        0
                    }),
                ));
                // `LivingEntity.DATA_HEALTH_ID` (`LivingEntity`, synched
                // index 9): sent for every stand, since its 20.0 max health is not
                // the 1.0 default.
                out.push(EntityDataItem::new(9, EntityDataValue::Float(*health)));
                // Index 5 (no gravity) comes from the base set — the
                // stand's knob is mirrored into `NonPlayerEntity.no_gravity`
                // at spawn (`ArmorStand.setNoGravity` is the base flag).
                out.push(EntityDataItem::new(15, EntityDataValue::Byte(flags)));
                // The six `Rotations` poses, `DATA_HEAD_POSE` 16 … `DATA_RIGHT_LEG_POSE` 21
                // (`ArmorStand`, allocated right after `DATA_CLIENT_FLAGS` by
                // `ClassTreeIdRegistry`: `Entity` 0-7, `LivingEntity` 8-14). `setArmorStandPose`
                // writes all six, so a stand built from NBT `Pose` shows the
                // authored pose on the pairing packet.
                for (slot, rot) in pose.iter().enumerate() {
                    out.push(EntityDataItem::new(
                        16 + slot as u8,
                        EntityDataValue::Rotations(rot[0], rot[1], rot[2]),
                    ));
                }
            }
            EntData::Mob(mob) => {
                // `Entity` shared flags (id 0): bit 0 on fire
                // (`Entity`), bit 5 `setInvisible` from the
                // `INVISIBILITY` effect, bit 6 `isCurrentlyGlowing` from
                // `GLOWING` (`LivingEntity`). Air
                // supply (id 1) comes from the living state; the rest is
                // `LivingEntity`/`Mob`/type-specific data.
                // Two O(1) probes, not a walk over every active effect: this runs
                // for every mob on every metadata flush, and the effect map is
                // usually empty.
                let flags = mob_shared_flags(self.remaining_fire_ticks > 0, &mob.living.effects)
                    | if mob.living.fall_flying { crate::shared_flags::FALL_FLYING as i8 } else { 0 }
                    | if self.glowing { crate::shared_flags::GLOWING as i8 } else { 0 };
                out.replace(EntityDataItem::new(0, EntityDataValue::Byte(flags)));
                out.replace(EntityDataItem::new(1, EntityDataValue::Int(mob.living.air_supply)));
                mob.metadata(out);
            }
            EntData::Dragon(dragon) => {
                // `EnderDragon` defines exactly one synched value, PHASE
                // (`EnderDragon` `defineSynchedData`), at the first
                // accessor index after `LivingEntity` (8-14,
                // `LivingEntity`) and `Mob` (15,
                // `Mob`): wire index 16
                // (`SynchedEntityData.defineId` allocates sequentially per
                // class hierarchy — `ClassTreeIdRegistry`).
                out.push(EntityDataItem::new(16, EntityDataValue::Int(dragon.phase as i32)));
            }
            EntData::Crystal(crystal) => {
                // `EndCrystal`: BEAM_TARGET(8:optional block pos) +
                // SHOW_BOTTOM(9:bool) (`EndCrystal`); base
                // `Entity` owns ids 0-7.
                out.push(EntityDataItem::new(
                    8,
                    EntityDataValue::OptionalBlockPos(crystal.beam_target),
                ));
                out.push(EntityDataItem::new(9, EntityDataValue::Boolean(crystal.show_bottom)));
            }
            EntData::DragonFireball { .. } => {
                // `AbstractHurtingProjectile` defines POWER (only rendered
                // for wither skulls); `DragonFireball` adds nothing — the
                // base `Entity` snapshot is the whole wire state.
            }
            EntData::SmallFireball { .. } => {
                // `Fireball.DATA_ITEM_STACK` (8) = `getDefaultItem()`
                // (`Fireball`): a fire charge.
                if let Some(item) = mc_data::item::Item::from_name("minecraft:fire_charge") {
                    out.push(EntityDataItem::new(
                        8,
                        EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(
                            mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
                        ))),
                    ));
                }
            }
            EntData::LargeFireball { .. } => {
                // `LargeFireball extends Fireball` — same
                // `DATA_ITEM_STACK` (8) = fire charge
                // (`Fireball`).
                if let Some(item) = mc_data::item::Item::from_name("minecraft:fire_charge") {
                    out.push(EntityDataItem::new(
                        8,
                        EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(
                            mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
                        ))),
                    ));
                }
            }
            // `EvokerFangs`/`ShulkerBullet` define no synched data
            // (`EvokerFangs`; `ShulkerBullet` has no
            // `defineSynchedData`), so the base `Entity` snapshot is all.
            // `WitherSkull.DATA_DANGEROUS` (`WitherSkull`) —
            // `Entity` ids end at 7, so it is the first own id (8).
            EntData::WitherSkull { dangerous, .. } => {
                out.push(EntityDataItem::new(8, EntityDataValue::Boolean(*dangerous)));
            }
            EntData::EvokerFangs { .. } | EntData::ShulkerBullet { .. } => {}
            // `Mannequin` — `Avatar` 15/16 + `Mannequin`
            // 17/18/19 (`Mannequin`).
            EntData::Mannequin(m) => m.metadata(out),
        }
        if cfg!(debug_assertions) {
            debug_assert_layout(self.kind.type_name(), out.items());
        }
    }

    /// Drain queued metadata diffs for `sendChanges`.
    pub fn take_dirty_meta(&self) -> Vec<EntityDataItem> {
        // Interior mutation through `&self` isn't possible here; the tick
        // handlers call `push_meta` via `store.get_mut`. This read path is
        // only used by `entity_sync_tick` which holds the store immutably —
        // meta updates flow through `full_meta` rebuilds on change instead.
        // We keep a best-effort queue drained by `get_mut`.
        Vec::new()
    }

    /// Queue a metadata diff item.
    pub fn push_meta(&mut self, item: EntityDataItem) {
        if cfg!(debug_assertions) {
            debug_assert_layout(self.kind.type_name(), std::slice::from_ref(&item));
        }
        self.meta_dirty.push(item);
        self.meta_rev += 1;
    }

    /// `SynchedEntityData.set`'s change guard (`SynchedEntityData`):
    /// the write is only dirty — and only leaves on `set_entity_data` — when
    /// the value differs from the one the client already holds, so a setter
    /// that rewrites the value it already had sends nothing.
    ///
    /// Use it after mutating a field the metadata derives from, in place of a
    /// `push_meta` that would either send a redundant slot (an extra packet
    /// vanilla never sends) or, worse, be forgotten: a stored synched value
    /// that changes with no push is invisible to every client until the entity
    /// is re-paired. Capture the old value with [`Self::meta_value_at`]
    /// **before** the mutation.
    pub fn push_meta_if_changed(&mut self, index: u8, before: Option<EntityDataValue>) {
        let Some(after) = self.meta_value_at(index) else { return };
        if before.as_ref() == Some(&after) {
            return;
        }
        self.push_meta(EntityDataItem::new(index, after));
    }

    /// The whole-snapshot form of the same guard, for a path that replaces
    /// every stored field at once — `Entity.load` behind `/data merge`
    /// (`crates/server/src/command/data_cmds.rs`): `SynchedEntityData.assignValues`
    /// (`SynchedEntityData`) dirties only the slots whose value
    /// changed, so the client sees the merged state without a re-pair. Capture
    /// the snapshot with [`Self::full_meta`] **before** the replacement.
    pub fn push_changed_meta_from(&mut self, before: &[EntityDataItem]) {
        let after = self.full_meta();
        let old: std::collections::BTreeMap<u8, &EntityDataValue> =
            before.iter().map(|item| (item.index, &item.value)).collect();
        for item in after {
            if old.get(&item.index) != Some(&&item.value) {
                self.push_meta(item);
            }
        }
    }

    /// Drain the queued diffs (called by tick code with `&mut`).
    pub fn drain_meta(&mut self) -> Vec<EntityDataItem> {
        std::mem::take(&mut self.meta_dirty)
    }

    /// `drain_meta` as an `Option` for the sync pass (`None` = no diff —
    /// `sendChanges` skips the `set_entity_data` packet).
    pub fn drain_meta_opt(&mut self) -> Option<Vec<EntityDataItem>> {
        let d = std::mem::take(&mut self.meta_dirty);
        if d.is_empty() { None } else { Some(d) }
    }
    /// True when queued metadata diffs await the next `sendChanges` pass
    /// (pre-gate for the sync loop — avoids draining just to check).
    pub fn has_pending_meta(&self) -> bool {
        !self.meta_dirty.is_empty()
    }

    /// `Entity.tickCount` read (`Entity.tickCount` in `Entity.tick`).
    pub fn tick_count(&self) -> i32 {
        self.tick_count
    }

    /// Increment `tickCount` once per tick.
    pub fn bump_tick(&mut self) {
        self.tick_count = self.tick_count.wrapping_add(1);
        // Even NoAI mobs touch the movement-speed instance on their
        // first living tick. Unticked chunk residents keep their supplier.
        if self.tick_count == 1 {
            if let EntData::Mob(mob) = &mut self.data {
                mob.living.attributes.materialize_of(&mc_rules::attributes::MOVEMENT_SPEED);
            }
        }
    }
}

/// The first reason `item` is off the vanilla metadata layout of `type_name`
/// (`crates/data/assets/entity_data.json` via `mc_data::entity_data::layout`):
/// its index must exist in the entity type's class chain and its serializer id
/// must be the one vanilla declares there.
pub(crate) fn layout_violation(type_name: &str, item: &EntityDataItem) -> Option<String> {
    let Some(layout) = mc_data::entity_data::layout(type_name) else {
        return Some(format!("{type_name}: no entity_data layout"));
    };
    let sent = item.value.serializer_id();
    match layout.iter().find(|&&(index, _)| index == item.index) {
        None => Some(format!("{type_name}: index {} is not in its class chain ({:?})", item.index, item.value)),
        Some(&(_, want)) if want != sent => Some(format!(
            "{type_name}: index {} is serializer {want} in vanilla, sent {sent} ({:?})",
            item.index, item.value
        )),
        Some(_) => None,
    }
}

/// Debug builds only: every item of a metadata list must match the vanilla layout;
/// reports all violations at once. Call sites gate on `cfg!(debug_assertions)`, so
/// release never evaluates them.
pub(crate) fn debug_assert_layout(type_name: &str, items: &[EntityDataItem]) {
    let bad: Vec<String> = items.iter().filter_map(|item| layout_violation(type_name, item)).collect();
    assert!(bad.is_empty(), "entity metadata off the vanilla layout:\n  {}", bad.join("\n  "));
}

/// `Entity` base synced data (ids 0-7: shared flags, air, custom name…).
/// The builder in the `Entity` constructor (`Entity`): every
/// entity — players and non-players alike — defines the eight base
/// accessors, and `SynchedEntityData.packAll` sends them all on the initial
/// sync. Only 0/1 used to be sent here; the missing custom-name/silent/
/// no-gravity/pose/ticks-frozen entries made non-player metadata packets
/// shorter than vanilla's, which a real client notices (a client that
/// over-reads one entry can run off the end of the packet). Pairing drops the
/// ones still at these defaults (`meta_defaults::is_default`), so the slots
/// only go out when a real value moved them off it.
fn base_meta(e: &NonPlayerEntity, out: &mut MetaOut) {
    let mut flags: i8 = 0;
    if e.remaining_fire_ticks > 0 {
        flags |= 1;
    }
    if e.glowing {
        flags |= crate::shared_flags::GLOWING as i8;
    }
    out.push(EntityDataItem::new(0, EntityDataValue::Byte(flags)));
    out.push(EntityDataItem::new(1, EntityDataValue::Int(300)));
    out.push(EntityDataItem::new(
        2,
        EntityDataValue::OptionalComponent(e.custom_name.clone()),
    ));
    out.push(EntityDataItem::new(3, EntityDataValue::Boolean(e.custom_name_visible)));
    out.push(EntityDataItem::new(4, EntityDataValue::Boolean(e.silent)));
    out.push(EntityDataItem::new(5, EntityDataValue::Boolean(e.no_gravity)));
    // `DATA_POSE` — [`MobData::pose`] for mobs (the villager's SLEEPING,
    // the warden's behaviour poses), `STANDING` for everything else.
    out.push(EntityDataItem::new(
        6,
        EntityDataValue::Pose(match &e.data {
            EntData::Mob(mob) => mob.pose(),
            _ => 0,
        }),
    ));
    out.push(EntityDataItem::new(7, EntityDataValue::Int(e.ticks_frozen)));
}

/// `ThrownTrident.getLoyaltyFromItem` (`ThrownTrident`): the loyalty level of the
/// thrown stack, which is its `trident_return_acceleration` (`+1` per level, `EnchantmentHelper
/// .getTridentReturnToOwnerAcceleration`), clamped to `0..=127`.
pub fn trident_loyalty_of(stack: &ItemStack) -> u8 {
    match stack.patch.get(mc_data::components::ENCHANTMENTS) {
        Some(mc_protocol::item::DataComponent::Enchantments(list)) => {
            let Some(loyalty_id) = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:loyalty")
            else {
                return 0;
            };
            list.iter()
                .find(|(id, _)| *id == loyalty_id as i32)
                .map(|(_, lvl)| (*lvl).clamp(0, 127) as u8)
                .unwrap_or(0)
        }
        _ => 0,
    }
}

/// `ItemStack.hasFoil` for a thrown stack: the enchanted glint shows when the stack carries
/// any enchantment (`enchantments` patch entry). Plain tridents are not foil.
pub fn stack_has_foil(stack: &ItemStack) -> bool {
    matches!(
        stack.patch.get(mc_data::components::ENCHANTMENTS),
        Some(mc_protocol::item::DataComponent::Enchantments(list)) if !list.is_empty()
    )
}

/// `Arrow.updateColor` (`Arrow`): `EMPTY` contents (no potion, no custom color, no custom
/// effects, no custom name) give -1; otherwise `PotionContents.getColor()` (`PotionContents`):
/// the explicit `custom_color`, else the visible effects' colour weighted by amplifier + 1
/// (`PotionContents.getColorOptional`, `PotionContents`, [`mc_rules::effects::color_optional`]),
/// else the water colour `-13083194`. The effects are the potion's (`getAllEffects`) followed by
/// the custom ones; an unknown registry entry is skipped.
fn arrow_color(potion: Option<&mc_protocol::item::PotionContents>) -> i32 {
    let Some(p) = potion else { return -1 };
    if p.potion.is_none() && p.custom_color.is_none() && p.custom_effects.is_empty() && p.custom_name.is_none() {
        return -1;
    }
    if let Some(c) = p.custom_color {
        return c;
    }
    let mut effects: Vec<mc_rules::effects::MobEffectInstance> = Vec::new();
    if let Some(id) = p.potion {
        if let Some(name) = mc_data::registry::entry_name("minecraft:potion", id) {
            if let Some(def) = mc_rules::consumables::potion_by_name(name) {
                effects.extend(def.instances());
            }
        }
    }
    for inst in &p.custom_effects {
        let Some(name) = mc_data::registry::entry_name("minecraft:mob_effect", inst.effect) else {
            continue;
        };
        let Some(eff) = mc_rules::effects::MobEffect::from_name(name) else {
            continue;
        };
        effects.push(mc_rules::effects::MobEffectInstance::with_details(
            eff,
            inst.duration,
            inst.amplifier,
            inst.ambient,
            inst.show_particles,
            inst.show_icon,
        ));
    }
    mc_rules::effects::color_optional(&effects).unwrap_or(mc_rules::consumables::WATER_COLOR)
}

/// Paper `EntityRemoveEvent.Cause`, plus vanilla's dimension transition.
/// The cause travels with a pending removal until the store consumes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RemovalCause {
    Death,
    Despawn,
    Drop,
    EnterBlock,
    Explode,
    Hit,
    Merge,
    OutOfWorld,
    Pickup,
    PlayerQuit,
    Plugin,
    Transformation,
    Unload,
    #[default]
    Discard,
    DimensionChange,
}

impl RemovalCause {
    /// Stable lowercase name used by the opt-in SMP removal trace (see
    /// `removal_trace_enabled`); mirrors the variant names above.
    pub const fn trace_name(self) -> &'static str {
        match self {
            RemovalCause::Death => "death",
            RemovalCause::Despawn => "despawn",
            RemovalCause::Drop => "drop",
            RemovalCause::EnterBlock => "enter_block",
            RemovalCause::Explode => "explode",
            RemovalCause::Hit => "hit",
            RemovalCause::Merge => "merge",
            RemovalCause::OutOfWorld => "out_of_world",
            RemovalCause::Pickup => "pickup",
            RemovalCause::PlayerQuit => "player_quit",
            RemovalCause::Plugin => "plugin",
            RemovalCause::Transformation => "transformation",
            RemovalCause::Unload => "unload",
            RemovalCause::Discard => "discard",
            RemovalCause::DimensionChange => "dimension_change",
        }
    }
}

/// Opt-in, bounded per-UUID removal-cause trace for the local SMP durability
/// lab. Disabled unless `BEICHEN_SMP_REMOVAL_TRACE` names a file path (created
/// / truncated once, on first use in the process); then every first-cause mark
/// ([`EntityStore::set_removal_cause`], stage `marked`) and every actual store
/// exit ([`EntityStore::remove`], stage `removed`) appends one JSON line:
/// `{"event":"removal","stage":"marked|removed","cause":"<trace_name>","eid":N,"uuid":"<uuid>","type":"<type>","level":N,"entity_tick":N,"x":F,"y":F,"z":F}`.
/// `BEICHEN_SMP_REMOVAL_TRACE_UUIDS` optionally restricts emission to the given
/// comma-separated entity UUIDs; `BEICHEN_SMP_REMOVAL_TRACE_MAX` caps the number
/// of lines (default 200000, then one `{"event":"truncated"}` line). When the
/// env vars are unset this is a single `LazyLock` check on removal paths only —
/// no scan, allocation, or I/O on any tick path. Non-player entities only, so
/// no player identity is ever recorded.
struct RemovalTrace {
    out: std::io::BufWriter<std::fs::File>,
    max_events: u64,
    emitted: u64,
    truncated: bool,
    only: Option<FxHashSet<Uuid>>,
}

static REMOVAL_TRACE: std::sync::LazyLock<Option<std::sync::Mutex<RemovalTrace>>> =
    std::sync::LazyLock::new(|| {
        let path = std::env::var_os("BEICHEN_SMP_REMOVAL_TRACE")?;
        if path.is_empty() {
            return None;
        }
        let file = std::fs::File::create(&path).ok()?;
        let max_events = std::env::var("BEICHEN_SMP_REMOVAL_TRACE_MAX")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(200_000);
        let only = std::env::var("BEICHEN_SMP_REMOVAL_TRACE_UUIDS").ok().and_then(|v| {
            let set: FxHashSet<Uuid> = v
                .split(',')
                .filter_map(|s| Uuid::parse_str(s.trim()).ok())
                .collect();
            (!set.is_empty()).then_some(set)
        });
        Some(std::sync::Mutex::new(RemovalTrace {
            out: std::io::BufWriter::new(file),
            max_events,
            emitted: 0,
            truncated: false,
            only,
        }))
    });

fn removal_trace() -> Option<&'static std::sync::Mutex<RemovalTrace>> {
    match &*REMOVAL_TRACE {
        Some(trace) => Some(trace),
        None => None,
    }
}

fn removal_trace_enabled() -> bool {
    removal_trace().is_some()
}

fn trace_removal_event(stage: &'static str, e: &NonPlayerEntity, cause: RemovalCause) {
    use std::io::Write as _;
    let Some(trace) = removal_trace() else {
        return;
    };
    let Ok(mut trace) = trace.lock() else {
        return;
    };
    if let Some(only) = &trace.only {
        if !only.contains(&e.uuid) {
            return;
        }
    }
    if trace.emitted >= trace.max_events {
        if !trace.truncated {
            trace.truncated = true;
            let _ = writeln!(trace.out, "{{\"event\":\"truncated\"}}");
            let _ = trace.out.flush();
        }
        return;
    }
    trace.emitted += 1;
    let coord = |v: f64| if v.is_finite() { v } else { 0.0 };
    let _ = writeln!(
        trace.out,
        "{{\"event\":\"removal\",\"stage\":\"{}\",\"cause\":\"{}\",\"eid\":{},\"uuid\":\"{}\",\"type\":\"{}\",\"level\":{},\"entity_tick\":{},\"x\":{},\"y\":{},\"z\":{}}}",
        stage,
        cause.trace_name(),
        e.eid,
        e.uuid,
        e.kind.type_name(),
        e.level.0,
        e.tick_count,
        coord(e.pos.x),
        coord(e.pos.y),
        coord(e.pos.z),
    );
    // Lab-only path: flush per event so a killed server still leaves proof.
    let _ = trace.out.flush();
}

/// Minimum entity count before [`EntityStore::compact_spatial_tiles`] groups
/// entries by `64×64`-block macro-tiles.
pub const SPATIAL_TILE_COMPACT_MIN_ENTITIES: usize = 64;

/// Default tick cadence between routine [`EntityStore::compact_spatial_tiles`]
/// passes when displacement stays at or below 25%.
pub const SPATIAL_TILE_COMPACT_CADENCE: u64 = 20;

/// Interleave the 32 bits of `n` into even bit positions of a `u64` for
/// Morton / Z-order curve indexing.
#[inline]
const fn part1by1_u32(n: u32) -> u64 {
    let mut x = n as u64;
    x = (x | (x << 16)) & 0x0000_FFFF_0000_FFFF;
    x = (x | (x << 8)) & 0x00FF_00FF_00FF_00FF;
    x = (x | (x << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    x = (x | (x << 2)) & 0x3333_3333_3333_3333;
    x = (x | (x << 1)) & 0x5555_5555_5555_5555;
    x
}

/// 64-bit Morton / Z-order curve key over `64×64`-block (`4×4`-chunk)
/// macro-tiles `(bx >> 6, bz >> 6)`.
///
/// Order-preserving across the entire signed `i32` tile coordinate range (via
/// sign-bit flip `^ 0x8000_0000`) so nearby macro-tiles cluster tightly in
/// memory for [`beichen_world::state::CachedWorld4x4`] L1/L2 locality.
#[inline]
pub fn spatial_tile_key(x: f64, z: f64) -> u64 {
    let tx = (((x.floor() as i32) >> 6) as u32) ^ 0x8000_0000;
    let tz = (((z.floor() as i32) >> 6) as u32) ^ 0x8000_0000;
    part1by1_u32(tx) | (part1by1_u32(tz) << 1)
}

/// Dense store — `eid → index` map + entries. Removal swaps with the last
/// entry (order not stable; iteration is per-tick internal only).
pub struct EntityStore {
    entries: Vec<NonPlayerEntity>,
    index: FxHashMap<i32, usize>,
    /// `PersistentEntitySectionManager.knownUuids` — every UUID currently in
    /// the store. Loaded entities whose UUID is already present are dropped
    /// (`addEntityUuid` refuses the duplicate).
    uuids: FxHashSet<Uuid>,
    /// Per-level player positions for `Mob.checkDespawn`'s nearest-player
    /// query — rebuilt once per tick (`gameplay::entities::tick`), so the
    /// despawn pass never scans the player table per mob.
    player_grid: PlayerGrid,
    /// Per-level item positions for the mob loot pass (`mob_pickup_pass`),
    /// rebuilt once per tick next to the player grid, so a loot-capable mob
    /// touches only the cells its 1-block-grown box overlaps instead of the
    /// whole store.
    item_grid: ItemGrid,
    /// Lazily enabled by nearby-entity queries. Reuses the item grid's cell
    /// buckets, but includes EVERY entity (not only the AI snapshot's mobs).
    nearby: Option<NearbyEntities>,
    /// Live eids of all `EntData::Item` entities in this store (maintained O(1)
    /// on insert/remove so hopper ground-item suction never scans 8,000+ mobs).
    item_eids: Vec<i32>,
    /// Live eids of all Chest / Hopper minecarts in this store (maintained on
    /// insert/remove so `hopper::container_at` never scans all entities).
    container_cart_eids: Vec<i32>,
    /// Live eids of all `EntData::MinecartTnt` entities in this store
    /// (O(1) skip for `arrow_minecart_hit` when no TNT minecarts exist).
    tnt_minecart_eids: Vec<i32>,
    /// Live eids of all `EntData::Orb` entities in this store
    /// (O(1) skip for XP orb pickup & merge scans when `<= 1` orb exists).
    orb_eids: Vec<i32>,
    /// Disabled for a listener-free server: no removal payloads or allocations.
    capture_removals: bool,
    removal_events: std::collections::VecDeque<(i32, RemovalCause)>,
    removal_causes: FxHashMap<i32, RemovalCause>,
    /// Server tick when [`Self::compact_spatial_tiles`] last compacted (or
    /// verified already compacted) this store; `u64::MAX` = never run yet.
    last_compact_tick: u64,
    /// Upper-bound count of insertions / position updates since the last
    /// compaction, allowing `compact_spatial_tiles` to skip its O(E) scan on
    /// non-cadence ticks when fewer than 25% of entities could have moved.
    misplaced_hint: usize,
    /// Reusable `(morton_key, old_slot)` scratch for in-place O(E) spatial
    /// compaction without duplicating `Vec<NonPlayerEntity>`.
    compact_scratch: Vec<(u64, u32)>,
}

impl Default for EntityStore {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            index: FxHashMap::default(),
            uuids: FxHashSet::default(),
            player_grid: PlayerGrid::default(),
            item_grid: ItemGrid::default(),
            nearby: None,
            item_eids: Vec::new(),
            container_cart_eids: Vec::new(),
            tnt_minecart_eids: Vec::new(),
            orb_eids: Vec::new(),
            capture_removals: false,
            removal_events: std::collections::VecDeque::new(),
            removal_causes: FxHashMap::default(),
            last_compact_tick: u64::MAX,
            misplaced_hint: 0,
            compact_scratch: Vec::new(),
        }
    }
}

/// Dynamic spatial-island connected-components partition over active players'
/// `(sim_dist + 2)` chunk bounding boxes (DE4 Stage A).
///
/// Rebuilt only when a player crosses a chunk boundary or joins/leaves. Disjoint
/// islands (e.g. 50 scattered players in `night50`) get distinct island IDs, while
/// players whose simulation radii overlap merge deterministically into one island.
#[derive(Clone, Debug, Default)]
pub struct SpatialIslands {
    /// Cached `(min_cx, max_cx, min_cz, max_cz)` chunk bounds per island.
    islands: Vec<(i32, i32, i32, i32)>,
    /// Last sorted `(player_chunk_x, player_chunk_z, radius)` input key.
    last_key: Vec<(i32, i32, i32)>,
}

impl SpatialIslands {
    /// Rebuild connected components iff the player chunk key changed.
    /// Returns `true` when rebuilt.
    pub fn update(&mut self, players: impl Iterator<Item = (i32, i32, i32)>) -> bool {
        let mut key: Vec<(i32, i32, i32)> = players.collect();
        key.sort_unstable();
        key.dedup();
        if key == self.last_key {
            return false;
        }
        self.last_key = key;
        self.islands.clear();
        let m = self.last_key.len();
        if m == 0 {
            return true;
        }
        // Union-find over overlapping `(cx ± r, cz ± r)` chunk boxes.
        let mut parent: Vec<usize> = (0..m).collect();
        fn find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        for i in 0..m {
            let (xi, zi, ri) = self.last_key[i];
            for j in (i + 1)..m {
                let (xj, zj, rj) = self.last_key[j];
                let reach = ri.saturating_add(rj);
                if (xi - xj).abs() <= reach && (zi - zj).abs() <= reach {
                    let a = find(&mut parent, i);
                    let b = find(&mut parent, j);
                    if a != b {
                        if a < b {
                            parent[b] = a;
                        } else {
                            parent[a] = b;
                        }
                    }
                }
            }
        }
        let mut bounds: FxHashMap<usize, (i32, i32, i32, i32)> = FxHashMap::default();
        for i in 0..m {
            let root = find(&mut parent, i);
            let (x, z, r) = self.last_key[i];
            let entry = bounds
                .entry(root)
                .or_insert((x - r, x + r, z - r, z + r));
            entry.0 = entry.0.min(x - r);
            entry.1 = entry.1.max(x + r);
            entry.2 = entry.2.min(z - r);
            entry.3 = entry.3.max(z + r);
        }
        self.islands.extend(bounds.into_values());
        self.islands.sort_unstable();
        true
    }

    /// Number of disjoint active spatial islands.
    #[inline]
    pub fn island_count(&self) -> usize {
        self.islands.len()
    }

    /// Island index owning chunk `(cx, cz)`, or `None` if outside all islands.
    #[inline]
    pub fn island_of_chunk(&self, cx: i32, cz: i32) -> Option<usize> {
        self.islands
            .iter()
            .position(|&(x0, x1, z0, z1)| cx >= x0 && cx <= x1 && cz >= z0 && cz <= z1)
    }

    /// Bounding boxes `(min_cx, max_cx, min_cz, max_cz)` of all islands.
    #[inline]
    pub fn bounds(&self) -> &[(i32, i32, i32, i32)] {
        &self.islands
    }
}

/// Sorted-by-X spatial index over one level's non-spectator player feet
/// positions, for `Mob.checkDespawn` (`EntityGetter::getNearestPlayer`).
///
/// Using a compact L1-resident `Vec<(f64, f64, f64)>` sorted by `x` with
/// `partition_point` + bidirectional `dx²`-pruned expansion replaces up to 81
/// `FxHashMap` cell probes per mob per tick and eliminates unbounded cell-map
/// growth as players roam across the world.
#[derive(Default)]
pub struct PlayerGrid {
    /// Player feet positions `(x, y, z)`, sorted by ascending `x`.
    sorted_x: Vec<(f64, f64, f64)>,
}

/// `Mob` / `MobCategory`: instant despawn beyond 128.
pub const DESPAWN_DISTANCE: f64 = 128.0;
/// `Mob`: the 1/800 roll only applies beyond 32.
pub const NO_DESPAWN_DISTANCE: f64 = 32.0;
const GRID_CELL: f64 = 32.0;

impl PlayerGrid {
    /// Drop last tick's positions (keeps the `Vec` capacity).
    #[inline]
    pub fn clear(&mut self) {
        self.sorted_x.clear();
    }

    /// Insert one player position while maintaining ascending-`x` order.
    #[inline]
    pub fn insert(&mut self, x: f64, y: f64, z: f64) {
        if self.sorted_x.last().is_none_or(|&(lx, _, _)| x >= lx) {
            self.sorted_x.push((x, y, z));
        } else {
            let at = self.sorted_x.partition_point(|&(px, _, _)| px < x);
            self.sorted_x.insert(at, (x, y, z));
        }
    }

    /// Rebuild from an iterator of player feet positions in a single sort pass.
    #[inline]
    pub fn rebuild_from(&mut self, players: impl Iterator<Item = (f64, f64, f64)>) {
        self.sorted_x.clear();
        self.sorted_x.extend(players);
        if self.sorted_x.len() > 1 {
            self.sorted_x.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        }
    }

    /// `Level.getNearestPlayer(this, -1.0)` → `Entity.distanceToSqr` (3D),
    /// the value `Mob.checkDespawn` reads (`EntityGetter`,
    /// `Entity`). `None` when the level has no player in the
    /// grid. Within [`DESPAWN_DISTANCE`] the result is the exact nearest 3D
    /// distance²; beyond it `f64::INFINITY` stands in: every `checkDespawn`
    /// arm reads a far distance only as `> 32²`, `> 128²` or the
    /// `PatrollingMonster` `> 16384`, which any value past 128² satisfies.
    #[inline]
    pub fn nearest_dist_sqr(&self, x: f64, y: f64, z: f64) -> Option<f64> {
        let pts = &self.sorted_x;
        let n = pts.len();
        if n == 0 {
            return None;
        }
        let max_sq = DESPAWN_DISTANCE * DESPAWN_DISTANCE;
        let mut best = f64::INFINITY;
        let mut limit = max_sq;
        let mid = pts.partition_point(|&(px, _, _)| px < x);
        // Expand right from `mid`, stopping as soon as `(px - x)² > min(best, 128²)`.
        let mut r = mid;
        while r < n {
            let (px, py, pz) = pts[r];
            let dx = px - x;
            let dx_sq = dx * dx;
            if dx_sq > limit {
                break;
            }
            let dy = py - y;
            let dz = pz - z;
            let d = dx_sq + dy * dy + dz * dz;
            if d < best {
                best = d;
                if d < limit {
                    limit = d;
                }
            }
            r += 1;
        }
        // Expand left from `mid - 1`, stopping as soon as `(x - px)² > min(best, 128²)`.
        let mut l = mid;
        while l > 0 {
            l -= 1;
            let (px, py, pz) = pts[l];
            let dx = x - px;
            let dx_sq = dx * dx;
            if dx_sq > limit {
                break;
            }
            let dy = py - y;
            let dz = pz - z;
            let d = dx_sq + dy * dy + dz * dz;
            if d < best {
                best = d;
                if d < limit {
                    limit = d;
                }
            }
        }
        if best <= max_sq {
            Some(best)
        } else {
            Some(f64::INFINITY)
        }
    }
}

/// Uniform grid over one level's item entities, for the mob loot pass
/// (`Mob.aiStep` → `Mob.canPickUpLoot` → `getEntitiesOfClass(ItemEntity,
/// box)`, `Mob`).
///
/// The pass runs for **every** loot-capable mob every tick
/// (`LOOT_PICKERS`: piglins, villagers, sulfur cubes) and vanilla asks the
/// level for the items inside a box grown by 1 block in x/z. Walking the
/// level's whole ordered store for that made the pass O(mobs × entities): at
/// 400 mobs and 800 items it was 114 µs/tick of a 1,846 µs tick in this
/// branch's bench. The grid makes it O(mobs × items in the 1–2 cells the box
/// touches).
///
/// Cell size is [`GRID_CELL`] (32 blocks), the same as [`PlayerGrid`]: a mob's
/// query box is at most (max mob width + 2) blocks wide, so it spans one cell
/// in each direction and the scan touches at most 4.
///
/// **Order is preserved exactly.** The cells are filled in store order and
/// each bucket keeps that order, so [`ItemGrid::for_each_in_box`] visits
/// candidates in the same order the old full scan did — which matters because
/// a mob picks up the first item that `wantsToPickUp` accepts, and two items
/// in reach can both be wanted.
///
/// **Keys are entity ids, never store indices.** `EntityStore::remove`
/// swap-removes (`entries.swap(i, last)`), so every index above a removal
/// shifts within the tick. A grid holding indices and rebuilt once at the top
/// of the tick points at the WRONG entity for the rest of it: remove the
/// first of two items and the survivor's cached index resolves to whatever
/// moved into that slot. That shipped once (`b17f8e25`) and
/// `item_grid_tests::a_removal_does_not_re_aim_a_later_query_at_another_entity`
/// is the regression test.
#[derive(Default)]
pub struct ItemGrid {
    /// `cell (x, z) → [eid]`, in store order within a cell.
    cells: FxHashMap<(i32, i32), Vec<i32>>,
    /// Entries indexed (sum over the buckets).
    count: usize,
}

#[derive(Default)]
struct NearbyEntities {
    grid: ItemGrid,
    /// Block column `(floor x, floor z)` → `[eid]` of the live item entities: the index behind
    /// [`EntityStore::nearby_item_eids`], at block resolution so a merge scan touches only the items around it.
    items: FxHashMap<(i32, i32), Vec<i32>>,
    /// Per store entry, parallel to `EntityStore::entries`.
    slots: Vec<NearbySlot>,
    /// Eids survive swap-removal; each slot is queued at most once per query.
    dirty: Vec<i32>,
}

/// Where a store entry sits in the buckets, as last synced.
#[derive(Clone, Copy)]
struct NearbySlot {
    /// [`entity_cell`] in `grid` (32-block cells, every kind).
    cell: (i32, i32),
    /// Block column in `items`; `None` unless the entry is a live item.
    item_cell: Option<(i32, i32)>,
    dirty: bool,
}

fn entity_cell(pos: Vec3) -> (i32, i32) {
    (pos.x.div_euclid(GRID_CELL) as i32, pos.z.div_euclid(GRID_CELL) as i32)
}

fn block_column(pos: Vec3) -> (i32, i32) {
    (pos.x.floor() as i32, pos.z.floor() as i32)
}

fn is_live_item(e: &NonPlayerEntity) -> bool {
    !e.removed && matches!(e.data, EntData::Item { .. })
}

/// Drops `eid` from `cells[cell]`; `true` when it was there.
fn bucket_remove(cells: &mut FxHashMap<(i32, i32), Vec<i32>>, cell: (i32, i32), eid: i32) -> bool {
    let Some(bucket) = cells.get_mut(&cell) else {
        return false;
    };
    let Some(at) = bucket.iter().position(|&id| id == eid) else {
        return false;
    };
    bucket.swap_remove(at);
    if bucket.is_empty() {
        cells.remove(&cell);
    }
    true
}

impl NearbyEntities {
    fn insert(&mut self, e: &NonPlayerEntity) {
        self.grid.insert(e.pos.x, e.pos.z, e.eid);
        let item_cell = is_live_item(e).then(|| block_column(e.pos));
        if let Some(cell) = item_cell {
            self.items.entry(cell).or_default().push(e.eid);
        }
        self.slots.push(NearbySlot {
            cell: entity_cell(e.pos),
            item_cell,
            dirty: false,
        });
    }

    fn mark(&mut self, i: usize, eid: i32) {
        if !self.slots[i].dirty {
            self.slots[i].dirty = true;
            self.dirty.push(eid);
        }
    }

    /// Drops the entry at slot `i` from the buckets and swap-removes its slot, as `EntityStore::remove` does to its
    /// `entries`.
    fn remove_slot(&mut self, i: usize, eid: i32) {
        let slot = self.slots.swap_remove(i);
        if bucket_remove(&mut self.grid.cells, slot.cell, eid) {
            self.grid.count -= 1;
        }
        if let Some(cell) = slot.item_cell {
            bucket_remove(&mut self.items, cell, eid);
        }
    }

    /// Re-buckets every entry queued by [`Self::mark`], so the buckets describe the live positions.
    fn sync(&mut self, entries: &[NonPlayerEntity], index: &FxHashMap<i32, usize>) {
        while let Some(eid) = self.dirty.pop() {
            let Some(&i) = index.get(&eid) else {
                continue;
            };
            let e = &entries[i];
            let cell = entity_cell(e.pos);
            let item_cell = is_live_item(e).then(|| block_column(e.pos));
            let old = self.slots[i];
            if old.cell != cell {
                if bucket_remove(&mut self.grid.cells, old.cell, eid) {
                    self.grid.count -= 1;
                }
                self.grid.insert(e.pos.x, e.pos.z, eid);
            }
            if old.item_cell != item_cell {
                if let Some(cell) = old.item_cell {
                    bucket_remove(&mut self.items, cell, eid);
                }
                if let Some(cell) = item_cell {
                    self.items.entry(cell).or_default().push(eid);
                }
            }
            self.slots[i] = NearbySlot {
                cell,
                item_cell,
                dirty: false,
            };
        }
    }
}

impl ItemGrid {
    /// Drop last tick's entries (keeps the bucket capacity).
    pub fn clear(&mut self) {
        for v in self.cells.values_mut() {
            v.clear();
        }
        self.count = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// True if any item is indexed in a 32x32 cell overlapping `[lo_x, hi_x] × [lo_z, hi_z]`.
    #[inline]
    pub fn has_any_in_cell_range(&self, (lo_x, lo_z): (f64, f64), (hi_x, hi_z): (f64, f64)) -> bool {
        if self.count == 0 {
            return false;
        }
        let cx0 = lo_x.div_euclid(GRID_CELL) as i32;
        let cx1 = hi_x.div_euclid(GRID_CELL) as i32;
        let cz0 = lo_z.div_euclid(GRID_CELL) as i32;
        let cz1 = hi_z.div_euclid(GRID_CELL) as i32;
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if self.cells.get(&(cx, cz)).is_some_and(|v| !v.is_empty()) {
                    return true;
                }
            }
        }
        false
    }

    /// True if any item *other than* `exclude_eid` is indexed in a 32x32 cell
    /// overlapping `[lo_x, hi_x] × [lo_z, hi_z]`. Avoids queuing serial
    /// `ItemMergeCheck` hooks for solitary ground items.
    #[inline]
    pub fn has_other_in_cell_range(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        exclude_eid: i32,
    ) -> bool {
        if self.count <= 1 {
            return false;
        }
        let cx0 = lo_x.div_euclid(GRID_CELL) as i32;
        let cx1 = hi_x.div_euclid(GRID_CELL) as i32;
        let cz0 = lo_z.div_euclid(GRID_CELL) as i32;
        let cz1 = hi_z.div_euclid(GRID_CELL) as i32;
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if let Some(v) = self.cells.get(&(cx, cz)) {
                    if v.len() >= 2 || (v.len() == 1 && v[0] != exclude_eid) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn insert(&mut self, x: f64, z: f64, eid: i32) {
        let cell = (x.div_euclid(GRID_CELL) as i32, z.div_euclid(GRID_CELL) as i32);
        self.cells.entry(cell).or_default().push(eid);
        self.count += 1;
    }

    /// Drops `eid` from whichever bucket holds it.
    pub fn forget(&mut self, eid: i32) {
        for bucket in self.cells.values_mut() {
            if let Some(at) = bucket.iter().position(|&e| e == eid) {
                bucket.swap_remove(at);
                self.count -= 1;
                return;
            }
        }
    }

    /// Calls `visit` with the eid of every entry whose position lies inside
    /// `[lo_x, hi_x] × [lo_z, hi_z]`, in **store order** (the order the old
    /// full scan produced). `pos_of` resolves an eid to its x/z and returns
    /// `None` once the store no longer holds it.
    ///
    /// The y test is the caller's (`mob_pickup_pass` keeps vanilla's
    /// `Math.abs(dy) <= hh`), because the grid is 2D like [`PlayerGrid`].
    pub fn for_each_in_box(
        &self,
        (lo_x, lo_z): (f64, f64),
        (hi_x, hi_z): (f64, f64),
        pos_of: impl Fn(i32) -> Option<(f64, f64)>,
        mut visit: impl FnMut(i32),
    ) {
        if self.count == 0 {
            return;
        }
        let (cx0, cx1) = (
            lo_x.div_euclid(GRID_CELL) as i32,
            hi_x.div_euclid(GRID_CELL) as i32,
        );
        let (cz0, cz1) = (
            lo_z.div_euclid(GRID_CELL) as i32,
            hi_z.div_euclid(GRID_CELL) as i32,
        );
        // A query box is under 32 blocks wide (a mob is at most a few blocks
        // across, plus the 1-block inflation), so it spans one cell per axis
        // in the overwhelming majority of calls. That path visits the cell's
        // bucket directly: the bucket is already in store order, so no merge
        // and no allocation. Only a box straddling a cell boundary needs the
        // merge, and that is where the sort below runs.
        if cx0 == cx1 && cz0 == cz1 {
            if let Some(bucket) = self.cells.get(&(cx0, cz0)) {
                for &eid in bucket {
                    let Some((x, z)) = pos_of(eid) else { continue };
                    if x >= lo_x && x <= hi_x && z >= lo_z && z <= hi_z {
                        visit(eid);
                    }
                }
            }
            return;
        }
        let mut hits: Vec<i32> = Vec::new();
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if let Some(bucket) = self.cells.get(&(cx, cz)) {
                    hits.extend_from_slice(bucket);
                }
            }
        }
        if hits.is_empty() {
            return;
        }
        // More than one cell: merge back into store order.
        hits.sort_unstable();
        for eid in hits {
            let Some((x, z)) = pos_of(eid) else { continue };
            if x >= lo_x && x <= hi_x && z >= lo_z && z <= hi_z {
                visit(eid);
            }
        }
    }
}

impl EntityStore {
    pub fn capture_removals(&mut self, enabled: bool) {
        self.capture_removals = enabled;
        if !enabled {
            self.removal_events.clear();
            self.removal_causes.clear();
        }
    }

    /// The lifecycle path supplies its cause; only a listening server retains it.
    /// With the SMP removal trace on, the cause is retained (and traced) even
    /// without an `EntityRemove` listener — first cause wins, as before.
    pub fn set_removal_cause(&mut self, eid: i32, cause: RemovalCause) {
        if !(self.capture_removals || removal_trace_enabled()) || !self.index.contains_key(&eid) {
            return;
        }
        if self.removal_causes.contains_key(&eid) {
            return;
        }
        self.removal_causes.insert(eid, cause);
        if removal_trace_enabled() {
            if let Some(e) = self.by_eid(eid) {
                trace_removal_event("marked", e, cause);
            }
        }
    }

    pub fn pop_removal(&mut self) -> Option<(i32, RemovalCause)> {
        self.removal_events.pop_front()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `PersistentEntitySectionManager.addEntityUuid` (`PersistentEntitySectionManager`): the
    /// store holds one entity per UUID, so a second insert of a UUID already present is refused and the entity
    /// is handed back. A silent duplicate would share one `uuids` entry between two entities, and removing
    /// either would free the UUID for a third copy.
    pub fn try_insert(&mut self, e: NonPlayerEntity) -> Result<(), Box<NonPlayerEntity>> {
        if !self.uuids.insert(e.uuid) {
            return Err(Box::new(e));
        }
        self.insert_unchecked(e);
        Ok(())
    }

    /// [`Self::try_insert`] for callers that hold a freshly rolled UUID and have no refusal path: a duplicate is
    /// refused (the entity is dropped, never stored twice) and logged at error level.
    pub fn insert(&mut self, e: NonPlayerEntity) {
        if let Err(dup) = self.try_insert(e) {
            tracing::error!(
                "refused to store entity {} (eid {}): its UUID {} is already in the store",
                dup.kind.type_name(),
                dup.eid,
                dup.uuid
            );
        }
    }

    fn insert_unchecked(&mut self, e: NonPlayerEntity) {
        self.misplaced_hint = self.misplaced_hint.saturating_add(1);
        self.index.insert(e.eid, self.entries.len());
        // Keep the item grid in step. Vanilla's `LevelEntityGetter` is a live
        // view of the section storage, so an entity `addFreshEntity` inserts is
        // visible to `getEntitiesOfClass` in the SAME tick — a stack thrown
        // between the tick's rebuild and a mob's loot pass must be reachable at
        // once. Rebuilding the grid only at the top of the tick made it
        // invisible until the next one.
        if matches!(e.data, EntData::Item { .. }) {
            self.item_eids.push(e.eid);
            if !e.removed {
                self.item_grid.insert(e.pos.x, e.pos.z, e.eid);
            }
        } else if matches!(e.data, EntData::Orb { .. }) {
            self.orb_eids.push(e.eid);
        } else if matches!(e.data, EntData::MinecartTnt { .. }) {
            self.tnt_minecart_eids.push(e.eid);
        } else if matches!(
            &e.data,
            EntData::Minecart(c)
                if matches!(
                    c.kind,
                    crate::entity::vehicle::MinecartKind::Chest
                        | crate::entity::vehicle::MinecartKind::Hopper
                )
        ) {
            self.container_cart_eids.push(e.eid);
        }
        if let Some(nearby) = &mut self.nearby {
            nearby.insert(&e);
        }
        self.entries.push(e);
    }

    /// `PersistentEntitySectionManager.isLoaded(uuid)` — false means the
    /// UUID is free for a loaded entity.
    pub fn uuid_loaded(&self, uuid: Uuid) -> bool {
        self.uuids.contains(&uuid)
    }

    pub fn get(&self, eid: i32) -> Option<&NonPlayerEntity> {
        self.index.get(&eid).and_then(|&i| self.entries.get(i))
    }

    pub fn get_mut(&mut self, eid: i32) -> Option<&mut NonPlayerEntity> {
        let i = *self.index.get(&eid)?;
        self.misplaced_hint = self.misplaced_hint.saturating_add(1);
        if let Some(nearby) = &mut self.nearby {
            nearby.mark(i, eid);
        }
        self.entries.get_mut(i)
    }

    /// Direct immutable slice of dense entries (for Tier 2 parallel readers).
    #[inline]
    pub fn entries(&self) -> &[NonPlayerEntity] {
        &self.entries
    }

    /// Live eids of all `EntData::Item` entities currently in this store.
    #[inline]
    pub fn item_eids(&self) -> &[i32] {
        &self.item_eids
    }

    /// Live eids of all Chest / Hopper minecarts currently in this store.
    #[inline]
    pub fn container_cart_eids(&self) -> &[i32] {
        &self.container_cart_eids
    }

    /// Live eids of all `EntData::MinecartTnt` entities currently in this store.
    #[inline]
    pub fn tnt_minecart_eids(&self) -> &[i32] {
        &self.tnt_minecart_eids
    }

    /// Live eids of all `EntData::Orb` entities currently in this store.
    #[inline]
    pub fn orb_eids(&self) -> &[i32] {
        &self.orb_eids
    }

    /// Pack dense 40-byte [`EntityHot`] spatial records into `out` for cache-dense
    /// SoA broad-phase scans across all entities in the store.
    pub fn collect_hot(&self, out: &mut Vec<EntityHot>) {
        out.clear();
        out.reserve(self.entries.len().saturating_sub(out.capacity()));
        for e in &self.entries {
            let (w, h) = e.kind.dims();
            let mut flags = 0u32;
            if e.removed {
                flags |= EntityHot::FLAG_REMOVED;
            }
            if matches!(e.data, EntData::Mob(_)) {
                flags |= EntityHot::FLAG_MOB;
            }
            out.push(EntityHot {
                pos: [e.pos.x, e.pos.y, e.pos.z],
                eid: e.eid,
                flags,
                half_xz: w * 0.5,
                height: h,
            });
        }
    }

    /// Read-only view of the per-tick non-spectator `PlayerGrid` (for `PlayerView`).
    #[inline]
    pub fn player_grid(&self) -> &PlayerGrid {
        &self.player_grid
    }

    /// Split-borrow the dense entries slice mutably alongside the read-only
    /// `PlayerGrid` (for Tier 2 parallel mob AI & physics passes). Callers that
    /// move entities must call [`Self::mark_nearby_moved`] afterwards.
    #[inline]
    pub fn entries_and_grid_mut(&mut self) -> (&mut [NonPlayerEntity], &PlayerGrid, &ItemGrid) {
        (&mut self.entries, &self.player_grid, &self.item_grid)
    }

    /// Mark an entity slot dirty in the lazy `nearby` spatial index after a
    /// bulk `entries_and_grid_mut` movement pass.
    #[inline]
    pub fn mark_nearby_moved(&mut self, slot: usize, eid: i32) {
        self.mark_nearby_moved_checked(slot, eid, true);
    }

    /// Variant of [`Self::mark_nearby_moved`] that only bumps `misplaced_hint`
    /// when the entity crossed a 64×64 spatial compaction tile boundary.
    #[inline]
    pub fn mark_nearby_moved_checked(&mut self, slot: usize, eid: i32, tile_changed: bool) {
        if tile_changed {
            self.misplaced_hint = self.misplaced_hint.saturating_add(1);
        }
        if let Some(nearby) = &mut self.nearby {
            nearby.mark(slot, eid);
        }
    }

    /// Reorder `entries` in-place by `64×64`-block (`4×4`-chunk) Morton/Z-order
    /// macro-tiles ([`spatial_tile_key`]) when `len >= 64` and either:
    /// - this is the first compaction or at least [`SPATIAL_TILE_COMPACT_CADENCE`]
    ///   (20) ticks have elapsed since the last compaction, OR
    /// - more than 25% of entries are out of Morton tile order.
    ///
    /// Rebuilds `self.index` and invalidates the lazy `self.nearby` cache.
    /// Runs identically before BOTH serial and Tier 2 parallel entity loops so
    /// serial and parallel paths observe 100% identical entity iteration order.
    ///
    /// Complexity: O(E) scan + O(E) on nearly-sorted keys + in-place cycle
    /// permutation moving each `NonPlayerEntity` at most once (zero duplicate
    /// entity vector allocation, zero `unsafe`).
    pub fn compact_spatial_tiles(&mut self, tick_count: u64) -> bool {
        let n = self.entries.len();
        if n < SPATIAL_TILE_COMPACT_MIN_ENTITIES {
            return false;
        }
        let cadence_due = self.last_compact_tick == u64::MAX
            || tick_count.saturating_sub(self.last_compact_tick) >= SPATIAL_TILE_COMPACT_CADENCE;
        if !cadence_due && self.misplaced_hint.saturating_mul(4) <= n {
            return false;
        }

        self.compact_scratch.clear();
        self.compact_scratch.reserve(n.saturating_sub(self.compact_scratch.capacity()));
        let mut max_key = 0u64;
        let mut misplaced = 0usize;
        for (i, e) in self.entries.iter().enumerate() {
            let key = spatial_tile_key(e.pos.x, e.pos.z);
            if i > 0 && key < max_key {
                misplaced += 1;
            } else {
                max_key = key;
            }
            self.compact_scratch.push((key, i as u32));
        }

        if misplaced == 0 {
            self.misplaced_hint = 0;
            if cadence_due {
                self.last_compact_tick = tick_count;
            }
            return false;
        }
        if !cadence_due && misplaced.saturating_mul(4) <= n {
            // Re-anchor upper-bound hint to the measured count so subsequent
            // non-cadence ticks don't repeat this O(E) scan until enough new
            // tile crossings accumulate.
            self.misplaced_hint = misplaced;
            return false;
        }

        // Stable sort by Morton key preserves relative order within each 64×64
        // macro-tile and runs in O(E) on nearly-sorted inputs (driftsort).
        self.compact_scratch.sort_by_key(|&(key, _)| key);

        // Apply the permutation in-place via cycle-following so each 568 B
        // `NonPlayerEntity` moves at most once.
        for i in 0..n {
            let src = self.compact_scratch[i].1;
            if src == u32::MAX || src as usize == i {
                self.compact_scratch[i].1 = u32::MAX;
                continue;
            }
            let mut cur = i;
            loop {
                let next = self.compact_scratch[cur].1;
                self.compact_scratch[cur].1 = u32::MAX;
                if next == u32::MAX || next as usize == i {
                    break;
                }
                self.entries.swap(cur, next as usize);
                cur = next as usize;
            }
        }

        // Rebuild eid -> slot map and invalidate lazy `nearby` spatial cache.
        self.index.clear();
        for (i, e) in self.entries.iter().enumerate() {
            self.index.insert(e.eid, i);
        }
        self.nearby = None;
        self.last_compact_tick = tick_count;
        self.misplaced_hint = 0;
        true
    }

    /// Compute contiguous, tile-aligned `[start, end)` batch slices over
    /// `self.entries` for parallel Tier 2 workers.
    ///
    /// Adjacent `64×64` macro-tiles are coalesced up to a balanced target batch
    /// size (`(n / (num_workers * 2)).clamp(16, 64)`), while an ultra-dense
    /// single macro-tile (> `2 * target`, e.g. a mob farm or test arena) is
    /// sub-sliced to `target` so all worker threads stay utilized while still
    /// keeping every worker inside the same 4×4 chunks (`CachedWorld4x4`).
    pub fn spatial_tile_batches(&self, num_workers: usize, out: &mut Vec<(usize, usize)>) {
        out.clear();
        let n = self.entries.len();
        if n == 0 {
            return;
        }
        let workers = num_workers.max(1);
        let target = (n / (workers * 2)).clamp(16, 64);
        let split_threshold = target.saturating_mul(2);

        let mut batch_start = 0usize;
        let mut i = 0usize;
        while i < n {
            let tile = spatial_tile_key(self.entries[i].pos.x, self.entries[i].pos.z);
            let run_start = i;
            i += 1;
            while i < n && spatial_tile_key(self.entries[i].pos.x, self.entries[i].pos.z) == tile {
                i += 1;
            }
            let run_len = i - run_start;
            if run_len > split_threshold {
                // Flush any accumulated smaller tiles preceding this giant tile.
                if run_start > batch_start {
                    out.push((batch_start, run_start));
                }
                let mut sub = run_start;
                while sub < i {
                    let sub_end = (sub + target).min(i);
                    out.push((sub, sub_end));
                    sub = sub_end;
                }
                batch_start = i;
            } else if i - batch_start >= target {
                out.push((batch_start, i));
                batch_start = i;
            }
        }
        if batch_start < n {
            out.push((batch_start, n));
        }
    }

    /// Swap-remove; returns the removed entry.
    pub fn remove(&mut self, eid: i32) -> Option<NonPlayerEntity> {
        let i = *self.index.get(&eid)?;
        if let Some(nearby) = &mut self.nearby {
            nearby.remove_slot(i, eid);
        }
        // The grid is keyed by eid, so a stale entry resolves to `None` and is
        // skipped — but drop it here anyway to keep the buckets from growing
        // during a long tick, and so a re-used eid cannot inherit a slot.
        if matches!(self.entries[i].data, EntData::Item { .. }) {
            self.item_grid.forget(eid);
            if let Some(pos) = self.item_eids.iter().position(|&id| id == eid) {
                self.item_eids.swap_remove(pos);
            }
        } else if matches!(self.entries[i].data, EntData::Orb { .. }) {
            if let Some(pos) = self.orb_eids.iter().position(|&id| id == eid) {
                self.orb_eids.swap_remove(pos);
            }
        } else if matches!(self.entries[i].data, EntData::MinecartTnt { .. }) {
            if let Some(pos) = self.tnt_minecart_eids.iter().position(|&id| id == eid) {
                self.tnt_minecart_eids.swap_remove(pos);
            }
        } else if matches!(
            &self.entries[i].data,
            EntData::Minecart(c)
                if matches!(
                    c.kind,
                    crate::entity::vehicle::MinecartKind::Chest
                        | crate::entity::vehicle::MinecartKind::Hopper
                )
        ) {
            if let Some(pos) = self.container_cart_eids.iter().position(|&id| id == eid) {
                self.container_cart_eids.swap_remove(pos);
            }
        }
        let last = self.entries.len() - 1;
        self.entries.swap(i, last);
        let removed_eid = self.entries[i].eid;
        if i != last {
            self.index.insert(removed_eid, i);
        }
        let e = self.entries.pop()?;
        self.index.remove(&eid);
        self.uuids.remove(&e.uuid);
        // `Entity.setRemoved` (`Entity`):
        // one notification per actual removal, including direct dimension moves.
        // Every lifecycle path funnels through here (`remove_entity` /
        // `remove_entity_with_cause` in entity_core::lifecycle, direct
        // dimension moves), so the trace's `removed` stage is the actual
        // store exit; a cause-less exit reads as the default `discard`.
        let kept_cause = if self.capture_removals || removal_trace_enabled() {
            self.removal_causes.remove(&eid)
        } else {
            None
        };
        if self.capture_removals {
            self.removal_events
                .push_back((eid, kept_cause.unwrap_or_default()));
        }
        if removal_trace_enabled() {
            trace_removal_event("removed", &e, kept_cause.unwrap_or_default());
        }
        Some(e)
    }

    /// Iterate `(eid, &entity)`.
    pub fn iter(&self) -> impl Iterator<Item = &NonPlayerEntity> {
        self.entries.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut NonPlayerEntity> {
        if let Some(nearby) = &mut self.nearby {
            for (i, e) in self.entries.iter().enumerate() {
                nearby.mark(i, e.eid);
            }
        }
        self.entries.iter_mut()
    }

    /// All eids (snapshot for per-tick loops that mutate the store).
    pub fn eids(&self) -> Vec<i32> {
        self.entries.iter().map(|e| e.eid).collect()
    }

    /// `Level.getNearestPlayer(this, -1.0)` distance² for the despawn pass
    /// (`Mob.checkDespawn`, `Mob`). See
    /// [`PlayerGrid::nearest_dist_sqr`] for the exact contract.
    pub fn nearest_player_dist_sqr(&self, x: f64, y: f64, z: f64) -> Option<f64> {
        self.player_grid.nearest_dist_sqr(x, y, z)
    }

    /// The item grid for the mob loot pass (see [`ItemGrid`]).
    pub fn item_grid(&self) -> &ItemGrid {
        &self.item_grid
    }

    /// The entity with `eid` — the item grid's key type. Resolved through the
    /// id map, so a swap-remove between the grid rebuild and the query cannot
    /// aim the query at a different entity.
    pub fn by_eid(&self, eid: i32) -> Option<&NonPlayerEntity> {
        self.index.get(&eid).and_then(|&i| self.entries.get(i))
    }

    /// The store position of `eid` (its place in [`Self::iter`]'s order). A walk over index results sorts by it to
    /// visit entities in the same order as a whole-store walk.
    pub fn position_of(&self, eid: i32) -> Option<usize> {
        self.index.get(&eid).copied()
    }

    /// Append live non-player broad-phase candidates for an AABB query.
    /// Mutable access queues a slot for synchronization, so arbitrary movement,
    /// teleports, insertions and swap-removals are visible in the SAME tick.
    /// The caller keeps its exact box predicate and result ordering.
    pub fn nearby_entity_eids(&mut self, area: mc_data::math::Aabb, out: &mut Vec<i32>) {
        let nearby = self.nearby.get_or_insert_with(|| {
            let mut nearby = NearbyEntities::default();
            for e in &self.entries {
                nearby.insert(e);
            }
            nearby
        });
        nearby.sync(&self.entries, &self.index);
        // Every kind uses a fixed width or TYPE_DIMS. Eight is the largest
        // fixed half-width (EnderDragon); include future generated wider types.
        static MAX_HALF_WIDTH: std::sync::LazyLock<f64> = std::sync::LazyLock::new(|| {
            TYPE_DIMS.iter().fold(8.0_f64, |max, &(w, _)| max.max(f64::from(w) / 2.0))
        });
        let margin = *MAX_HALF_WIDTH;
        let lo = (area.min_x - margin, area.min_z - margin);
        let hi = (area.max_x + margin, area.max_z + margin);
        let (cx0, cz0) = entity_cell(Vec3::new(lo.0, 0.0, lo.1));
        let (cx1, cz1) = entity_cell(Vec3::new(hi.0, 0.0, hi.1));
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                if let Some(bucket) = nearby.grid.cells.get(&(cx, cz)) {
                    for &eid in bucket {
                        let e = &self.entries[self.index[&eid]];
                        if e.pos.x >= lo.0 && e.pos.x <= hi.0 && e.pos.z >= lo.1 && e.pos.z <= hi.1 {
                            out.push(eid);
                        }
                    }
                }
            }
        }
    }

    /// `nearby_entity_eids` candidates for `area`, sorted into store order (the order `iter()` yields). A caller that
    /// visits them with RNG draws or packets sees the sequence a whole-store walk gave.
    pub fn nearby_entity_eids_in_order(&mut self, area: mc_data::math::Aabb) -> Vec<i32> {
        let mut eids = Vec::new();
        self.nearby_entity_eids(area, &mut eids);
        eids.sort_unstable_by_key(|&eid| self.position_of(eid));
        eids
    }

    /// Appends the live item entities whose box can overlap the x/z square of `area`: a superset, which the caller
    /// box-tests on their live positions. The square is widened by the item's half-width, since a box reaches that far
    /// from its centre. `area` must be a few blocks wide (the merge scan is 1.25 blocks), since the walk visits one
    /// bucket per block column. The cost follows the items around `area`, not the level.
    pub fn nearby_item_eids(&mut self, area: mc_data::math::Aabb, out: &mut Vec<i32>) {
        let entries = &self.entries;
        let index = &self.index;
        let nearby = self.nearby.get_or_insert_with(|| {
            let mut nearby = NearbyEntities::default();
            for e in entries {
                nearby.insert(e);
            }
            nearby
        });
        nearby.sync(entries, index);
        let half = f64::from(EntityKind::Item.dims().0) / 2.0;
        let (x0, z0) = ((area.min_x - half).floor() as i32, (area.min_z - half).floor() as i32);
        let (x1, z1) = ((area.max_x + half).floor() as i32, (area.max_z + half).floor() as i32);
        for x in x0..=x1 {
            for z in z0..=z1 {
                if let Some(bucket) = nearby.items.get(&(x, z)) {
                    out.extend_from_slice(bucket);
                }
            }
        }
    }

    /// Rebuild the per-level item grid (once per tick, next to
    /// [`Self::rebuild_player_grid`]). Only live item entities are indexed —
    /// the same `removed` / `EntData::Item` filter `mob_pickup_pass` applied
    /// while scanning the store.
    pub fn rebuild_item_grid(&mut self) {
        self.item_grid.clear();
        if self.item_eids.is_empty() {
            return;
        }
        for &eid in &self.item_eids {
            if let Some(&idx) = self.index.get(&eid) {
                let e = &self.entries[idx];
                if !e.removed {
                    self.item_grid.insert(e.pos.x, e.pos.z, e.eid);
                }
            }
        }
    }

    /// Rebuild the per-level player grid (once per tick, before the entity
    /// pass — `gameplay::entities::tick`). Feet positions of the level's
    /// non-spectator players (`EntitySelector.NO_SPECTATORS`).
    pub fn rebuild_player_grid<'a>(&mut self, players: impl Iterator<Item = (f64, f64, f64)> + 'a) {
        self.player_grid.rebuild_from(players);
    }
}

/// Compact 40-byte SoA record of hot entity spatial data for broad-phase scans
/// (1.6 entries per 64-byte cache line vs ~1+ KiB per full `NonPlayerEntity`).
#[derive(Clone, Copy, Debug)]
pub struct EntityHot {
    pub pos: [f64; 3],
    pub eid: i32,
    pub flags: u32,
    pub half_xz: f32,
    pub height: f32,
}

impl EntityHot {
    pub const FLAG_REMOVED: u32 = 1 << 0;
    pub const FLAG_MOB: u32 = 1 << 1;

    #[inline]
    pub fn is_removed(&self) -> bool {
        (self.flags & Self::FLAG_REMOVED) != 0
    }

    #[inline]
    pub fn is_mob(&self) -> bool {
        (self.flags & Self::FLAG_MOB) != 0
    }
}

/// `BlockGetter` over loaded chunks for entity physics
/// (`mc_physics::clip`/`collide` call into the world's loaded blocks).
pub struct PhysicsWorld<'a> {
    pub world: &'a beichen_world::World,
}

impl<'a> mc_physics::BlockGetter for PhysicsWorld<'a> {
    fn block_state(&self, pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
        self.world.block_state(pos)
    }

    fn moving_piston_shapes(&self, pos: mc_data::math::BlockPos) -> Option<Vec<mc_data::math::Aabb>> {
        self.world.moving_piston(pos).map(|m| m.collision_shape())
    }

    fn collision_border(&self) -> Option<mc_physics::BorderBox> {
        self.world.collision_border
    }
}

/// [`PhysicsWorld`] for a projectile move: the same blocks, plus the level's world border for the
/// projectile clips (`clipIncludingBorder`, `CollisionGetter`).
pub struct ProjectileWorld<'a> {
    pub world: &'a beichen_world::World,
    pub border: mc_physics::BorderBox,
}

impl<'a> mc_physics::BlockGetter for ProjectileWorld<'a> {
    fn block_state(&self, pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
        self.world.block_state(pos)
    }

    fn moving_piston_shapes(&self, pos: mc_data::math::BlockPos) -> Option<Vec<mc_data::math::Aabb>> {
        self.world.moving_piston(pos).map(|m| m.collision_shape())
    }

    fn world_border(&self) -> Option<mc_physics::BorderBox> {
        Some(self.border)
    }

    fn collision_border(&self) -> Option<mc_physics::BorderBox> {
        Some(self.border)
    }
}

/// [`PhysicsWorld`] under `PistonMovingBlockEntity.NOCLIP` (set by
/// `moveEntityByPiston`): moving blocks whose movement is `direction` drop
/// their carried shape, so the entity being pushed passes through them.
pub struct PistonNoClip<'a> {
    pub world: &'a beichen_world::World,
    pub direction: u8,
}

impl<'a> mc_physics::BlockGetter for PistonNoClip<'a> {
    fn block_state(&self, pos: mc_data::math::BlockPos) -> mc_data::block::BlockState {
        self.world.block_state(pos)
    }

    fn moving_piston_shapes(&self, pos: mc_data::math::BlockPos) -> Option<Vec<mc_data::math::Aabb>> {
        self.world.moving_piston(pos).map(|m| m.collision_boxes(Some(self.direction)))
    }

    fn collision_border(&self) -> Option<mc_physics::BorderBox> {
        self.world.collision_border
    }
}

#[cfg(test)]
mod item_grid_tests {
    use super::*;

    /// A real item entity at `(x, y, z)` — the store side of what
    /// `beichen_server::gameplay::entities::spawn_item_entity` builds.
    fn item_for_test(eid: i32, x: f64, y: f64, z: f64) -> NonPlayerEntity {
        NonPlayerEntity {
            eid,
            uuid: Uuid::from_u128(eid as u128 + 1),
            kind: EntityKind::Item,
            data: EntData::Item {
                stack: mc_protocol::item::ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"),
                    count: 1,
                    patch: Default::default(),
                },
                pickup_delay: 0,
                age: 0,
                thrower: None,
                target: None,
                health: 5,
            },
            random: mc_random::GameRng::stream(0, eid as u64),
            pos: Vec3::new(x, y, z),
            vel: Vec3::default(),
            level: beichen_world::LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: INITIAL_ACCELERATION_POWER,
            passengers: Vec::new(),
            passenger_save_order: Vec::new(),
            vehicle: None,
            meta_dirty: Vec::new(),
            meta_rev: 0,
            removed: false,
            spawn_data: 0,
            tick_count: 0,
            remaining_fire_ticks: 0,
            fire_bit_sent: false,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            first_tick: true,
            item_last_move: None,
            last_known_speed: Vec3::ZERO,
            last_known_position: None,
            recent_kinetic_enemies: Default::default(),
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            custom_name: None,
            custom_name_visible: false,
            silent: false,
            no_gravity: false,
            glowing: false,
            collidable: true,
            permanently_invulnerable: false,
            invulnerable_time: 0,
            portal_cooldown: 0,
            portal_process: None,
            tags: Vec::new(),
            check_interval: 0,
        }
    }

    /// `PersistentEntitySectionManager.addEntityUuid`: one entity per UUID. A second insert is refused, so
    /// the UUID set never describes two entities and a removal frees it exactly once.
    #[test]
    fn a_duplicate_uuid_is_refused_and_the_uuid_set_survives_a_removal() {
        let mut store = EntityStore::default();
        let first = item_for_test(1, 0.0, 64.0, 0.0);
        let mut second = item_for_test(2, 1.0, 64.0, 0.0);
        second.uuid = first.uuid;
        let uuid = first.uuid;
        store.insert(first);
        let refused = store.try_insert(second).expect_err("the UUID is already stored");
        assert_eq!(refused.eid, 2, "the refused entity is handed back");
        assert_eq!(store.len(), 1, "no second copy entered the store");
        let mut third = item_for_test(3, 2.0, 64.0, 0.0);
        third.uuid = uuid;
        store.insert(third);
        assert_eq!(store.len(), 1, "`insert` refuses the duplicate too");
        assert!(store.uuid_loaded(uuid));
        store.remove(1).expect("the first copy");
        assert!(!store.uuid_loaded(uuid), "the removal freed the UUID: nothing else holds it");
        let mut again = item_for_test(5, 4.0, 64.0, 0.0);
        again.uuid = uuid;
        assert!(store.try_insert(again).is_ok(), "the freed UUID can be stored again");
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn cached_kind_dimensions_match_name_lookup() {
        let reg = mc_data::registry::registry_table("minecraft:entity_type").expect("entity registry");
        for (id, &name) in reg.entries_by_id.iter().enumerate() {
            let expected = mc_data::entity::EntityType::from_name(name)
                .map(|t| (t.width(), t.height()))
                .unwrap_or_else(|| {
                    let half = mc_physics::Kinematics::default_half_extents(name);
                    (half.x as f32 * 2.0, half.y as f32 * 2.0)
                });
            for kind in [EntityKind::Mob(id as u16), EntityKind::Boat(id as u16), EntityKind::Minecart(id as u16)] {
                assert_eq!(kind.dims(), expected, "{kind:?}: {name}");
            }
        }
        let expected = EntityKind::Mob(mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:pig").unwrap() as u16).dims();
        assert_eq!(EntityKind::Mob(u16::MAX).dims(), expected, "unknown id still resolves as pig");
    }

    #[test]
    fn nearby_grid_matches_live_scan_after_mutations() {
        use mc_data::math::Aabb;
        fn hits(store: &mut EntityStore, area: Aabb) -> Vec<i32> {
            let keep = |e: &NonPlayerEntity| {
                let (w, h) = e.kind.dims();
                let (w, h) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
                let p = e.pos;
                !e.removed && Aabb::new(p.x - w, p.y - h, p.z - w, p.x + w, p.y + h, p.z + w).intersects(&area)
            };
            let mut expected: Vec<_> = store.iter().filter(|e| keep(e)).map(|e| e.eid).collect();
            expected.sort_unstable();
            let mut candidates = Vec::new();
            store.nearby_entity_eids(area, &mut candidates);
            assert!(candidates.len() < 12, "distant entities are not box-tested: {}", candidates.len());
            candidates.retain(|&id| keep(store.get(id).unwrap()));
            candidates.sort_unstable();
            assert_eq!(candidates, expected);
            candidates
        }
        let mut store = EntityStore::default();
        for id in 0..1000 {
            store.insert(item_for_test(id, 1000.0 + f64::from(id) * 32.0, 10.0, 0.0));
        }
        // Boundary x=32 and negative z=0, plus a wide hull whose center is
        // outside both the query and its cell. All kinds enter the live grid.
        store.insert(item_for_test(1000, 31.9, 10.0, -0.1));
        let mut dragon = item_for_test(1001, 39.5, 10.0, -0.1);
        dragon.kind = EntityKind::EnderDragon;
        store.insert(dragon);
        let area = Aabb::new(31.0, 9.0, -1.0, 32.1, 11.0, 1.0);
        assert_eq!(hits(&mut store, area), vec![1000, 1001]);
        // Move into/out of the window by much more than a snapshot margin.
        store.get_mut(0).unwrap().pos = Vec3::new(31.9, 10.0, -0.1);
        store.get_mut(1000).unwrap().pos.x = -1000.0;
        assert_eq!(hits(&mut store, area), vec![0, 1001]);
        store.get_mut(1001).unwrap().removed = true;
        store.insert(item_for_test(1002, 31.9, 10.0, -0.1));
        assert_eq!(hits(&mut store, area), vec![0, 1002]);
        // Remove a dirty slot and swap a queued entry into it; then reuse eid.
        store.get_mut(0).unwrap().pos.x = 0.0;
        store.get_mut(1002).unwrap().pos.x = 31.8;
        store.remove(0).unwrap();
        store.insert(item_for_test(0, 3000.0, 10.0, 0.0));
        assert_eq!(hits(&mut store, area), vec![1002]);
        for e in store.iter_mut() {
            if e.eid == 1 {
                e.pos = Vec3::new(31.9, 10.0, -0.1);
            }
        }
        assert_eq!(hits(&mut store, area), vec![1, 1002]);
    }

    /// The item index behind `nearby_item_eids` follows moves, the `removed` flag and removals. It yields only items
    /// whose block column overlaps the query; the caller's box test does the exact filter.
    #[test]
    fn nearby_item_index_follows_moves_removals_and_removed_flag() {
        use mc_data::math::Aabb;
        let mut store = EntityStore::default();
        store.insert(item_for_test(0, 0.5, 10.0, 0.5));
        store.insert(item_for_test(1, 0.6, 10.0, 0.6));
        store.insert(item_for_test(2, 40.5, 10.0, 0.5));
        let area = Aabb::new(0.25, 9.0, 0.25, 0.75, 11.0, 0.75);
        // A box reaches half an item width past its centre, so an item centred just outside the square still overlaps it.
        store.insert(item_for_test(3, 0.95, 10.0, 0.5));
        let near = Aabb::new(1.05, 9.0, 0.25, 1.4, 11.0, 0.75);
        let mut raw = Vec::new();
        store.nearby_item_eids(near, &mut raw);
        assert!(raw.contains(&3), "an overlapping box is a candidate: {raw:?}");
        let hits = |store: &mut EntityStore| {
            let mut out = Vec::new();
            store.nearby_item_eids(area, &mut out);
            out.retain(|&id| {
                let p = store.get(id).unwrap().pos;
                p.x >= area.min_x && p.x <= area.max_x && p.z >= area.min_z && p.z <= area.max_z
            });
            out.sort_unstable();
            out
        };
        assert_eq!(hits(&mut store), vec![0, 1]);
        store.get_mut(0).unwrap().pos = Vec3::new(5.5, 10.0, 0.5);
        assert_eq!(hits(&mut store), vec![1]);
        store.get_mut(1).unwrap().removed = true;
        assert_eq!(hits(&mut store), Vec::<i32>::new());
        store.get_mut(1).unwrap().removed = false;
        store.get_mut(0).unwrap().pos = Vec3::new(0.5, 10.0, 0.5);
        assert_eq!(hits(&mut store), vec![0, 1]);
        store.remove(1);
        assert_eq!(hits(&mut store), vec![0]);
        store.get_mut(2).unwrap().pos = Vec3::new(0.6, 10.0, 0.6);
        assert_eq!(hits(&mut store), vec![0, 2]);
        store.remove(0);
        assert_eq!(hits(&mut store), vec![2]);
    }

    /// THE STALE-INDEX CASE. `EntityStore::remove` swap-removes
    /// (`entries.swap(i, last)`), so every index above a removal shifts. A grid
    /// that cached store indices and was rebuilt at the top of the tick
    /// therefore points at the WRONG ENTITY for the rest of the tick: remove
    /// the first of two items and the survivor's cached index now resolves to
    /// whatever moved into slot 0.
    ///
    /// Regression test: the query must be keyed by eid so a swap cannot re-aim it.
    #[test]
    fn a_removal_does_not_re_aim_a_later_query_at_another_entity() {
        let mut store = EntityStore::default();
        store.insert(item_for_test(1, 0.5, 201.0, 0.5));
        store.insert(item_for_test(2, 1.5, 201.0, 1.5));
        store.rebuild_item_grid();

        // Both items are candidates in the cell before anything is removed.
        let mut before = Vec::new();
        store.item_grid().for_each_in_box(
            (0.0, 0.0),
            (4.0, 4.0),
            |eid| store.by_eid(eid).map(|e| (e.pos.x, e.pos.z)),
            |eid| before.push(eid),
        );
        assert_eq!(before, vec![1, 2], "both items indexed, in store order");

        // Swap-remove the FIRST item: item 2 moves into slot 0.
        assert!(store.remove(1).is_some());

        let mut after = Vec::new();
        store.item_grid().for_each_in_box(
            (0.0, 0.0),
            (4.0, 4.0),
            |eid| store.by_eid(eid).map(|e| (e.pos.x, e.pos.z)),
            |eid| after.push(eid),
        );
        assert_eq!(
            after,
            vec![2],
            "only the survivor is a candidate; a stale index would report the\
             removed item or a different one"
        );
    }

    /// Vanilla's `LevelEntityGetter` is a live view, so an entity inserted
    /// mid-tick is visible to `getEntitiesOfClass` in the SAME tick. The grid
    /// is a cache, so `insert` must maintain it: a stack thrown between the
    /// tick's rebuild and the mob's loot pass has to be reachable at once
    /// (`advancements_wired::a_sulfur_cube_picking_up_a_thrown_stack_…`).
    #[test]
    fn an_item_inserted_mid_tick_is_visible_at_once() {
        let mut store = EntityStore::default();
        store.rebuild_item_grid();
        assert!(store.item_grid().is_empty());

        store.insert(item_for_test(3, 1.5, 201.0, 1.5));
        let mut seen = Vec::new();
        store.item_grid().for_each_in_box(
            (0.0, 0.0),
            (4.0, 4.0),
            |eid| store.by_eid(eid).map(|e| (e.pos.x, e.pos.z)),
            |eid| seen.push(eid),
        );
        assert_eq!(seen, vec![3], "a freshly inserted item is a candidate");
    }

    /// The pass only picks up items: a non-item insert must not enter the grid.
    #[test]
    fn a_non_item_insert_stays_out_of_the_grid() {
        let mut store = EntityStore::default();
        store.rebuild_item_grid();
        let mut orb = item_for_test(4, 0.5, 201.0, 0.5);
        orb.data = EntData::Orb { value: 1, age: 0, health: 5, count: 1, following_player: None };
        store.insert(orb);
        let mut seen = Vec::new();
        store.item_grid().for_each_in_box(
            (0.0, 0.0),
            (4.0, 4.0),
            |eid| store.by_eid(eid).map(|e| (e.pos.x, e.pos.z)),
            |eid| seen.push(eid),
        );
        assert!(seen.is_empty(), "orbs are the orb pass, not the loot pass");
    }

    /// The old `mob_pickup_pass` scan walked the store in order and the pickup
    /// loop takes the first item `wantsToPickUp` accepts, so `ItemGrid` must
    /// visit candidates in exactly that order. This is the property that makes
    /// the index safe: a cell-local bucket that emitted in insertion order per
    /// cell, or a `FxHashMap` iteration, would reorder pickups between two
    /// items in reach and change which one a mob takes.
    #[test]
    fn visits_candidates_in_store_order() {
        let mut grid = ItemGrid::default();
        // Deliberately cross cells (32-block cells) AND interleave x/z so a
        // naive per-cell walk would emit 0,4 then 1,2,3.
        let pos = [
            (0.5, 0.5),    // cell (0,0)
            (40.5, 0.5),   // cell (1,0)
            (0.5, 40.5),   // cell (0,1)
            (40.5, 40.5),  // cell (1,1)
            (1.5, 1.5),    // cell (0,0) again, later in the store
        ];
        for (i, (x, z)) in pos.iter().enumerate() {
            grid.insert(*x, *z, i as i32);
        }
        let mut seen = Vec::new();
        grid.for_each_in_box(
            (-1.0, -1.0),
            (41.0, 41.0),
            |eid| Some(pos[eid as usize]),
            |eid| seen.push(eid),
        );
        assert_eq!(seen, vec![0, 1, 2, 3, 4], "store order, not cell order");

        // A box that only touches cell (0,0) yields just its members, still in
        // store order (0 then 4).
        let mut near = Vec::new();
        grid.for_each_in_box((0.0, 0.0), (2.0, 2.0), |eid| Some(pos[eid as usize]), |eid| near.push(eid));
        assert_eq!(near, vec![0, 4]);

        // The box filter is inclusive on both axes and excludes the rest.
        let mut edge = Vec::new();
        grid.for_each_in_box((1.5, 1.5), (1.5, 1.5), |eid| Some(pos[eid as usize]), |eid| edge.push(eid));
        assert_eq!(edge, vec![4], "exact corner hit");
    }

    #[test]
    fn empty_grid_visits_nothing() {
        let grid = ItemGrid::default();
        let mut n = 0;
        grid.for_each_in_box((0.0, 0.0), (10.0, 10.0), |_| Some((0.0, 0.0)), |_| n += 1);
        assert_eq!(n, 0);
    }
}

#[cfg(test)]
mod shared_flag_tests {
    use super::*;
    use mc_rules::effects::EffectMap;

    fn inst(name: &str) -> mc_rules::effects::MobEffectInstance {
        mc_rules::effects::MobEffectInstance::new(
            mc_rules::effects::MobEffect::from_name(name).unwrap(),
            100,
        )
    }

    /// The three bits and nothing else, from O(1) probes.
    #[test]
    fn mob_shared_flags_sets_the_fire_invisibility_and_glowing_bits() {
        let mut effects = EffectMap::new();
        assert_eq!(mob_shared_flags(false, &effects), 0);
        assert_eq!(mob_shared_flags(true, &effects), 1, "bit 0 on fire");

        effects.insert(crate::shared_flags::INVISIBILITY_EFFECT_ID, inst("minecraft:invisibility"));
        assert_eq!(
            mob_shared_flags(false, &effects) as u8 & crate::shared_flags::INVISIBLE,
            crate::shared_flags::INVISIBLE
        );
        effects.insert(crate::shared_flags::GLOWING_EFFECT_ID, inst("minecraft:glowing"));
        let flags = mob_shared_flags(true, &effects) as u8;
        assert_eq!(flags & 1, 1, "on fire");
        assert_eq!(flags & crate::shared_flags::INVISIBLE, crate::shared_flags::INVISIBLE);
        assert_eq!(flags & crate::shared_flags::GLOWING, crate::shared_flags::GLOWING);

        // An unrelated effect sets neither.
        let mut other = EffectMap::new();
        other.insert(13u16, inst("minecraft:glowing"));
        other.clear();
        other.insert(18, inst("minecraft:poison"));
        assert_eq!(mob_shared_flags(false, &other), 0, "poison is not a shared flag");
    }

    /// The hardcoded probe ids must match the effect registry, or the bits would
    /// silently never set.
    #[test]
    fn the_effect_id_constants_match_the_registry() {
        assert_eq!(
            mc_rules::effects::MobEffect::from_name("minecraft:invisibility").unwrap().id,
            crate::shared_flags::INVISIBILITY_EFFECT_ID
        );
        assert_eq!(
            mc_rules::effects::MobEffect::from_name("minecraft:glowing").unwrap().id,
            crate::shared_flags::GLOWING_EFFECT_ID
        );
    }
}

/// `Arrow.updateColor` (`Arrow`) over `PotionContents.getColor()` (`PotionContents`).
#[cfg(test)]
mod arrow_color_tests {
    use super::arrow_color;
    use mc_protocol::item::{MobEffectInstance, PotionContents};

    fn effect(name: &str, amplifier: i32, show_particles: bool) -> MobEffectInstance {
        MobEffectInstance {
            effect: mc_data::registry::protocol_id("minecraft:mob_effect", name).expect("effect id"),
            amplifier,
            duration: 200,
            ambient: false,
            show_particles,
            show_icon: show_particles,
            hidden_effect: None,
        }
    }

    fn contents() -> PotionContents {
        PotionContents { potion: None, custom_color: None, custom_effects: Vec::new(), custom_name: None }
    }

    /// `EMPTY` contents give -1 (`Arrow`).
    #[test]
    fn empty_contents_give_minus_one() {
        assert_eq!(arrow_color(None), -1);
        assert_eq!(arrow_color(Some(&contents())), -1);
    }

    /// A potion with no effects still has a colour: `getColor()`'s water default `-13083194`.
    #[test]
    fn a_potion_without_effects_is_water_coloured() {
        let water = mc_data::registry::protocol_id("minecraft:potion", "minecraft:water").expect("water");
        let p = PotionContents { potion: Some(water), ..contents() };
        assert_eq!(arrow_color(Some(&p)), -13083194);
    }

    /// An explicit `custom_color` wins over the effects (`PotionContents.getColor`).
    #[test]
    fn custom_color_wins() {
        let p = PotionContents { custom_color: Some(0x123456), custom_effects: vec![effect("minecraft:speed", 1, true)], ..contents() };
        assert_eq!(arrow_color(Some(&p)), 0x123456);
    }

    /// Visible effects average with weight `amplifier + 1` as opaque ARGB (`getColorOptional`);
    /// a hidden effect contributes nothing.
    #[test]
    fn visible_effects_blend_by_amplifier_and_hidden_ones_are_skipped() {
        let speed = mc_rules::effects::MobEffect::from_name("minecraft:speed").expect("speed");
        let one = PotionContents { custom_effects: vec![effect("minecraft:speed", 1, true)], ..contents() };
        assert_eq!(arrow_color(Some(&one)), (0xFF00_0000u32 | (speed.color & 0xFF_FFFF)) as i32);
        let with_hidden = PotionContents {
            custom_effects: vec![effect("minecraft:speed", 1, true), effect("minecraft:strength", 9, false)],
            ..contents()
        };
        let only_speed = PotionContents { custom_effects: vec![effect("minecraft:speed", 1, true)], ..contents() };
        assert_eq!(arrow_color(Some(&with_hidden)), arrow_color(Some(&only_speed)));
    }
}

#[cfg(test)]
mod ent_data_budget {
    use super::*;

    /// `EntData` is stored inline in every `NonPlayerEntity`, so its size is paid per entity. The
    /// largest inline payload is `Item` (`ItemStack` 56 + two `Option<Uuid>` + three `i32` = 104 B,
    /// 112 with the discriminant). `ArmorStand.equipment`, `Display.kind` and `Arrow.potion` /
    /// `fired_from_weapon` are boxed so no other variant reaches past it (560 B before). A new
    /// large inline field fails here: box it, as `Mob`/`Boat`/`Minecart` already are.
    #[test]
    fn ent_data_stays_within_its_inline_budget() {
        assert!(std::mem::size_of::<EntData>() <= 112, "EntData is {} B", std::mem::size_of::<EntData>());
    }

    /// `NonPlayerEntity` is the per-entity cost of every item, arrow, XP orb and mob. It was 1072 B,
    /// 432 of them an inline `Option<Text>` (`custom_name`) that almost no entity sets and 72 of them an
    /// inline item-only lava segment. Both are boxed now (568 B). A new large cold field fails here: box
    /// it, as `custom_name` and `item_last_move` already are.
    #[test]
    fn non_player_entity_stays_within_its_inline_budget() {
        let size = std::mem::size_of::<NonPlayerEntity>();
        assert!(size <= 576, "NonPlayerEntity is {size} B");
    }
}

#[cfg(test)]
mod spatial_tile_compaction_tests {
    use super::*;

    fn test_item(eid: i32, x: f64, z: f64) -> NonPlayerEntity {
        NonPlayerEntity {
            eid,
            uuid: Uuid::from_u128(eid as u128 + 10_000),
            kind: EntityKind::Item,
            data: EntData::Item {
                stack: mc_protocol::item::ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:stone").expect("stone"),
                    count: 1,
                    patch: Default::default(),
                },
                pickup_delay: 0,
                age: 0,
                thrower: None,
                target: None,
                health: 5,
            },
            random: mc_random::GameRng::stream(0, eid as u64),
            pos: Vec3::new(x, 64.0, z),
            vel: Vec3::default(),
            level: beichen_world::LevelId(0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            owner: None,
            owner_uuid: None,
            left_owner: false,
            last_deflected_by: None,
            acceleration_power: INITIAL_ACCELERATION_POWER,
            passengers: Vec::new(),
            passenger_save_order: Vec::new(),
            vehicle: None,
            meta_dirty: Vec::new(),
            meta_rev: 0,
            removed: false,
            spawn_data: 0,
            tick_count: 0,
            remaining_fire_ticks: 0,
            fire_bit_sent: false,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: Vec3::default(),
            first_tick: true,
            item_last_move: None,
            last_known_speed: Vec3::ZERO,
            last_known_position: None,
            recent_kinetic_enemies: Default::default(),
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            custom_name: None,
            custom_name_visible: false,
            silent: false,
            no_gravity: false,
            glowing: false,
            collidable: true,
            permanently_invulnerable: false,
            invulnerable_time: 0,
            portal_cooldown: 0,
            portal_process: None,
            tags: Vec::new(),
            check_interval: 0,
        }
    }

    #[test]
    fn spatial_tile_key_groups_64x64_macro_tiles_across_negative_and_positive_coords() {
        assert_eq!(spatial_tile_key(0.0, 0.0), spatial_tile_key(63.9, 63.9));
        assert_ne!(spatial_tile_key(63.9, 0.0), spatial_tile_key(64.0, 0.0));
        assert_eq!(spatial_tile_key(-64.0, -64.0), spatial_tile_key(-0.1, -0.1));
        assert_ne!(spatial_tile_key(-0.1, 0.0), spatial_tile_key(0.0, 0.0));
        // Extreme world-border coordinates stay distinct without wrap-around.
        assert_ne!(
            spatial_tile_key(29_999_900.0, 29_999_900.0),
            spatial_tile_key(-29_999_900.0, -29_999_900.0)
        );
    }

    #[test]
    fn compact_spatial_tiles_reorders_preserves_index_and_triggers_on_cadence_or_displacement() {
        let mut store = EntityStore::default();
        // Below threshold (< 64): never compacts.
        for i in 0..32 {
            let x = if i % 2 == 0 { 256.0 } else { -256.0 };
            store.insert(test_item(i, x, (i % 5) as f64 * 64.0));
        }
        assert!(!store.compact_spatial_tiles(0));

        // Add more scattered entities to reach 128 across 8x8 macro-tiles.
        for i in 32..128 {
            let tx = ((i * 7) % 8) - 4;
            let tz = ((i * 11) % 8) - 4;
            store.insert(test_item(i, tx as f64 * 64.0 + 3.5, tz as f64 * 64.0 + 9.25));
        }

        // Prime `nearby` to verify compaction invalidates and rebuilds cleanly.
        let mut probe = Vec::new();
        store.nearby_entity_eids(mc_data::math::Aabb::new(-10.0, 60.0, -10.0, 10.0, 70.0, 10.0), &mut probe);

        // First call at tick 1 compacts into monotonic Morton order.
        assert!(store.compact_spatial_tiles(1));
        let keys: Vec<u64> = store.entries().iter().map(|e| spatial_tile_key(e.pos.x, e.pos.z)).collect();
        assert!(keys.windows(2).all(|w| w[0] <= w[1]), "entries must be sorted by Morton tile key");

        // Every eid resolves to its exact entry via `get` and `position_of`.
        for i in 0..128 {
            let e = store.get(i).expect("eid still indexed");
            assert_eq!(e.eid, i);
            let pos = store.position_of(i).expect("position_of");
            assert_eq!(store.entries()[pos].eid, i);
        }

        // Already compacted on tick 2 -> no-op.
        assert!(!store.compact_spatial_tiles(2));

        // Small displacement (< 25%) before cadence -> deferred until tick 21.
        for eid in 0..10 {
            store.get_mut(eid).unwrap().pos.x = -2048.0;
        }
        assert!(!store.compact_spatial_tiles(5));
        assert!(store.compact_spatial_tiles(21));

        // Large displacement (> 25%) triggers immediate compaction even 1 tick later.
        for eid in 0..64 {
            let x = if eid % 2 == 0 { 4096.0 } else { -4096.0 };
            store.get_mut(eid).unwrap().pos.x = x;
        }
        assert!(store.compact_spatial_tiles(22));
        let keys2: Vec<u64> = store.entries().iter().map(|e| spatial_tile_key(e.pos.x, e.pos.z)).collect();
        assert!(keys2.windows(2).all(|w| w[0] <= w[1]));

        // Verify `spatial_tile_batches` covers `0..len` contiguously without gaps.
        let mut batches = Vec::new();
        store.spatial_tile_batches(4, &mut batches);
        assert!(!batches.is_empty());
        assert_eq!(batches.first().unwrap().0, 0);
        assert_eq!(batches.last().unwrap().1, store.len());
        for w in batches.windows(2) {
            assert_eq!(w[0].1, w[1].0, "batches must be contiguous");
        }
        assert!(batches.iter().all(|&(a, b)| a < b));
    }

    #[test]
    fn spatial_islands_splits_disjoint_players_and_merges_overlapping_ones() {
        let mut islands = SpatialIslands::default();
        assert!(islands.update([(0, 0, 10), (100, 0, 10), (-100, 50, 10)].into_iter()));
        assert_eq!(islands.island_count(), 3);
        assert!(!islands.update([(100, 0, 10), (0, 0, 10), (-100, 50, 10)].into_iter()));
        assert!(islands.island_of_chunk(0, 0).is_some());
        assert!(islands.island_of_chunk(50, 50).is_none());
        assert!(islands.update([(0, 0, 10), (15, 0, 10), (-100, 50, 10)].into_iter()));
        assert_eq!(islands.island_count(), 2);
        assert_eq!(islands.island_of_chunk(0, 0), islands.island_of_chunk(15, 0));
    }

    #[test]
    fn area_cloud_custom_particle_overrides_entity_effect() {
        let instant_damage = mc_rules::effects::MobEffect::from_name("instant_damage")
            .expect("instant_damage registered");
        let effects = vec![mc_rules::effects::MobEffectInstance::with_details(
            instant_damage, 1, 1, false, true, true,
        )];
        let expected_dragon = mc_protocol::metadata::ParticleOptions::named(
            "minecraft:dragon_breath",
            mc_protocol::metadata::ParticleData::Power(1.0),
        );
        let dragon_cloud = EntData::AreaCloud {
            effects: effects.clone(),
            radius: 3.0,
            duration: 600,
            age: 0,
            owner: None,
            wait_time: 20,
            reapplication_delay: 20,
            radius_on_use: 0.0,
            radius_per_tick: 0.0,
            duration_on_use: 0,
            victims: Vec::new(),
            waiting: false,
            custom_particle: Some(Box::new(expected_dragon.clone())),
        };
        let dragon_entity = NonPlayerEntity {
            kind: EntityKind::AreaEffectCloud,
            data: dragon_cloud,
            ..test_item(1, 0.0, 0.0)
        };
        match dragon_entity.meta_value_at(10).expect("index 10 particle") {
            mc_protocol::metadata::EntityDataValue::Particle(p) => assert_eq!(p, expected_dragon),
            other => panic!("expected Particle metadata, got {other:?}"),
        }

        let potion_cloud = EntData::AreaCloud {
            effects,
            radius: 3.0,
            duration: 600,
            age: 0,
            owner: None,
            wait_time: 20,
            reapplication_delay: 20,
            radius_on_use: 0.0,
            radius_per_tick: 0.0,
            duration_on_use: 0,
            victims: Vec::new(),
            waiting: false,
            custom_particle: None,
        };
        let potion_entity = NonPlayerEntity {
            kind: EntityKind::AreaEffectCloud,
            data: potion_cloud,
            ..test_item(2, 0.0, 0.0)
        };
        let expected_potion_id = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:entity_effect").unwrap();
        match potion_entity.meta_value_at(10).expect("index 10 particle") {
            mc_protocol::metadata::EntityDataValue::Particle(p) => {
                assert_eq!(p.particle_type, expected_potion_id);
                assert!(matches!(p.data, mc_protocol::metadata::ParticleData::Color(_)));
            }
            other => panic!("expected Particle metadata, got {other:?}"),
        }
    }
}
