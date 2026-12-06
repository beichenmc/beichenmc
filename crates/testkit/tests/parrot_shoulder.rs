//! Shoulder riding — `ShoulderRidingEntity.setEntityOnShoulder` and the player
//! half of it (`ShoulderRidingEntity`, `LandOnOwnersShoulderGoal`,
//! `ServerPlayer`).
//!
//! A parrot whose box intersects its owner's, after `rideCooldownCounter >
//! 100` and with the owner not flying/wet/sitting, lands on the owner's
//! shoulder: its whole entity NBT moves onto the player
//! (`ShoulderEntityLeft`, then `_Right`) and the parrot is REMOVED from the
//! world. The player's own `DATA_SHOULDER_PARROT_LEFT`/`_RIGHT` metadata
//! (ids 19/20) carries the variant for the client to draw. The parrot drops
//! back beside the player when they fall/enter water/fly/sleep — but not
//! within 20 ticks of landing.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;

const N: &str = "Shoulder";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// The `Owner` int array of the connected player's UUID.
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32)
}

/// Summon a parrot inside the player's box (the player stands at 0.5/201/0.5).
fn summon_parrot(srv: &mut TestServer, variant: i32) -> i32 {
    let owner = owner_nbt(srv);
    let before: Vec<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let out = srv.cmd(&format!(
        "summon minecraft:parrot 0.6 201.0 0.5 {{Tame:1b,Variant:{variant},Owner:{owner}}}"
    ));
    assert!(out.contains("Summoned"), "summon parrot: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:parrot")
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("parrot missing after summon"))
}

/// The latest `DATA_SHOULDER_PARROT_LEFT`/`_RIGHT` (19/20) byte the player's
/// own client saw.
fn shoulder_meta(c: &FakeClient, eid: i32, index: u8) -> Option<Option<u32>> {
    c.all::<mc_protocol::packets::play_clientbound_world::SetEntityData>()
        .into_iter()
        .filter(|p| p.id == eid)
        .flat_map(|p| p.items)
        .filter(|it| it.index == index)
        .filter_map(|it| match it.value {
            EntityDataValue::OptionalUnsignedInt(v) => Some(v),
            _ => None,
        })
        .next_back()
}

fn parrot_alive(srv: &TestServer, eid: i32) -> bool {
    srv.server.overworld().entities.iter().any(|e| e.eid == eid && !e.removed)
}

/// On-failure census for the shoulder waits: everything that decides whether
/// `LandOnOwnersShoulderGoal` can fire, plus where the parrot actually is.
///
/// The `canUse` gates (`LandOnOwnersShoulderGoal`) are the owner's
/// spectator/flying/water/powder-snow flags, the parrot's `isOrderedToSit`, and
/// `canSitOnShoulder()` = `rideCooldownCounter > 100`
/// (`ShoulderRidingEntity`). `tick` then needs the two boxes to
/// intersect, which is why the parrot's position and its distance to
/// the owner are the other half. The running goals and the navigation path say
/// whether the parrot is wandering back (the `ParrotWanderGoal` route) or stuck.
fn shoulder_census(srv: &TestServer, eid: i32) -> String {
    let mut out = String::new();
    let Some(p) = srv.server.players.players.values().find(|p| p.identity.name == N) else {
        return format!("player {N} is gone");
    };
    out.push_str(&format!(
        "owner: pos=({:.2},{:.2},{:.2}) bb={:.2}x{:.2} spectator={} flying={} feet_block={} \
         in_powder_snow={} shoulder_left={} shoulder_right={}\n",
        p.pos.x,
        p.pos.y,
        p.pos.z,
        0.6,
        1.8,
        p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        p.is_flying,
        // `LevelMobWorld::owner_view` derives `in_water` from the level at the
        // player's feet (`fluid_state(world, p.pos, 0.6)`), which is what the
        // block below shows.
        srv.server.overworld().world.block_state(mc_data::math::BlockPos::new(
            p.pos.x.floor() as i32,
            p.pos.y.floor() as i32,
            p.pos.z.floor() as i32,
        )).0,
        p.is_in_powder_snow,
        p.shoulder_entity_left.is_some(),
        p.shoulder_entity_right.is_some(),
    ));
    match srv.server.overworld().entities.iter().find(|e| e.eid == eid) {
        Some(e) => {
            let mut extra = String::new();
            if let EntData::Mob(mob) = &e.data {
                let (mw, mh) = mob.dims();
                let (w, h) = (mw as f64, mh as f64);
                let ordered_to_sit = match &mob.variant {
                    MobVariant::Parrot { sitting, .. } => *sitting,
                    _ => false,
                };
                let nav = &mob.ai.navigation;
                extra.push_str(&format!(
                    "\n  parrot: removed={} on_ground={} bb={:.2}x{:.2} ordered_to_sit={} is_leashed={} \
                     ride_cooldown={} no_action_time={}",
                    e.removed,
                    e.on_ground,
                    mw,
                    mh,
                    ordered_to_sit,
                    mob.ai.state.is_leashed,
                    mob.ai.state.ride_cooldown,
                    mob.no_action_time,
                ));
                extra.push_str(&format!(
                    "\n  nav: done={} path={}",
                    nav.is_done(),
                    match nav.path.as_ref() {
                        Some(path) => format!(
                            "{} nodes, index {}/{}, target={:?}, reached={}",
                            path.nodes.len(),
                            path.next_node_index,
                            path.nodes.len(),
                            path.target,
                            path.reached
                        ),
                        None => "none".to_string(),
                    },
                ));
                let running: Vec<String> = mob
                    .ai
                    .goals
                    .available
                    .iter()
                    .filter(|g| g.running)
                    .map(|g| format!("priority {}", g.priority))
                    .collect();
                extra.push_str(&format!(
                    "\n  goals running: [{}] of {} registered",
                    running.join(", "),
                    mob.ai.goals.available.len(),
                ));
                // The box test `tick` needs, spelled out.
                // `LevelMobWorld::owner_view` uses (0.6, 1.8) for the player box
                // (`mobs/mod.rs`, `OwnerView.bb`), so the census tests the same
                // rectangle the goal does.
                const PW: f64 = 0.6;
                const PH: f64 = 1.8;
                let intersects = e.pos.x + w / 2.0 > p.pos.x - PW / 2.0
                    && e.pos.x - w / 2.0 < p.pos.x + PW / 2.0
                    && e.pos.y + h > p.pos.y
                    && e.pos.y < p.pos.y + PH
                    && e.pos.z + w / 2.0 > p.pos.z - PW / 2.0
                    && e.pos.z - w / 2.0 < p.pos.z + PW / 2.0;
                let dx = e.pos.x - p.pos.x;
                let dy = e.pos.y - p.pos.y;
                let dz = e.pos.z - p.pos.z;
                extra.push_str(&format!(
                    "\n  boxes intersect={} distance={:.2} delta=({dx:.2},{dy:.2},{dz:.2})",
                    intersects,
                    (dx * dx + dy * dy + dz * dz).sqrt(),
                ));
            }
            out.push_str(&format!(
                "parrot eid={eid} pos=({:.2},{:.2},{:.2}){extra}\n",
                e.pos.x, e.pos.y, e.pos.z,
            ));
        }
        None => out.push_str(&format!("parrot eid={eid} is NOT in the entity store\n")),
    }
    out.push_str(&srv.mob_census(
        mc_data::math::Vec3 { x: 0.5, y: 201.0, z: 0.5 },
        16.0,
    ));
    out
}

#[test]
fn a_tamed_parrot_lands_on_the_shoulder_and_is_removed() {
    let (mut srv, mut c) = boot();
    let peid = srv.eid(N);
    let summoned_at = srv.server.core.tick_count;
    let eid = summon_parrot(&mut srv, 2);

    // The parrot is removed from the world and its NBT sits on the player.
    // `canSitOnShoulder` opens at `rideCooldownCounter > 100`
    // (`ShoulderRidingEntity`), then the parrot has to be inside the
    // owner's box while `LandOnOwnersShoulderGoal` runs. It gets there by
    // itself: vanilla's `ParrotWanderGoal` (Parrot) sends it off and
    // brings it back, and the push from the player standing in its box starts
    // that trip. The landing latency is therefore a wander lottery, not a
    // fixed cost.
    //
    // Dedicated-oracle distribution for this exact setup (vanilla 26.2, player
    // standing still at 0.5/201/0.5, parrot summoned at 0.6/201/0.5,
    // spawn_mobs false, six runs): 274, 535, 671, 813, 857 ticks — and one run
    // that had NOT landed after 1200. So 1200 was below vanilla's own tail and
    // flaked; the budget is 3000, which is ~3.5x the slowest observed landing
    // without being unbounded.
    c.until_server_diag(
        &mut srv,
        "the parrot lands on a shoulder",
        3000,
        |s| {
            let p = s.players.players.values().find(|p| p.identity.name == N).unwrap();
            p.shoulder_entity_left.is_some() || p.shoulder_entity_right.is_some()
        },
        |s| shoulder_census(s, eid),
    );
    // Landing-latency distribution (`--nocapture`): vanilla's is 274-857 ticks
    // with 1 in 6 over 1200 for this exact setup, so a run outside that band is
    // the signal that the fly path regressed again. Measured from the summon.
    eprintln!(
        "LANDED_AFTER ticks={} (from the summon; vanilla 274-857, 1 in 6 over 1200)",
        srv.server.core.tick_count - summoned_at
    );
    assert!(!parrot_alive(&srv, eid), "the parrot entity is discarded while it rides");

    let p = srv.player(N);
    let tag = p
        .shoulder_entity_left
        .clone()
        .or_else(|| p.shoulder_entity_right.clone())
        .expect("a shoulder tag");
    assert_eq!(tag.get_str("id"), Some("minecraft:parrot"), "the tag is the parrot's NBT");
    assert_eq!(
        tag.get("Variant").and_then(|t| t.as_f64()),
        Some(2.0),
        "the tag keeps the variant"
    );

    // `DATA_SHOULDER_PARROT_LEFT` (19) or `_RIGHT` (20) tells the client to draw it.
    c.sync(&mut srv, 4);
    let left = shoulder_meta(&c, peid, 19);
    let right = shoulder_meta(&c, peid, 20);
    assert!(
        left == Some(Some(2)) || right == Some(Some(2)),
        "the shoulder metadata carries variant 2 (left={left:?}, right={right:?})"
    );
}

#[test]
fn the_parrot_returns_beside_the_player_when_it_falls() {
    let (mut srv, mut c) = boot();
    let eid = summon_parrot(&mut srv, 0);
    c.until_server_diag(
        &mut srv,
        "the parrot lands",
        3000,
        |s| {
            let p = s.players.players.values().find(|p| p.identity.name == N).unwrap();
            p.shoulder_entity_left.is_some() || p.shoulder_entity_right.is_some()
        },
        |s| shoulder_census(s, eid),
    );
    assert!(!parrot_alive(&srv, eid));

    // `handleShoulderEntities` drops them on a fall > 0.5 (`ServerPlayer`),
    // but `removeEntitiesOnShoulder` waits 20 ticks past the landing.
    srv.tick_n(30);
    srv.player_mut(N).fall_distance = 1.0;
    srv.tick_n(4);

    let p = srv.player(N);
    assert!(
        p.shoulder_entity_left.is_none() && p.shoulder_entity_right.is_none(),
        "the fall drops both shoulder tags"
    );
    let respawned = srv
        .server
        .overworld()
        .entities
        .iter()
        .any(|e| e.kind.type_name() == "minecraft:parrot" && !e.removed);
    assert!(respawned, "the parrot is respawned beside the player");
    // `respawnEntityOnShoulder` places it at the player's feet + 0.7.
    let parrot = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:parrot")
        .unwrap();
    let py = srv.player(N).pos.y;
    assert!(
        (parrot.pos.y - (py + 0.7)).abs() < 0.35,
        "respawned at feet+0.7: parrot y {} player y {py}",
        parrot.pos.y
    );
    // Still a tamed parrot owned by the player.
    let EntData::Mob(mob) = &parrot.data else { panic!("parrot is a mob") };
    match &mob.variant {
        beichen_player::entity::living::MobVariant::Parrot { tame, owner, .. } => {
            assert!(*tame, "the respawned parrot stays tamed");
            assert_eq!(*owner, Some(srv.player(N).identity.uuid), "and keeps its owner");
        }
        _ => panic!("expected a parrot variant"),
    }
}

#[test]
fn the_shoulder_tags_round_trip_through_player_nbt() {
    let (mut srv, mut c) = boot();
    summon_parrot(&mut srv, 3);
    let eid_for_diag = srv.eid(N);
    c.until_server_diag(
        &mut srv,
        "the parrot lands",
        3000,
        |s| {
            let p = s.players.players.values().find(|p| p.identity.name == N).unwrap();
            p.shoulder_entity_left.is_some() || p.shoulder_entity_right.is_some()
        },
        |s| shoulder_census(s, eid_for_diag),
    );
    let eid = srv.eid(N);
    // Capture what the save wrote, then prove the loader reads it back.
    let tag = srv.player(N).shoulder_entity_left.clone();
    srv.server.save_player_data(eid);
    let dir = srv.server.overworld().world.dir.clone();
    let uuid = srv.player(N).identity.uuid;
    let pd = beichen_world::playerdata::read_player_data(&dir, &uuid);
    let saved = pd
        .root
        .get_compound("ShoulderEntityLeft")
        .cloned()
        .or_else(|| pd.root.get_compound("ShoulderEntityRight").cloned())
        .expect("the shoulder tag is in the player file");
    assert_eq!(saved.get_str("id"), Some("minecraft:parrot"));
    assert_eq!(
        saved.get("Variant").and_then(|t| t.as_f64()),
        Some(3.0),
        "the persisted tag keeps the variant"
    );
    if let Some(tag) = tag {
        assert_eq!(tag.get_str("id"), saved.get_str("id"));
    }
}

/// `Parrot.imitateNearbyMobs` (`Parrot`) runs behind a second `random.nextInt(2) == 0` roll, on
/// top of `aiStep`'s 1-in-400, so a free parrot imitates 1 tick in 800 and a shoulder parrot (`ServerPlayer`)
/// gets the same coin flip behind its 1-in-200. With an imitable mob in range, about half of the calls play a sound.
#[test]
fn imitation_is_a_coin_flip_for_a_free_parrot_and_for_the_shoulder_parrot_of_a_player() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let out = srv.cmd(&format!("summon minecraft:parrot 6.5 201.0 6.5 {{Tame:1b,NoAI:1b,Owner:{owner}}}"));
    assert!(out.contains("Summoned"), "summon parrot: {out}");
    let out = srv.cmd("summon minecraft:creeper 8.5 201.0 6.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon creeper: {out}");
    let parrot = srv.eids_of("minecraft:parrot").pop().expect("the parrot");
    let player = srv.eid(N);

    let mut free = 0;
    let mut shoulder = 0;
    const TRIES: i32 = 400;
    for _ in 0..TRIES {
        if beichen_server::gameplay::mobs::pets::imitate_nearby_mobs(&mut srv.server, parrot) {
            free += 1;
        }
        if beichen_server::gameplay::mobs::pets::imitate_nearby_mobs(&mut srv.server, player) {
            shoulder += 1;
        }
    }
    // Binomial(400, 1/2): mean 200, sigma 10. Always imitating would read 400, never imitating 0.
    assert!((120..=280).contains(&free), "a free parrot imitated {free} of {TRIES} calls, expected about half");
    assert!(
        (120..=280).contains(&shoulder),
        "a shoulder parrot's imitation played {shoulder} of {TRIES} times, expected about half"
    );
}
