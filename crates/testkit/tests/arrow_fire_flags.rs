//! A burning arrow shows its flames to other players.
//!
//! `Entity.baseTick` mirrors `remainingFireTicks > 0` onto shared-flag bit 0
//! with `setSharedFlagOnFire` (`Entity`), and `SynchedEntityData.set`
//! sends the byte to the trackers when the bit changes. An arrow that catches
//! fire after it is in the level must send that bit:
//!
//! * a Flame bow: `Projectile.applyOnProjectileSpawned` ignites the arrow once
//!   it is in the level (`Projectile`, `projectiles.rs`), 100 ticks
//!   (`flame.json`). Modelled here by setting the same 100 ticks after the spawn;
//! * an arrow falling into lava: `LavaFluid.entityInside` → `lavaIgnite`
//!   (`Entity`, 15 s).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world::SetEntityData;

const OBS: &str = "ArrowObs";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 2.5, 201.0, 0.5);
    obs.sync(&mut srv, 4);
    (srv, obs)
}

/// The on-fire bit (bit 0) of the last base shared-flags byte (index 0) that `c`
/// received for entity `eid`. `None` = no byte received for it yet.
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
fn a_flame_arrow_ignited_after_spawn_sends_the_on_fire_bit() {
    let (mut srv, mut obs) = boot();
    // Airborne and still: the arrow is in the level, unburnt, when observed.
    let eid = srv.summon_eid("minecraft:arrow", 0.5, 203.0, 0.5, "{NoGravity:1b}");
    srv.tick_n(2);
    obs.sync(&mut srv, 2);
    assert_ne!(
        last_fire_bit(&obs, eid),
        Some(true),
        "the arrow is not burning before the ignite"
    );
    // `Projectile.applyOnProjectileSpawned` → flame's `projectile_spawned` ignite:
    // 100 ticks of fire (`flame.json`), set once the arrow is in the level.
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.remaining_fire_ticks = 100;
    }
    obs.until(&mut srv, "the burning arrow's on-fire bit reaches the client", 10, |c| {
        last_fire_bit(c, eid) == Some(true)
    });
    assert_eq!(
        last_fire_bit(&obs, eid),
        Some(true),
        "a burning arrow is sent the on-fire bit (set_entity_data index 0, bit 0)"
    );
}

#[test]
fn an_arrow_falling_into_lava_sends_the_on_fire_bit() {
    let (mut srv, mut obs) = boot();
    // A lava pool under the arrow's fall; the arrow lands in or on it.
    srv.cmd("fill -2 199 -2 3 200 3 minecraft:lava");
    srv.cmd("fill -2 201 -2 3 206 3 minecraft:air");
    let eid = srv.summon_eid("minecraft:arrow", 0.5, 204.0, 0.5, "{}");
    srv.tick_until("the arrow catches fire in the lava", 200, |s| {
        s.entity_of(eid).is_some_and(|e| e.remaining_fire_ticks > 0)
    });
    obs.until(&mut srv, "the lava-lit arrow's on-fire bit reaches the client", 10, |c| {
        last_fire_bit(c, eid) == Some(true)
    });
    assert_eq!(
        last_fire_bit(&obs, eid),
        Some(true),
        "an arrow lit by lava is sent the on-fire bit"
    );
}
