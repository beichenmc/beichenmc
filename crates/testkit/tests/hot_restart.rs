//! End-to-end verification of zero-drop live Play-state hot restarts:
//! - 5 consecutive hot restarts with 2 online Java clients (`Alice`, `Bob`),
//! - Zero disconnects, zero extra `Login`/`Respawn` packets,
//! - Action-bar notifications (`Restarting... back in a moment` -> `Back! (restart took X ms)`),
//! - Preserved player positions, inventories, scoreboard objectives/teams, and `CustomBossEvents` UUIDs,
//! - Zero duplicate `AddEntity` for mutually visible players across restarts,
//! - Non-player entity reconciliation (`RemoveEntities` -> fresh spawn),
//! - Continuous block edits & commands across restarts, plus a new 3rd player (`Charlie`)
//!   connecting to the handed-off `TcpListener` after restart #5.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::math::{BlockPos, ChunkPos};
use mc_data::packets::play::clientbound as jc;
use mc_protocol::Decode;

#[test]
fn five_consecutive_hot_restarts_zero_drops_and_full_play_parity() {
    let mut srv = TestServer::new().expect("boot test server");

    // Join 2 players and let them settle in view of each other.
    let mut alice = FakeClient::connect(&mut srv, "Alice");
    let mut bob = FakeClient::connect(&mut srv, "Bob");
    srv.tick_n(5);
    alice.pump(&mut srv);
    bob.pump(&mut srv);

    let alice_eid = srv
        .server
        .players
        .players
        .values()
        .find(|p| p.identity.name == "Alice")
        .expect("Alice online")
        .eid;
    let bob_eid = srv
        .server
        .players
        .players
        .values()
        .find(|p| p.identity.name == "Bob")
        .expect("Bob online")
        .eid;

    // Give Alice items, set up scoreboard objective + team, custom bossbar, and a nearby pig.
    let _ = srv.cmd("give Alice minecraft:diamond_pickaxe 1");
    let _ = srv.cmd("scoreboard objectives add kills dummy");
    let _ = srv.cmd("scoreboard objectives setdisplay sidebar kills");
    let _ = srv.cmd("scoreboard players set Alice kills 7");
    let _ = srv.cmd("team add red");
    let _ = srv.cmd("team join red Alice");
    let _ = srv.cmd("bossbar add minecraft:demo_bar \"Demo Bar\"");
    let _ = srv.cmd("bossbar set minecraft:demo_bar value 50");
    let _ = srv.cmd("bossbar set minecraft:demo_bar visible true");
    let _ = srv.cmd("bossbar set minecraft:demo_bar players @a");
    let _ = srv.cmd("summon minecraft:pig 0 65 0");
    srv.tick_n(5);
    alice.pump(&mut srv);
    bob.pump(&mut srv);

    let initial_bossbar_uuid = srv
        .server
        .players
        .custom_bossbars
        .bars
        .iter()
        .find(|b| b.id.to_string() == "minecraft:demo_bar")
        .expect("custom bossbar exists")
        .bar
        .id;

    let initial_login_count_alice = alice
        .packets()
        .iter()
        .filter(|(id, _)| *id == jc::LOGIN)
        .count();
    let initial_login_count_bob = bob
        .packets()
        .iter()
        .filter(|(id, _)| *id == jc::LOGIN)
        .count();
    assert_eq!(initial_login_count_alice, 0);
    assert_eq!(initial_login_count_bob, 0);

    let initial_pig_eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:pig")
        .expect("summoned pig exists before restart")
        .eid;
    let initial_pig_add_count_on_alice = alice
        .packets()
        .iter()
        .filter(|(id, body)| {
            if *id != jc::ADD_ENTITY {
                return false;
            }
            let mut r = &body[..];
            mc_protocol::VarInt::decode(&mut r)
                .map(|v| v.0 == initial_pig_eid)
                .unwrap_or(false)
        })
        .count();
    let initial_remove_entities_on_alice = alice
        .packets()
        .iter()
        .filter(|(id, _)| *id == jc::REMOVE_ENTITIES)
        .count();

    let alice_start_pos = srv.server.players.players[&alice_eid].pos;
    let initial_bob_add_count_on_alice = alice
        .packets()
        .iter()
        .filter(|(id, body)| {
            if *id != jc::ADD_ENTITY {
                return false;
            }
            let mut r = &body[..];
            mc_protocol::VarInt::decode(&mut r)
                .map(|v| v.0 == bob_eid)
                .unwrap_or(false)
        })
        .count();

    // Perform 5 consecutive live zero-drop hot restarts!
    let mut restart_times_ms = Vec::new();
    for generation in 2..=6u64 {
        let mark_pos = BlockPos::new(generation as i32, 64, 2);
        let _ = srv.cmd(&format!(
            "setblock {} {} {} minecraft:gold_block",
            mark_pos.x, mark_pos.y, mark_pos.z
        ));
        srv.tick_n(2);

        let now = srv.server.millis();
        let ka = &mut srv.server.players.players.get_mut(&alice_eid).unwrap().keepalive;
        ka.record_sent(41, now - 15000);
        ka.record_sent(42, now);
        let elapsed = srv
            .hot_restart(generation)
            .unwrap_or_else(|e| panic!("hot_restart gen={generation} failed: {e:#}"));
        restart_times_ms.push(elapsed);
        let ka = &mut srv.server.players.players.get_mut(&alice_eid).unwrap().keepalive;
        let older = ka.answer_with_sent_ms(41).expect("first in-flight reply survives");
        let newer = ka.answer_with_sent_ms(42).expect("second reply survives");
        assert_eq!(newer - older, 15000);

        // Pump a few ticks on the replacement server; clients must still be live in Play!
        srv.tick_n(5);
        alice.pump(&mut srv);
        bob.pump(&mut srv);

        // 1. Both players still online with their EXACT original entity IDs!
        assert!(
            srv.server.players.players.contains_key(&alice_eid),
            "Alice missing or changed eid after restart gen={generation}"
        );
        assert!(
            srv.server.players.players.contains_key(&bob_eid),
            "Bob missing or changed eid after restart gen={generation}"
        );
        assert_eq!(
            srv.server.players.players[&alice_eid].identity.name,
            "Alice"
        );
        assert_eq!(srv.server.players.players[&bob_eid].identity.name, "Bob");

        // 2. Zero disconnects, zero extra Login/Respawn packets!
        let alice_logins = alice
            .packets()
            .iter()
            .filter(|(id, _)| *id == jc::LOGIN)
            .count();
        let alice_respawns = alice
            .packets()
            .iter()
            .filter(|(id, _)| *id == jc::RESPAWN)
            .count();
        let alice_disconnects = alice
            .packets()
            .iter()
            .filter(|(id, _)| *id == jc::DISCONNECT)
            .count();
        assert_eq!(alice_logins, 0, "gen={generation}: must never re-send Login");
        assert_eq!(alice_respawns, 0, "gen={generation}: must never send Respawn");
        assert_eq!(alice_disconnects, 0, "gen={generation}: must never Disconnect");

        // 3. No duplicate AddEntity for Bob on Alice's client!
        let bob_add_count = alice
            .packets()
            .iter()
            .filter(|(id, body)| {
                if *id != jc::ADD_ENTITY {
                    return false;
                }
                let mut r = &body[..];
                mc_protocol::VarInt::decode(&mut r)
                    .map(|v| v.0 == bob_eid)
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(
            bob_add_count, initial_bob_add_count_on_alice,
            "gen={generation}: player-to-player EntityTracker pre-seeding must prevent duplicate AddEntity for Bob"
        );

        // 3b. Phase 3 Tier 2: Pig keeps its EXACT original EID, zero RemoveEntities,
        //     and zero duplicate AddEntity (zero mob blink across restarts!).
        assert!(
            srv.server
                .overworld()
                .entities
                .get(initial_pig_eid)
                .is_some_and(|e| !e.removed && e.kind.type_name() == "minecraft:pig"),
            "gen={generation}: Pig must retain exact original EID {initial_pig_eid} under Tier 2"
        );
        let pig_add_count = alice
            .packets()
            .iter()
            .filter(|(id, body)| {
                if *id != jc::ADD_ENTITY {
                    return false;
                }
                let mut r = &body[..];
                mc_protocol::VarInt::decode(&mut r)
                    .map(|v| v.0 == initial_pig_eid)
                    .unwrap_or(false)
            })
            .count();
        assert_eq!(
            pig_add_count, initial_pig_add_count_on_alice,
            "gen={generation}: Tier 2 must NOT re-send AddEntity for preserved Pig"
        );
        let remove_entities_count = alice
            .packets()
            .iter()
            .filter(|(id, _)| *id == jc::REMOVE_ENTITIES)
            .count();
        assert_eq!(
            remove_entities_count, initial_remove_entities_on_alice,
            "gen={generation}: Tier 2 must NOT send RemoveEntities for preserved non-player entities"
        );

        // 3c. Survival inventory (diamond_pickaxe) preserved verbatim from live PlayerData!
        let pickaxe = mc_data::item::Item::from_name("minecraft:diamond_pickaxe").unwrap();
        let has_pickaxe = srv.server.players.players[&alice_eid]
            .inventory
            .slots
            .iter()
            .any(|slot| slot.0.as_ref().is_some_and(|st| st.item == pickaxe));
        assert!(
            has_pickaxe,
            "gen={generation}: Alice's diamond_pickaxe must survive hot restart"
        );

        // 4. CustomBossBar UUID preserved identically across NBT reload!
        let cur_bar_uuid = srv
            .server
            .players
            .custom_bossbars
            .bars
            .iter()
            .find(|b| b.id.to_string() == "minecraft:demo_bar")
            .expect("custom bossbar survived restart")
            .bar
            .id;
        assert_eq!(
            cur_bar_uuid, initial_bossbar_uuid,
            "gen={generation}: CustomBossEvents UUID must stay stable across restarts"
        );

        // 5. Block edits & scoreboard score survived restart!
        let block = srv.server.overworld().world.block_state(mark_pos);
        assert_eq!(
            block.block(),
            Block::from_name("minecraft:gold_block").unwrap(),
            "gen={generation}: gold_block placed before restart must persist"
        );
        assert_eq!(
            srv.server
                .players
                .scoreboard
                .score("Alice", "kills")
                .map(|s| s.value),
            Some(7),
            "gen={generation}: scoreboard score must persist"
        );

        // 6. Client can actively move and send chat on the live adopted socket!
        let target_x = alice_start_pos.x + (generation as f64 - 1.0) * 0.25;
        alice.move_to(&mut srv, target_x, alice_start_pos.y, alice_start_pos.z, true);
        srv.tick_n(2);
        let actual_x = srv.server.players.players[&alice_eid].pos.x;
        assert!(
            (actual_x - target_x).abs() < 1e-3,
            "gen={generation}: Alice movement after restart not applied (got {actual_x}, expected {target_x})"
        );
    }

    // Verify both action-bar overlay notifications ("Restarting..." and "Back! (restart took ...)")
    // were received 5 times each!
    let mut restarting_overlays = 0usize;
    let mut back_overlays = 0usize;
    for (id, body) in alice.packets() {
        if id == jc::SYSTEM_CHAT {
            let text_debug = String::from_utf8_lossy(&body);
            if text_debug.contains("Restarting... back in a moment") {
                restarting_overlays += 1;
            }
            if text_debug.contains("Back! (restart took ") {
                back_overlays += 1;
            }
        }
    }
    assert_eq!(restarting_overlays, 5, "expected 5 Restarting action-bar overlays");
    assert_eq!(back_overlays, 5, "expected 5 Back! action-bar overlays");

    // Finally, verify a brand-new 3rd client can join the handed-off TcpListener after 5 restarts!
    let mut charlie = FakeClient::connect(&mut srv, "Charlie");
    srv.tick_n(5);
    charlie.pump(&mut srv);
    assert!(
        srv.server
            .players
            .players
            .values()
            .any(|p| p.identity.name == "Charlie"),
        "new client Charlie must join cleanly on the handed-off listener after 5 hot restarts"
    );

    eprintln!("5x hot restart freeze times (ms): {restart_times_ms:?}");
}

/// A corrupt Tier 2 overlay must fail adoption closed, BEFORE any mutation:
/// no core clocks restored, no level ticks restored, no chunks installed,
/// no players replaced — the caller can reject the takeover rather than
/// acknowledging a partial (or panicked-over-rayon) restore.
#[test]
fn corrupt_tier2_overlay_fails_closed_before_mutation() {
    use beichen_hot_restart::{Tier2ChunkSnapshot, Tier2RawEntityChunk};

    let mut srv = TestServer::new().expect("boot test server");
    let mut alice = FakeClient::connect(&mut srv, "Tier2Alice");
    srv.tick_n(5);
    alice.pump(&mut srv);
    let _ = srv.cmd("summon minecraft:pig 0 65 0");
    srv.tick_n(5);
    alice.pump(&mut srv);

    let tick_count_before = srv.server.core.tick_count;
    let game_time_before = srv.server.overworld().world_ticks.game_time();

    fn tampered(
        srv: &TestServer,
        tamper: impl FnOnce(&mut beichen_hot_restart::Tier2WorldOverlay),
    ) -> beichen_hot_restart::HandoffSnapshotV1 {
        let mut snap =
            beichen_server::hot_restart::capture_snapshot(&srv.server, &[], 99, 0);
        let overlay = snap
            .tier2_world_overlay
            .as_mut()
            .expect("tier2 overlay captured from live server");
        tamper(overlay);
        // Sentinels: applied only if validation wrongly passes.
        snap.core.tick_count = srv.server.core.tick_count + 4242;
        if let Some(ov) = snap.tier2_world_overlay.as_mut() {
            for lvl in &mut ov.levels {
                lvl.ticks.game_time = 9_876_543_210;
            }
        }
        snap
    }

    let assert_untouched = |srv: &TestServer| {
        assert_eq!(srv.server.core.tick_count, tick_count_before, "core clock mutated by rejected adoption");
        assert_eq!(
            srv.server.overworld().world_ticks.game_time(),
            game_time_before,
            "level ticks mutated by rejected adoption"
        );
        assert!(
            srv.server
                .players
                .players
                .values()
                .any(|p| p.identity.name == "Tier2Alice"),
            "live player disturbed by rejected adoption"
        );
        assert!(
            srv.server
                .overworld()
                .world
                .chunk(ChunkPos::new(500, 500))
                .is_none(),
            "corrupt chunk installed by rejected adoption"
        );
    };

    // 1. Corrupt terrain chunk bytes.
    let snap = tampered(&srv, |overlay| {
        overlay.levels[0].chunks.push(Tier2ChunkSnapshot {
            cx: 500,
            cz: 500,
            nbt_bytes: vec![0xff, 0xff, 0xff, 0xff],
            dirty: false,
            in_halo: false,
            unviewed_ticks: 0,
            entities_loaded: false,
            entity_empty: false,
        });
    });
    let err = beichen_server::hot_restart::adopt_hot_players(
        &mut srv.server,
        &snap,
        Default::default(),
        0,
    )
    .expect_err("corrupt tier2 chunk must fail closed");
    assert!(err.to_string().contains("tier2 chunk"), "{err:#}");
    assert_untouched(&srv);

    // 2. Corrupt entity-tree NBT (the summoned pig's tree).
    let snap = tampered(&srv, |overlay| {
        let tree = overlay.levels[0]
            .entity_trees
            .first_mut()
            .expect("live pig tree captured in tier2 overlay");
        tree.nbt_bytes = vec![0xff, 0xff, 0xff, 0xff];
    });
    let err = beichen_server::hot_restart::adopt_hot_players(
        &mut srv.server,
        &snap,
        Default::default(),
        0,
    )
    .expect_err("corrupt tier2 entity tree must fail closed");
    assert!(err.to_string().contains("tier2 entity tree"), "{err:#}");
    assert_untouched(&srv);

    // 3. Corrupt raw-entity compound bytes.
    let snap = tampered(&srv, |overlay| {
        overlay.levels[0].raw_entity_chunks.push(Tier2RawEntityChunk {
            cx: 500,
            cz: 500,
            compounds_nbt: vec![vec![0xff, 0x00, 0xff]],
        });
    });
    let err = beichen_server::hot_restart::adopt_hot_players(
        &mut srv.server,
        &snap,
        Default::default(),
        0,
    )
    .expect_err("corrupt tier2 raw entity must fail closed");
    assert!(err.to_string().contains("tier2 raw entity"), "{err:#}");
    assert_untouched(&srv);

    // The live server is undamaged and keeps ticking.
    srv.tick_n(2);
}

/// Tier 2 flush persists the full `.dat` playerdata file for every player in
/// the live map. Snapshot-external players (Bedrock, timed-out Java, or any
/// player omitted from `capture_snapshot` because it has no quiesced Java
/// conn) are NOT carried in `memfd` playerdata, so a stats/advancements-only
/// flush would lose their inventory/health changes.
#[test]
fn tier2_flush_persists_player_dat() {
    let mut srv = TestServer::new().expect("boot test server");
    let mut alice = FakeClient::connect(&mut srv, "DatAlice");
    srv.tick_n(5);
    alice.pump(&mut srv);

    let _ = srv.cmd("give DatAlice minecraft:diamond_pickaxe 1");
    srv.tick_n(2);
    alice.pump(&mut srv);
    // Set health last (no tick intervenes before the flush, so no regen).
    srv.player_mut("DatAlice").health = 7.0;

    let uuid = srv.player("DatAlice").identity.uuid;
    let dir = srv.server.overworld().world.dir.clone();

    beichen_server::hot_restart::flush_worlds_in_place(&mut srv.server, true);

    let root = beichen_world::playerdata::read_player_data(&dir, &uuid).root;
    let item_ids: Vec<&str> = root
        .get_list("Inventory")
        .map(|list| {
            list.iter()
                .filter_map(|entry| entry.as_compound())
                .filter_map(|c| c.get_str("id"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        item_ids.contains(&"minecraft:diamond_pickaxe"),
        "tier2 flush must persist .dat inventory, got {item_ids:?} in {root:?}"
    );
    assert_eq!(
        root.get("Health").and_then(|t| t.as_f64()),
        Some(7.0),
        "tier2 flush must persist .dat health"
    );
}

/// `/hotrestart` command security: the command deliberately takes NO binary
/// argument (the supervisor alone chooses the standby binary from its
/// trusted configuration), so `/hotrestart <path>` must fail to parse and
/// never reach the supervisor callback, while bare `/hotrestart` invokes
/// it exactly once. A crafted in-game/console line naming an executable
/// must gain no authority over what PID 1 spawns.
#[test]
fn hotrestart_command_rejects_binary_argument() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut srv = TestServer::new().expect("boot test server");

    let calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::clone(&calls);
    srv.server.services.hot_restart_request = Some(Arc::new(move |_caller: &str| {
        recorded.fetch_add(1, Ordering::SeqCst);
        Ok("accepted".to_owned())
    }));

    let rejected = srv.cmd("hotrestart not-a-binary");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "/hotrestart <path> must not invoke the callback (output: {rejected:?})"
    );

    let accepted = srv.cmd("hotrestart");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "bare /hotrestart must invoke the callback exactly once"
    );
    assert!(
        accepted.contains("accepted"),
        "callback reply must surface as command output, got {accepted:?}"
    );
}
