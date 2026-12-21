//! `ClientboundRespawnPacket.dataToKeep` is `keepAllPlayerData ? 1 : 0`.
//!
//! Vanilla:
//!
//! ```java
//! byte dataToKeep = (byte)(keepAllPlayerData ? 1 : 0);
//! player.connection.send(new ClientboundRespawnPacket(player.createCommonSpawnInfo(playerLevel), dataToKeep));
//! ```
//!
//! (`PlayerList.respawn`, `PlayerList`), and the only two callers
//! are in `handleClientCommand(PERFORM_RESPAWN)`
//! (`ServerGamePacketListenerImpl`):
//!
//! * the end-credits return — `wonGame`, `RemovalReason.CHANGED_DIMENSION` —
//!   passes **true** → `dataToKeep = 1`;
//! * an ordinary death — `RemovalReason.KILLED` — passes **false** → `0`.
//!
//! `KEEP_ATTRIBUTE_MODIFIERS`/`KEEP_ENTITY_DATA` are the byte's bit meanings
//! (`ClientboundRespawnPacket`, `hasFlag`); they are NOT a
//! keep-inventory signal.
//!
//! This port derived the byte from the `keep_inventory` gamerule and sent 3 on
//! every respawn, which the `death` and `respawn` packet_diff scenarios report as
//! `copyMetadata: 3` against the oracle's `0`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Resp";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("spawnpoint {N} 0 201 0"));
    c.sync(&mut srv, 6);
    (srv, c)
}

/// The byte on the respawn packet of the last respawn the client saw.
fn data_to_keep(c: &FakeClient) -> u8 {
    c.all::<wp::Respawn>()
        .pop()
        .expect("a respawn must send the respawn packet")
        .data_to_keep
}

/// A death respawn sends 0.
#[test]
fn a_death_respawn_keeps_nothing() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "the player must be dead before respawning");

    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert!(!srv.player(N).dead, "alive after the respawn");
    assert_eq!(
        data_to_keep(&c),
        0,
        "a death respawn is PlayerList.respawn(player, false, KILLED) => dataToKeep 0 \
         (PlayerList, ServerGamePacketListenerImpl)",
    );
}

/// The gamerule must not change the byte: `keep_inventory` is applied by the
/// inventory restore, not by `copyMetadata`.
#[test]
fn keep_inventory_does_not_change_the_byte() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule keep_inventory true");
    srv.give(N, "stone", 8);
    c.sync(&mut srv, 2);
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);

    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert_eq!(
        data_to_keep(&c),
        0,
        "keep_inventory is not copyMetadata; the byte stays keepAllPlayerData's (0)",
    );
    assert_eq!(
        srv.count_item(N, "stone"),
        8,
        "and the inventory rule still has to be applied by its own path",
    );
}

/// The end-credits return is the `wonGame` arm of `handleClientCommand`
/// (`ServerGamePacketListenerImpl`): `PlayerList.respawn` with
/// `keepAllPlayerData` → `dataToKeep` 1 (`PlayerList`), the fresh
/// `ServerPlayer`'s `portalCooldown` stays 0 (`ServerPlayer`),
/// the vitals survive (`restoreFrom`, `ServerPlayer`) and
/// `wonGame` clears.
#[test]
fn the_end_credits_respawn_keeps_player_data() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("attribute {N} minecraft:safe_fall_distance modifier add testtag:perm 4 add_value"));
    srv.give(N, "stone", 8);
    srv.cmd(&format!("effect give {N} minecraft:speed 60 0"));
    c.sync(&mut srv, 2);
    {
        let p = srv.player_mut(N);
        p.seen_credits = true;
        p.won_game = true;
        p.health = 7.0;
        p.portal_cooldown = 10;
    }

    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);

    assert_eq!(
        data_to_keep(&c),
        1,
        "PlayerList.respawn(player, true, CHANGED_DIMENSION) => dataToKeep 1 \
         (PlayerList, ServerGamePacketListenerImpl)",
    );
    let p = srv.player(N);
    assert!(!p.won_game, "wonGame clears on the respawn");
    assert_eq!(p.attributes.value_now("safe_fall_distance"), 7.0, "credits preserve permanent modifiers");
    assert_eq!(p.portal_cooldown, 0, "a fresh ServerPlayer has portalCooldown 0");
    assert_eq!(p.health, 7.0, "keepAllPlayerData keeps the health");
    assert_eq!(
        srv.count_item(N, "stone"),
        8,
        "keepAllPlayerData keeps the inventory",
    );
    assert!(!p.effects.is_empty(),
        "keepAllPlayerData keeps active effects");
}

/// The `wonGame` player who also shows `dead` still takes the credits arm:
/// vanilla checks `wonGame` before the health gate.
#[test]
fn the_credits_arm_wins_over_the_death_gate() {
    let (mut srv, mut c) = boot();
    {
        let p = srv.player_mut(N);
        p.seen_credits = true;
        p.won_game = true;
        p.dead = true;
    }
    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert_eq!(
        data_to_keep(&c),
        1,
        "wonGame is checked before the health gate",
    );
    assert!(!srv.player(N).dead, "the respawn revives");
}

/// `server.properties` `hardcore=true` (production UHC, `server.properties:11`): the death arm of
/// `handleClientCommand` switches the respawned player to spectator (`ServerGamePacketListenerImpl`,
/// `if (this.server.isHardcore()) this.player.setGameMode(SPECTATOR)`).
#[test]
fn hardcore_death_respawns_in_spectator() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.hardcore = true;
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    assert!(srv.player(N).dead, "the player must be dead before respawning");

    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert!(!srv.player(N).dead, "the respawn revives");
    assert_eq!(
        srv.player(N).gamemode,
        beichen_player::GAMEMODE_SPECTATOR,
        "a hardcore death respawns as spectator (ServerGamePacketListenerImpl)",
    );
}

/// The end-credits return takes the `wonGame` arm, which has no hardcore swap (the swap is
/// inside the death arm only): a hardcore player who beat the Ender Dragon comes back in survival.
#[test]
fn hardcore_end_credits_return_stays_in_survival() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.hardcore = true;
    {
        let p = srv.player_mut(N);
        p.seen_credits = true;
        p.won_game = true;
    }
    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);
    assert_eq!(data_to_keep(&c), 1, "the credits arm sends dataToKeep 1");
    assert_eq!(
        srv.player(N).gamemode,
        beichen_player::GAMEMODE_SURVIVAL,
        "no hardcore spectator swap on the credits return",
    );
}

/// Hardcore death respawn goes through the full game-mode change: other clients
/// receive `PlayerInfoUpdate(UpdateGameMode = Spectator)` for the respawned player.
#[test]
fn hardcore_death_respawn_broadcasts_spectator_game_mode() {
    let (mut srv, mut c) = boot();
    let mut obs = FakeClient::connect(&mut srv, "Obs");
    obs.sync(&mut srv, 4);
    srv.server.core.config.hardcore = true;
    srv.cmd(&format!("kill {N}"));
    c.sync(&mut srv, 2);
    obs.sync(&mut srv, 2);
    let uuid = srv.player(N).identity.uuid;

    obs.clear_journal();
    c.clear_journal();
    c.respawn(&mut srv);
    srv.tick_n(3);
    obs.sync(&mut srv, 2);
    let mode = obs
        .all::<wp::PlayerInfoUpdate>()
        .into_iter()
        .flat_map(|p| p.entries)
        .filter(|e| e.profile_id == uuid)
        .filter_map(|e| e.game_mode)
        .map(|g| g.0)
        .next_back();
    assert_eq!(
        mode,
        Some(beichen_player::GAMEMODE_SPECTATOR),
        "observers must see the hardcore spectator switch in the tab list",
    );
    assert_eq!(srv.player(N).gamemode, beichen_player::GAMEMODE_SPECTATOR);
    assert_eq!(srv.player(N).previous_gamemode, Some(beichen_player::GAMEMODE_SURVIVAL));
}
