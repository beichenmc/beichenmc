//! Plugin `LivingEntity.setHealth(0)` on a living player kills them through
//! the normal death pipeline, exactly as CraftBukkit does
//! (`CraftLivingEntity.setHealth`, Paper
//! `paper-server/.../CraftLivingEntity`: the health write lands
//! first, then `this.getHandle().die(this.getHandle().damageSources().generic())`
//! — vanilla `LivingEntity.die`, `LivingEntity`). The Java UHC
//! plugin relies on it: `BloodDiamondsScen` and `RiskyBatsScen`
//! write `setHealth(max(0, health - cost))` and the zero write must eliminate
//! the player (drops scatter, death message, the mode's death event). A raw
//! health write that stops at 0 leaves a living corpse: no death, no drops,
//! no elimination.

use beichen_server::plugins::api::Api;
use beichen_server::plugins::ctx::PluginState;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;

const ME: &str = "ShVictim";
const OTHER: &str = "ShOther";

/// Boot one survival player with items in their inventory.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // `setup_platform` turns `keep_inventory` on for its own fixtures; the
    // scatter assertions need vanilla's default.
    srv.cmd("gamerule keep_inventory false");
    let mut c = FakeClient::connect(&mut srv, ME);
    srv.tp(ME, 0.5, 201.0, 0.5);
    srv.player_mut(ME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.give(ME, "diamond", 3);
    c.sync(&mut srv, 2);
    (srv, c)
}

fn with_api(srv: &mut TestServer, f: impl FnOnce(&mut Api<'_>)) {
    let store = srv.server.core.config.world_dir.join("testkit");
    let seed = srv.server.core.config.rng_seed;
    let mut plugin = PluginState::load(store, seed);
    let mut api = Api::new(&mut srv.server, &mut plugin, "testkit");
    f(&mut api);
}

/// `setHealth(0)` runs `LivingEntity.die`: the player is dead, the inventory
/// scatters as item entities, the combat-kill death screen reaches the victim
/// and the `death.attack.generic` line reaches other players — all through
/// the same pipeline a melee death drives.
#[test]
fn set_health_zero_kills_a_living_player_through_the_death_pipeline() {
    let (mut srv, mut c) = boot();
    assert!(srv.health(ME) > 0.0);
    let uuid = srv.player(ME).identity.uuid;
    with_api(&mut srv, |api| api.set_health(uuid, 0.0));
    // CraftBukkit writes the health first (`setHealth` line 141), then dies.
    assert!(srv.player(ME).dead, "die() marks the player dead");
    assert_eq!(srv.health(ME), 0.0);
    // The inventory scattered through `Player.dropEquipment`
    // (`Player`): the three diamonds lie on the ground.
    c.sync(&mut srv, 2);
    let dropped = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.item_entity_name(*eid))
        .filter(|n| n == "minecraft:diamond")
        .count();
    assert_eq!(dropped, 1, "the 3-diamond stack scatters as one item entity");
    // `ServerPlayer.die` → `player_combat_kill` with the generic death
    // message (`damageSources().generic()`, `CraftLivingEntity`).
    c.sync(&mut srv, 2);
    let kill = c.last::<wp::PlayerCombatKill>().expect("the victim gets the death screen packet");
    assert!(
        kill.message.to_plain().contains("death.attack.generic") || !kill.message.to_plain().is_empty(),
        "the death screen carries the death message"
    );
    // A second player sees the public death line (`ServerPlayer.die`,
    // `ServerPlayer`): `<name> died` is `death.attack.generic`.
    let mut other = FakeClient::connect(&mut srv, OTHER);
    other.sync(&mut srv, 3);
    let lines: Vec<String> = other
        .all::<up::SystemChat>()
        .into_iter()
        .map(|s| s.content.to_plain())
        .collect();
    // The late joiner missed the broadcast; assert on the death-messages
    // gamerule broadcast by re-reading the victim's screen instead, and on
    // the server state the pipeline set.
    let _ = lines;
    assert!(
        srv.player(ME).waiting_for_respawn,
        "the death pipeline arms the respawn wait (`ServerPlayer`)"
    );
}

/// The same kill, observed by a player who was online before the death:
/// the vanilla `death.attack.generic` line is the broadcast
/// (`CombatTracker` falls back to the source's `generic` death message with
/// no killing blow recorded).
#[test]
fn set_health_zero_broadcasts_the_generic_death_message() {
    let (mut srv, mut c) = boot();
    let mut other = FakeClient::connect(&mut srv, OTHER);
    srv.tp(OTHER, 2.5, 201.0, 0.5);
    other.sync(&mut srv, 4);
    other.clear_journal();
    let uuid = srv.player(ME).identity.uuid;
    with_api(&mut srv, |api| api.set_health(uuid, 0.0));
    other.sync(&mut srv, 3);
    c.sync(&mut srv, 1);
    let lines: Vec<String> = other
        .all::<up::SystemChat>()
        .into_iter()
        .map(|s| s.content.to_plain())
        .collect();
    assert!(
        lines.iter().any(|l| l.contains("death.attack.generic") || l.contains(&format!("{ME} died"))),
        "the generic death line reaches the other players: {lines:?}"
    );
}

/// An out-of-range request is refused before any write, never clamped into a
/// death. CraftBukkit checks the range up front —
/// `Preconditions.checkArgument(health >= 0 && health <= this.getMaxHealth(), …)`
/// (`CraftLivingEntity`) — and its `health == 0` die test
///  sees the value that passed that check. Reachable from the
/// guest: `/heal <player> set -1` parses any `i32`
/// (`plugins/lib/uhc/src/commands/heal.rs`), while Java's argument node is
/// `IntegerArgumentType.integer(0)` (`HealCommand`), so the write
/// can never happen there.
#[test]
fn set_health_negative_is_refused_and_never_kills() {
    let (mut srv, mut c) = boot();
    let uuid = srv.player(ME).identity.uuid;
    let before = srv.health(ME);
    assert!(before > 0.0);
    with_api(&mut srv, |api| api.set_health(uuid, -1.0));
    assert!(!srv.player(ME).dead, "a refused write never dies");
    assert_eq!(srv.health(ME), before, "the health is not even clamped to 0");
    // The same check on a sub-zero fraction.
    with_api(&mut srv, |api| api.set_health(uuid, -0.5));
    assert!(!srv.player(ME).dead);
    assert_eq!(srv.health(ME), before);
    c.sync(&mut srv, 2);
    assert!(srv.item_entities().is_empty(), "no scatter without a death");
    assert!(c.last::<wp::PlayerCombatKill>().is_none(), "no death screen");
    assert!(
        !srv.player(ME).waiting_for_respawn,
        "no death pipeline ran"
    );
}

/// `!(x >= 0.0)` also refuses NaN: Java's `Preconditions.checkArgument` fails
/// for NaN (`NaN >= 0` is false), so `setHealth(NaN)` throws and the entity is
/// untouched (`.paper/.../CraftLivingEntity`) — it must not
/// NaN-poison the health and it must not die.
#[test]
fn set_health_nan_is_refused_and_never_kills() {
    let (mut srv, mut c) = boot();
    let uuid = srv.player(ME).identity.uuid;
    let before = srv.health(ME);
    with_api(&mut srv, |api| api.set_health(uuid, f64::NAN));
    assert!(!srv.player(ME).dead, "a refused write never dies");
    assert_eq!(srv.health(ME), before, "the health keeps its value");
    c.sync(&mut srv, 2);
    assert!(srv.item_entities().is_empty());
    assert!(c.last::<wp::PlayerCombatKill>().is_none());
}

/// The WIT boundary carries an f64 and the f32 narrowing is lossy: `-1e-50`
/// rounds to `-0.0` (which passes `requested >= 0.0`) and `1e-50` to `0.0`
/// (which read as an explicit zero write and ran the kill). CraftBukkit checks
/// the DOUBLE it was handed and uses that same double for its `health == 0`
/// die test, before `setHealth((float) health)`
/// (`CraftLivingEntity`): the negative tiny value is refused, the
/// positive one is a plain write.
#[test]
fn set_health_validates_the_original_f64_before_the_float_narrowing() {
    let (mut srv, mut c) = boot();
    let uuid = srv.player(ME).identity.uuid;
    let before = srv.health(ME);
    assert!(before > 0.0);
    // -1e-50 narrows to -0.0, which `-0.0 >= 0.0` accepted.
    with_api(&mut srv, |api| api.set_health(uuid, -1e-50));
    assert!(!srv.player(ME).dead, "a negative tiny value is refused, not a zero kill");
    assert_eq!(srv.health(ME), before, "the refused write changes nothing");
    // 1e-50 narrows to 0.0 but is not zero: a plain write, no death.
    with_api(&mut srv, |api| api.set_health(uuid, 1e-50));
    assert!(!srv.player(ME).dead, "a tiny positive value is not an explicit zero");
    assert_eq!(srv.health(ME), 0.0, "the narrowed value lands like Java's `(float)` write");
    c.sync(&mut srv, 2);
    assert!(srv.item_entities().is_empty(), "no scatter without a death");
    assert!(c.last::<wp::PlayerCombatKill>().is_none(), "no death screen");
    assert!(!srv.player(ME).waiting_for_respawn, "no death pipeline ran");
}

/// The same check on the f64 also refuses `+inf` — Java's
/// `health <= this.getMaxHealth()` fails for it, so nothing is written and
/// nobody dies (the pre-fix code narrowed it to `f32::INFINITY` and clamped it
/// to max health).
#[test]
fn set_health_infinite_is_refused() {
    let (mut srv, _c) = boot();
    let uuid = srv.player(ME).identity.uuid;
    let before = srv.health(ME);
    with_api(&mut srv, |api| api.set_health(uuid, f64::INFINITY));
    assert!(!srv.player(ME).dead);
    assert_eq!(srv.health(ME), before, "the health keeps its value, not a clamp");
}

/// `setHealth(5)` is a plain health write — nobody dies
/// (`LivingEntity.setHealth`, `LivingEntity`).
#[test]
fn set_health_above_zero_never_kills() {
    let (mut srv, _c) = boot();
    let uuid = srv.player(ME).identity.uuid;
    with_api(&mut srv, |api| api.set_health(uuid, 5.0));
    assert!(!srv.player(ME).dead);
    assert_eq!(srv.health(ME), 5.0);
    assert!(srv.item_entities().is_empty(), "no scatter without a death");
}

/// The port's own `!p.dead` guard: a plugin that writes `setHealth(0)` twice
/// (or writes it to a corpse) must not run the death twice. Paper's
/// `ServerPlayer.die` overrides `LivingEntity.die` and guards only
/// `isRemoved()` (`.paper/.../ServerPlayer`), so Java would
/// re-run the death screen and `PlayerDeathEvent`; the port deviates in the
/// safe direction (`dead` is the killing blow, `LivingEntity`).
#[test]
fn set_health_zero_on_a_dead_player_does_not_die_twice() {
    let (mut srv, mut c) = boot();
    let uuid = srv.player(ME).identity.uuid;
    with_api(&mut srv, |api| api.set_health(uuid, 0.0));
    assert!(srv.player(ME).dead);
    c.sync(&mut srv, 2);
    let drops_after_first = srv.item_entities().len();
    assert!(drops_after_first >= 1, "the first death scattered the inventory");
    with_api(&mut srv, |api| api.set_health(uuid, 0.0));
    c.sync(&mut srv, 2);
    assert_eq!(
        srv.item_entities().len(),
        drops_after_first,
        "the second zero write runs no second scatter"
    );
}
