//! AnvilMenu over the wire: open via `use_item_on`, repair, enchant book,
//! rename, level gate, sneak suppression, and the anvil-break close path.
//! Vanilla refs: `AnvilBlock.useWithoutItem` (AnvilBlock),
//! `AnvilMenu.createResult` (AnvilMenu),
//! `ItemCombinerMenu.stillValid` (ItemCombinerMenu),
//! `AnvilMenu.onTake` damage roll (AnvilMenu).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::DataComponent;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::TextContent;

const N: &str = "AnvA";
/// Anvil at (1, 201, 0); the player stands next to it on the stone floor.
const ANVIL: BlockPos = BlockPos::new(1, 201, 0);

/// Menu wire index of a flat inventory slot (anvil locals 0..2, then
/// `add_player_slots` maps flat 9..44 → menu 3..38 → flat − 6).
fn menu_idx(flat: i16) -> i16 {
    flat - 6
}

/// Literal text of a `Component` data component (custom_name is written as
/// `Text::literal` by `AnvilMenu.createResult`).
fn literal_text(d: &DataComponent) -> Option<String> {
    match d {
        DataComponent::Component(t) => match &t.content {
            TextContent::Text(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Boot + platform + anvil, player beside it, right-click to open.
fn open_anvil(srv: &mut TestServer, c: &mut FakeClient) {
    srv.setup_platform();
    srv.cmd("setblock 1 201 0 minecraft:anvil");
    c.sync(srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut *srv, 3);
    c.place(&mut *srv, ANVIL, 1);
    c.until(&mut *srv, "anvil menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:anvil");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
}

/// Place `item` (currently in the flat inventory) into anvil input `slot`.
fn place_input(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(&mut *srv, menu_idx(flat));
    c.click_open(&mut *srv, slot);
    // Wait for the mirror (the server's slot echo), tick-bounded — a fixed
    // tick count races the socket ferry under load.
    let want = format!("minecraft:{item}");
    c.until(&mut *srv, "anvil placement", 3000, |c| {
        c.open_slot_name(slot as usize) == Some(want.as_str())
    });
}

/// Wait until the client has applied every container-0 update the server has
/// produced: the server's inventory dirty set is empty (each send bumped the
/// state id), then the mirror's state id has caught up with the server's.
/// Replaces fixed tick counts after `give`/`clear`, whose packets race the
/// socket ferry under load.
fn settle_inventory(srv: &mut TestServer, c: &mut FakeClient) {
    c.until_server(srv, "inventory flushed", 3000, |s| {
        s.players.players.values().any(|p| p.identity.name == N && p.inventory.dirty.is_empty())
    });
    let want = srv.player(N).inventory.state_id;
    c.until(srv, "inventory mirror caught up", 3000, move |c| c.inv_state_id == want);
}

#[test]
fn use_on_opens_anvil_menu() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);
    assert_eq!(c.open_items.len(), 39, "3 combiner + 36 player slots");
    // The cost data slot must arrive with the full resync
    // (`sendAllDataToRemote`), not the next diff broadcast.
    assert!(!c.open_data.is_empty(), "ContainerSetData for cost slot");
    assert_eq!(c.open_cost(), 0, "empty inputs → cost 0");
}

#[test]
fn sneak_with_filled_hand_suppresses_menu() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 1 201 0 minecraft:anvil");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "cobblestone", 2);
    c.sync(&mut srv, 6);
    c.hold(&mut srv, "cobblestone");
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 2);
    // Sneak + filled hand → the menu never opens and the held block places
    // on top (`ServerPlayerGameMode.useItemOn`).
    c.place(&mut srv, ANVIL, 1);
    c.barrier(&mut srv);
    assert_eq!(c.open_id, 0, "sneak-use must not open the menu");
    assert_eq!(
        srv.block_name(BlockPos::new(1, 202, 0)),
        "minecraft:cobblestone",
        "held block should place on top of the anvil"
    );
}

#[test]
fn repair_two_damaged_swords() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    // /give with a `damage` component — max_damage of diamond_sword is 1561.
    srv.cmd("give AnvA diamond_sword[damage=800] 1");
    srv.cmd("give AnvA diamond_sword[damage=800] 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);
    // The second sword is the same item: settle first, or `place_input` can pick
    // the first sword's stale mirror flat (container 0 refreshes on the next tick).
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 1);
    c.until(&mut srv, "merge result and cost", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 2
    });

    // Durability merge: 800+800 → 761+761+187=1709 remaining > 1561 → fresh
    // sword, cost 2 (AnvilMenu).
    assert_eq!(c.open_slot_name(2), Some("minecraft:diamond_sword"), "result");
    assert_eq!(c.open_cost(), 2, "merge cost");

    // Pay the levels: take the result — XP drains, both inputs consumed.
    srv.cmd("xp add AnvA 10 levels");
    c.click_open(&mut srv, 2);
    c.until(&mut srv, "repair taken", 3000, |c| {
        c.carried_name() == Some("minecraft:diamond_sword")
            && c.open_slot_name(0).is_none()
            && c.open_slot_name(1).is_none()
    });
    assert_eq!(c.carried_name(), Some("minecraft:diamond_sword"), "repaired sword on cursor");
    assert_eq!(c.open_slot_name(0), None, "left input consumed");
    assert_eq!(c.open_slot_name(1), None, "right input consumed");
    assert_eq!(srv.player(N).xp_level, 8, "10 − 2 levels paid");
    let sword = c.carried.0.clone().expect("sword on cursor");
    assert_eq!(beichen_menu::damage(&sword), 0, "merged sword fully repaired");
}

#[test]
fn sword_plus_sharpness_book() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    srv.cmd("give AnvA diamond_sword 1");
    srv.cmd("give AnvA enchanted_book[stored_enchantments={sharpness:5}] 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);
    place_input(&mut srv, &mut c, "enchanted_book", 1);

    // Sharpness V from a book: anvilCost 2 → /2 for books = 1, ×level 5 → 5
    // (AnvilMenu). The result slot and the cost data slot arrive
    // as separate packets: wait for both, not for a fixed tick count.
    c.until(&mut srv, "enchanted result and cost", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 5
    });
    assert_eq!(c.open_slot_name(2), Some("minecraft:diamond_sword"), "enchanted result");
    assert_eq!(c.open_cost(), 5, "book merge cost");

    srv.cmd("xp add AnvA 10 levels");
    c.click_open(&mut srv, 2);
    // Taken: the left input empties and the sword lands on the cursor. The XP
    // drain runs in the same click handler, before the cursor update is sent,
    // so the level check below is exact once this wait returns.
    c.until(&mut srv, "book merge taken", 3000, |c| {
        c.open_slot_name(0).is_none() && c.carried_name() == Some("minecraft:diamond_sword")
    });
    let sword = c.carried.0.clone().expect("sword on cursor");
    let ench = beichen_menu::enchantments_for_crafting(&sword);
    let sharp = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness");
    assert!(
        ench.iter().any(|(id, lvl)| Some(*id as u16) == sharp && *lvl == 5),
        "sharpness:5 expected on result, got {ench:?}"
    );
    assert_eq!(srv.player(N).xp_level, 5, "10 − 5 levels paid");
}

#[test]
fn rename_costs_one_level() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);

    c.rename(&mut srv, "Muramasa");
    c.until(&mut srv, "renamed result and cost", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 1
    });
    assert_eq!(c.open_slot_name(2), Some("minecraft:diamond_sword"), "renamed result");
    assert_eq!(c.open_cost(), 1, "rename-only cost (onlyRenaming)");

    srv.cmd("xp add AnvA 5 levels");
    c.click_open(&mut srv, 2);
    // The take: input emptied, renamed sword on the cursor. The XP drain runs in
    // the same click handler as the cursor update, so the level check is exact
    // once this wait returns.
    c.until(&mut srv, "rename taken", 3000, |c| {
        c.carried_name() == Some("minecraft:diamond_sword") && c.open_slot_name(0).is_none()
    });
    assert_eq!(srv.player(N).xp_level, 4, "5 − 1 level paid");
    let sword = c.carried.0.clone().expect("sword on cursor");
    let name = sword.patch.get_named("minecraft:custom_name").and_then(literal_text);
    assert_eq!(name.as_deref(), Some("Muramasa"), "custom_name on result");
}

/// `AnvilMenu.createResult` (AnvilMenu): an unnamed sword's hover name is its translated name
/// ("Diamond Sword"), so naming it that is no rename. After a real rename (result and cost 1), renaming back to
/// the translated name removes the result: no naming cost, nothing to take.
#[test]
fn renaming_to_the_translated_name_is_no_rename() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);

    c.rename(&mut srv, "Muramasa");
    c.until(&mut srv, "renamed result and cost", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 1
    });

    c.rename(&mut srv, "Diamond Sword");
    c.until(&mut srv, "translated name is no rename", 3000, |c| {
        c.open_slot_name(2).is_none() && c.open_cost() == 0
    });
    assert_eq!(c.open_cost(), 0, "the hover name is not a rename");
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond_sword"), "input stays in place");
}

#[test]
fn insufficient_level_blocks_take() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);
    c.rename(&mut srv, "x");
    c.until(&mut srv, "renamed result and cost", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 1
    });
    assert_eq!(c.open_cost(), 1);

    // No XP: `AnvilMenu.result.mayPickup` requires `experienceLevel >= cost`
    // (AnvilMenu) — the click is a no-op and the result stays put. With
    // no XP no take is possible, so these negative checks hold at any timing.
    c.click_open(&mut srv, 2);
    assert_eq!(c.carried_name(), None, "take must not happen without levels");
    assert_eq!(
        c.open_slot_name(2),
        Some("minecraft:diamond_sword"),
        "result must stay in slot"
    );
    assert_eq!(srv.player(N).xp_level, 0, "no drain happened");
}

#[test]
fn anvil_destroyed_by_takes_closes_menu() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Damaged anvil: one roll destroys it outright (~12% per take).
    srv.cmd("setblock 1 201 0 minecraft:damaged_anvil");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.cmd("xp add AnvA 300 levels");
    c.place(&mut srv, ANVIL, 1);
    c.until(&mut srv, "anvil menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());

    // Rename-take loop: each take rolls 12% to destroy (`AnvilMenu.onTake`
    // AnvilMenu). On destruction `stillValid` fails and the
    // server closes the menu with `ContainerClose`. The taken sword is
    // cleared before the next give so `place_input` never re-uses the
    // already-renamed stack.
    //
    // Every step waits for its packets instead of counting ticks. The destroy
    // roll runs inside the take's click handler, before the take's packets are
    // sent, so once the client observes the take the block state is final.
    //
    // The roll draws from the game RNG stream, indexed by how many draws ran
    // before it (so by how many ticks ran): the takes-to-destruction count is
    // not fixed by the seed alone. P(no destruction in N takes) = 0.88^N;
    // N = 200 makes that ~1e-11.
    const MAX_TAKES: usize = 200;
    let mut destroyed = false;
    for _ in 0..MAX_TAKES {
        srv.cmd("clear AnvA");
        srv.cmd("give AnvA diamond_sword 1");
        settle_inventory(&mut srv, &mut c);
        place_input(&mut srv, &mut c, "diamond_sword", 0);
        c.rename(&mut srv, "x");
        c.until(&mut srv, "rename result", 3000, |c| {
            c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 1
        });
        assert_eq!(c.open_cost(), 1, "rename result expected");
        c.click_open(&mut srv, 2);
        // Taken: the input slot empties and the result slot clears; a
        // destroyed anvil closes the menu instead (ContainerClose).
        c.until(&mut srv, "take processed", 3000, |c| {
            c.open_id == 0 || (c.open_slot_name(0).is_none() && c.open_slot_name(2).is_none())
        });
        if srv.block_name(ANVIL) == "minecraft:air" {
            destroyed = true;
            break;
        }
    }
    assert!(destroyed, "damaged anvil survived {MAX_TAKES} takes (p≈1e-11)");
    c.until(&mut srv, "ContainerClose after destroy", 3000, |c| c.open_id == 0);
    assert!(
        srv.player(N).open_menu.is_none(),
        "server must drop the open menu on destroy"
    );
}

// --- AnvilColors (W3.7) -----------------------------------------------------

/// The snapshot the permission guest would publish for these nodes (`default` group).
fn resolved(nodes: &[(&str, bool)]) -> beichen_player::PermSnapshot {
    beichen_player::PermSnapshot::from_nodes(nodes.iter().copied())
}

/// AnvilColors (W3.7): a player holding `anvilcolors.color.*` gets the `&c`
/// translated into a red `custom_name` run — italic again because the
/// snapshot is `italics: force` (`AnvilColors/config.yml`).
#[test]
fn anvil_colors_colorizes_for_permitted_player() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    // LuckPerms snapshot (the `anvilcolors.color.*` grant resolves through
    // the `WildcardProcessor` walk to `anvilcolors.color.c`).
    let perms = resolved(&[("anvilcolors.color.*", true)]);
    srv.server.set_player_perms(beichen_net::offline_uuid(N), Some(perms));
    srv.tick();

    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);

    c.rename(&mut srv, "&cMuramasa");
    c.until(&mut srv, "renamed result", 3000, |c| {
        c.open_stack(2).0.is_some_and(|s| s.patch.get_named("minecraft:custom_name").is_some())
    });
    let sword = c.open_items[2].0.clone().expect("renamed result");
    let Some(DataComponent::Component(comp)) = sword.patch.get_named("minecraft:custom_name")
    else {
        panic!("custom_name must be a component");
    };
    assert_eq!(
        comp.content,
        TextContent::Text("Muramasa".to_string()),
        "the &c prefix is consumed by the color run"
    );
    assert_eq!(
        comp.style.color,
        Some(mc_protocol::text::TextColor::named("red").unwrap()),
        "&c becomes a red run"
    );
    assert_eq!(comp.style.italic, Some(true), "italics: force re-adds the italics");
}

/// AnvilColors (W3.7): without the permission (and not op) nothing is
/// interpreted — the name stays the literal text with `&c` in it.
#[test]
fn anvil_colors_keeps_literal_codes_without_permission() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);

    c.rename(&mut srv, "&cMuramasa");
    c.until(&mut srv, "renamed result", 3000, |c| {
        c.open_stack(2).0.is_some_and(|s| s.patch.get_named("minecraft:custom_name").is_some())
    });
    let sword = c.open_items[2].0.clone().expect("renamed result");
    let name = sword.patch.get_named("minecraft:custom_name").and_then(literal_text);
    assert_eq!(
        name.as_deref(),
        Some("&cMuramasa"),
        "literal &c for an unpermitted player"
    );
}

/// Disconnecting with an anvil open: `PlayerList.remove` saves first, then
/// `Player.remove` closes the menu (`Player`) and
/// `dropOrPlaceInInventory` (`AbstractContainerMenu`) drops the
/// input because the player has disconnected. The sword ends up on the ground,
/// not in the saved inventory and not lost.
#[test]
fn disconnecting_with_an_anvil_input_drops_it() {
    use beichen_player::entity::store::EntData;
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);
    srv.give(N, "iron_sword", 1);
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "iron_sword", 0);
    let swords_on_ground = |srv: &TestServer| {
        srv.item_entities()
            .iter()
            .filter_map(|(eid, _)| srv.server.entity_of(*eid))
            .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:iron_sword"))
            .count()
    };
    assert_eq!(swords_on_ground(&srv), 0);
    drop(c);
    let start = srv.server.core.tick_count;
    while srv.server.players.players.values().any(|p| p.identity.name == N) {
        assert!(srv.server.core.tick_count - start < 400, "the player is removed after the disconnect");
        srv.tick_n(1);
    }
    assert_eq!(swords_on_ground(&srv), 1, "the anvil input drops as an item entity");
    // The saved inventory does not hold it: rejoining gives an empty inventory.
    let c2 = FakeClient::connect(&mut srv, N);
    let _ = c2;
    assert!(
        !srv.player(N).inventory.slots.iter().any(|s| s.0.as_ref().is_some_and(|st| st.item.name() == "minecraft:iron_sword")),
        "the dropped sword is not also in the saved inventory"
    );
}

/// `AnvilMenu.createResult`'s "Too Expensive" wall
/// (`AnvilMenu`): when the computed `cost >= 40` and the player is not
/// in creative, the result becomes `ItemStack.EMPTY`, so the output slot shows
/// nothing and the cost display keeps the (clamped) number. A cost of 39 is
/// still takeable.
///
/// The port's `anvil_result` has the same gate (`enchant.rs`: `if cost >= 40 &&
/// !creative { result = empty_stack() }`); this drives it through the real menu.
#[test]
fn a_cost_of_forty_empties_the_result_slot() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);

    // Stack a sword's `repair_cost` high by repairing it repeatedly, then
    // rename: each prior work adds to the anvil cost (`AnvilMenu` raises both
    // by `cost++` for a prior-work item, so a high `repair_cost` reaches the
    // wall quickly). The prior-work penalty is `2^repair_cost - 1` capped by
    // vanilla's `cost` math, which crosses 40 well before the field saturates.
    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_sword", 0);
    // Set `repair_cost` directly on the input; `AnvilMenu` reads it as the
    // prior-work penalty and adds `cost++` per point.
    {
        let eid = srv.eid(N);
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let stack = p.open_menu.as_mut().unwrap().locals[0].0.as_mut().unwrap();
        stack.patch.set_named(
            "repair_cost",
            mc_protocol::item::DataComponent::Int(40),
        );
    }
    // A rename is NOT enough: the `onlyRenaming` branch CLAMPS the cost to 39
    // (`AnvilMenu`) so a pure rename is never refused. A second
    // input makes it a real combination, which the gate applies to.
    srv.cmd("give AnvA enchanted_book[stored_enchantments={sharpness:5}] 1");
    settle_inventory(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "enchanted_book", 1);
    c.sync(&mut srv, 4);
    c.until(&mut srv, "result settled", 3000, |c| c.open_cost() >= 0);
    assert!(
        c.open_slot_name(2).is_none(),
        "a prior-work penalty at the cap must push the cost past 40 and empty \
         the result (AnvilMenu); the slot holds {:?} at cost {}",
        c.open_slot_name(2),
        c.open_cost()
    );
}

/// The one sync model with a window open: `GiveCommand` and `ServerPlayer.tick`
/// both run `player.containerMenu.broadcastChanges()` (`GiveCommand`,
/// `ServerPlayer`), so with the anvil open a give reaches the client as
/// an ANVIL-window slot diff (`ServerPlayer.sendSlotChange`), never
/// as a container-0 packet; the window's player slots are the client's
/// `Inventory`, so the item still shows in its inventory. The server's
/// container-0 dirty set empties (the window synced those flats), and on close
/// `inventoryMenu.transferState` (`AbstractContainerMenu`) leaves
/// container 0 nothing to resend for the slot the window already synced.
#[test]
fn give_while_the_anvil_is_open_syncs_through_the_window() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let inv_packets = |c: &FakeClient| {
        c.all::<wp::ContainerSetSlot>().iter().filter(|s| s.container_id == 0).count()
            + c.all::<wp::ContainerSetContent>().iter().filter(|s| s.container_id == 0).count()
    };
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_anvil(&mut srv, &mut c);
    let inv_before = inv_packets(&c);

    srv.cmd("give AnvA diamond_sword 1");
    settle_inventory(&mut srv, &mut c);
    let flat = c.wait_inv_slot(&mut srv, "diamond_sword");
    assert_eq!(srv.find_slot(N, "diamond_sword"), Some(flat as usize), "mirror and server agree");
    assert_eq!(inv_packets(&c), inv_before, "a give under an open window sends no container-0 packet");

    // Place, rename, take: the anvil round trip on the synced slot.
    place_input(&mut srv, &mut c, "diamond_sword", 0);
    assert!(c.inv[flat as usize].0.is_none(), "the placed sword left the inventory mirror");
    c.rename(&mut srv, "Muramasa");
    c.until(&mut srv, "renamed result and cost", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword") && c.open_cost() == 1
    });
    srv.cmd("xp add AnvA 5 levels");
    c.click_open(&mut srv, 2);
    c.until(&mut srv, "rename taken", 3000, |c| {
        c.carried_name() == Some("minecraft:diamond_sword") && c.open_slot_name(0).is_none()
    });
    // Put the renamed sword back where the give landed.
    c.click_open(&mut srv, menu_idx(flat));
    c.until(&mut srv, "sword back in the inventory mirror", 3000, |c| {
        c.carried.0.is_none() && c.inv_slot("diamond_sword") == Some(flat as usize)
    });
    settle_inventory(&mut srv, &mut c);

    let slot_sends_before_close = c
        .all::<wp::ContainerSetSlot>()
        .iter()
        .filter(|s| s.container_id == 0 && s.slot == flat)
        .count();
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    let slot_sends_after_close = c
        .all::<wp::ContainerSetSlot>()
        .iter()
        .filter(|s| s.container_id == 0 && s.slot == flat)
        .count();
    assert_eq!(
        slot_sends_after_close, slot_sends_before_close,
        "the close re-sent a slot the window had already synced"
    );
    settle_inventory(&mut srv, &mut c);
    let name = srv.player(N).inventory.slots[flat as usize]
        .0
        .as_ref()
        .and_then(|s| s.patch.get_named("minecraft:custom_name"))
        .and_then(literal_text);
    assert_eq!(name.as_deref(), Some("Muramasa"), "the renamed sword is in the server inventory");
    assert_eq!(c.inv[flat as usize], srv.player(N).inventory.slots[flat as usize], "mirror matches the server");
}

// ---------------------------------------------------------------------------
// Grindstone through the menu: `GrindstoneMenu.computeResult` (GrindstoneMenu).
// ---------------------------------------------------------------------------

/// Grindstone at (1, 201, 0): the player stands beside it on the stone floor.
const GRINDSTONE: BlockPos = BlockPos::new(1, 201, 0);

fn open_grindstone(srv: &mut TestServer, c: &mut FakeClient) {
    srv.setup_platform();
    srv.cmd("setblock 1 201 0 minecraft:grindstone");
    c.sync(srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut *srv, 3);
    c.place(&mut *srv, GRINDSTONE, 1);
    c.until(&mut *srv, "grindstone menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());
    let want_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:grindstone");
    assert_eq!(Some(c.open_type), want_type, "OpenScreen menu type");
}

/// One elytra carrying only a curse, in the top input: `computeResult` takes the single-item path, keeps the
/// curse (`removeNonCursesFrom` keeps `#minecraft:curse` only) and sets the repair cost to
/// `AnvilMenu.calculateIncreasedRepairCost` applied once for that one enchantment (GrindstoneMenu,
/// AnvilMenu), so the result reads `repair_cost=1` with the curse still on it.
#[test]
fn a_lone_cursed_item_keeps_its_curse_and_one_repair_level() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.give(N, "elytra", 1);
    srv.cmd(&format!("enchant {N} minecraft:vanishing_curse 1"));
    srv.tick_n(2);
    open_grindstone(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "elytra", 0);
    c.until(&mut srv, "grindstone result", 3000, |c| c.open_slot_name(2) == Some("minecraft:elytra"));
    let result = c.open_items[2].0.clone().expect("the grindstone result");
    assert_eq!(
        result.patch.get_named("repair_cost"),
        Some(&DataComponent::Int(1)),
        "one kept enchantment: calculateIncreasedRepairCost(0) = 1"
    );
    assert!(
        matches!(result.patch.get_named("enchantments"), Some(DataComponent::Enchantments(l)) if l.len() == 1),
        "the curse stays on the result"
    );
}

/// `GrindstoneMenu` input `mayPlace` (GrindstoneMenu, 56-57): only a damageable or enchanted stack may go
/// into an input, so a plain stone stays on the cursor and the input stays empty.
#[test]
fn a_plain_stack_is_refused_by_a_grindstone_input() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 4);
    open_grindstone(&mut srv, &mut c);
    let flat = c.wait_inv_slot(&mut srv, "stone");
    c.click_open(&mut srv, menu_idx(flat));
    c.click_open(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(c.open_slot_name(0), None, "a plain stone is not accepted by the input");
    assert_eq!(c.carried_name(), Some("minecraft:stone"), "the refused stone stays on the cursor");
}

/// `GrindstoneMenu.quickMoveStack` (GrindstoneMenu): with both inputs filled, a shift-clicked player stack
/// swaps between the main rows and the hotbar and never tries the inputs.
#[test]
fn shift_click_with_both_inputs_full_moves_within_the_player_rows() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.give(N, "elytra", 1);
    srv.give(N, "diamond_sword", 1);
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 4);
    open_grindstone(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "elytra", 0);
    place_input(&mut srv, &mut c, "diamond_sword", 1);
    let before = c.wait_inv_slot(&mut srv, "stone");
    c.shift_click_open(&mut srv, menu_idx(before));
    c.sync(&mut srv, 6);
    let after = c.wait_inv_slot(&mut srv, "stone");
    let main = |f: i16| (9..36).contains(&f);
    let hotbar = |f: i16| (36..45).contains(&f);
    let swapped = if main(before) { hotbar(after) } else { main(after) };
    assert!(swapped, "the stone moves to the other player row, from flat {before} to {after}");
    assert_eq!(c.open_slot_name(0), Some("minecraft:elytra"), "the inputs are untouched");
    assert_eq!(c.open_slot_name(1), Some("minecraft:diamond_sword"), "the inputs are untouched");
}

/// `AbstractContainerMenu.doClick` SWAP (AbstractContainerMenu): hotbar button 1 (flat 37) moves its stack
/// into grindstone slot 37, which is player flat 43. The menu slot number and the hotbar flat index are both 37 here but
/// name different slots, so the swap must not be dropped as a self-swap.
#[test]
fn swap_from_hotbar_into_a_grindstone_slot_with_the_same_number_moves_the_stack() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.give(N, "stone", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "stone");
    c.swap_click(&mut srv, 37, 0);
    c.sync(&mut srv, 2);
    open_grindstone(&mut srv, &mut c);
    c.swap_click_open(&mut srv, 37, 1);
    c.sync(&mut srv, 4);
    let inv = &srv.player(N).inventory.slots;
    assert_eq!(inv[43].0.as_ref().map(|s| s.item.name()), Some("minecraft:stone"), "the stone lands in flat 43");
    assert!(inv[37].0.is_none(), "hotbar 1 is empty after the swap");
}

/// Live XP orbs as `(value, count, centre)`.
fn live_orbs(srv: &TestServer) -> Vec<(i32, i32, mc_data::math::Vec3)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some((*value, *count, e.pos)),
            _ => None,
        })
        .collect()
}

/// Total live orb XP in the overworld.
fn orb_xp(srv: &TestServer) -> i32 {
    live_orbs(srv).iter().map(|(value, count, _)| value * count).sum()
}

/// Level events of one type.
fn level_events(c: &FakeClient, event_type: i32) -> Vec<wp::LevelEvent> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == event_type)
        .collect()
}

/// Open a grindstone with one Efficiency III pickaxe in input 0, wait for the
/// disenchant result, then move the player out of orb pickup range while
/// keeping the menu valid (still inside the 4.5 + 4 block interaction buffer).
fn grindstone_with_efficiency_three() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.give(N, "diamond_pickaxe", 1);
    srv.cmd(&format!("enchant {N} minecraft:efficiency 3"));
    srv.tick_n(2);
    open_grindstone(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "diamond_pickaxe", 0);
    c.until(&mut srv, "grindstone disenchant result", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_pickaxe")
    });
    srv.tp(N, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    assert!(c.open_id != 0, "the grindstone menu stays valid away from orb pickup range");
    (srv, c)
}

/// Efficiency III min cost 21: `ceil(21 / 2)` plus `nextInt(ceil(21 / 2))`
/// from the menu's `top.count * 31 + bottom.count = 31` seed.
fn efficiency_three_award() -> i32 {
    let mut rng = mc_random::LegacyRandomSource::new(31);
    11 + rng.next_int_bound(11)
}

/// `GrindstoneMenu.onTake` on a normal pickup: level event 1042 at the stone
/// and an `ExperienceOrb.award` orb there, never a direct XP grant.
#[test]
fn grindstone_pickup_spawns_the_orb_and_use_effect_at_the_stone() {
    let (mut srv, mut c) = grindstone_with_efficiency_three();
    let xp_before = srv.player(N).xp_total;
    let orbs_before = orb_xp(&srv);
    c.clear_journal();
    c.click_open(&mut srv, 2);

    let events = level_events(&c, 1042);
    assert_eq!(events.len(), 1, "one grindstone use effect for the take");
    assert_eq!(events[0].pos, GRINDSTONE, "the effect sits at the grindstone");
    assert_eq!(events[0].data, 0, "grindstone use data 0");
    assert_eq!(srv.player(N).xp_total, xp_before, "no direct XP grant");
    let expected = efficiency_three_award();
    assert_eq!(orb_xp(&srv) - orbs_before, expected, "the orb carries the award once");
    assert!(
        live_orbs(&srv).iter().any(|(_, _, pos)| {
            (pos.x - 1.5).abs() < 1.5 && (pos.y - 201.5).abs() < 2.0 && (pos.z - 0.5).abs() < 1.5
        }),
        "the orb spawns at the grindstone workstation: {:?}",
        live_orbs(&srv).iter().map(|(_, _, p)| *p).collect::<Vec<_>>()
    );
    assert_eq!(c.carried_name(), Some("minecraft:diamond_pickaxe"), "the result is on the cursor");
    assert_eq!(c.open_slot_name(0), None, "the input is consumed");
}

/// The same workstation orb/effect on a shift-click take, with no double grant.
#[test]
fn grindstone_shift_click_spawns_the_orb_and_use_effect_once() {
    let (mut srv, mut c) = grindstone_with_efficiency_three();
    let xp_before = srv.player(N).xp_total;
    let orbs_before = orb_xp(&srv);
    c.clear_journal();
    c.shift_click_open(&mut srv, 2);

    let events = level_events(&c, 1042);
    assert_eq!(events.len(), 1, "one grindstone use effect for the shift-take");
    assert_eq!(events[0].pos, GRINDSTONE, "the effect sits at the grindstone");
    assert_eq!(srv.player(N).xp_total, xp_before, "no direct XP grant");
    let expected = efficiency_three_award();
    assert_eq!(orb_xp(&srv) - orbs_before, expected, "exactly one orb award");
    assert_eq!(c.open_slot_name(0), None, "the input is consumed");
    assert_eq!(c.open_slot_name(2), None, "the result slot is cleared");
    assert!(c.carried_name().is_none(), "shift-click leaves the cursor empty");
    assert_eq!(srv.count_item(N, "diamond_pickaxe"), 1, "the disenchanted pickaxe moved to the player");
}

/// A curse-only disenchant is a valid take: it plays the use effect once at
/// the stone but pays 0 XP and spawns no orb.
#[test]
fn grindstone_curse_only_take_plays_use_effect_without_orb() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.give(N, "elytra", 1);
    srv.cmd(&format!("enchant {N} minecraft:vanishing_curse 1"));
    srv.tick_n(2);
    open_grindstone(&mut srv, &mut c);
    place_input(&mut srv, &mut c, "elytra", 0);
    c.until(&mut srv, "cursed elytra result", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:elytra")
    });
    srv.tp(N, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let xp_before = srv.player(N).xp_total;
    let orbs_before = orb_xp(&srv);
    c.clear_journal();
    c.click_open(&mut srv, 2);

    assert_eq!(c.carried_name(), Some("minecraft:elytra"), "the curse-only result is taken");
    let events = level_events(&c, 1042);
    assert_eq!(events.len(), 1, "curse-only still plays the use effect once");
    assert_eq!(events[0].pos, GRINDSTONE, "the effect sits at the grindstone");
    assert_eq!(events[0].data, 0, "grindstone use data 0");
    assert_eq!(orb_xp(&srv), orbs_before, "curse-only spawns no orb");
    assert_eq!(srv.player(N).xp_total, xp_before, "curse-only grants no XP");
}

/// Merging two damaged unenchanted items is a valid take: it plays the use
/// effect once at the stone but pays 0 XP and spawns no orb.
#[test]
fn grindstone_unenchanted_merge_plays_use_effect_without_orb() {
    let mut srv = TestServer::new().expect("boot");
    let mut c = FakeClient::connect(&mut srv, N);
    open_grindstone(&mut srv, &mut c);
    srv.cmd(&format!("give {N} minecraft:diamond_sword[damage=100] 1"));
    c.sync(&mut srv, 4);
    place_input(&mut srv, &mut c, "diamond_sword", 0);
    srv.cmd(&format!("give {N} minecraft:diamond_sword[damage=100] 1"));
    c.sync(&mut srv, 4);
    place_input(&mut srv, &mut c, "diamond_sword", 1);
    c.until(&mut srv, "merged sword result", 3000, |c| {
        c.open_slot_name(2) == Some("minecraft:diamond_sword")
    });
    srv.tp(N, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let xp_before = srv.player(N).xp_total;
    let orbs_before = orb_xp(&srv);
    c.clear_journal();
    c.click_open(&mut srv, 2);

    assert_eq!(c.carried_name(), Some("minecraft:diamond_sword"), "the merged sword is taken");
    let events = level_events(&c, 1042);
    assert_eq!(events.len(), 1, "an unenchanted repair still plays the use effect once");
    assert_eq!(events[0].pos, GRINDSTONE, "the effect sits at the grindstone");
    assert_eq!(events[0].data, 0, "grindstone use data 0");
    assert_eq!(orb_xp(&srv), orbs_before, "an unenchanted repair spawns no orb");
    assert_eq!(srv.player(N).xp_total, xp_before, "an unenchanted repair grants no XP");
}

/// A failed shift-click (no inventory room) leaves the result present and
/// leaks no use effect/orb.
#[test]
fn grindstone_failed_quick_move_plays_no_use_effect() {
    let (mut srv, mut c) = grindstone_with_efficiency_three();
    for _ in 0..36 {
        srv.cmd(&format!("give {N} stone 64"));
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "stone"), 36 * 64, "the player inventory is full");
    let xp_before = srv.player(N).xp_total;
    let orbs_before = orb_xp(&srv);
    c.clear_journal();
    c.shift_click_open(&mut srv, 2);

    assert_eq!(c.open_slot_name(2), Some("minecraft:diamond_pickaxe"), "the result stays in the grindstone");
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond_pickaxe"), "the input stays in the grindstone");
    assert!(level_events(&c, 1042).is_empty(), "a failed shift move leaks no use effect");
    assert_eq!(orb_xp(&srv), orbs_before, "a failed shift move spawns no orb");
    assert_eq!(srv.player(N).xp_total, xp_before, "a failed shift move grants no XP");
}

/// A cancelled `InventoryClickEvent` (the Hastey/Fortune guard cancellation
/// shape) takes nothing and spawns no orb/use effect.
#[test]
fn a_cancelled_grindstone_click_takes_nothing_and_spawns_no_orb() {
    use beichen_server::gameplay::{EventKind, EventMask, GameMode};
    use beichen_server::server::Server;
    use mc_protocol::item::ItemStack;

    struct CancelInventoryClick;
    impl GameMode for CancelInventoryClick {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY.with(EventKind::InventoryClick)
        }
        fn on_inventory_click(
            &mut self,
            _server: &mut Server,
            _player: i32,
            _current: Option<&ItemStack>,
            _cursor: Option<&ItemStack>,
        ) -> bool {
            false
        }
    }

    let (mut srv, mut c) = grindstone_with_efficiency_three();
    srv.server.set_game(Box::new(CancelInventoryClick));
    let xp_before = srv.player(N).xp_total;
    let orbs_before = orb_xp(&srv);
    c.clear_journal();
    c.click_open(&mut srv, 2);
    c.sync(&mut srv, 2);

    let menu = srv.player(N).open_menu.as_ref().expect("the grindstone menu is still open");
    assert_eq!(
        menu.locals[0].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_pickaxe"),
        "the cancelled click leaves the input in place"
    );
    assert_eq!(
        menu.locals[2].0.as_ref().map(|s| s.item.name()),
        Some("minecraft:diamond_pickaxe"),
        "the cancelled click leaves the result in place"
    );
    assert!(menu.carried.0.is_none(), "the cancelled click moves nothing to the cursor");
    assert!(level_events(&c, 1042).is_empty(), "a cancelled click plays no use effect");
    assert_eq!(orb_xp(&srv), orbs_before, "a cancelled click spawns no orb");
    assert_eq!(srv.player(N).xp_total, xp_before, "a cancelled click grants no XP");
}

/// P10 regression: putting an enchanted item into a grindstone and taking it
/// back out of the input slot (without taking from result slot 2) must NOT
/// play the grindstone disenchant sound (`LevelEvent(1042)`) or spawn XP orbs.
#[test]
fn grindstone_removing_input_without_disenchanting_plays_no_sound() {
    // 1. Normal click on input slot 0.
    {
        let (mut srv, mut c) = grindstone_with_efficiency_three();
        let orbs_before = orb_xp(&srv);
        c.clear_journal();
        c.click_open(&mut srv, 0);
        c.sync(&mut srv, 2);

        assert_eq!(
            c.carried_name(),
            Some("minecraft:diamond_pickaxe"),
            "input pickaxe returned to cursor"
        );
        assert_eq!(c.open_slot_name(2), None, "result cleared when input removed");
        assert!(
            level_events(&c, 1042).is_empty(),
            "taking item back from grindstone input slot 0 must not emit LevelEvent(1042)"
        );
        assert_eq!(orb_xp(&srv), orbs_before, "no XP orb spawned when not disenchanting");
    }

    // 2. Shift-click on input slot 0.
    {
        let (mut srv, mut c) = grindstone_with_efficiency_three();
        let orbs_before = orb_xp(&srv);
        c.clear_journal();
        c.shift_click_open(&mut srv, 0);
        c.sync(&mut srv, 2);

        assert_eq!(c.open_slot_name(0), None, "input moved back to player inventory");
        assert_eq!(c.open_slot_name(2), None, "result cleared when input removed");
        assert!(
            level_events(&c, 1042).is_empty(),
            "shift-clicking item back from grindstone input slot 0 must not emit LevelEvent(1042)"
        );
        assert_eq!(orb_xp(&srv), orbs_before, "no XP orb spawned on shift-return");
    }
}
