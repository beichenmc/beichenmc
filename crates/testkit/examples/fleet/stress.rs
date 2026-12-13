//! `stress` scenario for the `fleet` benchmark: repeated modest explosions
//! and fluid spread on a small, loaded, forceloaded arena near spawn.
//!
//! Layout (deterministic, derived from the world spawn on every call so the
//! module carries no state): a 17x17 arena centred 32 blocks east and south
//! of spawn, clear of the ±6-block waypoint wander around spawn, on a
//! bedrock slab at `spawn.y - 1` with a stone floor. The north half is a
//! sacrificial dirt field; the south half is a walled stone basin one block
//! deep. Nothing here touches gamerules or any other server behaviour
//! toggle: blasts destroy blocks and water flows under the world's own
//! rules, exactly as a player-placed TNT charge and a placed water source
//! would.
//!
//! [`prepare`] loads and forceloads the arena chunks, builds the arena, and
//! puts every `Fleet{i:03}` player into creative mode and at full health so
//! the workload can never kill a bot mid-run (creative players take no
//! explosion or fluid damage; the arena is also tens of blocks from spawn).
//!
//! [`step`] runs no ticks and never sleeps: it refills one rotating 7x3
//! patch of the blast field (stone floor + two dirt layers), restores the
//! basin divider row if a blast broke it, drains one basin corner, places a
//! fresh water source at another corner, and primes one `minecraft:tnt`
//! with `fuse:1` on top of the refilled patch. The explosion itself and all
//! fluid spread therefore happen inside the caller's next timed tick.
//! Targets rotate by `t` only, so a given `t` always drives the same cells.
//!
//! The returned work count is actual, not nominal: block cells whose state
//! actually changed during the refills and divider restore, plus one per
//! fluid cell actually changed (drained water / newly placed source), plus
//! one per primed TNT charge verified to exist in the entity store.

use anyhow::{Result, ensure};
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

/// Half-width of the square arena (17x17 blocks, perimeter included).
const HALF: i32 = 8;
/// Arena centre offset from spawn, per axis. The waypoint wander stays
/// within a few blocks of spawn, so blasts (2*radius reach from the centre)
/// never reach a walking bot.
const OFFSET: i32 = 32;
/// Blast patch offsets (x, z) cycled by `t % 4`.
const BLAST_X: [i32; 4] = [-4, -4, 4, 4];
const BLAST_Z: [i32; 4] = [-5, -2, -5, -2];
/// Basin inlet corner offsets (x, z) cycled by `t % 4`; the drain corner is
/// the opposite one, `(t + 2) % 4`, so every corner is drained and then
/// re-sourced two steps later, keeping fluid updates flowing indefinitely.
const BASIN_CORNERS: [(i32, i32); 4] = [(-7, 7), (7, 7), (7, 1), (-7, 1)];

struct Arena {
    cx: i32,
    floor: i32,
    cz: i32,
}

fn arena(s: &TestServer) -> Arena {
    let spawn = s.server.spawn_block();
    Arena {
        cx: spawn.x + OFFSET,
        // Keep the bedrock slab inside the buildable world even for a
        // degenerate spawn height.
        floor: spawn.y.clamp(-60, 300),
        cz: spawn.z + OFFSET,
    }
}

/// Run one console command, failing closed on any error-shaped reply.
fn run(s: &mut TestServer, line: &str) -> Result<String> {
    let out = s.cmd(line);
    let lower = out.to_ascii_lowercase();
    ensure!(
        !lower.contains("error") && !lower.contains("unknown") && !lower.contains("failed"),
        "command `{line}` failed: {out}"
    );
    Ok(out)
}

fn fill(
    s: &mut TestServer,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
    block: &str,
) -> Result<()> {
    run(s, &format!("fill {x0} {y0} {z0} {x1} {y1} {z1} {block}"))?;
    Ok(())
}

fn set_block(s: &mut TestServer, x: i32, y: i32, z: i32, block: &str) -> Result<()> {
    run(s, &format!("setblock {x} {y} {z} {block}"))?;
    Ok(())
}

fn is_block(s: &TestServer, x: i32, y: i32, z: i32, name: &str) -> bool {
    s.block_name(BlockPos::new(x, y, z)) == name
}

/// Top every player back up to full health (creative mode already prevents
/// damage; this only covers a bot damaged before [`prepare`] ran).
fn protect(s: &mut TestServer) {
    for p in s.server.players.players.values_mut() {
        if p.health < 20.0 {
            p.health = 20.0;
            p.sync_health();
        }
    }
}

/// Load the arena chunks, build the blast field and fluid basin, and put
/// every fleet player in creative mode at full health. Runs before the
/// measured phase; ticking inside chunk loading here is setup, not workload.
pub fn prepare(s: &mut TestServer, n: usize) -> Result<()> {
    ensure!(n > 0, "stress prepare needs a positive fleet size");
    let a = arena(s);
    let (x0, x1, z0, z1) = (a.cx - HALF, a.cx + HALF, a.cz - HALF, a.cz + HALF);

    s.ensure_chunks(BlockPos::new(a.cx, a.floor, a.cz), 2);
    run(s, &format!("forceload add {x0} {z0} {x1} {z1}"))?;

    // Clear a shallow volume wherever the terrain happened to be, then lay
    // bedrock / stone / perimeter walls / basin divider.
    fill(s, x0, a.floor - 1, z0, x1, a.floor + 5, z1, "minecraft:air")?;
    fill(
        s,
        x0,
        a.floor - 1,
        z0,
        x1,
        a.floor - 1,
        z1,
        "minecraft:bedrock",
    )?;
    fill(s, x0, a.floor, z0, x1, a.floor, z1, "minecraft:stone")?;
    for (wx0, wz0, wx1, wz1) in [
        (x0, z0, x1, z0),
        (x0, z1, x1, z1),
        (x0, z0, x0, z1),
        (x1, z0, x1, z1),
    ] {
        fill(
            s,
            wx0,
            a.floor + 1,
            wz0,
            wx1,
            a.floor + 2,
            wz1,
            "minecraft:stone",
        )?;
    }
    // Divider between the blast field (north) and the basin (south).
    fill(
        s,
        x0 + 1,
        a.floor + 1,
        a.cz,
        x1 - 1,
        a.floor + 2,
        a.cz,
        "minecraft:stone",
    )?;
    // Sacrificial dirt field.
    fill(
        s,
        x0 + 1,
        a.floor + 1,
        z0 + 1,
        x1 - 1,
        a.floor + 2,
        a.cz - 1,
        "minecraft:dirt",
    )?;

    // The arena must actually be there before any bot is exposed to it.
    ensure!(
        is_block(s, a.cx, a.floor - 1, a.cz, "minecraft:bedrock"),
        "arena bedrock slab missing at ({}, {})",
        a.cx,
        a.cz
    );
    ensure!(
        is_block(s, a.cx, a.floor, a.cz, "minecraft:stone"),
        "arena stone floor missing at ({}, {})",
        a.cx,
        a.cz
    );
    ensure!(
        is_block(s, a.cx, a.floor + 1, a.cz - 4, "minecraft:dirt"),
        "blast-field dirt missing at ({}, {})",
        a.cx,
        a.cz - 4
    );
    ensure!(
        is_block(s, a.cx, a.floor + 1, a.cz + 4, "minecraft:air"),
        "basin interior not clear at ({}, {})",
        a.cx,
        a.cz + 4
    );

    // Protection: creative mode for every fleet bot (fail closed if a named
    // bot is absent — the dispatcher guarantees client_loaded before prep).
    for i in 0..n {
        let name = format!("Fleet{i:03}");
        ensure!(
            s.server
                .players
                .players
                .values()
                .any(|p| p.identity.name == name),
            "stress prepare: player {name} is not present"
        );
        run(s, &format!("gamemode creative {name}"))?;
    }
    protect(s);
    Ok(())
}

/// One workload step for tick `t`: refill the rotating blast patch, restore
/// the basin divider, churn one basin corner drain + one water source, and
/// prime one fuse-1 TNT charge. No ticks and no sleeping — the explosion and the
/// fluid spread land in the caller's next tick. Returns the actual number
/// of block cells changed plus primed charges (see module docs).
pub fn step(s: &mut TestServer, n: usize, t: u32) -> Result<usize> {
    ensure!(n > 0, "stress step needs a positive fleet size");
    let a = arena(s);
    protect(s);
    let mut work = 0usize;

    // --- Blast patch: stone floor + two dirt layers at the rotating target.
    let tx = a.cx + BLAST_X[(t % 4) as usize];
    let tz = a.cz + BLAST_Z[(t % 4) as usize];
    for x in tx - 3..=tx + 3 {
        for z in tz - 1..=tz + 1 {
            if !is_block(s, x, a.floor, z, "minecraft:stone") {
                work += 1;
            }
            for y in [a.floor + 1, a.floor + 2] {
                if !is_block(s, x, y, z, "minecraft:dirt") {
                    work += 1;
                }
            }
        }
    }
    fill(
        s,
        tx - 3,
        a.floor,
        tz - 1,
        tx + 3,
        a.floor,
        tz + 1,
        "minecraft:stone",
    )?;
    fill(
        s,
        tx - 3,
        a.floor + 1,
        tz - 1,
        tx + 3,
        a.floor + 2,
        tz + 1,
        "minecraft:dirt",
    )?;

    // --- Basin divider restore (a blast may have broken a segment).
    for x in a.cx - HALF + 1..=a.cx + HALF - 1 {
        for y in [a.floor + 1, a.floor + 2] {
            if !is_block(s, x, y, a.cz, "minecraft:stone") {
                work += 1;
            }
        }
    }
    fill(
        s,
        a.cx - HALF + 1,
        a.floor + 1,
        a.cz,
        a.cx + HALF - 1,
        a.floor + 2,
        a.cz,
        "minecraft:stone",
    )?;

    // --- Fluid churn: drain the opposite corner, source the inlet corner.
    let (drain_x, drain_z) = BASIN_CORNERS[((t + 2) % 4) as usize];
    if is_block(
        s,
        a.cx + drain_x,
        a.floor + 1,
        a.cz + drain_z,
        "minecraft:water",
    ) {
        set_block(
            s,
            a.cx + drain_x,
            a.floor + 1,
            a.cz + drain_z,
            "minecraft:air",
        )?;
        work += 1;
    }
    let (in_x, in_z) = BASIN_CORNERS[(t % 4) as usize];
    if !is_block(s, a.cx + in_x, a.floor + 1, a.cz + in_z, "minecraft:water") {
        set_block(s, a.cx + in_x, a.floor + 1, a.cz + in_z, "minecraft:water")?;
        work += 1;
    }

    // --- Prime one TNT charge on top of the refilled patch. Verify it
    // actually entered the entity store before counting it.
    let before: std::collections::HashSet<i32> = s.eids_of("minecraft:tnt").into_iter().collect();
    // Decimal points are written explicitly: a bare integer token would be
    // centred by vanilla coordinate parsing and shift the charge half a block.
    let out = run(
        s,
        &format!(
            "summon minecraft:tnt {tx}.5 {}.0 {tz}.5 {{fuse:1}}",
            a.floor + 3
        ),
    )?;
    ensure!(
        s.eids_of("minecraft:tnt")
            .iter()
            .any(|eid| !before.contains(eid)),
        "primed TNT did not appear after summon: {out}"
    );
    work += 1;

    Ok(work)
}
