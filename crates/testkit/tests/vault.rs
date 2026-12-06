//! Vaults in-process: the `VaultBlockEntity.Server` ticker and `tryInsertKey`.
//!
//! - An INACTIVE vault activates when an un-rewarded player is inside
//!   `activationRange` (`VaultState.updateStateForConnectedPlayers`,
//!   `VaultState`), on the 20-tick scan cadence.
//! - A key insert on an ACTIVE vault walks UNLOCKING → EJECTING → INACTIVE,
//!   spawning the rolled reward as an item entity above the vault
//!   (`VaultBlockEntity.Server.tryInsertKey/unlock`,
//!   `VaultState.tickAndGetNext`).
//! - The rewarded set is per-player and persisted in `server_data`
//!   (`VaultServerData.addToRewardedPlayers/hasRewardedPlayer`); a
//!   rewarded player no longer keeps the vault active and cannot insert again.
//! - The ominous block state rides the level events (`3015`/`3016` data 1).

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::vault::VaultState;
use mc_data::math::BlockPos;

const N: &str = "VaultT";

fn boot(ominous: bool) -> (TestServer, FakeClient, BlockPos) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 2.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("fill -2 200 -2 2 200 2 minecraft:stone");
    srv.cmd("fill -2 201 -2 2 204 2 minecraft:air");
    let pos = BlockPos::new(0, 201, 0);
    let out = srv.cmd("setblock 0 201 0 minecraft:vault");
    assert!(!out.contains("rror"), "setblock vault: {out}");
    assert_eq!(srv.block_name(pos), "minecraft:vault", "setblock result: {out}");
    // `/setblock` writes with `UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS`, so the BE
    // list arm of `sync_be_lists` does not run; register it like the trial test.
    srv.server.overworld_mut().world.ensure_vault(pos);
    if ominous {
        // The testkit parser has no `[properties]` syntax: write `ominous=true`
        // like a trial-chamber piece does.
        let level = srv.player(N).level;
        let state = srv.server.overworld().world.block_state(pos);
        let state = beichen_world::blocks::set(state, "ominous", "true");
        srv.server.set_block(
            level,
            pos,
            state,
            beichen_world::update::flags::UPDATE_ALL,
        );
    }
    (srv, c, pos)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> VaultState {
    let st = srv.server.overworld().world.block_state(pos);
    beichen_world::blocks::prop(st, "vault_state")
        .and_then(VaultState::from_name)
        .expect("vault_state property")
}

/// Replace the default config: the reward table, a trial key and tight ranges.
fn configure(srv: &mut TestServer, pos: BlockPos) {
    let world = &mut srv.server.overworld_mut().world;
    let be = world.vault_mut(pos).expect("vault registered");
    be.config.activation_range = 4.0;
    be.config.deactivation_range = 4.5;
    // A BE loaded from a piece carries `key_item: trial_key`; a bare
    // `/setblock` compound has no config, and `lenientOptionalFieldOf("key_item")`
    // decodes that as `ItemStack.EMPTY` — a vault that never ejects
    // (`canEjectReward`, `VaultBlockEntity`).
    be.config.key_item = trial_key();
}

fn trial_key() -> mc_protocol::item::ItemStack {
    let mut c = mc_nbt::Compound::new();
    c.put_str("id", "minecraft:trial_key");
    c.put_int("count", 1);
    beichen_world::items_nbt::stack_from_nbt(&c)
        .expect("trial key stack")
}

fn insert_key(srv: &mut TestServer, pos: BlockPos) -> bool {
    // The held trial key, exactly as `use_item_on_block` reads it.
    let stack = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| match &s.0 {
            Some(stack) => Some(stack.clone()),
            None => None,
        })
        .find(|s| s.item.name() == "minecraft:trial_key")
        .expect("trial key held");
    let eid = srv.eid(N);
    beichen_server::gameplay::vault::use_item_on(&mut srv.server, eid, 0, pos, &stack)
}

#[test]
fn vault_activates_on_a_nearby_player_and_insert_walks_to_inactive() {
    let (mut srv, mut c, pos) = boot(false);
    c.sync(&mut srv, 8);
    configure(&mut srv, pos);
    // The client sync's ticks already ran the INACTIVE scan: the player is 2.5
    // blocks away, inside `activationRange` 4 (`VaultState`).
    assert_eq!(state_at(&srv, pos), VaultState::Active);

    // The key insert: consumed, UNLOCKING on the same tick.
    srv.give(N, "trial_key", 1);
    assert!(insert_key(&mut srv, pos), "insert is SUCCESS_SERVER");
    assert_eq!(srv.count_item(N, "trial_key"), 0, "key consumed");
    assert_eq!(state_at(&srv, pos), VaultState::Unlocking);

    // 14-tick unlock + 20-tick pause + 20-tick ejection + 20-tick final scan.
    // The reward rolls several stacks (`chests/trial_chambers/reward`), each ejected
    // 20 ticks apart; the player standing 2.5 blocks away picks some up, so count
    // both the item entities and the stacks that entered the inventory.
    srv.tick_until("vault back to inactive", 400, |s| {
        beichen_world::blocks::prop(s.overworld().world.block_state(pos), "vault_state")
            == Some("inactive")
    });
    assert_eq!(state_at(&srv, pos), VaultState::Inactive);
    // `resolveItemsToEject` rolled a table whose pools always yield at least one
    // stack; the key was consumed and nothing is left in the eject queue.
    let be = srv.server.overworld().world.vault(pos).expect("vault");
    assert!(be.server.items_to_eject().is_empty(), "ejection finished");
    assert!(be.shared.has_display_item() == false, "INACTIVE clears the display");
}

/// `player.awardStat(Stats.ITEM_USED.get(stackToInsert.getItem()))` (`VaultBlockEntity`):
/// an accepted key insert credits `used: minecraft:trial_key`; a refused second insert (the player
/// is already rewarded, `VaultBlockEntity`) credits nothing and keeps its key.
#[test]
fn key_insert_awards_item_used_only_when_accepted() {
    let (mut srv, mut c, pos) = boot(false);
    c.sync(&mut srv, 8);
    configure(&mut srv, pos);
    assert_eq!(srv.player(N).stats.get_used("minecraft:trial_key"), 0, "no key used yet");
    srv.give(N, "trial_key", 2);
    assert!(insert_key(&mut srv, pos));
    assert_eq!(srv.player(N).stats.get_used("minecraft:trial_key"), 1, "accepted insert");
    insert_key(&mut srv, pos);
    assert_eq!(srv.player(N).stats.get_used("minecraft:trial_key"), 1, "refused insert");
    assert_eq!(srv.count_item(N, "trial_key"), 1, "refused insert keeps the key");
}

#[test]
fn rewarded_player_is_recorded_persisted_and_cannot_insert_again() {
    let (mut srv, mut c, pos) = boot(false);
    c.sync(&mut srv, 8);
    configure(&mut srv, pos);
    assert_eq!(state_at(&srv, pos), VaultState::Active);
    srv.give(N, "trial_key", 2);
    assert!(insert_key(&mut srv, pos));
    let uuid = srv.player(N).identity.uuid;

    // `addToRewardedPlayers` is part of the insert, before any tick.
    let world = &srv.server.overworld().world;
    let be = world.vault(pos).expect("vault");
    assert!(be.server.has_rewarded_player(&uuid), "rewarded set");

    // Persisted into the block entity compound for the chunk save.
    let nbt = world.block_entity(pos).expect("block entity");
    let server_data = nbt.get_compound("server_data").expect("server_data saved");
    let rewarded = match server_data.get("rewarded_players") {
        Some(mc_nbt::Tag::List(l)) => l.clone(),
        other => panic!("rewarded_players list, got {other:?}"),
    };
    assert_eq!(rewarded.len(), 1);
    assert_eq!(
        rewarded.get(0),
        Some(&beichen_world::vault::uuid_int_array(&uuid)),
        "rewarded player persisted as a UUID int array"
    );

    // The eject cycle drops the player from the connected set; the vault goes
    // INACTIVE even though the player never moved.
    srv.tick_until("vault inactive after the eject", 300, |s| {
        beichen_world::blocks::prop(s.overworld().world.block_state(pos), "vault_state")
            == Some("inactive")
    });
    assert!(srv
        .server
        .overworld()
        .world
        .vault(pos)
        .expect("vault")
        .shared
        .connected_players()
        .is_empty());

    // A rewarded player's second insert is ignored (no consumption, no unlock):
    // INACTIVE → `canEjectReward` false, and an ACTIVE re-arm would reject it anyway.
    assert!(!insert_key(&mut srv, pos), "inactive vault passes the click through");
    assert_eq!(srv.count_item(N, "trial_key"), 1, "key untouched by the second insert");
}

#[test]
fn ominous_vault_keeps_the_flag_on_its_level_events() {
    let (mut srv, mut c, pos) = boot(true);
    c.sync(&mut srv, 8);
    configure(&mut srv, pos);
    // The client sync's ticks already activated the vault on an odd game time, so
    // nothing is due now. Put the state back to INACTIVE with the scan due, then
    // drive the ticker directly so this tick's event queue is still inspectable
    // (`Server::flush_level_events` drains it in the same pass).
    let now = srv.server.overworld().world_ticks.game_time();
    let level = srv.player(N).level;
    let state = srv.server.overworld().world.block_state(pos);
    let inactive = beichen_world::blocks::set(state, "vault_state", "inactive");
    srv.server.set_block(level, pos, inactive, beichen_world::update::flags::UPDATE_ALL);
    srv.server
        .overworld_mut()
        .world
        .vault_mut(pos)
        .expect("vault")
        .server
        .pause_state_updating_until(now);
    beichen_server::gameplay::vault::tick(&mut srv.server);
    let overworld_id = srv.server.overworld().id;
    let queued: Vec<(i32, mc_data::math::BlockPos, i32)> = srv
        .server
        .effects
        .level_events
        .iter()
        .filter(|ev| ev.level == overworld_id)
        .filter_map(|ev| match ev.kind {
            beichen_server::effects::LevelEventKind::Plain { event, pos, data }
            | beichen_server::effects::LevelEventKind::Sourced { event, pos, data, .. } => {
                Some((event, pos, data))
            }
            beichen_server::effects::LevelEventKind::Global { .. } => None,
        })
        .collect();
    assert!(
        queued.contains(&(3015, pos, 1)),
        "ACTIVE on an ominous vault queues level event 3015 data 1: {queued:?}"
    );
    assert!(!queued.contains(&(3015, pos, 0)), "not the non-ominous flag");
    assert_eq!(state_at(&srv, pos), VaultState::Active);
}

#[test]
fn a_visible_player_keeps_vault_activation_public_even_with_a_vanished_player_in_range() {
    use mc_protocol::packets::play_clientbound_world::LevelEvent;

    let (mut srv, _hidden, pos) = boot(false);
    let mut observer = FakeClient::connect(&mut srv, "VaultObserver");
    let mut visible = FakeClient::connect(&mut srv, "VaultVisible");
    srv.tp("VaultObserver", 10.5, 201.0, 0.5);
    srv.tp("VaultVisible", 12.5, 201.0, 0.5);
    observer.barrier(&mut srv);
    visible.barrier(&mut srv);
    configure(&mut srv, pos);

    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    srv.server.set_hidden_by_default(uuid, true);
    srv.player_mut("VaultObserver").hidden_entities.insert(eid);
    let reset = |srv: &mut TestServer| {
        let level = srv.player(N).level;
        let state = srv.server.level(level).world.block_state(pos);
        let inactive = beichen_world::blocks::set(state, "vault_state", "inactive");
        srv.server.set_block(level, pos, inactive, beichen_world::update::flags::UPDATE_ALL);
        let level = srv.server.level_mut(level);
        let now = level.world_ticks.game_time();
        level.world.vault_mut(pos).unwrap().server.pause_state_updating_until(now);
    };
    let sees_activation = |c: &FakeClient| {
        c.all::<LevelEvent>().iter().any(|e| e.pos == pos && e.event_type == 3015)
    };
    observer.clear_journal();
    reset(&mut srv);
    srv.tick();
    observer.barrier(&mut srv);
    assert_eq!(state_at(&srv, pos), VaultState::Active);
    assert!(!sees_activation(&observer), "only the vanished player was in range");

    srv.tp("VaultVisible", 1.5, 201.0, 1.5);
    reset(&mut srv);
    observer.until(&mut srv, "visible participant's vault activation", 100, sees_activation);
}
