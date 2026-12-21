//! `Mob.baseTick`'s ambient-sound roll (`Mob`) — one counter and
//! one `nextInt(1000)` per mob per tick.
//!
//! Vanilla:
//! ```java
//! if (this.isAlive() && this.random.nextInt(1000) < this.ambientSoundTime++) {
//!    this.resetAmbientSoundTime();          // ambientSoundTime = -interval
//!    this.playAmbientSound();               // makeSound(getAmbientSound())
//! }
//! ```
//! `getAmbientSoundInterval()` is 80 for every type unless it overrides it
//! (`Mob`). `makeSound` plays at `getSoundVolume()` = 1.0
//! (`LivingEntity`) and `getVoicePitch()`
//! ( = `(r - r) * 0.2 + 1.0`, babies `+ 1.5`), so the roll above
//! is the second and third `random.nextFloat()` on the entity's own stream.
//!
//! `playHurtSound` resets the counter too (`Mob`).
//!
//! The per-type `getAmbientSound` table: the port carries one row per
//! modelled type that overrides it, and `None` where vanilla returns null
//! (the `Mob` default, `Mob` → `getAmbientSound` null).
//! `Warden.getAmbientSound` (`Warden`) is the anger-level sound
//! and is null while roaring or digging.

use beichen_player::entity::living::MobVariant;

/// `Mob.getAmbientSoundInterval()` (`Mob`) — 80 unless the type
/// overrides it. The overrides in the reference tree:
/// `Animal`/`AgeableWaterCreature`/`WaterAnimal`/`AbstractGolem` 120
/// (`Animal`, `AgeableWaterCreature`, `WaterAnimal`,
/// `AbstractGolem`), `Cat` 120 (`Cat`), `Ocelot` 900
/// (`Ocelot`), `Turtle` 200 (`Turtle`), `Guardian` 160
/// (`Guardian`), `AbstractHorse` 400
/// (`AbstractHorse`), `HappyGhast`'s vehicle-scaled interval
/// (`HappyGhast`) and `Warden`'s 300 (`Warden`).
pub fn ambient_sound_interval(variant: &MobVariant, is_vehicle: bool) -> i32 {
    use MobVariant as V;
    match variant {
        // `Warden`.
        V::Warden { .. } => 300,
        // `Ocelot`.
        V::Ocelot { .. } => 900,
        // `Turtle`.
        V::Turtle { .. } => 200,
        // `Guardian`.
        V::Guardian { .. } | V::ElderGuardian { .. } => 160,
        // `AbstractHorse`.
        V::Horse { .. }
        | V::Donkey { .. }
        | V::Mule { .. }
        | V::SkeletonHorse { .. }
        | V::ZombieHorse { .. } => 400,
        // `Animal` and its water/golem siblings — every animal
        // family the port models.
        V::Cow { .. }
        | V::Mooshroom { .. }
        | V::Pig { .. }
        | V::Sheep { .. }
        | V::Chicken { .. }
        | V::Rabbit { .. }
        | V::Wolf { .. }
        | V::Cat { .. }
        | V::Fox { .. }
        | V::Parrot { .. }
        | V::Goat { .. }
        | V::Frog { .. }
        | V::Armadillo { .. }
        | V::PolarBear { .. }
        | V::Panda { .. }
        | V::Llama { .. }
        | V::TraderLlama { .. }
        | V::Camel { .. }
        | V::Sniffer { .. }
        | V::Bee { .. }
        | V::Nautilus { .. }
        | V::ZombieNautilus { .. }
        | V::CamelHusk { .. }
        | V::Axolotl { .. }
        | V::Dolphin { .. }
        | V::Squid { .. }
        | V::GlowSquid { .. }
        | V::Cod { .. }
        | V::Salmon { .. }
        | V::TropicalFish { .. }
        | V::Pufferfish { .. }
        | V::SnowGolem { .. }
        | V::IronGolem { .. }
        | V::CopperGolem { .. }
        | V::Villager { .. }
        | V::WanderingTrader { .. } => 120,
        // `HappyGhast`: `Animal`'s 120, multiplied by 6 with a passenger.
        V::HappyGhast { .. } => {
            if is_vehicle { 720 } else { 120 }
        }
        _ => 80,
    }
}

/// `getAmbientSound()` per modelled type — `None` where vanilla returns null
/// (`Mob`, and the overrides that gate on state).
pub fn ambient_sound(variant: &MobVariant) -> Option<&'static str> {
    use MobVariant as V;
    Some(match variant {
        // `Warden.getAmbientSound` (`Warden`): silent while
        // ROARING or digging/emerging, else the anger level's sound
        // (`AngerLevel.getAmbientSound`, `anger_management.rs:52-58`).
        V::Warden { pose, anger, .. } => {
            if matches!(*pose, beichen_player::pose::ROARING | beichen_player::pose::DIGGING | beichen_player::pose::EMERGING) {
                return None;
            }
            beichen_player::anger_management::AngerLevel::by_anger(anger.highest_anger).ambient_sound()
        }
        V::Zombie { .. } | V::Husk { .. } => "minecraft:entity.zombie.ambient",
        V::Frostbite { .. } => "minecraft:entity.frostbite.ambient",
        V::Drowned { .. } => "minecraft:entity.drowned.ambient",
        V::ZombieVillager { .. } => "minecraft:entity.zombie_villager.ambient",
        V::ZombifiedPiglin { .. } => "minecraft:entity.zombified_piglin.ambient",
        V::Skeleton | V::Stray { .. } => "minecraft:entity.skeleton.ambient",
        V::WitherSkeleton => "minecraft:entity.wither_skeleton.ambient",
        V::Bogged { .. } => "minecraft:entity.bogged.ambient",
        // `Creeper` overrides no `getAmbientSound` (`Creeper`), so it
        // inherits `Mob`'s null (`Mob`) — no ambient row. Its only
        // rows are hurt/death (`Creeper`), which the damage path
        // plays. `entity.creeper.primary` was never a registry name: it encoded
        // as `VarInt 0` (an inline-event marker) and the client threw
        // "failed to decode packet clientbound/minecraft:sound".
        V::Creeper { .. } => return None,
        V::Spider { .. } => "minecraft:entity.spider.ambient",
        V::CaveSpider { .. } => "minecraft:entity.spider.ambient",
        V::Enderman { .. } => "minecraft:entity.enderman.ambient",
        V::Witch { .. } => "minecraft:entity.witch.ambient",
        V::Slime { .. } => "minecraft:entity.slime.squish",
        V::MagmaCube { .. } => "minecraft:entity.magma_cube.squish",
        V::Silverfish { .. } => "minecraft:entity.silverfish.ambient",
        // `Blaze.getAmbientSound` (`Blaze`). `BLAZE_BURN` is client-only (`Blaze.aiStep`).
        V::Blaze { .. } => "minecraft:entity.blaze.ambient",
        V::Ghast { .. } => "minecraft:entity.ghast.ambient",
        V::Hoglin { .. } | V::Zoglin { .. } => "minecraft:entity.hoglin.ambient",
        V::Piglin { .. } => "minecraft:entity.piglin.ambient",
        V::PiglinBrute { .. } => "minecraft:entity.piglin_brute.ambient",
        V::Shulker { .. } => "minecraft:entity.shulker.ambient",
        V::Guardian { .. } | V::ElderGuardian { .. } => "minecraft:entity.guardian.ambient",
        V::Vindicator { .. } => "minecraft:entity.vindicator.ambient",
        V::Pillager { .. } => "minecraft:entity.pillager.ambient",
        V::Evoker { .. } => "minecraft:entity.evoker.ambient",
        V::Illusioner { .. } => "minecraft:entity.illusioner.ambient",
        // `Animal.getAmbientSound` families with a plain ambient row.
        V::Cow { .. } | V::Mooshroom { .. } => "minecraft:entity.cow.ambient",
        V::Pig { .. } => "minecraft:entity.pig.ambient",
        V::Sheep { .. } => "minecraft:entity.sheep.ambient",
        V::Chicken { .. } => "minecraft:entity.chicken.ambient",
        V::Rabbit { .. } => "minecraft:entity.rabbit.ambient",
        V::Wolf { .. } => "minecraft:entity.wolf.ambient",
        V::Cat { .. } => "minecraft:entity.cat.ambient",
        V::Horse { .. }
        | V::Donkey { .. }
        | V::Mule { .. }
        | V::SkeletonHorse { .. }
        | V::ZombieHorse { .. } => "minecraft:entity.horse.ambient",
        V::Llama { .. } | V::TraderLlama { .. } => "minecraft:entity.llama.ambient",
        V::PolarBear { .. } => "minecraft:entity.polar_bear.ambient",
        V::Panda { .. } => "minecraft:entity.panda.ambient",
        V::Fox { .. } => "minecraft:entity.fox.ambient",
        V::Bee { .. } => "minecraft:entity.bee.loop",
        V::Goat { .. } => "minecraft:entity.goat.ambient",
        V::Frog { .. } => "minecraft:entity.frog.ambient",
        V::Armadillo { .. } => "minecraft:entity.armadillo.ambient",
        V::Turtle { .. } => "minecraft:entity.turtle.ambient_land",
        V::Sniffer { .. } => "minecraft:entity.sniffer.scenting",
        V::Camel { .. } => "minecraft:entity.camel.ambient",
        V::Ravager { .. } => "minecraft:entity.ravager.ambient",
        V::Phantom { .. } => "minecraft:entity.phantom.ambient",
        V::Vex { .. } => "minecraft:entity.vex.ambient",
        V::Allay { .. } => "minecraft:entity.allay.ambient_with_item",
        V::Breeze { .. } => "minecraft:entity.breeze.idle_air",
        V::Creaking { .. } => "minecraft:entity.creaking.ambient",
        V::Axolotl { .. } => "minecraft:entity.axolotl.idle_air",
        V::Bat { .. } => "minecraft:entity.bat.ambient",
        V::Squid { .. } => "minecraft:entity.squid.ambient",
        V::GlowSquid { .. } => "minecraft:entity.glow_squid.ambient",
        V::Dolphin { .. } => "minecraft:entity.dolphin.ambient_water",
        V::Cod { .. } => "minecraft:entity.cod.ambient",
        V::Salmon { .. } => "minecraft:entity.salmon.ambient",
        V::TropicalFish { .. } => "minecraft:entity.tropical_fish.ambient",
        // `Pufferfish` overrides only death/hurt/flop (`Pufferfish`);
        // it inherits `AbstractFish`'s `getAmbientSound` (null), so there is no
        // ambient row. `entity.puffer_fish.ambient` was never a registry name —
        // it encoded as a garbage inline event and the client dropped the packet.
        V::Pufferfish { .. } => return None,
        V::Strider { .. } => "minecraft:entity.strider.ambient",
        V::SnowGolem { .. } => "minecraft:entity.snow_golem.ambient",
        V::Wither { .. } => "minecraft:entity.wither.ambient",
        // The `Mob` default (null `getAmbientSound`) — every type without an
        // override, and the passive types whose `getAmbientSound` returns null.
        _ => return None,
    })
}

/// `Mob.getAmbientSound` for `mob` with its state (`game_time` is the level's game time): the overrides that gate on state,
/// and the stateless table (`ambient_sound`) for the rest.
pub fn ambient_sound_for(
    server: &beichen_state::ServerState,
    eid: i32,
    mob: &beichen_player::entity::living::MobData,
    game_time: i64,
    fox_screech: bool,
) -> Option<&'static str> {
    use beichen_menu::MenuKind;
    use MobVariant as V;
    let baby = crate::mobs::mob_is_baby_vanilla(mob);
    let in_water = mob.ai.state.in_water;
    match &mob.variant {
        // `Villager.getAmbientSound` (`Villager`): silent while asleep, the trade sound while a player trades with it
        // (`isTrading()`: a player's merchant menu names this villager).
        V::Villager { sleeping, .. } => {
            if *sleeping {
                return None;
            }
            let trading = server
                .players().players
                .values()
                .any(|p| matches!(&p.open_menu, Some(m) if matches!(m.kind, MenuKind::Merchant { entity_id } if entity_id == eid)));
            Some(if trading { "minecraft:entity.villager.trade" } else { "minecraft:entity.villager.ambient" })
        }
        // `Goat.getAmbientSound` (`Goat`): the screaming set while screaming.
        V::Goat { screaming, .. } => {
            Some(if *screaming { "minecraft:entity.goat.screaming.ambient" } else { "minecraft:entity.goat.ambient" })
        }
        // `ZombifiedPiglin.getAmbientSound` (`ZombifiedPiglin`): the angry set while `isAngry()`, which is a
        // persistent anger end time still ahead (`NeutralMob.isAngry`, `NeutralMob`).
        V::ZombifiedPiglin { anger_end_time, .. } => {
            let angry = *anger_end_time > 0 && *anger_end_time - game_time > 0;
            Some(if angry { "minecraft:entity.zombified_piglin.angry" } else { "minecraft:entity.zombified_piglin.ambient" })
        }
        // `Zoglin.getAmbientSound` (`Zoglin`): the angry set while the brain holds an `ATTACK_TARGET` memory.
        V::Zoglin { .. } => {
            let angry = mob
                .ai
                .brain
                .as_ref()
                .is_some_and(|b| b.has_memory(mc_ai::brain::MemoryModuleType::AttackTarget));
            Some(if angry { "minecraft:entity.zoglin.angry" } else { "minecraft:entity.zoglin.ambient" })
        }
        // `Panda.getAmbientSound` (`Panda`): aggressive and worried by the derived gene variant.
        V::Panda { main_gene, hidden_gene, .. } => Some(match panda_variant(*main_gene, *hidden_gene) {
            PANDA_GENE_AGGRESSIVE => "minecraft:entity.panda.aggressive_ambient",
            PANDA_GENE_WORRIED => "minecraft:entity.panda.worried_ambient",
            _ => "minecraft:entity.panda.ambient",
        }),
        // `Turtle.getAmbientSound` (`Turtle`): the land set on an adult turtle on the ground out of the water; otherwise
        // `super`, which is `Mob`'s null.
        V::Turtle { .. } => {
            let on_ground = server.entity_of(eid).is_some_and(|e| e.on_ground);
            if !in_water && on_ground && !baby { Some("minecraft:entity.turtle.ambient_land") } else { None }
        }
        // `HappyGhast.getAmbientSound` (`HappyGhast`): the ghastling set while a baby.
        V::HappyGhast { .. } => Some(if baby {
            "minecraft:entity.ghastling.ambient"
        } else {
            "minecraft:entity.happy_ghast.ambient"
        }),
        // `Fox.getAmbientSound` (`Fox`): asleep → sleep; the night screech (its roll and player check are the caller's);
        // else ambient.
        V::Fox { sleeping, .. } => Some(if *sleeping {
            "minecraft:entity.fox.sleep"
        } else if fox_screech {
            "minecraft:entity.fox.screech"
        } else {
            "minecraft:entity.fox.ambient"
        }),
        // `Horse`, `Donkey`, `Mule`, `SkeletonHorse`, `ZombieHorse` (`* Java`): their own sets; the skeleton's water set while its
        // eye is in water (approximated by the body being in water).
        V::Horse { .. } => Some(if baby { "minecraft:entity.baby_horse.ambient" } else { "minecraft:entity.horse.ambient" }),
        V::Donkey { .. } => Some("minecraft:entity.donkey.ambient"),
        V::Mule { .. } => Some("minecraft:entity.mule.ambient"),
        V::SkeletonHorse { .. } => Some(if in_water {
            "minecraft:entity.skeleton_horse.ambient_water"
        } else {
            "minecraft:entity.skeleton_horse.ambient"
        }),
        V::ZombieHorse { .. } => Some("minecraft:entity.zombie_horse.ambient"),
        // `PolarBear.getAmbientSound` (`PolarBear`): the baby set while a baby.
        V::PolarBear { .. } => Some(if baby { "minecraft:entity.polar_bear.ambient_baby" } else { "minecraft:entity.polar_bear.ambient" }),
        // `Dolphin`, `Axolotl`, `Drowned` (`* Java`): the water set in water.
        V::Dolphin { .. } => Some(if in_water { "minecraft:entity.dolphin.ambient_water" } else { "minecraft:entity.dolphin.ambient" }),
        V::Axolotl { .. } => Some(if in_water { "minecraft:entity.axolotl.idle_water" } else { "minecraft:entity.axolotl.idle_air" }),
        V::Drowned { .. } => Some(if in_water { "minecraft:entity.drowned.ambient_water" } else { "minecraft:entity.drowned.ambient" }),
        // `Guardian`, `ElderGuardian` (`* Java`): the land set out of water.
        V::Guardian { .. } => Some(if in_water { "minecraft:entity.guardian.ambient" } else { "minecraft:entity.guardian.ambient_land" }),
        V::ElderGuardian { .. } => Some(if in_water {
            "minecraft:entity.elder_guardian.ambient"
        } else {
            "minecraft:entity.elder_guardian.ambient_land"
        }),
        // `Nautilus.getAmbientSound` (`Nautilus`): baby and water sets, the underwater set in water (`isUnderWater`, approximated
        // by the body in water).
        V::Nautilus { .. } => Some(match (baby, in_water) {
            (true, true) => "minecraft:entity.baby_nautilus.ambient",
            (true, false) => "minecraft:entity.baby_nautilus.ambient_land",
            (false, true) => "minecraft:entity.nautilus.ambient",
            (false, false) => "minecraft:entity.nautilus.ambient_land",
        }),
        V::ZombieNautilus { .. } => Some(if in_water {
            "minecraft:entity.zombie_nautilus.ambient"
        } else {
            "minecraft:entity.zombie_nautilus.ambient_land"
        }),
        // `Armadillo.getAmbientSound` (`Armadillo`): silent while scared (`ArmadilloAi`'s rolled state).
        V::Armadillo { state, .. } => {
            if crate::mobs::armadillo::is_scared(*state) { None } else { Some("minecraft:entity.armadillo.ambient") }
        }
        // `Creaking.getAmbientSound` (`Creaking`): silent while active.
        V::Creaking { is_active, .. } => {
            if *is_active { None } else { Some("minecraft:entity.creaking.ambient") }
        }
        // `Allay.getAmbientSound` (`Allay`): the with-item set while holding an item in the main hand.
        V::Allay { .. } => Some(if mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].is_empty() {
            "minecraft:entity.allay.ambient_without_item"
        } else {
            "minecraft:entity.allay.ambient_with_item"
        }),
        _ => ambient_sound(&mob.variant),
    }
}

/// `Panda.Gene` ids of the worried and aggressive variants (`Panda`).
const PANDA_GENE_WORRIED: u8 = 2;
const PANDA_GENE_AGGRESSIVE: u8 = 6;

/// `Panda.Gene.getVariantFromGenes` (`Panda`): a recessive main gene (brown, weak) shows only when both genes match,
/// else the variant is normal; a dominant main gene is the variant.
fn panda_variant(main: u8, hidden: u8) -> u8 {
    const RECESSIVE: [bool; 7] = [false, false, false, false, true, true, false];
    let idx = (main as usize).min(6);
    if RECESSIVE[idx] {
        if main == hidden { main } else { 0 }
    } else {
        main
    }
}

/// The ambient sound of `eid` now, after the roll (`Mob.playAmbientSound` → `makeSound(getAmbientSound())`). A fox awake at night
/// draws `random.nextFloat()` on the entity stream and screeches when the draw is under 0.1 and no player is within the 16-block box
/// (`Fox`, `Level.isBrightOutside`: `skyDarken < 4`, `Level`).
pub fn ambient_sound_now(server: &mut beichen_state::ServerState, eid: i32) -> Option<&'static str> {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let bright = crate::spawning::sky_darken_of(&server.level(level).world) < 4;
    let (is_awake_fox, resting_bat, feet, half, height) = match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(m)) => {
            let (w, h) = m.dims();
            (
                matches!(m.variant, MobVariant::Fox { sleeping: false, .. }),
                matches!(m.variant, MobVariant::Bat { resting: true }),
                server.entity_of(eid).map(|e| e.feet_pos()).unwrap_or(mc_data::math::Vec3::ZERO),
                w as f64 / 2.0,
                h as f64,
            )
        }
        _ => return None,
    };
    // `Bat.getAmbientSound` (`Bat`): a resting bat draws `nextInt(4)` on its own random
    // and returns null on three rolls of four; an awake bat never reaches the draw.
    if resting_bat && server.entity_random(eid).is_some_and(|rng| rng.next_int(4) != 0) {
        return None;
    }
    let mut fox_screech = false;
    if is_awake_fox && !bright {
        let roll = server.entity_random(eid).map(|r| r.next_f32()).unwrap_or(1.0);
        if roll < 0.1 {
            // `Fox.getAmbientSound` (`Fox`)
            // checks for any non-spectator player in this level's box.
            let (lo, hi) = (
                (feet.x - half - 16.0, feet.y - 16.0, feet.z - half - 16.0),
                (feet.x + half + 16.0, feet.y + height + 16.0, feet.z + half + 16.0),
            );
            let nearby = server.players().players.values().any(|p| {
                p.level == level && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                    && p.pos.x >= lo.0
                    && p.pos.x <= hi.0
                    && p.pos.y >= lo.1
                    && p.pos.y <= hi.1
                    && p.pos.z >= lo.2
                    && p.pos.z <= hi.2
            });
            fox_screech = !nearby;
        }
    }
    // `Cat.getAmbientSound` (`Cat`) and `Wolf.getAmbientSound` (`Wolf`)
    // draw on the entity's own random only after their state gates. The sound-set helpers carry
    // the variant/baby names; these arms carry vanilla's draw counts and order.
    let state_sound = {
        let entity = server.entity_of_mut(eid)?;
        let beichen_player::entity::store::EntData::Mob(mob) = &mut entity.data else { return None };
        match &mob.variant {
            MobVariant::Cat { tame, .. } => {
                if !*tame {
                    Some(crate::mobs::sounds::cat_ambient(mob, false, false, false))
                } else if mob.in_love > 0 {
                    Some(crate::mobs::sounds::cat_ambient(mob, true, true, false))
                } else {
                    let purreow = entity.random.next_int(4) == 0;
                    Some(crate::mobs::sounds::cat_ambient(mob, true, false, purreow))
                }
            }
            MobVariant::Wolf { anger_end_time, .. } => {
                let angry = *anger_end_time > 0 && *anger_end_time > game_time;
                if angry {
                    Some(crate::mobs::sounds::wolf_ambient(mob, true, false))
                } else {
                    let special = entity.random.next_int(3) == 0;
                    Some(crate::mobs::sounds::wolf_ambient(mob, false, special))
                }
            }
            _ => None,
        }
    };
    if let Some(sound) = state_sound {
        return Some(sound);
    }
    let entity = server.entity_of(eid)?;
    let beichen_player::entity::store::EntData::Mob(mob) = &entity.data else { return None };
    ambient_sound_for(server, eid, mob, game_time, fox_screech)
}

/// `Mob.playAmbientSound()` (`Mob`) and every 26.3 override. Both callers of vanilla's
/// method go through it: `Mob.baseTick`'s roll (`Mob`, [`tick_ambient`]) and
/// `EntityType.spawn` (`EntityType`, the spawn egg).
///
/// The overrides:
/// - `Axolotl.playAmbientSound` (`Axolotl`): nothing while `isPlayingDead()`.
/// - `Breeze.playAmbientSound` (`Breeze`): `level().playLocalSound(this, …)`, and the
///   server's `Level.playLocalSound(Entity, …)` is an empty body (`Level`) — no sound
///   and no `getVoicePitch` draw.
/// - `Fox.playAmbientSound` (`Fox`): the first `getAmbientSound()` evaluation's
///   screech plays at its literal `2.0F` volume. Otherwise `super.playAmbientSound()` evaluates
///   `getAmbientSound()` again — a second night roll, and a possible screech through `makeSound`
///   at the default volume.
/// - `Shulker.playAmbientSound` (`Shulker`): nothing while closed (`isClosed()` is
///   `getRawPeekAmount() == 0`).
/// - `AbstractPiglin.playAmbientSound` (`AbstractPiglin`): only while `PiglinAi.isIdle`
///   (`PiglinAi`, the brain's active activity is `IDLE`).
///
/// Every other type is `makeSound(getAmbientSound())`; the `getAmbientSound` gates that can return
/// null or draw (a resting bat, the fox screech roll) live in [`ambient_sound_now`].
pub fn play_ambient_sound(server: &mut beichen_state::ServerState, eid: i32) {
    let skip = match server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(m)) => match &m.variant {
            // `Breeze` — the override's only statement is the server-side no-op.
            MobVariant::Breeze { .. } => true,
            // `Shulker` with `isClosed()`.
            MobVariant::Shulker { peek, .. } => *peek == 0,
            // `Axolotl`.
            MobVariant::Axolotl { playing_dead, .. } => *playing_dead,
            // `AbstractPiglin` + `PiglinAi.isIdle` (`PiglinAi`).
            MobVariant::Piglin { .. } | MobVariant::PiglinBrute { .. } => {
                !m.ai.brain.as_ref().is_some_and(|b| b.is_active(mc_ai::brain::Activity::Idle))
            }
            _ => false,
        },
        _ => true,
    };
    if skip {
        return;
    }
    let Some(first) = ambient_sound_now(server, eid) else { return };
    let is_fox = server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if matches!(m.variant, MobVariant::Fox { .. }))
    });
    if is_fox {
        if first == "minecraft:entity.fox.screech" {
            crate::mobs::make_sound_at(server, eid, first, 2.0);
        } else if let Some(second) = ambient_sound_now(server, eid) {
            // `super.playAmbientSound()` → `makeSound(getAmbientSound())`: the second evaluation's
            // screech is not the override's literal-2.0 branch.
            crate::mobs::make_sound(server, eid, second);
        }
        return;
    }
    crate::mobs::make_sound(server, eid, first);
}

/// `Mob.baseTick`'s roll (`Mob`), run once per mob per tick:
/// `random.nextInt(1000) < ambientSoundTime++` → reset the counter to
/// `-interval` and play the type's ambient sound.
///
/// The counter starts at 0 (`Mob.ambientSoundTime`, `Mob`), so a
/// fresh mob needs `ambientSoundTime` ticks' worth of successes — the roll
/// fires once every ~1000 ticks on average once the counter is positive.
pub fn tick_ambient(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((alive, interval)) = server.entity_of(eid).and_then(|e| {
        match &e.data {
            beichen_player::entity::store::EntData::Mob(mob) => {
                let alive = !mob.living.dead && mob.living.health > 0.0;
                Some((alive, ambient_sound_interval(&mob.variant, !e.passengers.is_empty())))
            }
            _ => None,
        }
    }) else {
        return;
    };
    if !alive {
        return;
    }
    // `this.random.nextInt(1000)` on the entity's own stream.
    let roll = match server.entity_random(eid) {
        Some(rng) => rng.next_int(1000),
        None => return,
    };
    let counter = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data else { return };
        let current = mob.ambient_sound_time;
        mob.ambient_sound_time += 1;
        current
    };
    if roll >= counter {
        return;
    }
    // `resetAmbientSoundTime()` → `-getAmbientSoundInterval()`.
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            mob.ambient_sound_time = -interval;
        }
    }
    // `Mob.baseTick` calls `playAmbientSound()` (`Mob`), overrides included.
    play_ambient_sound(server, eid);
}

/// `Mob.playHurtSound`'s reset (`Mob`): a hurt sound resets the
/// ambient counter, so the next ambient comes after a full interval.
pub fn reset_ambient_sound_time(server: &mut beichen_state::ServerState, eid: i32) {
    let interval = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => {
                Some(ambient_sound_interval(&m.variant, !e.passengers.is_empty()))
            }
            _ => None,
        })
        .unwrap_or(80);
    if let Some(e) = server.entity_of_mut(eid) {
        if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
            mob.ambient_sound_time = -interval;
        }
    }
}

