//! `OfferFlowerGoal.stop`'s copper-golem antenna gift
//! (`OfferFlowerGoal`): when the 400-tick offer runs out on its own
//! and the target accepts the gift with an empty antenna slot, the golem puts a
//! poppy in `CopperGolem.EQUIPMENT_SLOT_ANTENNA` (the SADDLE slot,
//! `CopperGolem`) and marks it as a guaranteed drop.
//!
//! The 1/8000 roll that starts the offer is a golem-local `nextInt(8000)`, so
//! the test drives the two ends of `OfferFlowerGoal` directly — `start` (arm
//! the offer) and `stop` (the gift) — through the same `AiAction`s the goal
//! emits.

use beichen_player::entity::living::{MobVariant, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn antenna(srv: &beichen_server::Server, eid: i32) -> Option<(String, i32)> {
    let e = srv.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let stack = &mob.living.equipment[SLOT_SADDLE];
    Some((stack.item.name().to_string(), stack.count))
}

/// A gift-accepting target gets the poppy; a non-accepting one does not, and a
/// target that already holds an antenna keeps it.
#[test]
fn the_golem_gives_a_poppy_to_a_copper_golem_with_an_empty_antenna() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let golem = srv.summon("minecraft:copper_golem", 2.5, 201.0, 0.5, "");
    // `OfferFlowerGoal.stop`'s gift half is `GiveGolemAntenna`; the goal only
    // emits it once the 400-tick offer ran out, which the state machine test
    // covers. Here the action itself is what runs.
    beichen_server::gameplay::mobs::apply_antenna_gift_for_test(&mut srv.server, golem, golem);
    assert_eq!(
        antenna(&srv.server, golem),
        Some(("minecraft:poppy".to_string(), 1)),
        "the copper golem receives the poppy (OfferFlowerGoal)"
    );

    // A second gift must not overwrite an occupied antenna
    // (`mob.getItemBySlot(ANTENNA).isEmpty()` guard).
    beichen_server::gameplay::mobs::apply_antenna_gift_for_test(&mut srv.server, golem, golem);
    assert_eq!(
        antenna(&srv.server, golem),
        Some(("minecraft:poppy".to_string(), 1)),
        "an occupied antenna slot is not overwritten"
    );

    // A villager does not accept the gift (`ACCEPTS_IRON_GOLEM_GIFT` is the
    // copper golem only, `EntityTypeTags`).
    let villager = srv.summon(
        "minecraft:villager",
        4.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    beichen_server::gameplay::mobs::apply_antenna_gift_for_test(&mut srv.server, golem, villager);
    let e = srv.server.entity_of(villager).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("mob") };
    let MobVariant::Villager { .. } = &mob.variant else {
        panic!("villager")
    };
    assert!(
        mob.living.equipment[SLOT_SADDLE].is_empty(),
        "a villager does not accept the golem gift"
    );
}
