//! `BeaconBlock` / `BeaconBlockEntity` (`minecraft:beacon`) — the S05
//! block-entity port.
//!
//! Covers, against the vanilla anchors in `beichen_world::beacon` and
//! `beichen_server::gameplay::beacon`:
//!   - the pyramid scan (`updateBase`, `BeaconBlockEntity`):
//!     complete layers only, 4 max, and only while the beam is open
//!     (`tick`),
//!   - `applyEffects`: `(9 + levels*2) * 20` ticks at
//!     `levels*10+10` range, amplifier 1 for a `levels == 4` primary that
//!     equals the secondary,
//!   - the block hit that opens the menu (`getMenuProvider`, `BeaconBlock`), whose
//!     `BlockHitResult` carries the face the client clicked,
//!   - `BeaconMenu` (`BeaconMenu`): the `#beacon_payment_items`
//!     payment slot (max stack 1),
//!   - `ServerGamePacketListenerImpl.handleSetBeaconPacket`:
//!     paying the payment item sets the powers; an invalid power list or no
//!     payment disconnects the sender.

use beichen_server::gameplay::blocks;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_serverbound::SetBeacon;

const N: &str = "BeaconBot";
const FAR: &str = "BeaconFar";
const BEACON: BlockPos = BlockPos::new(0, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Fill `layers` full iron pyramid layers below a beacon at (cx, 201, cz)
/// (`updateBase` layer k = the `(2k+1)²` square k blocks down).
fn build_pyramid(srv: &mut TestServer, cx: i32, cz: i32, layers: usize) {
    for k in 1..=layers {
        let h = k as i32;
        let out = srv.cmd(&format!(
            "fill {} {} {} {} {} {} minecraft:iron_block",
            cx - h,
            201 - k,
            cz - h,
            cx + h,
            201 - k,
            cz + h
        ));
        assert!(!out.contains("Failed"), "pyramid layer {k}: {out}");
    }
}

fn place_beacon(srv: &mut TestServer, cx: i32, cz: i32, layers: usize) {
    build_pyramid(srv, cx, cz, layers);
    let out = srv.cmd(&format!("setblock {cx} 201 {cz} minecraft:beacon"));
    assert!(!out.contains("Failed"), "beacon setblock: {out}");
}

/// The beacon block entity's live levels at (cx, 201, cz).
fn levels(srv: &TestServer, cx: i32, cz: i32) -> i32 {
    srv.server
        .overworld()
        .world
        .beacon(BlockPos::new(cx, 201, cz))
        .map(|b| b.levels)
        .unwrap_or(-1)
}

/// Tick until the beacon's first `gameTime % 80` level scan has run
/// (`updateBase`) — `BeaconMenu.updateEffects` validates against the
/// levels data slot, so the powers cannot be set before it.
fn wait_levels(srv: &mut TestServer, cx: i32, cz: i32, want: i32) {
    for _ in 0..400 {
        if levels(srv, cx, cz) == want {
            return;
        }
        srv.tick();
    }
    assert_eq!(levels(srv, cx, cz), want, "level scan never reached {want}");
}

/// Drive the production `use_item_on` dispatch at the beacon (empty hand →
/// `BeaconBlock.useWithoutItem` → menu), like `beehive_block.rs` does.
fn open_beacon_menu(srv: &mut TestServer, c: &mut FakeClient) {
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos: BEACON,
            direction: 1,
            cursor: mc_data::math::Vec3::new(0.5, 0.5, 0.5),
            inside: false,
            world_border_hit: false,
        },
        1,
        0,
    );
    c.until(&mut *srv, "beacon menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:beacon");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
}

/// `add_player_slots` puts flat 9 at menu slot 1 (one local slot), so the
/// menu index of an inventory flat is `flat - 8`.
fn menu_idx(flat: i16) -> i16 {
    flat - 8
}

/// Click `item` from the player inventory into menu `slot`.
fn place_into(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(&mut *srv, menu_idx(flat));
    c.click_open(&mut *srv, slot);
}

fn effect_id(name: &str) -> i32 {
    mc_data::registry::protocol_id("minecraft:mob_effect", name).expect("registered mob effect")
}

#[test]
fn pyramid_scan_counts_complete_layers_only() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Three independent pyramids on the pinned platform: a full one (4
    // levels), a two-layer one (2 levels), and none (0).
    place_beacon(&mut srv, 0, 0, 4);
    place_beacon(&mut srv, 10, 0, 2);
    place_beacon(&mut srv, -10, 0, 0);
    for _ in 0..250 {
        srv.tick();
    }
    assert_eq!(levels(&srv, 0, 0), 4, "9+25+49+81 full pyramid → 4 levels");
    assert_eq!(levels(&srv, 10, 0), 2, "3x3 + 5x5 → 2 levels");
    assert_eq!(levels(&srv, -10, 0), 0, "no pyramid → 0 levels");
}

#[test]
fn blocked_beam_disables_the_level_scan() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    place_beacon(&mut srv, 0, 0, 4);
    let out = srv.cmd("setblock 0 202 0 minecraft:stone");
    assert!(!out.contains("Failed"), "blocking stone: {out}");
    for _ in 0..250 {
        srv.tick();
    }
    // `tick` only runs `updateBase` with `beamSections` non-empty
    // (`BeaconBlockEntity`); the opaque cell above the beacon
    // ends the beam walk with no open beam.
    assert_eq!(levels(&srv, 0, 0), 0, "no beam → no level scan");
}

#[test]
fn effects_apply_in_range_with_vanilla_duration_and_amplifier() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A second player outside `levels*10+10 = 50` of the beacon.
    let mut far = FakeClient::connect(&mut srv, FAR);
    srv.tp(FAR, 60.0, 201.0, 0.5);
    far.sync(&mut srv, 4);

    place_beacon(&mut srv, 0, 0, 4);
    wait_levels(&mut srv, 0, 0, 4);
    open_beacon_menu(&mut srv, &mut c);
    srv.give(N, "emerald", 1);
    place_into(&mut srv, &mut c, "emerald", 0);
    // Primary == secondary with a full pyramid: amplifier 1
    // (`applyEffects`).
    c.send(
        SetBeacon::ID,
        &SetBeacon {
            primary: Some(effect_id("minecraft:speed")),
            secondary: Some(effect_id("minecraft:speed")),
        },
    );
    let speed = effect_id("minecraft:speed");
    c.until(&mut srv, "speed applied", 3000, |c| c.effects.contains_key(&speed));

    // `durationTicks = (9 + levels * 2) * 20` = 340, `baseAmp` = 1.
    assert_eq!(
        c.effects.get(&speed).copied(),
        Some((1, 340)),
        "speed amplifier 1, duration 340"
    );
    assert!(
        srv.player(FAR).effects.is_empty(),
        "the player 59 blocks away gets nothing: {:?}",
        srv.player(FAR).effects.keys().collect::<Vec<_>>()
    );
}

#[test]
fn partial_pyramid_applies_the_primary_at_amplifier_zero() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    place_beacon(&mut srv, 0, 0, 1);
    wait_levels(&mut srv, 0, 0, 1);
    open_beacon_menu(&mut srv, &mut c);
    srv.give(N, "emerald", 1);
    place_into(&mut srv, &mut c, "emerald", 0);
    c.send(
        SetBeacon::ID,
        &SetBeacon {
            primary: Some(effect_id("minecraft:haste")),
            secondary: None,
        },
    );
    let haste = effect_id("minecraft:haste");
    c.until(&mut srv, "haste applied", 3000, |c| c.effects.contains_key(&haste));
    // One layer → levels 1: `durationTicks` = (9+2)*20 = 220, amp 0.
    assert_eq!(
        c.effects.get(&haste).copied(),
        Some((0, 220)),
        "haste amplifier 0, duration 220"
    );
}

#[test]
fn menu_payment_slot_takes_payment_items_and_rejects_others() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    place_beacon(&mut srv, 0, 0, 1);
    wait_levels(&mut srv, 0, 0, 1);
    open_beacon_menu(&mut srv, &mut c);
    assert_eq!(c.open_items.len(), 37, "1 payment slot + 36 player slots");
    assert!(c.open_data.len() >= 3, "ContainerSetData levels/primary/secondary");

    // `PaymentSlot.mayPlace`: stone is not in `#beacon_payment_items`.
    srv.give(N, "stone", 1);
    let stone_flat = c.wait_inv_slot(&mut srv, "stone");
    c.click_open(&mut srv, menu_idx(stone_flat));
    c.click_open(&mut srv, 0);
    assert_eq!(c.open_slot_name(0), None, "stone is refused");
    assert_eq!(c.carried_name(), Some("minecraft:stone"), "the stone stays on the cursor");
    c.click_open(&mut srv, menu_idx(stone_flat)); // put it back

    // Emerald is a payment item; `PaymentSlot.getMaxStackSize` = 1, so one
    // of a two-stack lands and one stays on the cursor.
    srv.give(N, "emerald", 2);
    place_into(&mut srv, &mut c, "emerald", 0);
    assert_eq!(c.open_slot_name(0), Some("minecraft:emerald"), "emerald accepted");
    assert_eq!(
        c.open_stack(0).0.as_ref().map(|s| s.count),
        Some(1),
        "payment slot caps the stack at 1"
    );
    assert_eq!(c.carried_name(), Some("minecraft:emerald"), "the second emerald stays on the cursor");
}

#[test]
fn set_beacon_pays_the_payment_and_sets_the_powers() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    place_beacon(&mut srv, 0, 0, 1);
    wait_levels(&mut srv, 0, 0, 1);
    open_beacon_menu(&mut srv, &mut c);
    srv.give(N, "emerald", 1);
    place_into(&mut srv, &mut c, "emerald", 0);
    c.send(
        SetBeacon::ID,
        &SetBeacon {
            primary: Some(effect_id("minecraft:speed")),
            secondary: None,
        },
    );
    c.until(&mut srv, "payment consumed", 3000, |c| c.open_slot_name(0).is_none());
    assert_eq!(
        srv.server.overworld().world.beacon(BEACON).and_then(|b| b.primary),
        Some("minecraft:speed"),
        "the block entity stores the primary power"
    );
    c.until(&mut srv, "data slots synced", 3000, |c| {
        c.open_data.len() >= 2 && c.open_data[1] == (effect_id("minecraft:speed") + 1) as i16
    });
}

#[test]
fn set_beacon_with_invalid_effects_disconnects() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    place_beacon(&mut srv, 0, 0, 1);
    wait_levels(&mut srv, 0, 0, 1);
    open_beacon_menu(&mut srv, &mut c);
    srv.give(N, "emerald", 1);
    place_into(&mut srv, &mut c, "emerald", 0);
    // Night vision is a registered effect but not a beacon tier effect:
    // `getRequiredLevelsFor` = MAX → `updateEffects` refuses → vanilla
    // disconnects (`handleSetBeaconPacket`).
    c.send(
        SetBeacon::ID,
        &SetBeacon {
            primary: Some(effect_id("minecraft:night_vision")),
            secondary: None,
        },
    );
    c.until(&mut srv, "invalid-effects kick", 3000, |c| c.kicked.is_some());
    assert!(c.kicked.is_some(), "the sender is disconnected");
}

#[test]
fn set_beacon_without_payment_disconnects() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    place_beacon(&mut srv, 0, 0, 1);
    wait_levels(&mut srv, 0, 0, 1);
    open_beacon_menu(&mut srv, &mut c);
    // `updateEffects` also refuses when the payment slot is empty — same kick.
    c.send(
        SetBeacon::ID,
        &SetBeacon {
            primary: Some(effect_id("minecraft:speed")),
            secondary: None,
        },
    );
    c.until(&mut srv, "no-payment kick", 3000, |c| c.kicked.is_some());
    assert!(c.kicked.is_some(), "the sender is disconnected");
}
