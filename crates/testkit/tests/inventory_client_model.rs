//! Client inventory reconciliation: the model is built from wire packets and
//! independent action predictions, never copied from the authoritative inventory.
//! Vanilla 26.3 packet comparisons live in packet_diff's invsync-* scenarios.
use beichen_testkit::{FakeClient, TestServer};
use mc_data::{item::Item, math::{BlockPos, Vec3}};
use mc_protocol::item::{DataComponent, ItemStack, Slot};
use mc_protocol::packets::{play_serverbound as sb, play_clientbound_world as wp};

const N: &str = "ModelBot";
const TABLE: BlockPos = BlockPos { x: 2, y: 201, z: 0 };

fn stack(name: &str, count: i32) -> Slot {
    Slot(Some(ItemStack { item: Item::from_name(name).unwrap(), count, patch: Default::default() }))
}
fn boot() -> (TestServer, FakeClient) {
    let mut s = TestServer::new().expect("boot");
    s.setup_platform();
    let mut c = FakeClient::connect(&mut s, N);
    s.tp(N, 0.5, 201.0, 0.5);
    s.cmd(&format!("clear {N}"));
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    (s, c)
}
fn put(s: &mut TestServer, c: &mut FakeClient, slot: &str, item: &str, count: i32) {
    let out = s.cmd(&format!("item replace entity {N} {slot} with {item} {count}"));
    assert!(!out.contains("Unknown"), "{out}");
    c.barrier(s);
    c.assert_inventory_synced(s);
}
fn table(s: &mut TestServer, c: &mut FakeClient, kind: &str) {
    s.cmd(&format!("setblock {} {} {} {kind}", TABLE.x, TABLE.y, TABLE.z));
    c.place(s, TABLE, 1);
    c.barrier(s);
    assert_ne!(c.open_id, 0, "opens {kind}");
    c.assert_inventory_synced(s);
}
fn close_inventory(s: &mut TestServer, c: &mut FakeClient) {
    c.send(sb::ContainerClose::ID, &sb::ContainerClose { container_id: 0 });
    c.carried = Slot(None);
    for i in 0..5 { c.inv[i] = Slot(None); }
    c.barrier(s);
    c.assert_inventory_synced(s);
}

#[test]
fn cursor_only_close_and_table_open_preserve_items() {
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "hotbar.0", "oak_log", 12);
    c.click_predicted(&mut s, 36, 0, 0, &[(36, Slot(None))], stack("oak_log", 12));
    close_inventory(&mut s, &mut c);
    assert_eq!(c.inv_count("oak_log"), 12);
    table(&mut s, &mut c, "crafting_table");
    c.close_menu(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("oak_log"), 12);
}

#[test]
fn fast_craft_close_and_replace_open_menu_return_cursor_and_grid() {
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "hotbar.0", "oak_log", 12);
    table(&mut s, &mut c, "crafting_table");
    c.click_open(&mut s, 37); // first hotbar slot (10 locals + 27 main)
    c.assert_inventory_synced(&s);
    c.click_raw_open_single(&mut s, 1);
    c.assert_inventory_synced(&s);
    c.click_open(&mut s, 37);
    c.assert_inventory_synced(&s);
    c.click_open(&mut s, 0);
    c.assert_inventory_synced(&s);
    c.close_menu(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("oak_log"), 11);
    assert_eq!(c.inv_count("oak_planks"), 4);
    table(&mut s, &mut c, "crafting_table");
    c.click_open(&mut s, 37);
    c.assert_inventory_synced(&s);
    // Server-driven replacement must run the FULL removed lifecycle, not just inputs.
    s.cmd("setblock 3 201 0 anvil");
    c.place(&mut s, BlockPos::new(3, 201, 0), 1);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    c.close_menu(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("oak_log"), 11);
}

#[test]
fn per_tick_diff_repairs_unmarked_slots_and_cursor_without_full_resends() {
    let (mut s, mut c) = boot();
    let full = c.count(wp::ContainerSetContent::ID);
    // Deliberately omit dirty: correctness must not depend on mutation-site bookkeeping.
    s.player_mut(N).inventory.slots[10] = stack("written_book", 1);
    s.player_mut(N).inventory.carried = stack("iron_ingot", 3);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.count(wp::ContainerSetContent::ID), full);
    let packets = (c.count(wp::ContainerSetSlot::ID), c.count(wp::SetCursorItem::ID));
    c.sync(&mut s, 20);
    c.assert_inventory_synced(&s);
    assert_eq!((c.count(wp::ContainerSetSlot::ID), c.count(wp::SetCursorItem::ID)), packets);
    close_inventory(&mut s, &mut c);
}

#[test]
fn wrong_prediction_and_stale_state_id_are_reconciled() {
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "hotbar.0", "golden_apple", 2);
    // Claim the slot and cursor remain empty, though the server picked up apples.
    c.click_predicted(&mut s, 36, 0, 0, &[(36, Slot(None))], Slot(None));
    assert_eq!(c.carried, stack("golden_apple", 2));
    let before = c.count(wp::ContainerSetContent::ID);
    c.inv_state_id = (c.inv_state_id + 17) & 32767;
    c.click_predicted(&mut s, 37, 0, 0, &[(37, stack("golden_apple", 2))], Slot(None));
    assert_eq!(c.count(wp::ContainerSetContent::ID), before + 1);
}

#[test]
fn swaps_collect_drag_cursor_drop_and_container_q_predictions() {
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "inventory.0", "iron_ingot", 8); // flat 9
    put(&mut s, &mut c, "hotbar.0", "golden_carrot", 3);
    c.click_predicted(&mut s, 9, 0, 2, &[(9, stack("golden_carrot", 3)), (36, stack("iron_ingot", 8))], Slot(None));
    c.click_predicted(&mut s, 36, 40, 2, &[(36, Slot(None)), (45, stack("iron_ingot", 8))], Slot(None));
    c.click_predicted(&mut s, 45, 40, 2, &[], Slot(None)); // same-slot F is a no-op
    c.click_predicted(&mut s, 45, 0, 0, &[(45, Slot(None))], stack("iron_ingot", 8));
    c.right_drag_honest(&mut s, &[10, 11, 12]);
    c.assert_inventory_synced(&s);
    c.click_predicted(&mut s, 13, 0, 6, &[(10, Slot(None)), (11, Slot(None)), (12, Slot(None))], stack("iron_ingot", 8));
    c.click_predicted(&mut s, -999, 1, 0, &[], stack("iron_ingot", 7));
    c.click_predicted(&mut s, -999, 0, 0, &[], Slot(None));
    put(&mut s, &mut c, "inventory.1", "iron_ingot", 5);
    c.click_predicted(&mut s, 10, 0, 4, &[(10, stack("iron_ingot", 4))], Slot(None));
    c.click_predicted(&mut s, 10, 1, 4, &[(10, Slot(None))], Slot(None));
}

#[test]
fn right_click_equips_every_armour_family_and_swaps_old_piece() {
    let (mut s, mut c) = boot();
    for material in ["leather", "chainmail", "iron", "golden", "diamond", "netherite", "copper"] {
        for (piece, flat) in [("helmet", 5), ("chestplate", 6), ("leggings", 7), ("boots", 8)] {
            let name = format!("{material}_{piece}");
            if Item::from_name(&name).is_none() { continue; }
            put(&mut s, &mut c, "hotbar.0", &name, 1);
            c.use_item(&mut s, 0);
            c.barrier(&mut s);
            c.assert_inventory_synced(&s);
            assert_eq!(c.inv[flat], stack(&name, 1), "right click {name}");
        }
    }
    assert_eq!(c.self_equipment_packets, 0);
    assert!(c.all::<wp::Sound>().iter().any(|_| true), "equip sound reaches actor");
}

#[test]
fn stacked_bucket_and_bottle_fills_conserve_inputs_on_both_hands() {
    for (source, input, output) in [("water", "bucket", "water_bucket"), ("lava", "bucket", "lava_bucket"),
        ("powder_snow", "bucket", "powder_snow_bucket"), ("water", "glass_bottle", "potion")] {
        for hand in 0..=1 {
            let (mut s, mut c) = boot();
            put(&mut s, &mut c, if hand == 0 { "hotbar.0" } else { "weapon.offhand" }, input, 3);
            s.cmd(&format!("setblock 2 201 2 {source}"));
            c.look_at(&mut s, Vec3::new(2.5, 201.3, 2.5));
            c.use_item(&mut s, hand);
            c.barrier(&mut s);
            c.assert_inventory_synced(&s);
            assert_eq!(c.inv_count(input), 2, "{source}/{input}/hand{hand}");
            assert_eq!(c.inv_count(output), 1, "{source}/{output}/hand{hand}");
        }
    }
}

#[test]
fn creative_component_books_drop_and_invalid_counts_do_not() {
    let (mut s, mut c) = boot();
    s.cmd(&format!("gamemode creative {N}"));
    c.barrier(&mut s);
    for enchant in ["sharpness", "protection", "unbreaking"] {
        let mut book = stack("enchanted_book", 1);
        let id = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:enchantment").unwrap()
            .entries.iter().position(|entry| *entry == format!("minecraft:{enchant}")).unwrap() as i32;
        book.0.as_mut().unwrap().patch.set_named("stored_enchantments", DataComponent::Enchantments(vec![(id, 3)]));
        c.send(sb::SetCreativeModeSlot::ID, &sb::SetCreativeModeSlot { slot_num: -1, item_stack: book.clone() });
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        assert!(s.server.overworld().entities.iter().any(|e| !e.removed && matches!(&e.data,
            beichen_player::entity::store::EntData::Item { stack, .. } if Some(stack) == book.0.as_ref())), "{enchant} book drops");
    }
    let count = s.server.overworld().entities.iter().filter(|e| !e.removed && matches!(e.data, beichen_player::entity::store::EntData::Item { .. })).count();
    c.send(sb::SetCreativeModeSlot::ID, &sb::SetCreativeModeSlot { slot_num: -1, item_stack: stack("enchanted_book", 2) });
    c.barrier(&mut s);
    assert_eq!(s.server.overworld().entities.iter().filter(|e| !e.removed && matches!(e.data, beichen_player::entity::store::EntData::Item { .. })).count(), count);
}

#[test]
fn creative_middle_click_clone_uses_packet_model() {
    let (mut s, mut c) = boot();
    s.cmd(&format!("gamemode creative {N}"));
    put(&mut s, &mut c, "hotbar.0", "iron_ingot", 1);
    c.click_predicted(&mut s, 36, 2, 3, &[], stack("iron_ingot", 64));
    close_inventory(&mut s, &mut c);
    assert_eq!(c.inv_count("iron_ingot"), 65);
}

#[test]
fn furnace_lava_fuel_retains_bucket_in_all_furnace_kinds() {
    for kind in ["furnace", "blast_furnace", "smoker"] {
        let (mut s, mut c) = boot();
        table(&mut s, &mut c, kind);
        put(&mut s, &mut c, "hotbar.0", "lava_bucket", 1);
        put(&mut s, &mut c, "hotbar.1", if kind == "smoker" { "beef" } else { "raw_iron" }, 2);
        // Inventory aliases in furnace window: local 0..2, main 3..29, hotbar 30..38.
        c.click_open(&mut s, 30);
        c.assert_inventory_synced(&s);
        c.click_open(&mut s, 1);
        c.assert_inventory_synced(&s);
        c.click_open(&mut s, 31);
        c.assert_inventory_synced(&s);
        c.click_open(&mut s, 0);
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        assert_eq!(c.open_items[1], stack("bucket", 1), "{kind} fuel remainder");
        c.close_menu(&mut s);
        c.assert_inventory_synced(&s);
    }
}

#[test]
fn eating_drinking_remainders_and_switching_selected_slots() {
    for (food, remainder) in [("mushroom_stew", "bowl"), ("rabbit_stew", "bowl"), ("beetroot_soup", "bowl"),
        ("milk_bucket", "bucket"), ("honey_bottle", "glass_bottle"), ("potion", "glass_bottle")] {
        let (mut s, mut c) = boot();
        s.player_mut(N).food_data.food_level = 10;
        put(&mut s, &mut c, "hotbar.0", food, 1);
        c.use_item(&mut s, 0);
        c.sync(&mut s, 50);
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        assert_eq!(c.inv_count(remainder), 1, "{food} remainder");
    }
    let (mut s, mut c) = boot();
    s.player_mut(N).food_data.food_level = 10;
    put(&mut s, &mut c, "hotbar.0", "golden_carrot", 2);
    put(&mut s, &mut c, "hotbar.1", "golden_apple", 2);
    c.use_item(&mut s, 0);
    c.set_held(&mut s, 1);
    c.sync(&mut s, 45);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("golden_carrot"), 2);
    assert_eq!(c.inv_count("golden_apple"), 2);
}

#[test]
fn unchanged_fifty_inventory_diff_timing() {
    // Isolate the same RemoteSlot comparator used by the per-tick broadcaster.
    // black_box retains all 50*46 comparisons; no packets, Vec growth or copies.
    let mut inventories: Vec<_> = (0..50).map(|_| beichen_menu::Inventory::default()).collect();
    for inv in &mut inventories {
        for flat in 5..46 {
            inv.slots[flat] = stack("written_book", 1);
            inv.slots[flat].0.as_mut().unwrap().patch.custom_name(mc_protocol::Text::literal("component-bearing book"));
            inv.remote_slots[flat].force(inv.slots[flat].0.as_ref().unwrap());
        }
        for flat in 0..5 { inv.remote_slots[flat].force_empty(); }
    }
    let start = std::time::Instant::now();
    for _ in 0..1000 {
        for inv in &mut inventories {
            for (remote, slot) in inv.remote_slots.iter_mut().zip(&inv.slots) {
                assert!(std::hint::black_box(remote.matches_stack(std::hint::black_box(slot))));
            }
        }
    }
    eprintln!("50-player unchanged inventory diff: {:.3} us/tick (46 slots/player, component-bearing books)", start.elapsed().as_secs_f64() * 1_000_000.0 / 1000.0);
}

#[test]
fn shift_click_reconciles_every_block_container_kind() {
    for (kind, locals, item, input_slot) in [
        ("chest", 27, "stone", 0), ("barrel", 27, "stone", 0),
        ("ender_chest", 27, "stone", 0), ("shulker_box", 27, "stone", 0),
        ("hopper", 5, "stone", 0), ("dispenser", 9, "stone", 0),
        ("dropper", 9, "stone", 0), ("crafter", 10, "stone", 0),
        ("crafting_table", 10, "stone", 1), ("furnace", 3, "raw_iron", 0),
        ("blast_furnace", 3, "raw_iron", 0), ("smoker", 3, "beef", 0),
        ("brewing_stand", 5, "glass_bottle", 0), ("anvil", 3, "iron_pickaxe", 0),
        ("grindstone", 3, "iron_sword", 0),
        ("smithing_table", 4, "netherite_upgrade_smithing_template", 0),
        ("stonecutter", 2, "stone", 0), ("loom", 4, "white_banner", 0),
        ("cartography_table", 3, "paper", 1), ("enchanting_table", 2, "iron_pickaxe", 0),
        ("beacon", 1, "iron_ingot", 0),
    ] {
        let (mut s, mut c) = boot();
        put(&mut s, &mut c, "hotbar.0", item, 1);
        table(&mut s, &mut c, kind);
        let source = if kind == "crafter" { 36 } else { locals + 27 };
        // Exercise both player->menu and menu->player shift routes. Crafting
        // tables intentionally don't shift INTO their grid, so place that input.
        if kind == "crafting_table" {
            c.click_open(&mut s, source);
            c.assert_inventory_synced(&s);
            c.click_open(&mut s, input_slot);
        } else {
            c.shift_click_open(&mut s, source);
        }
        c.assert_inventory_synced(&s);
        assert_eq!(c.open_items[input_slot as usize].0.as_ref().map(|s| s.item.name()),
            Some(format!("minecraft:{item}").as_str()), "{kind} accepts real input");
        c.shift_click_open(&mut s, input_slot);
        c.assert_inventory_synced(&s);
        assert!(c.open_items[input_slot as usize].0.is_none(), "{kind} input shifted out");
        c.close_menu(&mut s);
        c.assert_inventory_synced(&s);
        assert_eq!(c.inv_count(item), 1, "{kind} input conserved");
    }
}

#[test]
fn filled_fish_and_powder_snow_buckets_reconcile_on_emptying() {
    for item in ["cod_bucket", "salmon_bucket", "pufferfish_bucket", "tropical_fish_bucket",
        "tadpole_bucket", "axolotl_bucket", "powder_snow_bucket"] {
        let (mut s, mut c) = boot();
        put(&mut s, &mut c, "hotbar.0", item, 1);
        c.look_at(&mut s, Vec3::new(2.5, 201.0, 2.5));
        c.place(&mut s, BlockPos::new(2, 200, 2), 1);
        if item != "powder_snow_bucket" {
            c.use_item(&mut s, 0);
        }
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        assert_eq!(c.inv_count("bucket"), 1, "{item} emptied");
        assert_eq!(c.inv_count(item), 0, "{item} spent");
    }
}

#[test]
fn full_inventory_remainders_and_cursor_close_drop_overflow() {
    let (mut s, mut c) = boot();
    for flat in 9..45 {
        s.player_mut(N).inventory.slots[flat] = stack("stone", 64);
    }
    s.player_mut(N).inventory.slots[36] = stack("honey_bottle", 2);
    s.player_mut(N).food_data.food_level = 10;
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    c.use_item(&mut s, 0);
    c.sync(&mut s, 50);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("honey_bottle"), 1);
    let dropped = |s: &TestServer, name: &str| -> i32 {
        s.server.overworld().entities.iter().filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. }
                if !e.removed && stack.item.name() == name => Some(stack.count),
            _ => None,
        }).sum()
    };
    assert_eq!(dropped(&s, "minecraft:glass_bottle"), 1, "overflow remainder is not discarded");
    s.player_mut(N).inventory.carried = stack("iron_ingot", 3);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    close_inventory(&mut s, &mut c);
    assert_eq!(dropped(&s, "minecraft:iron_ingot"), 3, "full-inventory cursor close drops once");
}

#[test]
fn same_item_use_refreshes_live_components_and_offhand_use_survives_main_switch() {
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "weapon.offhand", "honey_bottle", 2);
    put(&mut s, &mut c, "hotbar.1", "golden_carrot", 2);
    s.player_mut(N).food_data.food_level = 10;
    c.use_item(&mut s, 1);
    c.set_held(&mut s, 1);
    c.sync(&mut s, 50);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("honey_bottle"), 1);
    assert_eq!(c.inv_count("glass_bottle"), 1);
    assert_eq!(c.inv_count("golden_carrot"), 2);
    // Replacing the same item during use refreshes the component snapshot.
    c.set_held(&mut s, 0);
    put(&mut s, &mut c, "hotbar.0", "honey_bottle", 1);
    c.use_item(&mut s, 0);
    let mut live = s.player(N).inventory.slots[36].clone();
    live.0.as_mut().unwrap().patch.set_named("use_remainder",
        DataComponent::UseRemainder(Box::new(mc_protocol::item::ItemStackTemplate {
            item: Item::from_name("bowl").unwrap().0 as i32, count: 2,
            patch: Default::default(),
        })));
    s.player_mut(N).inventory.slots[36] = live;
    c.sync(&mut s, 50);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("bowl"), 2, "live remainder template count retained");
}

#[test]
fn creative_component_slot_write_updates_crafting_result() {
    let (mut s, mut c) = boot();
    s.cmd(&format!("gamemode creative {N}"));
    c.barrier(&mut s);
    let log = stack("oak_log", 1);
    c.send(sb::SetCreativeModeSlot::ID, &sb::SetCreativeModeSlot { slot_num: 1, item_stack: log.clone() });
    c.inv[1] = log; // own creative-slot prediction
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv[0], stack("oak_planks", 4));
    close_inventory(&mut s, &mut c);
    assert_eq!(c.inv_count("oak_log"), 1);
}

#[test]
fn stacked_animal_milk_and_mooshroom_bowls_conserve_inputs() {
    for (mob, input, output) in [
        ("cow", "bucket", "milk_bucket"), ("mooshroom", "bucket", "milk_bucket"),
        ("goat", "bucket", "milk_bucket"), ("mooshroom", "bowl", "mushroom_stew"),
    ] {
        let (mut s, mut c) = boot();
        put(&mut s, &mut c, "hotbar.0", input, 3);
        s.cmd(&format!("summon {mob} 2 201 0 {{NoAI:1b}}"));
        c.barrier(&mut s);
        let eid = s.server.overworld().entities.iter().find(|e| !e.removed
            && e.kind.type_name() == format!("minecraft:{mob}")).unwrap().eid;
        c.interact_entity(&mut s, eid, 0);
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        assert_eq!(c.inv_count(input), 2, "{mob} retains unused {input}");
        assert_eq!(c.inv_count(output), 1, "{mob} creates {output}");
    }
}

#[test]
fn plugin_inventory_mutations_reconcile_active_window_without_clobbering_book_cursor() {
    use beichen_server::plugins::{api::Api, ctx::PluginState};
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "hotbar.0", "written_book", 1);
    table(&mut s, &mut c, "chest");
    c.click_open(&mut s, 54);
    c.assert_inventory_synced(&s);
    let carried = c.carried.clone();
    let uuid = s.player(N).identity.uuid;
    let mut state = PluginState::load(s.server.overworld().world.dir.join("invsync-plugin"), Some(1));
    let content_packets = c.count(wp::ContainerSetContent::ID);
    Api::new(&mut s.server, &mut state, "invsync").set_inventory_slot(uuid, 37, stack("diamond", 2).0);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.carried, carried);
    let snapshot = Api::new(&mut s.server, &mut state, "invsync").inventory_snapshot(uuid);
    Api::new(&mut s.server, &mut state, "invsync").restore_inventory(uuid, &snapshot);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(Api::new(&mut s.server, &mut state, "invsync").remove_items(uuid, &["diamond"]), 1);
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.count(wp::ContainerSetContent::ID), content_packets, "ordinary mutations use deltas");
    c.close_menu(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(c.inv_count("written_book"), 1);
    assert_eq!(c.inv_count("diamond"), 0);
}

#[test]
fn late_inventory_click_does_not_touch_inactive_menu_or_cursor() {
    let (mut s, mut c) = boot();
    put(&mut s, &mut c, "hotbar.0", "golden_apple", 2);
    table(&mut s, &mut c, "chest");
    c.send(sb::ContainerClick::ID, &sb::ContainerClick {
        container_id: 0, state_id: c.inv_state_id, slot_num: 36, button_num: 0,
        container_input: 0, changed_slots: Vec::new(),
        carried_item: mc_protocol::item::HashedStack::Empty,
    });
    c.barrier(&mut s);
    c.assert_inventory_synced(&s);
    assert_eq!(s.player(N).inventory.carried, Slot(None));
    assert_eq!(c.inv_count("golden_apple"), 2);
    c.close_menu(&mut s);
    c.assert_inventory_synced(&s);
}

#[test]
fn two_viewers_cannot_take_the_same_shared_container_stack_in_one_tick() {
    use beichen_server::gameplay::inventory::handle_container_click;
    for (kind, slot, item) in [
        ("chest", 0, "iron_ingot"), ("barrel", 0, "iron_ingot"),
        ("shulker_box", 0, "iron_ingot"), ("hopper", 0, "iron_ingot"),
        ("dispenser", 0, "iron_ingot"), ("dropper", 0, "iron_ingot"),
        ("crafter", 0, "iron_ingot"), ("furnace", 2, "iron_ingot"),
        ("blast_furnace", 2, "iron_ingot"), ("smoker", 2, "cooked_beef"),
        // Slot 3 (ingredient) stays inert without bottles; slot 4 would refill from blaze powder while ticking.
        ("brewing_stand", 3, "nether_wart"),
    ] {
        let (mut s, mut a) = boot();
        let mut b = FakeClient::connect(&mut s, "ViewerTwo");
        s.tp("ViewerTwo", 0.5, 201.0, 0.5);
        s.cmd(&format!("setblock 2 201 0 {kind}"));
        s.cmd(&format!("item replace block 2 201 0 container.{slot} with {item} 8"));
        a.place(&mut s, TABLE, 1);
        b.place(&mut s, TABLE, 1);
        a.barrier(&mut s);
        b.barrier(&mut s);
        a.assert_inventory_synced(&s);
        b.assert_inventory_synced(&s);
        assert_eq!(a.open_items[slot as usize], stack(item, 8), "{kind} fixture");
        assert_eq!(b.open_items[slot as usize], stack(item, 8), "{kind} second viewer fixture");
        // Execute the real packet handler twice without ticking between calls.
        // Both clients began with the same packet-built container view.
        let tick = s.server.core.tick_count;
        let (aid, bid) = (s.eid(N), s.eid("ViewerTwo"));
        handle_container_click(&mut s.server, aid, a.open_id, a.open_state_id,
            slot, 0, 0, Vec::new(), mc_protocol::item::HashedStack::Empty);
        handle_container_click(&mut s.server, bid, b.open_id, b.open_state_id,
            slot, 0, 0, Vec::new(), mc_protocol::item::HashedStack::Empty);
        assert_eq!(s.server.core.tick_count, tick, "no refresh tick between viewers");
        a.barrier(&mut s);
        b.barrier(&mut s);
        a.assert_inventory_synced(&s);
        b.assert_inventory_synced(&s);
        assert_eq!(a.carried, stack(item, 8), "{kind} first viewer owns stack");
        assert_eq!(b.carried, Slot(None), "{kind} second viewer cannot duplicate it");
        b.close_menu(&mut s);
        b.assert_inventory_synced(&s);
        a.close_menu(&mut s);
        a.assert_inventory_synced(&s);
        assert_eq!(a.inv_count(item) + b.inv_count(item), 8, "{kind} conserved on close");
    }
}

#[test]
fn closing_stale_storage_after_a_hopper_pull_does_not_restore_items() {
    use beichen_server::gameplay::inventory::handle_container_close;
    for kind in ["shulker_box", "hopper[facing=down,enabled=false]", "dropper", "crafter"] {
        let (mut s, mut c) = boot();
        s.cmd(&format!("setblock 2 201 0 {kind}"));
        s.cmd("item replace block 2 201 0 container.0 with iron_ingot 4");
        c.place(&mut s, TABLE, 1);
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        let before = s.player(N).open_menu.as_ref().unwrap().locals[0].clone();
        // Execute the REAL hopper system without a player-tick refresh between
        // transfer and close. The menu still carries its pre-transfer snapshot.
        s.cmd("setblock 2 200 0 hopper[facing=down,enabled=true]");
        beichen_server::gameplay::hopper::tick(&mut s.server);
        s.cmd("setblock 2 200 0 hopper[facing=down,enabled=false]");
        assert_eq!(s.player(N).open_menu.as_ref().unwrap().locals[0], before);
        let eid = s.eid(N);
        handle_container_close(&mut s.server, eid, c.open_id);
        c.open_id = 0;
        c.open_items.clear();
        c.carried = Slot(None);
        c.barrier(&mut s);
        c.assert_inventory_synced(&s);
        let count = |s: &TestServer, pos| {
            beichen_world::items_nbt::items_from_be(s.server.overworld().world.block_entity(pos).unwrap(), 9)
                .iter().filter(|st| st.item.name() == "minecraft:iron_ingot").map(|st| st.count).sum::<i32>()
        };
        assert_eq!(count(&s, TABLE) + count(&s, BlockPos::new(2, 200, 0)), 4, "{kind} stale close");
        assert_eq!(count(&s, TABLE), 3, "{kind} hopper pulled exactly once");
        assert_eq!(count(&s, BlockPos::new(2, 200, 0)), 1, "{kind} receiving hopper");
    }
}

/// Reads the count of `name` across the flat inventory and the cursor.
fn held(s: &TestServer, name: &str) -> i32 {
    let p = s.player(N);
    p.inventory
        .slots
        .iter()
        .chain(std::iter::once(&p.inventory.carried))
        .filter_map(|slot| slot.0.as_ref())
        .filter(|st| st.item.name() == name)
        .map(|st| st.count)
        .sum()
}

/// `ServerPlayer.openMenu` closes the open menu first (`ServerPlayer`): a plugin GUI opened over a crafting
/// table returns the grid's items and the cursor to the inventory, instead of dropping the menu's inputs with the menu.
#[test]
fn a_plugin_gui_over_a_crafting_table_returns_the_grid_and_the_cursor() {
    use beichen_server::plugins::{api::Api, ctx::PluginState};
    let (mut s, mut c) = boot();
    table(&mut s, &mut c, "crafting_table");
    let menu = s.player_mut(N).open_menu.as_mut().expect("the crafting table is open");
    menu.locals[1] = stack("oak_log", 2);
    menu.carried = stack("diamond", 3);
    s.player_mut(N).inventory.carried = stack("diamond", 3);
    let uuid = s.player(N).identity.uuid;
    let mut state = PluginState::load(s.server.overworld().world.dir.join("gui-table-plugin"), Some(1));
    Api::new(&mut s.server, &mut state, "gui").open_gui(uuid, &mc_protocol::text::Text::literal("Shop"), &[], 3);
    c.barrier(&mut s);
    assert_eq!(held(&s, "minecraft:oak_log"), 2, "the grid's logs return to the inventory");
    assert_eq!(held(&s, "minecraft:diamond"), 3, "the cursor's diamonds return once, not twice");
    assert!(s.player(N).inventory.carried.0.is_none(), "the cursor is empty");
}

/// A plugin GUI opened with no menu open keeps an item held on the inventory cursor: it returns to the inventory before
/// the new screen, so the close that follows does not wipe it (`handle_container_close` takes the cursor from the open
/// menu only).
#[test]
fn a_plugin_gui_keeps_an_item_held_on_the_cursor() {
    use beichen_server::plugins::{api::Api, ctx::PluginState};
    let (mut s, mut c) = boot();
    s.player_mut(N).inventory.carried = stack("diamond", 3);
    let uuid = s.player(N).identity.uuid;
    let mut state = PluginState::load(s.server.overworld().world.dir.join("gui-cursor-plugin"), Some(1));
    Api::new(&mut s.server, &mut state, "gui").open_gui(uuid, &mc_protocol::text::Text::literal("Shop"), &[], 3);
    c.barrier(&mut s);
    assert!(s.player(N).inventory.carried.0.is_none(), "the cursor is returned before the GUI opens");
    Api::new(&mut s.server, &mut state, "gui").close_gui(uuid);
    c.barrier(&mut s);
    assert_eq!(held(&s, "minecraft:diamond"), 3, "closing the GUI does not wipe the cursor's diamonds");
}

/// `gui.open` is display-only even when nothing listens (`gameplay/inventory.rs`, the no-listener
/// arm answers `Cancel` and resyncs): with no plugin installed, a click on the icon moves nothing
/// and never reaches the player's inventory. `plugin_gui_events.rs` pins the same protection against
/// a guest that answers `Allow`; this pins the host's own default.
#[test]
fn a_display_gui_with_no_plugins_keeps_its_icon() {
    use beichen_server::plugins::{api::Api, ctx::PluginState};
    let (mut s, mut c) = boot();
    let uuid = s.player(N).identity.uuid;
    let mut state = PluginState::load(s.server.overworld().world.dir.join("gui-no-listener-plugin"), Some(1));
    let icon = ItemStack {
        item: Item::from_name("minecraft:diamond").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    Api::new(&mut s.server, &mut state, "gui").open_gui(
        uuid,
        &mc_protocol::text::Text::literal("Display"),
        &[(0, icon)],
        3,
    );
    c.barrier(&mut s);
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond"), "the display icon is shown");
    c.click_open(&mut s, 0);
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond"), "the pickup leaves the icon in place");
    assert!(c.carried_name().is_none(), "nothing is carried");
    c.shift_click_open(&mut s, 0);
    assert_eq!(c.open_slot_name(0), Some("minecraft:diamond"), "the shift-click leaves the icon in place");
    assert!(c.carried_name().is_none(), "the shift-click carries nothing");
    assert_eq!(s.count_item(N, "minecraft:diamond"), 0, "nothing reached the player's inventory");
}
