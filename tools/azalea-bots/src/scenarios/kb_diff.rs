//! `kb_diff` — knockback motion-packet diff, ported from
//! `tools/bots/kb_diff.js`.
//!
//! The JS version hand-decodes `entity_velocity` LpVec3 frames out of a raw
//! buffer because minecraft-protocol hands it bytes. Azalea already decodes the
//! packet typed, so the row is built from
//! `ClientboundSetEntityMotion { id, delta }` and `delta.to_vec3()` — the same
//! numbers the JS `decodeLp()` recovers, without the varint/long unpacking.
//!
//! Both bots tap their own clientbound stream, exactly like the JS version
//! (the victim's stream carries the knockback the server *sent*, which is what
//! this diff is about — not where the victim's client ended up).

use azalea_protocol::packets::game::ClientboundGamePacket;
use serde_json::Value;

use crate::rcon::{Rcon, setup_platform};
use crate::result::{Result as Res, round, vec3_json};
use crate::scenarios::Target;
use crate::session::Session;

/// One motion row: `{ who, eid, v: [x,y,z] }`.
fn motions_from(packets: &[std::sync::Arc<ClientboundGamePacket>], who: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for p in packets {
        if let ClientboundGamePacket::SetEntityMotion(m) = &**p {
            let v = m.delta.to_vec3();
            out.push(serde_json::json!({
                "who": who,
                "id": *m.id,
                "v": vec3_json([round(v.x, 4), round(v.y, 4), round(v.z, 4)]),
            }));
        }
    }
    out
}

fn filter_eid(rows: Vec<Value>, eid: u32) -> Vec<Value> {
    rows.into_iter()
        .filter(|r| r.get("id").and_then(Value::as_u64) == Some(eid as u64))
        .collect()
}

pub async fn run(t: &Target, attacker: &str, victim: &str) -> eyre::Result<bool> {
    let mut res = Res::new("kb-diff", &t.host, t.port);
    let mut rc =
        Rcon::connect(&t.host, t.rcon_port, &t.rcon_pass).map_err(|e| eyre::eyre!("rcon: {e}"))?;

    // ONE swarm: `Client::attack` takes an `Entity` from the shared ECS world,
    // so both bots must come from the same `join_many` call.
    let mut sessions =
        Session::join_many(&[attacker.to_owned(), victim.to_owned()], &t.host, t.port).await?;
    let mut v = sessions.pop().expect("victim session");
    let mut a = sessions.pop().expect("attacker session");

    setup_platform(&mut rc, &[attacker, victim]).map_err(|e| eyre::eyre!("rcon: {e}"))?;
    a.sleep(1000).await;
    rc.cmd("gamerule minecraft:natural_health_regeneration false")?;

    let mut rows: Vec<Value> = Vec::new();
    let heal = |rc: &mut Rcon| -> eyre::Result<()> {
        rc.cmd(&format!(
            "effect give {victim} minecraft:instant_health 1 10 true"
        ))?;
        Ok(())
    };

    // --- melee: attacker south of the victim, no sprint, full cooldown ---
    rc.cmds(&[
        &format!("clear {attacker}"),
        &format!("give {attacker} minecraft:diamond_sword 1"),
    ])?;
    a.sleep(600).await;
    a.equip_hotbar_kind(azalea_registry::builtin::ItemKind::DiamondSword);
    a.tp_and_settle(
        &mut rc,
        attacker,
        [0.5, 201.0, 0.5],
        std::time::Duration::from_secs(4),
    )
    .await?;
    v.tp_and_settle(
        &mut rc,
        victim,
        [0.5, 201.0, 3.5],
        std::time::Duration::from_secs(4),
    )
    .await?;
    a.sleep(600).await;
    heal(&mut rc)?;
    a.sleep(400).await;
    let v_eid = v
        .bot
        .entity()
        .minecraft_id()
        .map(|i| i.0 as u32)
        .unwrap_or(0);
    let hp_before_melee = rc.entity_health(victim);
    let p0 = v.position();
    v.drain_packets();
    a.look_at(v.position());
    a.sleep(200).await;
    // Resolve the victim's entity **through the attacker's own index**.
    // `Client::attack` looks the target up in the attacking client's
    // `EntityIdIndex`; the victim's `Client::entity` handle is only valid in
    // the world it was resolved from, and after a respawn/dimension change the
    // attacker's index maps the same minecraft id to a different `Entity`
    // ("tried to attack entity 110v0 which isn't in our EntityIdIndex").
    let target_ent = a
        .bot
        .entity_id_by_minecraft_id(azalea_core::entity_id::MinecraftEntityId(v_eid as i32))
        .ok()
        .flatten()
        .unwrap_or_else(|| v.entity());
    a.bot.attack(target_ent);
    a.sleep(700).await;

    let hp_after_melee = rc.entity_health(victim);
    res.metric_rounded(
        "melee_damage",
        hp_before_melee.unwrap_or(f64::NAN) - hp_after_melee.unwrap_or(f64::NAN),
        2,
    );
    let vm = filter_eid(motions_from(&v.drain_packets(), "victim"), v_eid);
    let p1 = v.position();
    // Ids are per-session; the diff compares vectors and displacement only.
    rows.push(serde_json::json!({
        "kind": "melee",
        "motions": vm.iter().filter_map(|m| m.get("v").cloned()).collect::<Vec<_>>(),
        "victim_moved": vec3_json([round(p1[0] - p0[0], 3), round(p1[1] - p0[1], 3), round(p1[2] - p0[2], 3)]),
    }));

    // --- arrow: full charge shot from 8 blocks ---
    rc.cmds(&[
        &format!("clear {attacker}"),
        &format!("give {attacker} minecraft:bow 1"),
        &format!("give {attacker} minecraft:arrow 8"),
    ])?;
    a.sleep(600).await;
    a.equip_hotbar_kind(azalea_registry::builtin::ItemKind::Bow);
    a.tp_and_settle(
        &mut rc,
        attacker,
        [0.5, 201.0, 0.5],
        std::time::Duration::from_secs(4),
    )
    .await?;
    v.tp_and_settle(
        &mut rc,
        victim,
        [0.5, 201.0, 8.5],
        std::time::Duration::from_secs(4),
    )
    .await?;
    a.sleep(600).await;
    heal(&mut rc)?;
    a.sleep(400).await;
    let v_eid = v
        .bot
        .entity()
        .minecraft_id()
        .map(|i| i.0 as u32)
        .unwrap_or(0);
    // aim at the victim's eye level, like lookAt(position.offset(0,1.4,0))
    let vp = v.position();
    a.look_at([vp[0], vp[1] + 1.4, vp[2]]);
    a.sleep(200).await;
    let p1 = v.position();
    v.drain_packets();
    let hp0 = rc.entity_health(victim);
    a.bot.start_use_item(); // draw the bow
    a.sleep(1500).await;
    // `stop_use_item` does not exist on `Client`; releasing a drawn bow is the
    // `ReleaseUseItem` player action.
    a.bot.write_packet(
        azalea_protocol::packets::game::s_player_action::ServerboundPlayerAction {
            action: azalea_protocol::packets::game::s_player_action::Action::ReleaseUseItem,
            pos: azalea_core::position::BlockPos::ZERO,
            direction: azalea_core::direction::Direction::Down,
            seq: 0,
        },
    );
    a.sleep(2000).await;
    // Damage is the ground truth that the arrow connected; the motion rows
    // alone cannot tell "missed" from "hit with no knockback".
    let hp1 = rc.entity_health(victim);
    res.metric_rounded(
        "arrow_damage",
        hp0.unwrap_or(f64::NAN) - hp1.unwrap_or(f64::NAN),
        2,
    );

    let vm = filter_eid(motions_from(&v.drain_packets(), "victim"), v_eid);
    let p2 = v.position();
    rows.push(serde_json::json!({
        "kind": "arrow",
        "motions": vm.iter().filter_map(|m| m.get("v").cloned()).collect::<Vec<_>>(),
        "victim_moved": vec3_json([round(p2[0] - p1[0], 3), round(p2[1] - p1[1], 3), round(p2[2] - p1[2], 3)]),
    }));

    // --- sprint + knockback-enchant + shield variants ---
    // Vanilla `Player.attack`: a sprinting full-strength hit adds 0.5 to the
    // knockback (`knockbackAttack`), a `knockback` enchantment adds
    // `level * 0.5` (`EnchantmentHelper` → `getKnockback`), and a blocking
    // shield deflects the damage (and takes knockback itself). Each row is the
    // victim's motion packet plus its damage, so a wrong term shows up as a
    // different vector or a different health delta.
    for (label, give, sprint, shield) in [
        ("sprint", "minecraft:diamond_sword 1", true, false),
        // `ItemEnchantments.CODEC` is a FLAT id -> level map;
        // the `{levels:{…}}` wrapper is a
        // codec error vanilla rejects. This row uses the vanilla-valid
        // spelling on BOTH servers, so it measures the knockback enchantment
        // instead of the parser (which used to accept the wrapper — fixed in
        // `crates/server/src/command/mod.rs`, see give_components.rs).
        (
            "kb_enchant",
            "minecraft:diamond_sword[minecraft:enchantments={\"minecraft:knockback\":2}] 1",
            false,
            false,
        ),
        ("shield_block", "minecraft:diamond_sword 1", false, true),
    ] {
        a.tp_and_settle(
            &mut rc,
            attacker,
            [0.5, 201.0, 0.5],
            std::time::Duration::from_secs(4),
        )
        .await?;
        v.tp_and_settle(
            &mut rc,
            victim,
            [0.5, 201.0, 2.5],
            std::time::Duration::from_secs(4),
        )
        .await?;
        rc.cmds(&[
            &format!("clear {attacker}"),
            &format!("give {attacker} {give}"),
        ])?;
        a.equip_hotbar_kind(azalea_registry::builtin::ItemKind::DiamondSword);
        if sprint {
            a.bot.sprint(azalea::SprintDirection::Forward);
        }
        a.sleep(400).await; // let the equip land before the swing
        // Reset health AND the invulnerability window before every variant:
        // without it the previous row's damage carries over (a negative
        // "damage" means the victim had been healed back).
        rc.cmds(&[
            &format!("effect give {victim} minecraft:instant_health 1 10 true"),
            &format!("clear {victim}"),
        ])?;
        if shield {
            rc.cmd(&format!("give {victim} minecraft:shield 1"))?;
            v.equip_hotbar_kind(azalea_registry::builtin::ItemKind::Shield);
            v.bot.start_use_item();
        }
        a.sleep(700).await;
        let hp0 = rc.entity_health(victim);
        let v_eid = v
            .bot
            .entity()
            .minecraft_id()
            .map(|i| i.0 as u32)
            .unwrap_or(0);
        v.drain_packets();
        let target_ent = a
            .bot
            .entity_id_by_minecraft_id(azalea_core::entity_id::MinecraftEntityId(v_eid as i32))
            .ok()
            .flatten()
            .unwrap_or_else(|| v.entity());
        if sprint {
            a.face_dir(0.0, 1.0);
        }
        a.look_at(v.position());
        a.bot.attack(target_ent);
        a.sleep(800).await;
        if sprint {
            a.bot.walk(azalea::WalkDirection::None);
        }
        let hp1 = rc.entity_health(victim);
        let vm = filter_eid(motions_from(&v.drain_packets(), "victim"), v_eid);
        res.metric_rounded(
            &format!("{label}_damage"),
            hp0.unwrap_or(f64::NAN) - hp1.unwrap_or(f64::NAN),
            2,
        );
        // Drop `id`/`who`: they are per-session and differ on every run, which
        // makes `diff-results.js` report a diff on identical vectors.
        res.metric(
            &format!("{label}_motion"),
            vm.first()
                .and_then(|m| m.get("v").cloned())
                .unwrap_or(serde_json::Value::Null),
        );
        rows.push(serde_json::json!({
            "kind": label,
            "motions": vm.iter().filter_map(|m| m.get("v").cloned()).collect::<Vec<_>>(),
        }));
        rc.cmd(&format!("clear {victim}"))?;
    }

    // kb_diff.js prints its rows without check-pass assertions; so does this,
    // and the JSON shape is what the oracle-vs-ours comparison reads.
    res.metric("rows", rows);
    v.shutdown().await;
    a.shutdown().await;
    let _ = rc.wait_gone(victim, std::time::Duration::from_secs(10));
    let _ = rc.wait_gone(attacker, std::time::Duration::from_secs(10));
    res.finish(&t.out_dir)
}
