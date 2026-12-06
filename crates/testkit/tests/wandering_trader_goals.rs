//! The wandering trader's goal set — `WanderingTrader.registerGoals`
//! (`WanderingTrader`): `UseItemGoal` (the invisibility potion at
//! night, the milk bucket by day), `TradeWithPlayerGoal`,
//! `LookAtTradingPlayerGoal`, the seven `AvoidEntityGoal`s, `PanicGoal`,
//! `WanderToPositionGoal` (with its `wander_target` save/load), the stroll and
//! the two look goals.
//!
//! The trader is a goal mob, so every behaviour here is the vanilla goal
//! selector's — the villager's brain is not involved.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::Server;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "WTGoals";

fn trader(server: &Server) -> Option<i32> {
    server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:wandering_trader" && !e.removed)
        .map(|e| e.eid)
}

fn mob_of<'a>(server: &'a Server, eid: i32) -> &'a beichen_player::entity::living::MobData {
    let e = server.overworld().entities.get(eid).expect("trader live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    mob
}

fn main_hand(server: &Server, eid: i32) -> String {
    mob_of(server, eid).living.equipment[beichen_player::entity::living::SLOT_MAINHAND]
        .item
        .name()
        .to_string()
}

fn has_invisibility(server: &Server, eid: i32) -> bool {
    mob_of(server, eid)
        .living
        .effects
        .contains_key(&beichen_server::gameplay::health::effect_id("minecraft:invisibility"))
}

fn wander_target(server: &Server, eid: i32) -> Option<mc_data::math::BlockPos> {
    match &mob_of(server, eid).variant {
        MobVariant::WanderingTrader { wander_target, .. } => *wander_target,
        _ => panic!("not a wandering trader"),
    }
}

fn set_wander_target(server: &mut Server, eid: i32, target: Option<mc_data::math::BlockPos>) {
    let e = server.overworld_mut().entities.get_mut(eid).expect("trader live");
    let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
    if let MobVariant::WanderingTrader { wander_target, .. } = &mut mob.variant {
        *wander_target = target;
    }
}

fn summon(srv: &mut TestServer, x: i32, z: i32) -> i32 {
    let out = srv.cmd(&format!(
        "summon minecraft:wandering_trader {x} 201 {z} {{DespawnDelay:0}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.tick_n(2);
    trader(&srv.server).expect("the trader is live")
}

/// `WanderingTrader.registerGoals` registers the whole set: the goal selector
/// holds Float(0) + two UseItem(0) + TradeWithPlayer(1) + seven Avoid(1) +
/// Panic(1) + LookAtTradingPlayer(1) + WanderToPosition(2) +
/// MoveTowardsRestriction(4) + stroll(8) + Interact(9) + LookAtPlayer(10)
/// — 18 goals (`WanderingTrader`).
#[test]
fn the_trader_registers_the_vanilla_goal_set() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let eid = summon(&mut srv, 0, 0);
    let goals = &mob_of(&srv.server, eid).ai.goals.available;
    assert_eq!(goals.len(), 18, "the 18 goals of `WanderingTrader.registerGoals`");
    let priorities: Vec<i32> = goals.iter().map(|g| g.priority).collect();
    assert_eq!(
        priorities,
        vec![0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 4, 8, 9, 10],
        "the priorities of `WanderingTrader`"
    );
}

/// `WanderingTrader`: two `UseItemGoal`s at priority 0 — the
/// invisibility potion while it is dark outside and the trader is visible, the
/// milk bucket while it is bright and the trader is invisible. The mob drinks
/// (`main_hand = minecraft:potion`, `is_using_item`) and the potion applies
/// INVISIBILITY on completion.
#[test]
fn the_trader_drinks_the_invisibility_potion_at_night() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv, 0, 3);
    // Night: `Level.isDarkOutside()` (`Level`).
    srv.cmd("time set 18000");
    srv.tick_n(2);
    c.until_server(&mut srv, "the trader holds the invisibility potion", 300, |s| {
        has_invisibility(s, eid) || main_hand(s, eid) == "minecraft:potion"
    });
    c.until_server(&mut srv, "the potion lands INVISIBILITY", 300, |s| {
        has_invisibility(s, eid)
    });
    c.until_server(&mut srv, "the main hand empties after the drink", 300, |s| {
        main_hand(s, eid) == "minecraft:air" || main_hand(s, eid).is_empty()
    });

    // Day: the milk bucket clears it, and the hand empties again.
    srv.cmd("time set 6000");
    srv.tick_n(2);
    c.until_server(&mut srv, "the trader holds the milk bucket by day", 300, |s| {
        !has_invisibility(s, eid) || main_hand(s, eid) == "minecraft:milk_bucket"
    });
    c.until_server(&mut srv, "the milk clears INVISIBILITY", 300, |s| {
        !has_invisibility(s, eid)
    });
    // `LivingEntity.startUsingItem` (`LivingEntity`) sends one `SetEquipment`
    // entry for the use hand, not the full seven-slot set `SetMainHand` broadcasts.
    c.sync(&mut srv, 4);
    let milk_hand_only = c
        .all::<mc_protocol::packets::play_clientbound_world::SetEquipment>()
        .iter()
        .any(|m| {
            m.entity == eid
                && m.slots.len() == 1
                && m.slots[0].slot == mc_protocol::item::EquipmentSlot::MainHand
                && m.slots[0].stack.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:milk_bucket")
        });
    assert!(milk_hand_only, "the milk drink sends the main-hand slot alone");
}

/// `TradeWithPlayerGoal` (`TradeWithPlayerGoal`): with the trade
/// screen open the trader stops and looks at the player
/// (`LookAtTradingPlayerGoal`), and closing the screen ends the trade.
#[test]
fn a_trading_player_holds_the_trader_and_it_looks_at_them() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv, 0, 3);
    c.interact_entity(&mut srv, eid, 0);
    c.until_server(&mut srv, "the trade screen opens", 400, |s| {
        beichen_server::gameplay::merchant::is_trading(s, eid)
    });
    // `TradeWithPlayerGoal.start` stops the navigation.
    c.until_server(&mut srv, "the trader stands still for the trade", 200, |s| {
        mob_of(s, eid).ai.navigation.is_done()
    });
    // `LookAtTradingPlayerGoal` (`LookAtTradingPlayerGoal`) holds
    // LOOK: its priority-1 goal is the one running on that flag, and the look
    // control turned the head toward the player.
    c.until_server(&mut srv, "the trading-player look goal runs", 300, |s| {
        let goals = &mob_of(s, eid).ai.goals.available;
        goals.iter().filter(|g| g.running).any(|g| g.priority == 1)
    });
    c.until_server(&mut srv, "the head turns toward the trading player", 300, |s| {
        // The trader is summoned at z = 3 and the player stands at z = 0.5, so
        // the look target is due north (yaw ±180) while the trader spawns
        // facing +z (yaw 0): the head must have turned past 90 degrees
        // (`LookControl` turns at `head_rot_speed` per tick).
        let mob = mob_of(s, eid);
        mob.ai.state.y_head_rot.abs() > 90.0
    });
    c.close_menu(&mut srv);
    c.until_server(&mut srv, "closing the screen ends the trade", 200, |s| {
        !beichen_server::gameplay::merchant::is_trading(s, eid)
    });
}

/// `WanderingTrader.addAdditionalSaveData`/`readAdditionalSaveData`
/// (`WanderingTrader`): `wander_target` round-trips through NBT
/// and a trader without one saves no key.
#[test]
fn the_wander_target_round_trips_through_nbt() {
    use beichen_player::entity::nbt::{entity_from_nbt, entity_to_nbt, EntityLoad};
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let eid = summon(&mut srv, 0, 0);
    // `output.storeNullable("wander_target", …)` — absent by default.
    let saved = entity_to_nbt(srv.server.overworld().entities.get(eid).expect("trader"));
    let EntityLoad::Live(loaded) = entity_from_nbt(&saved) else {
        panic!("the trader reloaded as opaque");
    };
    let EntData::Mob(restored) = &loaded.data else { panic!("not a mob") };
    assert!(matches!(
        &restored.variant,
        MobVariant::WanderingTrader { wander_target: None, .. }
    ), "a trader without a target saves no `wander_target`");

    set_wander_target(&mut srv.server, eid, Some(mc_data::math::BlockPos::new(7, 202, -9)));
    let saved = entity_to_nbt(srv.server.overworld().entities.get(eid).expect("trader"));
    let EntityLoad::Live(loaded) = entity_from_nbt(&saved) else {
        panic!("the trader reloaded as opaque");
    };
    let EntData::Mob(restored) = &loaded.data else { panic!("not a mob") };
    assert_eq!(
        match &restored.variant {
            MobVariant::WanderingTrader { wander_target, .. } => *wander_target,
            _ => panic!("not a wandering trader"),
        },
        Some(mc_data::math::BlockPos::new(7, 202, -9)),
        "`wander_target` round-trips (`WanderingTrader`)"
    );
}

/// `WanderingTrader.WanderToPositionGoal` (`WanderingTrader`): a
/// `wander_target` further than 2 blocks away starts the goal and the trader
/// walks toward it; the goal's `stop` clears the target
/// (`setWanderTarget(null)`).
#[test]
fn the_trader_walks_to_its_wander_target() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv, 0, 0);
    let start = srv.server.overworld().entities.get(eid).expect("trader").pos;
    // 12 blocks east: `isTooFarAway(pos, 2.0)` holds, and the 10-block step
    // branch runs on the first tick.
    set_wander_target(&mut srv.server, eid, Some(mc_data::math::BlockPos::new(12, 201, 0)));
    c.until_server(&mut srv, "the trader walks east toward the target", 400, |s| {
        s.overworld().entities.get(eid).is_some_and(|e| e.pos.x > start.x + 2.0)
    });
    // `WanderToPositionGoal.stop` clears the target and stops the navigation.
    c.until_server(&mut srv, "the goal clears `wander_target` on stop", 600, |s| {
        wander_target(s, eid).is_none()
    });
}

/// `PanicGoal` fires for the trader: a `PANIC_CAUSES` hit
/// (`DamageTypeTags.PANIC_CAUSES`) sets `last_damage_panics` in the damage
/// pipeline and the goal starts (`PanicGoal`); the tag expires
/// after 40 ticks (`getLastDamageSource`, `LivingEntity`).
#[test]
fn a_panicking_hit_starts_the_traders_panic_goal() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv, 0, 2);
    c.until_server(&mut srv, "the trader is within reach", 200, |s| {
        s.overworld().entities.get(eid).is_some_and(|e| e.pos.z > -2.0)
    });
    assert!(
        !mob_of(&srv.server, eid).ai.state.last_damage_panics,
        "no panic before the hit"
    );
    c.attack(&mut srv, eid);
    c.until_server(&mut srv, "the player hit sets `last_damage_panics`", 200, |s| {
        mob_of(s, eid).ai.state.last_damage_panics
    });
    // `PanicGoal.shouldPanic` now holds, so the goal starts and the
    // trader runs (`PathfinderMob.isPanicking`, `PathfinderMob`).
    c.until_server(&mut srv, "the trader panics and runs", 200, |s| {
        mob_of(s, eid).ai.state.is_panicking
    });
    // `getLastDamageSource()`'s 40-tick staleness window.
    c.until_server(&mut srv, "the panic cause expires after 40 ticks", 300, |s| {
        !mob_of(s, eid).ai.state.last_damage_panics
    });
}

/// The `PANIC_CAUSES` writer is not trader-specific: `hurt_mob` fills
/// `PathMob::last_damage_panics` for every mob, so `PanicGoal` now fires for
/// the whole family that registers it (`farm.rs`, `pets.rs`, `misc.rs`,
/// `water.rs`, `strider.rs`, `horse.rs` — chicken, cow, pig, sheep, rabbit,
/// wolf, cat, ocelot, fox, parrot, turtle, polar bear, panda, goat, axolotl,
/// frog, armadillo, squids/dolphin/cod/salmon/tropical fish/pufferfish,
/// strider, horse/donkey/mule/camel and the trader). Before this slice the
/// field had no writer at all, so `PanicGoal.canUse` always returned false.
#[test]
fn a_hit_starts_the_panic_goal_of_every_panicking_mob() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode survival {N}"));
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:chicken 0 201 2 {NoAI:0b}");
    assert!(out.contains("Summoned"), "summon chicken failed: {out}");
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:chicken" && !e.removed)
        .map(|e| e.eid)
        .expect("the chicken is live");
    assert!(
        !mob_of(&srv.server, eid).ai.state.last_damage_panics,
        "no panic cause before the hit"
    );
    c.attack(&mut srv, eid);
    c.until_server(&mut srv, "the hit marks the chicken panicking", 200, |s| {
        mob_of(s, eid).ai.state.last_damage_panics
    });
    // `PanicGoal` at priority 1 (`farm.rs`'s `PanicGoal::new(1.4)` for the
    // chicken) takes the MOVE flag and runs.
    c.until_server(&mut srv, "the chicken's PanicGoal runs", 200, |s| {
        mob_of(s, eid).ai.state.is_panicking
    });
}
