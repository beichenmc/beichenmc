//! Per-type hurt and death sounds: the `getHurtSound`/`getDeathSound` overrides of each mob class, with the
//! `LivingEntity` defaults (`GENERIC_HURT`/`GENERIC_DEATH`, `LivingEntity` and the hurt override).
//!
//! The cow, pig, chicken, wolf and cat families read a data-driven sound set (`CowSoundVariant`, `PigSoundVariant`,
//! `ChickenSoundVariant`, `WolfSoundVariant`, `CatSoundVariant`). Their ids come from the synced registries
//! (`data/assets/synced_registries.json`, the `*_sound_variant` entries), and the adult and baby sets are listed below.
//! Vanilla draws the variant at spawn; the port keeps the stored `sound_variant` and falls back to `classic`.

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;

/// `LivingEntity.getHurtSound`'s default (`minecraft:entity.generic.hurt`).
pub const GENERIC_HURT: &str = "minecraft:entity.generic.hurt";
/// `LivingEntity.getDeathSound`'s default (`minecraft:entity.generic.death`).
pub const GENERIC_DEATH: &str = "minecraft:entity.generic.death";
/// `Monster`'s hurt and death (`Monster`): the hostile families without their own override (the giant).
const HOSTILE_HURT: &str = "minecraft:entity.hostile.hurt";
const HOSTILE_DEATH: &str = "minecraft:entity.hostile.death";

/// The variant's sound-set key (`classic` when no variant is stored), with any `minecraft:` prefix removed.
fn set_key(sound_variant: &Option<String>) -> &str {
    match sound_variant.as_deref() {
        Some(s) => s.strip_prefix("minecraft:").unwrap_or(s),
        None => "classic",
    }
}

/// `CowSoundVariants` (registry `cow_sound_variant`): the cow's hurt/death. `AbstractCow.getSoundSet` is the classic
/// set (`AbstractCow`); the cow overrides it with the stored variant (`Cow`).
fn cow_hurt(key: &str) -> &'static str {
    if key == "moody" { "minecraft:entity.cow_moody.hurt" } else { "minecraft:entity.cow.hurt" }
}

fn cow_death(key: &str) -> &'static str {
    if key == "moody" { "minecraft:entity.cow_moody.death" } else { "minecraft:entity.cow.death" }
}

/// `PigSoundVariants` (registry `pig_sound_variant`): the adult set by key; every baby pig uses `baby_pig`.
fn pig_hurt(key: &str, baby: bool) -> &'static str {
    match (baby, key) {
        (true, _) => "minecraft:entity.baby_pig.hurt",
        (false, "big") => "minecraft:entity.pig_big.hurt",
        (false, "mini") => "minecraft:entity.pig_mini.hurt",
        (false, _) => "minecraft:entity.pig.hurt",
    }
}

fn pig_death(key: &str, baby: bool) -> &'static str {
    match (baby, key) {
        (true, _) => "minecraft:entity.baby_pig.death",
        (false, "big") => "minecraft:entity.pig_big.death",
        (false, "mini") => "minecraft:entity.pig_mini.death",
        (false, _) => "minecraft:entity.pig.death",
    }
}

/// `ChickenSoundVariants` (registry `chicken_sound_variant`): `picky` is the adult alternative; babies share one set.
fn chicken_hurt(key: &str, baby: bool) -> &'static str {
    match (baby, key) {
        (true, _) => "minecraft:entity.baby_chicken.hurt",
        (false, "picky") => "minecraft:entity.chicken_picky.hurt",
        (false, _) => "minecraft:entity.chicken.hurt",
    }
}

fn chicken_death(key: &str, baby: bool) -> &'static str {
    match (baby, key) {
        (true, _) => "minecraft:entity.baby_chicken.death",
        (false, "picky") => "minecraft:entity.chicken_picky.death",
        (false, _) => "minecraft:entity.chicken.death",
    }
}

/// `WolfSoundVariants` (registry `wolf_sound_variant`): the adult set by key; babies share `baby_wolf`.
fn wolf_hurt(key: &str, baby: bool) -> &'static str {
    if baby {
        return "minecraft:entity.baby_wolf.hurt";
    }
    match key {
        "angry" => "minecraft:entity.wolf_angry.hurt",
        "big" => "minecraft:entity.wolf_big.hurt",
        "cute" => "minecraft:entity.wolf_cute.hurt",
        "grumpy" => "minecraft:entity.wolf_grumpy.hurt",
        "puglin" => "minecraft:entity.wolf_puglin.hurt",
        "sad" => "minecraft:entity.wolf_sad.hurt",
        _ => "minecraft:entity.wolf.hurt",
    }
}

fn wolf_death(key: &str, baby: bool) -> &'static str {
    if baby {
        return "minecraft:entity.baby_wolf.death";
    }
    match key {
        "angry" => "minecraft:entity.wolf_angry.death",
        "big" => "minecraft:entity.wolf_big.death",
        "cute" => "minecraft:entity.wolf_cute.death",
        "grumpy" => "minecraft:entity.wolf_grumpy.death",
        "puglin" => "minecraft:entity.wolf_puglin.death",
        "sad" => "minecraft:entity.wolf_sad.death",
        _ => "minecraft:entity.wolf.death",
    }
}

/// `CatSoundVariants` (registry `cat_sound_variant`): `royal` is the adult alternative; babies share `baby_cat`.
fn cat_hurt(key: &str, baby: bool) -> &'static str {
    match (baby, key) {
        (true, _) => "minecraft:entity.baby_cat.hurt",
        (false, "royal") => "minecraft:entity.cat_royal.hurt",
        (false, _) => "minecraft:entity.cat.hurt",
    }
}

fn cat_death(key: &str, baby: bool) -> &'static str {
    match (baby, key) {
        (true, _) => "minecraft:entity.baby_cat.death",
        (false, "royal") => "minecraft:entity.cat_royal.death",
        (false, _) => "minecraft:entity.cat.death",
    }
}

/// `Cat.getAmbientSound` (`Cat`): the caller has already applied the tame/love gate
/// and, only for a tame cat not in love, the one `nextInt(4)` purreow roll.
pub fn cat_ambient(mob: &MobData, tame: bool, in_love: bool, purreow: bool) -> &'static str {
    let MobVariant::Cat { sound_variant, .. } = &mob.variant else { return "minecraft:entity.cat.ambient" };
    let baby = crate::mobs::mob_is_baby_vanilla(mob);
    let names: [&str; 4] = match (baby, set_key(sound_variant)) {
        (true, _) => [
            "minecraft:entity.baby_cat.ambient",
            "minecraft:entity.baby_cat.purr",
            "minecraft:entity.baby_cat.purreow",
            "minecraft:entity.baby_cat.stray_ambient",
        ],
        (false, "royal") => [
            "minecraft:entity.cat_royal.ambient",
            "minecraft:entity.cat_royal.purr",
            "minecraft:entity.cat_royal.purreow",
            "minecraft:entity.cat_royal.stray_ambient",
        ],
        (false, _) => [
            "minecraft:entity.cat.ambient",
            "minecraft:entity.cat.purr",
            "minecraft:entity.cat.purreow",
            "minecraft:entity.cat.stray_ambient",
        ],
    };
    names[if !tame { 3 } else if in_love { 1 } else if purreow { 2 } else { 0 }]
}

/// `Wolf.getAmbientSound` (`Wolf`): the caller has already applied the angry gate
/// and, only for a calm wolf, the one `nextInt(3)` special-sound roll.
pub fn wolf_ambient(mob: &MobData, angry: bool, special: bool) -> &'static str {
    let MobVariant::Wolf { sound_variant, tame, .. } = &mob.variant else { return "minecraft:entity.wolf.ambient" };
    let baby = crate::mobs::mob_is_baby_vanilla(mob);
    let names: [&str; 4] = match (baby, set_key(sound_variant)) {
        (true, _) => [
            "minecraft:entity.baby_wolf.ambient",
            "minecraft:entity.baby_wolf.pant",
            "minecraft:entity.baby_wolf.whine",
            "minecraft:entity.baby_wolf.growl",
        ],
        (false, "angry") => [
            "minecraft:entity.wolf_angry.ambient",
            "minecraft:entity.wolf_angry.pant",
            "minecraft:entity.wolf_angry.whine",
            "minecraft:entity.wolf_angry.growl",
        ],
        (false, "big") => [
            "minecraft:entity.wolf_big.ambient",
            "minecraft:entity.wolf_big.pant",
            "minecraft:entity.wolf_big.whine",
            "minecraft:entity.wolf_big.growl",
        ],
        (false, "cute") => [
            "minecraft:entity.wolf_cute.ambient",
            "minecraft:entity.wolf_cute.pant",
            "minecraft:entity.wolf_cute.whine",
            "minecraft:entity.wolf_cute.growl",
        ],
        (false, "grumpy") => [
            "minecraft:entity.wolf_grumpy.ambient",
            "minecraft:entity.wolf_grumpy.pant",
            "minecraft:entity.wolf_grumpy.whine",
            "minecraft:entity.wolf_grumpy.growl",
        ],
        (false, "puglin") => [
            "minecraft:entity.wolf_puglin.ambient",
            "minecraft:entity.wolf_puglin.pant",
            "minecraft:entity.wolf_puglin.whine",
            "minecraft:entity.wolf_puglin.growl",
        ],
        (false, "sad") => [
            "minecraft:entity.wolf_sad.ambient",
            "minecraft:entity.wolf_sad.pant",
            "minecraft:entity.wolf_sad.whine",
            "minecraft:entity.wolf_sad.growl",
        ],
        (false, _) => [
            "minecraft:entity.wolf.ambient",
            "minecraft:entity.wolf.pant",
            "minecraft:entity.wolf.whine",
            "minecraft:entity.wolf.growl",
        ],
    };
    names[if angry { 3 } else if special && *tame && mob.living.health < 20.0 { 2 } else if special { 1 } else { 0 }]
}

/// `Copper golem` hurt/death by weathering (`CopperGolemOxidationLevels`): unaffected and exposed share the base set.
fn copper_golem_sounds(weather_state: u8) -> (&'static str, &'static str) {
    match weather_state {
        2 => ("minecraft:entity.copper_golem_weathered.hurt", "minecraft:entity.copper_golem_weathered.death"),
        3 => ("minecraft:entity.copper_golem_oxidized.hurt", "minecraft:entity.copper_golem_oxidized.death"),
        _ => ("minecraft:entity.copper_golem.hurt", "minecraft:entity.copper_golem.death"),
    }
}

/// `getHurtSound` for the mob (the sound the server plays when the hit lands and the mob lives, or is replaced by the
/// death sound on the killing hit). `in_water` is `isInWater()`; `baby` is the mob's baby state.
pub fn hurt_sound(mob: &MobData, in_water: bool, baby: bool) -> &'static str {
    use MobVariant as V;
    match &mob.variant {
        V::Zombie { .. } => "minecraft:entity.zombie.hurt",
        V::Husk { .. } => "minecraft:entity.husk.hurt",
        V::Frostbite { .. } => "minecraft:entity.frostbite.hurt",
        // `Drowned`: the water/land pair.
        V::Drowned { .. } => {
            if in_water { "minecraft:entity.drowned.hurt_water" } else { "minecraft:entity.drowned.hurt" }
        }
        V::ZombieVillager { .. } => "minecraft:entity.zombie_villager.hurt",
        V::ZombifiedPiglin { .. } => "minecraft:entity.zombified_piglin.hurt",
        V::Skeleton => "minecraft:entity.skeleton.hurt",
        V::Stray { .. } => "minecraft:entity.stray.hurt",
        V::Bogged { .. } => "minecraft:entity.bogged.hurt",
        V::WitherSkeleton => "minecraft:entity.wither_skeleton.hurt",
        V::Creeper { .. } => "minecraft:entity.creeper.hurt",
        // `AbstractCubeMob.isTiny` (`size <= 1`) picks the small set (`Slime`, `MagmaCube`, `SulfurCube`).
        V::Slime { size, .. } => {
            if *size <= 1 { "minecraft:entity.slime.hurt_small" } else { "minecraft:entity.slime.hurt" }
        }
        V::MagmaCube { size, .. } => {
            if *size <= 1 { "minecraft:entity.magma_cube.hurt_small" } else { "minecraft:entity.magma_cube.hurt" }
        }
        V::SulfurCube { size, .. } => {
            if *size <= 1 { "minecraft:entity.small_sulfur_cube.hurt" } else { "minecraft:entity.sulfur_cube.hurt" }
        }
        V::Sheep { .. } => "minecraft:entity.sheep.hurt",
        V::Cow { sound_variant, .. } => cow_hurt(set_key(sound_variant)),
        V::Mooshroom { .. } => cow_hurt("classic"),
        V::Pig { sound_variant, .. } => pig_hurt(set_key(sound_variant), baby),
        V::Spider { .. } | V::CaveSpider { .. } => "minecraft:entity.spider.hurt",
        V::Enderman { .. } => "minecraft:entity.enderman.hurt",
        V::Witch { .. } => "minecraft:entity.witch.hurt",
        V::Silverfish { .. } => "minecraft:entity.silverfish.hurt",
        V::Endermite { .. } => "minecraft:entity.endermite.hurt",
        V::Phantom { .. } => "minecraft:entity.phantom.hurt",
        V::Chicken { sound_variant, .. } => chicken_hurt(set_key(sound_variant), baby),
        V::Rabbit { .. } => "minecraft:entity.rabbit.hurt",
        V::Wolf { sound_variant, .. } => wolf_hurt(set_key(sound_variant), baby),
        V::Cat { sound_variant, .. } => cat_hurt(set_key(sound_variant), baby),
        V::Ocelot { .. } => "minecraft:entity.ocelot.hurt",
        V::Fox { .. } => "minecraft:entity.fox.hurt",
        V::Parrot { .. } => "minecraft:entity.parrot.hurt",
        V::Bat { .. } => "minecraft:entity.bat.hurt",
        // `Goat`: the screaming goat has its own set.
        V::Goat { screaming, .. } => {
            if *screaming { "minecraft:entity.goat.screaming.hurt" } else { "minecraft:entity.goat.hurt" }
        }
        V::Frog { .. } => "minecraft:entity.frog.hurt",
        V::Axolotl { .. } => "minecraft:entity.axolotl.hurt",
        // `Armadillo`: the reduced hurt while scared (`ArmadilloAi`'s rolled state).
        V::Armadillo { state, .. } => {
            if crate::mobs::armadillo::is_scared(*state) {
                "minecraft:entity.armadillo.hurt_reduced"
            } else {
                "minecraft:entity.armadillo.hurt"
            }
        }
        // `Turtle`: babies have their own set.
        V::Turtle { .. } => {
            if baby { "minecraft:entity.turtle.hurt_baby" } else { "minecraft:entity.turtle.hurt" }
        }
        V::PolarBear { .. } => "minecraft:entity.polar_bear.hurt",
        V::Panda { .. } => "minecraft:entity.panda.hurt",
        V::Squid { .. } => "minecraft:entity.squid.hurt",
        V::GlowSquid { .. } => "minecraft:entity.glow_squid.hurt",
        V::Dolphin { .. } => "minecraft:entity.dolphin.hurt",
        V::Cod { .. } => "minecraft:entity.cod.hurt",
        V::Salmon { .. } => "minecraft:entity.salmon.hurt",
        V::TropicalFish { .. } => "minecraft:entity.tropical_fish.hurt",
        V::Pufferfish { .. } => "minecraft:entity.puffer_fish.hurt",
        V::Blaze { .. } => "minecraft:entity.blaze.hurt",
        V::Ghast { .. } => "minecraft:entity.ghast.hurt",
        // `HappyGhast:...`: the ghastling set while a baby.
        V::HappyGhast { .. } => {
            if baby { "minecraft:entity.ghastling.hurt" } else { "minecraft:entity.happy_ghast.hurt" }
        }
        V::Piglin { .. } => "minecraft:entity.piglin.hurt",
        V::PiglinBrute { .. } => "minecraft:entity.piglin_brute.hurt",
        V::Hoglin { .. } => "minecraft:entity.hoglin.hurt",
        V::Zoglin { .. } => "minecraft:entity.zoglin.hurt",
        V::Strider { .. } => "minecraft:entity.strider.hurt",
        // `AbstractHorse`'s baby set (`Horse`).
        V::Horse { .. } => {
            if baby { "minecraft:entity.baby_horse.hurt" } else { "minecraft:entity.horse.hurt" }
        }
        V::Donkey { .. } => "minecraft:entity.donkey.hurt",
        V::Mule { .. } => "minecraft:entity.mule.hurt",
        V::SkeletonHorse { .. } => "minecraft:entity.skeleton_horse.hurt",
        V::ZombieHorse { .. } => "minecraft:entity.zombie_horse.hurt",
        V::Llama { .. } | V::TraderLlama { .. } => "minecraft:entity.llama.hurt",
        V::Camel { .. } => "minecraft:entity.camel.hurt",
        V::CamelHusk { .. } => "minecraft:entity.camel_husk.hurt",
        V::Villager { .. } => "minecraft:entity.villager.hurt",
        V::WanderingTrader { .. } => "minecraft:entity.wandering_trader.hurt",
        V::Vindicator { .. } => "minecraft:entity.vindicator.hurt",
        V::Pillager { .. } => "minecraft:entity.pillager.hurt",
        V::Evoker { .. } => "minecraft:entity.evoker.hurt",
        V::Illusioner { .. } => "minecraft:entity.illusioner.hurt",
        V::Vex { .. } => "minecraft:entity.vex.hurt",
        // `Guardian` / `ElderGuardian`: the land set out of water.
        V::Guardian { .. } => {
            if in_water { "minecraft:entity.guardian.hurt" } else { "minecraft:entity.guardian.hurt_land" }
        }
        V::ElderGuardian { .. } => {
            if in_water { "minecraft:entity.elder_guardian.hurt" } else { "minecraft:entity.elder_guardian.hurt_land" }
        }
        // `Shulker`: the closed set while the shell is shut (`getRawPeekAmount() == 0`).
        V::Shulker { peek, .. } => {
            if *peek == 0 { "minecraft:entity.shulker.hurt_closed" } else { "minecraft:entity.shulker.hurt" }
        }
        V::SnowGolem { .. } => "minecraft:entity.snow_golem.hurt",
        V::IronGolem { .. } => "minecraft:entity.iron_golem.hurt",
        V::CopperGolem { weather_state, .. } => copper_golem_sounds(*weather_state).0,
        V::Wither { .. } => "minecraft:entity.wither.hurt",
        V::Ravager { .. } => "minecraft:entity.ravager.hurt",
        V::Warden { .. } => "minecraft:entity.warden.hurt",
        V::Breeze { .. } => "minecraft:entity.breeze.hurt",
        V::Bee { .. } => "minecraft:entity.bee.hurt",
        V::Allay { .. } => "minecraft:entity.allay.hurt",
        V::Sniffer { .. } => "minecraft:entity.sniffer.hurt",
        V::Tadpole { .. } => "minecraft:entity.tadpole.hurt",
        // `Creaking.getHurtSound` (`Creaking`): the sway while heart-bound, else `super.getHurtSound`, which is the
        // `Monster` override returning HOSTILE_HURT (`Monster`).
        V::Creaking { home_pos, .. } => {
            if home_pos.is_some() { "minecraft:entity.creaking.sway" } else { HOSTILE_HURT }
        }
        V::Parched { .. } => "minecraft:entity.parched.hurt",
        V::Nautilus { .. } => {
            let water = in_water;
            match (baby, water) {
                (true, true) => "minecraft:entity.baby_nautilus.hurt",
                (true, false) => "minecraft:entity.baby_nautilus.hurt_land",
                (false, true) => "minecraft:entity.nautilus.hurt",
                (false, false) => "minecraft:entity.nautilus.hurt_land",
            }
        }
        V::ZombieNautilus { .. } => {
            if in_water { "minecraft:entity.zombie_nautilus.hurt" } else { "minecraft:entity.zombie_nautilus.hurt_land" }
        }
        // `Monster`'s default for a hostile family with no override (`Giant extends Monster`).
        V::Giant { .. } => HOSTILE_HURT,
    }
}

/// `getDeathSound` for the mob. Same arguments as [`hurt_sound`].
pub fn death_sound(mob: &MobData, in_water: bool, baby: bool) -> &'static str {
    use MobVariant as V;
    match &mob.variant {
        V::Zombie { .. } => "minecraft:entity.zombie.death",
        V::Husk { .. } => "minecraft:entity.husk.death",
        V::Frostbite { .. } => "minecraft:entity.frostbite.death",
        V::Drowned { .. } => {
            if in_water { "minecraft:entity.drowned.death_water" } else { "minecraft:entity.drowned.death" }
        }
        V::ZombieVillager { .. } => "minecraft:entity.zombie_villager.death",
        V::ZombifiedPiglin { .. } => "minecraft:entity.zombified_piglin.death",
        V::Skeleton => "minecraft:entity.skeleton.death",
        V::Stray { .. } => "minecraft:entity.stray.death",
        V::Bogged { .. } => "minecraft:entity.bogged.death",
        V::WitherSkeleton => "minecraft:entity.wither_skeleton.death",
        V::Creeper { .. } => "minecraft:entity.creeper.death",
        V::Slime { size, .. } => {
            if *size <= 1 { "minecraft:entity.slime.death_small" } else { "minecraft:entity.slime.death" }
        }
        V::MagmaCube { size, .. } => {
            if *size <= 1 { "minecraft:entity.magma_cube.death_small" } else { "minecraft:entity.magma_cube.death" }
        }
        V::SulfurCube { size, .. } => {
            if *size <= 1 { "minecraft:entity.small_sulfur_cube.death" } else { "minecraft:entity.sulfur_cube.death" }
        }
        V::Sheep { .. } => "minecraft:entity.sheep.death",
        V::Cow { sound_variant, .. } => cow_death(set_key(sound_variant)),
        V::Mooshroom { .. } => cow_death("classic"),
        V::Pig { sound_variant, .. } => pig_death(set_key(sound_variant), baby),
        V::Spider { .. } | V::CaveSpider { .. } => "minecraft:entity.spider.death",
        V::Enderman { .. } => "minecraft:entity.enderman.death",
        V::Witch { .. } => "minecraft:entity.witch.death",
        V::Silverfish { .. } => "minecraft:entity.silverfish.death",
        V::Endermite { .. } => "minecraft:entity.endermite.death",
        V::Phantom { .. } => "minecraft:entity.phantom.death",
        V::Chicken { sound_variant, .. } => chicken_death(set_key(sound_variant), baby),
        V::Rabbit { .. } => "minecraft:entity.rabbit.death",
        V::Wolf { sound_variant, .. } => wolf_death(set_key(sound_variant), baby),
        V::Cat { sound_variant, .. } => cat_death(set_key(sound_variant), baby),
        V::Ocelot { .. } => "minecraft:entity.ocelot.death",
        V::Fox { .. } => "minecraft:entity.fox.death",
        V::Parrot { .. } => "minecraft:entity.parrot.death",
        V::Bat { .. } => "minecraft:entity.bat.death",
        V::Goat { screaming, .. } => {
            if *screaming { "minecraft:entity.goat.screaming.death" } else { "minecraft:entity.goat.death" }
        }
        V::Frog { .. } => "minecraft:entity.frog.death",
        V::Axolotl { .. } => "minecraft:entity.axolotl.death",
        V::Armadillo { .. } => "minecraft:entity.armadillo.death",
        V::Turtle { .. } => {
            if baby { "minecraft:entity.turtle.death_baby" } else { "minecraft:entity.turtle.death" }
        }
        V::PolarBear { .. } => "minecraft:entity.polar_bear.death",
        V::Panda { .. } => "minecraft:entity.panda.death",
        V::Squid { .. } => "minecraft:entity.squid.death",
        V::GlowSquid { .. } => "minecraft:entity.glow_squid.death",
        V::Dolphin { .. } => "minecraft:entity.dolphin.death",
        V::Cod { .. } => "minecraft:entity.cod.death",
        V::Salmon { .. } => "minecraft:entity.salmon.death",
        V::TropicalFish { .. } => "minecraft:entity.tropical_fish.death",
        V::Pufferfish { .. } => "minecraft:entity.puffer_fish.death",
        V::Blaze { .. } => "minecraft:entity.blaze.death",
        V::Ghast { .. } => "minecraft:entity.ghast.death",
        V::HappyGhast { .. } => {
            if baby { "minecraft:entity.ghastling.death" } else { "minecraft:entity.happy_ghast.death" }
        }
        V::Piglin { .. } => "minecraft:entity.piglin.death",
        V::PiglinBrute { .. } => "minecraft:entity.piglin_brute.death",
        V::Hoglin { .. } => "minecraft:entity.hoglin.death",
        V::Zoglin { .. } => "minecraft:entity.zoglin.death",
        V::Strider { .. } => "minecraft:entity.strider.death",
        V::Horse { .. } => {
            if baby { "minecraft:entity.baby_horse.death" } else { "minecraft:entity.horse.death" }
        }
        V::Donkey { .. } => "minecraft:entity.donkey.death",
        V::Mule { .. } => "minecraft:entity.mule.death",
        V::SkeletonHorse { .. } => "minecraft:entity.skeleton_horse.death",
        V::ZombieHorse { .. } => "minecraft:entity.zombie_horse.death",
        V::Llama { .. } | V::TraderLlama { .. } => "minecraft:entity.llama.death",
        V::Camel { .. } => "minecraft:entity.camel.death",
        V::CamelHusk { .. } => "minecraft:entity.camel_husk.death",
        V::Villager { .. } => "minecraft:entity.villager.death",
        V::WanderingTrader { .. } => "minecraft:entity.wandering_trader.death",
        V::Vindicator { .. } => "minecraft:entity.vindicator.death",
        V::Pillager { .. } => "minecraft:entity.pillager.death",
        V::Evoker { .. } => "minecraft:entity.evoker.death",
        V::Illusioner { .. } => "minecraft:entity.illusioner.death",
        V::Vex { .. } => "minecraft:entity.vex.death",
        V::Guardian { .. } => {
            if in_water { "minecraft:entity.guardian.death" } else { "minecraft:entity.guardian.death_land" }
        }
        V::ElderGuardian { .. } => {
            if in_water { "minecraft:entity.elder_guardian.death" } else { "minecraft:entity.elder_guardian.death_land" }
        }
        V::Shulker { .. } => "minecraft:entity.shulker.death",
        V::SnowGolem { .. } => "minecraft:entity.snow_golem.death",
        V::IronGolem { .. } => "minecraft:entity.iron_golem.death",
        V::CopperGolem { weather_state, .. } => copper_golem_sounds(*weather_state).1,
        V::Wither { .. } => "minecraft:entity.wither.death",
        V::Ravager { .. } => "minecraft:entity.ravager.death",
        V::Warden { .. } => "minecraft:entity.warden.death",
        V::Breeze { .. } => "minecraft:entity.breeze.death",
        V::Bee { .. } => "minecraft:entity.bee.death",
        V::Allay { .. } => "minecraft:entity.allay.death",
        V::Sniffer { .. } => "minecraft:entity.sniffer.death",
        V::Tadpole { .. } => "minecraft:entity.tadpole.death",
        V::Creaking { .. } => "minecraft:entity.creaking.death",
        V::Parched { .. } => "minecraft:entity.parched.death",
        V::Nautilus { .. } => {
            match (baby, in_water) {
                (true, true) => "minecraft:entity.baby_nautilus.death",
                (true, false) => "minecraft:entity.baby_nautilus.death_land",
                (false, true) => "minecraft:entity.nautilus.death",
                (false, false) => "minecraft:entity.nautilus.death_land",
            }
        }
        V::ZombieNautilus { .. } => {
            if in_water { "minecraft:entity.zombie_nautilus.death" } else { "minecraft:entity.zombie_nautilus.death_land" }
        }
        V::Giant { .. } => HOSTILE_DEATH,
    }
}

/// The synced sound-variant registry of a data-driven family: `cow`, `pig`, `chicken`, `wolf` or `cat`.
fn sound_variant_registry(family: &str) -> &'static str {
    match family {
        "cow" => "minecraft:cow_sound_variant",
        "pig" => "minecraft:pig_sound_variant",
        "chicken" => "minecraft:chicken_sound_variant",
        "wolf" => "minecraft:wolf_sound_variant",
        _ => "minecraft:cat_sound_variant",
    }
}

/// The family key of a spawning entity type (`minecraft:cow` → `cow`).
pub fn sound_variant_family(type_name: &str) -> &'static str {
    match type_name {
        "minecraft:cow" => "cow",
        "minecraft:pig" => "pig",
        "minecraft:chicken" => "chicken",
        "minecraft:wolf" => "wolf",
        _ => "cat",
    }
}

/// The number of entries of the family's sound-variant registry: the `size` of `Util.getRandom(list, random)`'s
/// `random.nextInt(list.size())` (`Util`), which `pickRandomSoundVariant` uses.
pub fn sound_variant_count(family: &str) -> i32 {
    let reg = sound_variant_registry(family);
    mc_data::synced::ALL.iter().find(|r| r.name == reg).map(|r| r.entries.len() as i32).unwrap_or(0)
}

/// Stores the sound variant at `index` of the family's registry on the spawned mob (`setSoundVariant`). Out-of-range or
/// unknown indices leave the mob unchanged.
pub fn set_sound_variant(server: &mut beichen_state::ServerState, eid: i32, family: &str, index: i32) {
    let reg = sound_variant_registry(family);
    let Some(name) = mc_data::synced::ALL
        .iter()
        .find(|r| r.name == reg)
        .and_then(|r| r.entries.get(index as usize))
        .map(|s| s.to_string())
    else {
        return;
    };
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    match &mut mob.variant {
        MobVariant::Cow { sound_variant, .. }
        | MobVariant::Pig { sound_variant, .. }
        | MobVariant::Chicken { sound_variant, .. }
        | MobVariant::Wolf { sound_variant, .. }
        | MobVariant::Cat { sound_variant, .. } => *sound_variant = Some(name),
        _ => {}
    }
}

/// One condition of a variant's `spawn_conditions` (`data/minecraft/<family>_variant/*.json`).
#[derive(Clone, Copy)]
enum VariantCond {
    /// `minecraft:biome` with a biome tag (`biomes: "#…"`).
    BiomeTag(&'static str),
    /// `minecraft:biome` with one biome id.
    Biome(&'static str),
    /// `minecraft:structure` with `#minecraft:cats_spawn_as_black` (a swamp hut).
    SwampHut,
    /// `minecraft:moon_brightness` with `range.min`.
    MoonMin(f32),
}

/// One `PriorityProvider.Selector` of a variant: its priority and its condition (`None` = always true, the
/// `{"priority": n}` form).
struct VariantSel {
    variant: &'static str,
    priority: i32,
    cond: Option<VariantCond>,
}

/// `cow_variant`, `pig_variant`, `chicken_variant`: `temperate` always (priority 0), `warm` and `cold` in their biome tags (priority 1).
const FARM_VARIANTS: &[VariantSel] = &[
    VariantSel { variant: "minecraft:cold", priority: 1, cond: Some(VariantCond::BiomeTag("minecraft:spawns_cold_variant_farm_animals")) },
    VariantSel { variant: "minecraft:temperate", priority: 0, cond: None },
    VariantSel { variant: "minecraft:warm", priority: 1, cond: Some(VariantCond::BiomeTag("minecraft:spawns_warm_variant_farm_animals")) },
];

/// `zombie_nautilus_variant` (`ZombieNautilusVariants`, `zombie_nautilus_variant/*.json`): `temperate` always
/// (priority 0), `warm` (the coral model) on `#spawns_coral_variant_zombie_nautilus` (priority 1).
const ZOMBIE_NAUTILUS_VARIANTS: &[VariantSel] = &[
    VariantSel { variant: "minecraft:warm", priority: 1, cond: Some(VariantCond::BiomeTag("minecraft:spawns_coral_variant_zombie_nautilus")) },
    VariantSel { variant: "minecraft:temperate", priority: 0, cond: None },
];

/// `wolf_variant`: `pale` always (priority 0), the rest on their biome (priority 1).
const WOLF_VARIANTS: &[VariantSel] = &[
    VariantSel { variant: "minecraft:ashen", priority: 1, cond: Some(VariantCond::Biome("minecraft:snowy_taiga")) },
    VariantSel { variant: "minecraft:black", priority: 1, cond: Some(VariantCond::Biome("minecraft:old_growth_pine_taiga")) },
    VariantSel { variant: "minecraft:chestnut", priority: 1, cond: Some(VariantCond::Biome("minecraft:old_growth_spruce_taiga")) },
    VariantSel { variant: "minecraft:pale", priority: 0, cond: None },
    VariantSel { variant: "minecraft:rusty", priority: 1, cond: Some(VariantCond::BiomeTag("minecraft:is_jungle")) },
    VariantSel { variant: "minecraft:snowy", priority: 1, cond: Some(VariantCond::Biome("minecraft:grove")) },
    VariantSel { variant: "minecraft:spotted", priority: 1, cond: Some(VariantCond::BiomeTag("minecraft:is_savanna")) },
    VariantSel { variant: "minecraft:striped", priority: 1, cond: Some(VariantCond::BiomeTag("minecraft:is_badlands")) },
    VariantSel { variant: "minecraft:woods", priority: 1, cond: Some(VariantCond::Biome("minecraft:forest")) },
];

/// `cat_variant`: `all_black` on a swamp hut (priority 1) or at a moon brightness of at least 0.9 (priority 0); the other
/// variants always (priority 0).
const CAT_VARIANTS: &[VariantSel] = &[
    VariantSel { variant: "minecraft:all_black", priority: 1, cond: Some(VariantCond::SwampHut) },
    VariantSel { variant: "minecraft:all_black", priority: 0, cond: Some(VariantCond::MoonMin(0.9)) },
    VariantSel { variant: "minecraft:black", priority: 0, cond: None },
    VariantSel { variant: "minecraft:british_shorthair", priority: 0, cond: None },
    VariantSel { variant: "minecraft:calico", priority: 0, cond: None },
    VariantSel { variant: "minecraft:jellie", priority: 0, cond: None },
    VariantSel { variant: "minecraft:persian", priority: 0, cond: None },
    VariantSel { variant: "minecraft:ragdoll", priority: 0, cond: None },
    VariantSel { variant: "minecraft:red", priority: 0, cond: None },
    VariantSel { variant: "minecraft:siamese", priority: 0, cond: None },
    VariantSel { variant: "minecraft:tabby", priority: 0, cond: None },
    VariantSel { variant: "minecraft:white", priority: 0, cond: None },
];

fn variant_cond_holds(
    cond: VariantCond,
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: mc_data::math::BlockPos,
) -> bool {
    use crate::spawning::{biome_is, biome_name_at, moon_brightness, structure_has_swamp_hut};
    match cond {
        VariantCond::BiomeTag(tag) => biome_is(server, level, pos, tag),
        VariantCond::Biome(name) => biome_name_at(server, level, pos) == name,
        VariantCond::SwampHut => structure_has_swamp_hut(server, level, pos),
        VariantCond::MoonMin(min) => moon_brightness(server, level) >= min,
    }
}

/// `VariantUtils.selectVariantToSpawn` (`VariantUtils`) → `PriorityProvider.pick` (`PriorityProvider`):
/// every selector of every registry entry in registry order, sorted by priority (descending, stable), kept while its priority
/// is not below the highest matched one and its condition holds; then one `random.nextInt(size)` picks among the kept ones.
/// Returns the variant's registry name, or `None` for a family without a variant table.
pub fn pick_biome_variant(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: mc_data::math::BlockPos,
    family_name: &str,
    random: &mut mc_random::LegacyRandomSource,
) -> Option<&'static str> {
    let (registry, table) = match family_name {
        "minecraft:cow" => ("minecraft:cow_variant", FARM_VARIANTS),
        "minecraft:pig" => ("minecraft:pig_variant", FARM_VARIANTS),
        "minecraft:chicken" => ("minecraft:chicken_variant", FARM_VARIANTS),
        "minecraft:wolf" => ("minecraft:wolf_variant", WOLF_VARIANTS),
        "minecraft:cat" => ("minecraft:cat_variant", CAT_VARIANTS),
        "minecraft:zombie_nautilus" => ("minecraft:zombie_nautilus_variant", ZOMBIE_NAUTILUS_VARIANTS),
        _ => return None,
    };
    let entries = mc_data::synced::ALL.iter().find(|r| r.name == registry)?.entries;
    let mut unpacked: Vec<&VariantSel> = Vec::new();
    for entry in entries {
        for sel in table.iter().filter(|s| s.variant == *entry) {
            unpacked.push(sel);
        }
    }
    unpacked.sort_by(|a, b| b.priority.cmp(&a.priority));
    let mut highest = i32::MIN;
    let mut kept: Vec<&'static str> = Vec::new();
    for sel in unpacked {
        if sel.priority < highest {
            continue;
        }
        let holds = match sel.cond {
            None => true,
            Some(cond) => variant_cond_holds(cond, server, level, pos),
        };
        if holds {
            highest = sel.priority;
            kept.push(sel.variant);
        }
    }
    if kept.is_empty() {
        return None;
    }
    Some(kept[random.next_int_bound(kept.len() as i32) as usize])
}

/// The visual variant of a cow, pig, chicken, wolf or cat (`getVariant`), as its registry name.
pub fn visual_variant(server: &beichen_state::ServerState, eid: i32) -> Option<String> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        MobVariant::Cow { variant, .. }
        | MobVariant::Pig { variant, .. }
        | MobVariant::Chicken { variant, .. }
        | MobVariant::Wolf { variant, .. }
        | MobVariant::Cat { variant, .. }
        | MobVariant::ZombieNautilus { variant, .. } => variant.clone(),
        _ => None,
    }
}

/// `setVariant` of a cow, pig, chicken, wolf or cat, by registry name.
pub fn set_visual_variant(server: &mut beichen_state::ServerState, eid: i32, variant: Option<String>) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    match &mut mob.variant {
        MobVariant::Cow { variant: slot, .. }
        | MobVariant::Pig { variant: slot, .. }
        | MobVariant::Chicken { variant: slot, .. }
        | MobVariant::Wolf { variant: slot, .. }
        | MobVariant::Cat { variant: slot, .. }
        | MobVariant::ZombieNautilus { variant: slot, .. } => *slot = variant,
        _ => {}
    }
}

#[cfg(test)]
mod creaking_hurt_tests {
    use super::hurt_sound;
    use beichen_player::entity::living::{MobData, MobVariant};

    /// `Creaking.getHurtSound` (`Creaking`): the sway while heart-bound, else `super.getHurtSound`, the
    /// `Monster` override returning HOSTILE_HURT (`Monster`), not the generic hurt.
    #[test]
    fn a_creaking_without_a_heart_takes_the_hostile_hurt() {
        let mut m = MobData::new("minecraft:creaking").expect("creaking");
        assert_eq!(hurt_sound(&m, false, false), "minecraft:entity.hostile.hurt");
        if let MobVariant::Creaking { home_pos, .. } = &mut m.variant {
            *home_pos = Some(mc_data::math::BlockPos::new(0, 0, 0));
        }
        assert_eq!(hurt_sound(&m, false, false), "minecraft:entity.creaking.sway");
    }
}
