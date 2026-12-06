//! Pufferfish sting and touch on the mobs port (`Pufferfish`): a puffed fish stings a
//! scary mob it touches (`touch`) and a player it touches (`playerTouch`), both
//! gated on `doTeamsAllowDamage`. The resize keeps the feet
//! (`Entity.refreshDimensions`). A creative player is not scary (`SCARY_MOB`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};

const N: &str = "PufSting";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 10.5, 201.0, 10.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 18000");
    // A small water pit under the fish: a pufferfish out of water is not a fair subject.
    let out = srv.cmd("fill -2 201 -2 3 203 3 minecraft:water");
    assert!(!out.contains("Failed"), "water fill: {out}");
    srv.settle_entities();
    (srv, c)
}

/// `(puffState, feet y, health)` of the pufferfish `eid`.
fn fish(srv: &TestServer, eid: i32) -> Option<(i32, f64, f32)> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Pufferfish { puff, .. } => Some((puff, e.feet_pos().y, m.living.health)),
            _ => None,
        },
        _ => None,
    })
}

fn mob_health(srv: &TestServer, eid: i32) -> Option<f32> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.health),
        _ => None,
    })
}

fn has_poison(srv: &TestServer, eid: i32) -> bool {
    let id = beichen_server::gameplay::health::effect_id("minecraft:poison");
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).is_some_and(|e| match &e.data {
        EntData::Mob(m) => m.living.effects.contains_key(&id),
        _ => false,
    })
}

/// A still cow (`NoAI`): only the fish's touch can change its health. A cow is scary to a pufferfish
/// (not in `#not_scary_for_pufferfish`) and wears no armour, so the damage is exact.
fn still_cow(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    srv.summon_eid("minecraft:cow", x, 201.0, z, "{NoAI:1b}")
}

/// `Pufferfish.touch`: a puffed fish hurts a scary mob it touches for `1 + puffState`, and
/// a landed hit applies poison for `60 * puffState` ticks.
#[test]
fn a_puffed_fish_stings_the_mob_it_touches() {
    let (mut srv, _c) = boot();
    let fish_eid = srv.summon_eid("minecraft:pufferfish", 0.5, 201.0, 0.5, "{PuffState:2}");
    let cow = still_cow(&mut srv, 1.5, 0.5);
    let before = mob_health(&srv, cow).expect("cow alive");
    srv.tick_n(2);
    assert_eq!(fish(&srv, fish_eid).map(|f| f.0), Some(2), "the fish keeps its puff state");
    let after = mob_health(&srv, cow).expect("cow alive");
    assert!((before - after - 3.0).abs() < 0.01, "a puff-2 sting deals 1 + 2 = 3 ({before} -> {after})");
    assert!(has_poison(&srv, cow), "the sting poisons the cow");
}

/// `Pufferfish.playerTouch`: a survival player in a puffed fish's pickup box takes
/// `1 + puffState`.
#[test]
fn a_puffed_fish_stings_a_survival_player_it_touches() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let fish_eid = srv.summon_eid("minecraft:pufferfish", 0.5, 201.0, 0.5, "{PuffState:2}");
    let before = srv.health(N);
    c.sync(&mut srv, 2);
    assert_eq!(fish(&srv, fish_eid).map(|f| f.0), Some(2), "the fish keeps its puff state");
    let after = srv.health(N);
    assert!((before - after - 3.0).abs() < 0.01, "a puff-2 sting deals 3 to the player ({before} -> {after})");
}

/// `doTeamsAllowDamage` (`Pufferfish`): a fish and a cow on a team with friendly fire off
/// do not sting each other, while the same cow outside the team is stung.
#[test]
fn a_team_with_friendly_fire_off_is_not_stung() {
    let (mut srv, _c) = boot();
    let fish_eid = srv.summon_eid("minecraft:pufferfish", 0.5, 201.0, 0.5, "{PuffState:2,Tags:[\"teamfish\"]}");
    let cow = still_cow(&mut srv, 1.5, 0.5);
    let out = srv.cmd("team add peace");
    assert!(!out.contains("Failed"), "team add: {out}");
    let out = srv.cmd("team modify peace friendlyFire false");
    assert!(!out.contains("Failed"), "friendly fire off: {out}");
    let out = srv.cmd("team join peace @e[tag=teamfish]");
    assert!(!out.contains("Failed"), "team join fish: {out}");
    let out = srv.cmd(&format!("team join peace @e[type=minecraft:cow,limit=1]"));
    assert!(!out.contains("Failed"), "team join cow: {out}");
    let before = mob_health(&srv, cow).expect("cow alive");
    srv.tick_n(2);
    assert_eq!(fish(&srv, fish_eid).map(|f| f.0), Some(2), "the fish keeps its puff state");
    assert_eq!(mob_health(&srv, cow), Some(before), "a teammate of a friendly-fire-off team is not stung");
}

/// `Pufferfish.setPuffState` → `refreshDimensions`: the feet stay where they are as the fish puffs up,
/// so it does not sink into the floor. Start at puff 0 with a cow in reach and watch the feet.
#[test]
fn puffing_up_keeps_the_feet_in_place() {
    let (mut srv, _c) = boot();
    let fish_eid = srv.summon_eid("minecraft:pufferfish", 0.5, 201.0, 0.5, "{}");
    still_cow(&mut srv, 2.5, 0.5);
    let (puff0, feet0, _) = fish(&srv, fish_eid).expect("fish");
    assert_eq!(puff0, 0);
    // The fish swims at random (`RandomSwimmingGoal`, `BehaviorUtils.getRandomSwimmablePos` may pick a target outside the
    // pit after 11 tries), and the puff goal resets its inflate counter as soon as no scary mob is in reach
    // (`PufferfishPuffGoal.canUse`, `Pufferfish`, `stop`). So each tick the cow is set 1.5 blocks
    // east of the fish: inside its reach box whatever the course. The test checks the growth and the feet, not the swim.
    for _ in 0..60 {
        let at = srv.server.overworld().entities.iter().find(|e| e.eid == fish_eid).map(|e| e.pos);
        if let Some(p) = at {
            srv.cmd(&format!("tp @e[type=minecraft:cow,limit=1] {} {} {}", coord(p.x + 1.5), coord(p.y), coord(p.z)));
        }
        srv.tick();
    }
    let (puff1, feet1, _) = fish(&srv, fish_eid).expect("fish");
    assert_eq!(puff1, 2, "a cow in reach inflates the fish fully");
    assert!((feet1 - feet0).abs() < 0.01, "the feet stay at {feet0} while it grows (now {feet1})");
}

/// `SCARY_MOB`: a creative player is not scary, so a fish does not inflate for one.
#[test]
fn a_creative_player_does_not_inflate_the_fish() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let fish_eid = srv.summon_eid("minecraft:pufferfish", 1.5, 201.0, 0.5, "{}");
    srv.tick_n(60);
    assert_eq!(fish(&srv, fish_eid).map(|f| f.0), Some(0), "a creative player is not scary to the fish");
}
