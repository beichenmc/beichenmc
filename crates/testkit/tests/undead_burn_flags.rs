//! Undead burning in daylight: the zombie catches fire and its client sees it.
//!
//! `Mob.burnUndead` (`Mob`) calls `igniteForSeconds(8)` when
//! `isSunBurnTick` holds. `Entity.baseTick` then mirrors `remainingFireTicks > 0`
//! onto shared-flag bit 0 with `setSharedFlagOnFire` (`Entity`),
//! and `SynchedEntityData.set` sends the byte to every tracker when it changes.
//! A zombie that burns in daylight must therefore show flames to other players,
//! the same as one lit by a fire source.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world::SetEntityData;

const OBS: &str = "BurnObs";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Open sky over the platform, so the sun reaches the zombie's eye cell.
    srv.cmd("fill -3 201 -3 3 312 3 minecraft:air");
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 2.5, 201.0, 0.5);
    obs.sync(&mut srv, 4);
    (srv, obs)
}

/// The on-fire bit (bit 0) of the last base `DATA_SHARED_FLAGS_ID` byte (index 0)
/// that `c` received for entity `eid`. `None` = no byte received yet.
fn last_fire_bit(c: &FakeClient, eid: i32) -> Option<bool> {
    c.all::<SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 0)
        .filter_map(|it| match it.value {
            EntityDataValue::Byte(b) => Some(b as u8 & 0x01 != 0),
            _ => None,
        })
        .next_back()
}

#[test]
fn a_zombie_burning_in_daylight_sends_the_on_fire_bit() {
    let (mut srv, mut obs) = boot();
    // Noon: `monsters_burn` is true outside [12542, 23460).
    srv.cmd("time set 6000");
    // `NoAI` keeps the zombie in place; `burnUndead` runs before the goal pass.
    let eid = srv.summon_eid("minecraft:zombie", 0.5, 201.0, 0.5, "{NoAI:1b}");
    // The sun roll is per tick (about 4% at full light), so wait for the ignition.
    srv.tick_until("the zombie catches fire in daylight", 1000, |s| {
        s.entity_of(eid).is_some_and(|e| e.remaining_fire_ticks > 0)
    });
    // `Entity.baseTick` syncs bit 0 on the next tick; the client must receive it.
    obs.until(&mut srv, "the zombie's on-fire bit reaches the client", 10, |c| {
        last_fire_bit(c, eid) == Some(true)
    });
    assert_eq!(
        last_fire_bit(&obs, eid),
        Some(true),
        "a sun-burning zombie is sent the on-fire bit (set_entity_data index 0, bit 0)"
    );
}
