//! Coverage for the drop paths the review of 50eed482 flagged:
//! - the wither's Nether star (`WitherBoss.dropCustomDeathLoot`, `WitherBoss`);
//! - a container's stacks (`Containers.dropItemStack`, `Containers`): positions in the
//!   block, the constructor's own draws and the level-random triangle velocity;
//! - the piglin barter throw (`BehaviorUtils.throwItem`): pickup delay 10 (`ItemEntity`);
//! - the villager gift throw (`BehaviorUtils.throwItem` from `GiveGiftToHero`): origin at the hand,
//!   velocity toward the target's feet, pickup delay 10;
//! - the trident's pickup drop (`AbstractArrow.spawnAtLocation(level, pickup, 0.1F)`).

use beichen_player::entity::living::{MobVariant, SLOT_OFFHAND};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

const N: &str = "DropReview";

fn stack(name: &str, count: i32) -> ItemStack {
    let item = mc_data::item::Item::from_name(name).expect(name);
    ItemStack { item, count, patch: Default::default() }
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn mob_of(srv: &TestServer, type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("a {type_name}"))
}

/// Overworld item entities as `(name, centre position, velocity, pickup delay)`.
fn items(srv: &TestServer) -> Vec<(String, Vec3, Vec3, i32)> {
    srv.item_entities()
        .into_iter()
        .filter_map(|(eid, _)| {
            let e = srv.server.entity_of(eid)?;
            match &e.data {
                EntData::Item { stack, pickup_delay, .. } => {
                    Some((stack.item.name().to_string(), e.pos, e.vel, *pickup_delay))
                }
                _ => None,
            }
        })
        .collect()
}

#[test]
fn a_wither_drops_its_nether_star_at_its_feet_with_extended_lifetime() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:wither 12.5 201 12.5 {NoAI:1b}");
    srv.tick_n(2);
    let wither = mob_of(&srv, "minecraft:wither");
    // The wither's invulnerability window would turn the hit away (`WitherBoss.hurtServer`).
    if let Some(e) = srv.server.entity_of_mut(wither) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Wither { invulnerable_ticks, .. } = &mut m.variant {
                *invulnerable_ticks = 0;
            }
        }
    }
    hurt_mob(&mut srv.server, wither, &mk_simple_source("minecraft:generic"), 1000.0, None);

    let star: Vec<(f64, f64, i32, i32)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| {
            let e = srv.server.entity_of(eid)?;
            match &e.data {
                EntData::Item { stack, pickup_delay, age, .. } if stack.item.name() == "minecraft:nether_star" => {
                    Some((e.pos.x, e.pos.z, *pickup_delay, *age))
                }
                _ => None,
            }
        })
        .collect();
    assert_eq!(star.len(), 1, "one nether star: {star:?}");
    let (x, z, pickup, age) = star[0];
    assert!((x - 12.5).abs() < 1e-6 && (z - 12.5).abs() < 1e-6, "the star spawns at the wither, exactly: {x}, {z}");
    assert_eq!(pickup, 10, "spawnAtLocation's default pickup delay");
    assert_eq!(age, -6000, "setExtendedLifetime (ItemEntity)");
}

#[test]
fn a_container_spills_its_stacks_inside_its_block_with_the_vanilla_random_draws() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:chest_minecart 0.5 201 2.5 {}");
    srv.tick_n(2);
    let cart = mob_of(&srv, "minecraft:chest_minecart");
    if let Some(e) = srv.server.entity_of_mut(cart) {
        if let EntData::Minecart(c) = &mut e.data {
            c.items = vec![stack("minecraft:diamond", 40), stack("minecraft:iron_ingot", 25)];
        }
    }
    srv.tick_n(1);

    // The level random, read before the drop: replaying it gives the expected number of draws.
    let before = srv.server.overworld().world_ticks.random.clone();
    beichen_server::gameplay::chest_loot::drop_entity_contents(&mut srv.server, cart);
    let after = srv.server.overworld_mut().world_ticks.random.next_int_bound(1 << 20);

    // Replay `dropItemStack` for each stack: the spot (three doubles), then per split `nextInt(21)`
    // and the six triangle doubles (`Containers`).
    let mut replay = before.clone();
    for count in [40, 25] {
        let _ = (replay.next_double(), replay.next_double(), replay.next_double());
        let mut left = count;
        while left > 0 {
            let n = replay.next_int_bound(21) + 10;
            for _ in 0..6 {
                let _ = replay.next_double();
            }
            left -= n.min(left);
        }
    }
    let expected = replay.next_int_bound(1 << 20);
    assert_eq!(after, expected, "the level random advances by exactly the vanilla draws");

    // Positions: `floor(x) + nextDouble * 0.75 + 0.125` per axis, the feet at `floor(y)`; the store
    // holds the centre (+0.125). The triangle velocity is `mean + 0.11485 * (nextDouble - nextDouble)`.
    let spilled = items(&srv);
    assert!(!spilled.is_empty(), "the minecart spills its stacks");
    for (name, pos, vel, pickup) in &spilled {
        assert!(name == "minecraft:diamond" || name == "minecraft:iron_ingot", "{name}");
        // `floor(x) + nextDouble * 0.75 + 0.125` per horizontal axis (the cart sits at x 0.5, z 2.5, so the
        // block is x in [0, 1), z in [2, 3)); the feet at `floor(y)`, the store holds the centre (+0.125).
        assert!((0.125..0.875).contains(&pos.x) && (2.125..2.875).contains(&pos.z), "inside the block: {pos:?}");
        assert!((201.125..201.875).contains(&pos.y), "on the block's floor: {pos:?}");
        assert!(vel.x.abs() <= 2.0 * 0.11485 + 1e-9, "horizontal triangle: {vel:?}");
        assert!((vel.y - 0.2).abs() <= 2.0 * 0.11485 + 1e-9, "vertical triangle around 0.2: {vel:?}");
        assert_eq!(*pickup, 0, "a bare constructor (pickup 0)");
    }
    // Each stack is one `dropItemStack` call: its pieces share the spot.
    let diamond_spots: Vec<Vec3> = spilled.iter().filter(|s| s.0 == "minecraft:diamond").map(|s| s.1).collect();
    assert!(diamond_spots.windows(2).all(|w| w[0] == w[1]), "all diamond pieces share one spot: {diamond_spots:?}");
}

#[test]
fn a_piglin_barter_throw_is_picked_up_after_ten_ticks() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:piglin 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let piglin = mob_of(&srv, "minecraft:piglin");
    let mut thrown = Vec::new();
    for _ in 0..300 {
        if let Some(e) = srv.server.entity_of_mut(piglin) {
            if let EntData::Mob(m) = &mut e.data {
                m.living.equipment[SLOT_OFFHAND] = stack("minecraft:gold_ingot", 1);
            }
        }
        let ids_before: std::collections::HashSet<i32> = srv.item_entities().into_iter().map(|(e, _)| e).collect();
        beichen_server::gameplay::mobs::piglin::stop_holding_off_hand(&mut srv.server, piglin, true);
        thrown = srv
            .item_entities()
            .into_iter()
            .map(|(e, _)| e)
            .filter(|e| !ids_before.contains(e))
            .collect();
        if !thrown.is_empty() {
            break;
        }
    }
    assert!(!thrown.is_empty(), "the barter table yields an item within 300 tries");
    for eid in thrown {
        let delay = match &srv.server.entity_of(eid).expect("item").data {
            EntData::Item { pickup_delay, .. } => *pickup_delay,
            _ => panic!("an item"),
        };
        assert_eq!(delay, 10, "BehaviorUtils.throwItem → setDefaultPickUpDelay (ItemEntity)");
    }
}

#[test]
fn a_villagers_gift_leaves_its_hand_and_flies_toward_the_player_feet() {
    let (mut srv, _c) = boot();
    // The villager stands 2 blocks south of the player, in the player's chunk (no extra teleport: a
    // chunk wait under load made that flaky).
    srv.cmd("summon minecraft:villager 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let villager = mob_of(&srv, "minecraft:villager");
    let eye = match &srv.server.entity_of(villager).expect("villager").data {
        EntData::Mob(m) => f64::from(m.eye_height()),
        _ => panic!("a villager is a mob"),
    };
    let player = srv.eid(N);
    let table = "minecraft:gameplay/hero_of_the_village/armorer_gift";
    beichen_server::gameplay::raids::give_gift(&mut srv.server, villager, player, table);

    let gifts: Vec<(f64, f64, f64, Vec3, i32)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| {
            let e = srv.server.entity_of(eid)?;
            match &e.data {
                EntData::Item { stack, pickup_delay, .. } if stack.item.name().starts_with("minecraft:chainmail") => {
                    Some((e.pos.x, e.pos.z, e.pos.y, e.vel, *pickup_delay))
                }
                _ => None,
            }
        })
        .collect();
    assert_eq!(gifts.len(), 1, "the armorer gift is one chainmail piece: {gifts:?}");
    let (x, z, y, vel, pickup) = gifts[0];
    assert!((x - 0.5).abs() < 1e-6 && (z - 2.5).abs() < 1e-6, "the gift leaves the villager, exactly: {x}, {z}");
    // The hand is `getEyeY() - 0.3` above the feet; the item's centre is half an item higher.
    let hand_feet = 201.0 + eye - 0.3;
    assert!((y - (hand_feet + 0.125)).abs() < 1e-6, "the gift leaves the hand: {y} vs {}", hand_feet + 0.125);
    // The target is the player's feet, 2 blocks north (-z) of the villager's: `normalize(dir) * 0.3`.
    assert!(vel.x.abs() < 1e-9 && vel.y.abs() < 1e-9, "no sideways or vertical component: {vel:?}");
    assert!((vel.z + 0.3).abs() < 1e-9, "the velocity is 0.3 toward the player: {vel:?}");
    assert_eq!(pickup, 10, "setDefaultPickUpDelay (ItemEntity)");
}

#[test]
fn a_trident_whose_owner_is_gone_drops_at_its_feet_plus_a_tenth_of_a_block() {
    let (mut srv, _c) = boot();
    let eid = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Trident {
            base_damage: 8.0,
            pickup: 1,
            life: 0,
            loyalty: 1,
            owner: Some(-999),
            dealt: true,
            in_ground: false,
            in_ground_time: 0,
            no_physics: true,
            return_ticks: 0,
            stack: stack("minecraft:trident", 1),
        },
        Vec3::new(0.5, 201.5, 0.5),
        Vec3::new(0.0, 0.0, 0.0),
        0.0,
        0.0,
        Some(-999),
    );
    let feet = srv.server.entity_of(eid).expect("trident").feet_pos();
    srv.tick();

    let drops: Vec<(f64, f64, f64)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| {
            let e = srv.server.entity_of(eid)?;
            match &e.data {
                EntData::Item { stack, .. } if stack.item.name() == "minecraft:trident" => Some((e.pos.x, e.pos.z, e.pos.y)),
                _ => None,
            }
        })
        .collect();
    assert_eq!(drops.len(), 1, "one trident drops: {drops:?}");
    let (x, z, y) = drops[0];
    assert!((x - 0.5).abs() < 1e-6 && (z - 0.5).abs() < 1e-6, "the trident drops at its own x and z: {x}, {z}");
    let want = feet.y + 0.1 + 0.125;
    assert!((y - want).abs() < 1e-6, "AbstractArrow.spawnAtLocation(..., 0.1F): feet + 0.1 (+ the item half): {y} vs {want}");
}
