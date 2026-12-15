//! Vanilla `SynchedEntityData` initial values, per accessor.
//!
//! `ServerEntity` pairs an entity with `SynchedEntityData.getNonDefaultValues()`
//! (`ServerEntity`): a slot whose current value still equals
//! the one `defineSynchedData` registered never leaves the server
//! (`SynchedEntityData`). The table below is that
//! registered value, keyed by the Java class that declares the accessor
//! (`crates/data/assets/entity_data.json`; ids the same
//! `ClassTreeIdRegistry` allocation) and looked up along the entity type's
//! class chain, so an inherited slot uses its declaring class's default.
//!
//! Base `Entity` slots 0-7 and `LivingEntity`'s come from the builder in
//! `Entity` / `LivingEntity.defineSynchedData`; every other
//! value is the second argument of the class's `entityData.define(FIELD, …)`
//! in `defineSynchedData`. Subclass overrides that change an inherited
//! *default* (`getMaxAirSupply`, `getDefaultDisplayOffset`, a per-instance
//! random seed) are handled by [`type_default`] before the chain lookup.
//!
//! A missing arm means "no known default": pairing sends the slot, exactly
//! what the server did before this table existed, and the coverage test in
//! `meta_guard` keeps that from happening for any kind the server spawns.

use mc_data::math::BlockPos;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};

/// The vanilla initial value of wire `index` for entity type `type_name`.
/// `None` when the type's class chain declares no such slot, or when the
/// initial value is per instance (a random seed): such a slot is never
/// "still at its default", so pairing always sends it.
pub(crate) fn default_value(type_name: &str, index: u8) -> Option<EntityDataValue> {
    if let Some(value) = type_default(type_name, index) {
        return value;
    }
    let mut found = None;
    for class in mc_data::entity_data::classes(type_name)? {
        if let Some(value) = class_default(class, index) {
            found = Some(value);
        }
    }
    found
}

/// `SynchedEntityData.DataItem.isSetToDefault()` (`SynchedEntityData`):
/// the slot's current value equals the one `defineSynchedData` registered.
/// `Objects.equals` on the boxed value is bit equality for floats
/// (`Float.equals`), so `0.0` and `-0.0` differ and any two `NaN`s compare
/// equal — mirrored by [`same_value`].
pub(crate) fn is_default(type_name: &str, item: &EntityDataItem) -> bool {
    default_value(type_name, item.index).is_some_and(|default| same_value(&default, &item.value))
}

/// `Objects.equals`: `f32` compares as `Float.equals` (`Float.floatToIntBits`
/// equality, `-0.0 != 0.0`, `NaN == NaN`), every other variant structurally.
fn same_value(a: &EntityDataValue, b: &EntityDataValue) -> bool {
    match (a, b) {
        (EntityDataValue::Float(x), EntityDataValue::Float(y)) => float_eq(*x, *y),
        (
            EntityDataValue::Rotations(x0, x1, x2),
            EntityDataValue::Rotations(y0, y1, y2),
        ) => float_eq(*x0, *y0) && float_eq(*x1, *y1) && float_eq(*x2, *y2),
        (
            EntityDataValue::Vector3(x0, x1, x2),
            EntityDataValue::Vector3(y0, y1, y2),
        ) => float_eq(*x0, *y0) && float_eq(*x1, *y1) && float_eq(*x2, *y2),
        (
            EntityDataValue::Quaternion(x0, x1, x2, x3),
            EntityDataValue::Quaternion(y0, y1, y2, y3),
        ) => float_eq(*x0, *y0) && float_eq(*x1, *y1) && float_eq(*x2, *y2) && float_eq(*x3, *y3),
        _ => a == b,
    }
}

/// `Float.equals` (`Float`): `floatToIntBits` equality, which canonicalizes
/// every `NaN` to one bit pattern but keeps `-0.0` distinct from `0.0`.
fn float_eq(a: f32, b: f32) -> bool {
    a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
}

/// `new ItemStack(item)` — the stack `ThrowableItemProjectile`/`Fireball`/
/// `EyeOfEnder`/`FireworkRocketEntity` register as their initial value: count
/// one and no component patch (the item's own default components).
fn default_stack(name: &str) -> EntityDataValue {
    EntityDataValue::ItemStack(mc_protocol::item::Slot(Some(mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name(name).expect("default item is in the item table"),
        count: 1,
        patch: Default::default(),
    })))
}

/// `VariantUtils.getDefaultOrAny(registry, VARIANT)` for the variant/sound
/// registries: the default entry's id, which is the registry's wire id.
fn synced_entry(registry: &str, entry: &str) -> i32 {
    mc_data::synced::entry_id(registry, entry).unwrap_or(0) as i32
}

/// Subclass overrides of an inherited accessor default, checked before the
/// class chain. `Some(None)` = the initial value is per instance (random), so
/// the slot is always non-default and always sent.
fn type_default(type_name: &str, index: u8) -> Option<Option<EntityDataValue>> {
    match (type_name, index) {
        // `Axolotl.getMaxAirSupply` 6000 / `Dolphin.getMaxAirSupply` 4800
        // override `Entity.getMaxAirSupply` (300), and the base accessor is
        // registered with `this.getMaxAirSupply()` (`Entity`).
        ("minecraft:axolotl", 1) => Some(Some(EntityDataValue::Int(6000))),
        ("minecraft:dolphin", 1) => Some(Some(EntityDataValue::Int(4800))),
        // `AbstractMinecart.defineSynchedData` registers
        // `this.getDefaultDisplayOffset()` (`AbstractMinecart`);
        // `MinecartChest` 8 and `MinecartHopper` 1 override the base 6.
        ("minecraft:chest_minecart", 12) => Some(Some(EntityDataValue::Int(8))),
        ("minecraft:hopper_minecart", 12) => Some(Some(EntityDataValue::Int(1))),
        // `ZombieVillager.defineSynchedData` seeds
        // `initializeZombieVillagerData(this.random)` (`ZombieVillager`):
        // a fresh zombie villager's initial value is random, so vanilla almost
        // always sends it.
        ("minecraft:zombie_villager", 21) => Some(None),
        // `ThrowableItemProjectile.defineSynchedData` registers
        // `new ItemStack(this.getDefaultItem())` (`ThrowableItemProjectile`);
        // each concrete projectile names its item.
        ("minecraft:snowball", 8) => Some(Some(default_stack("minecraft:snowball"))),
        ("minecraft:ice_ball", 8) => Some(Some(default_stack("minecraft:ice_ball"))),
        ("minecraft:egg", 8) => Some(Some(default_stack("minecraft:egg"))),
        ("minecraft:ender_pearl", 8) => Some(Some(default_stack("minecraft:ender_pearl"))),
        ("minecraft:experience_bottle", 8) => Some(Some(default_stack("minecraft:experience_bottle"))),
        ("minecraft:splash_potion", 8) => Some(Some(default_stack("minecraft:splash_potion"))),
        ("minecraft:lingering_potion", 8) => Some(Some(default_stack("minecraft:lingering_potion"))),
        _ => None,
    }
}

/// The value `class` registers for accessor `index` in its
/// `defineSynchedData` (the base `Entity` slots come from the builder in the
/// `Entity` constructor, `Entity`). Arms are grouped by the Java
/// class that declares the accessor; the chain walk in [`default_value`]
/// picks the declaring class for a type.
fn class_default(class: &str, index: u8) -> Option<EntityDataValue> {
    match (class, index) {
        // net.minecraft.world.entity.AgeableMob
        ("net.minecraft.world.entity.AgeableMob", 16) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.AgeableMob", 17) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.AreaEffectCloud
        ("net.minecraft.world.entity.AreaEffectCloud", 8) => Some(EntityDataValue::Float(3.0)),
        ("net.minecraft.world.entity.AreaEffectCloud", 9) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.AreaEffectCloud", 10) => Some(EntityDataValue::Particle(ParticleOptions::named("minecraft:entity_effect", ParticleData::Color(-1)))),
        // net.minecraft.world.entity.Avatar
        ("net.minecraft.world.entity.Avatar", 15) => Some(EntityDataValue::HumanoidArm(1)),
        ("net.minecraft.world.entity.Avatar", 16) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.Display
        ("net.minecraft.world.entity.Display", 8) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.Display", 9) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.Display", 10) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.Display", 11) => Some(EntityDataValue::Vector3(0.0, 0.0, 0.0)),
        ("net.minecraft.world.entity.Display", 12) => Some(EntityDataValue::Vector3(1.0, 1.0, 1.0)),
        ("net.minecraft.world.entity.Display", 13) => Some(EntityDataValue::Quaternion(0.0, 0.0, 0.0, 1.0)),
        ("net.minecraft.world.entity.Display", 14) => Some(EntityDataValue::Quaternion(0.0, 0.0, 0.0, 1.0)),
        ("net.minecraft.world.entity.Display", 15) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.Display", 16) => Some(EntityDataValue::Int(-1)),
        ("net.minecraft.world.entity.Display", 17) => Some(EntityDataValue::Float(1.0)),
        ("net.minecraft.world.entity.Display", 18) => Some(EntityDataValue::Float(0.0)),
        ("net.minecraft.world.entity.Display", 19) => Some(EntityDataValue::Float(1.0)),
        ("net.minecraft.world.entity.Display", 20) => Some(EntityDataValue::Float(0.0)),
        ("net.minecraft.world.entity.Display", 21) => Some(EntityDataValue::Float(0.0)),
        ("net.minecraft.world.entity.Display", 22) => Some(EntityDataValue::Int(-1)),
        // net.minecraft.world.entity.Display$BlockDisplay
        ("net.minecraft.world.entity.Display$BlockDisplay", 23) => Some(EntityDataValue::BlockState(mc_data::block::BlockState::AIR)),
        // net.minecraft.world.entity.Display$ItemDisplay
        ("net.minecraft.world.entity.Display$ItemDisplay", 23) => Some(EntityDataValue::ItemStack(mc_protocol::item::Slot(None))),
        ("net.minecraft.world.entity.Display$ItemDisplay", 24) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.Display$TextDisplay
        ("net.minecraft.world.entity.Display$TextDisplay", 23) => Some(EntityDataValue::Component(Box::new(mc_protocol::text::Text::default()))),
        ("net.minecraft.world.entity.Display$TextDisplay", 24) => Some(EntityDataValue::Int(200)),
        ("net.minecraft.world.entity.Display$TextDisplay", 25) => Some(EntityDataValue::Int(1073741824)),
        ("net.minecraft.world.entity.Display$TextDisplay", 26) => Some(EntityDataValue::Byte(-1)),
        ("net.minecraft.world.entity.Display$TextDisplay", 27) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.Entity
        ("net.minecraft.world.entity.Entity", 0) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.Entity", 1) => Some(EntityDataValue::Int(300)),
        ("net.minecraft.world.entity.Entity", 2) => Some(EntityDataValue::OptionalComponent(None)),
        ("net.minecraft.world.entity.Entity", 3) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.Entity", 4) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.Entity", 5) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.Entity", 6) => Some(EntityDataValue::Pose(0)),
        ("net.minecraft.world.entity.Entity", 7) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.ExperienceOrb
        ("net.minecraft.world.entity.ExperienceOrb", 8) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.Interaction
        ("net.minecraft.world.entity.Interaction", 8) => Some(EntityDataValue::Float(1.0)),
        ("net.minecraft.world.entity.Interaction", 9) => Some(EntityDataValue::Float(1.0)),
        ("net.minecraft.world.entity.Interaction", 10) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.LivingEntity
        ("net.minecraft.world.entity.LivingEntity", 8) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.LivingEntity", 9) => Some(EntityDataValue::Float(1.0)),
        ("net.minecraft.world.entity.LivingEntity", 10) => Some(EntityDataValue::Particles(Vec::new())),
        ("net.minecraft.world.entity.LivingEntity", 11) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.LivingEntity", 12) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.LivingEntity", 13) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.LivingEntity", 14) => Some(EntityDataValue::OptionalBlockPos(None)),
        // net.minecraft.world.entity.Mob
        ("net.minecraft.world.entity.Mob", 15) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.OminousItemSpawner
        ("net.minecraft.world.entity.OminousItemSpawner", 8) => Some(EntityDataValue::ItemStack(mc_protocol::item::Slot(None))),
        // net.minecraft.world.entity.TamableAnimal
        ("net.minecraft.world.entity.TamableAnimal", 18) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.TamableAnimal", 19) => Some(EntityDataValue::OptionalLivingEntity(0, None)),
        // net.minecraft.world.entity.ambient.Bat
        ("net.minecraft.world.entity.ambient.Bat", 16) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.animal.allay.Allay
        ("net.minecraft.world.entity.animal.allay.Allay", 16) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.allay.Allay", 17) => Some(EntityDataValue::Boolean(true)),
        // net.minecraft.world.entity.animal.armadillo.Armadillo
        ("net.minecraft.world.entity.animal.armadillo.Armadillo", 18) => Some(EntityDataValue::ArmadilloState(0)),
        // net.minecraft.world.entity.animal.axolotl.Axolotl
        ("net.minecraft.world.entity.animal.axolotl.Axolotl", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.axolotl.Axolotl", 19) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.axolotl.Axolotl", 20) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.bee.Bee
        ("net.minecraft.world.entity.animal.bee.Bee", 18) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.animal.bee.Bee", 19) => Some(EntityDataValue::Long(-1)),
        // net.minecraft.world.entity.animal.camel.Camel
        ("net.minecraft.world.entity.animal.camel.Camel", 19) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.camel.Camel", 20) => Some(EntityDataValue::Long(0)),
        // net.minecraft.world.entity.animal.chicken.Chicken
        ("net.minecraft.world.entity.animal.chicken.Chicken", 18) => Some(EntityDataValue::VariantHolder { kind: 30, holder: synced_entry("minecraft:chicken_variant", "minecraft:temperate") }),
        ("net.minecraft.world.entity.animal.chicken.Chicken", 19) => Some(EntityDataValue::VariantHolder { kind: 31, holder: synced_entry("minecraft:chicken_sound_variant", "minecraft:classic") }),
        // net.minecraft.world.entity.animal.cow.Cow
        ("net.minecraft.world.entity.animal.cow.Cow", 18) => Some(EntityDataValue::VariantHolder { kind: 23, holder: synced_entry("minecraft:cow_variant", "minecraft:temperate") }),
        ("net.minecraft.world.entity.animal.cow.Cow", 19) => Some(EntityDataValue::VariantHolder { kind: 24, holder: synced_entry("minecraft:cow_sound_variant", "minecraft:classic") }),
        // net.minecraft.world.entity.animal.cow.MushroomCow
        ("net.minecraft.world.entity.animal.cow.MushroomCow", 18) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.dolphin.Dolphin
        ("net.minecraft.world.entity.animal.dolphin.Dolphin", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.dolphin.Dolphin", 19) => Some(EntityDataValue::Int(2400)),
        // net.minecraft.world.entity.animal.equine.AbstractChestedHorse
        ("net.minecraft.world.entity.animal.equine.AbstractChestedHorse", 19) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.equine.AbstractHorse
        ("net.minecraft.world.entity.animal.equine.AbstractHorse", 18) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.animal.equine.Horse
        ("net.minecraft.world.entity.animal.equine.Horse", 19) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.equine.Llama
        ("net.minecraft.world.entity.animal.equine.Llama", 20) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.equine.Llama", 21) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.feline.Cat
        ("net.minecraft.world.entity.animal.feline.Cat", 20) => Some(EntityDataValue::VariantHolder { kind: 21, holder: synced_entry("minecraft:cat_variant", "minecraft:black") }),
        ("net.minecraft.world.entity.animal.feline.Cat", 21) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.feline.Cat", 22) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.feline.Cat", 23) => Some(EntityDataValue::Int(14)),
        ("net.minecraft.world.entity.animal.feline.Cat", 24) => Some(EntityDataValue::VariantHolder { kind: 22, holder: synced_entry("minecraft:cat_sound_variant", "minecraft:classic") }),
        // net.minecraft.world.entity.animal.feline.Ocelot
        ("net.minecraft.world.entity.animal.feline.Ocelot", 18) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.fish.AbstractFish
        ("net.minecraft.world.entity.animal.fish.AbstractFish", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.fish.Pufferfish
        ("net.minecraft.world.entity.animal.fish.Pufferfish", 17) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.fish.Salmon
        ("net.minecraft.world.entity.animal.fish.Salmon", 17) => Some(EntityDataValue::Int(1)),
        // net.minecraft.world.entity.animal.fish.TropicalFish
        ("net.minecraft.world.entity.animal.fish.TropicalFish", 17) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.fox.Fox
        ("net.minecraft.world.entity.animal.fox.Fox", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.fox.Fox", 19) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.animal.fox.Fox", 20) => Some(EntityDataValue::OptionalLivingEntity(0, None)),
        ("net.minecraft.world.entity.animal.fox.Fox", 21) => Some(EntityDataValue::OptionalLivingEntity(0, None)),
        // net.minecraft.world.entity.animal.frog.Frog
        ("net.minecraft.world.entity.animal.frog.Frog", 18) => Some(EntityDataValue::VariantHolder { kind: 27, holder: synced_entry("minecraft:frog_variant", "minecraft:temperate") }),
        ("net.minecraft.world.entity.animal.frog.Frog", 19) => Some(EntityDataValue::OptionalUnsignedInt(None)),
        // net.minecraft.world.entity.animal.frog.Tadpole
        ("net.minecraft.world.entity.animal.frog.Tadpole", 17) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.goat.Goat
        ("net.minecraft.world.entity.animal.goat.Goat", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.goat.Goat", 19) => Some(EntityDataValue::Boolean(true)),
        ("net.minecraft.world.entity.animal.goat.Goat", 20) => Some(EntityDataValue::Boolean(true)),
        // net.minecraft.world.entity.animal.golem.CopperGolem
        ("net.minecraft.world.entity.animal.golem.CopperGolem", 16) => Some(EntityDataValue::WeatheringCopperState(0)),
        ("net.minecraft.world.entity.animal.golem.CopperGolem", 17) => Some(EntityDataValue::CopperGolemState(0)),
        // net.minecraft.world.entity.animal.golem.IronGolem
        ("net.minecraft.world.entity.animal.golem.IronGolem", 16) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.animal.golem.SnowGolem
        ("net.minecraft.world.entity.animal.golem.SnowGolem", 16) => Some(EntityDataValue::Byte(16)),
        // net.minecraft.world.entity.animal.happyghast.HappyGhast
        ("net.minecraft.world.entity.animal.happyghast.HappyGhast", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.happyghast.HappyGhast", 19) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.nautilus.AbstractNautilus
        ("net.minecraft.world.entity.animal.nautilus.AbstractNautilus", 20) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.nautilus.ZombieNautilus
        ("net.minecraft.world.entity.animal.nautilus.ZombieNautilus", 21) => Some(EntityDataValue::VariantHolder { kind: 32, holder: synced_entry("minecraft:zombie_nautilus_variant", "minecraft:temperate") }),
        // net.minecraft.world.entity.animal.panda.Panda
        ("net.minecraft.world.entity.animal.panda.Panda", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.panda.Panda", 19) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.panda.Panda", 20) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.panda.Panda", 21) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.animal.panda.Panda", 22) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.animal.panda.Panda", 23) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.animal.parrot.Parrot
        ("net.minecraft.world.entity.animal.parrot.Parrot", 20) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.pig.Pig
        ("net.minecraft.world.entity.animal.pig.Pig", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.animal.pig.Pig", 19) => Some(EntityDataValue::VariantHolder { kind: 28, holder: synced_entry("minecraft:pig_variant", "minecraft:temperate") }),
        ("net.minecraft.world.entity.animal.pig.Pig", 20) => Some(EntityDataValue::VariantHolder { kind: 29, holder: synced_entry("minecraft:pig_sound_variant", "minecraft:classic") }),
        // net.minecraft.world.entity.animal.polarbear.PolarBear
        ("net.minecraft.world.entity.animal.polarbear.PolarBear", 18) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.rabbit.Rabbit
        ("net.minecraft.world.entity.animal.rabbit.Rabbit", 18) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.sheep.Sheep
        ("net.minecraft.world.entity.animal.sheep.Sheep", 18) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.animal.sniffer.Sniffer
        ("net.minecraft.world.entity.animal.sniffer.Sniffer", 18) => Some(EntityDataValue::SnifferState(0)),
        ("net.minecraft.world.entity.animal.sniffer.Sniffer", 19) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.squid.GlowSquid
        ("net.minecraft.world.entity.animal.squid.GlowSquid", 18) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.animal.turtle.Turtle
        ("net.minecraft.world.entity.animal.turtle.Turtle", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.turtle.Turtle", 19) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.animal.wolf.Wolf
        ("net.minecraft.world.entity.animal.wolf.Wolf", 20) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.animal.wolf.Wolf", 21) => Some(EntityDataValue::Int(14)),
        ("net.minecraft.world.entity.animal.wolf.Wolf", 22) => Some(EntityDataValue::Long(-1)),
        ("net.minecraft.world.entity.animal.wolf.Wolf", 23) => Some(EntityDataValue::VariantHolder { kind: 25, holder: synced_entry("minecraft:wolf_variant", "minecraft:pale") }),
        ("net.minecraft.world.entity.animal.wolf.Wolf", 24) => Some(EntityDataValue::VariantHolder { kind: 26, holder: synced_entry("minecraft:wolf_sound_variant", "minecraft:classic") }),
        // net.minecraft.world.entity.boss.enderdragon.EndCrystal
        ("net.minecraft.world.entity.boss.enderdragon.EndCrystal", 8) => Some(EntityDataValue::OptionalBlockPos(None)),
        ("net.minecraft.world.entity.boss.enderdragon.EndCrystal", 9) => Some(EntityDataValue::Boolean(true)),
        // net.minecraft.world.entity.boss.enderdragon.EnderDragon
        ("net.minecraft.world.entity.boss.enderdragon.EnderDragon", 16) => Some(EntityDataValue::Int(10)),
        // net.minecraft.world.entity.boss.wither.WitherBoss
        ("net.minecraft.world.entity.boss.wither.WitherBoss", 16) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.boss.wither.WitherBoss", 17) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.boss.wither.WitherBoss", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.boss.wither.WitherBoss", 19) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.decoration.ArmorStand
        ("net.minecraft.world.entity.decoration.ArmorStand", 15) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.decoration.ArmorStand", 16) => Some(EntityDataValue::Rotations(0.0, 0.0, 0.0)),
        ("net.minecraft.world.entity.decoration.ArmorStand", 17) => Some(EntityDataValue::Rotations(0.0, 0.0, 0.0)),
        ("net.minecraft.world.entity.decoration.ArmorStand", 18) => Some(EntityDataValue::Rotations(-10.0, 0.0, -10.0)),
        ("net.minecraft.world.entity.decoration.ArmorStand", 19) => Some(EntityDataValue::Rotations(-15.0, 0.0, 10.0)),
        ("net.minecraft.world.entity.decoration.ArmorStand", 20) => Some(EntityDataValue::Rotations(-1.0, 0.0, -1.0)),
        ("net.minecraft.world.entity.decoration.ArmorStand", 21) => Some(EntityDataValue::Rotations(1.0, 0.0, 1.0)),
        // net.minecraft.world.entity.decoration.Cushion
        ("net.minecraft.world.entity.decoration.Cushion", 8) => Some(EntityDataValue::DyeColor(0)),
        // net.minecraft.world.entity.decoration.HangingEntity
        ("net.minecraft.world.entity.decoration.HangingEntity", 8) => Some(EntityDataValue::Direction(mc_protocol::Direction(3))),
        // net.minecraft.world.entity.decoration.ItemFrame
        ("net.minecraft.world.entity.decoration.ItemFrame", 9) => Some(EntityDataValue::ItemStack(mc_protocol::item::Slot(None))),
        ("net.minecraft.world.entity.decoration.ItemFrame", 10) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.decoration.Mannequin
        ("net.minecraft.world.entity.decoration.Mannequin", 17) => Some(EntityDataValue::ResolvableProfile(Box::new(mc_protocol::item::ResolvableProfile { profile: mc_protocol::item::ProfileOrPartial::Partial(mc_protocol::item::PartialProfile { name: None, id: None, properties: Vec::new() }), skin_patch: mc_protocol::item::PlayerSkinPatch::default() }))),
        ("net.minecraft.world.entity.decoration.Mannequin", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.decoration.Mannequin", 19) => Some(EntityDataValue::OptionalComponent(Some(Box::new(mc_protocol::text::Text::translatable("entity.minecraft.mannequin.label"))))),
        // net.minecraft.world.entity.decoration.painting.Painting
        ("net.minecraft.world.entity.decoration.painting.Painting", 9) => Some(EntityDataValue::PaintingVariant(0)),
        // net.minecraft.world.entity.item.FallingBlockEntity
        ("net.minecraft.world.entity.item.FallingBlockEntity", 8) => Some(EntityDataValue::BlockPos(BlockPos { x: 0, y: 0, z: 0 })),
        // net.minecraft.world.entity.item.ItemEntity
        ("net.minecraft.world.entity.item.ItemEntity", 8) => Some(EntityDataValue::ItemStack(mc_protocol::item::Slot(None))),
        // net.minecraft.world.entity.item.PrimedTnt
        ("net.minecraft.world.entity.item.PrimedTnt", 8) => Some(EntityDataValue::Int(80)),
        ("net.minecraft.world.entity.item.PrimedTnt", 9) => Some(EntityDataValue::BlockState(mc_data::block::Block::from_name("minecraft:tnt").map(|b| b.default_state()).unwrap_or(mc_data::block::BlockState::AIR))),
        // net.minecraft.world.entity.monster.Blaze
        ("net.minecraft.world.entity.monster.Blaze", 16) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.monster.Creeper
        ("net.minecraft.world.entity.monster.Creeper", 16) => Some(EntityDataValue::Int(-1)),
        ("net.minecraft.world.entity.monster.Creeper", 17) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.Creeper", 18) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.Enderman
        ("net.minecraft.world.entity.monster.Enderman", 16) => Some(EntityDataValue::OptionalBlockState(None)),
        ("net.minecraft.world.entity.monster.Enderman", 17) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.Enderman", 18) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.Ghast
        ("net.minecraft.world.entity.monster.Ghast", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.Guardian
        ("net.minecraft.world.entity.monster.Guardian", 16) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.Guardian", 17) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.monster.Phantom
        ("net.minecraft.world.entity.monster.Phantom", 16) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.monster.Shulker
        ("net.minecraft.world.entity.monster.Shulker", 16) => Some(EntityDataValue::Direction(mc_protocol::Direction(0))),
        ("net.minecraft.world.entity.monster.Shulker", 17) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.monster.Shulker", 18) => Some(EntityDataValue::Byte(16)),
        // net.minecraft.world.entity.monster.Strider
        ("net.minecraft.world.entity.monster.Strider", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.monster.Strider", 19) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.Vex
        ("net.minecraft.world.entity.monster.Vex", 16) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.monster.Witch
        ("net.minecraft.world.entity.monster.Witch", 17) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.Zoglin
        ("net.minecraft.world.entity.monster.Zoglin", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.creaking.Creaking
        ("net.minecraft.world.entity.monster.creaking.Creaking", 16) => Some(EntityDataValue::Boolean(true)),
        ("net.minecraft.world.entity.monster.creaking.Creaking", 17) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.creaking.Creaking", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.creaking.Creaking", 19) => Some(EntityDataValue::OptionalBlockPos(None)),
        // net.minecraft.world.entity.monster.cubemob.AbstractCubeMob
        ("net.minecraft.world.entity.monster.cubemob.AbstractCubeMob", 18) => Some(EntityDataValue::Int(1)),
        // net.minecraft.world.entity.monster.cubemob.SulfurCube
        ("net.minecraft.world.entity.monster.cubemob.SulfurCube", 19) => Some(EntityDataValue::Int(-1)),
        ("net.minecraft.world.entity.monster.cubemob.SulfurCube", 20) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.hoglin.Hoglin
        ("net.minecraft.world.entity.monster.hoglin.Hoglin", 18) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.illager.Pillager
        ("net.minecraft.world.entity.monster.illager.Pillager", 17) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.illager.SpellcasterIllager
        ("net.minecraft.world.entity.monster.illager.SpellcasterIllager", 17) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.monster.piglin.AbstractPiglin
        ("net.minecraft.world.entity.monster.piglin.AbstractPiglin", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.piglin.Piglin
        ("net.minecraft.world.entity.monster.piglin.Piglin", 17) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.piglin.Piglin", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.piglin.Piglin", 19) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.skeleton.Bogged
        ("net.minecraft.world.entity.monster.skeleton.Bogged", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.skeleton.Skeleton
        ("net.minecraft.world.entity.monster.skeleton.Skeleton", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.monster.spider.Spider
        ("net.minecraft.world.entity.monster.spider.Spider", 16) => Some(EntityDataValue::Byte(0)),
        // net.minecraft.world.entity.monster.warden.Warden
        ("net.minecraft.world.entity.monster.warden.Warden", 16) => Some(EntityDataValue::Int(0)),
        // Zombie (26.4 adds DATA_FROSTBITE_CONVERSION_ID at 19)
        ("net.minecraft.world.entity.monster.zombie.Zombie", 16) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.zombie.Zombie", 17) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.monster.zombie.Zombie", 18) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.zombie.Zombie", 19) => Some(EntityDataValue::Boolean(false)),
        // ZombieVillager (26.4 shifted +1 to 20..=22)
        ("net.minecraft.world.entity.monster.zombie.ZombieVillager", 20) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.monster.zombie.ZombieVillager", 22) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.npc.villager.AbstractVillager
        ("net.minecraft.world.entity.npc.villager.AbstractVillager", 18) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.npc.villager.Villager
        ("net.minecraft.world.entity.npc.villager.Villager", 19) => Some(super::living::villager_data_value("minecraft:plains", "minecraft:none", 1)),
        ("net.minecraft.world.entity.npc.villager.Villager", 20) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.player.Player
        ("net.minecraft.world.entity.player.Player", 17) => Some(EntityDataValue::Float(0.0)),
        ("net.minecraft.world.entity.player.Player", 18) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.player.Player", 19) => Some(EntityDataValue::OptionalUnsignedInt(None)),
        ("net.minecraft.world.entity.player.Player", 20) => Some(EntityDataValue::OptionalUnsignedInt(None)),
        // net.minecraft.world.entity.projectile.EyeOfEnder
        ("net.minecraft.world.entity.projectile.EyeOfEnder", 8) => Some(default_stack("minecraft:ender_eye")),
        // net.minecraft.world.entity.projectile.FireworkRocketEntity
        ("net.minecraft.world.entity.projectile.FireworkRocketEntity", 8) => Some(default_stack("minecraft:firework_rocket")),
        ("net.minecraft.world.entity.projectile.FireworkRocketEntity", 9) => Some(EntityDataValue::OptionalUnsignedInt(None)),
        ("net.minecraft.world.entity.projectile.FireworkRocketEntity", 10) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.projectile.FishingHook
        ("net.minecraft.world.entity.projectile.FishingHook", 8) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.projectile.FishingHook", 9) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.projectile.arrow.AbstractArrow
        ("net.minecraft.world.entity.projectile.arrow.AbstractArrow", 8) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.projectile.arrow.AbstractArrow", 9) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.projectile.arrow.AbstractArrow", 10) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.projectile.arrow.Arrow
        ("net.minecraft.world.entity.projectile.arrow.Arrow", 11) => Some(EntityDataValue::Int(-1)),
        // net.minecraft.world.entity.projectile.arrow.ThrownTrident
        ("net.minecraft.world.entity.projectile.arrow.ThrownTrident", 11) => Some(EntityDataValue::Byte(0)),
        ("net.minecraft.world.entity.projectile.arrow.ThrownTrident", 12) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.projectile.hurtingprojectile.Fireball
        ("net.minecraft.world.entity.projectile.hurtingprojectile.Fireball", 8) => Some(default_stack("minecraft:fire_charge")),
        // net.minecraft.world.entity.projectile.hurtingprojectile.WitherSkull
        ("net.minecraft.world.entity.projectile.hurtingprojectile.WitherSkull", 8) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.raid.Raider
        ("net.minecraft.world.entity.raid.Raider", 16) => Some(EntityDataValue::Boolean(false)),
        // net.minecraft.world.entity.vehicle.VehicleEntity
        ("net.minecraft.world.entity.vehicle.VehicleEntity", 8) => Some(EntityDataValue::Int(0)),
        ("net.minecraft.world.entity.vehicle.VehicleEntity", 9) => Some(EntityDataValue::Int(1)),
        ("net.minecraft.world.entity.vehicle.VehicleEntity", 10) => Some(EntityDataValue::Float(0.0)),
        // net.minecraft.world.entity.vehicle.boat.AbstractBoat
        ("net.minecraft.world.entity.vehicle.boat.AbstractBoat", 11) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.vehicle.boat.AbstractBoat", 12) => Some(EntityDataValue::Boolean(false)),
        ("net.minecraft.world.entity.vehicle.boat.AbstractBoat", 13) => Some(EntityDataValue::Int(0)),
        // net.minecraft.world.entity.vehicle.minecart.AbstractMinecart
        ("net.minecraft.world.entity.vehicle.minecart.AbstractMinecart", 11) => Some(EntityDataValue::OptionalBlockState(None)),
        ("net.minecraft.world.entity.vehicle.minecart.AbstractMinecart", 12) => Some(EntityDataValue::Int(6)),
        // net.minecraft.world.entity.vehicle.minecart.MinecartCommandBlock
        ("net.minecraft.world.entity.vehicle.minecart.MinecartCommandBlock", 13) => Some(EntityDataValue::String(String::new())),
        ("net.minecraft.world.entity.vehicle.minecart.MinecartCommandBlock", 14) => Some(EntityDataValue::Component(Box::new(mc_protocol::text::Text::default()))),
        // net.minecraft.world.entity.vehicle.minecart.MinecartFurnace
        ("net.minecraft.world.entity.vehicle.minecart.MinecartFurnace", 13) => Some(EntityDataValue::Boolean(false)),
        _ => None,
    }
}
