//! Water puts out fire, for players and mobs.
//!
//! Vanilla: `WaterFluid.entityInside` applies `InsideBlockEffectType.EXTINGUISH`
//! (`WaterFluid`, `InsideBlockEffectType`), which is
//! `Entity.clearFire` (`Entity`). The effect is collected while
//! `Entity.checkInsideBlocks` walks the box (`Entity`, the fluid
//! branch) and applied in `applyEffectsFromBlocks`
//! (`Entity`). That method also plays
//! `playEntityOnFireExtinguishedSound` (`Entity`: volume 0.7,
//! pitch `1.6 + (rand - rand) * 0.4`, the entity's `getSoundSource()`) when
//! `wasOnFire && !isOnFire()`.
//!
//! The fire state reaches the client through shared-flag bit 0 (index 0),
//! `Entity.setSharedFlagOnFire` (`Entity`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "WaterBot";
const OBS: &str = "WaterObs";

/// `minecraft:entity.generic.extinguish_fire` (`registries.json`, the wire id is +1).
const EXTINGUISH_FIRE: i32 = 704;

fn extinguish_sounds(c: &FakeClient) -> Vec<wp::Sound> {
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::Reference(EXTINGUISH_FIRE + 1))
        .collect()
}

/// The on-fire bit (bit 0) of the last index-0 byte `c` received for `eid`.
fn last_fire_bit(c: &FakeClient, eid: i32) -> Option<bool> {
    c.all::<wp::SetEntityData>()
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

/// Lava on the west half (x -1..0), water on the east half (x 1..2), air above
/// both, on the platform the other tests use.
fn lava_and_water_strip(srv: &mut TestServer) {
    srv.cmd("fill -1 199 -1 0 200 1 minecraft:lava");
    srv.cmd("fill -1 201 -1 0 202 1 minecraft:air");
    srv.cmd("fill 1 199 -1 2 200 1 minecraft:water");
    srv.cmd("fill 1 201 -1 2 202 1 minecraft:air");
}

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 0.5, 201.0, 6.5);
    c.sync(&mut srv, 6);
    obs.sync(&mut srv, 4);
    (srv, c, obs)
}

/// A player set alight in lava who walks into water: the water ends the fire on
/// that tick, the client sees the bit cleared and the extinguish sound, and no
/// fire damage follows.
#[test]
fn a_burning_player_who_walks_into_water_is_put_out_at_once() {
    let (mut srv, _c, mut obs) = boot();
    lava_and_water_strip(&mut srv);
    let eid = srv.eid(N);

    // Lava fills the feet cell and `LavaFluid.entityInside` ignites for 15 s.
    srv.tp(N, -0.5, 200.2, 0.5);
    srv.tick_n(2);
    assert!(srv.player(N).fire_ticks > 0, "the lava set the player alight");
    obs.until(&mut srv, "the lava fire bit reaches the client", 10, |c| {
        last_fire_bit(c, eid) == Some(true)
    });
    let health_before_water = srv.player(N).health;

    // Walk into the water cell and take one tick.
    obs.clear_journal();
    srv.tp(N, 1.5, 200.2, 0.5);
    srv.tick_n(1);
    assert_eq!(
        srv.player(N).fire_ticks,
        0,
        "the water cleared the fire on the tick the player entered it (EXTINGUISH → clearFire)"
    );
    obs.sync(&mut srv, 6);
    assert_eq!(
        last_fire_bit(&obs, eid),
        Some(false),
        "the client sees the on-fire bit cleared (set_entity_data index 0, bit 0)"
    );
    let sounds = extinguish_sounds(&obs);
    assert_eq!(
        sounds.len(),
        1,
        "the extinguish sound plays once (playEntityOnFireExtinguishedSound); got {}",
        sounds.len()
    );
    assert_eq!(sounds[0].source, 7, "on the player's sound channel (PLAYERS)");
    assert!((sounds[0].volume - 0.7).abs() < 1e-6, "volume 0.7 (Entity)");

    // No fire damage after entering the water: the health is unchanged across
    // a further stretch in the water, and the player stays out of the fire.
    assert_eq!(
        srv.player(N).health,
        health_before_water,
        "no fire or lava damage on the water tick"
    );
    srv.tick_n(40);
    assert_eq!(srv.player(N).fire_ticks, 0, "the fire stays out while in the water");
    assert_eq!(
        srv.player(N).health,
        health_before_water,
        "no fire damage for 40 ticks in the water"
    );
    obs.sync(&mut srv, 4);
    assert_eq!(
        extinguish_sounds(&obs).len(),
        1,
        "the extinguish sound does not repeat while the fire stays out"
    );
}

/// A burning zombie that falls into water: the water ends the fire, the client
/// sees the bit cleared, and the sound is the mob's (`Monster` → HOSTILE, 5).
#[test]
fn a_burning_zombie_in_water_is_put_out_and_the_client_sees_it() {
    let (mut srv, _c, mut obs) = boot();
    // Night, so `burnUndead` cannot ignite the zombie again.
    srv.cmd("time set 18000");
    srv.cmd("fill 2 201 -1 5 205 2 minecraft:air");
    let eid = srv.summon_eid("minecraft:zombie", 3.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(2);
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.remaining_fire_ticks = 201;
    }
    obs.until(&mut srv, "the zombie's on-fire bit reaches the client", 10, |c| {
        last_fire_bit(c, eid) == Some(true)
    });

    // Water fills the zombie's cells: its box now touches water.
    srv.cmd("fill 3 201 -1 4 203 1 minecraft:water");
    obs.clear_journal();
    srv.tick_n(1);
    assert_eq!(
        srv.server.entity_of(eid).map(|e| e.remaining_fire_ticks),
        Some(0),
        "the water put the zombie's fire out (clearFire)"
    );
    obs.sync(&mut srv, 6);
    assert_eq!(
        last_fire_bit(&obs, eid),
        Some(false),
        "the client sees the zombie's on-fire bit cleared"
    );
    let sounds = extinguish_sounds(&obs);
    assert_eq!(sounds.len(), 1, "the zombie's extinguish sound plays once; got {}", sounds.len());
    assert_eq!(sounds[0].source, 5, "a Monster's getSoundSource is HOSTILE (5)");
}
