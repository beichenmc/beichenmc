//! The two lava residuals' wire contracts.
//!
//! * A lava death while on fire plays `entity.generic.extinguish_fire`:
//!   vanilla's death path calls `clearFire()` (`ServerPlayer`,
//!   `Player`) silently, and the SOUND comes from
//!   `applyEffectsFromBlocks` when the fire went out between its `wasOnFire`
//!   read and the end of the collector (`Entity` →
//!   `playEntityOnFireExtinguishedSound`, : volume 0.7, pitch
//!   `1.6 + (rand - rand) * 0.4`). The lava hurt runs inside that window; a
//!   `/kill` does not.
//! * `FoodData.tick` runs AFTER `super.tick()`, i.e. after the tick's hurt
//!   (`ServerPlayer.doTick`, `ServerPlayer`), so a lava hit and the
//!   exhaustion drain it causes land on the same tick in vanilla's order.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "LavaBot";
const OBS: &str = "LavaObs";

/// `minecraft:entity.generic.extinguish_fire` (`registries.json`).
const EXTINGUISH_FIRE: i32 = 704;
/// `minecraft:entity.generic.burn` (`registries.json`).
const BURN: i32 = 699;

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

fn extinguish_sounds(c: &FakeClient) -> Vec<wp::Sound> {
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::Reference(EXTINGUISH_FIRE + 1))
        .collect()
}

fn sound_ids(c: &FakeClient) -> Vec<SoundEvent> {
    c.all::<wp::Sound>().into_iter().map(|s| s.sound).collect()
}

/// A burning player the lava kills is extinguished loudly, once, after the
/// burn sound of the killing hit (`Entity.lavaHurt` plays `GENERIC_BURN` once
/// `hurtServer` returns, and the extinguish check follows the collector).
#[test]
fn a_lava_death_on_fire_plays_the_extinguish_sound_after_the_burn() {
    let (mut srv, mut _c, mut obs) = boot();
    obs.clear_journal();
    // The lava fills the FEET cell (`Entity.isInLava` walks the box).
    srv.cmd("fill -1 199 -1 1 200 1 minecraft:lava");
    srv.cmd("fill -1 201 -1 1 202 1 minecraft:air");
    srv.tp(N, 0.5, 200.2, 0.5);
    // Set the burn directly, right before the lava tick: `/data merge entity`
    // on a PLAYER does not reach `remainingFireTicks`, `wasOnFire` must hold
    // when the collector runs (`Entity`), and a burn tick OUT of the
    // lava (`remainingFireTicks % 20 == 0 && !isInLava()`, `Entity.baseTick`)
    // would kill the 1-health player silently first.
    srv.player_mut(N).fire_ticks = 200;
    srv.player_mut(N).health = 1.0;
    srv.tick_n(30);
    assert!(srv.player(N).dead, "the lava killed the 1-health player");
    obs.sync(&mut srv, 6);
    let sounds = extinguish_sounds(&obs);
    assert_eq!(
        sounds.len(),
        1,
        "a lava death while on fire plays entity.generic.extinguish_fire once \
         (Entity); got {}",
        sounds.len()
    );
    assert_eq!(sounds[0].source, 7, "on the player's sound channel");
    assert!(
        (sounds[0].volume - 0.7).abs() < 1e-6,
        "volume 0.7 (Entity)"
    );
    let ids = sound_ids(&obs);
    let burn = ids.iter().rposition(|s| *s == SoundEvent::Reference(BURN + 1));
    let ext = ids.iter().position(|s| *s == SoundEvent::Reference(EXTINGUISH_FIRE + 1));
    assert!(
        matches!((burn, ext), (Some(b), Some(e)) if b < e),
        "the killing hit's burn precedes the extinguish (lavaHurt inside the \
         collector, the check after it); order {ids:?}"
    );
}

/// `/kill` on a burning player is silent: `die` → `clearFire` runs outside
/// any `applyEffectsFromBlocks`, and the next tick's `wasOnFire` read
/// (`Entity`) already sees the fire out.
#[test]
fn a_kill_command_on_a_burning_player_plays_no_extinguish_sound() {
    let (mut srv, mut _c, mut obs) = boot();
    srv.player_mut(N).fire_ticks = 200;
    srv.tick_n(2);
    obs.clear_journal();
    srv.cmd(&format!("kill {N}"));
    srv.tick_n(6);
    obs.sync(&mut srv, 6);
    assert!(
        extinguish_sounds(&obs).is_empty(),
        "no extinguish sound outside the collector window"
    );
}

/// The food drain happens AFTER the tick's hurt: a lava hit that causes
/// exhaustion must not have its saturation point taken a tick early.
///
/// `ServerPlayer.doTick` (`ServerPlayer`): `super.tick()` (which
/// runs `Entity.baseTick` → `lavaHurt` → `causeFoodExhaustion`) and only then
/// `this.foodData.tick(this)`.
#[test]
fn food_drains_after_the_ticks_hurt() {
    let (mut srv, mut _c, _obs) = boot();
    srv.cmd("fill -1 199 -1 1 200 1 minecraft:lava");
    srv.cmd("fill -1 201 -1 1 202 1 minecraft:air");
    srv.tp(N, 0.5, 200.2, 0.5);
    srv.player_mut(N).food = 20;
    srv.player_mut(N).saturation = 5.0;
    srv.player_mut(N).food_data.food_level = 20;
    srv.player_mut(N).food_data.saturation_level = 5.0;
    srv.player_mut(N).food_data.exhaustion_level = 4.5;
    srv.tick_n(1);
    // One tick: the lava hit adds exhaustion AND the food tick drains 4.0 of it,
    // taking one saturation point — both in this tick, hurt first.
    let p = srv.player(N);
    assert!(
        (p.saturation - 4.0).abs() < 1e-6,
        "the same tick that hurt also drains one saturation point \
         (hurt → exhaustion → FoodData.tick); got {}",
        p.saturation
    );
}
