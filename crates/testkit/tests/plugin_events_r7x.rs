//! R80 and R81 through a LIVE server: the direct entity on the player-victim
//! damage path and the vanilla death message on `player-death`.
//!
//! Both are read back through the `probe` guest (`probe r7x`), which records
//! what the last `entity-damage` / `player-death` record carried. The records
//! are built by `plugins/bridge.rs` from `DamageInfo`/`DeathInfo`, so a bridge
//! that drops the field fails here.

use beichen_testkit::{FakeClient, TestServer};

const VICTIM: &str = "R7xVictim";
const KILLER: &str = "R7xKiller";

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds
/// it; a bare `cargo test` does not, so these tests skip there, and
/// `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the skip into a failure.
fn probe_wasm_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .any(|p| target.join(p).join("probe.wasm").is_file())
}

/// Boot the `probe` profile with its guest staged and connect both players.
fn boot() -> Option<(TestServer, FakeClient, FakeClient)> {
    if !probe_wasm_built() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p probe)"
        );
        eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
        return None;
    }
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut victim = FakeClient::connect(&mut srv, VICTIM);
    let mut killer = FakeClient::connect(&mut srv, KILLER);
    srv.tp(VICTIM, 0.5, 201.0, 0.5);
    srv.tp(KILLER, 2.5, 201.0, 0.5);
    victim.sync(&mut srv, 3);
    killer.sync(&mut srv, 3);
    srv.player_mut(VICTIM).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(KILLER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    victim.sync(&mut srv, 2);
    killer.sync(&mut srv, 2);
    Some((srv, victim, killer))
}

/// The UUID text of a connected player (`/damage ... by <entity>` selector).
fn uuid_of(srv: &TestServer, name: &str) -> String {
    srv.player(name).identity.uuid.to_string()
}

/// R80 — a firework rocket that lands on a player reaches the guest as
/// `entity-damage.direct` naming `minecraft:firework_rocket`
/// (`DamageInfo.direct_eid` ← `source.getDirectEntity().getId()`,
/// `DamageSource`).
#[test]
fn a_firework_rocket_is_the_direct_entity_on_the_player_path() {
    let Some((mut srv, _victim, _killer)) = boot() else {
        return;
    };
    // The rocket is the `by` entity, so the damage's direct entity is the
    // rocket (`DamageCommand.by`, `player_cmds.rs` sets `direct_eid`). A bare
    // network id is not an entity argument; the selector names the one rocket.
    srv.summon("minecraft:firework_rocket", 4.5, 201.0, 0.5, "{}");
    let out = srv.cmd(&format!(
        "damage {VICTIM} 1 minecraft:player_attack by @e[type=minecraft:firework_rocket,limit=1]"
    ));
    assert!(out.contains("Applied"), "the damage landed: {out}");
    srv.tick_n(2);
    let read = srv.cmd("probe r7x");
    assert!(
        read.contains("direct=minecraft:firework_rocket"),
        "the guest sees the projectile's type on the player path: {read}"
    );
}

/// R81 — a player killed by another player reaches the guest with the vanilla
/// death message text (`PlayerDeathEvent.getDeathMessage()`, plain).
#[test]
fn player_death_reaches_the_guest_with_the_vanilla_message() {
    let Some((mut srv, _victim, _killer)) = boot() else {
        return;
    };
    // `by <uuid>`: the bare argument is read as a UUID first
    // (`EntitySelectorParser.parseNameOrUUID`), and it names the
    // killer player.
    let killer = uuid_of(&srv, KILLER);
    let out = srv.cmd(&format!(
        "damage {VICTIM} 1000 minecraft:player_attack by {killer}"
    ));
    assert!(out.contains("Applied"), "the killer's UUID resolved: {out}");
    srv.tick_n(2);
    let read = srv.cmd("probe r7x");
    assert!(
        read.contains("was slain by"),
        "the vanilla death message reaches the guest: {read}"
    );
    assert!(
        read.contains(KILLER),
        "and it names the killer (`X was slain by Y`): {read}"
    );
}
