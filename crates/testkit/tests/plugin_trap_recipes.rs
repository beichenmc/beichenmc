//! A guest that hides a vanilla recipe and registers a custom one in
//! `on-enable` and then traps leaves neither claim behind.
//!
//! `Plugins::load` runs `on-enable` directly, outside a guest window, and the
//! host drops the failed guest's store (and its recipe state) before returning
//! `Err`, so the post-window `take_disabled_plugins` drain never names it. The
//! load-failure branch must release the process-wide recipe state itself
//! (`Bukkit.addRecipe` restore, `DeathLocatorScen`).

use beichen_testkit::TestServer;

const VANILLA_ID: &str = "minecraft:stone_button";
const CUSTOM_ID: &str = "trapenable:audit_custom";

/// The newer of the `release` and `debug` builds of fixture guest `name`
/// (precheck builds debug into the same private dir the gate builds release
/// into), or `None` when it is not built. `BEICHEN_REQUIRE_PLUGIN_WASM=1`
/// turns the skip into a failure.
fn plugin_wasm(name: &str) -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    let found = ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join(format!("{name}.wasm")))
        .filter(|p| p.is_file())
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, p)| p);
    if found.is_none() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the {name} guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p {name})"
        );
        eprintln!("skipping: {name}.wasm absent");
    }
    found
}

#[test]
fn on_enable_trap_releases_the_failed_guests_recipe_claims() {
    let Some(wasm) = plugin_wasm("trapenable") else { return };
    let dir = std::env::temp_dir().join(format!(
        "beichen-trap-recipes-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).expect("fixture dir");
    std::fs::copy(&wasm, dir.join("trapenable.wasm")).expect("stage trapenable");

    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot");
    beichen_menu::recipes::enable_vanilla(VANILLA_ID);
    beichen_menu::recipes::remove_recipe(CUSTOM_ID);

    let plugins = beichen_server::plugins::load_plugins(&mut srv.server, &dir);
    let loaded = plugins.as_ref().map_or(0, |p| p.plugin_count());
    assert_eq!(loaded, 0, "trapenable traps in on-enable and must not join the host");

    assert!(
        !beichen_menu::recipes::is_vanilla_disabled(VANILLA_ID),
        "the vanilla recipe the failed guest hid is craftable again"
    );
    assert!(
        !beichen_menu::recipes::custom_recipes().iter().any(|r| r.id() == CUSTOM_ID),
        "the custom recipe the failed guest registered is gone"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
