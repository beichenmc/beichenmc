//! `fluids` — water placement, pickup, drain cascade, and side-face placement.
//!
//! The physics rows here come from the client's own world view
//! (`azalea_world`), which is filled from the server's block updates, so a
//! wrong fluid rule on either side shows up as a different wet-cell set.
//!
//! Rows:
//! * `water_block_placed` / `water_bucket_emptied` — the bucket use landed.
//! * `pickup_got_bucket` — an empty bucket raycast at the source returns water.
//! * `drain_peak` / `drain_ms_dry` — vanilla's fluid drain cascade:
//!   after the source is removed the sheet
//!   decays ~2 levels per fluid tick and collapses; a stuck sheet keeps its
//!   area, a wrong decay dries too slowly.
//! * `face_*` — placing water on a wall/top face must succeed every time
//!   (the human's "water placement usually fails" report).

use std::time::{Duration, Instant};

use azalea_core::position::BlockPos;

use crate::rcon::{Rcon, setup_platform};
use crate::result::{Result as Res, round};
use crate::scenarios::Target;
use crate::session::Session;

/// Count `water` cells in a `2r+1` square at `y`, from the client's world.
fn wet_cells(s: &Session, cx: i32, y: i32, cz: i32, r: i32) -> usize {
    let Ok(w) = s.bot.world() else { return 0 };
    let w = w.read();
    let water = azalea_registry::builtin::BlockKind::Water.into();
    let mut n = 0;
    for dx in -r..=r {
        for dz in -r..=r {
            if w.get_block_state(BlockPos::new(cx + dx, y, cz + dz)) == Some(water) {
                n += 1;
            }
        }
    }
    n
}

fn block_is(
    s: &Session,
    x: i32,
    y: i32,
    z: i32,
    kind: azalea_registry::builtin::BlockKind,
) -> bool {
    s.bot
        .world()
        .ok()
        .and_then(|w| w.read().get_block_state(BlockPos::new(x, y, z)))
        .is_some_and(|b| b == kind.into())
}

pub async fn run(t: &Target, name: &str) -> eyre::Result<bool> {
    let mut res = Res::new("fluids", &t.host, t.port);
    let mut rc =
        Rcon::connect(&t.host, t.rcon_port, &t.rcon_pass).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    let _ = rc.wait_gone(name, Duration::from_secs(15));
    let mut s = Session::join(crate::session::JoinOpts {
        username: name.to_owned(),
        host: t.host.clone(),
        port: t.port,
    })
    .await?;
    setup_platform(&mut rc, &[name]).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    s.sleep(2000).await;
    rc.cmd("gamerule minecraft:natural_health_regeneration false")?;

    // --- place water on the platform edge ---
    s.tp_and_settle(&mut rc, name, [0.0, 201.0, 0.0], Duration::from_secs(4))
        .await?;
    rc.cmd(&format!("give {name} minecraft:water_bucket 1"))?;
    s.sleep(800).await;
    let has_wb = s.has_item(azalea_registry::builtin::ItemKind::WaterBucket);
    res.check("has_water_bucket", has_wb, has_wb, true);
    s.equip_hotbar_kind(azalea_registry::builtin::ItemKind::WaterBucket);
    // Aim at the block under the bot's feet: vanilla's fluid reach is 4.5 from
    // the eye, and a downward ray at a flat stone pad always hits.
    s.look_at([0.5, 200.5, 0.5]);
    s.sleep(300).await;
    // Count what the client actually put on the wire: `use_item_on` (the
    // right-click) and `use_item` (the post-PASS air use a bucket needs).
    // Vanilla's `handleUseItemOn` never calls `useItem`; the CLIENT sends it.
    s.drain_packets();
    eprintln!(
        "FL place: held={:?} hit={:?}",
        s.bot
            .get_held_item()
            .map(|i| format!("{i:?}"))
            .unwrap_or_default(),
        s.bot.hit_result().map(|h| format!("{h:?}"))
    );
    s.right_click();
    s.sleep(1500).await;
    let emptied = s.has_item(azalea_registry::builtin::ItemKind::Bucket);
    eprintln!(
        "FL after-use: held={:?} emptied={emptied}",
        s.bot
            .get_held_item()
            .map(|i| format!("{i:?}"))
            .unwrap_or_default()
    );
    res.check("water_bucket_emptied", emptied, emptied, true);
    let wet = wet_cells(&s, 0, 201, 0, 6);
    res.check("water_block_placed", wet > 0, wet, ">0 wet cells near");
    res.metric_rounded("place_wet_cells", wet as f64, 0);

    // --- pick the source back up ---
    rc.cmd(&format!("give {name} minecraft:bucket 1"))?;
    s.sleep(800).await;
    s.equip_hotbar_kind(azalea_registry::builtin::ItemKind::Bucket);
    rc.cmds(&[
        "fill -15 201 -15 15 202 15 minecraft:air",
        "setblock -2 201 0 minecraft:water",
    ])?;
    s.sleep(800).await;
    s.tp_and_settle(&mut rc, name, [-0.5, 201.0, 0.5], Duration::from_secs(4))
        .await?;
    s.look_at([-1.5, 201.4, 0.5]);
    s.sleep(300).await;
    s.right_click();
    s.sleep(1500).await;
    let got_back = s.has_item(azalea_registry::builtin::ItemKind::WaterBucket);
    res.check("water_picked_up", got_back, got_back, true);
    res.metric_rounded("pickup_got_bucket", if got_back { 1.0 } else { 0.0 }, 0);
    s.sleep(2500).await;
    let cell_air = block_is(&s, -2, 201, 0, azalea_registry::builtin::BlockKind::Air);
    res.check("pickup_cell_air_after_settle", cell_air, cell_air, "air");

    // --- drain cascade: source removed, the sheet must collapse ---
    s.tp_and_settle(&mut rc, name, [0.0, 201.0, 8.0], Duration::from_secs(4))
        .await?;
    rc.cmd("setblock 2 201 0 minecraft:water")?;
    s.sleep(1800).await;
    // The sheet grows on the pad at (2,0); the bot stands 8 blocks away so it
    // cannot suppress the spread by occupying the source cell.
    let pre = wet_cells(&s, 2, 201, 0, 4);
    res.metric_rounded("pre_spread_cells", pre as f64, 0);
    rc.cmds(&[
        &format!("clear {name} minecraft:bucket"),
        &format!("give {name} minecraft:bucket 1"),
    ])?;
    s.sleep(500).await;
    s.equip_hotbar_kind(azalea_registry::builtin::ItemKind::Bucket);
    s.tp_and_settle(&mut rc, name, [2.5, 203.0, 0.5], Duration::from_secs(4))
        .await?;
    // the tp lands the bot ON the source column, so the sheet above it is
    // fully loaded and the ray hits the source top face
    s.look_at([2.5, 201.5, 0.5]);
    s.sleep(300).await;
    let t0 = Instant::now();
    s.right_click();
    s.sleep(500).await;
    let held_ok = s.has_item(azalea_registry::builtin::ItemKind::WaterBucket);
    res.check("drain_pickup_got_bucket", held_ok, held_ok, true);

    let mut peak = 0usize;
    let mut ms_dry = -1f64;
    let mut ms_half = -1f64;
    for _ in 0..160 {
        s.sleep(50).await;
        let n = wet_cells(&s, 2, 201, 0, 5);
        peak = peak.max(n);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if ms_half < 0.0 && peak > 0 && n <= peak / 2 {
            ms_half = ms;
        }
        if n == 0 {
            ms_dry = ms;
            break;
        }
    }
    res.metric_rounded("drain_peak", peak as f64, 0);
    res.metric_rounded("drain_ms_half", ms_half, 0);
    res.metric_rounded("drain_ms_dry", ms_dry, 0);
    res.check(
        "drain_sheet_spread",
        peak >= 40,
        peak as f64,
        ">=40 wet cells",
    );
    res.check(
        "flow_drains_after_pickup",
        ms_dry > 0.0 && ms_dry <= 6000.0,
        serde_json::json!({ "dry_ms": round(ms_dry, 0), "peak": peak, "half_ms": round(ms_half, 0) }),
        "dry within 6 s",
    );

    // --- side/top face placement, 5 targets ---
    rc.cmds(&[
        "fill -15 200 -15 15 202 15 minecraft:air",
        "fill -15 200 -15 15 200 15 minecraft:stone",
    ])?;
    let faces: [(&str, &str, [f64; 3], [f64; 3]); 5] = [
        (
            "west_face_stone",
            "5 201 0 minecraft:stone",
            [5.3, 201.5, 0.5],
            [3.5, 201.0, 0.5],
        ),
        (
            "east_face_grass",
            "-5 201 0 minecraft:grass_block",
            [-5.3, 201.5, 0.5],
            [-3.5, 201.0, 0.5],
        ),
        (
            "south_face_sand",
            "0 201 -5 minecraft:sand",
            [0.5, 201.5, -5.3],
            [0.5, 201.0, -3.5],
        ),
        (
            "north_face_stone",
            "0 201 5 minecraft:stone",
            [0.5, 201.5, 5.3],
            [0.5, 201.0, 3.5],
        ),
        (
            "top_face_grass",
            "0 200 0 minecraft:grass_block",
            [0.5, 200.6, 0.5],
            [2.5, 201.0, 0.5],
        ),
    ];
    let mut wins = 0;
    for (label, wall, aim, tp) in faces {
        rc.cmd("fill -15 201 -15 15 215 15 minecraft:air")?;
        rc.cmd(&format!("setblock {wall}"))?;
        s.tp_and_settle(&mut rc, name, tp, Duration::from_secs(4))
            .await?;
        rc.cmds(&[
            &format!("clear {name} minecraft:water_bucket"),
            &format!("give {name} minecraft:water_bucket 1"),
        ])?;
        s.sleep(600).await;
        s.equip_hotbar_kind(azalea_registry::builtin::ItemKind::WaterBucket);
        s.look_at(aim);
        s.sleep(300).await;
        s.right_click();
        s.sleep(1600).await;
        let placed = wet_cells(&s, 0, 201, 0, 7) > 0;
        let swapped = s.has_item(azalea_registry::builtin::ItemKind::Bucket);
        if placed && swapped {
            wins += 1;
        }
        let verdict = if placed {
            if swapped { "ok" } else { "placed_no_swap" }
        } else {
            "no_water"
        };
        res.metric(&format!("face_{label}"), serde_json::Value::from(verdict));
    }
    res.check("side_face_placement_x5", wins == 5, wins as f64, "5/5");

    s.shutdown().await;
    let _ = rc.wait_gone(name, Duration::from_secs(10));
    res.finish(&t.out_dir)
}
