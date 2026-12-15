//! Mob step sounds: `Entity.playStepSound` (`Entity`) and the per-type overrides, reached through
//! `walkingStepSound` (`Entity`) when the movement emission produces a step (`applyMovementEmissionAndPlaySound`,
//! `Entity`, `vibrationAndSoundEffectsFromBlock`, `Entity`).
//!
//! The default step is the block's `SoundType`: its step event at `volume * 0.15` and `pitch`. The table below is the
//! vanilla `SoundType` constants (`level/block/SoundType`, each `new SoundType(volume, pitch, break, step, ...)`), with
//! the step event resolved through `SoundEvents`.
//!
//! The mobs whose movement emission is `EVENTS` (squid, bat, breeze, endermite, silverfish, guardian; `Entity.getMovementEmission`
//! overrides) never play a step sound, so their overrides below are unreachable and are not listed.

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_state::misc_state::SoundSource;

/// `SoundType` (`name`, `volume`, `pitch`, step event id; `""` when the step is `SoundEvents.EMPTY`).
const BLOCK_SOUND_TYPES: &[(&str, f32, f32, &str)] = &[
    ("empty", 1.0, 1.0, ""),
    ("wood", 1.0, 1.0, "minecraft:block.wood.step"),
    ("gravel", 1.0, 1.0, "minecraft:block.gravel.step"),
    ("grass", 1.0, 1.0, "minecraft:block.grass.step"),
    ("lily_pad", 1.0, 1.0, "minecraft:block.big_dripleaf.step"),
    ("stone", 1.0, 1.0, "minecraft:block.stone.step"),
    ("metal", 1.0, 1.5, "minecraft:block.metal.step"),
    ("glass", 1.0, 1.0, "minecraft:block.glass.step"),
    ("wool", 1.0, 1.0, "minecraft:block.wool.step"),
    ("sand", 1.0, 1.0, "minecraft:block.sand.step"),
    ("snow", 1.0, 1.0, "minecraft:block.snow.step"),
    ("powder_snow", 1.0, 1.0, "minecraft:block.powder_snow.step"),
    ("ladder", 1.0, 1.0, "minecraft:block.ladder.step"),
    ("anvil", 0.3, 1.0, "minecraft:block.anvil.step"),
    ("slime_block", 1.0, 1.0, "minecraft:block.slime_block.step"),
    ("honey_block", 1.0, 1.0, "minecraft:block.honey_block.step"),
    ("wet_grass", 1.0, 1.0, "minecraft:block.wet_grass.step"),
    ("coral_block", 1.0, 1.0, "minecraft:block.coral_block.step"),
    ("bamboo", 1.0, 1.0, "minecraft:block.bamboo.step"),
    ("bamboo_sapling", 1.0, 1.0, "minecraft:block.bamboo.step"),
    ("scaffolding", 1.0, 1.0, "minecraft:block.scaffolding.step"),
    ("sweet_berry_bush", 1.0, 1.0, "minecraft:block.grass.step"),
    ("crop", 1.0, 1.0, "minecraft:block.grass.step"),
    ("hard_crop", 1.0, 1.0, "minecraft:block.wood.step"),
    ("vine", 1.0, 1.0, "minecraft:block.vine.step"),
    ("nether_wart", 1.0, 1.0, "minecraft:block.stone.step"),
    ("lantern", 1.0, 1.0, "minecraft:block.lantern.step"),
    ("stem", 1.0, 1.0, "minecraft:block.stem.step"),
    ("nylium", 1.0, 1.0, "minecraft:block.nylium.step"),
    ("fungus", 1.0, 1.0, "minecraft:block.fungus.step"),
    ("roots", 1.0, 1.0, "minecraft:block.roots.step"),
    ("shroomlight", 1.0, 1.0, "minecraft:block.shroomlight.step"),
    ("weeping_vines", 1.0, 1.0, "minecraft:block.weeping_vines.step"),
    ("twisting_vines", 1.0, 0.5, "minecraft:block.weeping_vines.step"),
    ("soul_sand", 1.0, 1.0, "minecraft:block.soul_sand.step"),
    ("soul_soil", 1.0, 1.0, "minecraft:block.soul_soil.step"),
    ("basalt", 1.0, 1.0, "minecraft:block.basalt.step"),
    ("wart_block", 1.0, 1.0, "minecraft:block.wart_block.step"),
    ("netherrack", 1.0, 1.0, "minecraft:block.netherrack.step"),
    ("nether_bricks", 1.0, 1.0, "minecraft:block.nether_bricks.step"),
    ("nether_sprouts", 1.0, 1.0, "minecraft:block.nether_sprouts.step"),
    ("nether_ore", 1.0, 1.0, "minecraft:block.nether_ore.step"),
    ("bone_block", 1.0, 1.0, "minecraft:block.bone_block.step"),
    ("netherite_block", 1.0, 1.0, "minecraft:block.netherite_block.step"),
    ("ancient_debris", 1.0, 1.0, "minecraft:block.ancient_debris.step"),
    ("lodestone", 1.0, 1.0, "minecraft:block.lodestone.step"),
    ("chain", 1.0, 1.0, "minecraft:block.chain.step"),
    ("nether_gold_ore", 1.0, 1.0, "minecraft:block.nether_gold_ore.step"),
    ("gilded_blackstone", 1.0, 1.0, "minecraft:block.gilded_blackstone.step"),
    ("candle", 1.0, 1.0, "minecraft:block.candle.step"),
    ("amethyst", 1.0, 1.0, "minecraft:block.amethyst_block.step"),
    ("amethyst_cluster", 1.0, 1.0, "minecraft:block.amethyst_cluster.step"),
    ("small_amethyst_bud", 1.0, 1.0, "minecraft:block.amethyst_cluster.step"),
    ("medium_amethyst_bud", 1.0, 1.0, "minecraft:block.amethyst_cluster.step"),
    ("large_amethyst_bud", 1.0, 1.0, "minecraft:block.amethyst_cluster.step"),
    ("tuff", 1.0, 1.0, "minecraft:block.tuff.step"),
    ("tuff_bricks", 1.0, 1.0, "minecraft:block.tuff_bricks.step"),
    ("polished_tuff", 1.0, 1.0, "minecraft:block.polished_tuff.step"),
    ("calcite", 1.0, 1.0, "minecraft:block.calcite.step"),
    ("dripstone_block", 1.0, 1.0, "minecraft:block.dripstone_block.step"),
    ("pointed_dripstone", 1.0, 1.0, "minecraft:block.pointed_dripstone.step"),
    ("copper", 1.0, 1.0, "minecraft:block.copper.step"),
    ("copper_bulb", 1.0, 1.0, "minecraft:block.copper_bulb.step"),
    ("copper_grate", 1.0, 1.0, "minecraft:block.copper_grate.step"),
    ("copper_golem_statue", 1.0, 1.0, "minecraft:block.copper_golem_statue.step"),
    ("cave_vines", 1.0, 1.0, "minecraft:block.cave_vines.step"),
    ("spore_blossom", 1.0, 1.0, "minecraft:block.spore_blossom.step"),
    ("cactus_flower", 1.0, 1.0, ""),
    ("azalea", 1.0, 1.0, "minecraft:block.azalea.step"),
    ("flowering_azalea", 1.0, 1.0, "minecraft:block.flowering_azalea.step"),
    ("moss_carpet", 1.0, 1.0, "minecraft:block.moss_carpet.step"),
    ("pink_petals", 1.0, 1.0, "minecraft:block.pink_petals.step"),
    ("leaf_litter", 1.0, 1.0, "minecraft:block.leaf_litter.step"),
    ("moss", 1.0, 1.0, "minecraft:block.moss.step"),
    ("big_dripleaf", 1.0, 1.0, "minecraft:block.big_dripleaf.step"),
    ("small_dripleaf", 1.0, 1.0, "minecraft:block.small_dripleaf.step"),
    ("rooted_dirt", 1.0, 1.0, "minecraft:block.rooted_dirt.step"),
    ("hanging_roots", 1.0, 1.0, "minecraft:block.hanging_roots.step"),
    ("azalea_leaves", 1.0, 1.0, "minecraft:block.azalea_leaves.step"),
    ("sculk_sensor", 1.0, 1.0, "minecraft:block.sculk_sensor.step"),
    ("sculk_catalyst", 1.0, 1.0, "minecraft:block.sculk_catalyst.step"),
    ("sculk", 1.0, 1.0, "minecraft:block.sculk.step"),
    ("sculk_vein", 1.0, 1.0, "minecraft:block.sculk_vein.step"),
    ("sculk_shrieker", 1.0, 1.0, "minecraft:block.sculk_shrieker.step"),
    ("glow_lichen", 1.0, 1.0, "minecraft:block.vine.step"),
    ("deepslate", 1.0, 1.0, "minecraft:block.deepslate.step"),
    ("deepslate_bricks", 1.0, 1.0, "minecraft:block.deepslate_bricks.step"),
    ("deepslate_tiles", 1.0, 1.0, "minecraft:block.deepslate_tiles.step"),
    ("polished_deepslate", 1.0, 1.0, "minecraft:block.polished_deepslate.step"),
    ("froglight", 1.0, 1.0, "minecraft:block.froglight.step"),
    ("frogspawn", 1.0, 1.0, "minecraft:block.frogspawn.step"),
    ("mangrove_roots", 1.0, 1.0, "minecraft:block.mangrove_roots.step"),
    ("muddy_mangrove_roots", 1.0, 1.0, "minecraft:block.muddy_mangrove_roots.step"),
    ("mud", 1.0, 1.0, "minecraft:block.mud.step"),
    ("mud_bricks", 1.0, 1.0, "minecraft:block.mud_bricks.step"),
    ("packed_mud", 1.0, 1.0, "minecraft:block.packed_mud.step"),
    ("hanging_sign", 1.0, 1.0, "minecraft:block.hanging_sign.step"),
    ("nether_wood_hanging_sign", 1.0, 1.0, "minecraft:block.nether_wood_hanging_sign.step"),
    ("bamboo_wood_hanging_sign", 1.0, 1.0, "minecraft:block.bamboo_wood_hanging_sign.step"),
    ("bamboo_wood", 1.0, 1.0, "minecraft:block.bamboo_wood.step"),
    ("nether_wood", 1.0, 1.0, "minecraft:block.nether_wood.step"),
    ("cherry_wood", 1.0, 1.0, "minecraft:block.cherry_wood.step"),
    ("cherry_sapling", 1.0, 1.0, "minecraft:block.cherry_sapling.step"),
    ("cherry_leaves", 1.0, 1.0, "minecraft:block.cherry_leaves.step"),
    ("cherry_wood_hanging_sign", 1.0, 1.0, "minecraft:block.cherry_wood_hanging_sign.step"),
    ("chiseled_bookshelf", 1.0, 1.0, "minecraft:block.chiseled_bookshelf.step"),
    ("shelf", 1.0, 1.0, "minecraft:block.shelf.step"),
    ("suspicious_sand", 1.0, 1.0, "minecraft:block.suspicious_sand.step"),
    ("suspicious_gravel", 1.0, 1.0, "minecraft:block.suspicious_gravel.step"),
    ("decorated_pot", 1.0, 1.0, "minecraft:block.decorated_pot.step"),
    ("decorated_pot_cracked", 1.0, 1.0, "minecraft:block.decorated_pot.step"),
    ("trial_spawner", 1.0, 1.0, "minecraft:block.trial_spawner.step"),
    ("sponge", 1.0, 1.0, "minecraft:block.sponge.step"),
    ("wet_sponge", 1.0, 1.0, "minecraft:block.wet_sponge.step"),
    ("vault", 1.0, 1.0, "minecraft:block.vault.step"),
    ("creaking_heart", 1.0, 1.0, "minecraft:block.creaking_heart.step"),
    ("heavy_core", 1.0, 1.0, "minecraft:block.heavy_core.step"),
    ("cobweb", 1.0, 1.0, "minecraft:block.cobweb.step"),
    ("spawner", 1.0, 1.0, "minecraft:block.spawner.step"),
    ("resin", 1.0, 1.0, "minecraft:block.resin.step"),
    ("resin_bricks", 1.0, 1.0, "minecraft:block.resin_bricks.step"),
    ("iron", 1.0, 1.0, "minecraft:block.iron.step"),
    ("dried_ghast", 1.0, 1.0, "minecraft:block.dried_ghast.step"),
    ("sulfur", 1.0, 1.0, "minecraft:block.sulfur.step"),
    ("potent_sulfur", 1.0, 1.0, "minecraft:block.potent_sulfur.step"),
    ("sulfur_spike", 1.0, 1.0, "minecraft:block.sulfur_spike.step"),
    ("cinnabar", 1.0, 1.0, "minecraft:block.cinnabar.step"),
    ("shelf_mushroom", 1.0, 1.0, "minecraft:block.shelf_mushroom.step"),
    ("poplar_leaves", 1.0, 1.0, "minecraft:block.poplar_leaves.step"),
    ("straw_bed", 1.0, 1.0, "minecraft:block.straw_bed.step"),
    ("red_shrub", 1.0, 1.0, ""),
];

/// `Entity.playStepSound`'s default (`Entity`): the block's step event at `volume * 0.15` and its pitch. An
/// empty step returns `None`.
pub fn block_step_sound(state: mc_data::block::BlockState) -> Option<(&'static str, f32, f32)> {
    let name = mc_data::block::sound_types().get(state.physics().sound_type as usize)?;
    let (_, volume, pitch, step) = BLOCK_SOUND_TYPES.iter().find(|(n, ..)| n == name)?;
    if step.is_empty() {
        return None;
    }
    Some((step, volume * 0.15, *pitch))
}

/// The `SoundType` of `state` as `(volume, pitch)` for the horse's wood and snow checks, and for its non-wood step.
fn sound_type_of(state: mc_data::block::BlockState) -> Option<(&'static str, f32, f32)> {
    let name = mc_data::block::sound_types().get(state.physics().sound_type as usize)?;
    let (n, volume, pitch, _) = BLOCK_SOUND_TYPES.iter().find(|(n, ..)| n == name)?;
    Some((n, *volume, *pitch))
}

/// `AbstractHorse.isWoodSoundType` (`AbstractHorse`).
fn is_wood_sound_type(name: &str) -> bool {
    matches!(name, "wood" | "nether_wood" | "stem" | "cherry_wood" | "bamboo_wood")
}

/// `step` for the data-driven families (`CowSoundVariant`/`PigSoundVariant`/`ChickenSoundVariant`/`WolfSoundVariant`
/// `stepSound()`, `Pig`, `Chicken`, `Wolf`, `AbstractCow`), volume `0.15`, pitch `1.0`.
fn family_step(key: &str, baby: bool, family: &str) -> &'static str {
    match family {
        "cow" => {
            if key == "moody" { "minecraft:entity.cow_moody.step" } else { "minecraft:entity.cow.step" }
        }
        "pig" => {
            if baby { "minecraft:entity.baby_pig.step" } else { "minecraft:entity.pig.step" }
        }
        "chicken" => {
            if baby { "minecraft:entity.baby_chicken.step" } else { "minecraft:entity.chicken.step" }
        }
        _ => {
            if baby { "minecraft:entity.baby_wolf.step" } else { "minecraft:entity.wolf.step" }
        }
    }
}

/// The step sound of `mob` on `effect` (the block under it), as `(event, volume, pitch)`, or `None` when the mob plays no step.
/// `baby` is the mob's baby state; `in_lava` is `isInLava()`. The caller only asks for emitting mobs (`EVENTS` mobs never reach here).
pub fn mob_step_sound(
    mob: &MobData,
    baby: bool,
    in_lava: bool,
    effect: mc_data::block::BlockState,
    snow_above: bool,
) -> Option<(&'static str, f32, f32)> {
    use MobVariant as V;
    let fixed = |event: &'static str| Some((event, 0.15, 1.0));
    match &mob.variant {
        V::Frostbite { .. } => fixed("minecraft:entity.frostbite.step"),
        // `Zombie.getStepSound` (`Zombie`), inherited by Husk, ZombieVillager and ZombifiedPiglin.
        V::Zombie { .. } | V::Husk { .. } | V::ZombieVillager { .. } | V::ZombifiedPiglin { .. } => fixed("minecraft:entity.zombie.step"),
        // `Drowned.getStepSound` (`Drowned`).
        V::Drowned { .. } => fixed("minecraft:entity.drowned.step"),
        // `AbstractSkeleton.playStepSound` → `getStepSound` (`Skeleton`, `Stray`, `Bogged`, `WitherSkeleton`, `Parched`).
        V::Skeleton => fixed("minecraft:entity.skeleton.step"),
        V::Stray { .. } => fixed("minecraft:entity.stray.step"),
        V::Bogged { .. } => fixed("minecraft:entity.bogged.step"),
        V::WitherSkeleton => fixed("minecraft:entity.wither_skeleton.step"),
        V::Parched { .. } => fixed("minecraft:entity.parched.step"),
        // `Spider`, `CaveSpider` inherits it.
        V::Spider { .. } | V::CaveSpider { .. } => fixed("minecraft:entity.spider.step"),
        V::Hoglin { .. } => fixed("minecraft:entity.hoglin.step"),
        V::Zoglin { .. } => fixed("minecraft:entity.zoglin.step"),
        V::Piglin { .. } => fixed("minecraft:entity.piglin.step"),
        V::PiglinBrute { .. } => fixed("minecraft:entity.piglin_brute.step"),
        V::Ravager { .. } => fixed("minecraft:entity.ravager.step"),
        V::Creaking { .. } => fixed("minecraft:entity.creaking.step"),
        // `Warden.playStepSound` (`Warden`): volume 10.0.
        V::Warden { .. } => Some(("minecraft:entity.warden.step", 10.0, 1.0)),
        // `Strider.playStepSound`: the lava step at full volume.
        V::Strider { .. } => Some((
            if in_lava { "minecraft:entity.strider.step_lava" } else { "minecraft:entity.strider.step" },
            1.0,
            1.0,
        )),
        // `IronGolem.playStepSound` (`IronGolem`): volume 1.0.
        V::IronGolem { .. } => Some(("minecraft:entity.iron_golem.step", 1.0, 1.0)),
        // `CopperGolem.playStepSound`: the oxidation level's step at full volume.
        V::CopperGolem { weather_state, .. } => Some((
            match weather_state {
                2 => "minecraft:entity.copper_golem_weathered.step",
                3 => "minecraft:entity.copper_golem_oxidized.step",
                _ => "minecraft:entity.copper_golem.step",
            },
            1.0,
            1.0,
        )),
        // `Camel.playStepSound` (`Camel`): the sand set on the camel sand tag, volume 1.0.
        V::Camel { .. } => {
            let sand = mc_data::tags::block_contains("minecraft:camel_sand_step_sound_blocks", effect.block().0);
            Some((if sand { "minecraft:entity.camel.step_sand" } else { "minecraft:entity.camel.step" }, 1.0, 1.0))
        }
        // `CamelHusk.playStepSound`: the same two sets at volume 0.4.
        V::CamelHusk { .. } => {
            let sand = mc_data::tags::block_contains("minecraft:camel_sand_step_sound_blocks", effect.block().0);
            Some((
                if sand { "minecraft:entity.camel_husk.step_sand" } else { "minecraft:entity.camel_husk.step" },
                0.4,
                1.0,
            ))
        }
        // `AbstractHorse.playStepSound` (`AbstractHorse`) without a rider: the block's sound type, snow above
        // replacing it, wood at `HORSE_STEP_WOOD`, the rest at `HORSE_STEP` (`HORSE_STEP_BABY` when a baby). A liquid block
        // makes no sound. A ridden horse's gallop counter is applied by `play_mob_step_sound` (`gallop_step`).
        V::Horse { .. } | V::Donkey { .. } | V::Mule { .. } | V::SkeletonHorse { .. } | V::ZombieHorse { .. } => {
            if effect.physics().liquid {
                return None;
            }
            // `soundType = blockState.getSoundType()`, replaced by the snow layer's when snow is above (`AbstractHorse`).
            let (name, volume, pitch) = if snow_above {
                ("snow", 1.0_f32, 1.0_f32)
            } else {
                sound_type_of(effect)?
            };
            let event = if is_wood_sound_type(name) {
                "minecraft:entity.horse.step_wood"
            } else if baby {
                "minecraft:entity.baby_horse.step"
            } else {
                "minecraft:entity.horse.step"
            };
            Some((event, volume * 0.15, pitch))
        }
        // `Llama.playStepSound` (`Llama`), inherited by the trader llama.
        V::Llama { .. } | V::TraderLlama { .. } => fixed("minecraft:entity.llama.step"),
        // `Sheep.playStepSound` (`Sheep`).
        V::Sheep { .. } => fixed("minecraft:entity.sheep.step"),
        // `Pig`, `Chicken`, `Wolf`, `AbstractCow` (the cow and the mooshroom): the sound set's step.
        V::Pig { sound_variant, .. } => Some((family_step(sound_key(sound_variant), baby, "pig"), 0.15, 1.0)),
        V::Chicken { sound_variant, .. } => Some((family_step(sound_key(sound_variant), baby, "chicken"), 0.15, 1.0)),
        V::Wolf { sound_variant, .. } => Some((family_step(sound_key(sound_variant), baby, "wolf"), 0.15, 1.0)),
        V::Cow { sound_variant, .. } => Some((family_step(sound_key(sound_variant), false, "cow"), 0.15, 1.0)),
        V::Mooshroom { .. } => Some((family_step("classic", false, "cow"), 0.15, 1.0)),
        // Per-type fixed steps.
        V::Panda { .. } => fixed("minecraft:entity.panda.step"),
        V::PolarBear { .. } => fixed("minecraft:entity.polar_bear.step"),
        V::Armadillo { .. } => fixed("minecraft:entity.armadillo.step"),
        V::Goat { .. } => fixed("minecraft:entity.goat.step"),
        V::Frog { .. } => fixed("minecraft:entity.frog.step"),
        V::Parrot { .. } => fixed("minecraft:entity.parrot.step"),
        V::Sniffer { .. } => fixed("minecraft:entity.sniffer.step"),
        // `Turtle.playStepSound` (`Turtle`): the baby set.
        V::Turtle { .. } => fixed(if baby { "minecraft:entity.turtle.shamble_baby" } else { "minecraft:entity.turtle.shamble" }),
        // Empty `playStepSound` overrides: no step (`AbstractNautilus`, `AbstractFish`, `HappyGhast`, `Bee`, `Allay`).
        V::Nautilus { .. } | V::ZombieNautilus { .. } | V::Cod { .. } | V::Salmon { .. } | V::TropicalFish { .. }
        | V::Pufferfish { .. } | V::HappyGhast { .. } | V::Bee { .. } | V::Allay { .. } => None,
        // Everything else uses `Entity.playStepSound`'s block default.
        _ => block_step_sound(effect),
    }
}

/// The sound-variant key of a data-driven family (`classic` when none is stored).
fn sound_key(sound_variant: &Option<String>) -> &str {
    match sound_variant.as_deref() {
        Some(s) => s.strip_prefix("minecraft:").unwrap_or(s),
        None => "classic",
    }
}

/// `Entity.walkingStepSound` → `playStepSound` (`Entity`) for the mob `eid`, on the effect cell `effect_pos`
/// (`vibrationAndSoundEffectsFromBlock`'s `pos`, `Entity`). The sound plays at the feet through `Entity.playSound`,
/// so a silent mob makes no sound (`interact::play_mob_sound`). A horse with a passenger that can gallop takes the ridden
/// branch (`AbstractHorse`, see [`gallop_step`]).
pub fn play_mob_step_sound(
    server: &mut beichen_state::ServerState,
    eid: i32,
    effect_pos: mc_data::math::BlockPos,
    effect: mc_data::block::BlockState,
) {
    let level = server.entity_level(eid);
    let above = mc_data::math::BlockPos::new(effect_pos.x, effect_pos.y + 1, effect_pos.z);
    let snow_above = server.level(level).world.block_state(above).block().name() == "minecraft:snow";
    let rode = beichen_gameplay_world::vehicle::is_vehicle(server, eid);
    let Some(e) = server.entity_of_mut(eid) else { return };
    let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else { return };
    let baby = mob.variant.is_baby() || mob.age < 0;
    let in_lava = mob.ai.state.in_lava;
    let Some(mut step) = mob_step_sound(mob, baby, in_lava, effect, snow_above) else { return };
    // `AbstractHorse.canGallop`: every AbstractHorse but the chested ones (`AbstractChestedHorse`).
    let can_gallop = matches!(mob.variant, MobVariant::Horse { .. } | MobVariant::SkeletonHorse { .. } | MobVariant::ZombieHorse { .. });
    if rode && can_gallop {
        let Some(ridden) = gallop_step(&mut mob.gallop_sound_counter, step) else { return };
        step = ridden;
    }
    crate::mobs::interact::play_mob_sound(server, eid, step.0, step.1, step.2);
}

/// `AbstractHorse.playStepSound`'s ridden branch (`AbstractHorse`, `playGallopSound`): a step of a horse
/// with a passenger increments `gallopSoundCounter`. The first five are wood steps (`HORSE_STEP_WOOD`) whatever the block, then
/// `HORSE_GALLOP` on every third. The gallop has the step's volume and pitch (`soundType.getVolume() * 0.15`, `getPitch()`).
/// `AbstractHorse.tickRidden` resets the counter only where `isLocalInstanceAuthoritative()` (`AbstractHorse`,
/// `Entity`): on the server that is false for a client-controlled rider, so the server never resets it. A
/// non-player rider (a zombie jockey) keeps counting.
pub fn gallop_step(counter: &mut i32, step: (&'static str, f32, f32)) -> Option<(&'static str, f32, f32)> {
    *counter += 1;
    if *counter > 5 {
        (*counter % 3 == 0).then_some(("minecraft:entity.horse.gallop", step.1, step.2))
    } else {
        Some(("minecraft:entity.horse.step_wood", step.1, step.2))
    }
}

/// `Entity.shouldPlayAmethystStepSound` and `playAmethystStepSound` (`Entity`): on a `crystal_sound_blocks`
/// block, a step plays `AMETHYST_BLOCK_CHIME` once 20 ticks have passed since the last chime. The intensity decays by
/// `0.997` per tick since then, gains `0.07` (capped at 1), and sets the volume (`0.1 + intensity · 1.2`) and the pitch
/// (`0.5 + intensity · r · 1.2`, one draw from the entity's stream). Returns the chime's `(volume, pitch)`, or `None` when
/// no chime plays and the state is left alone.
pub fn amethyst_step_chime(
    state: mc_data::block::BlockState,
    intensity: &mut f32,
    last_tick: &mut i32,
    tick: i32,
    rng: &mut mc_random::GameRng,
) -> Option<(f32, f32)> {
    if !state.is_in_tag("minecraft:crystal_sound_blocks") || tick < *last_tick + 20 {
        return None;
    }
    *intensity *= 0.997_f64.powi(tick - *last_tick) as f32;
    *intensity = (*intensity + 0.07).min(1.0);
    let pitch = 0.5 + *intensity * rng.next_f32() * 1.2;
    let volume = 0.1 + *intensity * 1.2;
    *last_tick = tick;
    Some((volume, pitch))
}

/// The amethyst chime of a mob's step (`Entity.walkingStepSound`, `Entity`): a `NEUTRAL` sound from the mob
/// (`Entity.getSoundSource`, `Entity`), silent-aware through `interact::play_mob_sound`.
pub fn play_mob_amethyst_chime(server: &mut beichen_state::ServerState, eid: i32, state: mc_data::block::BlockState) {
    let Some((mut intensity, mut last, tick)) = server.entity_of(eid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Mob(mob) => Some((mob.crystal_sound_intensity, mob.last_crystal_sound_tick, e.tick_count())),
        _ => None,
    }) else {
        return;
    };
    let Some(rng) = server.entity_random(eid) else { return };
    let Some((volume, pitch)) = amethyst_step_chime(state, &mut intensity, &mut last, tick, rng) else { return };
    if let Some(beichen_player::entity::store::EntData::Mob(mob)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.crystal_sound_intensity = intensity;
        mob.last_crystal_sound_tick = last;
    }
    crate::mobs::interact::play_mob_sound(server, eid, "minecraft:block.amethyst_block.chime", volume, pitch);
}

/// The amethyst chime of a player's step (`Entity.walkingStepSound`): the chime is `Entity.playSound`, which a player sends
/// to the other players (`Player.playSound`, `Player`), from `PLAYERS`. The tick is the server's, since
/// the gap and the decay only use differences of the player's tick count.
pub fn play_player_amethyst_chime(
    server: &mut beichen_state::ServerState,
    eid: i32,
    feet: mc_data::math::Vec3,
    state: mc_data::block::BlockState,
) {
    let tick = server.core().tick_count as i32;
    let Some((mut intensity, mut last)) = server.players().players.get(&eid).map(|p| (p.crystal_sound_intensity, p.last_crystal_sound_tick)) else {
        return;
    };
    let Some(rng) = server.entity_random(eid) else { return };
    let Some((volume, pitch)) = amethyst_step_chime(state, &mut intensity, &mut last, tick, rng) else { return };
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.crystal_sound_intensity = intensity;
        p.last_crystal_sound_tick = last;
    }
    play_player_sound(server, eid, feet, "minecraft:block.amethyst_block.chime", volume, pitch);
}

/// `Player.playSound` (`Player`): `Level.playSound(this, …)` sends the sound to every player but this one
/// (`ServerLevel.playSeededSound` → `PlayerList.broadcast(except)`), from the player's sound source (`PLAYERS`, id 7).
fn play_player_sound(server: &beichen_state::ServerState, eid: i32, feet: mc_data::math::Vec3, event: &str, volume: f32, pitch: f32) {
    crate::entities::broadcast_sound_except(server, server.player_level(eid), eid, event, feet, SoundSource::Players, volume, pitch);
}

/// `Entity.playStepSound` for a player (`Entity`): in water, `waterSwimSound` and then `playMuffledStepSound`
/// (volume × 0.05, pitch × 0.8 of the block under the player); on land the step of the primary
/// step block (`getPrimaryStepSoundBlockPos`, : the block above when it is in `inside_step_sound_blocks` or
/// `combination_step_sound_blocks`), at volume × 0.15.
pub fn play_player_walk_sounds(
    server: &mut beichen_state::ServerState,
    eid: i32,
    feet: mc_data::math::Vec3,
    effect_pos: mc_data::math::BlockPos,
    effect: mc_data::block::BlockState,
    in_water: bool,
) {
    if in_water {
        play_player_swim_sound(server, eid, feet);
        if let Some((event, volume, pitch)) = block_step_sound(effect) {
            play_player_sound(server, eid, feet, event, volume * 0.05, pitch * 0.8);
        }
        return;
    }
    let level = server.player_level(eid);
    let above = mc_data::math::BlockPos::new(effect_pos.x, effect_pos.y + 1, effect_pos.z);
    let above_state = server.level(level).world.block_state(above);
    let primary = if above_state.is_in_tag("minecraft:inside_step_sound_blocks")
        || above_state.is_in_tag("minecraft:combination_step_sound_blocks")
    {
        above_state
    } else {
        effect
    };
    if let Some((event, volume, pitch)) = block_step_sound(primary) {
        play_player_sound(server, eid, feet, event, volume * 0.15, pitch);
    }
}

/// The player's `waterSwimSound` (`Entity`, `Player.getSwimSound` = `PLAYER_SWIM`, `Player`): the speed
/// volume with a 0.35 modifier (no passenger), pitch `1 + (nextFloat − nextFloat) · 0.4` from the player's stream.
pub fn play_player_swim_sound(server: &mut beichen_state::ServerState, eid: i32, feet: mc_data::math::Vec3) {
    let Some(vel) = server.players().players.get(&eid).map(|p| p.delta) else { return };
    let volume = water_speed(vel, 0.35);
    let Some(rng) = server.entity_random(eid) else { return };
    let (a, b) = (rng.next_f32(), rng.next_f32());
    play_player_sound(server, eid, feet, "minecraft:entity.player.swim", volume, 1.0 + (a - b) * 0.4);
}

/// `doWaterSplashEffect` for a player (`Entity`, `Player`): modifier 0.2, `PLAYER_SPLASH` under
/// speed 0.25, else `PLAYER_SPLASH_HIGH_SPEED`, with the same pitch draw.
pub fn play_player_splash_sound(server: &mut beichen_state::ServerState, eid: i32, feet: mc_data::math::Vec3) {
    let Some(vel) = server.players().players.get(&eid).map(|p| p.delta) else { return };
    let speed = water_speed(vel, 0.2);
    let event = if speed < 0.25 { "minecraft:entity.player.splash" } else { "minecraft:entity.player.splash.high_speed" };
    let Some(rng) = server.entity_random(eid) else { return };
    let (a, b) = (rng.next_f32(), rng.next_f32());
    play_player_sound(server, eid, feet, event, speed, 1.0 + (a - b) * 0.4);
}

/// `getSwimSound` (`Entity`, `GENERIC_SWIM`) and its overrides: the swim event of a mob by its type.
fn swim_event(type_name: &str, baby: bool) -> &'static str {
    match type_name.strip_prefix("minecraft:").unwrap_or(type_name) {
        "turtle" => "minecraft:entity.turtle.swim",
        // `Nautilus.getSwimSound` (`Nautilus`): the baby set while a baby.
        "nautilus" => {
            if baby { "minecraft:entity.baby_nautilus.swim" } else { "minecraft:entity.nautilus.swim" }
        }
        "zombie_nautilus" => "minecraft:entity.zombie_nautilus.swim",
        // `AbstractFish.getSwimSound` (`AbstractFish`).
        "cod" | "salmon" | "tropical_fish" | "pufferfish" => "minecraft:entity.fish.swim",
        "dolphin" => "minecraft:entity.dolphin.swim",
        "axolotl" => "minecraft:entity.axolotl.swim",
        "drowned" => "minecraft:entity.drowned.swim",
        // `Monster.getSwimSound` (`Monster`) and `Hoglin` (`Hoglin`): the hostile set.
        name if mc_data::entity::is_monster(name) || name == "hoglin" => "minecraft:entity.hostile.swim",
        _ => "minecraft:entity.generic.swim",
    }
}

/// `getSwimSplashSound` and `getSwimHighSpeedSplashSound` (`Entity`): the low-speed and high-speed splash of a mob.
fn splash_events(type_name: &str) -> (&'static str, &'static str) {
    match type_name.strip_prefix("minecraft:").unwrap_or(type_name) {
        // `Dolphin.getSwimSplashSound` (`Dolphin`) and `Axolotl` (`Axolotl`); the high-speed one is generic.
        "dolphin" => ("minecraft:entity.dolphin.splash", "minecraft:entity.generic.splash"),
        "axolotl" => ("minecraft:entity.axolotl.splash", "minecraft:entity.generic.splash"),
        // `Monster.getSwimSplashSound` (`Monster`) and `Hoglin` (`Hoglin`).
        name if mc_data::entity::is_monster(name) || name == "hoglin" => {
            ("minecraft:entity.hostile.splash", "minecraft:entity.generic.splash")
        }
        _ => ("minecraft:entity.generic.splash", "minecraft:entity.generic.splash"),
    }
}

/// The speed `Entity.waterSwimSound` / `doWaterSplashEffect` compute: `min(1, sqrt(x²·0.2 + y² + z²·0.2) · modifier)`
/// (`Entity`). The modifier is 0.35 for a swim and 0.2 for a splash, for an unridden mob.
fn water_speed(vel: mc_data::math::Vec3, modifier: f32) -> f32 {
    let s = (vel.x * vel.x * 0.20000000298023224 + vel.y * vel.y + vel.z * vel.z * 0.20000000298023224).sqrt() as f32;
    (s * modifier).min(1.0)
}

/// `Entity.waterSwimSound` → `playSwimSound` (`Entity`): the swim event at the speed volume and
/// the pitch `1 + (nextFloat - nextFloat) · 0.4` from the entity stream.
pub fn play_mob_swim_sound(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return };
    let type_name = mob.type_name().to_string();
    let baby = mob.variant.is_baby() || mob.age < 0;
    let volume = water_speed(e.vel, 0.35);
    let Some(rng) = server.entity_random(eid) else { return };
    let (a, b) = (rng.next_f32(), rng.next_f32());
    let pitch = 1.0 + (a - b) * 0.4;
    crate::mobs::interact::play_mob_sound(server, eid, swim_event(&type_name, baby), volume, pitch);
}

/// `Entity.doWaterSplashEffect`'s sound (`Entity`): the low-speed splash under 0.25 speed, else the high-speed one,
/// at the speed volume and the same pitch draw.
pub fn play_mob_splash_sound(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return };
    let type_name = mob.type_name().to_string();
    let speed = water_speed(e.vel, 0.2);
    let (low, high) = splash_events(&type_name);
    let event = if speed < 0.25 { low } else { high };
    let Some(rng) = server.entity_random(eid) else { return };
    let (a, b) = (rng.next_f32(), rng.next_f32());
    let pitch = 1.0 + (a - b) * 0.4;
    crate::mobs::interact::play_mob_sound(server, eid, event, speed, pitch);
}
#[cfg(test)]
mod tests {
    use super::*;
    use beichen_player::entity::living::MobData;

    fn block(name: &str) -> mc_data::block::BlockState {
        mc_data::block::Block::from_name(name).expect(name).default_state()
    }

    fn mob(type_name: &str) -> MobData {
        MobData::new(type_name).expect(type_name)
    }

    /// `Zombie.getStepSound` (`Zombie`) at `0.15` and pitch `1.0` (`Zombie.playStepSound`).
    #[test]
    fn a_zombie_steps_with_its_own_set() {
        let stone = block("minecraft:stone");
        assert_eq!(mob_step_sound(&mob("minecraft:zombie"), false, false, stone, false), Some(("minecraft:entity.zombie.step", 0.15, 1.0)));
    }

    /// `Warden.playStepSound` plays at volume 10.0 (`Warden`).
    #[test]
    fn a_warden_steps_at_volume_ten() {
        let stone = block("minecraft:stone");
        assert_eq!(mob_step_sound(&mob("minecraft:warden"), false, false, stone, false), Some(("minecraft:entity.warden.step", 10.0, 1.0)));
    }

    /// A mob with no `playStepSound` override uses the block's `SoundType`: stone's step at `volume * 0.15` (`Entity`).
    #[test]
    fn an_enderman_steps_with_the_block_sound() {
        let stone = block("minecraft:stone");
        assert_eq!(mob_step_sound(&mob("minecraft:enderman"), false, false, stone, false), Some(("minecraft:block.stone.step", 0.15, 1.0)));
    }

    /// `AbstractHorse.playStepSound` with snow above: the snow's sound type, not the block's (`AbstractHorse`), and the baby step.
    #[test]
    fn a_baby_horse_steps_on_snow_with_the_baby_set() {
        let stone = block("minecraft:stone");
        assert_eq!(
            mob_step_sound(&mob("minecraft:horse"), true, false, stone, true),
            Some(("minecraft:entity.baby_horse.step", 0.15, 1.0))
        );
    }

    /// A horse on wood makes the wood step (`AbstractHorse.isWoodSoundType`, `AbstractHorse`).
    #[test]
    fn a_horse_on_wood_makes_the_wood_step() {
        let planks = block("minecraft:oak_planks");
        assert_eq!(mob_step_sound(&mob("minecraft:horse"), false, false, planks, false), Some(("minecraft:entity.horse.step_wood", 0.15, 1.0)));
    }

    /// The moody cow's set (`cow_sound_variant`, `moody`): `cow_moody.step`.
    #[test]
    fn a_moody_cow_steps_with_its_own_set() {
        let stone = block("minecraft:stone");
        let mut cow = mob("minecraft:cow");
        cow.variant = MobVariant::Cow { variant: None, sound_variant: Some("minecraft:moody".to_string()) };
        assert_eq!(mob_step_sound(&cow, false, false, stone, false), Some(("minecraft:entity.cow_moody.step", 0.15, 1.0)));
    }

    /// `Nautilus`, `AbstractFish`, `HappyGhast`, `Bee` and `Allay` override `playStepSound` with nothing: no step.
    #[test]
    fn a_nautilus_makes_no_step_sound() {
        let stone = block("minecraft:stone");
        assert_eq!(mob_step_sound(&mob("minecraft:nautilus"), false, false, stone, false), None);
    }
}

#[cfg(test)]
mod gallop_tests {
    use super::{amethyst_step_chime, gallop_step};

    /// `AbstractHorse.playStepSound` ridden branch (`AbstractHorse`): steps 1-5 are wood steps, step 6 is the first
    /// gallop (`counter > 5 && counter % 3 == 0`), 7 and 8 are silent, 9 gallops again.
    #[test]
    fn a_ridden_horse_steps_five_wood_then_gallops_every_third() {
        let step = ("minecraft:entity.horse.step", 0.15_f32, 1.0_f32);
        let mut counter = 0;
        let got: Vec<Option<&str>> = (0..9).map(|_| gallop_step(&mut counter, step).map(|s| s.0)).collect();
        assert_eq!(
            got,
            vec![
                Some("minecraft:entity.horse.step_wood"),
                Some("minecraft:entity.horse.step_wood"),
                Some("minecraft:entity.horse.step_wood"),
                Some("minecraft:entity.horse.step_wood"),
                Some("minecraft:entity.horse.step_wood"),
                Some("minecraft:entity.horse.gallop"),
                None,
                None,
                Some("minecraft:entity.horse.gallop"),
            ]
        );
        assert_eq!(counter, 9, "every step counts, silent or not");
    }

    /// `playGallopSound` (`AbstractHorse`): the gallop keeps the step's volume and pitch
    /// (`soundType.getVolume() * 0.15`, `soundType.getPitch()`).
    #[test]
    fn the_gallop_keeps_the_step_volume_and_pitch() {
        let mut counter = 5;
        let got = gallop_step(&mut counter, ("minecraft:entity.horse.step", 0.15, 0.8));
        assert_eq!(got, Some(("minecraft:entity.horse.gallop", 0.15, 0.8)));
    }

    fn block_state(name: &str) -> mc_data::block::BlockState {
        mc_data::block::Block::from_name(name).expect(name).default_state()
    }

    /// `shouldPlayAmethystStepSound` (`Entity`): only a `crystal_sound_blocks` block, and only 20 ticks after
    /// the last chime. The first chime from zero raises the intensity to 0.07.
    #[test]
    fn an_amethyst_step_chimes_once_the_twenty_tick_gap_passes() {
        let mut rng = mc_random::GameRng::stream(0, 1);
        let (mut intensity, mut last) = (0.0_f32, 0_i32);
        assert!(amethyst_step_chime(block_state("minecraft:stone"), &mut intensity, &mut last, 100, &mut rng).is_none());
        assert_eq!((intensity, last), (0.0, 0), "a stone step leaves the state alone");

        let (volume, pitch) = amethyst_step_chime(block_state("minecraft:amethyst_block"), &mut intensity, &mut last, 100, &mut rng)
            .expect("amethyst chimes");
        assert!((intensity - 0.07).abs() < 1e-6, "intensity rises by 0.07 from zero");
        assert_eq!(last, 100);
        assert!((volume - (0.1 + 0.07 * 1.2)).abs() < 1e-6, "volume is 0.1 + intensity * 1.2 (Entity)");
        assert!((0.5..=0.5 + 0.07 * 1.2).contains(&pitch), "pitch is 0.5 + intensity * r * 1.2 (Entity)");

        assert!(
            amethyst_step_chime(block_state("minecraft:amethyst_block"), &mut intensity, &mut last, 119, &mut rng).is_none(),
            "19 ticks after the last chime is still inside the gap"
        );
        assert_eq!(last, 100);
    }

    /// `crystalSoundIntensity * 0.997^(tickCount - last)` then `min(1, +0.07)` (`Entity`): the decay runs over
    /// the gap, and the gain caps at 1.
    #[test]
    fn the_intensity_decays_over_the_gap_and_caps_at_one() {
        let mut rng = mc_random::GameRng::stream(0, 1);
        let (mut intensity, mut last) = (0.07_f32, 0_i32);
        amethyst_step_chime(block_state("minecraft:amethyst_block"), &mut intensity, &mut last, 20, &mut rng).expect("chimes");
        let decayed = 0.07_f32 * 0.997_f32.powi(20) + 0.07;
        assert!((intensity - decayed).abs() < 1e-5, "decay over 20 ticks then +0.07 (got {intensity}, want {decayed})");

        let (mut full, mut last2) = (1.0_f32, 0_i32);
        let (volume, _) = amethyst_step_chime(block_state("minecraft:amethyst_block"), &mut full, &mut last2, 20, &mut rng).expect("chimes");
        assert_eq!(full, 1.0, "the intensity caps at 1.0");
        assert!((volume - 1.3).abs() < 1e-6, "a full chime is volume 1.3 (0.1 + 1.0 * 1.2)");
    }
}
