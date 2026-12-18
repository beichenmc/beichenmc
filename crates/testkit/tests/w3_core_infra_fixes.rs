//! End-to-end regression tests for Wave 3 Slice 3 core infrastructure fixes:
//! - C8: `SpawnReq::Hologram` spawns a billboard `TextDisplay` with persisted
//!   `custom_name` / `custom_name_visible`, and renaming via `write_custom_name`
//!   updates `DisplayKind::Text.text` + queues `DATA_TEXT_ID` (slot 23).
//! - C12: Virtual PvP bots (`p.is_bot`) are excluded from plugin-facing online
//!   player lists (`online_players` and `player_infos`), while direct lookup by
//!   UUID/name still resolves them.
//! - M1-bridge: Restoring schematic/snapshot arena entities forces
//!   `PersistenceRequired = true` on spawned mobs so pre-warmed CoW arena mobs
//!   never despawn while waiting for a player.

use beichen_player::entity::store::{DisplayKind, EntData, EntityKind};
use beichen_server::plugins::api::entity::write_custom_name;
use beichen_server::plugins::api::{Api, SpawnReq};
use beichen_server::plugins::ctx::PluginState;
use beichen_world::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::text::Text;

#[test]
fn c8_hologram_spawns_billboard_text_display_and_updates_slot_23_on_rename() {
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot");
    srv.setup_platform();
    let mut state = PluginState::load(
        srv.server.core.config.world_dir.join("w3-c8-test"),
        srv.server.core.config.rng_seed,
    );

    let initial = Text::literal("Explodes in 30s");
    let updated = Text::literal("Explodes in 29s");
    let pos = Vec3::new(0.5, 202.5, 0.5);

    let eid = {
        let mut api = Api::new(&mut srv.server, &mut state, "test-plugin");
        let outcome = api.spawn_at(
            LevelId::OVERWORLD,
            SpawnReq::Hologram {
                pos,
                name: initial.clone(),
            },
        );
        assert!(outcome.spawned);
        outcome.eid.expect("hologram entity id")
    };

    {
        let e = srv.server.entity_of(eid).expect("hologram exists");
        assert_eq!(e.kind, EntityKind::TextDisplay);
        assert_eq!(e.custom_name.as_deref(), Some(&initial));
        assert!(e.custom_name_visible);
        match &e.data {
            EntData::Display { kind, billboard, .. } => {
                assert_eq!(*billboard, 3, "hologram must use Center billboard (3)");
                match &**kind {
                    DisplayKind::Text { text, .. } => {
                        assert_eq!(text.as_ref(), Some(&initial));
                    }
                    other => panic!("expected Text display, got {other:?}"),
                }
            }
            _ => panic!("expected Display entity, got {:?}", e.kind),
        }
        assert_eq!(
            e.meta_value_at(15),
            Some(EntityDataValue::Byte(3)),
            "billboard slot 15 must be Center (3)"
        );
        assert_eq!(
            e.meta_value_at(23),
            Some(EntityDataValue::Component(Box::new(initial.clone()))),
            "DATA_TEXT_ID slot 23 must hold initial hologram text for late trackers"
        );
        assert_eq!(
            e.meta_value_at(2),
            Some(EntityDataValue::OptionalComponent(Some(Box::new(initial)))),
        );
        assert_eq!(e.meta_value_at(3), Some(EntityDataValue::Boolean(true)));
    }

    // Rename like a 1-second countdown tick; live viewers get slot 23 and late
    // trackers read the updated `DisplayKind::Text.text` + `custom_name`.
    {
        let e = srv.server.entity_of_mut(eid).expect("hologram exists");
        e.meta_dirty.clear();
        write_custom_name(e, Some(updated.clone()));
        assert_eq!(e.custom_name.as_deref(), Some(&updated));
        assert!(
            e.meta_dirty.iter().any(|item| item.index == 23
                && item.value == EntityDataValue::Component(Box::new(updated.clone()))),
            "slot 23 dirty metadata must be queued for live viewers: {:?}",
            e.meta_dirty
        );
        assert_eq!(
            e.meta_value_at(23),
            Some(EntityDataValue::Component(Box::new(updated.clone())))
        );
    }
}

#[test]
fn c12_virtual_bots_are_filtered_from_plugin_online_player_lists() {
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot");
    srv.setup_platform();
    let mut state = PluginState::load(
        srv.server.core.config.world_dir.join("w3-c12-test"),
        srv.server.core.config.rng_seed,
    );

    let mut human = FakeClient::connect(&mut srv, "RealPlayer");
    human.sync(&mut srv, 2);
    let human_eid = srv.eid("RealPlayer");
    let human_uuid = srv.server.players.players[&human_eid].identity.uuid;

    let (bot_eid, bot_uuid) = beichen_server::bot::spawn_bot(
        &mut srv.server,
        "BotDuelist".to_string(),
        None,
        None,
        None,
        LevelId::OVERWORLD,
        Vec3::new(3.5, 201.0, 3.5),
        0.0,
        0.0,
    )
    .expect("virtual bot spawned");
    assert!(srv.server.players.players[&bot_eid].is_bot);

    let api = Api::new(&mut srv.server, &mut state, "test-plugin");
    let r = api.r();

    let snaps = r.online_players();
    assert_eq!(snaps.len(), 1, "only real players belong in online_players()");
    assert_eq!(snaps[0].uuid, human_uuid);
    assert_eq!(snaps[0].name, "RealPlayer");

    let infos = r.player_infos();
    assert_eq!(infos.len(), 1, "only real players belong in player_infos()");
    assert_eq!(infos[0].name, "RealPlayer");

    // Explicit lookup by UUID/name still resolves the bot for bot-aware callers.
    let direct = r
        .player_info_by_any(&bot_uuid.to_string())
        .expect("direct lookup by bot uuid still resolves");
    assert_eq!(direct.eid, bot_eid);
    assert_eq!(direct.name, "BotDuelist");
}

#[test]
fn m1_bridge_arena_restore_forces_persistence_required_on_restored_mobs() {
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot");
    srv.setup_platform();
    let mut state = PluginState::load(
        srv.server.core.config.world_dir.join("w3-m1-test"),
        srv.server.core.config.rng_seed,
    );

    // Summon a piglin_brute whose PersistenceRequired is explicitly false
    // (mirroring a schematic-baked mob without PersistenceRequired: 1b).
    let src_eid = srv
        .server
        .summon_mob_with_reason(
            LevelId::OVERWORLD,
            "minecraft:piglin_brute",
            Vec3::new(4.5, 201.0, 4.5),
            "custom",
        )
        .expect("piglin_brute summoned");
    {
        let e = srv.server.entity_of_mut(src_eid).expect("src mob");
        let EntData::Mob(mob) = &mut e.data else {
            panic!("expected mob");
        };
        mob.persistence_required = false;
    }

    let snap_id = {
        let mut api = Api::new(&mut srv.server, &mut state, "test-plugin");
        api.snapshot_region(
            "minecraft:overworld",
            BlockPos::new(0, 198, 0),
            BlockPos::new(15, 210, 15),
            true,
        )
        .expect("snapshot region")
    };

    // Restore into the same chunk with clear_entities=true, spawn_entities=true.
    let (_report, cleared, spawned) = {
        let mut api = Api::new(&mut srv.server, &mut state, "test-plugin");
        api.restore_snapshot("minecraft:overworld", snap_id, 0, 0, true, true, false)
            .expect("restore snapshot")
    };
    assert_eq!(cleared, 1, "original non-persistent mob was cleared");
    assert_eq!(spawned, 1, "blueprint mob was re-spawned");

    let restored_mobs: Vec<_> = srv
        .server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(&e.data, EntData::Mob(_)))
        .collect();
    assert_eq!(restored_mobs.len(), 1);
    let EntData::Mob(mob) = &restored_mobs[0].data else {
        unreachable!();
    };
    assert!(
        mob.persistence_required,
        "restored schematic/snapshot arena mobs must have persistence_required = true"
    );
}
