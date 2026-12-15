//! Output-text parity for the operator commands a survival player or op runs
//! (`commands*`): each reply must be the vanilla
//! translation key rendered with vanilla's arguments, not a hand-written
//! string.
//!
//! Every case here was wrong before this slice: `/summon` printed
//! "Summoned pig (eid 9)" instead of `commands.summon.success` ("Summoned new
//! Pig"), `/effect give` printed "Gave speed to A4" instead of
//! `commands.effect.give.success.single` ("Applied 1 effect(s) to A4"), and
//! the `/effect clear` family printed ad-hoc text instead of its four keys.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ParityBot";

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.cmd(&format!("op {N}"));
    srv
}

/// `SummonCommand` — `commands.summon.success` with
/// `entity.getDisplayName()`; the failure is `entity.not_summonable`
/// not a bare string.
#[test]
fn summon_uses_the_success_key_and_a_display_name() {
    let mut srv = boot();
    assert_eq!(srv.cmd("summon pig ~ ~ ~"), "Summoned new Pig");
    // A `CustomName` component is the display name.
    assert_eq!(
        srv.cmd("summon minecraft:pig ~ ~ ~ {CustomName:'\"Bob\"'}"),
        "Summoned new \"Bob\""
    );
    // `EntitySummonArgument` is a `ResourceArgument`: an unknown type is a parse error
    // (vanilla 26.2 text, 2026-10-25).
    assert_eq!(
        srv.cmd("summon bogus ~ ~ ~"),
        "Can't find element 'minecraft:bogus' of type 'minecraft:entity_type'...mmon bogus ~ ~ ~<--[HERE]"
    );
}

/// `EffectCommands` — the give keys, single and multiple.
#[test]
fn effect_give_uses_its_success_keys() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd(&format!("effect give {N} speed 10")),
        format!("Applied 1 effect(s) to {N}")
    );
    // A selector resolving to one entity is still the SINGLE form, with that
    // entity's display name (`EffectCommands` branches on
    // `entities.size() == 1`, not on the argument's shape).
    srv.cmd("summon minecraft:pig 0.5 201 2.5");
    assert_eq!(
        srv.cmd("effect give @e[type=pig] speed 10"),
        "Applied 1 effect(s) to Pig"
    );
    // 26.3 counts `LivingEntity.addEffect` (`EffectCommands`). A pig that
    // already has `speed 10` changes nothing (`MobEffectInstance.update` returns
    // false, `MobEffectInstance`) and counts 0, so only the fresh pig
    // counts and the reply stays SINGLE.
    srv.cmd("summon minecraft:pig 0.5 201 3.5");
    assert_eq!(
        srv.cmd("effect give @e[type=pig] speed 10"),
        "Applied 1 effect(s) to Pig"
    );
    // Two fresh targets for a new effect take the multiple form, which reports the count.
    assert_eq!(
        srv.cmd("effect give @e[type=pig] strength 10"),
        "Applied 2 effect(s) to 2 targets"
    );
    assert_eq!(
        srv.cmd("effect give @e[type=pig] strength 10"),
        "Unable to apply 1 effect(s) (2 targets are either immune to effects, or have something stronger)"
    );
    assert_eq!(
        srv.cmd("effect clear @e[type=pig] strength"),
        "Removed 2 effect(s) from 2 targets"
    );
    assert_eq!(
        srv.cmd("effect clear @e[type=pig] strength"),
        "2 targets don't have the requested effect(s)"
    );
}

/// `EffectCommands.clearEffects` — the everything/specific keys and their
/// failures.
#[test]
fn effect_clear_uses_its_success_and_failure_keys() {
    let mut srv = boot();
    srv.cmd(&format!("effect give {N} speed 10"));
    assert_eq!(
        srv.cmd(&format!("effect clear {N}")),
        format!("Removed every effect from {N}")
    );
    // Nothing left to remove.
    assert_eq!(
        srv.cmd(&format!("effect clear {N}")),
        "Target has no effects to remove"
    );
    // The specific form only fires when the target has that effect.
    srv.cmd(&format!("effect give {N} speed 10"));
    assert_eq!(
        srv.cmd(&format!("effect clear {N} speed")),
        format!("Removed 1 effect(s) from {N}")
    );
    assert_eq!(
        srv.cmd(&format!("effect clear {N} speed")),
        format!("{N} doesn't have the requested effect(s)")
    );
}

/// `/tp` and `/spawnpoint` were already correct —
/// `commands.teleport.success.location.single` with `%.6f` coordinates and
/// `commands.spawnpoint.success.single` with the `[yaw, pitch]` pair. Pinned
/// here so a later slice cannot silently change them.
#[test]
fn teleport_and_spawnpoint_keep_their_formatting() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd(&format!("tp {N} 1 202 1")),
        format!("Teleported {N} to 1.500000, 202.000000, 1.500000")
    );
    assert_eq!(
        srv.cmd(&format!("spawnpoint {N} 5 202 5")),
        format!("Set spawn point to 5, 202, 5 [0.0, 0.0] in minecraft:overworld for {N}")
    );
}

/// `/difficulty`, `/gamemode`, `/defaultgamemode` and `/seed` already matched.
#[test]
fn the_already_correct_state_commands_stay() {
    let mut srv = boot();
    assert_eq!(srv.cmd("difficulty hard"), "The difficulty has been set to Hard");
    assert_eq!(
        srv.cmd(&format!("gamemode creative {N}")),
        format!("Set {N}'s game mode to Creative Mode")
    );
    assert_eq!(
        srv.cmd("defaultgamemode adventure"),
        "The default game mode is now Adventure Mode"
    );
    assert!(srv.cmd("seed").starts_with("Seed: ["));
}

/// `EffectCommands.giveEffect` (EffectCommands): `hideParticles` gives `particles = false`, and the
/// instance is the 5-argument `MobEffectInstance`: `ambient = false`, `visible = particles`, `showIcon = visible`
/// (MobEffectInstance). The flags reach the client in `ClientboundUpdateMobEffectPacket`.
#[test]
fn effect_give_hide_particles_clears_visible_and_icon_never_ambient() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.cmd(&format!("op {N}"));
    let speed = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:speed").expect("speed") as i32;
    let strength = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:strength").expect("strength") as i32;

    srv.cmd(&format!("effect give {N} speed 10 0 true"));
    c.sync(&mut srv, 6);
    assert_eq!(c.effect_flags.get(&speed), Some(&(false, false, false)), "{:?}", c.effect_flags);

    srv.cmd(&format!("effect give {N} strength 10"));
    c.sync(&mut srv, 6);
    assert_eq!(c.effect_flags.get(&strength), Some(&(false, true, true)), "{:?}", c.effect_flags);
}
