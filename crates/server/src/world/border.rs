//! World border push + per-tick damage — the `ServerLevel`/`ServerPlayer`
//! half of `WorldBorder` (`applyEffects` → `LivingEntity.hurtServer`
//! when `dist < 0` beyond `damageSafeZone`, scaling
//! `floor(dist * damagePerBlock)`; `initialize` sends
//! `ClientboundInitializeBorderPacket` once). The model itself is
//! [`beichen_world::border::WorldBorderState`], re-exported so
//! `crate::world::border::*` paths keep working.

use crate::server::Server;

pub use beichen_world::border::WorldBorderState;
use beichen_world::border::BorderSettings;

/// `minecraft/world_border.dat` inside the LEVEL's own `data/` — vanilla stores
/// the border as `SavedData` with the id `world_border` (`WorldBorder.TYPE`,
/// `WorldBorder`), and the level's `SavedDataStorage` is rooted at
/// `getDimensionPath(dimension).resolve("data")` (`ServerChunkCache`).
/// So the file is
/// `<world>/dimensions/minecraft/<dimension>/data/minecraft/world_border.dat`,
/// never the world root's `data/` (that one is the server-wide store,
/// `MinecraftServer`). `SavedDataStorage.getDataFile` appends
/// `<namespace>/<path>.dat`.
const BORDER_FILE: &str = "minecraft/world_border.dat";

/// `WorldBorder.Settings` in NBT (`WorldBorder`): the nine fields
/// of the `SavedData` codec, with the lerp fields of the live extent.
pub fn border_to_nbt(b: &WorldBorderState) -> mc_nbt::Compound {
    let mut nbt = mc_nbt::Compound::new();
    nbt.put_double("center_x", b.center_x);
    nbt.put_double("center_z", b.center_z);
    nbt.put_double("damage_per_block", b.damage_per_block);
    nbt.put_double("safe_zone", b.safe_zone);
    nbt.put_int("warning_blocks", b.warn_blocks);
    nbt.put_int("warning_time", b.warn_ticks);
    nbt.put_double("size", b.size);
    nbt.put_long("lerp_time", b.lerp_ticks_left as i64);
    nbt.put_double("lerp_target", b.lerp_target);
    nbt
}

/// Read a [`border_to_nbt`] compound, keeping the defaults for absent keys
/// (`WorldBorder.Settings.DEFAULT`, `WorldBorder`).
pub fn border_from_nbt(nbt: &mc_nbt::Compound) -> WorldBorderState {
    let d = BorderSettings::default();
    let settings = BorderSettings {
        center_x: nbt.get_double("center_x").unwrap_or(d.center_x),
        center_z: nbt.get_double("center_z").unwrap_or(d.center_z),
        damage_per_block: nbt.get_double("damage_per_block").unwrap_or(d.damage_per_block),
        safe_zone: nbt.get_double("safe_zone").unwrap_or(d.safe_zone),
        warning_blocks: nbt.get_int("warning_blocks").unwrap_or(d.warning_blocks),
        warning_time: nbt.get_int("warning_time").unwrap_or(d.warning_time),
        size: nbt.get_double("size").unwrap_or(d.size),
        lerp_time: nbt.get_long("lerp_time").unwrap_or(d.lerp_time),
        lerp_target: nbt.get_double("lerp_target").unwrap_or(d.lerp_target),
    };
    // `WorldBorder.Settings.CODEC` (`WorldBorder`) takes both center coordinates from
    // `Codec.doubleRange(-2.9999984E7, 2.9999984E7)`, which rejects NaN and anything outside, and a failed decode leaves the
    // default border. The other doubles are plain `Codec.DOUBLE`, so vanilla would load a NaN size (every `isWithinBounds`
    // false: block break and use refused for good); a non-finite number anywhere is treated as the same failed decode.
    let finite = [
        settings.center_x,
        settings.center_z,
        settings.damage_per_block,
        settings.safe_zone,
        settings.size,
        settings.lerp_target,
    ]
    .iter()
    .all(|v| v.is_finite());
    let centered = settings.center_x.abs() <= 29_999_984.0 && settings.center_z.abs() <= 29_999_984.0;
    if !(finite && centered) {
        tracing::warn!("world_border: saved border has a non-finite or out-of-range number; using the default border");
        return WorldBorderState::from_settings(&d);
    }
    WorldBorderState::from_settings(&settings)
}

/// `WorldBorder` `SavedData` load for one level, called once at boot.
pub fn load(server: &mut Server, level: crate::level::LevelId) {
    let path = server.level(level).data_dir.join(BORDER_FILE);
    let Ok(bytes) = std::fs::read(&path) else { return };
    let Ok((_name, root)) = mc_nbt::read_gzip_named(&bytes) else {
        tracing::warn!("world_border: {} unreadable; keeping the default border", path.display());
        return;
    };
    let Some(data) = root.get_compound("data") else { return };
    server.level_mut(level).border = border_from_nbt(data);
    sync_collision(server, level);
}

/// Mirror the level's border into its world (`WorldBorder.getCollisionShape`): `mc_physics::collide` stops an entity at
/// the wall through it, exactly as vanilla's `Entity.collectCollidersIgnoringWorldBorder` does. Every change to the
/// level's border calls this, so the physics sees the same wall as the border itself.
pub fn sync_collision(server: &mut Server, level: crate::level::LevelId) {
    let bounds = server.level(level).border.bounds();
    server.level_mut(level).world.collision_border = Some(bounds);
}

/// `WorldBorder` `SavedData` save for one level (`SavedData.save`).
pub fn save(server: &mut Server, level: crate::level::LevelId) {
    let path = server.level(level).data_dir.join(BORDER_FILE);
    let mut root = mc_nbt::Compound::new();
    root.insert("data", mc_nbt::Tag::Compound(border_to_nbt(&server.level(level).border)));
    root.put_int("DataVersion", mc_world::DATA_VERSION);
    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!("world_border: encode failed: {e}");
            return;
        }
    };
    beichen_world::fswriter::write_atomic(path, bytes, "world_border");
}

/// Per-tick border update per level: lerp the size, then apply wall
/// damage to players *in that level* (`WorldBorder.tick` +
/// `ServerLevel.tick` → `applyEffects` per player).
pub fn tick_world_border(server: &mut Server) {
    // `LivingEntity.baseTick`'s `isInWall()` branch (`LivingEntity`): every living
    // player whose eye box sits inside a suffocating block takes 1 `in_wall` damage per tick, in any
    // level and whatever the border's size. Those players are skipped by the border branch below.
    let mut suffocated: rustc_hash::FxHashSet<i32> = rustc_hash::FxHashSet::default();
    let ids: Vec<i32> = server.players.players.keys().copied().collect();
    for id in ids {
        if crate::gameplay::health::player_in_wall(server, id) {
            suffocated.insert(id);
            let src = crate::gameplay::health::mk_simple_source("minecraft:in_wall");
            crate::gameplay::health::hurt_player(server, id, src, 1.0, None);
        }
    }
    for li in 0..server.worlds.levels.len() {
        let lid = server.worlds.levels[li].id;
        server.worlds.levels[li].border.tick();
        sync_collision(server, lid);
        // Border damage only exists once a real border is set (Meetups sets
        // ~200 during PLAYING). The skip must be EXACT, not a size guess: the
        // old `size > 10000.0` guard skipped the scan for every border wider
        // than 10k blocks, and `LivingEntity.baseTick`'s branch
        // (`LivingEntity`) has no such threshold — a player
        // standing outside a 20000-block wall took no damage at all.
        //
        // The only state in which the branch can never fire is a border that
        // already contains the whole reachable world: the world limit is
        // ±29999984 (`WorldBorder.getMaxX`/`MAX_SIZE`), so `half >= 29999984`
        // around a zero centre puts `isWithinBounds(boundingBox)` true for
        // every position a player can occupy. That is the default border, and
        // it is what the fast path is actually for.
        {
            const WORLD_LIMIT: f64 = 29_999_984.0;
            let b = &server.worlds.levels[li].border;
            if b.center_x == 0.0 && b.center_z == 0.0 && b.size / 2.0 >= WORLD_LIMIT {
                continue;
            }
        }
        // The players of this level outside the border, read first: `hurt_player` needs `&mut Server`. A suffocating
        // player takes no border damage (`LivingEntity`, the `suffocated` pre-pass), and creative or
        // spectator players take none at all (`Player.hurtServer` → `abilities.invulnerable`).
        // `LivingEntity.baseTick` (`LivingEntity`): the box test and `max(1, floor(-dist * damagePerBlock))`
        // once `dist < 0` are the model's `player_outside_damage`.
        let outside: Vec<(i32, f32)> = {
            let border = &server.level(lid).border;
            server
                .players.players
                .iter()
                .filter(|&(&id, p)| {
                    p.level == lid
                        && !suffocated.contains(&id)
                        && p.gamemode != crate::player::GAMEMODE_CREATIVE
                        && p.gamemode != crate::player::GAMEMODE_SPECTATOR
                })
                .filter_map(|(&id, p)| border.player_outside_damage(p.pos.x, p.pos.z).map(|dmg| (id, dmg as f32)))
                .collect()
        };
        for (id, dmg) in outside {
            let src = crate::gameplay::health::mk_simple_source("minecraft:outside_border");
            crate::gameplay::health::hurt_player(server, id, src, dmg, None);
        }

        // Native Bedrock worldborder visual cue: emit lightweight vertical particle
        // curtains + red warning actionbar every 10 ticks (0.5 s) for Bedrock players
        // within `warn_blocks` of the wall. Skipped completely when 0 Bedrock players exist.
        if server.core.tick_count % 10 == 0 {
            let has_bedrock = server
                .players
                .players
                .values()
                .any(|p| p.level == lid && p.conn.is_bedrock());
            if has_bedrock {
                let border = &server.worlds.levels[li].border;
                let warn_dist = (border.warn_blocks.max(5)) as f64;
                let emitters: Vec<(i32, Vec<[f32; 3]>, String)> = server
                    .players
                    .players
                    .iter()
                    .filter(|(_, p)| p.level == lid && p.conn.is_bedrock())
                    .filter_map(|(&id, p)| {
                        let dist = border.distance_to(p.pos.x, p.pos.z);
                        if dist > warn_dist {
                            return None;
                        }
                        let points = build_bedrock_border_curtain(border, p.pos.x, p.pos.y, p.pos.z);
                        let warning = if dist <= 0.0 {
                            format!("§cOutside World Border ({:.1}m)", -dist)
                        } else {
                            format!("§cWorld Border: {:.0}m", dist)
                        };
                        Some((id, points, warning))
                    })
                    .collect();
                for (id, points, warning) in emitters {
                    if let Some(p) = server.players.players.get(&id) {
                        p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::BorderParticles {
                            points,
                            warning_text: Some(warning),
                        });
                    }
                }
            }
        }
    }
}

/// Build a lightweight vertical grid of particle coordinates along the nearest
/// worldborder wall(s) around `(px, py, pz)` for Bedrock clients (which lack
/// Java's native red striped worldborder shader).
pub fn build_bedrock_border_curtain(
    border: &WorldBorderState,
    px: f64,
    py: f64,
    pz: f64,
) -> Vec<[f32; 3]> {
    let b = border.bounds();
    let mut points = Vec::with_capacity(24);
    let warn = (border.warn_blocks.max(5)) as f64;
    let ys = [py as f32, (py + 1.5) as f32, (py + 3.0) as f32];

    // Check East (+X) and West (-X) walls
    for wall_x in [b.min_x, b.max_x] {
        if (px - wall_x).abs() <= warn {
            for dz in (-4..=4).step_by(2) {
                let z = (pz + dz as f64).clamp(b.min_z, b.max_z) as f32;
                for &y in &ys {
                    points.push([wall_x as f32, y, z]);
                }
            }
        }
    }
    // Check South (+Z) and North (-Z) walls
    for wall_z in [b.min_z, b.max_z] {
        if (pz - wall_z).abs() <= warn {
            for dx in (-4..=4).step_by(2) {
                let x = (px + dx as f64).clamp(b.min_x, b.max_x) as f32;
                for &y in &ys {
                    points.push([x, y, wall_z as f32]);
                }
            }
        }
    }
    points
}

/// R6-15 / R6-49: a saved border with a NaN or infinite number must not become the live border.
#[cfg(test)]
mod untrusted_load_tests {
    use super::*;

    fn saved(f: impl FnOnce(&mut mc_nbt::Compound)) -> mc_nbt::Compound {
        let mut nbt = border_to_nbt(&WorldBorderState::default());
        nbt.put_double("size", 1000.0);
        f(&mut nbt);
        nbt
    }

    #[test]
    fn a_saved_border_with_a_non_finite_number_loads_as_the_default() {
        let default = border_from_nbt(&mc_nbt::Compound::new());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for key in ["size", "center_x", "center_z", "safe_zone", "damage_per_block", "lerp_target"] {
                let b = border_from_nbt(&saved(|n| n.put_double(key, bad)));
                assert_eq!(b.size, default.size, "{key}={bad}");
                assert!(b.is_within(mc_data::math::BlockPos::new(0, 64, 0)), "{key}={bad}");
                assert_eq!((b.center_x, b.center_z, b.safe_zone, b.damage_per_block), (0.0, 0.0, 5.0, 0.2), "{key}={bad}");
            }
        }
    }

    /// `WorldBorder.Settings.CODEC` takes the center from `Codec.doubleRange(-2.9999984E7, 2.9999984E7)`
    /// (`WorldBorder`): one out-of-range center fails the whole decode, which leaves the default border.
    #[test]
    fn a_saved_center_outside_the_codec_range_loads_as_the_default() {
        let b = border_from_nbt(&saved(|n| n.put_double("center_x", 3.0e7)));
        assert_eq!(b.size, 59_999_968.0);
        let ok = border_from_nbt(&saved(|n| n.put_double("center_x", 100.0)));
        assert_eq!((ok.size, ok.center_x), (1000.0, 100.0));
    }

    #[test]
    fn bedrock_border_curtain_emits_points_near_wall_and_empty_far_away() {
        let mut b = WorldBorderState::default();
        b.set_center(0.0, 0.0);
        b.set_size(100.0); // walls at ±50
        b.warn_blocks = 10;

        // Far from border (0, 64, 0) -> no particles
        assert!(build_bedrock_border_curtain(&b, 0.0, 64.0, 0.0).is_empty());

        // Near +X wall (46, 64, 0) -> curtain points placed at x = 50.0
        let pts = build_bedrock_border_curtain(&b, 46.0, 64.0, 0.0);
        assert!(!pts.is_empty());
        assert!(pts.iter().all(|p| (p[0] - 50.0).abs() < 1e-3));
    }
}
