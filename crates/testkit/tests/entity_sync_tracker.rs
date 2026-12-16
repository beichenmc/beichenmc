//! `ServerEntity.sendChanges` (26.3, ServerEntity) through the per-entity tracker
//! `beichen_player::entity::send_changes`: the never-resent update interval (`UpdateInterval.NEVER`,
//! UpdateInterval), the `syncPosition` snap of an entity that is never resent, and the velocity resend of a
//! fall-flying living entity (ServerEntity).

use beichen_player::entity::{send_changes, track_deltas_for, update_interval_for, TrackedEntity, NEVER_UPDATE_INTERVAL};
use beichen_world::LevelId;
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Encode;

/// One `sendChanges` pass with no rotation change and no riding; returns the ids of the packets it broadcast.
fn pass(tr: &mut TrackedEntity, pos: Vec3, delta: Vec3, on_ground: bool) -> Vec<i32> {
    let mut ids = Vec::new();
    send_changes(tr, pos, 0.0, 0.0, 0.0, on_ground, delta, None, None, false, |_, id, _| ids.push(id));
    ids
}

#[test]
fn never_updated_entity_sends_nothing_on_its_first_pass() {
    // `UpdateInterval.NEVER` never passes the periodic test (UpdateInterval), so a painting's first pass
    // sends nothing; the spawn packet carries the position. A `tick % MAX == 0` test passed on tick 0 and sent a
    // position packet there.
    let name = "minecraft:painting";
    assert_eq!(update_interval_for(name), NEVER_UPDATE_INTERVAL);
    let at = Vec3::new(1.5, 64.0, -3.25);
    let mut tr = TrackedEntity::new(7, 0, name, at, LevelId(0));
    tr.init_from_entity(at, 0.0, 0.0, 0.0, true, Vec3::default(), track_deltas_for(name));
    assert!(pass(&mut tr, at, Vec3::default(), true).is_empty());
}

#[test]
fn never_updated_entity_snaps_sync_position_to_zero() {
    // `tickCount = nextInterval(tickCount)` (ServerEntity) with `UpdateInterval.NEVER`, whose
    // `nextInterval` is 0 (UpdateInterval). The periodic snap overflowed on `Integer.MAX_VALUE`.
    let name = "minecraft:area_effect_cloud";
    let at = Vec3::new(0.0, 70.0, 0.0);
    let mut tr = TrackedEntity::new(8, 0, name, at, LevelId(0));
    tr.init_from_entity(at, 0.0, 0.0, 0.0, true, Vec3::default(), track_deltas_for(name));
    tr.sync_position = true;
    assert!(pass(&mut tr, at, Vec3::default(), true).is_empty());
    assert!(!tr.sync_position, "the pass consumes Entity.syncPosition");
    assert_eq!(tr.tick_count, 1, "the pass advances tickCount from the snapped 0");
}

#[test]
fn fall_flying_entity_resends_velocity_without_track_delta() {
    // `needsSync || trackDelta || fallFlying` gates the motion packet (ServerEntity), and the packet goes
    // out when the motion moved (ServerEntity). A zombie with `trackDelta` off sends it only while it
    // is fall-flying.
    let name = "minecraft:zombie";
    let at = Vec3::new(4.0, 65.0, 4.0);
    let moved = Vec3::new(0.25, -0.5, 0.0);
    for fly in [false, true] {
        let mut tr = TrackedEntity::new(9, 0, name, at, LevelId(0));
        tr.enable_stepped();
        tr.init_from_entity(at, 0.0, 0.0, 0.0, true, Vec3::default(), false);
        tr.fall_flying = fly;
        let ids = pass(&mut tr, at, moved, true);
        assert_eq!(ids.contains(&wp::SetEntityMotion::ID), fly, "fall_flying {fly}: velocity packet, got {ids:?}");
    }
}

#[test]
fn sync_velocity_leaves_on_a_pass_the_update_interval_skips() {
    // `if (this.entity.syncVelocity)` runs after `tickCount++` (ServerEntity), outside the update-interval
    // branch: a hit's velocity goes out on a pass the zombie's interval (3) skips, carries the current velocity, and
    // clears `Entity.syncVelocity` (Entity).
    let name = "minecraft:zombie";
    let at = Vec3::new(2.0, 66.0, 2.0);
    let mut tr = TrackedEntity::new(10, 0, name, at, LevelId(0));
    tr.init_from_entity(at, 0.0, 0.0, 0.0, true, Vec3::default(), track_deltas_for(name));
    tr.needs_sync = false;
    tr.tick_count = 1;
    assert!(!tr.update_due(), "the interval must skip this pass");
    tr.sync_velocity = true;
    let knockback = Vec3::new(0.3, 0.4, 0.0);
    let mut sent = Vec::new();
    send_changes(&mut tr, at, 0.0, 0.0, 0.0, true, knockback, None, None, false, |_, id, body| sent.push((id, body)));
    assert_eq!(sent.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![wp::SetEntityMotion::ID]);
    let mut expected = Vec::new();
    wp::SetEntityMotion { id: 10, movement: knockback }.encode(&mut expected);
    assert_eq!(sent[0].1, expected);
    assert!(!tr.sync_velocity, "the pass consumes Entity.syncVelocity");
}

/// Live server tracking boundary + visibility parity tests (OPT-11 / entity_sync).
mod live_entity_sync_parity {
    use beichen_testkit::{FakeClient, TestServer};
    use mc_data::math::BlockPos;
    use mc_protocol::packets::play_clientbound_world as wp;

    fn seen_by(srv: &TestServer, eid: i32, cid: i32) -> bool {
        srv.server.players.tracker.tracked.get(&eid).is_some_and(|t| t.seen_by.contains(&cid))
    }

    fn client_saw_add(c: &FakeClient, eid: i32) -> bool {
        c.all::<wp::AddEntity>().iter().any(|p| p.id == eid)
    }

    fn client_saw_remove(c: &FakeClient, eid: i32) -> bool {
        c.all::<wp::RemoveEntities>().iter().any(|p| p.entity_ids.contains(&eid))
    }

    /// Spawn/despawn at the exact continuous tracking-distance boundary (mob range = 80 blocks vs vd=6 -> 96
    /// blocks), stepping by 1 block across 80.0 without changing chunk centers.
    #[test]
    fn mob_pairs_and_unpairs_at_exact_tracking_distance_boundary() {
        let mut srv = TestServer::new().expect("boot");
        srv.server.core.config.view_distance = 6;
        srv.setup_platform();
        let mut viewer = FakeClient::connect(&mut srv, "RangeViewer");
        let vid = srv.player("RangeViewer").eid;
        srv.tp("RangeViewer", 0.5, 201.0, 0.5);
        srv.ensure_chunks(BlockPos::new(64, 200, 0), 2);
        // Pump client ACKs (`ChunkBatchReceived`) so chunk (4, 0) (x=64..79) is in `chunk_sender.seen`.
        viewer.sync(&mut srv, 25);

        // Arrow tracking range is 4 chunks = 64.0 blocks (inside view_distance=6 -> 96 blocks).
        // Place at x=65.5 (dist 65.0 > 64.0).
        let a_eid = srv.summon_eid("minecraft:arrow", 65.5, 201.0, 0.5, "{NoGravity:1b}");
        viewer.sync(&mut srv, 3);
        assert!(!seen_by(&srv, a_eid, vid), "65.0 blocks > 64.0 range: not paired");

        viewer.clear_journal();
        // Step viewer inside the 64.0 boundary (x=2.5 -> dist = 63.0 <= 64.0), same chunk (0,0)!
        viewer.move_to(&mut srv, 2.5, 201.0, 0.5, true);
        viewer.sync(&mut srv, 2);
        assert!(seen_by(&srv, a_eid, vid), "63.0 blocks <= 64.0 range: paired");
        assert!(client_saw_add(&viewer, a_eid), "client received AddEntity at boundary cross");

        viewer.clear_journal();
        // Step viewer back outside 64.0 (x=0.5 -> dist = 65.0 > 64.0), still same chunk (0,0)!
        viewer.move_to(&mut srv, 0.5, 201.0, 0.5, true);
        viewer.sync(&mut srv, 2);
        assert!(!seen_by(&srv, a_eid, vid), "65.0 blocks > 64.0 range: unpaired");
        assert!(client_saw_remove(&viewer, a_eid), "client received RemoveEntities at boundary cross");
    }

    /// `hideEntity` keeps an entity hidden even while the viewer moves across chunks, then re-pairs on unhide.
    #[test]
    fn hide_entity_survives_viewer_moves_and_re_pairs_on_show() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut viewer = FakeClient::connect(&mut srv, "HideViewer");
        let _subject = FakeClient::connect(&mut srv, "HideSubject");
        let vid = srv.player("HideViewer").eid;
        let sid = srv.player("HideSubject").eid;
        srv.tp("HideViewer", 0.5, 201.0, 0.5);
        srv.tp("HideSubject", 4.5, 201.0, 0.5);
        viewer.sync(&mut srv, 3);
        assert!(seen_by(&srv, sid, vid), "initially paired");

        // Hide subject from viewer.
        viewer.clear_journal();
        srv.player_mut("HideViewer").hidden_entities.insert(sid);
        srv.server.players.tracker.mark_dirty(sid);
        viewer.sync(&mut srv, 2);
        assert!(!seen_by(&srv, sid, vid), "unpaired on hide");
        assert!(client_saw_remove(&viewer, sid), "client received RemoveEntities on hide");

        // Move viewer across a chunk boundary while hidden — must stay unpaired.
        viewer.clear_journal();
        viewer.move_to(&mut srv, 17.5, 201.0, 0.5, true);
        viewer.sync(&mut srv, 3);
        assert!(!seen_by(&srv, sid, vid), "stays hidden after chunk crossing");
        assert!(!client_saw_add(&viewer, sid), "no AddEntity while hidden");

        // Show subject again and mark viewer dirty via move — re-pairs cleanly.
        srv.player_mut("HideViewer").hidden_entities.remove(&sid);
        viewer.move_to(&mut srv, 18.0, 201.0, 0.5, true);
        viewer.sync(&mut srv, 2);
        assert!(seen_by(&srv, sid, vid), "re-paired after unhide");
        assert!(client_saw_add(&viewer, sid), "client received AddEntity after unhide");
    }

    /// Long-distance teleport unpairs distant entities and re-pairs upon returning once chunks arrive.
    #[test]
    fn teleport_away_unpairs_and_teleport_back_repairs() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut viewer = FakeClient::connect(&mut srv, "TpViewer");
        let _subject = FakeClient::connect(&mut srv, "TpSubject");
        let vid = srv.player("TpViewer").eid;
        let sid = srv.player("TpSubject").eid;
        srv.tp("TpViewer", 0.5, 201.0, 0.5);
        srv.tp("TpSubject", 5.5, 201.0, 0.5);
        viewer.sync(&mut srv, 3);
        assert!(seen_by(&srv, sid, vid));

        viewer.clear_journal();
        srv.tp("TpViewer", 500.5, 201.0, 500.5);
        viewer.sync(&mut srv, 3);
        assert!(!seen_by(&srv, sid, vid), "unpaired after far teleport");
        assert!(client_saw_remove(&viewer, sid), "RemoveEntities sent after teleport");

        viewer.clear_journal();
        srv.tp("TpViewer", 1.5, 201.0, 0.5);
        viewer.sync(&mut srv, 15);
        assert!(seen_by(&srv, sid, vid), "re-paired after returning");
        assert!(client_saw_add(&viewer, sid), "AddEntity sent after returning");
    }

    /// Switching dimensions unpairs overworld entities; returning re-pairs them.
    #[test]
    fn dimension_change_unpairs_and_return_repairs() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        srv.cmd("execute in minecraft:the_nether run forceload add 0 0 15 15");
        srv.cmd("execute in minecraft:the_nether run fill 0 100 0 15 100 15 minecraft:stone");
        srv.cmd("execute in minecraft:the_nether run fill 0 101 0 15 105 15 minecraft:air");

        let mut viewer = FakeClient::connect(&mut srv, "DimViewer");
        let _subject = FakeClient::connect(&mut srv, "DimSubject");
        let vid = srv.player("DimViewer").eid;
        let sid = srv.player("DimSubject").eid;
        srv.tp("DimViewer", 0.5, 201.0, 0.5);
        srv.tp("DimSubject", 4.5, 201.0, 0.5);
        viewer.sync(&mut srv, 3);
        assert!(seen_by(&srv, sid, vid));

        // Send DimViewer to the nether.
        srv.cmd("execute in minecraft:the_nether run tp DimViewer 8.5 101.0 8.5");
        viewer.sync(&mut srv, 5);
        assert!(!seen_by(&srv, sid, vid), "viewer in nether does not track overworld subject");
        assert!(!seen_by(&srv, vid, sid), "overworld subject does not track nether viewer");

        // Return DimViewer to the overworld.
        viewer.clear_journal();
        srv.cmd("execute in minecraft:overworld run tp DimViewer 0.5 201.0 0.5");
        viewer.sync(&mut srv, 20);
        assert!(seen_by(&srv, sid, vid), "re-paired on return to overworld");
        assert!(client_saw_add(&viewer, sid), "AddEntity sent after dimension return");
    }

    /// Passenger effective range: a mounted vehicle inherits its rider's larger tracking range (`rider_range`),
    /// pairing and unpairing cleanly across teleport / distance transitions.
    #[test]
    fn mounted_passenger_and_vehicle_track_together_across_boundary() {
        let mut srv = TestServer::new().expect("boot");
        srv.server.core.config.view_distance = 10;
        srv.setup_platform();
        let mut viewer = FakeClient::connect(&mut srv, "PassViewer");
        let mut rider = FakeClient::connect(&mut srv, "PassRider");
        let vid = srv.player("PassViewer").eid;
        let rid = srv.player("PassRider").eid;
        srv.tp("PassViewer", 0.5, 201.0, 0.5);
        srv.tp("PassRider", 8.5, 201.0, 0.5);
        srv.tick_n(4);

        let boat_eid = srv.summon_eid("minecraft:oak_boat", 8.5, 201.0, 0.5, "{}");
        srv.tick_n(2);
        let mounted = beichen_server::gameplay::passengers::mount(&mut srv.server, rid, boat_eid);
        assert!(mounted, "rider mounts boat");
        srv.tick_n(2);
        let boat_eff = srv.server.players.tracker.tracked.get(&boat_eid).unwrap().effective_range();
        let rider_range = srv.server.players.tracker.tracked.get(&rid).unwrap().range;
        assert!(boat_eff >= rider_range, "boat inherits rider tracking range: {boat_eff} >= {rider_range}");

        srv.ensure_chunks(BlockPos::new(8, 200, 0), 2);
        if rider_range > 95.0 {
            viewer.move_to(&mut srv, -85.0, 201.0, 0.5, true);
            srv.tick_n(3);
            assert!(seen_by(&srv, boat_eid, vid), "boat stays paired via passenger rider_range");
            assert!(seen_by(&srv, rid, vid));
        }
        srv.tp("PassViewer", -300.0, 201.0, 0.5);
        srv.tick_n(3);
        assert!(!seen_by(&srv, boat_eid, vid));
        assert!(!seen_by(&srv, rid, vid));
        rider.move_to(&mut srv, 8.5, 201.0, 0.5, true);
        srv.tp("PassViewer", 0.5, 201.0, 0.5);
        srv.tick_n(6);
        assert!(seen_by(&srv, boat_eid, vid));
        assert!(seen_by(&srv, rid, vid));
    }

    /// Batch `dirty.len() >= 4` (`player_grid` + `entity_grid`) parity: 6 moving players + 6 arrows across
    /// multiple distance boundaries, with one hidden pair, checking exact equivalence to `can_track`.
    #[test]
    fn batch_grid_matches_exact_can_track_across_many_movers() {
        use beichen_player::entity::can_track;
        let mut srv = TestServer::new().expect("boot");
        srv.server.core.config.view_distance = 6;
        srv.setup_platform();
        srv.ensure_chunks(BlockPos::new(80, 200, 0), 2);
        let mut clients: Vec<FakeClient> = (0..6)
            .map(|i| FakeClient::connect(&mut srv, &format!("BatchP{i}")))
            .collect();
        let eids: Vec<i32> = (0..6).map(|i| srv.player(&format!("BatchP{i}")).eid).collect();
        for i in 0..6 {
            srv.tp(&format!("BatchP{i}"), (i as f64) * 24.0 + 0.5, 201.0, 0.5);
        }
        for c in &mut clients {
            c.sync(&mut srv, 20);
        }
        // Spawn 6 arrows at various distances.
        let arrows: Vec<i32> = (0..6)
            .map(|i| srv.summon_eid("minecraft:arrow", (i as f64) * 20.0 + 10.5, 201.0, 0.5, "{NoGravity:1b}"))
            .collect();
        srv.player_mut("BatchP0").hidden_entities.insert(eids[1]);

        // Move all 6 players in the same tick so `dirty.len() >= 4` AND `viewer_dirty.len() >= 4`.
        for step in 1..=5 {
            for (i, c) in clients.iter_mut().enumerate() {
                let x = (i as f64) * 24.0 + 0.5 + (step as f64) * 2.0;
                c.move_to(&mut srv, x, 201.0, 0.5, true);
            }
            for c in &mut clients {
                c.pump(&mut srv);
            }
            srv.tick_n(2);
            for c in &mut clients {
                c.pump(&mut srv);
            }

            // Assert exact `seen_by` parity against `can_track && !hides_entity` for every (subject, viewer).
            let mut subjects = eids.clone();
            subjects.extend_from_slice(&arrows);
            for &sid in &subjects {
                let tr = srv.server.players.tracker.tracked.get(&sid).expect("tracked");
                let (spos, schunk, slev, sspec, scam) = if let Some(sp) = srv.server.players.players.get(&sid) {
                    (
                        sp.pos,
                        sp.chunk_pos(),
                        sp.level,
                        sp.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                        sp.camera.is_none(),
                    )
                } else {
                    let e = srv.server.entity_of(sid).expect("entity");
                    (
                        e.pos,
                        mc_data::math::ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4),
                        tr.level,
                        false,
                        true,
                    )
                };
                let bc = beichen_player::entity::Broadcast::of(sspec, scam);
                for &vid in &eids {
                    if vid == sid {
                        assert!(!tr.seen_by.contains(&vid));
                        continue;
                    }
                    let vp = srv.server.players.players.get(&vid).expect("viewer");
                    let expected = can_track(vp, slev, spos, schunk, tr.effective_range(), bc)
                        && !vp.hides_entity(sid);
                    assert_eq!(
                        tr.seen_by.contains(&vid),
                        expected,
                        "step {step} subject={sid} viewer={vid} diverged"
                    );
                }
            }
        }
    }
}

/// End-to-end clientbound packet outcomes for independent head vs body yaw.
mod head_sync_packets {
    use beichen_player::entity::store::EntData;
    use beichen_player::pack_degrees;
    use beichen_testkit::{FakeClient, TestServer};
    use mc_protocol::packets::play_clientbound_world as wp;
    use mc_protocol::packets::play_serverbound as sb;
    use mc_protocol::Decode;

    #[test]
    fn mob_head_yaw_is_independent_in_pairing_sync_and_rotate_head() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mob = srv.summon_eid(
            "minecraft:zombie",
            4.5,
            201.0,
            0.5,
            "{NoAI:1b,PersistenceRequired:1b}",
        );
        {
            let e = srv.server.entity_of_mut(mob).expect("summoned zombie");
            e.y_rot = 30.0;
            e.x_rot = 10.0;
            let EntData::Mob(m) = &mut e.data else { panic!("zombie mob data") };
            m.ai.state.y_rot = 30.0;
            m.ai.state.y_head_rot = -70.0;
        }
        let mut viewer = FakeClient::connect(&mut srv, "HeadViewer");
        srv.tp("HeadViewer", 0.5, 201.0, 0.5);
        viewer.sync(&mut srv, 6);

        let add = viewer
            .all::<wp::AddEntity>()
            .into_iter()
            .find(|p| p.id == mob)
            .expect("mob AddEntity pairing");
        assert_eq!(add.y_rot.0, pack_degrees(30.0), "body yaw");
        assert_eq!(add.y_head_rot.0, pack_degrees(-70.0), "AddEntity must carry the AI head yaw");

        // Force a position sync with a body/head pair that differ.
        viewer.clear_journal();
        {
            let e = srv.server.entity_of_mut(mob).expect("zombie");
            e.y_rot = 60.0;
            let EntData::Mob(m) = &mut e.data else { panic!("zombie mob data") };
            m.ai.state.y_rot = 60.0;
            m.ai.state.y_head_rot = -10.0;
            let tr = srv.server.players.tracker.tracked.get_mut(&mob).expect("tracked mob");
            tr.teleport_delay = 401;
            tr.needs_sync = true;
        }
        viewer.sync(&mut srv, 6);
        let sync = viewer
            .all::<wp::EntityPositionSync>()
            .into_iter()
            .rev()
            .find(|p| p.id == mob)
            .expect("forced EntityPositionSync");
        assert_eq!(sync.y_rot, 60.0);
        assert_eq!(sync.x_rot, 10.0);
        assert_eq!(sync.y_head_rot, -10.0, "EntityPositionSync carries the AI head yaw, not body yaw");
        assert!(
            viewer.all::<wp::RotateHead>().iter().all(|p| p.entity_id != mob || p.y_head_rot.0 == pack_degrees(-10.0)),
            "no stale RotateHead may follow the position sync"
        );

        // Head-only rotation: RotateHead without another position sync.
        viewer.clear_journal();
        {
            let e = srv.server.entity_of_mut(mob).expect("zombie");
            let EntData::Mob(m) = &mut e.data else { panic!("zombie mob data") };
            m.ai.state.y_head_rot = 110.0;
        }
        viewer.sync(&mut srv, 6);
        let rh = viewer
            .all::<wp::RotateHead>()
            .into_iter()
            .rev()
            .find(|p| p.entity_id == mob)
            .expect("RotateHead for head-only turn");
        assert_eq!(rh.y_head_rot.0, pack_degrees(110.0));
        assert!(
            viewer.all::<wp::EntityPositionSync>().iter().all(|p| p.id != mob),
            "a head-only turn must not force a position sync"
        );
    }

    #[test]
    fn player_look_input_and_teleport_sync_head_and_body_yaw_to_viewers() {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut viewer = FakeClient::connect(&mut srv, "PlayerHeadViewer");
        let mut subject = FakeClient::connect(&mut srv, "HeadSubject");
        srv.tp("PlayerHeadViewer", 0.5, 201.0, 0.5);
        srv.tp("HeadSubject", 4.5, 201.0, 0.5);
        let viewer_eid = srv.eid("PlayerHeadViewer");
        let subject_eid = srv.eid("HeadSubject");
        assert!(viewer_eid != subject_eid);
        viewer.sync(&mut srv, 10);
        subject.sync(&mut srv, 3);
        assert!(
            viewer.all::<wp::AddEntity>().iter().any(|p| p.id == subject_eid),
            "viewer tracks the subject player"
        );

        // A look-only input packet rotates the player; viewers receive the body
        // rotation and then the head rotation.
        srv.player_mut("HeadSubject").on_ground = true;
        viewer.clear_journal();
        subject.send(
            sb::MovePlayerRot::ID,
            &sb::MovePlayerRot { y_rot: 45.0, x_rot: 10.0, on_ground: true, horizontal_collision: false },
        );
        subject.sync(&mut srv, 4);
        viewer.sync(&mut srv, 4);
        let packets = viewer.packets();
        let body_idx = packets.iter().position(|(id, body)| {
            if *id == wp::MoveEntityRot::ID {
                wp::MoveEntityRot::decode(&mut &body[..])
                    .ok()
                    .is_some_and(|p| p.entity_id == subject_eid && p.y_rot.0 == pack_degrees(45.0))
            } else if *id == wp::MoveEntityPosRot::ID {
                wp::MoveEntityPosRot::decode(&mut &body[..])
                    .ok()
                    .is_some_and(|p| p.entity_id == subject_eid && p.y_rot.0 == pack_degrees(45.0))
            } else {
                false
            }
        });
        let head_idx = packets.iter().position(|(id, body)| {
            *id == wp::RotateHead::ID
                && wp::RotateHead::decode(&mut &body[..])
                    .ok()
                    .is_some_and(|p| p.entity_id == subject_eid && p.y_head_rot.0 == pack_degrees(45.0))
        });
        assert!(body_idx.is_some(), "viewer received the player's body yaw packet");
        assert!(head_idx.is_some(), "viewer received the player's RotateHead");
        assert!(body_idx.unwrap() < head_idx.unwrap(), "body rotation must precede head rotation");

        // A teleport with an explicit rotation sends EntityPositionSync to viewers
        // with the player's head yaw equal to its body yaw.
        viewer.clear_journal();
        let out = srv.cmd("tp HeadSubject 6.5 201.0 4.5 135 20");
        assert!(!out.contains("No entity") && !out.contains("found"), "tp failed: {out}");
        subject.sync(&mut srv, 4);
        viewer.sync(&mut srv, 6);
        let sync = viewer
            .all::<wp::EntityPositionSync>()
            .into_iter()
            .rev()
            .find(|p| p.id == subject_eid)
            .expect("teleported player EntityPositionSync");
        assert_eq!(sync.y_rot, 135.0);
        assert_eq!(sync.x_rot, 20.0);
        assert_eq!(sync.y_head_rot, 135.0, "player head yaw follows the teleported body yaw");
    }
}
