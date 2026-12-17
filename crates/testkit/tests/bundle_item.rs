//! `BundleItem` + `BundleContents` (`BundleItem`, `BundleContents`):
//!
//! - insert (`overrideOtherStackedOnMe` PRIMARY with a filled cursor over a
//!   bundle slot): the weight budget caps the insert at `floor(1 /
//!   itemWeight)`, `bundle_contents` on the slot reflects it, and the cursor
//!   keeps the remainder (`BundleItem`);
//! - a full bundle refuses the insert (weight already 1);
//! - extract (`overrideOtherStackedOnMe` SECONDARY with an empty cursor) is
//!   covered at the click-engine level (`click::bundle_click_tests`): the
//!   wire path re-syncs the slot from the client's changed-slot claim, which
//!   the harness predicts as the pre-click stack, so the mirror hides it;
//! - use: the 200-tick `onUseTick` drop spree throws items out of the hand
//!   bundle (`BundleItem`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::packets::play_serverbound::BundleItemSelected;
use mc_protocol::{Encode, VarInt};

const N: &str = "BundleBot";

struct SelectBundleWire(i32, i32);
impl Encode for SelectBundleWire {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.0).encode(out);
        VarInt(self.1).encode(out);
    }
}

fn select_bundle(c: &FakeClient, slot_id: i32, selected_item_index: i32) {
    c.send(BundleItemSelected::ID, &SelectBundleWire(slot_id, selected_item_index));
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// `(item, count)` pairs of a stack's `bundle_contents`.
fn contents_of(stack: &Option<ItemStack>) -> Vec<(String, i32)> {
    let Some(stack) = stack else { return Vec::new() };
    match stack.patch.get_named("bundle_contents") {
        Some(DataComponent::ItemStackTemplates(items)) => items
            .iter()
            .map(|t| (mc_data::item::Item(t.item as u16).name().to_string(), t.count))
            .collect(),
        _ => Vec::new(),
    }
}

fn cursor(srv: &TestServer) -> Option<ItemStack> {
    srv.player(N).inventory.carried.0.clone()
}

fn slot(srv: &TestServer, flat: i16) -> Option<ItemStack> {
    srv.player(N).inventory.slots[flat as usize].0.clone()
}

fn give(srv: &mut TestServer, c: &mut FakeClient, item: &str, count: i32) -> i16 {
    srv.give(N, item, count);
    c.wait_inv_slot(srv, item)
}

/// PRIMARY with 64 stone on the cursor over a bundle slot: all 64 fit
/// (`64 * 1/64 == 1`), the cursor empties.
#[test]
fn primary_insert_caps_at_the_weight_budget() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let stone = give(&mut srv, &mut c, "stone", 64);
    let bundle = give(&mut srv, &mut c, "bundle", 1);

    c.click(&mut srv, stone); // pick the stone up
    assert_eq!(c.carried_name(), Some("minecraft:stone"));
    c.click(&mut srv, bundle); // insert into the bundle slot
    assert!(cursor(&srv).is_none(), "cursor drained, got {:?}", cursor(&srv));
    assert!(
        slot(&srv, stone).is_none(),
        "the stone left its slot, got {:?}",
        slot(&srv, stone)
    );
    assert_eq!(
        contents_of(&slot(&srv, bundle)),
        vec![("minecraft:stone".to_string(), 64)]
    );

    // A full bundle refuses more: 10 dirt weigh 10/64, no room left.
    let dirt = give(&mut srv, &mut c, "dirt", 10);
    c.click(&mut srv, dirt);
    assert_eq!(c.carried_name(), Some("minecraft:dirt"));
    c.click(&mut srv, bundle);
    assert_eq!(
        cursor(&srv).and_then(|s| s.patch.get_named("bundle_contents").cloned()),
        None,
        "the dirt stays on the cursor"
    );
    assert_eq!(contents_of(&slot(&srv, bundle)), vec![("minecraft:stone".to_string(), 64)]);
    assert_eq!(
        slot(&srv, dirt).map(|s| s.count),
        None,
        "dirt is on the cursor, not the slot"
    );
}

/// `BundleItem.use` starts a 200-tick use; `onUseTick` drops the contents one
/// item at a time (`TICKS_AFTER_FIRST_THROW = 10`,
/// `TICKS_BETWEEN_THROWS = 2`, `BundleItem`).
#[test]
fn use_drops_the_contents_over_the_use() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "bundle", 1);
    let bundle = c.wait_inv_slot(&mut srv, "bundle");
    srv.set_bundle_contents(N, bundle as usize, &[("minecraft:stone", 5)]);
    c.barrier(&mut srv);
    assert_eq!(c.hold(&mut srv, "bundle"), 36);

    let before = srv.item_entities().len();
    c.use_item(&mut srv, 0);
    // The first drop lands on the first use tick, the rest every other tick
    // after the first 10 — 30 ticks covers the whole 5-item spree.
    c.sync(&mut srv, 30);
    let after = srv.item_entities().len();
    c.release_use(&mut srv);
    assert!(
        after > before,
        "dropped item entities appear during the use ({before} -> {after})"
    );
    let left = contents_of(&slot(&srv, 36));
    assert!(left.len() < 5, "the use emptied bundle entries, got {left:?}");
    // The drops are the bundle's stone, not a spilled bundle: the bundle is
    // still in the hand slot.
    let names: Vec<String> = srv
        .item_entities()
        .iter()
        .filter(|(_, p)| {
            let d = Vec3::new(p.x - 0.5, p.y - 201.0, p.z - 0.5);
            d.x * d.x + d.y * d.y + d.z * d.z < 64.0
        })
        .flat_map(|(eid, _)| srv.item_entity_name(*eid))
        .collect();
    assert!(
        names.iter().any(|n| n == "minecraft:stone"),
        "the dropped entities are stone, got {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "minecraft:bundle"),
        "no bundle is spilled, got {names:?}"
    );
}

/// Give a bundle carrying `[stone×5, dirt×5, sand×5]` (extraction index 1 is
/// the dirt, index 0 the stone) and return its flat inventory slot.
fn give_three_entry_bundle(srv: &mut TestServer, c: &mut FakeClient) -> i16 {
    srv.give(N, "bundle", 1);
    let bundle = c.wait_inv_slot(srv, "bundle");
    srv.set_bundle_contents(
        N,
        bundle as usize,
        &[("minecraft:stone", 5), ("minecraft:dirt", 5), ("minecraft:sand", 5)],
    );
    c.barrier(srv);
    bundle
}

/// A bundle held in the hand ejects the scrolled-to entry first, not the
/// topmost one: select index 1 (dirt) through the wire packet, start the use,
/// and the first thrown item entity is the dirt.
#[test]
fn hand_use_ejects_the_scrolled_entry_first() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    give_three_entry_bundle(&mut srv, &mut c);
    let flat = c.hold(&mut srv, "bundle");
    select_bundle(&c, flat as i32, 1);
    c.barrier(&mut srv);
    assert_eq!(
        srv.player(N).inventory.bundle_selected.get(&(flat as usize)).copied(),
        Some(1),
        "the selection packet keyed the hotbar slot"
    );

    // Snapshot existing item entities BEFORE `use_item`, because `use_item`
    // ticks through the first use tick where the selected entry already drops.
    let mut known: std::collections::HashSet<i32> = srv.item_entities().iter().map(|&(eid, _)| eid).collect();
    c.use_item(&mut srv, 0);
    let mut first: Option<String> = None;
    for _ in 0..12 {
        for (eid, _) in srv.item_entities() {
            if known.insert(eid) {
                first = srv.item_entity_name(eid);
                break;
            }
        }
        if first.is_some() {
            break;
        }
        c.sync(&mut srv, 1);
    }
    c.release_use(&mut srv);
    assert_eq!(first.as_deref(), Some("minecraft:dirt"), "index 1 (dirt) drops first, not the stone");
    // The extraction consumed the selection: the remaining drops start again
    // at the first entry.
    assert!(
        srv.player(N).inventory.bundle_selected.get(&(flat as usize)).is_none(),
        "removeOne cleared the selection"
    );
}

/// The inventory extraction gesture end to end: scroll to index 1, then the
/// deselect (`-1`) the client emits ahead of the right-click must not lose
/// it — the click ejects the dirt (index 1), never the stone (index 0).
#[test]
fn inventory_extraction_after_the_deselect_takes_the_scrolled_entry() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let bundle = give_three_entry_bundle(&mut srv, &mut c);
    select_bundle(&c, bundle as i32, 1);
    c.barrier(&mut srv);
    select_bundle(&c, bundle as i32, -1);
    // The extraction click follows the deselect immediately, as the client
    // sends it — no barrier in between would change the ordering either way.
    c.click_raw_right(&mut srv, bundle);
    let carried = cursor(&srv).expect("the extracted entry rides the cursor");
    assert_eq!(carried.item.name(), "minecraft:dirt", "the scrolled-to entry is extracted, not the first");
    assert_eq!(carried.count, 5);
    let left = contents_of(&slot(&srv, bundle));
    assert_eq!(
        left,
        vec![("minecraft:stone".to_string(), 5), ("minecraft:sand".to_string(), 5)],
        "the dirt entry left the bundle"
    );
    assert!(
        srv.player(N).inventory.bundle_pending.is_empty(),
        "the deselect bridge was spent by the extraction"
    );
}

/// Moving a bundle between inventory slots carries its scrolled selection
/// along: select index 2, hotbar-swap the bundle into the hotbar, and the
/// server-side selection key follows it to the destination slot.
#[test]
fn moving_a_bundle_between_slots_preserves_its_selection() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let bundle = give_three_entry_bundle(&mut srv, &mut c);
    assert!(bundle != 44, "the bundle starts outside hotbar slot 8");
    select_bundle(&c, bundle as i32, 2);
    c.barrier(&mut srv);
    assert_eq!(
        srv.player(N).inventory.bundle_selected.get(&(bundle as usize)).copied(),
        Some(2)
    );
    // SWAP input with hotbar button 8 (flat 44, empty): the bundle moves there.
    c.swap_click(&mut srv, bundle, 8);
    assert!(slot(&srv, bundle).is_none(), "the source slot emptied");
    assert!(slot(&srv, 44).is_some(), "the bundle landed in the hotbar slot");
    let selected = &srv.player(N).inventory.bundle_selected;
    assert_eq!(selected.get(&(bundle as usize)), None, "no stale key at the source slot");
    assert_eq!(selected.get(&44).copied(), Some(2), "the selection migrated with the bundle");
    // And it still drives extraction: scrolling is not needed again.
    c.click_raw_right(&mut srv, 44);
    let carried = cursor(&srv).expect("the extracted entry rides the cursor");
    assert_eq!(carried.item.name(), "minecraft:sand", "index 2 survived the move");
}

/// `BundleItem.dropContent` throws each item with `player.drop(removed, true,
/// PREDICTED)` (`BundleItem`): `thrownFromHand` keeps the aimed
/// velocity (`createItemStackToDrop(stack, false, true)`), so the stone flies
/// along the look direction and is not thrown at random.
#[test]
fn dropped_contents_are_thrown_along_the_look_direction() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "bundle", 1);
    let bundle = c.wait_inv_slot(&mut srv, "bundle");
    srv.set_bundle_contents(N, bundle as usize, &[("minecraft:stone", 5)]);
    c.barrier(&mut srv);
    assert_eq!(c.hold(&mut srv, "bundle"), 36);

    let yaw = f64::from(srv.player(N).y_rot).to_radians();
    let (look_x, look_z) = (-yaw.sin(), yaw.cos());
    c.use_item(&mut srv, 0);
    let mut seen = std::collections::HashSet::new();
    let mut checked = 0;
    for _ in 0..30 {
        c.sync(&mut srv, 1);
        for (eid, v) in srv.item_entity_velocities() {
            if seen.contains(&eid) || srv.item_entity_name(eid).as_deref() != Some("minecraft:stone") {
                continue;
            }
            let horizontal = (v.x * v.x + v.z * v.z).sqrt();
            if horizontal < 1e-3 {
                continue;
            }
            seen.insert(eid);
            checked += 1;
            let along = (v.x * look_x + v.z * look_z) / horizontal;
            assert!(
                along > 0.99,
                "stone {eid} flies along the look direction, got {v:?} (look {look_x:.3},{look_z:.3})"
            );
        }
    }
    c.release_use(&mut srv);
    assert!(checked > 0, "some dropped stone was thrown with horizontal velocity");
}

// ---------------------------------------------------------------------------
// Potion slot swaps (`hash_component(POTION_CONTENTS)` + remote claims)
// ---------------------------------------------------------------------------

use mc_protocol::item::{ActualHashedStack, HashedPatchMap, HashedStack, Slot};
use mc_protocol::packets::play_serverbound as sb;

/// The `HashedStack` a real client computes for `stack` (`HashedStack.create`):
/// the item, count, and every network-synced added component's HashOps CRC-32C.
fn hashed_stack(stack: &ItemStack) -> HashedStack {
    if stack.is_empty() {
        return HashedStack::Empty;
    }
    HashedStack::Item(ActualHashedStack {
        item: stack.item.0 as i32,
        count: stack.count,
        patch: HashedPatchMap {
            added: stack
                .patch
                .added()
                .iter()
                .filter(|(_, v)| v.is_network_synced())
                .map(|(id, v)| (*id, beichen_menu::hashops::hash_component(*id, v).expect("hashable component")))
                .collect(),
            removed: stack.patch.removed().to_vec(),
        },
    })
}

fn potion_of(stack: &Option<ItemStack>) -> Option<String> {
    let stack = stack.as_ref()?;
    let DataComponent::PotionContents(pc) = stack.patch.get_named("potion_contents")? else { return None };
    pc.potion.and_then(|id| mc_data::registry::entry_name("minecraft:potion", id)).map(str::to_string)
}

fn find_potion_flat(srv: &TestServer, potion: &str) -> usize {
    let want = format!("minecraft:{potion}");
    let p = srv.player(N);
    (5..46)
        .find(|&flat| potion_of(&p.inventory.slots[flat].0).as_deref() == Some(want.as_str()))
        .unwrap_or_else(|| panic!("no {want} in inventory"))
}

fn send_predicted_click(
    c: &mut FakeClient,
    srv: &mut TestServer,
    slot: i16,
    button: i8,
    input: i32,
    changed: &[(i32, Slot)],
    carried: Slot,
) {
    let pkt = sb::ContainerClick {
        container_id: 0,
        state_id: c.inv_state_id,
        slot_num: slot,
        button_num: button,
        container_input: input,
        changed_slots: changed
            .iter()
            .map(|(i, s)| (*i, s.0.as_ref().map(hashed_stack).unwrap_or(HashedStack::Empty)))
            .collect(),
        carried_item: carried.0.as_ref().map(hashed_stack).unwrap_or(HashedStack::Empty),
    };
    c.send(sb::ContainerClick::ID, &pkt);
    for (i, s) in changed {
        c.inv[*i as usize] = s.clone();
    }
    c.carried = carried;
    c.barrier(srv);
    c.assert_inventory_synced(srv);
}

fn give_two_potions(srv: &mut TestServer, c: &mut FakeClient) {
    srv.cmd(&format!("give {N} minecraft:potion[potion_contents={{potion:\"minecraft:swiftness\"}}] 1"));
    srv.cmd(&format!("give {N} minecraft:potion[potion_contents={{potion:\"minecraft:strength\"}}] 1"));
    srv.cmd(&format!("give {N} minecraft:potion[potion_contents={{potion:\"minecraft:healing\"}}] 1"));
    srv.cmd(&format!("give {N} minecraft:potion[potion_contents={{potion:\"minecraft:harming\"}}] 1"));
    srv.cmd(&format!("give {N} minecraft:splash_potion[potion_contents={{potion:\"minecraft:swiftness\"}}] 1"));
    srv.cmd(&format!("give {N} minecraft:lingering_potion[potion_contents={{potion:\"minecraft:strength\"}}] 1"));
    c.sync(srv, 4);
}

/// Pick up and place distinct potions over each other with the real client's
/// hashed claims: the server must accept the swap (not merge, not revert)
/// and the client's predicted slot/cursor must equal the server's state.
#[test]
fn potion_pickup_swaps_are_not_reverted() {
    let (mut srv, mut c) = boot();
    give_two_potions(&mut srv, &mut c);
    let swift = find_potion_flat(&srv, "swiftness") as i16;
    let strength = find_potion_flat(&srv, "strength") as i16;
    let swift_stack = srv.player(N).inventory.slots[swift as usize].clone();
    let strength_stack = srv.player(N).inventory.slots[strength as usize].clone();

    // Pick swiftness up.
    send_predicted_click(
        &mut c,
        &mut srv,
        swift,
        0,
        0,
        &[(swift as i32, Slot(None))],
        swift_stack.clone(),
    );
    assert_eq!(potion_of(&c.carried.0).as_deref(), Some("minecraft:swiftness"));
    assert!(srv.player(N).inventory.slots[swift as usize].0.is_none());

    // Place swiftness onto strength: swap.
    send_predicted_click(
        &mut c,
        &mut srv,
        strength,
        0,
        0,
        &[(strength as i32, swift_stack.clone())],
        strength_stack.clone(),
    );
    assert_eq!(potion_of(&srv.player(N).inventory.slots[strength as usize].0).as_deref(), Some("minecraft:swiftness"));
    assert_eq!(potion_of(&srv.player(N).inventory.carried.0).as_deref(), Some("minecraft:strength"));

    // Put strength into swiftness's old slot.
    send_predicted_click(
        &mut c,
        &mut srv,
        swift,
        0,
        0,
        &[(swift as i32, strength_stack.clone())],
        Slot(None),
    );
    assert_eq!(potion_of(&srv.player(N).inventory.slots[swift as usize].0).as_deref(), Some("minecraft:strength"));
    assert_eq!(potion_of(&srv.player(N).inventory.slots[strength as usize].0).as_deref(), Some("minecraft:swiftness"));
}

/// Hotbar swap key (SWAP input) between two distinct potions: the clicked
/// main-inventory slot and the hotbar slot exchange their potion stacks.
#[test]
fn potion_hotbar_swap_key_exchanges_distinct_potions() {
    let (mut srv, mut c) = boot();
    give_two_potions(&mut srv, &mut c);
    // Move the healing potion from the hotbar into main-inventory flat 9
    // with a predicted pickup/place so the two slots are in different rows.
    let healing = find_potion_flat(&srv, "healing") as i16;
    let healing_stack = srv.player(N).inventory.slots[healing as usize].clone();
    send_predicted_click(
        &mut c,
        &mut srv,
        healing,
        0,
        0,
        &[(healing as i32, Slot(None))],
        healing_stack.clone(),
    );
    send_predicted_click(
        &mut c,
        &mut srv,
        9,
        0,
        0,
        &[(9, healing_stack.clone())],
        Slot(None),
    );
    assert_eq!(potion_of(&srv.player(N).inventory.slots[9].0), potion_of(&healing_stack.0));

    // Swap main slot 9 with hotbar slot 0 (flat 36, the first given potion).
    let hot_stack = srv.player(N).inventory.slots[36].clone();
    assert!(hot_stack.0.is_some());
    assert_ne!(
        potion_of(&healing_stack.0),
        potion_of(&hot_stack.0),
        "the hotbar potion must be distinct from the healing potion"
    );
    let carried = c.carried.clone();
    send_predicted_click(
        &mut c,
        &mut srv,
        9,
        0,
        2,
        &[(9, hot_stack.clone()), (36, healing_stack.clone())],
        carried,
    );
    assert_eq!(potion_of(&srv.player(N).inventory.slots[9].0), potion_of(&hot_stack.0));
    assert_eq!(potion_of(&srv.player(N).inventory.slots[36].0), potion_of(&healing_stack.0));
    assert_eq!(c.inv[9], srv.player(N).inventory.slots[9]);
    assert_eq!(c.inv[36], srv.player(N).inventory.slots[36]);
}

/// Shift-click (`QUICK_MOVE`) a potion from the main inventory into an empty
/// hotbar slot with the client's predicted claims: the server moves the whole
/// stack and both slots stay in sync.
#[test]
fn potion_quick_move_moves_the_distinct_potion() {
    let (mut srv, mut c) = boot();
    give_two_potions(&mut srv, &mut c);
    // Free hotbar slot 8 (flat 44) is empty when 6 potions landed in the first
    // hotbar slots; move the healing potion to main slot 9 with pickup/place.
    let healing = find_potion_flat(&srv, "healing") as i16;
    let healing_stack = srv.player(N).inventory.slots[healing as usize].clone();
    send_predicted_click(
        &mut c,
        &mut srv,
        healing,
        0,
        0,
        &[(healing as i32, Slot(None))],
        healing_stack.clone(),
    );
    send_predicted_click(
        &mut c,
        &mut srv,
        9,
        0,
        0,
        &[(9, healing_stack.clone())],
        Slot(None),
    );
    // Find an empty hotbar slot.
    let empty_hot = (36..45).find(|&f| srv.player(N).inventory.slots[f].0.is_none()).expect("empty hotbar slot");
    let carried = c.carried.clone();
    send_predicted_click(
        &mut c,
        &mut srv,
        9,
        0,
        1, // QUICK_MOVE
        &[(9, Slot(None)), (empty_hot as i32, healing_stack.clone())],
        carried,
    );
    assert!(srv.player(N).inventory.slots[9].0.is_none(), "source slot emptied");
    assert_eq!(
        potion_of(&srv.player(N).inventory.slots[empty_hot].0),
        potion_of(&healing_stack.0),
        "healing potion moved to the hotbar slot"
    );
}

/// The same pickup/place swap when the client's changed-slot claims omit the
/// `potion_contents` component (a hash mismatch): the server must resend the
/// true post-click stacks so the client mirror still ends up swapped.
#[test]
fn potion_swap_with_mismatching_claims_is_resynced() {
    let (mut srv, mut c) = boot();
    give_two_potions(&mut srv, &mut c);
    let swift = find_potion_flat(&srv, "swiftness") as i16;
    let strength = find_potion_flat(&srv, "strength") as i16;
    assert_ne!(swift, strength);

    c.click_honest(&mut srv, swift);
    c.assert_inventory_synced(&srv);
    assert_eq!(potion_of(&srv.player(N).inventory.carried.0).as_deref(), Some("minecraft:swiftness"));

    c.click_honest(&mut srv, strength);
    c.assert_inventory_synced(&srv);
    assert_eq!(potion_of(&srv.player(N).inventory.slots[strength as usize].0).as_deref(), Some("minecraft:swiftness"));
    assert_eq!(potion_of(&srv.player(N).inventory.carried.0).as_deref(), Some("minecraft:strength"));

    c.click_honest(&mut srv, swift);
    c.assert_inventory_synced(&srv);
    assert_eq!(potion_of(&srv.player(N).inventory.slots[swift as usize].0).as_deref(), Some("minecraft:strength"));
    assert_eq!(potion_of(&srv.player(N).inventory.slots[strength as usize].0).as_deref(), Some("minecraft:swiftness"));
}

// ---------------------------------------------------------------------------
// Bundle selection inside opened containers (`Backing::Local` slots)
// ---------------------------------------------------------------------------

fn place_chest(srv: &mut TestServer, pos: BlockPos) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:chest[facing=north,type=single,waterlogged=false]",
        pos.x, pos.y, pos.z
    ));
    assert!(!out.contains("rror"), "setblock chest at {pos:?}: {out}");
}

/// Right-click the chest at `pos` with an empty hand, move the bundle at
/// `bundle_flat` into the chest's first local slot, and leave the menu open.
fn open_chest_with_bundle(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos, bundle_flat: i16) {
    place_chest(srv, pos);
    c.sync(srv, 4);
    c.set_held(srv, 8); // empty hotbar slot, so the use opens the chest
    c.sync(srv, 2);
    c.place(srv, pos, 1);
    c.sync(srv, 4);
    assert_ne!(c.open_id, 0, "the chest window opens");
    assert_eq!(c.open_items.len(), 27 + 36, "3x9 chest + 36 player slots");
    // Player inventory wire slot of the bundle (`add_player_slots` starts at 27
    // with flat 9): pick it up and place it into chest slot 0.
    let wire = (27 + (bundle_flat as usize - 9)) as i16;
    c.click_open(srv, wire);
    assert_eq!(c.carried_name(), Some("minecraft:bundle"), "picked the bundle out of the inventory");
    c.click_open(srv, 0);
    assert!(c.carried_name().is_none(), "placed the bundle into the chest");
    assert_eq!(c.open_slot_name(0), Some("minecraft:bundle"), "chest slot 0 holds the bundle");
}

/// The chest-local selection path end to end: scroll index 1 inside the open
/// chest (wire slot 0, `Backing::Local`), then the extraction gesture's
/// deselect (`-1`) plus right-click ejects the dirt (index 1), not the stone.
#[test]
fn chest_bundle_extraction_takes_the_scrolled_entry() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let bundle = give_three_entry_bundle(&mut srv, &mut c);
    open_chest_with_bundle(&mut srv, &mut c, BlockPos::new(2, 201, 0), bundle);

    select_bundle(&c, 0, 1);
    c.barrier(&mut srv);
    let local_key = {
        let p = srv.player(N);
        let menu = p.open_menu.as_ref().expect("chest menu open");
        let key = beichen_menu::click::bundle_key(menu, 0).expect("a local slot has a key");
        assert_eq!(p.inventory.bundle_selected.get(&key).copied(), Some(1), "the selection keyed the chest-local slot");
        key
    };

    // The extraction gesture: the deselect (-1) immediately followed by the
    // right-click that takes the selected entry.
    select_bundle(&c, 0, -1);
    c.click_raw_open_single(&mut srv, 0);
    let carried = cursor(&srv).expect("the extracted entry rides the cursor");
    assert_eq!(carried.item.name(), "minecraft:dirt", "index 1 from the chest bundle, not stone");
    assert_eq!(carried.count, 5);
    let left = {
        let p = srv.player(N);
        let menu = p.open_menu.as_ref().expect("chest menu still open");
        assert!(p.inventory.bundle_selected.get(&local_key).is_none(), "the extraction cleared the local selection");
        contents_of(&menu.locals[0].0)
    };
    assert_eq!(
        left,
        vec![("minecraft:stone".to_string(), 5), ("minecraft:sand".to_string(), 5)],
        "the dirt entry left the chest bundle"
    );
}

/// A selection remembered for one chest's local slot must not leak into a
/// different chest: both chests are stocked first, then chest A selects index
/// 1 and is closed; chest B's immediate extraction (no intervening click)
/// still takes its first entry (stone).
#[test]
fn chest_bundle_selection_does_not_leak_to_another_chest() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Two distinct bundles, each carrying [stone×5, dirt×5, sand×5].
    srv.give(N, "bundle", 1);
    c.sync(&mut srv, 4);
    let a_flat = c.wait_inv_slot(&mut srv, "bundle");
    srv.give(N, "bundle", 1);
    c.sync(&mut srv, 4);
    let b_flat = (5..46)
        .find(|&f| {
            f as i16 != a_flat
                && srv.player(N).inventory.slots[f]
                    .0
                    .as_ref()
                    .is_some_and(|s| s.item.name() == "minecraft:bundle")
        })
        .expect("the second bundle landed in another slot") as i16;
    for flat in [a_flat, b_flat] {
        srv.set_bundle_contents(N, flat as usize, &[("minecraft:stone", 5), ("minecraft:dirt", 5), ("minecraft:sand", 5)]);
    }
    c.sync(&mut srv, 2);
    let pos_a = BlockPos::new(2, 201, 0);
    let pos_b = BlockPos::new(4, 201, 0);

    // Stock chest A.
    open_chest_with_bundle(&mut srv, &mut c, pos_a, a_flat);
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);
    // Stock chest B.
    open_chest_with_bundle(&mut srv, &mut c, pos_b, b_flat);
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);

    // Reopen chest A and scroll to index 1, then close it.
    c.set_held(&mut srv, 8);
    c.place(&mut srv, pos_a, 1);
    c.sync(&mut srv, 4);
    assert_ne!(c.open_id, 0, "chest A reopens");
    select_bundle(&c, 0, 1);
    c.barrier(&mut srv);
    let key_a = {
        let p = srv.player(N);
        let menu = p.open_menu.as_ref().expect("chest A open");
        let key = beichen_menu::click::bundle_key(menu, 0).expect("local key");
        assert_eq!(p.inventory.bundle_selected.get(&key).copied(), Some(1));
        key
    };
    c.close_menu(&mut srv);
    c.sync(&mut srv, 2);

    // Open chest B and extract immediately: B's bundle still starts at index 0.
    c.set_held(&mut srv, 8);
    c.place(&mut srv, pos_b, 1);
    c.sync(&mut srv, 4);
    assert_ne!(c.open_id, 0, "chest B reopens");
    c.click_raw_open_single(&mut srv, 0);
    let carried = cursor(&srv).expect("the extracted entry rides the cursor");
    assert_eq!(
        carried.item.name(),
        "minecraft:stone",
        "chest B takes its first entry (index 0), not chest A's selection"
    );
    assert!(
        srv.player(N).inventory.bundle_selected.get(&key_a).is_none(),
        "chest A's stale local key is pruned"
    );
}
