//! Iron golem village goals — `IronGolem` and the four goal
//! classes the golem registers for the village:
//!
//! - `DefendVillageTargetGoal` (`DefendVillageTargetGoal`): a
//!   villager in the golem's box with reputation `<= -100` against a player
//!   makes that player the target.
//! - `MoveBackToVillageGoal` (`MoveBackToVillageGoal`): a golem
//!   outside a village walks towards the closest village section.
//! - `GolemRandomStrollInVillageGoal` (`GolemRandomStrollInVillageGoal`).
//! - `OfferFlowerGoal` (`OfferFlowerGoal`): the 1/8000 roll, the
//!   400-tick offer and entity events 11/34.
//! - `IronGolem.canAttack` (`IronGolem`): a player-created golem
//!   never targets players.

use beichen_player::entity::gossip::GossipType;
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn golem_target(srv: &beichen_server::Server, eid: i32) -> Option<i32> {
    let e = srv.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    mob.ai.state.target.as_ref().map(|t| t.id)
}

fn golem_offer_tick(srv: &beichen_server::Server, eid: i32) -> i32 {
    let e = srv.entity_of(eid).expect("golem");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    match &mob.variant {
        MobVariant::IronGolem { offer_flower_tick, .. } => *offer_flower_tick,
        _ => panic!("not a golem"),
    }
}

/// Give the villager a deep negative reputation for the player, the way
/// hurting or killing it does (`Villager.onReputationEventFrom`,
/// `Villager`: `VILLAGER_KILLED` adds MAJOR_NEGATIVE 25).
fn sour_reputation(srv: &mut TestServer, villager: i32, player: i32) {
    let _ = player;
    let uuid = srv.player(N).identity.uuid;
    let e = srv.server.entity_of_mut(villager).expect("villager");
    let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
    let MobVariant::Villager { gossips, .. } = &mut mob.variant else {
        panic!("villager")
    };
    gossips.add(uuid, GossipType::MajorNegative, 25);
}

/// `DefendVillageTargetGoal.canUse` (`DefendVillageTargetGoal`):
/// reputation `<= -100` against a player inside the box makes that player the
/// golem's target.
#[test]
fn golem_targets_a_player_with_bad_villager_reputation() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let villager = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    let golem = srv.summon("minecraft:iron_golem", 4.5, 201.0, 0.5, "");
    // One MAJOR_NEGATIVE (25) is not enough; the gate is `<= -100`, so the
    // villager must hold four of them.
    let pid = srv.eid(N);
    for _ in 0..4 {
        sour_reputation(&mut srv, villager, pid);
    }
    srv.tick_n(4);
    assert_eq!(
        golem_target(&srv.server, golem),
        Some(pid),
        "a golem defends a villager whose reputation against the player is <= -100"
    );

    // Positive reputation: a second golem must not pick the player.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let villager = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    let golem = srv.summon("minecraft:iron_golem", 4.5, 201.0, 0.5, "");
    {
        let uuid = srv.player(N).identity.uuid;
        let e = srv.server.entity_of_mut(villager).expect("villager");
        let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
        let MobVariant::Villager { gossips, .. } = &mut mob.variant else {
            panic!("villager")
        };
        gossips.add(uuid, GossipType::MajorPositive, 25);
    }
    srv.tick_n(4);
    let pid = srv.eid(N);
    assert_ne!(
        golem_target(&srv.server, golem),
        Some(pid),
        "a friendly reputation leaves the golem passive towards the player"
    );
}

/// `IronGolem.canAttack` (`IronGolem`): a `PlayerCreated` golem
/// never attacks a player, however bad the reputation.
#[test]
fn player_created_golem_never_targets_players() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let villager = srv.summon(
        "minecraft:villager",
        2.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    let golem = srv.summon("minecraft:iron_golem", 4.5, 201.0, 0.5, "{PlayerCreated:1b}");
    {
        let e = srv.server.entity_of(golem).expect("golem");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        let MobVariant::IronGolem { player_created, .. } = &mob.variant else {
            panic!("golem")
        };
        assert!(*player_created, "PlayerCreated:1b loads");
    }
    let pid = srv.eid(N);
    for _ in 0..4 {
        sour_reputation(&mut srv, villager, pid);
    }
    srv.tick_n(4);
    assert_ne!(
        golem_target(&srv.server, golem),
        Some(pid),
        "a player-created golem must never target a player (IronGolem.canAttack)"
    );
}

/// `OfferFlowerGoal` (`OfferFlowerGoal`): the flower offer is the
/// golem's `offerFlowerTick` (400 while offering) plus entity events 11/34.
/// The 1/8000 roll itself is a `nextInt(8000)` on the golem's stream, so a
/// live test would need an unbounded spin; the state machine the roll drives
/// is what this asserts — `offerFlower(true)` sets 400 and the tick counts
/// down (`IronGolem.aiStep`, `IronGolem`).
#[test]
fn golem_offers_a_flower_through_the_offer_tick() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let golem = srv.summon("minecraft:iron_golem", 4.5, 201.0, 0.5, "");
    assert_eq!(golem_offer_tick(&srv.server, golem), 0);
    // `IronGolem.offerFlower(true)`: `offerFlowerTick = 400` and
    // entity event 11. The goal emits exactly this action
    // (`OfferFlowerGoal.start`).
    let events = c.entity_events.len();
    beichen_server::gameplay::mobs::apply_offer_flower_for_test(&mut srv.server, golem, true);
    assert_eq!(
        golem_offer_tick(&srv.server, golem),
        400,
        "offerFlower(true) arms the 400-tick offer"
    );
    c.sync(&mut srv, 2);
    assert!(
        c.entity_events[events..].iter().any(|&(e, id)| e == golem && id == 11),
        "entity event 11 marks the offer, saw {:?}",
        &c.entity_events[events..]
    );
    // `IronGolem.aiStep`'s `offerFlowerTick--`.
    srv.tick_n(3);
    assert!(
        golem_offer_tick(&srv.server, golem) <= 397,
        "the offer counter counts down"
    );
    // `offerFlower(false)`: `offerFlowerTick = 0`, event 34.
    beichen_server::gameplay::mobs::apply_offer_flower_for_test(&mut srv.server, golem, false);
    assert_eq!(golem_offer_tick(&srv.server, golem), 0);
}
