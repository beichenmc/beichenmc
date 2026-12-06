//! `movement` — server-side move validation, ported from
//! `tools/bots/movement.js` check for check.
//!
//! What changes relative to the JS version, and why:
//!
//! * **(b)/(c) "frozen body + raw claims"**: mineflayer sets
//!   `bot.physicsEnabled = false`; here the client runs with `PhysicsPlugin`
//!   disabled (`Session::join { physics: false }`) and writes
//!   `move_player_pos` frames directly, which is the same shape.
//! * **forcedMove**: mineflayer emits it as a bot event; Azalea exposes
//!   `ClientboundPlayerPosition` on the packet tap, so the count comes from
//!   there.
//! * **(a4) ledge**: `faceDir` + `setControlState('forward')` becomes
//!   `Session::face_dir` + `set_walk(true)`; the physics underneath is
//!   vanilla's `LivingEntity.travel`, which is the point of this port.

use std::time::Duration;

use crate::rcon::{Rcon, setup_platform};
use crate::result::{Result as Res, round, vec3_json};
use crate::scenarios::Target;
use crate::session::{JoinOpts, Session};

pub async fn run(t: &Target, name: &str) -> eyre::Result<bool> {
    let mut res = Res::new("movement", &t.host, t.port);
    let mut rc =
        Rcon::connect(&t.host, t.rcon_port, &t.rcon_pass).map_err(|e| eyre::eyre!("rcon: {e}"))?;

    // Freeze the body for this bot: checks (b) and (c) drive raw claims and
    // must not have Azalea's own physics fighting them.
    let _ = rc.wait_gone(name, Duration::from_secs(15));
    let mut s = Session::join(JoinOpts {
        username: name.to_owned(),
        host: t.host.clone(),
        port: t.port,
    })
    .await?;

    setup_platform(&mut rc, &[name]).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    s.sleep(2000).await;
    // The scenario damages the bot on purpose (a 10-block fall) and the ledge
    // phase drops it a block. movement.js is normally run once, but this binary
    // is run back to back, and a dead bot has no entity to teleport -> every
    // later phase fails with a NaN client position (observed 2026-10-18:
    // five consecutive runs ended in "fell from a high place").
    heal(&mut rc, name)?;

    // --- (a1) plain walk: out and back on flat stone, no setbacks ---
    s.tp_and_settle(&mut rc, name, [-8.0, 201.0, 0.0], Duration::from_secs(4))
        .await?;
    s.face_dir(1.0, 0.0);
    s.set_walk(true);
    s.sleep(3000).await;
    s.set_walk(false);
    s.sleep(150).await;
    s.face_dir(-1.0, 0.0);
    s.set_walk(true);
    s.sleep(3000).await;
    s.set_walk(false);
    let fm = s.forced_move_count();
    res.check("walk_no_setback", fm == 0, round(fm as f64, 0), 0);
    res.metric_rounded("walk_forced_moves", fm as f64, 0);
    agree(&mut res, &mut rc, &s, "walk", 1.5, 1.0, name).await;

    // --- (a2) jump-walk: airborne arcs are never "moved wrongly" ---
    s.reset_forced_moves();
    s.face_dir(1.0, 0.0);
    s.set_walk(true);
    s.set_jumping(true);
    s.sleep(2500).await;
    s.set_walk(false);
    s.set_jumping(false);
    s.face_dir(-1.0, 0.0);
    s.set_walk(true);
    s.set_jumping(true);
    s.sleep(2500).await;
    s.set_walk(false);
    s.set_jumping(false);
    let fm = s.forced_move_count();
    res.check("jump_no_setback", fm == 0, round(fm as f64, 0), 0);
    res.metric_rounded("jump_forced_moves", fm as f64, 0);
    agree(&mut res, &mut rc, &s, "jump", 1.5, 1.5, name).await;

    // --- (a3) 10-block fall onto the platform ---
    rc.cmd(&format!("tp {name} 8 211 8"))?;
    // The teleport is itself a `position` packet, and in this phase the bot is
    // already falling when it lands, so there is no quiet window to wait for.
    // Wait until the fall is under way (well past the tp point) before zeroing
    // the counter: the tp's own set-back is then unambiguously behind us.
    s.wait_until("fall started", Duration::from_secs(6), |s| {
        s.position()[1] < 209.0
    })
    .await?;
    s.sleep(200).await;
    s.drain_packets();
    s.reset_forced_moves();
    s.wait_until("landing", Duration::from_secs(12), |s| {
        s.position()[1] <= 201.05
    })
    .await?;
    s.sleep(600).await;
    let fm = s.forced_move_count();
    res.check("fall_no_setback", fm == 0, round(fm as f64, 0), 0);
    res.metric_rounded("fall_forced_moves", fm as f64, 0);
    agree(&mut res, &mut rc, &s, "fall", 1.5, 1.5, name).await;

    heal(&mut rc, name)?;
    // --- (a4) ledge step-down ---
    rc.cmds(&[
        "fill -15 201 -2 -1 201 2 minecraft:stone",
        "fill -15 202 -2 -1 203 2 minecraft:air",
    ])?;
    s.sleep(800).await;
    s.tp_and_settle(&mut rc, name, [-10.0, 202.0, 0.0], Duration::from_secs(4))
        .await?;
    s.face_dir(1.0, 0.0);
    s.set_walk(true);
    s.sleep(6000).await;
    s.set_walk(false);
    let lx = s.position()[0];
    res.metric_rounded("ledge_client_x", lx, 2);
    let fm = s.forced_move_count();
    res.check("ledge_no_setback", fm == 0, round(fm as f64, 0), 0);
    res.check("ledge_crossed", lx > 5.0, round(lx, 2), ">5");
    agree(&mut res, &mut rc, &s, "ledge", 1.5, 1.5, name).await;
    rc.cmd("fill -15 201 -2 -1 201 2 minecraft:air")?;

    heal(&mut rc, name)?;
    // --- (b) into a solid wall: legit steps accepted, wall set back ---
    rc.cmd("fill 5 201 -2 5 203 2 minecraft:stone")?;
    s.sleep(800).await;
    s.tp_and_settle(&mut rc, name, [2.0, 201.0, 0.0], Duration::from_secs(4))
        .await?;
    // freeze only after the teleport has been applied (see the note below)
    s.freeze_physics();
    s.reset_forced_moves();
    for x in [3.0, 4.0, 5.0, 5.5] {
        s.raw_pos(x, 201.0, 0.0, true);
        s.sleep(250).await;
    }
    s.sleep(800).await;
    let wsp = rc.entity_pos(name);
    res.metric(
        "wall_server_pos",
        wsp.map_or(serde_json::Value::Null, vec3_json),
    );
    let fm = s.forced_move_count();
    res.metric_rounded("wall_forced_moves", fm as f64, 0);
    res.check(
        "wall_set_back",
        wsp.is_some_and(|p| p[0] > 2.5 && p[0] < 4.6),
        wsp.map_or(serde_json::Value::Null, |p| round(p[0], 2).into()),
        "2.5<x<4.6",
    );
    res.check("wall_client_notified", fm >= 1, round(fm as f64, 0), ">=1");
    s.unfreeze_physics();
    rc.cmd("fill 5 201 -2 5 203 2 minecraft:air")?;
    s.tp_and_settle(&mut rc, name, [0.0, 201.0, 0.0], Duration::from_secs(4))
        .await?;

    heal(&mut rc, name)?;
    // --- (c) server-solid box under a stale client ---
    rc.cmds(&[
        "fill -15 200 -15 -1 200 15 minecraft:stone",
        "fill -15 201 -15 -1 215 15 minecraft:air",
    ])?;
    s.sleep(800).await;
    rc.cmd("fill -8 201 -1 -8 202 1 minecraft:stone")?;
    s.sleep(1200).await;
    s.tp_and_settle(&mut rc, name, [-13.0, 201.0, 0.0], Duration::from_secs(4))
        .await?;
    s.face_dir(1.0, 0.0);
    s.set_walk(true);
    s.sleep(6000).await;
    s.set_walk(false);
    let csp = rc.entity_pos(name);
    let cxp = s.position();
    res.metric(
        "floor_live_server_pos",
        csp.map_or(serde_json::Value::Null, |p| {
            vec3_json([round(p[0], 2), round(p[1], 2), round(p[2], 2)])
        }),
    );
    res.metric(
        "floor_live_client_pos",
        vec3_json([round(cxp[0], 2), round(cxp[1], 2), round(cxp[2], 2)]),
    );
    let fm = s.forced_move_count();
    res.metric_rounded("floor_live_forced_moves", fm as f64, 0);
    res.check(
        "floor_live_held",
        csp.is_some_and(|p| p[0] > -8.9 && p[0] < -7.5 && (p[1] - 201.0).abs() < 1.0),
        csp.map_or(
            serde_json::Value::Null,
            |p| serde_json::json!({ "x": round(p[0], 2), "y": round(p[1], 2) }),
        ),
        "x in (-8.9,-7.5) y~201",
    );

    // Order matters: Azalea applies `ClientboundPlayerPosition` through a
    // query that requires `Physics`, so a tp issued while frozen is dropped
    // (mineflayer sets `bot.entity.position` directly, so its JS order works).
    // Teleport first, settle, and only then detach physics for the raw claims.
    s.unfreeze_physics();
    s.tp_and_settle(&mut rc, name, [-13.0, 201.0, 0.0], Duration::from_secs(4))
        .await?;
    s.freeze_physics();
    s.reset_forced_moves();
    let hold = s.forced_move_count();
    for x in [-7.5, -7.0, -6.5, -6.0] {
        s.raw_pos(x, 201.0, 0.0, true);
        s.sleep(300).await;
    }
    s.sleep(800).await;
    let fsp = rc.entity_pos(name);
    res.metric(
        "floor_raw_server_pos",
        fsp.map_or(serde_json::Value::Null, vec3_json),
    );
    let delta = s.forced_move_count().saturating_sub(hold);
    res.metric_rounded("floor_raw_forced_moves", delta as f64, 0);
    res.check(
        "floor_raw_held",
        fsp.is_some_and(|p| p[0] > -13.5 && p[0] < -11.5),
        fsp.map_or(serde_json::Value::Null, |p| round(p[0], 2).into()),
        "x in (-13.5,-11.5)",
    );
    res.check(
        "floor_raw_client_notified",
        delta >= 1,
        round(delta as f64, 0),
        ">=1",
    );
    s.unfreeze_physics();

    s.shutdown().await;
    // Let the server drop the entity before the process exits, so back-to-back
    // runs of this scenario (and the suite) never collide on the same name.
    let _ = rc.wait_gone(name, Duration::from_secs(10));
    res.finish(&t.out_dir)
}

/// Restore full health (`fall.js` does the same before its drop).
fn heal(rc: &mut Rcon, name: &str) -> eyre::Result<()> {
    rc.cmd(&format!("effect give {name} minecraft:instant_health 1 10"))?;
    std::thread::sleep(Duration::from_millis(400));
    Ok(())
}

/// `agree(tag, hTol, yTol)`: the server's `Pos` and the client's own position
/// must match within tolerance after a settle beat.
async fn agree(
    res: &mut Res,
    rc: &mut Rcon,
    s: &Session,
    tag: &str,
    h_tol: f64,
    y_tol: f64,
    name: &str,
) {
    s.sleep(400).await;
    let sp = rc.entity_pos(name);
    let cp = s.position();
    let h = sp.map_or(99.0, |p| {
        ((p[0] - cp[0]).powi(2) + (p[2] - cp[2]).powi(2)).sqrt()
    });
    let y = sp.map_or(99.0, |p| (p[1] - cp[1]).abs());
    res.metric(
        &format!("{tag}_server_pos"),
        sp.map_or(serde_json::Value::Null, |p| {
            vec3_json([round(p[0], 2), round(p[1], 2), round(p[2], 2)])
        }),
    );
    res.metric(
        &format!("{tag}_client_pos"),
        vec3_json([round(cp[0], 2), round(cp[1], 2), round(cp[2], 2)]),
    );
    res.check(
        &format!("{tag}_server_agrees"),
        sp.is_some() && h <= h_tol && y <= y_tol,
        serde_json::json!({ "h": round(h, 2), "y": round(y, 2) }),
        format!("h<={h_tol} y<={y_tol}"),
    );
}
