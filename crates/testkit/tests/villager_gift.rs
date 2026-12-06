//! `GiveGiftToHero` (`GiveGiftToHero`) — the hero-of-the-village
//! gift of the WORK/MEET/IDLE packages
//! (`VillagerGoalPackages`). The villager walks to the hero,
//! waits 20 ticks within throwing distance and drops one roll of its
//! profession's gift table (`minecraft:gameplay/hero_of_the_village/…`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_testkit::{FakeClient, TestServer};
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "Hero";

#[test]
fn a_hero_receives_a_profession_gift() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // IDLE hours: the schedule-driven packages carry `GiveGiftToHero`
    // (`villager_schedule.json` idle 10..2000).
    srv.cmd("time set 1000");
    // A farmer: `getLootTableToThrow` resolves the profession's table
    // (`GiveGiftToHero`) — bread / pumpkin pie / cookie.
    // Preserve the intended position rather than centring integer x/z tokens
    // (`SummonCommand`, `WorldCoordinate`). The shifted
    // start changes the idle stroll and can take the villager out of gift range.
    srv.cmd("summon minecraft:villager 2.0 201 0.0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:1},Xp:1}");
    srv.tick_n(5);
    // The hero effect is the behavior's only gate (`isHero`,
    // `GiveGiftToHero`). 24000 ticks is far beyond the wait
    // below.
    let player = srv.eid(N);
    let hero = MobEffect::from_name("minecraft:hero_of_the_village").expect("hero effect");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(hero, 24000, 0, false, true, true),
    );

    // `timeUntilNextGift` starts at 600 and ticks down once per evaluation
    // (`GiveGiftToHero`); after the run starts the throw needs
    // 20 more ticks within 5 blocks.
    let mut gift = None;
    for _ in 0..800 {
        srv.tick();
        gift = srv
            .server
            .overworld()
            .entities
            .iter()
            .find_map(|e| match &e.data {
                EntData::Item { stack, .. } => Some(stack.clone()),
                _ => None,
            });
        if gift.is_some() {
            break;
        }
    }
    let stack = gift.expect("the villager throws its profession gift at the hero");
    assert!(
        matches!(
            stack.item.name(),
            "minecraft:bread" | "minecraft:pumpkin_pie" | "minecraft:cookie"
        ),
        "the farmer's gift table rolled (got {})",
        stack.item.name()
    );
}
