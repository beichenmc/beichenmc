//! Leash behaviour tests — `Leashable` tie/untie/pull (`Leashable`,
//! 26.1.2) and the fence-knot binding (`LeadItem.useOn`,
//! `LeashFenceKnotEntity`).
//!
//! Deterministic setup: every mob is summoned through `/summon … {NoAI:1b}`
//! (skips `finalizeSpawn`, no wander) unless the assertion needs the mob's own
//! `travel` to integrate the spring velocity.

use beichen_player::entity::leash::{DeferredLeash, LeashData, LeashHolder};
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt, entity_to_nbt};
use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "LeashT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    (srv, c)
}

fn find_new(srv: &TestServer, before: &[i32], type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("no {type_name} spawned"))
}

fn eids(srv: &TestServer) -> Vec<i32> {
    srv.server.overworld().entities.iter().map(|e| e.eid).collect()
}

fn leash_of(srv: &TestServer, eid: i32) -> Option<LeashData> {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => m.leash.clone(),
        EntData::Boat(b) => b.leash.clone(),
        _ => None,
    }
}

fn spawn_cow(srv: &mut TestServer, no_ai: bool) -> i32 {
    let before = eids(srv);
    let nbt = if no_ai { "{NoAI:1b}" } else { "{}" };
    let out = srv.cmd(&format!("summon minecraft:cow 0.5 201.0 0.5 {nbt}"));
    assert!(out.contains("Summoned"), "{out}");
    find_new(srv, &before, "minecraft:cow")
}

/// Tie via `Entity.interact`'s lead-in-hand arm, untie by interacting again
/// (`Entity`) — both broadcast `SetEntityLink`.
#[test]
fn lead_ties_and_unties_animal() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    let cow = spawn_cow(&mut srv, true);
    let peid = srv.eid(N);

    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, cow, 0);

    let data = leash_of(&srv, cow).expect("cow leash data");
    assert_eq!(
        data.holder,
        Some(LeashHolder::Entity(peid)),
        "cow leashed to the player"
    );
    assert_eq!(data.holder_uuid, Some(srv.player(N).identity.uuid));
    assert!(
        c.all::<wp::SetEntityLink>()
            .iter()
            .any(|p| p.source_id == cow && p.dest_id == peid),
        "set_entity_link(cow -> player) broadcast"
    );
    // The lead was consumed (`itemStack.shrink(1)`).
    assert!(
        c.inv_slot("lead").is_none(),
        "lead consumed by the tie"
    );

    // Interact again → untie + the lead drops as an item.
    let before = eids(&srv);
    c.interact_entity(&mut srv, cow, 0);
    assert!(
        leash_of(&srv, cow).map(|d| !d.is_leashed()).unwrap_or(true),
        "cow unleashed"
    );
    assert!(
        c.all::<wp::SetEntityLink>()
            .iter()
            .any(|p| p.source_id == cow && p.dest_id == 0),
        "set_entity_link(cow -> 0) broadcast on untie"
    );
    let items: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:item")
        .map(|e| e.eid)
        .collect();
    assert_eq!(items.len(), 1, "one lead item dropped");
    let EntData::Item { stack, .. } = &srv.server.entity_of(items[0]).expect("item").data else {
        panic!("not an item");
    };
    assert_eq!(stack.item.name(), "minecraft:lead");
}

/// The elastic spring pulls the animal toward the holder once the lead is
/// taut (`Leashable`; `tickLeash`).
#[test]
fn lead_pulls_animal() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    // AI on: the cow's own `travel` must integrate the spring velocity.
    let cow = spawn_cow(&mut srv, false);
    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, cow, 0);
    assert!(
        leash_of(&srv, cow).map(|d| d.is_leashed()).unwrap_or(false),
        "cow tied first"
    );

    // Move the player 10 blocks away: inside the 12-block snap radius, well
    // past the 6-block elastic distance.
    srv.tp(N, 10.5, 201.0, 0.5);
    let dist = |srv: &TestServer| {
        let cow = srv.server.entity_of(cow).expect("cow").feet_pos();
        let p = srv.player(N).pos;
        ((cow.x - p.x).powi(2) + (cow.y - p.y).powi(2) + (cow.z - p.z).powi(2)).sqrt()
    };
    let d0 = dist(&srv);
    assert!(d0 > 8.0, "cow starts 10 blocks from the holder: {d0}");
    srv.tick_n(60);
    let d1 = dist(&srv);
    assert!(
        d1 < d0 - 2.0,
        "spring pulled the cow toward the holder: {d0} -> {d1}"
    );
}

/// `LeadItem.useOn` on a fence creates a knot and re-ties the player's
/// leashed mobs onto it (`LeadItem`).
#[test]
fn lead_ties_to_fence_knot() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    // Fence on the default stone floor.
    srv.cmd("setblock 0 201 1 minecraft:oak_fence");
    let cow = spawn_cow(&mut srv, true);

    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, cow, 0);
    assert!(leash_of(&srv, cow).is_some(), "cow tied to the player first");

    // The first tie consumed the lead; the fence binding needs a fresh one.
    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    let before = eids(&srv);
    c.place(&mut srv, BlockPos::new(0, 201, 1), 1);
    c.sync(&mut srv, 2);

    let data = leash_of(&srv, cow).expect("cow leash");
    assert_eq!(
        data.holder,
        Some(LeashHolder::Knot(BlockPos::new(0, 201, 1))),
        "cow re-tied to the fence knot"
    );
    let knot = find_new(&srv, &before, "minecraft:leash_knot");
    assert!(
        c.all::<wp::SetEntityLink>()
            .iter()
            .any(|p| p.source_id == cow && p.dest_id == knot),
        "set_entity_link(cow -> knot) broadcast"
    );
}

/// Trick the cow onto a fresh knot at `pos` through the real `LeadItem.useOn`
/// path (`LeadItem`), leaving it at `LeashHolder::Knot(pos)`.
fn tie_cow_to_fence_knot(
    srv: &mut TestServer,
    c: &mut FakeClient,
    pos: BlockPos,
) -> (i32, i32) {
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(srv, 6);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:oak_fence",
        pos.x, pos.y, pos.z
    ));
    let cow = spawn_cow(srv, true);
    srv.give(N, "lead", 1);
    c.sync(srv, 4);
    c.hold(srv, "lead");
    c.interact_entity(srv, cow, 0);
    assert!(
        leash_of(srv, cow).and_then(|d| d.holder) == Some(LeashHolder::Entity(srv.eid(N))),
        "cow tied to the player first"
    );
    // The player tie consumed the first lead.
    srv.give(N, "lead", 1);
    c.sync(srv, 4);
    c.hold(srv, "lead");
    let before = eids(srv);
    c.place(srv, pos, 1);
    c.sync(srv, 2);
    assert_eq!(
        leash_of(srv, cow).and_then(|d| d.holder),
        Some(LeashHolder::Knot(pos)),
        "cow re-tied to the fence knot"
    );
    let knot = find_new(srv, &before, "minecraft:leash_knot");
    (cow, knot)
}

/// Break the fence under a knot. Vanilla discards the knot at
/// `BlockAttachedEntity.tick`'s 100-tick check (`BlockAttachedEntity`,
/// `LeashFenceKnotEntity.survives`; the knot's `dropItem` only plays
/// `LEAD_UNTIED`, `LeashFenceKnotEntity`), and the leashee's own next
/// `tickLeash` drops the lead because its holder no longer interacts with the
/// level, honouring `ENTITY_DROPS` (`Leashable`). The knot itself
/// must not drop a lead.
#[test]
fn fence_knot_break_releases_leashee_and_drops_lead() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(0, 201, 1);
    let (cow, knot) = tie_cow_to_fence_knot(&mut srv, &mut c, pos);

    srv.cmd(&format!("setblock {} {} {} minecraft:air", pos.x, pos.y, pos.z));
    assert!(
        srv.server.entity_of(knot).is_some(),
        "the knot only re-checks at its 100-tick interval"
    );
    // `ticksSinceLastCheck++ >= 100` for the knot, then the cow's own tick
    // to observe the gone holder.
    c.sync(&mut srv, 105);

    assert!(
        srv.server.entity_of(knot).is_none(),
        "knot discarded after its check"
    );
    assert!(
        leash_of(&srv, cow).is_none(),
        "cow released by its own tickLeash"
    );
    assert!(
        c.all::<wp::SetEntityLink>()
            .iter()
            .any(|p| p.source_id == cow && p.dest_id == 0),
        "set_entity_link(cow -> 0) broadcast"
    );
    assert_eq!(
        leads_in(&srv, LevelId::OVERWORLD),
        1,
        "exactly one lead, spawned at the leashee's own tick"
    );
}

/// Same break with `ENTITY_DROPS` off: the leashee's `tickLeash` calls
/// `removeLeash` (`Leashable`) and no lead reaches the world.
#[test]
fn fence_knot_break_honours_entity_drops_false() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(0, 201, 1);
    let (cow, knot) = tie_cow_to_fence_knot(&mut srv, &mut c, pos);
    let out = srv.cmd("gamerule minecraft:entity_drops false");
    assert!(out.contains("false"), "{out}");

    srv.cmd(&format!("setblock {} {} {} minecraft:air", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 105);

    assert!(
        srv.server.entity_of(knot).is_none(),
        "knot discarded after its check"
    );
    assert!(
        leash_of(&srv, cow).is_none(),
        "cow released by its own tickLeash"
    );
    assert!(
        c.all::<wp::SetEntityLink>()
            .iter()
            .any(|p| p.source_id == cow && p.dest_id == 0),
        "set_entity_link(cow -> 0) broadcast"
    );
    assert_eq!(
        leads_in(&srv, LevelId::OVERWORLD),
        0,
        "ENTITY_DROPS off removes the lead instead of dropping it"
    );
}

/// The `leash` NBT node round-trips through `entity_to_nbt` /
/// `entity_from_nbt` (`Leashable`) and resolves on the first tick.
#[test]
fn leash_nbt_round_trip_and_resolve() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    let cow = spawn_cow(&mut srv, true);
    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, cow, 0);
    assert!(leash_of(&srv, cow).is_some(), "cow tied");

    let ent = srv.server.entity_of(cow).expect("cow");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("leashed cow must reload live");
    };
    let EntData::Mob(mob) = &loaded.data else { panic!("not a mob") };
    let leash = mob.leash.as_ref().expect("leash saved");
    assert_eq!(
        leash.deferred,
        Some(DeferredLeash::Uuid(srv.player(N).identity.uuid)),
        "save writes the holder uuid"
    );

    // A reloaded cow resolves its holder on the next tick and re-broadcasts.
    let before = eids(&srv);
    let out = srv.cmd("summon minecraft:cow 3.5 201.0 3.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cow2 = find_new(&srv, &before, "minecraft:cow");
    // The first tie consumed the lead; give another for the second tie.
    srv.give(N, "lead", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "lead");
    c.interact_entity(&mut srv, cow2, 0);
    let ent = srv.server.entity_of(cow2).expect("cow2");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("reload");
    };
    let EntData::Mob(mob) = &loaded.data else { panic!("not a mob") };
    assert!(mob.leash.is_some(), "leash survives the round-trip");
}

fn attach_with_lead(srv: &mut TestServer, c: &mut FakeClient, entity: i32) {
    srv.give(N, "lead", 1);
    c.sync(srv, 4);
    c.hold(srv, "lead");
    c.interact_entity(srv, entity, 0);
    assert_eq!(
        leash_of(srv, entity).and_then(|data| data.holder),
        Some(LeashHolder::Entity(srv.eid(N))),
        "lead interaction must attach before the transition"
    );
}

fn leads_in(srv: &TestServer, level: LevelId) -> usize {
    srv.server.level(level).entities.iter().filter(|e| {
        matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:lead")
    }).count()
}

fn tp_cow_to_nether(srv: &mut TestServer, cow: i32) -> (LevelId, i32) {
    let nether = srv.server.level_by_dimension("minecraft:the_nether").unwrap();
    srv.cmd("execute in minecraft:the_nether run forceload add 0 0");
    srv.tick_until("nether teleport chunk resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(nether).world.chunks.contains_key(&mc_data::math::ChunkPos::new(0, 0))
    });
    // Above the Nether roof, away from natural blocks and mobs.
    let out = srv.cmd("execute in minecraft:the_nether run fill 0 200 0 4 200 4 minecraft:stone");
    assert!(out.contains("filled"), "{out}");
    let uuid = srv.server.entity_of(cow).unwrap().uuid;
    let out = srv.cmd(&format!("execute in minecraft:the_nether run tp {uuid} 0.5 201 0.5"));
    assert!(out.contains("Teleported"), "{out}");
    srv.tick();
    let moved = srv.server.level(nether).entities.iter().find(|e| e.uuid == uuid).unwrap().eid;
    assert_ne!(cow, moved, "dimension travel recreates the entity");
    (nether, moved)
}

#[test]
fn leash_stays_slack_while_player_holder_changes_dimension() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    let cow = spawn_cow(&mut srv, true);
    let holder = srv.eid(N);
    attach_with_lead(&mut srv, &mut c, cow);

    // `ServerPlayer.teleport` keeps the same holder object; `Leashable.tickLeash`
    // skips the distance check until it returns (ServerPlayer, Leashable).
    let out = srv.cmd(&format!("execute in minecraft:the_nether run tp {N} 64.5 201 0.5"));
    assert!(out.contains("Teleported"), "{out}");
    c.sync(&mut srv, 5);
    assert_ne!(srv.player(N).level, LevelId::OVERWORLD);
    assert_eq!(leash_of(&srv, cow).and_then(|d| d.holder), Some(LeashHolder::Entity(holder)));
    assert_eq!(leads_in(&srv, LevelId::OVERWORLD), 0, "no snap from foreign coordinates");

    srv.cmd(&format!("execute in minecraft:overworld run tp {N} 0.5 201 3.5"));
    c.sync(&mut srv, 5);
    assert_eq!(srv.player(N).level, LevelId::OVERWORLD);
    assert_eq!(leash_of(&srv, cow).and_then(|d| d.holder), Some(LeashHolder::Entity(holder)));
}

#[test]
fn dimension_travel_defers_uuid_leash_in_destination_until_timeout() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    let cow = spawn_cow(&mut srv, true);
    attach_with_lead(&mut srv, &mut c, cow);
    let holder = srv.player(N).identity.uuid;

    // A recreated cow loads the old player's UUID, not its live eid
    // (Entity; Leashable).
    srv.server.entity_of_mut(cow).unwrap().tick_count = 150;
    let (nether, moved) = tp_cow_to_nether(&mut srv, cow);
    srv.tick_n(2);
    let pending = leash_of(&srv, moved).expect("leash awaiting a local UUID lookup");
    assert_eq!(pending.deferred, Some(DeferredLeash::Uuid(holder)));
    assert_eq!(pending.holder, None, "player with matching UUID is still in the overworld");
    assert_eq!(leads_in(&srv, LevelId::OVERWORLD), 0, "no drop from the removed entity");
    assert_eq!(leads_in(&srv, nether), 0, "new entity gets a fresh retry window");

    srv.tick_n(105);
    assert!(leash_of(&srv, moved).is_none());
    assert_eq!(leads_in(&srv, nether), 1, "one lead at the new cow after timeout");
}

#[test]
fn dimension_travel_recreates_knot_instead_of_copying_the_link() {
    use beichen_server::gameplay::leash::{get_or_create_knot, tie_to};
    let (mut srv, _c) = boot();
    let cow = spawn_cow(&mut srv, true);
    let pos = BlockPos::new(0, 201, 1);
    srv.cmd("setblock 0 201 1 minecraft:oak_fence");
    let old_knot = get_or_create_knot(&mut srv.server, LevelId::OVERWORLD, pos);
    tie_to(&mut srv.server, cow, LeashHolder::Knot(pos));

    let (nether, moved) = tp_cow_to_nether(&mut srv, cow);
    assert_eq!(leash_of(&srv, moved).and_then(|d| d.deferred), Some(DeferredLeash::Knot(pos)));
    assert!(srv.server.entity_of(old_knot).is_none(), "old knot was told its last leash left");
    srv.tick_n(2);
    assert_eq!(leash_of(&srv, moved).and_then(|d| d.holder), Some(LeashHolder::Knot(pos)));
    assert!(beichen_server::gameplay::leash::find_knot(&srv.server, nether, pos).is_some());
    assert_eq!(leads_in(&srv, nether), 0);
}

#[test]
fn holder_respawn_does_not_reattach_to_reused_wire_id() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    let cow = spawn_cow(&mut srv, true);
    let holder = srv.eid(N);
    attach_with_lead(&mut srv, &mut c, cow);

    srv.cmd(&format!("spawnpoint {N} 0 201 3"));
    srv.cmd(&format!("kill {N}"));
    assert!(srv.player(N).dead);
    c.respawn(&mut srv);
    assert!(!srv.player(N).dead);
    assert!((srv.player(N).pos.x - 0.5).abs() < 1.0);
    assert!((srv.player(N).pos.z - 3.5).abs() < 1.0, "respawn stayed inside the snap radius");
    assert_eq!(srv.eid(N), holder, "respawn reuses the wire ID, not the old player");
    assert!(leash_of(&srv, cow).is_none());
    assert_eq!(leads_in(&srv, LevelId::OVERWORLD), 1);
}

#[test]
fn spectator_holder_releases_lead_without_dropping_when_entity_drops_is_off() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    c.sync(&mut srv, 6);
    let cow = spawn_cow(&mut srv, true);
    attach_with_lead(&mut srv, &mut c, cow);
    let out = srv.cmd("gamerule minecraft:entity_drops false");
    assert!(out.contains("false"), "{out}");
    srv.cmd(&format!("gamemode spectator {N}"));
    c.sync(&mut srv, 4);
    assert!(leash_of(&srv, cow).is_none());
    assert_eq!(leads_in(&srv, LevelId::OVERWORLD), 0);
    assert!(c.all::<wp::SetEntityLink>().iter().any(|p| p.source_id == cow && p.dest_id == 0));
}

#[test]
fn observer_pairing_after_boat_was_leashed_includes_link() {
    let (mut srv, mut holder) = boot();
    srv.tp(N, 0.5, 201.0, 3.5);
    holder.sync(&mut srv, 6);
    let boat = srv.summon_eid("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    let holder_eid = srv.eid(N);
    attach_with_lead(&mut srv, &mut holder, boat);

    // This client does not exist at tie time, so the packet must come from
    // `ServerEntity.sendPairingData` (ServerEntity), not the tie broadcast.
    let mut watcher = FakeClient::connect(&mut srv, "BoatObserver");
    srv.tp("BoatObserver", 2.5, 201.0, 2.5);
    watcher.until(&mut srv, "watcher pairs the boat", beichen_testkit::IO_WAIT_TICKS, |c| {
        c.all::<wp::AddEntity>().iter().any(|p| p.id == boat)
    });
    watcher.sync(&mut srv, 4);
    assert!(watcher.all::<wp::SetEntityLink>().iter().any(|p| {
        p.source_id == boat && p.dest_id == holder_eid
    }), "late tracker must receive the boat's existing link");
}

#[test]
fn shearing_leashed_boat_cuts_leash_and_knot_without_mounting() {
    let (mut srv, mut c) = boot();
    let knot_count = |srv: &TestServer| {
        srv.server
            .level(LevelId::OVERWORLD)
            .entities
            .iter()
            .filter(|e| !e.removed && matches!(e.data, EntData::LeashKnot { .. }))
            .count()
    };
    srv.cmd("setblock 2 201 0 minecraft:oak_fence");
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);

    let boat = srv.summon_eid("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    attach_with_lead(&mut srv, &mut c, boat);
    srv.give(N, "lead", 1);
    c.hold(&mut srv, "lead");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(2, 201, 0), 1);
    srv.tick_n(2);
    assert!(
        matches!(leash_of(&srv, boat).and_then(|d| d.holder), Some(LeashHolder::Knot(_))),
        "boat is tied to fence knot"
    );
    assert_eq!(knot_count(&srv), 1, "one fence knot created");

    srv.give(N, "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 8);
    let leads_before = leads_in(&srv, LevelId::OVERWORLD);

    c.interact_entity(&mut srv, boat, 0);
    c.sync(&mut srv, 4);

    assert!(leash_of(&srv, boat).is_none(), "shearing a leashed boat must cut its leash");
    assert_eq!(knot_count(&srv), 0, "cutting the last leash removes the fence knot");
    assert!(
        beichen_server::gameplay::passengers::vehicle_of(&srv.server, srv.eid(N)).is_none(),
        "shearing a leashed boat must not mount the player"
    );
    assert_eq!(leads_in(&srv, LevelId::OVERWORLD), leads_before + 1, "cutting a leash drops the lead");
}

#[test]
fn shearing_leashed_horse_cuts_leash_and_knot_without_mounting() {
    let (mut srv, mut c) = boot();
    let knot_count = |srv: &TestServer| {
        srv.server
            .level(LevelId::OVERWORLD)
            .entities
            .iter()
            .filter(|e| !e.removed && matches!(e.data, EntData::LeashKnot { .. }))
            .count()
    };
    srv.cmd("setblock 2 201 0 minecraft:spruce_fence");
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);

    let horse = srv.summon_eid("minecraft:horse", 0.5, 201.0, 0.5, "{NoAI:1b,Tame:1b}");
    attach_with_lead(&mut srv, &mut c, horse);
    srv.give(N, "lead", 1);
    c.hold(&mut srv, "lead");
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(2, 201, 0), 1);
    srv.tick_n(2);
    assert!(
        matches!(leash_of(&srv, horse).and_then(|d| d.holder), Some(LeashHolder::Knot(_))),
        "horse is tied to fence knot"
    );
    assert_eq!(knot_count(&srv), 1, "one fence knot created");

    srv.give(N, "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 8);
    let leads_before = leads_in(&srv, LevelId::OVERWORLD);

    c.interact_entity(&mut srv, horse, 0);
    c.sync(&mut srv, 4);

    assert!(leash_of(&srv, horse).is_none(), "shearing a leashed horse must cut its leash");
    assert_eq!(knot_count(&srv), 0, "cutting the last leash removes the fence knot");
    assert!(
        beichen_server::gameplay::passengers::vehicle_of(&srv.server, srv.eid(N)).is_none(),
        "shearing a leashed horse must not mount the player"
    );
    assert_eq!(leads_in(&srv, LevelId::OVERWORLD), leads_before + 1, "cutting a leash drops the lead");
}
