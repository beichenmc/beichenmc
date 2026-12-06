//! The client brand and the plugin-channel registry through a live server, read back by the `probe` guest:
//! `minecraft:brand` in configuration (vanilla) and in play (the shape Velocity forwards to a backend),
//! `minecraft:register` lists, read through `player.get-client-brand-name` and `get-plugin-channels`.

use beichen_testkit::{FakeClient, TestServer};

const NAME: &str = "PmBrand";

/// Whether the `probe` guest was built; the guest-read assertions skip without it, as the other probe tests do.
fn probe_wasm_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .any(|p| target.join(p).join("probe.wasm").is_file())
}

/// Boot the `probe` profile with its guest staged.
fn boot() -> Option<TestServer> {
    if !probe_wasm_built() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p probe --target wasm32-wasip2)"
        );
        eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
        return None;
    }
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    Some(srv)
}

/// A `minecraft:brand` payload in the form Velocity writes it (`ProtocolUtils.writeString`): a varint
/// length, then the UTF-8 bytes.
fn brand_payload(brand: &str) -> Vec<u8> {
    let mut data = Vec::new();
    mc_protocol::write_utf8(&mut data, brand, 32767);
    data
}

#[test]
fn configuration_brand_reaches_the_guest() {
    let Some(mut srv) = boot() else { return };
    let _c = FakeClient::connect_with_brand(&mut srv, NAME, "vanilla");

    assert_eq!(srv.player(NAME).brand.as_deref(), Some("vanilla"));
    let read = srv.cmd(&format!("probe brand {NAME}"));
    assert!(read.contains("brand=vanilla"), "get-client-brand-name returns the configuration brand: {read}");
}

#[test]
fn play_brand_updates_the_brand_in_the_velocity_shape() {
    let Some(mut srv) = boot() else { return };
    let mut c = FakeClient::connect(&mut srv, NAME);
    assert_eq!(srv.player(NAME).brand, None, "no brand was sent at join");

    // Velocity forwards the client's brand as a length-prefixed string on `minecraft:brand`.
    c.send_plugin_message(&mut srv, "minecraft:brand", &brand_payload("Velocity (3.4.0)"));
    assert_eq!(srv.player(NAME).brand.as_deref(), Some("Velocity (3.4.0)"));
    assert!(srv.cmd(&format!("probe brand {NAME}")).contains("brand=Velocity (3.4.0)"));

    // A brand longer than 127 bytes needs a two-byte varint length; the old one-byte skip read it wrong.
    let long = "L".repeat(200);
    c.send_plugin_message(&mut srv, "minecraft:brand", &brand_payload(&long));
    assert_eq!(srv.player(NAME).brand.as_deref(), Some(long.as_str()));

    // A brand the decoder cannot frame is read whole, as Velocity's `readBrandMessage` reads it.
    c.send_plugin_message(&mut srv, "minecraft:brand", b"Foo");
    assert_eq!(srv.player(NAME).brand.as_deref(), Some("Foo"));
}

#[test]
fn registered_channels_are_listed_sorted() {
    let Some(mut srv) = boot() else { return };
    let mut c = FakeClient::connect(&mut srv, NAME);

    c.send_plugin_message(&mut srv, "minecraft:register", b"zeta:one\0alpha:two");
    let read = srv.cmd(&format!("probe channels {NAME}"));
    assert!(read.contains("channels=alpha:two,zeta:one"), "both registered channels are listed: {read}");
}
