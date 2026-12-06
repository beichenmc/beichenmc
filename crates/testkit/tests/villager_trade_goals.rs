//! The trading behaviours of the villager brain (`VillagerGoalPackages`):
//! `LookAndFollowTradingPlayerSink` (CORE), `ShowTradesToPlayer`
//! (IDLE/MEET/WORK) and `TradeWithVillager` (IDLE/MEET, behind the
//! INTERACTION_TARGET gate).

use beichen_player::entity::store::EntData;
use beichen_server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_ai::brain::{Brain, LookTarget, MemoryModuleType, MemoryValue, WalkTarget};

const N: &str = "TradeGoals";

/// One librarian trade: 24 paper → 1 emerald, 12 uses.
/// Level 2 with 1 XP: vanilla's `ResetProfession`
/// (`ResetProfession`) strips a level-1, zero-XP profession from a
/// jobless villager, and these tests measure trade goals rather than
/// profession persistence.
const OFFER_NBT: &str = concat!(
    "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
    "Xp:1,",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);

/// Summon a librarian with one offer at (`x`, 201, `z`) and return its eid.
///
/// The reply is vanilla's `commands.summon.success` ("Summoned new Villager",
/// `SummonCommand`), which carries no id, so `summon_eid` reads the id
/// back from the store.
fn summon_librarian(srv: &mut TestServer, x: i32, z: i32) -> i32 {
    srv.summon_eid(
        "minecraft:villager",
        x as f64,
        201.0,
        z as f64,
        OFFER_NBT,
    )
}

fn brain_of(server: &Server, eid: i32) -> Option<&Brain> {
    let e = server.entity_of(eid)?;
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return None };
    mob.ai.brain.as_ref()
}

/// The entity a memory's look target points at.
fn look_entity(server: &Server, eid: i32) -> Option<i32> {
    match brain_of(server, eid)?.get(MemoryModuleType::LookTarget) {
        Some(MemoryValue::LookTarget(LookTarget { entity_id, .. })) => *entity_id,
        _ => None,
    }
}

/// The entity the walk target follows, when the walk target is an entity.
fn walk_entity(server: &Server, eid: i32) -> Option<i32> {
    match brain_of(server, eid)?.get(MemoryModuleType::WalkTarget) {
        Some(MemoryValue::WalkTarget(WalkTarget { target, .. })) => target.entity_id,
        _ => None,
    }
}

fn interaction_target(server: &Server, eid: i32) -> Option<i32> {
    brain_of(server, eid)?.get_entity(MemoryModuleType::InteractionTarget)
}

/// The position the walk target points at (`WalkTarget.target.pos`).
fn walk_pos(server: &Server, eid: i32) -> Option<mc_data::math::Vec3> {
    match brain_of(server, eid)?.get(MemoryModuleType::WalkTarget) {
        Some(MemoryValue::WalkTarget(WalkTarget { target, .. })) => Some(target.pos),
        _ => None,
    }
}

fn vpos_after(server: &Server, pid: i32) -> (f64, f64, f64) {
    let p = server.players.players.get(&pid).expect("player").pos;
    (p.x, p.y, p.z)
}

/// Horizontal distance between a mob and a player.
fn xz_distance(server: &Server, a: i32, b: i32) -> f64 {
    let pa = server.entity_of(a).expect("mob").pos;
    let pb = server.players.players.get(&b).expect("player").pos;
    ((pa.x - pb.x).powi(2) + (pa.z - pb.z).powi(2)).sqrt()
}

/// The item in the villager's main hand (`Villager.setItemSlot(MAINHAND, …)`).
fn main_hand(server: &Server, eid: i32) -> String {
    let e = server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].item.name().to_string()
}

/// `LookAndFollowTradingPlayerSink` (`LookAndFollowTradingPlayerSink`):
/// a villager trading with a player within reach walks to that player (close 2)
/// and looks at it, and keeps doing so while the trade lasts.
#[test]
fn a_villager_trading_with_a_player_walks_to_it_and_looks_at_it() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let vid = summon_librarian(&mut srv, 0, 4);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let pid = srv.player(N).eid;
    let start = xz_distance(&srv.server, vid, pid);
    assert!(start <= 4.0, "the trade is opened within interaction reach: {start}");

    c.interact_entity(&mut srv, vid, 0);
    c.sync(&mut srv, 2);
    assert!(beichen_server::gameplay::merchant::is_trading(&srv.server, vid), "the trade screen is open");

    c.until_server(&mut srv, "the walk target follows the trading player", 200, |s| {
        walk_entity(s, vid) == Some(pid)
    });
    c.until_server(&mut srv, "the villager closes to within 2 blocks of the player", 300, |s| {
        xz_distance(s, vid, pid) <= 2.6
    });
    assert_eq!(look_entity(&srv.server, vid), Some(pid), "the look target is the trading player");

    // `tick` re-follows every tick: when the player steps
    // 2 blocks away (still within the 4-block gate), the walk target moves
    // with it. The IDLE-side `SetWalkTargetFromLookTarget` only fires when
    // its `RunOne` starts, so only the sink tracks a moving player.
    let before = walk_pos(&srv.server, vid).expect("a walk target");
    let (px, py, pz) = vpos_after(&srv.server, pid);
    srv.tp(N, px + 2.0, py, pz);
    c.sync(&mut srv, 2);
    c.until_server(&mut srv, "the walk target follows the player's new position", 100, |s| {
        walk_pos(s, vid).is_some_and(|p| (p.x - (before.x + 2.0)).abs() < 0.01 && (p.z - before.z).abs() < 0.01)
    });

    // The sink runs in CORE under *every* activity and its `stop`
    // erases WALK_TARGET and LOOK_TARGET at the close; no IDLE-only control
    // can stand in for that in an activity without them. Sleep pins the
    // villager into REST (its `SetWalkTargetFromBlockMemory(HOME)` is gated on
    // the HOME memory, absent here) and suppresses IDLE's look behaviors.
    srv.cmd("time set 18000");
    srv.tick_n(2);
    c.close_menu(&mut srv);
    c.until_server(&mut srv, "closing the trade clears the sink's walk target", 100, |s| {
        brain_of(s, vid).is_some_and(|b| !b.has_memory(MemoryModuleType::WalkTarget))
    });
}

/// `ShowTradesToPlayer` (`ShowTradesToPlayer`): a player holding an
/// item that an in-stock offer costs makes the villager hold that offer's result
/// in its main hand; the hand empties again once the player holds something else.
#[test]
fn a_villager_shows_the_result_of_the_offer_the_player_holds() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // IDLE (10..2000 on `villager_schedule.json`): `ShowTradesToPlayer` runs at priority 3.
    srv.cmd("time set 100");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.give(N, "paper", 16);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "paper");
    let vid = summon_librarian(&mut srv, 0, 3);
    srv.tick_n(4);
    c.sync(&mut srv, 4);
    let pid = srv.player(N).eid;

    c.until_server(&mut srv, "the villager shows the emerald the paper buys", 600, |s| {
        main_hand(s, vid) == "minecraft:emerald"
    });
    assert_eq!(interaction_target(&srv.server, vid), Some(pid), "the player is the interaction target");
    assert_eq!(look_entity(&srv.server, vid), Some(pid), "the villager looks at the player");

    c.set_held(&mut srv, 1);
    c.until_server(&mut srv, "the shown offer clears when the player holds nothing it buys", 400, |s| {
        main_hand(s, vid).is_empty() || main_hand(s, vid) == "minecraft:air"
    });
}

/// `TradeWithVillager` (`TradeWithVillager`): with a villager as the
/// interaction target, both villagers lock their gaze and walk to each other
/// (`BehaviorUtils.lockGazeAndWalkToEachOther`).
#[test]
fn two_villagers_lock_gaze_and_walk_to_each_other_when_one_targets_the_other() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // MEET (9000..11000 on `villager_schedule.json`): `TradeWithVillager`
    // runs at priority 3 there and no `InteractWith` can stand in for its
    // `lockGazeAndWalkToEachOther`. The MEET package requires the
    // MEETING_POINT memory, which the bell POI supplies.
    srv.cmd("time set 9000");
    srv.cmd("setblock 3 201 0 minecraft:bell");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    // The player stands more than 8 blocks from both villagers. Inside 4 blocks,
    // `SetLookAndInteract(PLAYER, 4)` (MEET, `VillagerGoalPackages`) makes a villager take the
    // player as its interaction target and look at the player, which overwrites the partner's
    // half of the gaze lock: with the player at 0,0 the partner walked into that range and the
    // pair never looked at each other in about one run in twenty (same in vanilla). Outside 8
    // blocks the idle look behaviour cannot pick the player either.
    srv.tp(N, 0.5, 201.0, -11.5);
    c.sync(&mut srv, 4);
    let a = summon_librarian(&mut srv, 0, 3);
    let b = summon_librarian(&mut srv, 4, 3);
    // The bell POI must be claimed (`AcquirePoi(MEETING_POINT)`), which is
    // what makes MEET's memory requirement hold on the next tick.
    c.until_server(&mut srv, "MEET becomes the active activity", 200, |s| {
        brain_of(s, a).is_some_and(|b| b.is_active(mc_ai::brain::Activity::Meet))
    });
    c.until_server(&mut srv, "one villager picks the other as its interaction target", 2000, |s| {
        interaction_target(s, a) == Some(b) || interaction_target(s, b) == Some(a)
    });
    let (actor, partner) = if interaction_target(&srv.server, a) == Some(b) { (a, b) } else { (b, a) };
    // `lockGazeAndWalkToEachOther` writes the *partner's* memories too
    // (`BehaviorUtils`) — the half IDLE's `InteractWith` cannot
    // produce, and the partner has no look behavior of its own in MEET. Both
    // walk targets leave the brain as soon as `MoveToTargetSink` consumes them
    // into a path (`MoveToTargetSink`), so the gaze is the stable check.
    c.until_server_diag(
        &mut srv,
        "the pair locks gaze on each other",
        400,
        |s| look_entity(s, actor) == Some(partner) && look_entity(s, partner) == Some(actor),
        |srv| {
            let s = &srv.server;
            format!(
                "actor={actor} partner={partner} look(actor)={:?} look(partner)={:?} \
                 target(actor)={:?} target(partner)={:?}",
                look_entity(s, actor),
                look_entity(s, partner),
                interaction_target(s, actor),
                interaction_target(s, partner),
            )
        },
    );
    assert_eq!(interaction_target(&srv.server, actor), Some(partner), "the actor keeps its target");
}
