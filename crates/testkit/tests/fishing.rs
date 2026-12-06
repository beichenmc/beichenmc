//! Fishing rod + `FishingHook` (26.1.2).
//!
//! Vanilla anchors:
//! - `FishingRodItem.use` (`FishingRodItem`) — cast/retrieve.
//! - `FishingHook` (`FishingHook`).
//! - `EnchantmentHelper.getFishingLuckBonus`/`getFishingTimeReduction`
//!   (`EnchantmentHelper`).
//!
//! The loot assertions use the `quality`/`luck` weight rule
//! (`EntryBase.getWeight = max(floor(weight + quality*luck), 0)`,
//! `mc-loot` `eval.rs:795-797`) so the pool choice is deterministic:
//! - `luck = 50, !open_water`: junk (10-100) and treasure (5+100, excluded by
//!   its `fishing_hook` predicate) both weigh 0, fish (85-50) is the only
//!   pick → a fish-table item.
//! - `luck = 200, open_water`: junk/fish clamp to 0, treasure weighs 405 →
//!   a treasure-table item.
//! That pair proves the right table AND the open-water predicate plumbing.

use beichen_player::entity::store::{EntData, FishHookState};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "Fish";

/// Boot, platform, survival player at (0.5, 201, 0.5).
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// A stone basin with an open water surface: stone ring at x/z 0 and 12
/// (y 201..204), water inside (y 201..204), air above.
fn build_pool(srv: &mut TestServer) {
    srv.cmd("fill 0 201 0 12 204 12 minecraft:stone");
    srv.cmd("fill 1 201 1 11 204 11 minecraft:water");
}

/// Stand on a 1x1 pillar in the pool's middle, looking down-forward (+Z,
/// pitch 45°) so the cast lands in water within a few ticks.
fn stand_over_pool(srv: &mut TestServer) {
    srv.cmd("setblock 6 204 6 minecraft:stone");
    srv.tp(N, 6.5, 205.0, 6.5);
}

/// Look at a point inside the pool (client rotation packet → the cast uses
/// the same angles vanilla would).
fn aim_into_pool(c: &mut FakeClient, srv: &mut TestServer) {
    c.look_at(srv, Vec3::new(6.5, 202.0, 12.0));
}

/// The bobber the rod will act on: `Player.fishing` (`FishingHook`)
/// — the entity `retrieve` reads.
fn bobber(srv: &TestServer) -> Option<i32> {
    let eid = srv
        .server
        .players.players
        .values()
        .find(|p| p.identity.name == N)
        .and_then(|p| p.fishing)?;
    matches!(
        srv.server.entity_of(eid).map(|e| &e.data),
        Some(EntData::FishingBobber { .. })
    )
    .then_some(eid)
}

fn set_hook(
    srv: &mut TestServer,
    eid: i32,
    f: impl FnOnce(
        &mut i32,
        &mut i32,
        &mut bool,
        &mut Option<i32>,
        &mut FishHookState,
    ),
) {
    let Some(e) = srv.server.entity_of_mut(eid) else {
        panic!("bobber {eid} gone");
    };
    let EntData::FishingBobber {
        nibble,
        luck,
        open_water,
        hooked_in,
        state,
        ..
    } = &mut e.data
    else {
        panic!("not a bobber");
    };
    f(nibble, luck, open_water, hooked_in, state);
}

/// `FishingRodItem.use` → `new FishingHook(player, …)`; the hook reaches
/// water and flips to BOBBING (`FishingHook`).
#[test]
fn rod_cast_lands_in_water_and_bobs() {
    let (mut srv, mut c) = boot();
    build_pool(&mut srv);
    stand_over_pool(&mut srv);
    c.sync(&mut srv, 4);
    srv.give(N, "fishing_rod", 1);
    c.hold(&mut srv, "fishing_rod");
    c.sync(&mut srv, 2);
    aim_into_pool(&mut c, &mut srv);

    // Right-click: cast.
    c.use_item(&mut srv, 0);
    srv.tick_n(1);
    let eid = bobber(&srv).expect("bobber spawned by the cast");
    // Owner link (`FishingHook.updateOwnerInfo`).
    assert_eq!(srv.player(N).fishing, Some(eid), "Player.fishing = hook");
    // The cast leaves toward +Z and down (`look_at`: yaw 0, pitch ~40°). The
    // launch vector is `dir * (0.6/len + triangle(0.5, 0.0103365))` per axis
    // (`FishingHook`), but its speed is not asserted: `use_item`
    // waits for the block-change ack by ticking the server, so the hook has
    // been ticked an unfixed number of times here. After three ticks it is
    // already in the pool and the water branch scales the velocity to
    // (0, -0.147, 0.244) (`FishingHook`). Where the hook sits
    // relative to its launch point does not depend on that count.
    {
        let e = srv.server.entity_of(eid).unwrap();
        assert!(e.pos.z > 7.0, "cast flies forward, pos={:?}", e.pos);
        assert!(e.pos.y < 206.0, "cast flies downward, pos={:?}", e.pos);
    }
    srv.tick_until("bobber reaches water", 200, move |s| {
        matches!(
            s.entity_of(eid).map(|e| &e.data),
            Some(EntData::FishingBobber { state: FishHookState::Bobbing, .. })
        )
    });
    // Still owned and alive in the water.
    assert!(bobber(&srv).is_some(), "bobber survives in water");
}

/// `FishingHook.pullEntity` (`FishingHook`): retrieve on a
/// hooked entity adds `(owner - hook) * 0.1` to its velocity, and the rod
/// takes 5 durability (`retrieve` returns 5 for a non-item entity).
#[test]
fn rod_retrieve_pulls_hooked_entity_by_vanilla_vector() {
    let (mut srv, mut c) = boot();
    build_pool(&mut srv);
    stand_over_pool(&mut srv);
    c.sync(&mut srv, 4);
    srv.give(N, "fishing_rod", 1);
    c.hold(&mut srv, "fishing_rod");
    c.sync(&mut srv, 2);
    aim_into_pool(&mut c, &mut srv);

    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    let hook = bobber(&srv).expect("bobber");
    // Summon a cow on the platform and pin it as the hooked entity (the
    // real `onHitEntity` path is exercised by the live oracle diff; here the
    // pull vector is the unit under test).
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    srv.cmd("summon minecraft:cow 10.5 205.0 -2.5 {}");
    let cow = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:cow")
        .map(|e| e.eid)
        .expect("cow summoned");
    set_hook(&mut srv, hook, |_, _, _, hooked_in, state| {
        *hooked_in = Some(cow);
        *state = FishHookState::HookedInEntity;
    });
    for t in 0..3 {
        srv.tick();
        if let Some(e) = srv.server.entity_of(hook) {
            if let EntData::FishingBobber { state, hooked_in, .. } = &e.data {
                println!("pull t{t}: {state:?} hooked={hooked_in:?} pos={:?}", e.pos);
            }
        } else {
            println!("pull t{t}: hook gone (fishing={:?})", srv.player(N).fishing);
        }
    }

    // Expected vector: (owner.feet - hook.feet) * 0.1.
    let hook_feet = srv.server.entity_of(hook).unwrap().feet_pos();
    let owner = srv.player(N).pos;
    let expect = Vec3::new(
        (owner.x - hook_feet.x) * 0.1,
        (owner.y - hook_feet.y) * 0.1,
        (owner.z - hook_feet.z) * 0.1,
    );
    let vel_before = srv.server.entity_of(cow).unwrap().vel;
    let rod_slot = srv.find_slot(N, "fishing_rod").expect("rod in inventory");
    // The retrieve: `FishingRodItem.use`'s second-activation branch. The
    // pull vector must be read in the same tick — a packet-path retrieve's
    // ack round-trip lets the target's own physics tick damp the velocity
    // (0.91 air drag) before it can be observed — so this one stays an
    // in-process `items::use_item` call.
    let player_eid = srv.eid(N);
    beichen_server::gameplay::items::use_item(&mut srv.server, player_eid, 0);
    let vel_after = srv.server.entity_of(cow).unwrap().vel;
    let delta = Vec3::new(
        vel_after.x - vel_before.x,
        vel_after.y - vel_before.y,
        vel_after.z - vel_before.z,
    );
    assert!(
        (delta.x - expect.x).abs() < 1e-9
            && (delta.y - expect.y).abs() < 1e-9
            && (delta.z - expect.z).abs() < 1e-9,
        "pull vector {delta:?} != expected {expect:?}"
    );
    // The retrieve discards the bobber (reaped next tick) and the removal
    // clears `Player.fishing`.
    srv.tick_n(1);
    assert!(srv.player(N).fishing.is_none(), "Player.fishing cleared");
    assert!(srv.server.entity_of(hook).is_none(), "bobber discarded");
    // 5 durability (`dmg = hookedIn instanceof ItemEntity ? 3 : 5`).
    let dmg = damage_of(&srv, N, rod_slot);
    assert_eq!(dmg, Some(5), "rod took the vanilla 5 damage");
}

/// The retrieve loot roll goes through `minecraft:gameplay/fishing`
/// (`FishingHook`) with the hook's open-water flag driving the
/// treasure pool's `entity_properties` predicate.
#[test]
fn fishing_loot_roll_uses_gameplay_fishing_table() {
    let (mut srv, mut c) = boot();
    build_pool(&mut srv);
    stand_over_pool(&mut srv);
    c.sync(&mut srv, 4);
    srv.give(N, "fishing_rod", 1);
    c.hold(&mut srv, "fishing_rod");
    c.sync(&mut srv, 2);
    aim_into_pool(&mut c, &mut srv);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    let hook = bobber(&srv).expect("bobber");

    // Case 1: a bite with the treasure pool excluded (open water false):
    // only the fish sub-table can win at luck 50.
    set_hook(&mut srv, hook, |nibble, luck, open_water, _, _| {
        *nibble = 20;
        *luck = 50;
        *open_water = false;
    });
    c.use_item(&mut srv, 0);
    let fish_items: Vec<String> = item_names(&srv);
    assert_eq!(fish_items.len(), 1, "one fish-table drop, got {fish_items:?}");
    assert!(
        FISH.contains(&fish_items[0].as_str()),
        "expected a fish-table item, got {}",
        fish_items[0]
    );

    // Case 2: open water true at luck 200 — junk (10 - 2*200) and fish
    // (85 - 200) clamp to 0 weight, so ONLY the treasure sub-table can win.
    // The case-1 drop must be reaped before the second cast: a live drop in
    // the flight path gets legitimately hooked (`hooked_in` branch, no loot).
    let old: Vec<i32> = srv.item_entities().iter().map(|(eid, _)| *eid).collect();
    for eid in old {
        if let Some(e) = srv.server.entity_of_mut(eid) {
            e.removed = true;
        }
    }
    srv.tick_n(1);
    c.use_item(&mut srv, 0); // fresh cast, real packet path
    srv.tick_n(2);
    let hook2 = bobber(&srv).expect("second bobber");
    set_hook(&mut srv, hook2, |nibble, luck, open_water, _, _| {
        *nibble = 20;
        *luck = 200;
        *open_water = true;
    });
    // The retrieve waits on the ack round-trip, so `catching_fish` ticks run
    // in between and re-evaluate `openWater &&= calculateOpenWater(hookPos)`
    // (`FishingHook`). The 5x5 water plane must be clear of the
    // rim *and* the player's stand pillar at (6,6) — park the bobber in the
    // pool's south-west quarter so the flag survives the intervening ticks
    // (the earlier edge-landing failure was the engine behaving exactly
    // like vanilla).
    {
        let e = srv.server.entity_of_mut(hook2).expect("hook2");
        e.pos = Vec3::new(3.5, 204.99, 9.5);
        e.vel = Vec3::default();
    }
    c.use_item(&mut srv, 0);
    let treasure_items: Vec<String> = item_names(&srv);
    assert_eq!(
        treasure_items.len(),
        1,
        "one treasure-table drop, got {treasure_items:?}"
    );
    assert!(
        TREASURE.contains(&treasure_items[0].as_str()),
        "expected a treasure-table item, got {}",
        treasure_items[0]
    );
    // `dmg = 1` per nibbled retrieve (`FishingHook`): both cases
    // landed a bite, so the rod shows 2 total damage.
    let rod_slot = srv.find_slot(N, "fishing_rod").expect("rod in inventory");
    assert_eq!(damage_of(&srv, N, rod_slot), Some(2), "rod took 1+1 damage");
}


/// `minecraft:gameplay/fishing/treasure` pool members.
const TREASURE: &[&str] = &[
    "minecraft:name_tag",
    "minecraft:saddle",
    "minecraft:bow",
    "minecraft:fishing_rod",
    // The table's `minecraft:book` entry goes through `enchant_with_levels`, which turns a
    // book into an enchanted book (`EnchantmentHelper.enchantItem`, EnchantmentHelper).
    "minecraft:enchanted_book",
    "minecraft:nautilus_shell",
];

/// `minecraft:gameplay/fishing/fish` pool members.
const FISH: &[&str] = &[
    "minecraft:cod",
    "minecraft:salmon",
    "minecraft:tropical_fish",
    "minecraft:pufferfish",
];

/// Ground item names in the overworld.
fn item_names(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

/// Damage-component value of the named item in a player's inventory.
fn damage_of(srv: &TestServer, name: &str, slot: usize) -> Option<i32> {
    let p = srv
        .server
        .players.players
        .values()
        .find(|p| p.identity.name == name)?;
    let stack = p.inventory.slots.get(slot)?.0.as_ref()?;
    match stack.patch.get_named("damage") {
        Some(mc_protocol::item::DataComponent::Int(v)) => Some(*v),
        _ => None,
    }
}

