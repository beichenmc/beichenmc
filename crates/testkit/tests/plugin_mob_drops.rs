//! The mob-death drops and experience under a guest, against the REAL server.
//!
//! `LivingEntity.dropAllDeathLoot` builds the death's drop list and `EntityDeathEvent` is
//! the point where a plugin reads it and may replace it; `dropExperience`
//! (`LivingEntity`) awards the orbs unless the event zeroed
//! `setDroppedExp`. The `probe` guest answers the `entity-death` event with the rewrite
//! armed by `probe deathdrops replace|xp` (`plugins/probe/src/lib.rs`); unarmed it passes
//! the event through.
//!
//! The baseline is the same profile booted without its guest: a pass-through guest must
//! leave the kill's drops and experience exactly as the bare server rolls them.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "MobDropBot";

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds it; a bare
/// `cargo test` does not, so the guest tests skip there, and `BEICHEN_REQUIRE_PLUGIN_WASM=1`
/// turns the skip into a failure.
fn probe_wasm_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .any(|p| target.join(p).join("probe.wasm").is_file())
}

/// Boot the `probe` profile and connect the killer. `guest` loads the staged `probe` guest;
/// without it the same profile runs bare, which is the vanilla baseline. `None` when the
/// guest was asked for and is not built.
fn boot(guest: bool) -> Option<(TestServer, FakeClient)> {
    let mut srv = if guest {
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
        // `TestServer` boots the server; the binary path runs `install_mode` itself, so the
        // staged guest is loaded here as in `plugin_api_uhc.rs`.
        beichen_server::plugins::install(&mut srv.server);
        srv
    } else {
        TestServer::with_profile_no_plugins("probe")
            .expect("boot the probe profile without its guest")
    };
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// The stacks on the ground, as `(item name, count)`, sorted.
fn ground_items(srv: &TestServer) -> Vec<(String, i32)> {
    let mut items: Vec<(String, i32)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, .. } => Some((stack.item.name().to_string(), stack.count)),
            _ => None,
        })
        .collect();
    items.sort();
    items
}

/// Summon a zombie away from the killer, hurt it to death as `N`, and run the ticks its drops
/// and orbs need. Returns the ground items and the experience orbs the kill added.
fn kill_zombie(srv: &mut TestServer) -> (Vec<(String, i32)>, usize) {
    let orbs_before = srv.eids_of("minecraft:experience_orb").len();
    let zombie = srv.summon("minecraft:zombie", 4.5, 201.0, 4.5, "{NoAI:1b}");
    let out = srv.cmd(&format!(
        "damage @e[type=minecraft:zombie,limit=1] 1000 minecraft:player_attack by {N}"
    ));
    assert!(out.contains("Applied"), "the zombie took the damage: {out}");
    srv.tick_until("the zombie is removed", 200, |s| {
        s.entity_of(zombie).is_none_or(|e| e.removed)
    });
    srv.tick_n(2);
    let orbs = srv.eids_of("minecraft:experience_orb").len() - orbs_before;
    (ground_items(srv), orbs)
}

/// A guest that replaces the drops (`EntityDeathEvent.getDrops()` mutable) makes its list the
/// drop: the three diamonds the guest returned are on the ground and no vanilla rotten flesh is.
/// The guest left `dropped-experience` at the server's roll, so the kill still drops XP.
#[test]
fn a_guest_that_replaces_a_zombies_drops_makes_the_replacement_drop() {
    let Some((mut srv, _c)) = boot(true) else {
        return;
    };
    let out = srv.cmd("probe deathdrops replace");
    assert!(
        out.contains("deathdrops=replace"),
        "the guest armed the rewrite: {out}"
    );
    let (items, orbs) = kill_zombie(&mut srv);
    assert_eq!(
        items,
        vec![("minecraft:diamond".to_string(), 3)],
        "the guest's list is the whole drop"
    );
    assert!(
        orbs > 0,
        "the kill still drops experience ({orbs} orbs): dropped-experience was left at the roll"
    );
}

/// A guest that leaves the zombie alone passes the event through: the kill's drops and orbs are
/// the ones the bare server rolls for the same seed.
#[test]
fn a_guest_that_leaves_a_zombie_alone_keeps_the_vanilla_drops_and_xp() {
    let Some((mut guest, _c)) = boot(true) else {
        return;
    };
    let (guest_items, guest_orbs) = kill_zombie(&mut guest);
    let Some((mut bare, _b)) = boot(false) else {
        return;
    };
    let (bare_items, bare_orbs) = kill_zombie(&mut bare);
    assert!(
        guest_orbs > 0,
        "the kill drops experience under the guest ({guest_orbs} orbs)"
    );
    assert_eq!(
        guest_items, bare_items,
        "the vanilla drops are unchanged under a pass-through guest"
    );
    assert_eq!(
        guest_orbs, bare_orbs,
        "the vanilla experience is unchanged under a pass-through guest"
    );
}

/// A guest that zeroes `dropped-experience` (`EntityDeathEvent.setDroppedExp(0)`) suppresses the
/// award and nothing else: no orbs, and the drops are the vanilla ones the bare server rolls.
#[test]
fn a_guest_that_zeroes_the_experience_drops_no_orbs_and_keeps_the_drops() {
    let Some((mut guest, _c)) = boot(true) else {
        return;
    };
    let out = guest.cmd("probe deathdrops xp");
    assert!(
        out.contains("deathdrops=xp"),
        "the guest armed the experience rewrite: {out}"
    );
    let (guest_items, guest_orbs) = kill_zombie(&mut guest);
    let Some((mut bare, _b)) = boot(false) else {
        return;
    };
    let (bare_items, _) = kill_zombie(&mut bare);
    assert_eq!(
        guest_orbs, 0,
        "dropped-experience 0 suppresses the kill's orbs"
    );
    assert_eq!(
        guest_items, bare_items,
        "the drops are untouched by the experience rewrite"
    );
}
