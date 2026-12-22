//! Player health / damage / death / respawn core.
//!
//! Vanilla anchors (26.1.2 reference):
//! - `LivingEntity.hurtServer` → `mc_rules::damage::hurt`
//!   (`LivingEntity`, `actuallyHurt` ~1533).
//! - `Player.die` + `PlayerList.respawn` (`Player`, `PlayerList`).
//! - `FoodData.tick` (`food/FoodData`).
//! - `LivingEntity.aiStep` drowning + fire (`LivingEntity`).
//! - Effect ticking (`LivingEntity.tickEffects` → `MobEffectInstance.tick`).

use mc_data::math::{Aabb, Vec3};
use mc_rules::damage as mc_damage;
use mc_rules::enchant::Rand;
use mc_rules::food;

use beichen_state::ServerState;

/// `ServerLevel.getDifficulty` → rules `Difficulty` (`Player.hurtServer`
/// scaling + `FoodData.tick` starvation floors). Reads the config string
/// (`peaceful|easy|normal|hard`, default easy).
pub(super) fn difficulty(server: &ServerState) -> food::Difficulty {
    match server.core().config.difficulty.as_str() {
        "peaceful" => food::Difficulty::Peaceful,
        "normal" => food::Difficulty::Normal,
        "hard" => food::Difficulty::Hard,
        _ => food::Difficulty::Easy,
    }
}

/// [`mc_random::GameRng`] → rules `Rand` adapter (`RandomSource.nextFloat`
/// = uniform [0,1); gaussian via the trait default Box–Muller).
pub struct McRand(pub mc_random::GameRng);
impl Rand for McRand {
    fn next_float(&mut self) -> f32 {
        self.0.next_f32()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.0.next_int(bound)
    }
}

/// Config string → damage-pipeline `Difficulty` (`scalesWithDifficulty`).
pub fn difficulty_damage(server: &ServerState) -> mc_damage::Difficulty {
    match server.core().config.difficulty.as_str() {
        "peaceful" => mc_damage::Difficulty::Peaceful,
        "normal" => mc_damage::Difficulty::Normal,
        "hard" => mc_damage::Difficulty::Hard,
        _ => mc_damage::Difficulty::Easy,
    }
}

/// Registry id for a mob effect name.
pub fn effect_id(name: &str) -> u16 {
    mc_data::synced::entry_id("minecraft:mob_effect", name)
        .or_else(|| {
            mc_data::registry::protocol_id("minecraft:mob_effect", name).map(|i| i as u16)
        })
        .unwrap_or(0)
}

/// Player hitbox at feet pos (`Entity.makeBoundingBox` for 0.6×1.8).
pub fn player_hitbox(pos: Vec3) -> Aabb {
    Aabb::new(pos.x - 0.3, pos.y, pos.z - 0.3, pos.x + 0.3, pos.y + 1.8, pos.z + 0.3)
}

/// `Entity.isInWall` (`Entity`): a `width * 0.8`-wide square, `1.0E-6`-tall box
/// at the eye position (`width` is the entity's full box width) intersects the collision shape of
/// a suffocating block. Mobs and players both read it.
pub fn is_in_wall(world: &beichen_world::World, eye: Vec3, width: f64) -> bool {
    let half = width * 0.4;
    let (min_x, max_x) = (eye.x - half, eye.x + half);
    let (min_z, max_z) = (eye.z - half, eye.z + half);
    let (min_y, max_y) = (eye.y - 0.5e-6, eye.y + 0.5e-6);
    let box_ = mc_data::math::Aabb::new(min_x, min_y, min_z, max_x, max_y, max_z);
    // `BlockPos.betweenClosedStream(eyeBb)` = floor(min)..=floor(max).
    for bx in (min_x.floor() as i32)..=(max_x.floor() as i32) {
        for by in (min_y.floor() as i32)..=(max_y.floor() as i32) {
            for bz in (min_z.floor() as i32)..=(max_z.floor() as i32) {
                let state = world.block_state(mc_data::math::BlockPos::new(bx, by, bz));
                if state.is_air() || !state.physics().is_suffocating {
                    continue;
                }
                for s in state.collision_shape() {
                    let shifted = mc_data::math::Aabb::new(
                        s.min_x + bx as f64,
                        s.min_y + by as f64,
                        s.min_z + bz as f64,
                        s.max_x + bx as f64,
                        s.max_y + by as f64,
                        s.max_z + bz as f64,
                    );
                    if box_.intersects(&shifted) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// `LivingEntity.isInWall` (`LivingEntity`) for a player: `Entity.isInWall` at the
/// player's eye (`pose_eye_height`) and pose box width, with its `noPhysics` gate
/// (`Entity`; a spectator is `noPhysics`, `Player`) and the `!isSleeping()`
/// gate of `LivingEntity`. `baseTick` runs its branch only while `isAlive()`.
pub fn player_in_wall(server: &ServerState, pid: i32) -> bool {
    let Some(p) = server.players().players.get(&pid) else { return false };
    if p.dead || p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.sleeping_pos.is_some() {
        return false;
    }
    let eye = p.eye_pos();
    let b = p.bounding_box();
    is_in_wall(&server.level(p.level).world, eye, b.max_x - b.min_x)
}


mod damage;
mod death;
mod item_use;
mod respawn;
mod status_hooks;
mod vitals;

pub use damage::*;
pub use death::*;
pub use item_use::*;
pub use respawn::*;
pub use status_hooks::*;
pub use vitals::*;

#[cfg(test)]
mod tests {
    use super::*;
    use mc_rules::attributes;

    /// `OozingMobEffect.numberOfSlimesToSpawn` (`OozingMobEffect`): cramming off (`< 1`) spawns the
    /// request; otherwise `Mth.clamp(0, max - nearby, requested)`, so nearby slimes eat into the cap.
    #[test]
    fn oozing_slime_count_respects_the_cramming_cap() {
        assert_eq!(oozing_slimes_to_spawn(0, 9, 2), 2, "cramming off ignores the nearby slimes");
        assert_eq!(oozing_slimes_to_spawn(24, 0, 2), 2);
        assert_eq!(oozing_slimes_to_spawn(24, 23, 2), 1, "one free slot of 24");
        assert_eq!(oozing_slimes_to_spawn(24, 24, 2), 0, "a full cap spawns nothing");
        assert_eq!(oozing_slimes_to_spawn(3, 9, 2), 0, "more nearby than the cap clamps to zero");
    }

    /// Modifier ids arrive bare (`sprinting`) or namespaced
    /// (`minecraft:effect.weakness`); both must reach the wire as one valid
    /// identifier, and an invalid one must never be sent.
    #[test]
    fn attribute_snapshot_modifier_ids_are_valid_identifiers() {
        let def = attributes::by_name("attack_damage").unwrap();
        let mut inst = attributes::AttributeInstance::new(def);
        for id in ["minecraft:effect.weakness", "sprinting", "Bad Id"] {
            inst.add_or_update_transient_modifier(attributes::AttributeModifier {
                id: id.to_string(),
                amount: -4.0,
                operation: attributes::ModifierOp::AddValue,
            });
        }
        let snap = attribute_snapshot(&inst);
        let ids: Vec<String> = snap.modifiers.iter().map(|m| m.id.to_string()).collect();
        assert!(ids.contains(&"minecraft:effect.weakness".to_string()), "{ids:?}");
        assert!(ids.contains(&"minecraft:sprinting".to_string()), "{ids:?}");
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert_eq!(
            snap.attribute,
            mc_data::registry::protocol_id("minecraft:attribute", "minecraft:attack_damage").unwrap()
        );
    }

    /// `Player.giveExperienceLevels` (`Player`): a multiple of 5 plays `levelup` at `level/30 * 0.75`,
    /// capped at `0.75` above level 30; other levels play nothing.
    #[test]
    fn level_up_sound_plays_on_multiples_of_five_at_vanilla_volume() {
        let vol = level_up_sound_volume(5, 0, 500).expect("level 5 plays");
        assert!((vol - 5.0 / 30.0 * 0.75).abs() < 1e-6, "{vol}");
        assert_eq!(level_up_sound_volume(6, 0, 500), None, "level 6 is not a multiple of 5");
        let loud = level_up_sound_volume(35, 0, 500).expect("level 35 plays");
        assert!((loud - 0.75).abs() < 1e-6, "{loud}");
    }

    /// `lastLevelUpTime < tickCount - 100`: a second sound within 100 ticks is suppressed, and the first one needs
    /// `tickCount > 100` because `lastLevelUpTime` starts at 0.
    #[test]
    fn level_up_sound_is_throttled_to_once_per_hundred_ticks() {
        assert_eq!(level_up_sound_volume(5, 0, 100), None, "lastLevelUpTime starts at 0 (Player)");
        assert!(level_up_sound_volume(5, 0, 101).is_some());
        assert_eq!(level_up_sound_volume(10, 120, 200), None, "last sound 80 ticks ago");
        assert!(level_up_sound_volume(10, 120, 221).is_some(), "last sound 101 ticks ago");
    }
}

/// Purpur `limit-armor` (armor absorption cap): vanilla caps the armor
/// formula at 20 points; Purpur with `limit_armor = false` lifts the cap.
pub fn armor_absorb_max(server: &ServerState) -> f32 {
    if server.core().knobs.base == beichen_paper::KnobBase::Purpur && !server.core().knobs.purpur.limit_armor {
        f32::MAX
    } else {
        20.0
    }
}

#[cfg(test)]
mod clamp_health_tests {
    use super::clamp_health;

    /// `LivingEntity.setHealth` (`LivingEntity`) clamps with
    /// `Mth.clamp(health, 0.0F, getMaxHealth())`, and `Mth.clamp(float,float,float)` is
    /// `value < min ? min : Math.min(value, max)` (`Mth`); it returns `max` when
    /// `min > max`. `f32::clamp(0.0, max)` PANICS there, and `max_health` comes from an
    /// attribute map that Purpur's `clamp-attributes: false` (`RangedAttribute`)
    /// leaves unsanitized, so a negative modifier or a NaN base reached the tick thread.
    /// Fail-before: every case with `max < 0.0` or `max = NaN` panicked in `set_health`.
    #[test]
    fn health_clamp_cannot_panic_on_a_broken_max() {
        for max in [-1.0_f32, -1024.0, f32::NAN] {
            let v = clamp_health(20.0, max);
            assert!(!v.is_nan(), "a NaN maximum must not put NaN into health (max {max})");
        }
        assert_eq!(clamp_health(20.0, -1.0), -1.0, "Mth.clamp returns max when min > max");
        assert_eq!(clamp_health(20.0, f32::NAN), 20.0, "Rust's min ignores a NaN bound");
        assert_eq!(clamp_health(20.0, 16.0), 16.0, "a normal cap still clamps");
        assert_eq!(clamp_health(-3.0, 16.0), 0.0, "the floor is 0");
        assert_eq!(clamp_health(7.5, 16.0), 7.5);
        assert_eq!(clamp_health(f32::NAN, 16.0), 16.0, "a NaN value lands on the cap, never NaN");
    }
}

#[cfg(test)]
mod component_patch_removal_tests {
    use super::{effective_death_protection, has_blocks_attacks, stack_attribute_modifiers};
    use mc_data::item::Item;
    use mc_protocol::item::{DataComponentPatch, ItemStack};

    fn stack_with_removed(item_name: &str, removed_id: i32) -> ItemStack {
        let mut patch = DataComponentPatch::EMPTY;
        patch.removed_mut().push(removed_id);
        ItemStack {
            item: Item::from_name(item_name).expect(item_name),
            count: 1,
            patch,
        }
    }

    #[test]
    fn removed_death_protection_suppresses_totem_default() {
        let removed = stack_with_removed(
            "minecraft:totem_of_undying",
            mc_data::components::DEATH_PROTECTION,
        );
        assert!(effective_death_protection(&removed).is_none());
    }

    #[test]
    fn removed_attribute_modifiers_suppresses_weapon_default() {
        let removed = stack_with_removed(
            "minecraft:diamond_sword",
            mc_data::components::ATTRIBUTE_MODIFIERS,
        );
        assert!(stack_attribute_modifiers(&removed).is_empty());
    }

    #[test]
    fn removed_blocks_attacks_suppresses_shield_default() {
        let removed = stack_with_removed(
            "minecraft:shield",
            mc_data::components::BLOCKS_ATTACKS,
        );
        assert!(!has_blocks_attacks(&removed));
    }

    #[test]
    fn removed_weapon_and_blocks_attacks_omitted_from_weapon_components() {
        let reg = mc_rules::enchant::active_registry();
        let axe = stack_with_removed("minecraft:iron_axe", mc_data::components::WEAPON);
        let comps = crate::combat::weapon_components(reg, &axe);
        assert!(!comps.contains_key("minecraft:weapon"));

        let shield = stack_with_removed("minecraft:shield", mc_data::components::BLOCKS_ATTACKS);
        let comps = crate::combat::weapon_components(reg, &shield);
        assert!(!comps.contains_key("minecraft:blocks_attacks"));
    }

    #[test]
    fn removed_piercing_and_kinetic_weapon_suppress_spear_defaults() {
        let no_pierce = stack_with_removed(
            "minecraft:iron_spear",
            mc_data::components::PIERCING_WEAPON,
        );
        assert!(!crate::spear::is_piercing_weapon(&no_pierce));

        let no_kinetic = stack_with_removed(
            "minecraft:iron_spear",
            mc_data::components::KINETIC_WEAPON,
        );
        assert!(!crate::spear::is_kinetic_weapon(&no_kinetic));
    }

    #[test]
    fn scaled_player_jumping_under_two_block_ceiling_does_not_suffocate() {
        use mc_data::math::{BlockPos, Vec3};
        let dir = std::env::temp_dir().join(format!("beichen-inwall-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut world = beichen_world::World::open_at(
            dir.clone(),
            false,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            false,
        )
        .expect("open temp world");
        let stone = mc_data::block::Block::from_name("minecraft:stone")
            .expect("minecraft:stone")
            .default_state();
        let mut chunk = mc_world::chunk::Chunk::new(
            mc_data::math::ChunkPos::new(0, 0),
            mc_world::chunk::HeightRange::OVERWORLD,
        );
        chunk
            .set_block(BlockPos::new(0, 66, 0), stone)
            .expect("ceiling block");
        world.insert_offline_chunk(chunk);

        // Jumping in a 2-block-tall corridor (ceiling at y = 66.0):
        // feet stop at y = 66.0 - 1.8 * scale.
        for scale in [0.9_f64, 0.75, 0.5, beichen_player::MIN_SCALE] {
            let feet_y = 66.0 - beichen_player::movement::PLAYER_HEIGHT * scale;
            let scaled_eye = Vec3::new(
                0.5,
                feet_y
                    + beichen_player::pose_eye_height_scaled(beichen_player::pose::STANDING, scale),
                0.5,
            );
            let width = beichen_player::movement::PLAYER_WIDTH * scale;
            assert!(
                !super::is_in_wall(&world, scaled_eye, width),
                "scale={scale} should not suffocate when hitting a 2-block ceiling (eye_y={})",
                scaled_eye.y
            );
        }

        // Unscaled eye height at scale=0.9 lands right at y=66.0 and reproduces the bug.
        let feet_y_09 = 66.0 - beichen_player::movement::PLAYER_HEIGHT * 0.9;
        let unscaled_eye = Vec3::new(
            0.5,
            feet_y_09 + beichen_player::pose_eye_height(beichen_player::pose::STANDING),
            0.5,
        );
        assert!(super::is_in_wall(
            &world,
            unscaled_eye,
            beichen_player::movement::PLAYER_WIDTH
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
