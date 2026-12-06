//! API 0.8.0 (R103-R108) through a LIVE server, each read back through the `probe` guest:
//! the categorized sound (`play-sound-in-categorized`), the `projectile-launch` event for a
//! player's bow arrow and snowball, and the client-side reads `get-client-options`,
//! `get-plugin-channels`, `get-protocol-version` and `get-connect-host`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::configuration as cfg;
use mc_protocol::packets::play_clientbound_world as wp;

const NAME: &str = "ApiV080";

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds it; a bare
/// `cargo test` does not, so these tests skip there, and `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns
/// the skip into a failure.
fn probe_wasm_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .any(|p| target.join(p).join("probe.wasm").is_file())
}

/// Boot the `probe` profile with its guest staged and connect one player on the ground.
fn boot() -> Option<(TestServer, FakeClient)> {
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
    let mut c = FakeClient::connect(&mut srv, NAME);
    srv.tp(NAME, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(NAME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// R103 — `play-sound-in-categorized` reaches the client with its category's ordinal on the wire
/// (`ClientboundSoundPacket.source`). `players` is `SoundSource.PLAYERS`, ordinal 7.
#[test]
fn a_categorized_sound_carries_its_category_on_the_wire() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    c.clear_journal();
    let out = srv.cmd("probe soundcat");
    assert!(out.contains("soundcat=ok"), "the guest sent the sound: {out}");
    c.sync_settled(&mut srv, 3);
    let sound = c.last::<wp::Sound>().expect("the client received a sound packet");
    assert_eq!(sound.source, 7, "SoundSource.PLAYERS is ordinal 7 (SoundSource)");
    assert_eq!(sound.sound, SoundEvent::named("minecraft:block.anvil.land"));
}

/// R104 — `events.projectile-launch` fires for a player's bow arrow and for a thrown snowball,
/// with the entity's type name and the launching player's uuid (Paper `ProjectileLaunchEvent`).
#[test]
fn a_players_arrow_and_snowball_fire_projectile_launch() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    srv.give(NAME, "bow", 1);
    srv.give(NAME, "arrow", 8);
    c.hold(&mut srv, "bow");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(25);
    c.release_use(&mut srv);
    c.sync(&mut srv, 1);
    srv.tick_n(2);
    let uuid = srv.player(NAME).identity.uuid.to_string();
    let read = srv.cmd("probe projlaunch");
    assert!(read.contains("kind=minecraft:arrow"), "the arrow launch reaches the guest: {read}");
    assert!(
        read.contains(&format!("shooter={uuid}")),
        "the launch names the launching player: {read}"
    );

    srv.give(NAME, "snowball", 4);
    c.hold(&mut srv, "snowball");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    let read = srv.cmd("probe projlaunch");
    assert!(
        read.contains("kind=minecraft:snowball"),
        "a thrown snowball fires the event too: {read}"
    );
}

/// R105 — `get-client-options` returns what the client declared in its latest settings resend
/// (locale, raw view distance, chat visibility and colours, skin parts, main hand, filtering,
/// listings, particle status), not the connect defaults.
#[test]
fn client_options_read_back_what_the_client_declared() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    c.send_client_options(
        &mut srv,
        cfg::ClientInformation {
            language: "fr_fr".into(),
            view_distance: 6,
            chat_visibility: 1,
            chat_colors: false,
            model_customisation: 0x55,
            main_hand: 0,
            text_filtering_enabled: true,
            allows_listing: false,
            particle_status: 2,
        },
    );
    let read = srv.cmd(&format!("probe clientopts {NAME}"));
    assert!(
        read.contains(
            "locale=fr_fr view=6 chat=system colors=false skin=85 hand=left filter=true \
             listings=false particles=minimal"
        ),
        "the guest reads the declared options: {read}"
    );
}

/// R106 — `get-plugin-channels` follows the client's `minecraft:register` and
/// `minecraft:unregister` payloads (NUL-separated names), read back sorted.
#[test]
fn plugin_channels_follow_register_and_unregister() {
    let Some((mut srv, mut c)) = boot() else {
        return;
    };
    c.send_plugin_message(&mut srv, "minecraft:register", b"zeta:one\0alpha:two\0");
    c.send_plugin_message(&mut srv, "minecraft:unregister", b"zeta:one\0");
    let read = srv.cmd(&format!("probe channels {NAME}"));
    assert!(
        read.contains("channels=alpha:two"),
        "register adds, unregister removes, and the list is sorted: {read}"
    );
}

/// R107/R108 — the handshake the client sent: its declared protocol version, and the host and
/// port it typed (the test client types `127.0.0.1` on the server's port).
#[test]
fn the_handshake_reaches_the_guest() {
    let Some((mut srv, _c)) = boot() else {
        return;
    };
    let proto = srv.cmd(&format!("probe protocolver {NAME}"));
    assert!(
        proto.contains(&format!("protocol={}", mc_data::PROTOCOL_VERSION)),
        "the declared protocol is the server's: {proto}"
    );
    let host = srv.cmd(&format!("probe connecthost {NAME}"));
    assert!(
        host.contains(&format!("host=127.0.0.1 port={}", srv.port())),
        "the typed host and port reach the guest: {host}"
    );
}
