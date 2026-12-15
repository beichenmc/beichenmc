//! `/spreadplayers` on the live server (vanilla `SpreadPlayersCommand`, 26.2): players and mobs are
//! spread over the centred square to `spreadDistance` apart, teleported onto the first solid block below the
//! height limit (`getSpawnY`), with `respectTeams` sharing one spot per team key, and the feedback quotes the
//! count, the centre and the average distance. The randomness is seeded per command as in vanilla
//! (`ThreadLocalRandom`), so these tests assert the invariants of every outcome, not the positions.

use beichen_testkit::{FakeClient, TestServer};

const A: &str = "SprA";
const B: &str = "SprB";

/// Two players on the bot platform (bedrock 199, stone 200): the first solid block with two air blocks above
/// is the stone at y=200, so a spread target stands at y=201.
fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);
    let mut b = FakeClient::connect(&mut srv, B);
    b.sync(&mut srv, 3);
    a.sync(&mut srv, 3);
    (srv, a, b)
}

fn pos(srv: &TestServer, name: &str) -> (f64, f64, f64) {
    let p = srv.player(name).pos;
    (p.x, p.y, p.z)
}

/// The `average distance of <d> block(s) apart` figure of a success line.
fn average_of(line: &str) -> f64 {
    let rest = line.split("average distance of ").nth(1).expect("average distance clause");
    rest.strip_suffix(" block(s) apart").expect("block(s) apart suffix").parse().expect("numeric average")
}

#[test]
fn players_are_spread_apart_inside_the_square_on_the_ground() {
    let (mut srv, _a, _b) = boot();

    // Centre (0,0), spreadDistance 6, maxRange 12: the square is [-12, 12] on both axes, inside the platform.
    let out = srv.cmd("spreadplayers 0 0 6 12 false @a");
    assert!(out.starts_with("Spread 2 entity/entities around 0.5, 0.5 with an average distance of "), "{out}");
    // Two entities: each one's closest neighbour is the other, so the average is their distance, which the spread
    // leaves at least `spreadDistance` apart (SpreadPlayersCommand).
    assert!(average_of(&out) >= 5.99, "{out}");

    let (ax, ay, az) = pos(&srv, A);
    let (bx, by, bz) = pos(&srv, B);
    for (x, y, z) in [(ax, ay, az), (bx, by, bz)] {
        // `teleportTo(Mth.floor(x) + 0.5, getSpawnY, Mth.floor(z) + 0.5)`: the stone top at 200 gives y=201.
        assert_eq!(y, 201.0, "spawn height on the platform");
        assert!(x.abs() <= 12.5 && z.abs() <= 12.5, "({x}, {z}) left the square");
        assert!(x - x.floor() == 0.5 && z - z.floor() == 0.5, "block-centred ({x}, {z})");
    }
    // The floored centres are at most ~1.42 blocks from the spread positions, so they stay ~4.5 apart.
    let apart = ((ax - bx).powi(2) + (az - bz).powi(2)).sqrt();
    assert!(apart >= 4.5, "players {apart} apart");
}

#[test]
fn respect_teams_puts_team_less_players_on_one_shared_spot() {
    let (mut srv, _a, _b) = boot();

    // Neither player is on a team: `getNumberOfTeams` is 1 (the null team), so one position serves both.
    // Each `closest` stays `Double.MAX_VALUE` (no other position), the sum overflows to Infinity, and the
    // average is Infinity: `%.2f` prints it as "Infinity" (SpreadPlayersCommand).
    let out = srv.cmd("spreadplayers 0 0 6 12 true @a");
    assert_eq!(out, "Spread 1 team(s) around 0.5, 0.5 with an average distance of Infinity block(s) apart");
    assert_eq!(pos(&srv, A), pos(&srv, B), "one shared spot");
    assert_eq!(pos(&srv, A).1, 201.0);
}

#[test]
fn under_limits_the_height_and_bad_targets_fail_with_the_vanilla_text() {
    let (mut srv, _a, _b) = boot();

    // `under <maxHeight>`: the scan starts at maxHeight + 1, so the target lands at or below the limit.
    let out = srv.cmd("spreadplayers 0 0 6 12 under 50 false @a");
    assert!(out.starts_with("Spread 2 entity/entities around 0.5, 0.5 with an average distance of "), "{out}");
    assert!(pos(&srv, A).1 <= 51.0 && pos(&srv, B).1 <= 51.0, "maxHeight bounds the spawn height");

    assert_eq!(
        srv.cmd("spreadplayers 0 0 6 12 under -100 false @a"),
        "Invalid maxHeight '-100'; expected higher than world minimum -64"
    );
    // `EntityArgument.getEntities` on a name nobody has (EntityArgument).
    assert_eq!(srv.cmd("spreadplayers 0 0 6 12 false Nobody"), "No entity was found");
    assert_eq!(srv.cmd("spreadplayers 0 0 6 12 false @a[tag=NoSuchTag]"), "No entity was found");
}

#[test]
fn mobs_are_teleported_onto_the_ground_too() {
    let (mut srv, _a, _b) = boot();
    // The reply is vanilla's `commands.summon.success` (no id in the text).
    let eid: i32 = srv.summon_eid("minecraft:zombie", 3.0, 201.0, -3.0, "{}");

    // One entity: no neighbour, so the average distance is 0.00 and the zombie is spread onto the platform. The
    // selector is pinned to the summoned zombie: the world already has a zombie elsewhere.
    let out = srv.cmd("spreadplayers 0 0 6 12 false @e[type=minecraft:zombie,x=3,y=201,z=-3,distance=..2]");
    assert_eq!(out, "Spread 1 entity/entities around 0.5, 0.5 with an average distance of 0.00 block(s) apart");
    let zombie = srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).expect("the zombie is live");
    // `setPlayerPositions` passes `getSpawnY` (feet) to `teleportTo` (SpreadPlayersCommand).
    // The store keeps the physics centre (half a height above the feet), so read the feet.
    assert_eq!(zombie.feet_pos().y, 201.0, "the zombie's feet are on the platform");
    assert!(zombie.pos.x.abs() <= 12.5 && zombie.pos.z.abs() <= 12.5, "zombie at {:?}", zombie.pos);
}

#[test]
fn respect_teams_gives_each_team_its_own_spot() {
    // `getNumberOfTeams` (`SpreadPlayersCommand`) counts distinct
    // team keys (the null key included), one position per key, and every member
    // of a key shares that position (`setPlayerPositions`).
    let (mut srv, _a, _b) = boot();
    srv.cmd("team add red");
    srv.cmd("team add blue");
    srv.cmd(&format!("team join red {A}"));
    srv.cmd(&format!("team join blue {B}"));
    let out = srv.cmd("spreadplayers 0 0 4 12 true @a");
    assert!(out.starts_with("Spread 2 team(s) around 0.5, 0.5 with an average distance of "), "{out}");
    let (pa, pb) = (pos(&srv, A), pos(&srv, B));
    assert_ne!(pa, pb, "each team got its own spot ({pa:?} vs {pb:?})");
    assert!(average_of(&out) >= 3.99, "the two team spots are spread apart: {out}");
}

#[test]
fn under_keeps_every_target_at_or_below_the_height_limit() {
    // `getSpawnY` scans down from `maxHeight + 1`
    // (`SpreadPlayersCommand`), so the returned standing height
    // can never exceed `maxHeight`; `isSafe` then only accepts a spot whose
    // ground is below it.
    let (mut srv, _a, _b) = boot();
    for x in -12..=12 {
        srv.cmd(&format!("setblock {x} 210 0 minecraft:stone"));
    }
    let out = srv.cmd("spreadplayers 0 0 2 10 under 205 false @a");
    assert!(out.starts_with("Spread 2 entity/entities around 0.5, 0.5"), "{out}");
    for name in [A, B] {
        let y = pos(&srv, name).1;
        assert!(y <= 206.0, "{name} landed at {y}, above the under limit");
    }
}

/// Vanilla's `spreadplayers` probes the ground through `level.getBlockState`
/// (`SpreadPlayersCommand`), each read a blocking `getChunk` on a cold chunk
/// (`Level`): a spread over terrain nobody has loaded generates it on
/// the command's tick and lands the targets on the real surface. Reading cold chunks as air instead, the scan
/// never finds a solid block, `getSpawnY` falls through to `maxHeight + 1`, `isSafe` rejects every position
/// (`pos.getY() < maxHeight` can never hold) and the spread fails after 10000 iterations
/// (`SpreadPlayersCommand`). The `vanilla` profile is a region world: a missing region is synthesized
/// empty, so this test boots `vanilla-generate`, which generates its terrain on demand.
#[test]
fn spread_over_cold_terrain_loads_the_chunks_and_lands_on_the_surface() {
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot vanilla-generate");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);

    // Chunk (50, 50) is far from the platform and not loaded yet.
    assert_eq!(srv.cmd("execute if loaded 800 201 800"), "Test failed");

    // Centre (800, 800), range 8: every position lands inside chunks (49..50, 49..50), all cold.
    let out = srv.cmd(&format!("spreadplayers 800 800 2 8 false {A}"));
    assert!(out.starts_with("Spread 1 entity/entities around 800.5, 800.5 with an average distance of "), "{out}");
    let (x, y, z) = pos(&srv, A);
    assert!(y < 300.0, "the surface probe saw real terrain, not the void height ({y})");
    assert!((x - 800.0).abs() <= 8.5 && (z - 800.0).abs() <= 8.5, "({x}, {z}) left the square");
    // The scan stops above the first solid block: the block under the feet is not air.
    let below = srv.block_name(mc_data::math::BlockPos::new(x.floor() as i32, y.floor() as i32 - 1, z.floor() as i32));
    assert_ne!(below, "minecraft:air", "the player stands on the generated surface, under is {below}");
}
