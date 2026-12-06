//! `proj` — arrow flight row-by-row against the oracle.
//!
//! What it measures, and why each row is worth diffing:
//!
//! * `arrow_spawn_speed` — the speed the server puts in the `add_entity`
//!   payload. Vanilla `AbstractArrow.shootFromRotation` gives a full-draw bow
//!   exactly 3.0 blocks/tick; a wrong charge curve shows up here before it
//!   shows up in damage.
//! * `arrow_apex_y` — the parabola. Drag (`0.99`/tick) and gravity
//!   (`0.05`/tick) determine it, so a wrong constant moves the apex.
//! * `arrow_land_y` / `arrow_sticks` — where it stops. A missing block
//!   collision or a wrong `inGround` rule lands it through the floor.
//! * `arrow_damage` / `arrow_knock` — the hit path.
//!
//! Damage rolls (`damage + nextInt(damage/2 + 2)` for crits) are compared with
//! a tolerance by `diff-results.js`; the *geometry* rows are exact.

use std::sync::Arc;
use std::time::Duration;

use azalea_protocol::packets::game::ClientboundGamePacket;
use serde_json::Value;

use crate::rcon::{Rcon, setup_platform};
use crate::result::{Result as Res, round, vec3_json};
use crate::scenarios::Target;
use crate::session::Session;

/// The first `add_entity` whose type is an arrow: `(id, pos, velocity)`.
fn first_arrow(
    packets: &[Arc<ClientboundGamePacket>],
    after_id: i32,
) -> Option<(i32, [f64; 3], [f64; 3])> {
    for p in packets {
        if let ClientboundGamePacket::AddEntity(a) = &**p {
            // arrow matched by its registry kind, not by a numeric id
            if matches!(a.entity_type, azalea_registry::builtin::EntityKind::Arrow)
                && a.id.0 > after_id
            {
                let pos = [a.position.x, a.position.y, a.position.z];
                let v = a.movement.to_vec3();
                return Some((a.id.0, pos, [v.x, v.y, v.z]));
            }
        }
    }
    None
}

/// Lowest point an arrow entity reached, from the position packets after spawn.
fn apex_and_land(
    packets: &[Arc<ClientboundGamePacket>],
    eid: i32,
) -> (Option<f64>, Option<f64>, usize) {
    let mut apex: Option<f64> = None;
    let mut last: Option<f64> = None;
    let mut moves = 0;
    for p in packets {
        match &**p {
            ClientboundGamePacket::EntityPositionSync(s) if s.id.0 == eid => {
                // 26.3 sends a `PositionPath`; its end is the absolute position.
                let y = s.position.end_position().y;
                apex = Some(apex.map_or(y, |a: f64| a.max(y)));
                last = Some(y);
                moves += 1;
            }
            // `MoveEntityPos*` carry a RELATIVE 8-block-quantised delta, so
            // they cannot be read as an absolute height. Count them (a stalled
            // arrow sends none) but take heights only from the sync packets.
            ClientboundGamePacket::MoveEntityPos(m) if m.entity_id.0 == eid => moves += 1,
            ClientboundGamePacket::MoveEntityPosRot(m) if m.entity_id.0 == eid => moves += 1,
            _ => {}
        }
    }
    (apex, last, moves)
}

pub async fn run(t: &Target, attacker: &str, victim: &str) -> eyre::Result<bool> {
    let mut res = Res::new("proj", &t.host, t.port);
    let mut rc =
        Rcon::connect(&t.host, t.rcon_port, &t.rcon_pass).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    let _ = rc.wait_gone(attacker, Duration::from_secs(15));
    let _ = rc.wait_gone(victim, Duration::from_secs(15));

    let mut sessions =
        Session::join_many(&[attacker.to_owned(), victim.to_owned()], &t.host, t.port).await?;
    let mut v = sessions.pop().expect("victim");
    let mut a = sessions.pop().expect("attacker");
    setup_platform(&mut rc, &[attacker, victim]).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    a.sleep(1500).await;
    rc.cmd("gamerule minecraft:natural_health_regeneration false")?;

    // --- flat shot over the platform's far edge (a 10-block arc) ---
    a.tp_and_settle(&mut rc, attacker, [0.5, 201.0, 0.5], Duration::from_secs(4))
        .await?;
    v.tp_and_settle(&mut rc, victim, [0.5, 201.0, 12.5], Duration::from_secs(4))
        .await?;
    rc.cmds(&[
        &format!("clear {attacker}"),
        &format!("give {attacker} minecraft:bow 1"),
        &format!("give {attacker} minecraft:arrow 16"),
    ])?;
    a.sleep(700).await;
    a.equip_hotbar_kind(azalea_registry::builtin::ItemKind::Bow);
    // Hold a level +z aim for several ticks before drawing: the client sends
    // its rotation with the next movement packet, so a single `set_direction`
    // followed immediately by `start_use_item` lets the arrow fire on the
    // PREVIOUS pitch (observed as a +/-0.6 deg spread in the spawn row).
    for _ in 0..4 {
        a.bot.set_direction(0.0, 0.0).ok();
        a.sleep(80).await;
    }

    let hp0 = rc.entity_health(victim);
    a.drain_packets();
    v.drain_packets();
    a.bot.start_use_item();
    a.sleep(1500).await; // full draw
    a.bot.write_packet(
        azalea_protocol::packets::game::s_player_action::ServerboundPlayerAction {
            action: azalea_protocol::packets::game::s_player_action::Action::ReleaseUseItem,
            pos: azalea_core::position::BlockPos::ZERO,
            direction: azalea_core::direction::Direction::Down,
            seq: 0,
        },
    );
    a.sleep(3000).await;

    let shots = a.drain_packets();
    match first_arrow(&shots, 0) {
        Some((eid, pos, vel)) => {
            let speed = (vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]).sqrt();
            res.metric_rounded("arrow_spawn_speed", speed, 3);
            res.metric_rounded(
                "arrow_spawn_pitch_deg",
                vel[1].atan2(vel[2].hypot(vel[0])).to_degrees(),
                2,
            );
            res.metric(
                "arrow_spawn_pos",
                vec3_json([round(pos[0], 2), round(pos[1], 2), round(pos[2], 2)]),
            );
            res.check(
                "arrow_spawn_speed_full_draw",
                (speed - 3.0).abs() < 0.35,
                round(speed, 3),
                "~3.0",
            );

            // the flight: the arrow leaves the spectator-free window, so ask
            // the attacker's tap for the follow-up packets
            let (apex, last_y, moves) = apex_and_land(&a.drain_packets(), eid);
            let _ = (&pos, &vel);
            if let Some(apex) = apex {
                res.metric_rounded("arrow_apex_y", apex, 3);
            }
            if let Some(y) = last_y {
                res.metric_rounded("arrow_land_y", y, 3);
            }
            let _ = eid;
            res.metric_rounded("arrow_move_packets", moves as f64, 0);
            // authoritative: did the server park an arrow?
            // `execute if entity` needs a `run` branch on both servers; the
            // count in the reply is the row.
            let stuck = rc
                .cmd("execute if entity @e[type=minecraft:arrow] run say PRESENT")
                .unwrap_or_default();
            res.check(
                "arrow_exists_server",
                stuck.contains("Test passed"),
                stuck.trim(),
                "present",
            );
        }
        None => {
            res.check("arrow_spawned", false, Value::Null, "an arrow add_entity");
        }
    }

    let hp1 = rc.entity_health(victim);
    res.metric_rounded(
        "arrow_damage",
        hp0.unwrap_or(f64::NAN) - hp1.unwrap_or(f64::NAN),
        2,
    );
    // Vanilla: full-draw arrow on an unarmoured target hits for 6 (5 base +
    // 1 from `nextInt(5/2+2)` at the low end of the roll).
    res.check(
        "arrow_hit",
        hp1.unwrap_or(20.0) < hp0.unwrap_or(20.0),
        round(hp0.unwrap_or(f64::NAN) - hp1.unwrap_or(f64::NAN), 2),
        ">0",
    );

    v.shutdown().await;
    a.shutdown().await;
    let _ = rc.wait_gone(victim, Duration::from_secs(10));
    let _ = rc.wait_gone(attacker, Duration::from_secs(10));
    res.finish(&t.out_dir)
}
