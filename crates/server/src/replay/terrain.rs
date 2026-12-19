//! A replay plane identifies a level instance, not its dimension type.
use super::*;
use beichen_state::world_names::world_name_of;

pub(super) fn initialize(server: &Server, bindings: &[ReplayLevelBinding], capture: &mut LiveWorldCapture) {
    for b in bindings {
        capture.terrain.bind(b.dim, server.level(b.level_id), 0);
    }
}

#[derive(serde::Deserialize)]
struct Phase {
    world: String,
    dim: u8,
    x: f64,
    z: f64,
    radius: f64,
    lobby: bool,
    game_id: String,
}

fn bounds(p: &Phase, range: HeightRange) -> Option<ReplayRegion> {
    if !(p.radius > 0.0 && p.radius <= 4096.0
        && p.x.abs() + p.radius <= 30_000_000.0 && p.z.abs() + p.radius <= 30_000_000.0)
        || p.world.is_empty() || p.game_id.is_empty() || p.dim > dimension::END
    {
        return None;
    }
    Some(ReplayRegion {
        min_x: (p.x - p.radius).floor() as i32,
        max_x: (p.x + p.radius).floor() as i32,
        min_z: (p.z - p.radius).floor() as i32,
        max_z: (p.z + p.radius).floor() as i32,
        min_y: range.min_y,
        max_y: range.max_y() - 1,
    })
}

fn free_plane(bindings: &[ReplayLevelBinding]) -> Option<u8> {
    [dimension::LOBBY, dimension::END, dimension::NETHER, dimension::OVERWORLD]
        .into_iter().find(|&slot| bindings.iter().all(|b| b.dim != slot))
}

pub(super) fn phase(server: &mut Server, run_id: &str, label: &str) -> Option<(LevelId, u8)> {
    if label.len() > 4096 { return None; }
    let p: Phase = serde_json::from_str(label).ok()?;
    let levels = &server.0.worlds.levels;
    let mut matching = levels.iter().filter(|l| l.dimension_name == p.world || world_name_of(&l.dimension) == p.world);
    let level = matching.next()?;
    if matching.next().is_some() { return None; }
    let id = level.id;
    let region = bounds(&p, level.world.range)?;
    let replay = &mut server.0.services.replay;
    let run = replay.runs.get(run_id)?;
    let ArenaBuildSource::LiveWorld { capture, .. } = &run.arena_source else { return None };
    if !run.v8 || capture.terrain.phase.is_some() { return None; }
    let tick = run.recorder.rel_tick(server.0.core.tick_count);
    let dim = if let Some(slot) = run.dim_for_level(id) {
        if !p.lobby && slot != p.dim { return None; }
        slot
    } else {
        if !p.lobby { return None; }
        let slot = free_plane(&run.levels)?;
        let sink_id = replay.alloc_sink_id();
        let level = &mut server.0.worlds.levels[id.0 as usize];
        level.world.replay_deltas.begin_slot_with_dim(sink_id, slot, region, 0, 0);
        level.world.replay_deltas.set_slot_tick(sink_id, tick);
        let run = replay.runs.get_mut(run_id)?;
        run.levels.push(ReplayLevelBinding { level_id: id, dim: slot, sink_id, region });
        run.recorder.sample_border_dim(tick, slot, level.border.center_x as f32,
            level.border.center_z as f32, level.border.size as f32);
        slot
    };
    let level = &server.0.worlds.levels[id.0 as usize];
    let run = replay.runs.get_mut(run_id)?;
    let ArenaBuildSource::LiveWorld { capture, .. } = &mut run.arena_source else { return None };
    capture.terrain.bind(dim, level, tick);
    capture.terrain.phase = Some((dim, region));
    // Snapshot resident centre before the transfer. Sweep the rest in bounded batches;
    // unloaded chunks are retried, never generated on the simulation thread.
    capture.capture_radius(&level.world, dim, (p.x.floor() as i32) >> 4, (p.z.floor() as i32) >> 4,
        MEETUP_PRECAPTURE_RADIUS, region.min_x >> 4, region.max_x >> 4,
        region.min_z >> 4, region.max_z >> 4, tick);
    run.recorder.push_marker(tick, "v8.world".into(), serde_json::json!({
        "world": level.dimension_name, "dim": dim, "source_dim": p.dim, "lobby": p.lobby,
        "x": p.x, "z": p.z, "radius": p.radius
    }).to_string());
    Some((id, dim))
}

pub(super) fn sample(server: &mut Server, key: &str, tick: u32) {
    let levels = &server.0.worlds.levels;
    let Some(run) = server.0.services.replay.runs.get_mut(key) else { return };
    let ArenaBuildSource::LiveWorld { capture, .. } = &mut run.arena_source else { return };
    for b in &run.levels {
        let level = &levels[b.level_id.0 as usize];
        if tick % 100 == 0 {
            capture.terrain.environment(b.dim, level, tick, &mut run.recorder);
        }
        if let Some((dim, region)) = capture.terrain.phase && dim == b.dim {
            let x0 = region.min_x >> 4;
            let z0 = region.min_z >> 4;
            let width = (region.max_x >> 4) - x0 + 1;
            let count = width * ((region.max_z >> 4) - z0 + 1);
            for _ in 0..count.min(32) {
                let i = capture.terrain.cursor;
                capture.terrain.cursor = (i + 1) % count;
                capture.capture_single(&level.world, dim, x0 + i % width, z0 + i / width, tick);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_vanilla_roster_does_not_alias_another_surface_world() {
        let mut bindings = Vec::new();
        for dim in 0..=3 {
            if dim == 3 { assert_eq!(free_plane(&bindings), Some(3)); }
            bindings.push(ReplayLevelBinding {
                level_id: LevelId(dim as _), dim, sink_id: u64::from(dim),
                region: ReplayRegion { min_x: -1, max_x: 1, min_z: -1, max_z: 1, min_y: 0, max_y: 15 },
            });
        }
        assert_eq!(free_plane(&bindings), None);
    }
}
