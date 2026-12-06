//! `climb` — ladders, vines and scaffolding, the rows `fluids.js` asserts for
//! scaffolding only (there is no ladder/vine scenario today).
//!
//! Vanilla anchors:
//! * `LivingEntity.travel` applies `onClimbable()` → `tryClimb()`, which pins
//!   `y` to `0.2` when the player is against a climbable and holds jump, and
//!   to `0.15` of the input speed otherwise (vanilla climb branch).
//!   A server that does not mark the block climbable reads as a
//!   *fall*: the client's own physics gets no lift and gravity wins.
//! * `BlockTags.CLIMBABLE` = ladder, vine, scaffolding, twisting/weeping vines.
//! * scaffolding's collision is context-dependent (empty unless the entity's
//!   bottom is above the block top), which is why walking INTO a column parks
//!   the body at the lattice rather than passing through.
//!
//! Every row is the client's own `Position.y` after a fixed number of ticks,
//! so it moves if either side's physics is wrong.

use std::time::Duration;

use crate::rcon::{Rcon, setup_platform};
use crate::result::{Result as Res, round};
use crate::scenarios::Target;
use crate::session::Session;

/// Build a climbable column of `block` from y=201 up to y=`top`, and stand the
/// bot at `x` directly against it.
fn stage(rc: &mut Rcon, block: &str, _x: f64, z: f64, top: i32) -> eyre::Result<()> {
    rc.cmd("fill -15 201 -15 15 215 15 minecraft:air")?;
    // A backing wall at x=-1 so the ladder/vine has something to attach to and
    // does not pop. The column itself sits at x=0.
    for y in 201..=top {
        rc.cmd(&format!("setblock -1 {y} {z:.0} minecraft:stone"))?;
        rc.cmd(&format!("setblock 0 {y} {z:.0} {block}"))?;
    }
    rc.cmd("fill -1 200 -3 3 200 3 minecraft:stone")?;
    Ok(())
}

/// Hold jump against the column for `ticks` and report the y the client
/// reached, plus whether the server ever teleported the body back.
async fn climb(
    s: &mut Session,
    rc: &mut Rcon,
    name: &str,
    at: [f64; 3],
    ticks: u32,
) -> eyre::Result<(f64, bool)> {
    s.tp_and_settle(rc, name, at, Duration::from_secs(4))
        .await?;
    let y0 = s.position()[1];
    s.reset_forced_moves();
    // face the column (+x) and hold jump
    s.face_dir(1.0, 0.0);
    s.set_jumping(true);
    s.sleep(u64::from(ticks) * 50).await;
    s.set_jumping(false);
    s.sleep(300).await;
    let y = s.position()[1];
    let srv_y = rc.entity_pos(name).map(|p| p[1]).unwrap_or(f64::NAN);
    eprintln!("CLIMB client_y={y:.3} server_y={srv_y:.3}");
    let setback = s.forced_move_count() > 0;
    // record how far it rose from the start, so a tp back to `y0` reads as 0
    Ok(((y - y0), setback))
}

pub async fn run(t: &Target, name: &str) -> eyre::Result<bool> {
    let mut res = Res::new("climb", &t.host, t.port);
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
    // SURVIVAL, not creative: in creative a held jump is a double-jump into
    // flight (`Player.travel` flying branch), so the body hovers and never
    // climbs a ladder — an earlier run of this scenario read that as "ours
    // fails to climb" when it was the harness that was wrong.
    rc.cmd(&format!("gamemode survival {name}"))?;
    rc.cmd(&format!(
        "effect give {name} minecraft:resistance 999 4 true"
    ))?;
    s.sleep(400).await;

    // --- ladder: jump against it climbs ~0.2 b/tick ---
    // ladder facing EAST (its back to the wall at x=-1); the body stands at
    // x=0.7, i.e. east of the 0.4-deep shape, not inside the block cell.
    stage(&mut rc, "minecraft:ladder[facing=east]", 0.7, 0.5, 207)?;
    let (ladder_rise, ladder_setback) = climb(&mut s, &mut rc, name, [0.7, 201.0, 0.5], 40).await?;
    res.metric_rounded("ladder_rise", ladder_rise, 2);
    res.check(
        "ladder_climbs",
        ladder_rise > 1.0,
        round(ladder_rise, 2),
        ">1 block in 40 ticks (0.2/tick)",
    );
    res.check("ladder_no_setback", !ladder_setback, ladder_setback, false);

    // --- vine: same tag, no facing ---
    stage(&mut rc, "minecraft:vine[east=true]", 0.7, 0.5, 207)?;
    let (vine_rise, vine_setback) = climb(&mut s, &mut rc, name, [0.7, 201.0, 0.5], 40).await?;
    res.metric_rounded("vine_rise", vine_rise, 2);
    res.check(
        "vine_climbs",
        vine_rise > 1.0,
        round(vine_rise, 2),
        ">1 block in 40 ticks",
    );
    res.check("vine_no_setback", !vine_setback, vine_setback, false);

    // --- scaffolding: climbable column, but its collision is context dependent ---
    stage(&mut rc, "minecraft:scaffolding", 0.7, 0.5, 207)?;
    let (scaf_rise, scaf_setback) = climb(&mut s, &mut rc, name, [0.7, 201.0, 0.5], 40).await?;
    res.metric_rounded("scaffold_rise", scaf_rise, 2);
    // Scaffolding's collision is context-dependent (`ScaffoldingBlock.
    // getCollisionShape`), so a body pressed against the column can be held at
    // the lattice instead of climbing: informational, compared between servers
    // rather than asserted against a constant.
    res.metric_rounded("scaffold_rise_observed", scaf_rise, 2);
    // client-vs-server agreement is the discriminator for a climb row: equal
    // means both sides agree (a physics difference), a gap means the server
    // rejected the rise (a validation difference).
    let cy = s.position()[1];
    let sy = rc.entity_pos(name).map(|p| p[1]).unwrap_or(f64::NAN);
    res.metric_rounded("scaffold_client_vs_server_gap", (cy - sy).abs(), 3);
    res.check("scaffold_no_setback", !scaf_setback, scaf_setback, false);

    // --- falling beside a ladder must NOT be slowed (the tag is per-cell) ---
    s.tp_and_settle(&mut rc, name, [4.5, 211.0, 0.5], Duration::from_secs(4))
        .await?;
    s.wait_until("landing", Duration::from_secs(12), |s| {
        s.position()[1] <= 201.05
    })
    .await?;
    let landed = s.position()[1];
    res.metric_rounded("fall_beside_ladder_y", landed, 2);
    res.check(
        "fall_beside_ladder_lands",
        (landed - 201.0).abs() < 0.6,
        round(landed, 2),
        "~201",
    );

    s.shutdown().await;
    let _ = rc.wait_gone(name, Duration::from_secs(10));
    res.finish(&t.out_dir)
}
