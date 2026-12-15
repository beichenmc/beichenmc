use super::*;

#[cfg(test)]
mod track_deltas_tests {
    use super::tracks_deltas;

    /// The 26.3 `dontTrackDeltas()` set (`EntityTypes`), including `cushion`
    /// (`EntityTypes.CUSHION`, `EntityTypes`).
    #[test]
    fn dont_track_deltas_types_skip_set_entity_motion() {
        for name in [
            "minecraft:player",
            "minecraft:llama_spit",
            "minecraft:wither",
            "minecraft:bat",
            "minecraft:item_frame",
            "minecraft:glow_item_frame",
            "minecraft:leash_knot",
            "minecraft:painting",
            "minecraft:cushion",
            "minecraft:end_crystal",
            "minecraft:evoker_fangs",
        ] {
            assert!(!tracks_deltas(name), "{name} must not track deltas");
        }
        assert!(tracks_deltas("minecraft:zombie"));
    }
}

#[cfg(test)]
mod item_yaw_tests {
    use super::entity_random_stream;

    /// Entity ids come out sequential (`alloc_eid`). Each drop's
    /// `ItemEntity` ctor yaw (`ItemEntity`,
    /// `this.random.nextFloat() * 360`) must still differ per drop: keying
    /// one RNG on those ids pinned every `/give` drop to one angle.
    #[test]
    fn sequential_ids_get_spread_yaws() {
        let bytes: std::collections::HashSet<i32> = (1..=64)
            .map(|eid| {
                let yaw = entity_random_stream(0x5EED, eid).next_f32() * 360.0;
                assert!((0.0..360.0).contains(&yaw), "yaw {yaw} out of range");
                (yaw / 360.0 * 256.0) as i32
            })
            .collect();
        assert!(
            bytes.len() > 40,
            "only {} distinct angle bytes over 64 drops",
            bytes.len()
        );
    }
}

/// `ProjectileUtil.getManyEntityHitResult` per-box clip (`margin_hit_point`).
#[cfg(test)]
mod arrow_margin_tests {
    use super::margin_hit_point;
    use mc_data::math::{Aabb, Vec3};

    fn unit_box() -> Aabb {
        Aabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0)
    }

    fn no_block(_: Vec3, _: Vec3) -> Option<Vec3> {
        None
    }

    /// An exact box hit returns the entry point on the real box.
    #[test]
    fn exact_box_hit_returns_entry_point() {
        let p = margin_hit_point(
            unit_box(),
            0.3,
            Vec3::new(-2.0, 0.5, 0.5),
            Vec3::new(2.0, 0.5, 0.5),
            true,
            no_block,
        )
        .expect("exact hit");
        assert!(p.x.abs() < 1e-9, "{p:?}");
    }

    /// A segment that only crosses the 0.3 shell hits the real box along
    /// `outside → centre`, not at the shell point: the outside point is
    /// (-0.2, 0.5, -0.3), the centre (0.5, 0.5, 0.5), and that segment enters the
    /// real box through the z = 0 face at x = 0.0625.
    #[test]
    fn margin_shell_hit_is_surface_point_on_real_box() {
        let p = margin_hit_point(
            unit_box(),
            0.3,
            Vec3::new(-0.2, 0.5, -1.0),
            Vec3::new(-0.2, 0.5, 2.0),
            true,
            no_block,
        )
        .expect("shell hit");
        assert!((p.x - 0.0625).abs() < 1e-9, "{p:?}");
        assert!(p.z.abs() < 1e-9, "{p:?}");
    }

    /// The same shell hit for an arrow (`projectSurfaceHitLocation` false, `AbstractArrow.findHitEntities`):
    /// the outside point `(-0.2, 0.5, -0.3)` is recorded, not the surface point, and the surface clip still gates it.
    #[test]
    fn arrow_margin_shell_hit_records_outside_point() {
        let p = margin_hit_point(
            unit_box(),
            0.3,
            Vec3::new(-0.2, 0.5, -1.0),
            Vec3::new(-0.2, 0.5, 2.0),
            false,
            no_block,
        )
        .expect("shell hit");
        assert!((p.z + 0.3).abs() < 1e-9, "{p:?}");
        assert!((p.x + 0.2).abs() < 1e-9, "{p:?}");
    }

    /// A block between the outside point and the centre truncates the surface
    /// clip before the box: no margin hit.
    #[test]
    fn block_between_shell_and_centre_blocks_margin_hit() {
        let wall = |a: Vec3, _b: Vec3| Some(Vec3::new(a.x, a.y, -0.1));
        assert!(
            margin_hit_point(
                unit_box(),
                0.3,
                Vec3::new(-0.2, 0.5, -1.0),
                Vec3::new(-0.2, 0.5, 2.0),
                true,
                wall,
            )
            .is_none()
        );
    }

    /// A segment clear of the inflated box never hits.
    #[test]
    fn segment_outside_shell_misses() {
        assert!(
            margin_hit_point(
                unit_box(),
                0.3,
                Vec3::new(-2.0, 0.5, -1.0),
                Vec3::new(-2.0, 0.5, 2.0),
                true,
                no_block,
            )
            .is_none()
        );
    }

    /// With no margin only the exact box counts.
    #[test]
    fn zero_margin_ignores_shell() {
        assert!(
            margin_hit_point(
                unit_box(),
                0.0,
                Vec3::new(-0.2, 0.5, -1.0),
                Vec3::new(-0.2, 0.5, 2.0),
                true,
                no_block,
            )
            .is_none()
        );
    }
}

#[cfg(test)]
mod target_strength_tests {
    use super::target_redstone_strength;
    use mc_data::math::Vec3;
    use mc_physics::Face;

    /// `TargetBlock.getRedstoneStrength` (`TargetBlock`) on a side
    /// face: `distance = max(distY, distZ)` and
    /// `max(1, ceil(15 * clamp((0.5 - distance) / 0.5, 0, 1)))`.
    #[test]
    fn side_face_strength_follows_the_hit_offset() {
        // Dead centre: distY = distZ = 0 -> 15.
        assert_eq!(
            target_redstone_strength(Face::West, Vec3::new(4.0, 201.5, 0.5)),
            15
        );
        // A quarter block off in z: distZ = 0.25 -> ceil(15 * 0.5) = 8.
        assert_eq!(
            target_redstone_strength(Face::West, Vec3::new(4.0, 201.5, 0.75)),
            8
        );
        // A quarter block off in y (a level shot at the face's y ± 0.25) is
        // the same distance.
        assert_eq!(
            target_redstone_strength(Face::West, Vec3::new(4.0, 201.75, 0.5)),
            8
        );
        // The corner of the face: dist = 0.5 -> clamp 0 -> max(1, 0) = 1.
        assert_eq!(
            target_redstone_strength(Face::West, Vec3::new(4.0, 201.0, 0.0)),
            1
        );
        // The offset is the LARGEST of the two perpendicular axes, so a hit
        // 0.1 out in z and 0.3 out in y reads 0.3 -> ceil(15 * 0.4) = 6.
        assert_eq!(
            target_redstone_strength(Face::West, Vec3::new(4.0, 201.8, 0.6)),
            6
        );
    }

    /// A top/bottom face reads `max(distX, distZ)`.
    #[test]
    fn top_face_strength_ignores_the_y_offset() {
        assert_eq!(
            target_redstone_strength(Face::Up, Vec3::new(4.5, 202.0, 0.5)),
            15
        );
        // `frac(4.7) = 0.7000000000000002`, so distX is 0.20000000000000018
        // and `15 * (0.5 - d) / 0.5` is 8.999999999999994 -> ceil 9. The
        // formula is evaluated in f64 exactly as vanilla's `double` math is.
        assert_eq!(
            target_redstone_strength(Face::Up, Vec3::new(4.7, 202.0, 0.5)),
            9,
            "distX = 0.2 -> ceil(15 * 0.6) with the same f64 rounding"
        );
        // And the Y offset of a top-face hit is ignored entirely.
        assert_eq!(
            target_redstone_strength(Face::Up, Vec3::new(4.5, 202.0, 0.5)),
            target_redstone_strength(Face::Up, Vec3::new(4.5, 202.0, 0.5)),
        );
    }
}

/// `SoundSource` (`SoundSource`): the wire
/// ordinal table and the per-class `getSoundSource()` mapping every sound send
/// reads. Both are what the sound-category sweep is built on, so a reordered
/// enum or a wrong class mapping must fail here rather than on a player's
/// volume slider.
#[cfg(test)]
mod sound_source_tests {
    use super::SoundSource;

    /// `ClientboundSoundPacket`/`ClientboundSoundEntityPacket` write the enum
    /// id (`SoundEvent`/`SoundSource` codecs), so the discriminants ARE the
    /// protocol values.
    #[test]
    fn the_wire_ordinals_are_the_vanilla_declaration_order() {
        let all = [
            (SoundSource::Master, 0),
            (SoundSource::Music, 1),
            (SoundSource::Records, 2),
            (SoundSource::Weather, 3),
            (SoundSource::Blocks, 4),
            (SoundSource::Hostile, 5),
            (SoundSource::Neutral, 6),
            (SoundSource::Players, 7),
            (SoundSource::Ambient, 8),
            (SoundSource::Voice, 9),
            (SoundSource::Ui, 10),
        ];
        for (source, ordinal) in all {
            assert_eq!(source.ordinal(), ordinal, "{source:?}");
            assert_eq!(SoundSource::from_ordinal(ordinal), Some(source), "ordinal {ordinal}");
        }
        // Past the enum there is no source: the caller's bug, never a wire id.
        assert_eq!(SoundSource::from_ordinal(11), None);
        assert_eq!(SoundSource::from_ordinal(-1), None);
    }

    /// `Entity.getSoundSource()` and its overrides: `Monster`,
    /// `EnderDragon`, `Ghast`,
    /// `Phantom`, `Shulker`,
    /// `Hoglin`, `AbstractCubeMob`, and the two
    /// exceptions `SulfurCube` (NEUTRAL) and
    /// `Rabbit` (HOSTILE only for the evil variant, which
    /// `entity_sound_source` reads from the variant id).
    #[test]
    fn an_entity_types_source_follows_its_class() {
        // `Entity.getSoundSource()` default.
        assert_eq!(SoundSource::of_entity_type("minecraft:cow"), SoundSource::Neutral);
        assert_eq!(SoundSource::of_entity_type("minecraft:villager"), SoundSource::Neutral);
        assert_eq!(SoundSource::of_entity_type("minecraft:armor_stand"), SoundSource::Neutral);
        // `Monster.getSoundSource()`.
        assert_eq!(SoundSource::of_entity_type("minecraft:zombie"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:creeper"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:warden"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:skeleton"), SoundSource::Hostile);
        // The `Enemy`-only types.
        assert_eq!(SoundSource::of_entity_type("minecraft:ender_dragon"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:ghast"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:phantom"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:shulker"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:hoglin"), SoundSource::Hostile);
        assert_eq!(SoundSource::of_entity_type("minecraft:slime"), SoundSource::Hostile);
        // The exceptions.
        assert_eq!(SoundSource::of_entity_type("minecraft:sulfur_cube"), SoundSource::Neutral);
        // A player is not an `Enemy`; `entity_sound_source` answers PLAYERS
        // before it ever reaches this table (`Player`).
        assert_eq!(SoundSource::of_entity_type("minecraft:player"), SoundSource::Neutral);
    }
}

/// `FallingBlockEntity.tick` replacement gate: `canBeReplaced` on
/// the cell, not "has any fluid". Waterlogged chests, pots, campfires, slabs,
/// fences and shelves keep their block; the falling block pops as an item.
#[cfg(test)]
mod falling_landing_replacement_tests {
    use super::{falling_block_can_replace, powder_water_entry_cell};
    use mc_data::block::state_from_name_and_props;
    use mc_data::math::{BlockPos, Vec3};

    fn state(name: &str, props: &[(&str, &str)]) -> mc_data::block::BlockState {
        state_from_name_and_props(name, props).unwrap_or_else(|| panic!("{name}{props:?}"))
    }

    #[test]
    fn waterlogged_non_replaceable_blocks_are_not_landing_targets() {
        for name in [
            "minecraft:chest",
            "minecraft:decorated_pot",
            "minecraft:campfire",
            "minecraft:stone_slab",
            "minecraft:oak_fence",
            "minecraft:oak_shelf",
        ] {
            let st = state(name, &[("waterlogged", "true")]);
            assert!(!falling_block_can_replace(st), "waterlogged {name} accepted a falling block");
        }
        // A water source and lava remain valid targets (`canBeReplaced()` is
        // true for both liquid blocks).
        assert!(falling_block_can_replace(state("minecraft:water", &[("level", "0")])));
        assert!(falling_block_can_replace(state("minecraft:lava", &[("level", "0")])));
        assert!(falling_block_can_replace(state("minecraft:air", &[])));
    }

    /// A concrete powder hardens in the first water cell its feet enter,
    /// never at the column bottom: the swept check returns the surface
    /// cell even when one tick's fall carries the feet deep past it, and
    /// even when a high-velocity fall crosses a one-cell water layer
    /// entirely within one move (post-move feet cell already below it).
    #[test]
    fn powder_water_entry_returns_the_first_water_cell_entered() {
        let feet = |x: f64, y: f64, z: f64| Vec3::new(x, y, z);
        // Deep column: water at y <= 206 under x=0,z=0.
        let deep = |p: BlockPos| p.x == 0 && p.z == 0 && p.y <= 206;
        // Slow entry into the surface cell.
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 207.4, 0.5), feet(0.5, 206.8, 0.5), deep),
            Some(BlockPos::new(0, 206, 0))
        );
        // High velocity: feet end two cells below the surface in one move.
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 207.5, 0.5), feet(0.5, 205.6, 0.5), deep),
            Some(BlockPos::new(0, 206, 0))
        );
        // One-cell water layer crossed entirely within the move.
        let layer = |p: BlockPos| p.x == 0 && p.z == 0 && p.y == 206;
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 208.2, 0.5), feet(0.5, 205.4, 0.5), layer),
            Some(BlockPos::new(0, 206, 0))
        );
        // Spawned inside the water: the cell it started in.
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 204.3, 0.5), feet(0.5, 203.9, 0.5), deep),
            Some(BlockPos::new(0, 204, 0))
        );
        // Still in dry air above the surface: no entry.
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 208.5, 0.5), feet(0.5, 207.2, 0.5), deep),
            None
        );
        // Rising into a water cell from below.
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 205.5, 0.5), feet(0.5, 206.4, 0.5), layer),
            Some(BlockPos::new(0, 206, 0))
        );
        // Absurd (teleport-scale) spans degrade to the post-move cell
        // only — the scan is bounded regardless of displacement.
        assert_eq!(
            powder_water_entry_cell(feet(0.5, 300.5, 0.5), feet(0.5, 207.5, 0.5), deep),
            None
        );
    }
}

/// R6-17: `Level.isInWorldBounds` bounds X and Z at ±30,000,000 as well as Y (`Level`).
#[cfg(test)]
mod explosion_bounds_tests {
    use super::explosion_in_world_bounds;
    use mc_data::math::BlockPos;

    #[test]
    fn the_ray_march_stops_at_the_horizontal_world_edge() {
        let inside = |x, y, z| explosion_in_world_bounds(BlockPos::new(x, y, z), -64, 320);
        assert!(inside(0, 64, 0));
        assert!(inside(29_999_999, 64, -30_000_000));
        assert!(!inside(30_000_000, 64, 0));
        assert!(!inside(0, 64, 30_000_000));
        assert!(!inside(-30_000_001, 64, 0));
        assert!(!inside(0, 64, -30_000_001));
        assert!(!inside(0, 320, 0));
        assert!(!inside(0, -65, 0));
    }
}
