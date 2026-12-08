//! `beichen-testkit` — in-process test harness for beichenmc.
//!
//! Millisecond-scale replacement for the common `tools/bots` checks: boots a
//! real [`beichen_server::Server`] on a temp copy of the oracle world, with
//! a manual tick driver (`tick`/`tick_n` — no wall-clock pacing) and a fake
//! client (`FakeClient`) that speaks protocol 776 through the real
//! `beichen-net` accept loop over loopback TCP (127.0.0.1:0).
//!
//! Server behavior is identical to production — the only hooks used are
//! `beichen_net::serve` (accept on a pre-bound listener),
//! `beichen_server::tick::tick_once` (one tick, no pacing), and the
//! public `Server` API. Bots (`tools/bots/suite.sh`) + the vanilla oracle
//! remain the parity gate; see `ARCHITECTURE.md` §Testing.

mod bedrock_client;
mod client;
mod harness;

/// Registry id for a caller-supplied item or entity name: a bare path gets the
/// `minecraft:` namespace (`ResourceLocation` codec default), so `"bow"` and
/// `"minecraft:bow"` name the same entry in every testkit inventory lookup.
/// The helpers used to prefix unconditionally, so a namespaced name looked for
/// `minecraft:minecraft:bow` and never matched.
pub(crate) fn item_id(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

/// A command coordinate token for a caller's `f64`.
///
/// Vanilla reads an absolute coordinate written WITHOUT a decimal point as a
/// block coordinate and centres it on x and z (`value += 0.5`,: `!number.contains(".") &&!relative &&
/// center`; `Vec3Argument.vec3(true)`/`vec3_at(., true)` pass `center`).
/// `format!("{value}")` writes an integral `f64` as `1`, which vanilla then
/// centres to 1.5 — so a test that asked for x = 1.0 silently got a different
/// position. Every finite token here carries a `.`, so the double the test
/// passed is the position the command uses, exactly (which is what an
/// `x: f64` argument on the summon/tp helpers means).
///
/// A test that WANTS the centring writes the half block itself (`1.5`), or
/// sends the raw command with an integer token and says so.
///
/// Public because a test that builds its own `/summon` or `/tp` line (a
/// kind-specific NBT compound, a `Vec3` read back from a live entity) must
/// render its coordinates the same way instead of formatting the `f64`
/// itself — one formatter for every command coordinate in the suite.
pub fn coord(value: f64) -> String {
    if !value.is_finite() {
        // `NaN`/`inf` never parse as a coordinate; keep them visible as before.
        return format!("{value}");
    }
    // An integral value prints as `1` under `Display`. `{:.1}` is fixed-point
    // (never exponent notation) and exact here: the fraction is already zero,
    // so the only digit added is the `.0`.
    if value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

pub use bedrock_client::{
    BedrockBridge, BedrockEncryptionState, FakeBedrockClient, DEFAULT_BEDROCK_PROTOCOL,
    PKT_ITEM_STACK_REQUEST, PKT_ITEM_STACK_RESPONSE, PKT_MODAL_FORM_REQUEST,
    PKT_MODAL_FORM_RESPONSE,
};
pub use client::{EntityState, FakeClient, Wire};
pub use harness::{
    plugin_wasm_dir, repo_profiles_dir, stage_empty_world, stage_world_copy, TempWorld,
    TestServer, HANG_GUARD, IO_WAIT_TICKS, TEST_RNG_SEED,
};
