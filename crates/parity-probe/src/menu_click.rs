//! `parity-probe menu_click <resources> <cases.jsonl> <out.txt>` — the Rust side of the menu click
//! differential harness (`tools/parity/test_menu_click_parity.py`, oracle `VanillaMenuClickOracle`).
//!
//! Each case builds the menu `beichen-menu` opens for the server, sets its contents (`slot_set`, the
//! oracle's `Slot.set`), runs `slots_changed` (the setItem side effects), then per click the server's
//! `handleContainerClick` steps: `click::clicked`, `slots_changed`, the crafting result flush
//! (`flush_open_result_sends`) and the `broadcast_open_menu` diff (`server/src/gameplay/inventory.rs`).
//! It prints the lines the oracle prints, so the two outputs diff byte for byte.

use std::path::PathBuf;

use beichen_menu::click::{clicked, MenuCtx};
use beichen_menu::{brewing, empty_stack, menus, slot_get, slot_set, to_slot, FurnaceKind, Inventory, Menu};
use beichen_world::World;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;
use mc_rules::enchant::Enchantments;
use mc_world::chunk::HeightRange;
use serde_json::Value;

use crate::enchant_menus::{canon, stack_from};

/// The menu position of the oracle's cases (`VanillaMenuClickOracle.POS`).
const POS: BlockPos = BlockPos { x: 0, y: 64, z: 0 };

fn make_menu(name: &str) -> Result<Menu, String> {
    Ok(match name {
        "player" => Menu::inventory(),
        "crafting" => menus::crafting_menu(POS, 1),
        "chest9x3" => menus::chest_menu(POS, None, 2, 3, Vec::new()),
        "chest9x6" => menus::chest_menu(POS, None, 3, 6, Vec::new()),
        "furnace" => menus::furnace_menu(POS, FurnaceKind::Furnace, 4),
        "hopper" => menus::hopper_menu(POS, 5, Vec::new()),
        "dispenser" => menus::dispenser_menu(POS, 6, Vec::new()),
        "shulker" => menus::shulker_menu(POS, 7, Vec::new()),
        "brewing" => brewing::brewing_menu(POS, 8),
        "enchant" => menus::enchant_menu(POS, 9),
        "anvil" => menus::anvil_menu(POS, 10),
        "grindstone" => menus::grindstone_menu(POS, 11),
        "smithing" => menus::smithing_menu(POS, 12),
        "stonecutter" => menus::stonecutter_menu(POS, 13),
        other => return Err(format!("menu {other}")),
    })
}

/// A stack from a case value; JSON `null` is the empty slot.
fn value_stack(value: &Value, reg: &Enchantments) -> Result<ItemStack, String> {
    if value.is_null() { Ok(empty_stack()) } else { stack_from(value, reg) }
}

/// The server's `MenuCtx` for one click (`ServerGamePacketListenerImpl.handleContainerClick`'s open-menu arm).
fn ctx<'a>(inv: &'a mut Inventory, world: &'a World, reg: &'a Enchantments, creative: bool) -> MenuCtx<'a> {
    MenuCtx {
        inv,
        world,
        maps: None,
        creative,
        enchantments: reg,
        spectator: false,
        xp_level: 0,
        xp_drain: 0,
        xp_award: 0,
        drops: Vec::new(),
        equipment_dirty: false,
        crafted: Vec::new(),
        crafted_items: Vec::new(),
        potions_taken: Vec::new(),
        bundle_sounds: Vec::new(),
    }
}

/// The carried stack as an `ItemStack` (`ItemStack.EMPTY` when the cursor is empty).
fn cursor(menu: &Menu) -> ItemStack {
    menu.carried.0.clone().unwrap_or_else(empty_stack)
}

/// `AbstractContainerMenu.sendAllDataToRemote` as ServerPlayer's synchronizer sends it: force every
/// remote, then one `sendInitialData` (state id bump, then the data slots).
fn sync_init(menu: &mut Menu, inv: &Inventory) -> Vec<String> {
    for i in 0..menu.slots.len() {
        let stack = slot_get(menu, inv, i);
        menu.remote_slots[i].force(&stack);
    }
    menu.remote_carried.force(&cursor(menu));
    menu.remote_data = menu.data.clone();
    menu.state_id = (menu.state_id + 1) & 32767;
    let mut sends = vec![format!("init s{}", menu.state_id)];
    for (i, value) in menu.data.iter().enumerate() {
        sends.push(format!("data {i} {value}"));
    }
    sends
}

/// `flush_open_result_sends`: the crafting grid's queued result packets (`CraftingMenu`).
fn flush_results(menu: &mut Menu, reg: &Enchantments, sends: &mut Vec<String>) {
    for stack in std::mem::take(&mut menu.pending_result_sends) {
        menu.state_id = (menu.state_id + 1) & 32767;
        let stack = stack.0.unwrap_or_else(empty_stack);
        sends.push(format!("slot 0 s{} {}", menu.state_id, canon(&stack, reg)));
        // `setRemoteSlot(0, result)` forces the remote, empty included (`AbstractContainerMenu`).
        menu.remote_slots[0].force(&stack);
    }
}

/// `broadcast_open_menu`: diff every slot, the carried stack and the data slots against the remotes.
fn broadcast(menu: &mut Menu, inv: &Inventory, reg: &Enchantments, sends: &mut Vec<String>) {
    for i in 0..menu.slots.len() {
        let stack = slot_get(menu, inv, i);
        if menu.remote_slots[i].matches_stack(&to_slot(stack.clone())) {
            continue;
        }
        menu.remote_slots[i].force(&stack);
        menu.state_id = (menu.state_id + 1) & 32767;
        sends.push(format!("slot {i} s{} {}", menu.state_id, canon(&stack, reg)));
    }
    if !menu.remote_carried.matches_stack(&menu.carried) {
        let carried = cursor(menu);
        menu.remote_carried.force(&carried);
        sends.push(format!("carried {}", canon(&carried, reg)));
    }
    for i in 0..menu.data.len() {
        if menu.remote_data[i] != menu.data[i] {
            menu.remote_data[i] = menu.data[i];
            sends.push(format!("data {i} {}", menu.data[i]));
        }
    }
}

/// One case's output lines (`init`, then one line per click). A bad case returns the error; the lines
/// produced before it are kept, as the oracle keeps its own.
fn case_lines(case: &Value, reg: &Enchantments, world: &World, out: &mut Vec<String>) -> Result<(), String> {
    let name = case.get("menu").and_then(Value::as_str).ok_or("menu")?;
    let mut menu = make_menu(name)?;
    let mut inv = Inventory::default();
    let creative = case.get("creative").and_then(Value::as_bool).unwrap_or(false);
    for pair in case.get("contents").and_then(Value::as_array).ok_or("contents")? {
        let pair = pair.as_array().ok_or("content pair")?;
        let index = pair.first().and_then(Value::as_u64).ok_or("content slot")? as usize;
        if index >= menu.slots.len() {
            return Err(format!("slot {index} out of range"));
        }
        let stack = value_stack(pair.get(1).unwrap_or(&Value::Null), reg)?;
        slot_set(&mut menu, &mut inv, index, stack);
    }
    menu.carried = to_slot(value_stack(case.get("carried").unwrap_or(&Value::Null), reg)?);
    {
        let mut c = ctx(&mut inv, world, reg, creative);
        menus::slots_changed(&mut c, &mut menu);
    }
    // Set-up result packets are not part of the case: every case opens at state 0.
    menu.pending_result_sends.clear();
    menu.state_id = 0;
    out.push(sync_init(&mut menu, &inv).join(";"));

    for click in case.get("clicks").and_then(Value::as_array).ok_or("clicks")? {
        let k = click.as_array().ok_or("click")?;
        let slot = k.first().and_then(Value::as_i64).ok_or("click slot")? as i16;
        let button = k.get(1).and_then(Value::as_i64).ok_or("click button")? as i8;
        let kind = k.get(2).and_then(Value::as_i64).ok_or("click type")? as i32;
        let mut sends = Vec::new();
        let drops = {
            let mut c = ctx(&mut inv, world, reg, creative);
            clicked(&mut c, &mut menu, slot, button, kind);
            std::mem::take(&mut c.drops)
        };
        {
            let mut c = ctx(&mut inv, world, reg, creative);
            menus::slots_changed(&mut c, &mut menu);
        }
        flush_results(&mut menu, reg, &mut sends);
        broadcast(&mut menu, &inv, reg, &mut sends);
        let dump: Vec<String> = (0..menu.slots.len()).map(|i| canon(&slot_get(&menu, &inv, i), reg)).collect();
        let drop_text = if drops.is_empty() {
            "-".to_string()
        } else {
            drops.iter().map(|(stack, _)| canon(stack, reg)).collect::<Vec<_>>().join(" / ")
        };
        out.push(format!(
            "{} | carried {} | drops {} | sends {}",
            dump.join(" / "),
            canon(&cursor(&menu), reg),
            drop_text,
            sends.join(";"),
        ));
    }
    Ok(())
}

pub fn main(args: &[String]) {
    if args.len() != 5 {
        eprintln!("usage: parity-probe menu_click <resources dir> <cases.jsonl> <out.txt>");
        std::process::exit(2);
    }
    let text = match std::fs::read_to_string(&args[3]) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("parity-probe: {}: {error}", args[3]);
            std::process::exit(2);
        }
    };
    let reg = mc_rules::enchant::registry();
    let scratch: PathBuf = std::env::temp_dir().join(format!("beichen-menu-click-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let world = match World::open_at(scratch.clone(), false, None, 1, HeightRange::OVERWORLD, true) {
        Ok(world) => world,
        Err(error) => {
            eprintln!("parity-probe: offline world: {error}");
            std::process::exit(2);
        }
    };
    let mut out = String::new();
    for (index, line) in text.lines().enumerate() {
        out.push_str(&format!("case {index}\n"));
        let mut lines = Vec::new();
        let result = match serde_json::from_str::<Value>(line) {
            Ok(case) => case_lines(&case, reg, &world, &mut lines),
            Err(error) => Err(format!("json {error}")),
        };
        for text in &lines {
            out.push_str(text);
            out.push('\n');
        }
        if let Err(error) = result {
            out.push_str(&format!("error {error}\n"));
        }
    }
    drop(world);
    let _ = std::fs::remove_dir_all(&scratch);
    if let Err(error) = std::fs::write(&args[4], out) {
        eprintln!("parity-probe: {}: {error}", args[4]);
        std::process::exit(2);
    }
}
