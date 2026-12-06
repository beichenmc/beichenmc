//! `Mob.doHurtTarget`'s bee tail — `Bee.doHurtTarget` (`Bee`), reached through the
//! `"minecraft:bee"` arm of [`beichen_server::gameplay::mobs::do_hurt_target`] (the AI's
//! `MeleeAttackGoal.checkAndPerformAttack` → `Mob.doHurtTarget` path). A landed sting:
//!
//! * writes `DATA_STINGER_COUNT_ID` (13) with `getStingerCount() + 1` (`Bee`) — stored entity data
//!   (`LivingEntity`), so the count must reach every tracker;
//! * adds poison for 10 s on normal / 18 s on hard (`Bee`), amplifier 0;
//! * sets `HasStung` (`DATA_FLAGS_ID` bit 2, `Bee`).
//!
//! The countdown half of `LivingEntity.tick` (`LivingEntity`) is checked here too: with one stuck
//! arrow the countdown starts at `20 * (30 - n)` and the entry resyncs when the count falls out.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::do_hurt_target;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world::SetEntityData;

const N: &str = "BeeStingT";
const OBS: &str = "BeeStingO";

/// The last value of metadata `index` that `c` holds for entity `eid` (`None` = never sent).
fn last_meta(c: &FakeClient, eid: i32, index: u8) -> Option<EntityDataValue> {
    c.all::<SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .next_back()
}

#[test]
fn a_sting_leaves_a_stinger_count_poison_and_its_flags() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 4.5, 201.0, 0.5);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    obs.sync(&mut srv, 4);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);
    let bee = srv.summon_eid("minecraft:bee", 2.0, 201.0, 0.5, "");

    // The vanilla method the bee's attack goal calls (`Bee.doHurtTarget`, `Bee`): hurt the
    // player with the sting source, then run the bee tail only if the hit landed.
    assert!(do_hurt_target(&mut srv.server, bee, player), "the sting lands on a survival player");

    // `livingTarget.setStingerCount(livingTarget.getStingerCount() + 1)` (`Bee`).
    assert_eq!(srv.player(N).stuck.stingers, 1, "the sting leaves one stinger in the player");
    assert_eq!(srv.player(N).stuck.arrows, 0, "a sting is not an arrow");

    // Poison, 10 s at normal difficulty (`Bee`), amplifier 0.
    let poison = beichen_server::gameplay::health::effect_id("minecraft:poison");
    let (duration, amplifier) = {
        let instance = srv.player(N).effects.get(&poison).expect("the sting poisons the player");
        (instance.duration, instance.amplifier)
    };
    assert_eq!(duration, 10 * 20, "normal difficulty: 10 s of poison");
    assert_eq!(amplifier, 0);

    // `setHasStung(true)` (`Bee`) — `DATA_FLAGS_ID` bit 2 (`Bee`).
    let has_stung = srv
        .server
        .entity_of(bee)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                MobVariant::Bee { has_stung, .. } => Some(*has_stung),
                _ => None,
            },
            _ => None,
        })
        .expect("the bee is a bee");
    assert!(has_stung, "a landed sting sets HasStung");

    // Stored entity data: the observer's copy of the player carries index 13 = 1, as vanilla's
    // `setStingerCount` broadcasts it (`LivingEntity`).
    obs.until(&mut srv, "the observer holds stinger_count 1 for the player", 10, |cl| {
        matches!(last_meta(cl, player, 13), Some(EntityDataValue::Int(1)))
    });
    assert_eq!(
        last_meta(&obs, player, 13),
        Some(EntityDataValue::Int(1)),
        "the stinger count reaches the observer"
    );
    // The bee's own flags byte (`index 18`, `Bee`): has-stung (4), no nectar (8).
    obs.until(&mut srv, "the observer holds HasStung on the bee", 10, |cl| {
        matches!(last_meta(cl, bee, 18), Some(EntityDataValue::Byte(b)) if b & 4 != 0)
    });
}

/// `LivingEntity.tick`'s arrow half (`LivingEntity`): the countdown starts at `20 * (30 - n)` for
/// `n` stuck arrows, and the synced count is written when the arrow falls out.
#[test]
fn the_stuck_arrow_countdown_resyncs_when_the_arrow_falls_out() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 4.5, 201.0, 0.5);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    obs.sync(&mut srv, 4);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    let player = srv.eid(N);

    // One arrow in the player, its countdown at the last tick before the fall-out: the next tick drops it.
    srv.player_mut(N).stuck.arrows = 1;
    srv.player_mut(N).stuck.remove_arrow_time = 1;
    srv.tick();
    assert_eq!(srv.player(N).stuck.arrows, 0, "the arrow falls out");
    assert_eq!(srv.player(N).stuck.remove_arrow_time, 0, "the countdown restarts from zero");
    obs.until(&mut srv, "the observer holds arrow_count 0 for the player", 10, |cl| {
        matches!(last_meta(cl, player, 12), Some(EntityDataValue::Int(0)))
    });

    // A fresh pair of arrows starts the `20 * (30 - n)` countdown (`n = 2` → 560 ticks).
    srv.player_mut(N).stuck.arrows = 2;
    srv.player_mut(N).stuck.remove_arrow_time = 0;
    srv.tick();
    assert_eq!(srv.player(N).stuck.arrows, 2);
    assert_eq!(
        srv.player(N).stuck.remove_arrow_time,
        20 * (30 - 2) - 1,
        "the first positive tick starts the 560-tick countdown and runs it down by one"
    );
}
