//! consumables.js in-process: golden apple applies absorption (effect id 21,
//! baseline amplifier 0 / duration 2400 / AbsorptionAmount 4.0) + regen
//! (id 9, amp 1, ~100t) and cooked_beef restores hunger (baseline +4 from
//! 16 → 20).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "EatA";

#[test]
fn golden_apple_applies_effects() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd("gamerule natural_health_regeneration false");

    // Pre-damage so regen has something to heal (baseline pre_health 19.5).
    srv.cmd("damage EatA 0.5 minecraft:generic");
    c.sync(&mut srv, 4);
    let hp0 = srv.health(N);
    assert!(hp0 < 20.0, "setup damage never landed");

    srv.give(N, "golden_apple", 2);
    c.until(&mut srv, "golden apples in the mirror", 3000, |c| c.inv_count("golden_apple") == 2);
    assert_eq!(c.inv_count("golden_apple"), 2, "give landed");
    c.hold(&mut srv, "golden_apple");
    c.consume(&mut srv);
    c.sync(&mut srv, 10);

    // The stack must be CONSUMED: `LivingEntity.completeUsingItem` ->
    // `ItemStack.finishUsingItem` -> `stack.consume(1, player)`.
    // A golden apple that applies its effects but keeps its count is the UHC
    // infinite-golden-apple bug, so this is asserted before the effects.
    assert_eq!(
        c.inv_count("golden_apple"),
        1,
        "eating a golden apple must consume it (2 -> 1); the effects alone are not a meal"
    );

    // Baseline `gap_absorption_effect`/`gap_regen_effect`: ids 21 + 9
    // present with amplifier/duration (21,0,2400) + (9,1,~100).
    let p = srv.player(N);
    let absorb = c
        .effects
        .get(&21)
        .copied()
        .unwrap_or_else(|| panic!("no absorption effect; effects={:?}", c.effects));
    let regen = c.effects.get(&9).copied();
    let _ = (p, regen);
    assert_eq!(absorb.0, 0, "absorption amplifier 0");
    assert!(absorb.1 > 2000, "absorption duration ~2400, got {}", absorb.1);
    assert!(c.effects.contains_key(&9), "regeneration missing: {:?}", c.effects);
    // Baseline `gap_absorption_amount`: AbsorptionAmount 4.0f.
    assert!(
        (srv.absorption(N) - 4.0).abs() < 0.01,
        "absorption = {} expected 4.0",
        srv.absorption(N)
    );

    // Regen ticks heal the damaged player (baseline `gap_regen_heals`
    // after>before); amp 1 for 100 ticks heals ~1.5 HP — settle longer.
    c.sync(&mut srv, 110);
    let hp1 = srv.health(N);
    assert!(hp1 > hp0, "regen should heal: {hp0} -> {hp1}");
}

#[test]
fn cooked_beef_restores_hunger() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.give(N, "cooked_beef", 3);
    c.sync(&mut srv, 6);
    // Drain hunger the cheap way (the bots sprint-jump with the hunger
    // effect; in-process we set the food data directly — the eat path under
    // test is identical).
    srv.set_food(N, 16, 5.0);
    c.sync(&mut srv, 4);
    assert_eq!(c.food, 16, "client mirror should track set_health");

    c.hold(&mut srv, "cooked_beef");
    c.consume(&mut srv);
    c.sync(&mut srv, 10);
    // Baseline `beef_restores_hunger`: food 16 → 20 (+4 nutrition, capped
    // at 20: 16+8=24 → wait, cooked beef is nutrition 8: 16+8 = 24 > 20 →
    // clamps to 20; baseline's 4 gain was from food=16 pre-drain to 20).
    assert_eq!(srv.food(N), 20, "food after beef: expected 20");
    assert_eq!(c.food, 20, "client mirror after beef");
    assert_eq!(srv.count_item(N, "cooked_beef"), 2, "ate exactly one");
}

/// Regression: `complete_use` → `stop_using_item` clears `DATA_LIVING_ENTITY_FLAGS`
/// inside `HealthTick` (after `PlayersTick`). `flush_post_health_player_metadata`
/// must ship `SetEntityData(LIVING_FLAGS = 0)` on the **same** tick as
/// `EntityEvent(9)` (`USE_ITEM_COMPLETE`) so continuous right-click re-eating on
/// `RTT >= 50 ms` clients is never cancelled 1 tick later.
#[test]
fn golden_apple_complete_flushes_living_flags_in_same_tick() {
    use mc_protocol::metadata::EntityDataValue;
    use mc_protocol::packets::play_clientbound_world as wp;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.give(N, "golden_apple", 2);
    c.until(&mut srv, "golden apples in mirror", 3000, |c| c.inv_count("golden_apple") == 2);
    c.hold(&mut srv, "golden_apple");
    let eid = srv.eid(N);

    c.begin_use_item(0);
    let mut saw_complete_and_flags_same_tick = false;
    for _ in 0..45 {
        c.clear_journal();
        c.sync(&mut srv, 1);
        let mut saw_event_9 = false;
        let mut saw_living_flags_zero = false;
        for (id, body) in c.packets() {
            if id == wp::EntityEvent::ID {
                let mut cur = body.as_ref();
                if let Ok(ev) = <wp::EntityEvent as mc_protocol::Decode>::decode(&mut cur)
                    && ev.entity_id == eid
                    && ev.event_id == mc_data::entity_event::USE_ITEM_COMPLETE
                {
                    saw_event_9 = true;
                }
            } else if id == wp::SetEntityData::ID {
                let mut cur = body.as_ref();
                if let Ok(ent) = <mc_protocol::VarInt as mc_protocol::Decode>::decode(&mut cur)
                    && ent.0 == eid
                    && let Ok(items) = mc_protocol::metadata::decode_packed(&mut cur)
                {
                    for item in items {
                        if item.index == 8 && matches!(item.value, EntityDataValue::Byte(0)) {
                            saw_living_flags_zero = true;
                        }
                    }
                }
            }
        }
        if saw_event_9 {
            assert!(
                saw_living_flags_zero,
                "EntityEvent(9) fired without same-tick SetEntityData(LIVING_FLAGS = 0)"
            );
            saw_complete_and_flags_same_tick = true;
            break;
        }
    }
    assert!(saw_complete_and_flags_same_tick, "golden apple never completed");
}

#[test]
fn eating_food_increments_used_scoreboard_objective() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 8);

    let foods = [
        ("used_pie", "pumpkin_pie"),
        ("used_potato", "baked_potato"),
        ("used_beef", "cooked_beef"),
    ];
    for (obj, item) in foods {
        let add = srv.cmd(&format!("scoreboard objectives add {obj} minecraft.used:minecraft.{item}"));
        assert!(add.contains("Created") || add.contains("objective"), "add {obj}: {add}");
        srv.give(N, item, 2);
        c.until(&mut srv, "food in mirror", 3000, |c| c.inv_count(item) == 2);
        srv.set_food(N, 0, 0.0);
        c.sync(&mut srv, 2);
        c.hold(&mut srv, item);
        c.consume(&mut srv);
        c.sync(&mut srv, 4);
        assert_eq!(srv.count_item(N, item), 1, "eating {item} consumed one");
        let score = srv.server.players().scoreboard.score(N, obj).map(|s| s.value);
        assert_eq!(
            score,
            Some(1),
            "eating {item} must increment minecraft.used:minecraft.{item} (obj {obj}, got {score:?})"
        );
    }
}
