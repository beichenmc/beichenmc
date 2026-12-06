//! Vanilla spawn/respawn invulnerability is `ServerPlayer.isInvulnerableTo`
//! (`ServerPlayer`): `… || !connection.hasClientLoaded()`.
//! `hasClientLoaded` = `!waitingForRespawn && clientLoadedTimeoutTimer <= 0`
//! (`ServerGamePacketListenerImpl`). There is no separate
//! 60-tick protection timer on `ServerPlayer` — the timeout is only a
//! fallback if `PlayerLoaded` never arrives. `BYPASSES_INVULNERABILITY`
//! (`/kill`, void) does not skip this gate.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "InvA";

#[test]
fn spawn_invuln_until_client_loaded_timeout() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    let mut c = FakeClient::connect_with(&mut srv, N, false);
    assert!(c.joined, "{:?}", c.kicked);
    assert!(
        !srv.player(N).has_client_loaded(),
        "fresh join without PlayerLoaded must still be in the load window"
    );

    // Tick 10 of the 60-tick fallback (`clientLoadedTimeoutTimer` starts at
    // 60 and counts down in `tickClientLoadTimeout`). Connect may have
    // burned a few ticks waiting for the login packet.
    let left = srv.player(N).client_load_timeout;
    assert!(
        left > 50,
        "connect burned the load window: timeout={left}"
    );
    c.sync(&mut srv, (left - 50) as u32);
    assert_eq!(srv.player(N).client_load_timeout, 50);
    srv.cmd(&format!("damage {N} 5"));
    assert_eq!(
        srv.health(N),
        20.0,
        "damage at tick 10 must be ignored while !hasClientLoaded"
    );

    // Tick 61: timeout has reached 0, then one extra tick. Vanilla's
    // fallback treats the client as loaded.
    let wait = srv.player(N).client_load_timeout as u32 + 1;
    c.sync(&mut srv, wait);
    assert!(
        srv.player(N).has_client_loaded(),
        "60-tick fallback must unlock hasClientLoaded"
    );
    srv.cmd(&format!("damage {N} 5"));
    assert_eq!(
        srv.health(N),
        15.0,
        "damage at tick 61 must land once the timeout expires"
    );

    // Death + respawn restarts the timer (`markClientUnloadedAfterDeath` /
    // `restartClientLoadTimerAfterRespawn`). Damage inside the new window,
    // before PlayerLoaded, is ignored again.
    srv.cmd(&format!("kill {N}"));
    assert!(srv.player(N).dead, "kill after load must land");
    assert!(
        srv.player(N).waiting_for_respawn,
        "die must mark waitingForRespawn"
    );
    c.respawn(&mut srv);
    assert!(!srv.player(N).dead);
    assert!(
        !srv.player(N).has_client_loaded(),
        "respawn must restart the 60-tick load window (timeout={})",
        srv.player(N).client_load_timeout
    );
    srv.cmd(&format!("damage {N} 5"));
    assert_eq!(
        srv.health(N),
        20.0,
        "post-respawn damage before PlayerLoaded must be ignored"
    );
}

/// Vanilla's `hasClientLoaded()` packet gates are derived from
/// `!waitingForRespawn && clientLoadedTimeoutTimer <= 0`
/// (`ServerGamePacketListenerImpl`). Death sets
/// `waitingForRespawn` (`ServerPlayer`), respawn clears it and starts
/// the 60-tick window (`ServerGamePacketListenerImpl`), and
/// `PlayerLoaded` ends it early. The action/input/item handlers
/// must therefore reject the same packets while dead and during that window.
#[test]
fn player_action_and_item_packets_wait_for_client_loaded() {
    use beichen_server::gameplay::blocks::action;
    use mc_data::math::BlockPos;
    use mc_protocol::packets::play_clientbound_world as wp;
    use mc_protocol::packets::play_serverbound as sb;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule keep_inventory true");
    let mut c = FakeClient::connect_with(&mut srv, "LoadedActions", false);
    assert!(c.joined, "{:?}", c.kicked);
    srv.tp("LoadedActions", 0.5, 201.0, 0.5);
    srv.give("LoadedActions", "stone", 64);
    srv.give("LoadedActions", "dirt", 1);
    srv.give("LoadedActions", "elytra", 1);
    c.sync(&mut srv, 4);
    srv.player_mut("LoadedActions").inventory.slots[45] =
        beichen_menu::to_slot(mc_protocol::item::ItemStack {
            item: mc_data::item::Item::from_name("minecraft:elytra").expect("elytra"),
            count: 1,
            patch: Default::default(),
        });
    let p = srv.player_mut("LoadedActions");
    p.inventory.selected = 0;
    p.inventory.dirty.insert(36);
    p.inventory.dirty.insert(45);
    p.equipment_dirty = true;
    c.sync(&mut srv, 2);

    // The alive-but-not-loaded window is the same state a fresh respawn
    // enters. The raw PlayerInput record still updates, but shift does not.
    c.input_move(&mut srv, true, false, false, false, false, true, false);
    assert!(srv.player("LoadedActions").input_forward, "Player.setLastClientInput is unconditional");
    assert!(!srv.player("LoadedActions").input_shift, "setShiftKeyDown waits for hasClientLoaded");
    c.player_command(&mut srv, 1, 0);
    assert!(!srv.player("LoadedActions").input_sprint, "START_SPRINTING waits for hasClientLoaded");

    let main_before = srv.player("LoadedActions").inventory.slots[36].0.clone();
    let off_before = srv.player("LoadedActions").inventory.slots[45].0.clone();
    c.swap_offhand(&mut srv);
    assert_eq!(srv.player("LoadedActions").inventory.slots[36].0, main_before, "SWAP_ITEM_WITH_OFFHAND is gated");
    assert_eq!(srv.player("LoadedActions").inventory.slots[45].0, off_before, "offhand stays put");

    // UseItem's rotation and sequence ack are inside its loaded branch too.
    c.send(
        sb::UseItem::ID,
        &sb::UseItem { hand: 0, sequence: 1234, y_rot: 90.0, x_rot: 45.0 },
    );
    c.sync(&mut srv, 1);
    assert_eq!(srv.player("LoadedActions").y_rot, 0.0, "UseItem rotation waits for hasClientLoaded");
    assert_eq!(srv.player("LoadedActions").block_changed_ack_pending, -1, "UseItem does not ack while unloaded");
    assert!(
        !c.all::<wp::BlockChangedAck>().iter().any(|ack| ack.sequence == 1234),
        "no BlockChangedAck for the refused sequence"
    );

    c.send(
        sb::UseItemOn::ID,
        &sb::UseItemOn {
            hand: 0,
            sequence: 4321,
            block_hit: mc_protocol::BlockHitResult {
                pos: BlockPos::new(0, 201, 0),
                direction: 1,
                cursor: mc_data::math::Vec3::new(0.5, 1.0, 0.5),
                inside: false,
                world_border_hit: false,
            },
        },
    );
    c.sync(&mut srv, 1);
    assert_eq!(srv.player("LoadedActions").block_changed_ack_pending, -1, "UseItemOn does not ack while unloaded");

    // Load by timeout, proving the same code is not permanently disabled.
    let timeout = srv.player("LoadedActions").client_load_timeout as u32 + 1;
    c.sync(&mut srv, timeout);
    assert!(srv.player("LoadedActions").has_client_loaded());
    c.player_command(&mut srv, 1, 0);
    assert!(srv.player("LoadedActions").input_sprint, "loaded START_SPRINTING works");
    c.swap_offhand(&mut srv);
    assert_eq!(srv.player("LoadedActions").inventory.slots[36].0, off_before, "loaded swap puts elytra in mainhand");
    assert_eq!(srv.player("LoadedActions").inventory.slots[45].0, main_before, "loaded swap puts stone in offhand");

    // Put a harmless stone back in mainhand and keep a second stack for the
    // dead DROP_ALL_ITEMS reproduction. keep_inventory preserves both through
    // death, so any disappearance comes from the refused packet.
    let stone = main_before.clone().expect("stone was in mainhand before the swap");
    srv.player_mut("LoadedActions").inventory.slots[36] = beichen_menu::to_slot(stone);
    srv.give("LoadedActions", "stone", 64);
    c.sync(&mut srv, 3);
    let count_before = srv.count_item("LoadedActions", "stone");
    assert_eq!(count_before, 192, "three full stone stacks before death");
    srv.cmd("kill LoadedActions");
    srv.tick();
    assert!(srv.player("LoadedActions").dead);
    assert!(srv.player("LoadedActions").waiting_for_respawn);
    assert!(!srv.player("LoadedActions").has_client_loaded());

    c.send(
        sb::PlayerAction::ID,
        &sb::PlayerAction {
            action: action::DROP_ALL_ITEMS,
            pos: BlockPos::new(0, 0, 0),
            direction: 0,
            sequence: 0,
        },
    );
    c.sync(&mut srv, 1);
    assert_eq!(
        srv.count_item("LoadedActions", "stone"),
        count_before,
        "dead DROP_ALL_ITEMS is refused"
    );
    assert!(
        srv.item_entities().iter().all(|(eid, _)| srv.item_entity_name(*eid).as_deref() != Some("minecraft:stone")),
        "the refused dead drop spawned no stone"
    );

    // Respawn enters the 60-tick window. DROP_ALL_ITEMS and START_SPRINTING
    // remain refused until PlayerLoaded, while a loaded player is unaffected.
    c.respawn(&mut srv);
    assert!(!srv.player("LoadedActions").has_client_loaded());
    c.drop_item_action(&mut srv, true);
    assert_eq!(
        srv.count_item("LoadedActions", "stone"),
        count_before,
        "post-respawn DROP_ALL_ITEMS is refused before PlayerLoaded"
    );
    c.player_command(&mut srv, 2, 0);
    assert!(srv.player("LoadedActions").input_sprint, "post-respawn STOP_SPRINTING is refused, sprint stays");

    c.send(sb::PlayerLoaded::ID, &sb::PlayerLoaded);
    c.sync(&mut srv, 1);
    assert!(srv.player("LoadedActions").has_client_loaded(), "PlayerLoaded ends the respawn window");
    c.player_command(&mut srv, 2, 0);
    assert!(!srv.player("LoadedActions").input_sprint, "loaded STOP_SPRINTING works");
    c.player_command(&mut srv, 1, 0);
    assert!(srv.player("LoadedActions").input_sprint, "loaded START_SPRINTING works again");
    c.drop_item_action(&mut srv, true);
    assert_eq!(
        srv.count_item("LoadedActions", "stone"),
        count_before - 64,
        "loaded DROP_ALL_ITEMS drops exactly the selected stack"
    );

    // A rejected on-ground move packet is a block action too: it must not
    // bank fall distance while the client is waiting to load.
    let p = srv.player_mut("LoadedActions");
    p.waiting_for_respawn = true;
    p.fall_distance = 10.0;
    let before = p.pos;
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos {
            x: before.x + 8.0,
            y: before.y,
            z: before.z,
            on_ground: true,
            horizontal_collision: false,
        },
    );
    c.sync(&mut srv, 1);
    assert_eq!(srv.player("LoadedActions").fall_distance, 10.0, "unloaded move is ignored");
    assert_eq!(srv.player("LoadedActions").last_fall_distance, 0.0, "unloaded move banks no fall");
}
