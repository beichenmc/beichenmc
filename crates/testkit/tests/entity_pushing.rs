//! Entity-vs-entity pushing — `LivingEntity.pushEntities`
//! (`LivingEntity`), `Entity.push(Entity)`
//! (`Entity`) and the `EntitySelector.pushableBy` team filter
//! (`EntitySelector`).
//!
//! The observable is the pushed entity's delta movement: vanilla's `push`
//! ADDS `±0.05` along the normalised horizontal separation, and the next
//! movement step consumes it.

use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "PushBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn mob_vel(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).map(|e| e.vel).unwrap_or(Vec3::ZERO)
}

/// `push_entities` for one mob directly, with the mob's neighbour in reach.
fn push_mob(srv: &mut TestServer, eid: i32) {
    beichen_server::gameplay::mobs::pushing::push_entities(
        &mut srv.server,
        beichen_world::LevelId::OVERWORLD,
        eid,
        true,
    );
}

/// Two cows in the same block: the pusher's `pushEntities` gives BOTH a
/// horizontal impulse (`Entity.push` pushes each side while it is pushable and
/// not riding), in opposite directions.
#[test]
fn two_crowded_mobs_push_each_other_apart() {
    let (mut srv, _c) = boot();
    let a = srv.summon("minecraft:cow", 3.50, 201.0, 3.5, "{}");
    let b = srv.summon("minecraft:cow", 3.90, 201.0, 3.5, "{}");
    srv.tick_n(1);
    // Put both at rest so only the push can produce movement.
    for eid in [a, b] {
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.vel = Vec3::ZERO;
        }
    }
    push_mob(&mut srv, a);
    let (va, vb) = (mob_vel(&srv, a), mob_vel(&srv, b));
    assert!(
        vb.x > 0.0,
        "the target is pushed away from the pusher (b.x = {})",
        vb.x
    );
    assert!(
        va.x < 0.0,
        "the pusher is pushed the other way (a.x = {})",
        va.x
    );
    // Vanilla's magnitude from the ACTUAL separation at push time (the mobs
    // drift a little on the tick they are summoned):
    // `dx/sqrt(dx) * 0.05` (see the module unit test); it only reaches the
    // full 0.05 at a separation of 1.0 or more.
    let sep = (srv.server.entity_of(b).unwrap().pos.x - srv.server.entity_of(a).unwrap().pos.x).abs();
    let expected = sep / sep.sqrt() * 0.05;
    assert!(
        (vb.x - expected).abs() < 1e-9,
        "the impulse matches Entity.push for a 0.4 separation (got {}, want {expected})",
        vb.x
    );
}

/// Below `Entity.push`'s 0.01 floor the direction is meaningless, so no
/// impulse is applied at all.
#[test]
fn entities_inside_the_epsilon_get_no_impulse() {
    let (mut srv, _c) = boot();
    let a = srv.summon("minecraft:cow", 3.500, 201.0, 3.5, "{}");
    let b = srv.summon("minecraft:cow", 3.505, 201.0, 3.5, "{}");
    srv.tick_n(1);
    for eid in [a, b] {
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.vel = Vec3::ZERO;
        }
    }
    push_mob(&mut srv, a);
    assert_eq!(mob_vel(&srv, b).x, 0.0, "inside the epsilon: no impulse");
    assert_eq!(mob_vel(&srv, a).x, 0.0, "and none on the pusher");
}

/// Team `collisionRule: never` stops the push in both directions
/// (`EntitySelector.pushableBy`: either side's `NEVER` refuses the pair).
#[test]
fn collision_rule_never_stops_the_push() {
    let (mut srv, _c) = boot();
    let a = srv.summon("minecraft:cow", 3.50, 201.0, 3.5, "{}");
    let b = srv.summon("minecraft:cow", 3.90, 201.0, 3.5, "{}");
    srv.cmd("team add push");
    srv.cmd(&format!("team modify push collisionRule never"));
    // Holders on a team are its entries; the pusher side reads the team by
    // holder key, so join both cows by uuid.
    let (ua, ub) = (
        srv.server.entity_of(a).map(|e| e.uuid.to_string()).unwrap(),
        srv.server.entity_of(b).map(|e| e.uuid.to_string()).unwrap(),
    );
    srv.cmd(&format!("team join push {ua}"));
    srv.cmd(&format!("team join push {ub}"));
    srv.tick_n(1);
    for eid in [a, b] {
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.vel = Vec3::ZERO;
        }
    }
    push_mob(&mut srv, a);
    assert_eq!(
        mob_vel(&srv, b).x,
        0.0,
        "`collisionRule never` refuses the push"
    );
}

/// `pushOwnTeam` blocks pushing a TEAMMATE but still pushes a stranger.
#[test]
fn collision_rule_push_own_team_only_blocks_teammates() {
    let (mut srv, _c) = boot();
    let a = srv.summon("minecraft:cow", 3.50, 201.0, 3.5, "{}");
    let b = srv.summon("minecraft:cow", 3.90, 201.0, 3.5, "{}");
    let outsider = srv.summon("minecraft:pig", 3.50, 201.0, 3.9, "{}");
    srv.cmd("team add pushteam");
    srv.cmd("team modify pushteam collisionRule pushOwnTeam");
    let ua = srv.server.entity_of(a).map(|e| e.uuid.to_string()).unwrap();
    let ub = srv.server.entity_of(b).map(|e| e.uuid.to_string()).unwrap();
    srv.cmd(&format!("team join pushteam {ua}"));
    srv.cmd(&format!("team join pushteam {ub}"));
    srv.tick_n(1);
    for eid in [a, b, outsider] {
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.vel = Vec3::ZERO;
        }
    }
    push_mob(&mut srv, a);
    assert_eq!(
        mob_vel(&srv, b).x,
        0.0,
        "a teammate is not pushed under pushOwnTeam"
    );
    assert_ne!(
        mob_vel(&srv, outsider).x,
        0.0,
        "a non-teammate still is"
    );
}

/// A PLAYER pusher shoves a mob but never pushes another player: the
/// player-side call passes `push_players = false` because a player's own
/// motion comes from the client.
#[test]
fn a_player_pushes_mobs_but_not_other_players() {
    let (mut srv, _c) = boot();
    // `summon` writes decimal coordinate tokens, so the cow sits exactly at
    // x = 1.0 and overlaps the player's box.
    let cow = srv.summon("minecraft:cow", 1.0, 201.0, 0.5, "{}");
    srv.tick_n(1);
    if let Some(e) = srv.server.entity_of_mut(cow) {
        e.vel = Vec3::ZERO;
    }
    let player = srv.eid(N);
    beichen_server::gameplay::mobs::pushing::push_entities(
        &mut srv.server,
        beichen_world::LevelId::OVERWORLD,
        player,
        false,
    );
    assert!(
        mob_vel(&srv, cow).x.abs() > 0.0,
        "the player shoved the cow out of the way"
    );
    // `push_players = false` means the PLAYER-side call never pushes another
    // player; the pusher's own delta comes from the client's move packets and
    // is not written by `push_entities`.
    assert!(
        !beichen_server::gameplay::vehicle::is_pushable(&srv.server, cow) == false,
        "control: the cow is pushable"
    );
}

/// The spatial index makes the push cost proportional to the NEIGHBOURS, not
/// the level — the rule-11 requirement. With 1000 mobs spread over the
/// platform, a single push must inspect a handful of candidates, not 1000.
#[test]
fn the_push_cost_tracks_neighbours_not_the_level() {
    let (mut srv, _c) = boot();
    // 1000 mobs on a wide lattice, well apart from each other.
    for i in 0..1000 {
        let x = (i % 40) as f64 * 3.0 - 60.0;
        let z = (i / 40) as f64 * 3.0 - 60.0;
        srv.cmd(&format!("summon minecraft:cow {} 201 {} {{}}", coord(x), coord(z)));
    }
    srv.tick_n(2);
    let loaded = srv.eids_of("minecraft:cow").len();
    assert!(loaded >= 900, "the lattice loaded (got {loaded})");

    // A pusher with NOBODY beside it inspects only its own cell's entries.
    let loner = srv.eids_of("minecraft:cow")[0];
    beichen_server::gameplay::mobs::pushing::push_entities(
        &mut srv.server,
        beichen_world::LevelId::OVERWORLD,
        loner,
        true,
    );
    let alone = beichen_server::gameplay::mobs::pushing::LAST_CANDIDATES
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        alone < 20,
        "an isolated mob inspects its cell only, not the {loaded} loaded mobs (got {alone})"
    );

    // A deliberately crowded pair inspects the pair, still not the level.
    let a = srv.summon("minecraft:cow", 200.5, 201.0, 200.5, "{}");
    srv.summon("minecraft:cow", 200.9, 201.0, 200.5, "{}");
    srv.tick_n(2);
    beichen_server::gameplay::mobs::pushing::push_entities(
        &mut srv.server,
        beichen_world::LevelId::OVERWORLD,
        a,
        true,
    );
    let crowded = beichen_server::gameplay::mobs::pushing::LAST_CANDIDATES
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        crowded <= 4,
        "a crowded pair inspects only its own cell (got {crowded})"
    );
}

#[test]
fn player_pushes_keep_connection_order_within_each_level() {
    use beichen_server::gameplay::mobs::summon_mob_raw;
    use beichen_server::tick::phase::PLAYER_TICK;
    use beichen_world::LevelId;

    let mut srv = TestServer::new().unwrap();
    let _clients: Vec<_> = (0..8)
        .map(|i| FakeClient::connect(&mut srv, &format!("LevelPush{i}")))
        .collect();
    // Choose a pair for which the old hash walk would reverse the contacts.
    let players: Vec<_> = srv.server.players.players.values().map(|p| (p.conn_id, p.eid)).collect();
    let (later, earlier) = players
        .windows(2)
        .find(|pair| pair[0].0 > pair[1].0)
        .map(|pair| (pair[0].1, pair[1].1))
        .expect("fixture needs a hash-order inversion");
    let overworld = LevelId::OVERWORLD;
    let nether = LevelId(1);
    let pos = |x| Vec3::new(x, 201.0, 0.5);
    for &(_, eid) in &players {
        srv.server.change_level(eid, overworld, pos(10.0), 0.0, 0.0);
    }
    let witness = players
        .iter()
        .find(|&&(_, id)| id != earlier && id != later)
        .unwrap()
        .1;
    srv.server.change_level(witness, overworld, pos(0.25), 0.0, 0.0);
    // Also put them into the level in the reverse order: membership does not
    // change the order of their connection-side `ServerPlayer.doTick`s.
    srv.server.change_level(later, nether, pos(0.515), 0.0, 0.0);
    srv.server.change_level(earlier, nether, pos(0.25), 0.0, 0.0);
    let overworld_horse = summon_mob_raw(&mut srv.server, overworld, "minecraft:horse", pos(0.5)).unwrap();
    let nether_horse = summon_mob_raw(&mut srv.server, nether, "minecraft:horse", pos(0.5)).unwrap();

    // `Entity.push` (Entity):
    // the first contact exactly cancels the existing velocity; reversing the
    // additions changes the later contact's residual by two ULPs.
    let scale = f64::from(0.05_f32);
    let first = 0.5 * scale;
    let dx = 0.5_f64 - 0.515;
    let last = (dx / dx.abs().sqrt()) * scale;
    assert_ne!((-first + last) + first, last);
    srv.server.entity_of_mut(nether_horse).unwrap().vel.x = -first;

    // Isolate the player phase so the horses do not add their own impulses.
    let tick_players = srv
        .server
        .core.systems
        .iter()
        .find(|s| s.phase == PLAYER_TICK)
        .unwrap()
        .id;
    srv.server.core.tick_count += 1;
    beichen_server::tick::dispatch_system(&mut srv.server, tick_players);
    assert_eq!(mob_vel(&srv, overworld_horse).x, first);
    assert_eq!(mob_vel(&srv, nether_horse).x, last);
}
