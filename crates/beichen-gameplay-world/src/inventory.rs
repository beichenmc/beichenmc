//! Inventory packet handlers — `ServerGamePacketListenerImpl` container paths
//! (`handleContainerClick`, `handleContainerClose`, `handleSetCreativeModeSlot`,
//! `handlePickItemFromBlock`, drop/swap `handlePlayerAction` arms).
//!
//! Vanilla anchors (26.1.2): `ServerGamePacketListenerImpl`
//! (drop/swap action arms), (close/click incl. state-id
//! resync, remote-slot capture, `broadcastChanges`),
//! (creative slot incl. drop arm), (`tryPickItem`).
//!
//! Container-0 clicks run through the real `menu::click::clicked` engine
//! over a transient `Menu::inventory()` whose local grid/result slots
//! persist on `Player` (craft grid must survive across clicks); open
//! menus (crafting table, chest, …) run through `player.open_menu`.
//! Sync back to the client is diff-based: `broadcast_menu_changes` sends
//! `ContainerSetSlot` per changed slot + `SetCursorItem` when carried
//! moved (vanilla `broadcastChanges`); a state-id mismatch forces a full
//! `ContainerSetContent` (vanilla `broadcastFullState`).

use crate::host::WorldOps as _;
use mc_data::math::BlockPos;
use mc_protocol::item::Slot;

use beichen_menu::click::{self, MenuCtx};
use beichen_menu::Menu;
use beichen_player::conn::ConnExt;
use beichen_player::GAMEMODE_CREATIVE;
use beichen_state::misc_state::SoundSource;

/// Hotbar slot selection (`ServerboundSetCarriedItemPacket` →
/// `Inventory.selected` clamped 0..9, sends the new held stack to trackers
/// via `set_equipment` — vanilla `LivingEntity.detectEquipmentUpdates`).
///
/// `PlayerItemHeldEvent` (`ServerGamePacketListenerImpl`, Paper
/// patch #?): the mode may veto the switch; a cancel re-sends the old slot
/// (`ClientboundSetHeldSlotPacket`) and leaves `Inventory.selected` alone.
pub fn handle_set_carried_item(server: &mut beichen_state::ServerState, player_id: i32, slot: i16) {
    if !(0..9).contains(&slot) {
        return;
    }
    // `CombatPacketTimer`'s `HELD_ITEM_SLOT` arm (2.3.100-B): the
    // packet is stamped on arrival, before the switch is vetted, because the
    // client sent it either way.
    if server.listens(beichen_state::hooks::EventKind::CombatTelemetry) {
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.on_hotbar_packet(server.as_host_ops_mut(), player_id);
        }
        let _ = server.swap_game_slot(g);
    }
    let previous = server
        .players().players
        .get(&player_id)
        .map(|p| p.inventory.selected)
        .unwrap_or(slot as i32);
    if server.listens(beichen_state::hooks::EventKind::ItemHeld) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_item_held(server.as_host_ops_mut(), player_id, slot as i32))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            force_held_slot(server, player_id);
            return;
        }
    }
    // `ServerGamePacketListenerImpl.handleSetCarriedItem`: moving the
    // selection stops a main-hand use before the slot is set.
    if server.players().players.get(&player_id).is_some_and(|p| p.inventory.selected != slot as i32 && p.use_item_hand == 0) {
        beichen_combat::health::stop_using_item(server, player_id);
    }
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.inventory.selected = slot as i32;
        p.equipment_dirty = true;
    }
    // `PlayerItemHeldEvent` at MONITOR with `ignoreCancelled`
    // (`CombatSwapTelemetry.onSlotChange`, 2.3.99-B): the applied
    // switch, after `Inventory.selected` moved. Paper's `handleSetCarriedItem`
    // patch returns before building the event when the packet re-selects the
    // current slot ("Do not fire PlayerItemHeldEvent for a no-op slot update",
    // `ServerGamePacketListenerImpl`), so a repeated same-slot
    // packet is not a swap.
    if previous != slot as i32 && server.listens(beichen_state::hooks::EventKind::CombatTelemetry) {
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.on_slot_change(server.as_host_ops_mut(), player_id, previous, slot as i32);
        }
        let _ = server.swap_game_slot(g);
    }
}

/// `ServerGamePacketListenerImpl.handleSetCreativeModeSlot`
/// (`ServerGamePacketListenerImpl`):
/// validate both the slot-set and negative-slot drop arms.
pub fn handle_creative_slot(server: &mut beichen_state::ServerState, player_id: i32, slot: i16, stack: Slot) {
    if server.players().players.get(&player_id).map(|p| p.gamemode) != Some(GAMEMODE_CREATIVE) {
        return;
    }
    if stack.0.as_ref().is_some_and(|s| !s.is_empty() && s.count > beichen_menu::max_stack_size(s)) {
        return;
    }
    if slot < 0 {
        // `ServerGamePacketListenerImpl.handleSetCreativeModeSlot`: drops past the per-tick budget are ignored.
        let Some(p) = server.players_mut().players.get_mut(&player_id) else {
            return;
        };
        if !p.drop_throttle.is_under_threshold() {
            tracing::warn!("player {player_id} was dropping items too fast in creative mode, ignoring");
            return;
        }
        p.drop_throttle.increment();
        // Drop arm — `player.drop(stack, true)` (thrown from hand).
        let stack = stack.0.unwrap_or_else(beichen_menu::empty_stack);
        // CraftBukkit fires `InventoryCreativeEvent` (an `InventoryClickEvent`
        // subtype carrying the dropped stack as its cursor, slot -999) before
        // this drop, and `player.drop` then fires `PlayerDropItemEvent`
        // (`ServerGamePacketListenerImpl.handleSetCreativeModeSlot` patch). The
        // plugin drop event has no stack, so the click event is the one a guest
        // can veto by stack (the lobby gadget); cancel keeps the world clean and
        // resyncs the client like any cancelled click. `input = -1` is the
        // CREATIVE click type, which no vanilla `ClickType` input maps to.
        // CraftBukkit drops `event.getCursor()`, so a guest rewrite (the mace
        // cap) applies to the thrown stack.
        let mut stack = stack;
        if !stack.is_empty() && server.listens(beichen_state::hooks::EventKind::InventoryClick) {
            let mut g = server.take_game_slot();
            let mut current = None;
            let mut cursor = Some(stack);
            let allowed = g
                .as_mut()
                .map(|g| g.on_inventory_click_ctx(server.as_host_ops_mut(), player_id, -999, true, -1, 0, &mut current, &mut cursor))
                .unwrap_or(true);
            let _ = server.swap_game_slot(g);
            if !allowed {
                broadcast_full(server, player_id);
                return;
            }
            stack = cursor.unwrap_or_else(beichen_menu::empty_stack);
        }
        crate::entities::drop_item_from_player(
            server,
            player_id,
            stack,
            false,
            true,
            crate::entities::Prediction::Predicted,
        );
        return;
    }
    let ok = (1..=45).contains(&slot);
    if !ok {
        return;
    }
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        let i = slot as usize;
        if (1..=4).contains(&i) {
            p.craft_grid[i - 1] = stack.clone();
        } else {
            p.inventory.slots[i] = stack.clone();
        }
        p.inventory.dirty.insert(i);
        force_remote(&mut p.inventory.remote_slots[i], &stack);
        p.equipment_dirty = true;
    }
    if (1..=4).contains(&slot) {
        refresh_inventory_crafting_result(server, player_id);
    } else {
        broadcast_inventory(server, player_id);
    }
}

/// `ServerGamePacketListenerImpl.handleContainerClick`
/// (`ServerGamePacketListenerImpl`):
/// suppress updates, execute the click, install client predictions, resume,
/// then reconcile against those predictions (full state when the incoming id was stale).
/// Spectators get a full resend (`sendAllDataToRemote`); an invalid
/// (closed/moved-away) menu is left alone; a state-id mismatch forces a
/// full resend after the click (`broadcastFullState`).
///
/// `CraftItemEvent` gate — CraftBukkit fires it from `ResultSlot.onTake`
/// (`CraftEventFactory.callCraftEvent`, attached by the
/// `ServerGamePacketListenerImpl` patch) inside the click that
/// takes the packed result, i.e. before the grid is consumed.
///
/// [`CraftGate::Cancel`] means nothing is crafted: the grid and result stay put
/// and the container is resynced by the caller. The `result` the mode rewrote is
/// written back to the menu slot (`event.getCurrentItem` / `setCurrentItem`) —
/// but only while the menu the click started on is still open: a guest that opens
/// its own GUI inside `on-craft-item` gets nothing written into it. Masked on
/// [`EventKind::CraftItem`].
fn craft_item_gate(server: &mut beichen_state::ServerState, player_id: i32, use_open: bool, slot: i16) -> CraftGate {
    if !server.listens(beichen_state::hooks::EventKind::CraftItem) || slot < 0 {
        return CraftGate::Allow;
    }
    // Snapshot the clicked result stack (and its backing location).
    let (mut result, is_result_slot) = {
        let Some(p) = server.players().players.get(&player_id) else { return CraftGate::Allow };
        let idx = slot as usize;
        if use_open {
            let Some(m) = p.open_menu.as_ref() else { return CraftGate::Allow };
            if idx >= m.slots.len() {
                return CraftGate::Allow;
            }
            let is_result = matches!(m.slots[idx].kind, beichen_menu::SlotKind::CraftResult);
            (beichen_menu::slot_get(m, &p.inventory, idx), is_result)
        } else {
            let m = player_menu_with_grid(p);
            if idx >= m.slots.len() {
                return CraftGate::Allow;
            }
            let is_result = matches!(m.slots[idx].kind, beichen_menu::SlotKind::CraftResult);
            (beichen_menu::slot_get(&m, &p.inventory, idx), is_result)
        }
    };
    if !is_result_slot || result.is_empty() {
        return CraftGate::Allow;
    }
    // Container 0 has the implicit identity `Some((0, None))`; it is still a
    // menu identity that a craft hook can replace with its own GUI.
    let menu_identity = open_menu_identity(server, player_id);
    let mut g = server.take_game_slot();
    let allow = g
        .as_mut()
        .map(|g| g.on_craft_item(server.as_host_ops_mut(), player_id, &mut result))
        .unwrap_or(true);
    let _ = server.swap_game_slot(g);
    if !allow {
        return CraftGate::Cancel;
    }
    // `ResultSlot.onTake` writes through the menu object the click captured (`ServerGamePacketListenerImpl
    //  Java` keeps using `this.player.containerMenu`); once a handler has replaced the open menu
    // there is nothing to write: the old menu is detached and the new one is not the click's.
    if open_menu_identity(server, player_id) != menu_identity {
        return CraftGate::MenuReplaced;
    }
    // Write the mode's rewrite back (`setCurrentItem`).
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        let slot_back = mc_protocol::item::Slot(if result.is_empty() { None } else { Some(result) });
        if use_open {
            if let Some(m) = p.open_menu.as_mut() {
                m.locals[0] = slot_back;
            }
        } else {
            p.craft_result = slot_back;
        }
    }
    CraftGate::Allow
}

/// What the [`craft_item_gate`] decided for a result-slot click.
enum CraftGate {
    /// The click may proceed.
    Allow,
    /// The mode cancelled the craft: nothing is crafted, the container resyncs.
    Cancel,
    /// A guest hook replaced or closed the open menu. The remainder of the packet belongs to the old
    /// menu, which is no longer open, so the click stops here (`still_active`'s rule for the other
    /// guest dispatches).
    MenuReplaced,
}

/// A click/drag target is identified by its wire id plus the owning `GuiState` instance for
/// mode GUIs (`Gui`/`FreeGui`). A plugin team inventory is recorded in `plugin_guis` for
/// bookkeeping but isn't a mode GUI. Container 0 is the always-open player inventory.
/// `ServerPlayer.nextContainerCounter` (`ServerPlayer`) rolls at 100, so the
/// instance also distinguishes mode GUIs whose wire id was reused during a hook.
fn open_menu_identity(server: &beichen_state::ServerState, player_id: i32) -> Option<(i32, Option<u64>)> {
    let p = server.players().players.get(&player_id)?;
    match p.open_menu.as_ref() {
        Some(menu) => {
            let instance = match menu.kind {
                beichen_menu::MenuKind::Gui { .. } | beichen_menu::MenuKind::FreeGui { .. } => {
                    server.plugin_guis().get(player_id, menu.id).map(|g| g.instance)
                }
                _ => None,
            };
            Some((menu.id, instance))
        }
        None => Some((0, None)),
    }
}

/// `PrepareItemCraftEvent` gate — `CraftingMenu.slotsChanged`
/// (`CraftingMenu`): the crafting result was recomputed, so the
/// mode may rewrite it (`event.getInventory().setResult(null)` — the
/// `DiamondlessScen`/`GoldRushScen`/`BarebonesScen` preview gates). `matrix`
/// is the grid (`getMatrix()`), `result` the recomputed output. Masked on
/// [`EventKind::PrepareItemCraft`].
fn notify_prepare_item_craft(server: &mut beichen_state::ServerState, player_id: i32, use_open: bool) {
    if !server.listens(beichen_state::hooks::EventKind::PrepareItemCraft) {
        return;
    }
    let (matrix, mut result) = {
        let Some(p) = server.players().players.get(&player_id) else { return };
        if use_open {
            let Some(m) = p.open_menu.as_ref() else { return };
            if !matches!(m.kind, beichen_menu::MenuKind::Crafting { .. }) {
                return;
            }
            // `CraftingMenu`: local 0 = result, locals 1..=9 the 3x3 grid.
            let matrix: Vec<mc_protocol::item::ItemStack> = m
                .locals
                .iter()
                .skip(1)
                .take(9)
                .filter_map(|s| s.0.clone())
                .filter(|s| !s.is_empty())
                .collect();
            (matrix, m.locals[0].0.clone())
        } else {
            let matrix: Vec<mc_protocol::item::ItemStack> = p
                .craft_grid
                .iter()
                .filter_map(|s| s.0.clone())
                .filter(|s| !s.is_empty())
                .collect();
            (matrix, p.craft_result.0.clone())
        }
    };
    if matrix.is_empty() && result.is_none() {
        return;
    }
    let menu_identity = open_menu_identity(server, player_id);
    let mut g = server.take_game_slot();
    if let Some(mode) = g.as_mut() {
        mode.on_prepare_item_craft(server.as_host_ops_mut(), player_id, &matrix, &mut result);
    }
    let _ = server.swap_game_slot(g);
    // `CraftingMenu.slotChangedCraftingGrid` writes the result through the `CraftingMenu` that
    // recomputed it; a handler that opened a menu of its own left that one detached, so the rewrite
    // must not land in the replacement's local 0.
    if open_menu_identity(server, player_id) != menu_identity {
        return;
    }
    let slot_back = mc_protocol::item::Slot(result);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        if use_open {
            if let Some(m) = p.open_menu.as_mut() {
                m.locals[0] = slot_back;
            }
        } else {
            p.craft_result = slot_back;
        }
    }
}

// ---------------------------------------------------------------------------
// AnvilColors (W3.7) — `com.jeff_media.anvilcolors` (Spigot #109155)
// ---------------------------------------------------------------------------

/// `ItalicsMode` (`AnvilColors data/ItalicsMode`) — what to do with the
/// vanilla name italics (`ItemStack.getStyledHoverName` italicizes any
/// `custom_name`; a legacy color code visually clears it). The plugin also
/// documents `italics: none` (leave the transformed name alone); nothing in
/// the port selects it, so it has no variant here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Italics {
    /// `italics: force` — re-add `§o` after every replaced code.
    Force,
    /// `italics: remove` — prepend `§r` to the transformed name.
    Remove,
}

/// `plugins/AnvilColors/config.yml` (production snapshot, 2026-10-10):
/// `require-permissions: true`, `italics: force`, `level-cost: 0`,
/// `cost-per-color: false`.
const ANVILCOLORS_ITALICS: Italics = Italics::Force;
const ANVILCOLORS_LEVEL_COST: i32 = 0;
const ANVILCOLORS_COST_PER_COLOR: bool = false;

/// AnvilColors `Permissible.hasPermission` (`Formatter` with the
/// snapshot's `require-permissions: true`): the LuckPerms snapshot first —
/// its `WildcardProcessor` resolves `anvilcolors.color.*` /
/// `anvilcolors.format.*` / `anvilcolors.*` grants — else the `plugin.yml`
/// default (`default: op` on every AnvilColors node).
fn anvilcolors_perm(player: &beichen_player::Player, node: &str) -> bool {
    if let Some(v) = player.perms.as_ref().and_then(|pm| pm.has(node)) {
        return v;
    }
    player.op_level > 0
}

/// `Formatter.colorize` (`utils/Formatter`) — the raw typed name
/// with *permitted* codes translated to legacy `§` codes: `#rrggbb` hex
/// first (`replaceHexColors` — `#([0-9a-fA-F]{6})`, every match becomes
/// `ChatColor.of`'s `§x§R§R§G§G§B§B`), then `&[0-9a-fk-or]` in the `Color`
/// enum declaration order (`data/Color`, case-sensitive
/// `String.replaceFirst` literals). Unpermitted codes stay literal text.
/// Returns `(legacy string, replaced-code count)` — the count gates the
/// rewrite (`AnvilListener.onAnvilRename`).
fn anvilcolors_colorize(
    input: &str,
    italics: Italics,
    has: &dyn Fn(&str) -> bool,
) -> (String, usize) {
    let mut count = 0usize;
    // Hex pass (`Formatter.replaceHexColors`).
    let mut s = String::with_capacity(input.len());
    if has("anvilcolors.color.hex") {
        let b = input.as_bytes();
        let mut last = 0usize;
        let mut i = 0usize;
        while i + 7 <= b.len() {
            if b[i] == b'#' && (1..=6).all(|k| b[i + k].is_ascii_hexdigit()) {
                s.push_str(&input[last..i]);
                s.push_str("§x");
                for k in 1..=6 {
                    s.push('§');
                    s.push(b[i + k] as char);
                }
                if italics == Italics::Force {
                    s.push_str("§o");
                }
                count += 1;
                last = i + 7;
                i += 7;
            } else {
                i += 1;
            }
        }
        s.push_str(&input[last..]);
    } else {
        s.push_str(input);
    }
    // Color/format passes (`Color.transform` over `Color.list()`).
    for code in "0123456789abcdefklmnor".chars() {
        let node = if matches!(code, 'k' | 'l' | 'm' | 'n' | 'o' | 'r') {
            format!("anvilcolors.format.{code}")
        } else {
            format!("anvilcolors.color.{code}")
        };
        if !has(&node) {
            continue;
        }
        let needle = format!("&{code}");
        let mut repl = format!("§{code}");
        if italics == Italics::Force {
            repl.push('§');
            repl.push('o');
        }
        while let Some(at) = s.find(&needle) {
            count += 1;
            s.replace_range(at..at + needle.len(), &repl);
        }
    }
    if italics == Italics::Remove {
        s.insert_str(0, "§r");
    }
    (s, count)
}

/// One decoded legacy code (`DecodedFormat` in the Adventure parser).
enum LegacyFmt {
    Color(mc_protocol::text::TextColor),
    Obf,
    Bold,
    Strike,
    Under,
    Italic,
    Reset,
}

/// `ItemMeta.setDisplayName(String)` — the exact algorithm of Adventure's
/// `LegacyComponentSerializerImpl.deserialize` (legacySection): codes decode
/// **backwards**; a color/`reset` code splits siblings
/// (`colorIfAbsent` — an earlier code never repaints), a decoration code
/// nests the span under the code before it, and adjacent codes collapse to
/// the later one. Porting the algorithm reproduces the plugin's rendering
/// quirks exactly (e.g. `§r` swallowed when a color code follows it — the
/// open AnvilColors issue #3).
pub fn legacy_to_text(input: &str) -> mc_protocol::text::Text {
    use mc_protocol::text::{Text, TextContent};

    /// `decodeTextFormat` + `determineFormatType` (Adventure): the code char
    /// is `ch[at + 1]`; `at` points at its `§`. Codes are lowercase-only
    /// (`formats.characters.indexOf` is case-sensitive). Returns the format
    /// and the extra chars to skip (12 for the BungeeCord hex sequence
    /// `§x§R§R§G§G§B§B`, whose code lands on the LAST pair).
    fn decode(ch: &[char], at: usize) -> Option<(LegacyFmt, usize)> {
        use mc_protocol::text::TextColor;
        let code = *ch.get(at + 1)?;
        if at >= 12 && ch[at - 12] == '§' && ch[at - 11] == 'x' {
            let mut digits = String::new();
            for k in 0..6 {
                digits.push(ch[at + 1 - 2 * k]);
            }
            let digits: String = digits.chars().rev().collect();
            if let Ok(rgb) = u32::from_str_radix(&digits, 16) {
                return Some((LegacyFmt::Color(TextColor::rgb(rgb)), 12));
            }
        }
        let fmt = match code {
            '0'..='9' | 'a'..='f' => {
                let idx = code.to_digit(16).unwrap() as usize;
                let (name, rgb) = mc_protocol::text::LEGACY_COLORS[idx];
                LegacyFmt::Color(TextColor::Named(name, rgb))
            }
            'k' => LegacyFmt::Obf,
            'l' => LegacyFmt::Bold,
            'm' => LegacyFmt::Strike,
            'n' => LegacyFmt::Under,
            'o' => LegacyFmt::Italic,
            'r' => LegacyFmt::Reset,
            _ => return None,
        };
        Some((fmt, 0))
    }

    /// `applyFormat` — colors use `colorIfAbsent` and count as a reset,
    /// decorations set `State.TRUE`, `reset` only resets.
    fn apply(t: &mut Text, fmt: &LegacyFmt) -> bool {
        match fmt {
            LegacyFmt::Color(c) => {
                if t.style.color.is_none() {
                    t.style.color = Some(*c);
                }
                true
            }
            LegacyFmt::Obf => {
                t.style.obfuscated = Some(true);
                false
            }
            LegacyFmt::Bold => {
                t.style.bold = Some(true);
                false
            }
            LegacyFmt::Strike => {
                t.style.strikethrough = Some(true);
                false
            }
            LegacyFmt::Under => {
                t.style.underlined = Some(true);
                false
            }
            LegacyFmt::Italic => {
                t.style.italic = Some(true);
                false
            }
            LegacyFmt::Reset => true,
        }
    }

    let ch: Vec<char> = input.chars().collect();
    let mut at = ch
        .len()
        .checked_sub(2)
        .and_then(|from| ch[..=from].iter().rposition(|&c| c == '§'));
    if at.is_none() {
        return Text::literal(input);
    }
    let mut parts: Vec<Text> = Vec::new();
    let mut current: Option<Text> = None;
    let mut reset = false;
    let mut pos = ch.len();
    while let Some(code_at) = at {
        let scan_from = match decode(&ch, code_at) {
            Some((fmt, skip)) => {
                let from = code_at + 2;
                if from != pos {
                    if let Some(cur) = current.take() {
                        if reset {
                            parts.push(cur);
                            reset = false;
                            current = Some(Text::literal(""));
                        } else {
                            let mut wrap = Text::literal("");
                            wrap.extra.push(cur);
                            current = Some(wrap);
                        }
                    } else {
                        current = Some(Text::literal(""));
                    }
                    current.as_mut().unwrap().content =
                        TextContent::Text(ch[from..pos].iter().collect());
                } else if current.is_none() {
                    current = Some(Text::literal(""));
                }
                if !reset {
                    reset = apply(current.as_mut().unwrap(), &fmt);
                }
                pos = code_at - skip;
                pos
            }
            None => code_at, // undecodable code stays literal text
        };
        at = scan_from
            .checked_sub(1)
            .and_then(|from| ch[..=from].iter().rposition(|&c| c == '§'));
    }
    if let Some(cur) = current.take() {
        parts.push(cur);
    }
    let remaining: String = ch[..pos].iter().collect();
    if parts.len() == 1 && remaining.is_empty() {
        return parts.pop().unwrap();
    }
    let mut root = Text::literal(remaining);
    parts.reverse(); // collected back-to-front
    root.extra = parts;
    root
}

/// `AnvilListener.onAnvilRename` (`listener/AnvilListener`,
/// `PrepareAnvilEvent` HIGHEST) — the anvil result's display name is the raw
/// typed text (`AnvilMenu.createResult` writes `Component.literal(itemName)`,
/// `AnvilMenu`), so permitted `&`/`#rrggbb` codes become styled
/// `custom_name` runs and a color-using rename may add a level cost. When no
/// code was replaced the name stays exactly as typed (a literal `&c` for an
/// unpermitted player).
fn apply_anvil_colors(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, beichen_menu::MenuKind::Anvil { .. }) {
        return;
    }
    // `event.getResult()` + `meta.hasDisplayName()` (`AnvilListener`).
    let Some(result) = menu.locals[2].0.as_ref() else { return };
    let Some(mc_protocol::item::DataComponent::Component(name)) =
        result.patch.get(mc_data::components::CUSTOM_NAME)
    else {
        return;
    };
    // Java reads `meta.getDisplayName()` (the legacy serialization). The
    // rename path always writes a plain literal (`validate_anvil_name`
    // strips `§`); styled names have already been through this transform.
    let mc_protocol::text::TextContent::Text(raw) = &name.content else {
        return;
    };
    if !name.style.is_empty() || !name.extra.is_empty() {
        return;
    }
    let (colored, replaced) =
        anvilcolors_colorize(raw, ANVILCOLORS_ITALICS, &|node| anvilcolors_perm(p, node));
    if replaced == 0 {
        return; // `getReplacedColorsCount() == 0` — leave the name alone
    }
    // `level-cost` × (`cost-per-color` ? replaced codes : 1), added to the
    // menu's repair cost (`inv.setRepairCost(totalCost + getRepairCost())`).
    let cost = ANVILCOLORS_LEVEL_COST
        * if ANVILCOLORS_COST_PER_COLOR { replaced as i32 } else { 1 };
    let text = legacy_to_text(&colored);
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(menu) = p.open_menu.as_mut() else { return };
    if cost > 0 {
        menu.data[0] = menu.data[0].saturating_add(cost);
    }
    if let Some(stack) = menu.locals.get_mut(2).and_then(|s| s.0.as_mut()) {
        stack.patch.set(mc_data::components::CUSTOM_NAME,
            mc_protocol::item::DataComponent::Component(Box::new(text)),
        );
    }
}

/// `PrepareAnvilEvent` gate — `AnvilMenu.createResult` (`AnvilMenu`,
/// ) recomputes `menu.locals[2]`; the mode may rewrite it
/// (`event.setResult`). Not cancellable. Masked on
/// [`EventKind::PrepareAnvil`].
fn notify_prepare_anvil(server: &mut beichen_state::ServerState, player_id: i32) -> bool {
    let before = server
        .players()
        .players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .filter(|m| matches!(m.kind, beichen_menu::MenuKind::Anvil { .. }))
        .map(|m| (m.locals[2].0.clone(), m.data.first().copied()));
    let Some((before_result, before_cost)) = before else {
        return false;
    };
    apply_anvil_colors(server, player_id);
    if server.listens(beichen_state::hooks::EventKind::PrepareAnvil) {
        let mut result = match server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()) {
            Some(m) if matches!(m.kind, beichen_menu::MenuKind::Anvil { .. }) => m.locals[2].0.clone(),
            _ => return false,
        };
        let mut g = server.take_game_slot();
        if let Some(g) = g.as_mut() {
            g.on_prepare_anvil(server.as_host_ops_mut(), player_id, &mut result);
        }
        let _ = server.swap_game_slot(g);
        if let Some(m) = server.players_mut().players.get_mut(&player_id).and_then(|p| p.open_menu.as_mut())
            && matches!(m.kind, beichen_menu::MenuKind::Anvil { .. })
        {
            m.locals[2] = mc_protocol::item::Slot(result);
        }
    }
    server
        .players()
        .players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .filter(|m| matches!(m.kind, beichen_menu::MenuKind::Anvil { .. }))
        .is_some_and(|m| m.locals[2].0 != before_result || m.data.first().copied() != before_cost)
}

/// `handleContainerClick`'s player-state gate (`ServerGamePacketListenerImpl`, 26.3):
/// a spectator OR a dead/dying player gets `sendAllDataToRemote()` (our `broadcast_full`) before
/// `stillValid`. `ServerPlayer.die` (`ServerPlayer`) does not close `containerMenu`;
/// it only marks the client unloaded (`ServerGamePacketListenerImpl`), so the packet
/// gate must reject death on every menu. The host's `/ti view` hands a shared team inventory to a
/// LIVE spectator (`TeamInventoryScen.isHostSpectatorTeamInv` un-cancels those clicks at HIGHEST),
/// which is the sole spectator exemption.
fn click_refused_by_player_state(is_team_inventory: bool, spectator: bool, dead_or_dying: bool) -> bool {
    dead_or_dying || (!is_team_inventory && spectator)
}

/// `player.closeInventory()` from a mode GUI click: drop the server-side menu
/// and send `ClientboundContainerClosePacket` (`ServerPlayer.closeContainer`),
/// else the window stays open visually on a menu the server already dropped.
fn close_mode_gui(server: &mut beichen_state::ServerState, player_id: i32, container: i32) {
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some_and(|m| m.id == container) {
        close_open_menu_for_replace(server, player_id);
    }
}

/// The clicked slot as the plugin `InventoryClickEvent` reports it: an empty
/// slot is `None`, never `Some(ItemStack.EMPTY)`. `slot_get` returns the empty
/// stack for an empty slot, whose zero-length wire bytes the guest bridge
/// decodes back as `None` — wrapping it in `Some` made every no-op handler read
/// as a rewrite of the slot.
fn click_current_slot(
    menu: &beichen_menu::Menu,
    inv: &beichen_player::Inventory,
    slot: usize,
) -> Option<mc_protocol::item::ItemStack> {
    let stack = beichen_menu::slot_get(menu, inv, slot);
    (!stack.is_empty()).then_some(stack)
}

/// `InventoryClickEvent.player_inventory` for a raw slot: whether
/// `InventoryView.getInventory(rawSlot)` resolves to the player's own
/// inventory rather than the menu's top grid. Bukkit has no such field; Paper
/// derives `clickedInventory` from the view, and a raw slot outside the window
/// (`-999`) resolves to `null`. A menu slot carries that answer in its
/// [`beichen_menu::Backing`]: `Inv` is a player-inventory slot, `Local` is the
/// top grid. Container 0's `InventoryMenu` is always present, with slots 0..=4
/// as its crafting grid/result and 5..=45 (`armor`, main, hotbar, offhand) in
/// the player inventory.
fn click_is_player_inventory(menu: Option<&beichen_menu::Menu>, raw_slot: i16) -> bool {
    let Ok(index) = usize::try_from(raw_slot) else { return false };
    match menu {
        Some(menu) => matches!(
            menu.slots.get(index).map(|slot| slot.backing),
            Some(beichen_menu::Backing::Inv(_))
        ),
        None => (5..=45).contains(&index),
    }
}

/// Container 0's clicked stack resolves through `InventoryMenu`'s result and
/// crafting-grid slots (`InventoryMenu`),
/// not the unused `Inventory.slots[0..4]` flats; an empty one reaches the plugin
/// event as `None` ([`click_current_slot`]).
pub fn handle_container_click(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    container: i32,
    state: i32,
    slot: i16,
    button: i8,
    input: i32,
    changed: Vec<(i32, mc_protocol::item::HashedStack)>,
    carried: mc_protocol::item::HashedStack,
) {
    // `handleContainerClick` only accepts the CURRENT container id
    // (`ServerGamePacketListenerImpl`).
    // Late container-0 packets must not mutate the inactive inventory cursor.
    let Some(p) = server.players().players.get(&player_id) else { return };
    let active = p.open_menu.as_ref().map_or(0, |menu| menu.id);
    if active != container {
        return;
    }
    let use_open = container != 0;
    // Spectators cannot click ordinary containers; a LIVE spectator keeps the
    // shared team-inventory exemption. Dead/dying players cannot click any
    // container (`ServerGamePacketListenerImpl`, 26.3).
    let (is_team_inventory, is_mode_gui) = p
        .open_menu
        .as_ref()
        .map(|m| {
            (
                matches!(m.kind, beichen_menu::MenuKind::TeamInventory { .. }),
                use_open && matches!(m.kind, beichen_menu::MenuKind::Gui { .. } | beichen_menu::MenuKind::FreeGui { .. }),
            )
        })
        .unwrap_or((false, false));
    let gui_instance = is_mode_gui
        .then(|| server.plugin_guis().get(player_id, container).map(|g| g.instance))
        .flatten();
    let plugin_display = gui_instance.is_some()
        && p.open_menu.as_ref().is_some_and(|m| matches!(m.kind, beichen_menu::MenuKind::Gui { .. }));
    // A handler may replace the active menu. The remainder of this packet belongs to the old
    // instance, even if its wire container id was reused ([`open_menu_identity`]).
    let still_active = |server: &beichen_state::ServerState| open_menu_identity(server, player_id) == Some((container, gui_instance));
    let spectator = p.gamemode == beichen_player::GAMEMODE_SPECTATOR;
    let dead_or_dying = p.health <= 0.0 || p.dead;
    // A spectator on a mode GUI menu: CraftBukkit still posts the
    // `InventoryClickEvent`, pre-cancelled (`boolean cancelled =
    // this.player.isSpectator()`), so a plugin menu listener without
    // `ignoreCancelled` acts on it (UHC `MenuListeners.onCLick`: the
    // `/join` decision menu a late-joining spectator answers). Only the mode
    // hook sees it and the click engine never runs: the view resyncs unless
    // the mode closes the menu.
    if spectator && !dead_or_dying && is_mode_gui {
        let action = if slot != -999 && server.listens(beichen_state::hooks::EventKind::GuiClick) {
            let mut g = server.take_game_slot();
            let a = g
                .as_mut()
                .map(|g| g.on_gui_click(server.as_host_ops_mut(), player_id, slot as i32, input, button as i32))
                .unwrap_or(beichen_state::hooks::GuiClick::Cancel);
            let _ = server.swap_game_slot(g);
            a
        } else {
            beichen_state::hooks::GuiClick::Cancel
        };
        if !still_active(server) {
            return;
        }
        match action {
            beichen_state::hooks::GuiClick::Close => close_mode_gui(server, player_id, container),
            beichen_state::hooks::GuiClick::Cancel | beichen_state::hooks::GuiClick::Allow => {
                broadcast_open_menu_full(server, player_id)
            }
        }
        return;
    }
    if click_refused_by_player_state(is_team_inventory, spectator, dead_or_dying) {
        broadcast_full(server, player_id);
        return;
    }
    // `handleContainerClick`'s `stillValid` gate (`ServerGamePacketListenerImpl`):
    // a click on a menu that is no longer valid — the mount died, moved out of reach, crossed into
    // another level, or its block is gone — is dropped BEFORE the menu reads or writes the
    // container. An invalid menu is also refused before the plugin `InventoryClickEvent`: Paper's
    // CraftBukkit patch moves `stillValid` into the outer `if` that guards the whole body, so the
    // `Call InventoryClickEvent` block sits inside its `else`
    // (`paper-server/patches/sources/ServerGamePacketListenerImpl
    // .patch`, `handleContainerClick`). Vanilla only logs and returns; the window itself is closed by
    // the player's tick (`ServerPlayer`, `containerMenu.stillValid` → `closeContainer`,
    // mirrored by [`crate::containers::close_if_invalid`]). This gate runs before
    // [`crate::containers::refresh_open_menu`] for exactly that reason: refreshing a
    // corpse's menu would copy its live slots into the locals and a later click would hand the
    // dropped gear out a second time. Entity-backed menus (`MenuKind::MountInventory`,
    // `MenuKind::EntityChest`) need the entity store, so they go through the server glue
    // (`AbstractMountInventoryMenu.stillValid`: `!hasInventoryChanged` + container `stillValid` +
    // `mount.isAlive()` + entity reach, `AbstractMountInventoryMenu`).
    if use_open {
        let valid = {
            let Some(p) = server.players().players.get(&player_id) else { return };
            let Some(menu) = p.open_menu.as_ref() else { return };
            crate::containers::menu_still_valid(server, player_id, menu)
        };
        if !valid {
            return;
        }
    }
    // A click reads the live backing container, including writes from another
    // viewer earlier in this same tick.
    crate::containers::refresh_open_menu(server, player_id);
    // Plugin team holders read the shared team store first; the write-through below keeps it current.
    server.sync_team_inventory(player_id, true);
    let slot_max = if use_open {
        server
            .players().players
            .get(&player_id)
            .and_then(|p| p.open_menu.as_ref())
            .map(|m| m.slots.len() as i16)
            .unwrap_or(46)
    } else {
        46
    };
    if slot != -999 && !(0..slot_max).contains(&slot) {
        return;
    }
    // `fullResyncNeeded` — `boolean fullResyncNeeded = packet.stateId() !=
    // this.player.containerMenu.getStateId();`
    // (`ServerGamePacketListenerImpl`),
    // read BEFORE `clicked` and before the `InventoryClickEvent` that CraftBukkit
    // fires around it. A plugin write-back below resyncs the rewritten slot
    // itself; recomputing the flag after that write-back saw its own state-id
    // bump and sent a second full `ContainerSetContent` for the same click.
    let full_resync_needed = server.players().players.get(&player_id).map(|p| {
        let cur = if use_open { p.open_menu.as_ref().map(|m| m.state_id).unwrap_or(0) } else { p.inventory.state_id };
        state != cur
    }).unwrap_or(false);
    // `CraftItemEvent` — before the click engine consumes the packed result.
    //
    // It runs BEFORE the `InventoryClickEvent` dispatch below because Bukkit
    // posts exactly ONE event for a result-slot click and that event IS the
    // `CraftItemEvent` (`CraftItemEvent extends InventoryClickEvent`, so it
    // shares `InventoryClickEvent`'s handler list): every `ignoreCancelled =
    // true` click listener — `BarebonesScen` LOW, `ColdWeaponsScen` HIGHEST,
    // `DeathListScen` MONITOR, and the Fortune/Hastey click listeners — must
    // NOT see a click the craft gate cancelled
    // (`ServerGamePacketListenerImpl` #70: the single
    // `callEvent(event)` then `if (event.getResult() != DENY) ... clicked(…)`).
    // Dispatching the click first made those scenarios observe a click Java
    // would have hidden, and a cancelling craft gate let its message be sent
    // twice (once by the click listener, once by the craft listener).
    match craft_item_gate(server, player_id, use_open, slot) {
        CraftGate::Allow => {}
        CraftGate::Cancel => {
            broadcast_full(server, player_id);
            return;
        }
        // The mode opened a menu of its own: the rest of this click belongs to the old menu, whose
        // grid the close already returned to the inventory. The new menu was synced by its open.
        CraftGate::MenuReplaced => return,
    }
    // `InventoryClickEvent` (`GameMode::on_inventory_click` — WASM plugins
    // and scenario gear gates) with the pre-click stacks; cancel resyncs
    // (Bukkit `InventoryClickEvent` semantics).
    //
    // `plugin_rewrote` covers both rewrites: the clicked slot a guest
    // `setCurrentItem` replaced and the cursor a `setCursor` replaced. Either
    // one resyncs the client mid-click (`broadcast_full` below), so the
    // client's whole menu mirror becomes the post-rewrite state. Every
    // `changedSlots` claim was hashed by the client from its PRE-rewrite
    // simulation (it simulates the click, then hashes every slot it changed
    // plus the carried stack), so none of them — not only the clicked slot's —
    // may become a remote the tail diff trusts. A claim whose slot the click
    // engine also changed (the anvil/crafting inputs `ResultSlot.onTake`,
    // `ResultSlot`, consumes) equals
    // the live value and would otherwise hide the change, leaving the client
    // showing the stack the resync restored.
    let mut plugin_rewrote = false;
    if input != click::input::QUICK_CRAFT {
        let (mut current, mut cursor) = {
            let Some(p) = server.players().players.get(&player_id) else { return };
            let current: Option<mc_protocol::item::ItemStack> = if slot == -999 {
                None
            } else if use_open {
                match &p.open_menu {
                    Some(m) if (slot as usize) < m.slots.len() => {
                        click_current_slot(m, &p.inventory, slot as usize)
                    }
                    _ => None,
                }
            } else {
                click_current_slot(&player_menu_with_grid(p), &p.inventory, slot as usize)
            };
            (current, p.inventory.carried.0.clone())
        };
        let prev_current = current.clone();
        // `MaceEnchantNerf.onInventoryClick` (`MaceEnchantNerf`,
        // 2.3.96-B) — caps an over-limit mace on `getCurrentItem()` /
        // `getCursor()` before the click engine reads the slots. Costs one
        // `listens` mask bit test when no nerf is active and nothing when the
        // mode has no `InventoryClick` bit at all.
        if server.listens(beichen_state::hooks::EventKind::InventoryClick) {
            let mut g = server.take_game_slot();
            if let Some(mode) = g.as_mut() {
                mode.on_inventory_click_stacks(server.as_host_ops_mut(), player_id, &mut current, &mut cursor);
            }
            let _ = server.swap_game_slot(g);
        }
        let blocked_anvil_result = use_open
            && slot == 2
            && server.players().players.get(&player_id).is_some_and(|p| {
                let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
                p.open_menu.as_ref().is_some_and(|m| {
                    matches!(m.kind, beichen_menu::MenuKind::Anvil { .. })
                        && !beichen_menu::menus::slot_may_pickup_menu(m, &p.inventory, 2, p.xp_level, creative)
                })
            });
        let allowed = if !blocked_anvil_result && server.listens(beichen_state::hooks::EventKind::InventoryClick) {
            let mut g = server.take_game_slot();
            let a = g
                .as_mut()
                .map(|g| {
                    // `InventoryView.getInventory(rawSlot)`: the menu's top
                    // grid is `Backing::Local`; the player rows are
                    // `Backing::Inv`. Container 0 has no `open_menu` and uses
                    // `InventoryMenu`'s fixed raw layout.
                    let player_inventory = match (&use_open, server.players().players.get(&player_id)) {
                        (true, Some(p)) => p
                            .open_menu
                            .as_ref()
                            .is_some_and(|m| click_is_player_inventory(Some(m), slot)),
                        (false, Some(_)) => click_is_player_inventory(None, slot),
                        _ => false,
                    };
                    g.on_inventory_click_ctx(server.as_host_ops_mut(),
                        player_id,
                        slot as i32,
                        player_inventory,
                        input,
                        button,
                        &mut current,
                        &mut cursor,
                    )
                })
                .unwrap_or(true);
            let _ = server.swap_game_slot(g);
            if !still_active(server) {
                return;
            }
            a
        } else {
            true
        };
        if !allowed {
            broadcast_full(server, player_id);
            return;
        }
        // `event.setCurrentItem` / `setCursor` — the rewrite lands in the live
        // slot/cursor the click engine is about to read (Bukkit's in-place
        // `ItemStack` mutation). `current = None` clears the slot just as
        // `cursor = None` clears the cursor; changed slots resync the client.
        let mut rewritten = false;
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            if slot >= 0 && prev_current != current {
                if use_open {
                    if let Some(m) = p.open_menu.as_mut().filter(|m| (slot as usize) < m.slots.len()) {
                        let stack = current.clone().unwrap_or_else(beichen_menu::empty_stack);
                        beichen_menu::slot_set(m, &mut p.inventory, slot as usize, stack);
                        // A plugin rewrite of an open grid is one notification (`slotsChanged`), queued at the next refresh.
                        m.inputs_dirty = true;
                    }
                } else {
                    let mut menu = player_menu_with_grid(p);
                    let stack = current.clone().unwrap_or_else(beichen_menu::empty_stack);
                    beichen_menu::slot_set(&mut menu, &mut p.inventory, slot as usize, stack);
                    save_grid_to_player(p, &menu);
                }
                plugin_rewrote = true;
                rewritten = true;
            }
            if p.inventory.carried.0.as_ref() != cursor.as_ref() {
                p.inventory.carried = beichen_menu::to_slot(cursor.clone().unwrap_or_else(beichen_menu::empty_stack));
                if let Some(m) = p.open_menu.as_mut() {
                    m.carried = p.inventory.carried.clone();
                }
                plugin_rewrote = true;
                rewritten = true;
            }
        }
        if rewritten {
            broadcast_full(server, player_id);
        }
    }
    // `gui.open` is display-only, even without an answering guest. In
    // particular the outside-slot QUICK_CRAFT stages must not reach `clicked`.
    // Free GUI storage remains governed by the click/drag hooks.
    if is_mode_gui {
        if slot != -999 {
            let action = if server.listens(beichen_state::hooks::EventKind::GuiClick) {
                let mut g = server.take_game_slot();
                let a = g
                    .as_mut()
                    .map(|g| g.on_gui_click(server.as_host_ops_mut(), player_id, slot as i32, input, button as i32))
                    .unwrap_or(beichen_state::hooks::GuiClick::Cancel);
                let _ = server.swap_game_slot(g);
                a
            } else if gui_instance.is_some() && !plugin_display {
                beichen_state::hooks::GuiClick::Allow
            } else {
                beichen_state::hooks::GuiClick::Cancel
            };
            if !still_active(server) {
                return;
            }
            match action {
                beichen_state::hooks::GuiClick::Cancel => {
                    broadcast_open_menu_full(server, player_id);
                    return;
                }
                beichen_state::hooks::GuiClick::Close => {
                    close_mode_gui(server, player_id, container);
                    return;
                }
                beichen_state::hooks::GuiClick::Allow => {}
            }
        }
        if plugin_display {
            broadcast_open_menu_full(server, player_id);
            return;
        }
    }
    // Paper's drag veto runs before the distribution, while every slot and the
    // cursor still have their pre-drag values. A cancelled transaction never
    // installs the client's predicted changedSlots/carried claims.
    if input == click::input::QUICK_CRAFT && button & 3 == 2
        && server.listens(beichen_state::hooks::EventKind::InventoryDrag)
    {
        let preview = server.players().players.get(&player_id).and_then(|p| {
            let inventory_menu;
            let menu = if use_open {
                p.open_menu.as_ref()?
            } else {
                inventory_menu = player_menu_with_grid(p);
                &inventory_menu
            };
            click::preview_quickcraft(menu, &p.inventory, button)
                .map(|items| (menu.kind.clone(), menu.carried.0.clone(), items))
        });
        if let Some((kind, old_cursor, items)) = preview {
            let mut game = server.take_game_slot();
            let allowed = game.as_mut().is_none_or(|g| {
                g.on_inventory_drag(server.as_host_ops_mut(), player_id, &kind, old_cursor.as_ref(), &items)
            });
            let _ = server.swap_game_slot(game);
            if !still_active(server) {
                return;
            }
            if !allowed {
                if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                    p.inventory.qc_status = 0;
                    p.inventory.qc_slots.clear();
                    if let Some(menu) = p.open_menu.as_mut() {
                        menu.qc_status = 0;
                        menu.qc_slots.clear();
                    }
                }
                // `handleContainerClick` rejected-click path
                // (`ServerGamePacketListenerImpl`):
                // full active-container contents, original cursor and fresh state id.
                broadcast_full(server, player_id);
                return;
            }
        }
    }
    // Furnace result take detection (`FurnaceResultSlot.checkTakeAchievements`
    // — the result slot's count dropping across the click IS the take, whether
    // by plain click or shift-move).
    let furnace_before: Option<(BlockPos, i32)> = if use_open {
        server
            .players().players
            .get(&player_id)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| match m.kind {
                beichen_menu::MenuKind::Furnace { pos, .. } => {
                    Some((pos, beichen_menu::slot_item(&m.locals[2]).count))
                }
                _ => None,
            })
    } else {
        None
    };
    let mut need_close_check = false;
    // The open mount menu's two equipment locals as the click found them; the write-back promotes a
    // slot to a guaranteed drop only when the click actually wrote it.
    let mut mount_equip_before: Option<(mc_protocol::item::Slot, mc_protocol::item::Slot)> = None;
    // XP produced by the click (`AnvilMenu.onTake` cost drain, enchant table
    // cost; grindstone awards become an orb at the workstation below) + the
    // anvil-break roll the menu engine reports through the `ctx` sinks.
    let (mut xp_drain, mut xp_award) = (0i32, 0i32);
    let mut grindstone_take: Option<(beichen_state::level::LevelId, BlockPos, i32)> = None;
    let mut anvil_take_pos: Option<BlockPos> = None;
    // The cartography table whose result was taken this click, when its take sound is due.
    let mut cartography_take_at = None;
    let drops: Vec<(mc_protocol::item::ItemStack, bool)>;
    // `ResultSlot.checkTakeAchievements` / `SmithingMenu.onTake` recipe takes of this click.
    let mut crafted: Vec<(String, Vec<mc_protocol::item::ItemStack>)> = Vec::new();
    // `ItemStack.onCraftedBy` awards of this click (`Stats.ITEM_CRAFTED`,
    // `ItemStack`): (item, craftCount) per result take.
    let mut crafted_items: Vec<(String, i32)> = Vec::new();
    // `BrewingStandMenu.PotionSlot.onTake` potion takes of this click (`brewed_potion`).
    let mut potions_taken: Vec<String> = Vec::new();
    // `BundleItem` click sounds this click produced (`BundleItem`).
    let mut bundle_sounds: Vec<beichen_menu::bundle::Sound> = Vec::new();
    {
        let lid = if use_open {
            crate::containers::open_menu_level(server, player_id)
        } else {
            server.player_level(player_id)
        };
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let map_dir = &worlds.levels[0].world.dir;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        if use_open {
            // Take the menu out so ctx (&mut inv) + menu don't double-borrow p.
            let mut menu = p.open_menu.take().expect("open menu checked above");
            // `MH-102`: sync live lectern book/page before processing slot clicks so a
            // stale viewer snapshot can never duplicate a taken book or wipe a replacement.
            if let beichen_menu::MenuKind::Lectern { pos } = menu.kind {
                let (book, page) = world
                    .lectern(pos)
                    .map(|l| (l.book.clone().unwrap_or_else(beichen_menu::empty_stack), l.page))
                    .unwrap_or_else(|| (beichen_menu::empty_stack(), 0));
                if !menu.locals.is_empty() {
                    menu.locals[beichen_menu::lectern::BOOK_SLOT] = beichen_menu::to_slot(book);
                }
                if !menu.data.is_empty() {
                    menu.data[0] = page;
                }
            }
            mount_equip_before = match menu.kind {
                beichen_menu::MenuKind::MountInventory { .. } => {
                    Some((menu.locals[0].clone(), menu.locals[1].clone()))
                }
                _ => None,
            };
            let creative = p.gamemode == GAMEMODE_CREATIVE;
            let xp = p.xp_level;
            let anvil_pos = match menu.kind {
                beichen_menu::MenuKind::Anvil { pos } => Some(pos),
                _ => None,
            };
            let grindstone_pos = match menu.kind {
                beichen_menu::MenuKind::Grindstone { pos } => Some(pos),
                _ => None,
            };
            let grindstone_had_result = grindstone_pos.is_some()
                && menu.locals.get(2).and_then(|slot| slot.0.as_ref()).is_some_and(|stack| !stack.is_empty());
            let mut ctx = MenuCtx {
                inv: &mut p.inventory,
                world,
                maps: Some(&mut crate::maps::ServerMaps {
                    store: &mut core.maps,
                    dir: map_dir,
                }),
                creative,
                enchantments: &core.enchantments,
                spectator: false,
                xp_level: xp,
                xp_drain: 0,
                xp_award: 0,
                drops: Vec::new(),
                equipment_dirty: false,
                crafted: Vec::new(),
                crafted_items: Vec::new(),
                potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
            };
            // `handleContainerClick` (ServerGamePacketListenerImpl+):
            // the click runs FIRST, then the client's `changedSlots` claims
            // are installed as the menu's remotes (`setRemoteSlotUnsafe` /
            // `setRemoteCarried`), and only then does `broadcastChanges`
            // diff against them.
            menu.suppress_remote_updates();
            click::clicked(&mut ctx, &mut menu, slot, button, input);
            // A guest rewrite resynced the client mid-click (`plugin_rewrote`,
            // `broadcast_full` above): its mirror is the post-rewrite state,
            // and every claim here was predicted from the pre-rewrite one.
            if !plugin_rewrote {
                for (idx, hash) in &changed {
                    menu.set_remote_slot(*idx, hash);
                }
                menu.set_remote_carried(&carried);
            }
            menu.resume_remote_updates();
            drops = ctx.drops;
            crafted.extend(ctx.crafted);
            crafted_items.extend(ctx.crafted_items);
            potions_taken.extend(ctx.potions_taken);
            bundle_sounds.extend(ctx.bundle_sounds);
            xp_drain += ctx.xp_drain;
            let click_xp_award = ctx.xp_award;
            // Non-grindstone clicks keep their existing direct XP path. A
            // grindstone take is decided below from the result slot, so 0-XP
            // takes still play the use effect and failed moves play nothing.
            if grindstone_pos.is_none() && click_xp_award > 0 {
                xp_award += click_xp_award;
            }
            // `CartographyTableMenu.resultSlot.onTake` (`CartographyTableMenu`): the take
            // sound at the table, once per game tick per menu (`lastSoundTime`).
            if std::mem::take(&mut menu.cartography_take_pending) {
                if let beichen_menu::MenuKind::Cartography { pos } = menu.kind {
                    let now = worlds.levels[lid.0 as usize].world_ticks.game_time();
                    if menu.cartography_sound_time != now {
                        menu.cartography_sound_time = now;
                        cartography_take_at = Some((lid, pos));
                    }
                }
            }
            // An anvil result take happened when the XP drain sink fired:
            // capture the pos for the break roll even though `on_take`
            // already zeroed `data[0]`.
            if ctx.xp_drain > 0 {
                anvil_take_pos = anvil_pos;
            }
            if ctx.equipment_dirty {
                p.equipment_dirty = true;
            }
            let mut ctx2 = MenuCtx {
                inv: &mut p.inventory,
                world,
                maps: Some(&mut crate::maps::ServerMaps {
                    store: &mut core.maps,
                    dir: map_dir,
                }),
                creative,
                enchantments: &core.enchantments,
                spectator: false,
                xp_level: xp,
                xp_drain: 0,
                xp_award: 0,
                drops: Vec::new(),
                equipment_dirty: false,
                crafted: Vec::new(),
                crafted_items: Vec::new(),
                potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
            };
            beichen_menu::menus::slots_changed(&mut ctx2, &mut menu);
            // `CraftingMenu`: the slot-0 packets go out during the
            // click, in order, BEFORE the `broadcastChanges` diff below.
            flush_open_result_sends(p, &mut menu);
            // `GrindstoneMenu.onTake` runs on every successful result take:
            // the result goes from present to cleared after `slots_changed`
            // recomputes from the consumed inputs. A failed quick move leaves
            // the recomputed result present, so it leaks no feedback.
            if let Some(pos) = grindstone_pos {
                let result_cleared = menu
                    .locals
                    .get(2)
                    .and_then(|slot| slot.0.as_ref())
                    .is_none_or(|stack| stack.is_empty());
                if grindstone_had_result && result_cleared {
                    grindstone_take = Some((lid, pos, click_xp_award));
                }
            }
            need_close_check = {
                let eye = beichen_combat::interaction_range::eye_position(p.pos, p.pose);
                let block_range = p.attributes.value_now("block_interaction_range");
                !beichen_menu::menus::still_valid(&menu, world, eye, block_range)
            };
            // The client has ONE cursor: mirror the open menu's carried into
            // `inventory.carried` (vanilla `ServerPlayer.containerMenu.carried`
            // is the single source). Without this, the next container-0
            // `sync_inventory` (`Server::player_tick`) sends its stale empty
            // cursor and clobbers the client's cursor after an open-menu
            // pickup of an inventory-backed slot (`broadcastChanges` only
            // covers the menu's own container id).
            p.inventory.carried = menu.carried.clone();
            p.open_menu = Some(menu);
        } else {
            // Container 0: transient inventory menu, but the 2x2 grid +
            // result persist on the player across clicks.
            let mut menu = player_menu_with_grid(p);
            let creative = p.gamemode == GAMEMODE_CREATIVE;
            let xp = p.xp_level;
            let mut ctx = MenuCtx {
                inv: &mut p.inventory,
                world,
                maps: Some(&mut crate::maps::ServerMaps {
                    store: &mut core.maps,
                    dir: map_dir,
                }),
                creative,
                enchantments: &core.enchantments,
                spectator: false,
                xp_level: xp,
                xp_drain: 0,
                xp_award: 0,
                drops: Vec::new(),
                equipment_dirty: false,
                crafted: Vec::new(),
                crafted_items: Vec::new(),
                potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
            };
            // Same click-then-claims order as open menus (and vanilla).
            menu.suppress_remote_updates();
            click::clicked(&mut ctx, &mut menu, slot, button, input);
            // A guest rewrite resynced the client mid-click (`plugin_rewrote`,
            // `broadcast_full` above): its mirror is the post-rewrite state,
            // and every claim here was predicted from the pre-rewrite one.
            if !plugin_rewrote {
                for (idx, hash) in &changed {
                    menu.set_remote_slot(*idx, hash);
                }
                menu.set_remote_carried(&carried);
            }
            menu.resume_remote_updates();
            drops = ctx.drops;
            crafted.extend(ctx.crafted);
            crafted_items.extend(ctx.crafted_items);
            potions_taken.extend(ctx.potions_taken);
            bundle_sounds.extend(ctx.bundle_sounds);
            // Container 0 never drains XP (craft only): sinks stay zero by
            // construction, but accumulate symmetrically anyway.
            xp_drain += ctx.xp_drain;
            xp_award += ctx.xp_award;
            if ctx.equipment_dirty {
                p.equipment_dirty = true;
            }
            save_grid_to_player(p, &menu);
            // Recompute craft result (needs &mut menu + &mut inv).
            let mut ctx2 = MenuCtx {
                inv: &mut p.inventory,
                world,
                maps: Some(&mut crate::maps::ServerMaps {
                    store: &mut core.maps,
                    dir: map_dir,
                }),
                creative,
                enchantments: &core.enchantments,
                spectator: false,
                xp_level: xp,
                xp_drain: 0,
                xp_award: 0,
                drops: Vec::new(),
                equipment_dirty: false,
                crafted: Vec::new(),
                crafted_items: Vec::new(),
                potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
            };
            beichen_menu::menus::slots_changed(&mut ctx2, &mut menu);
            // `CraftingMenu` for the persisted 2x2 grid: send each
            // recomputed result explicitly and force the result's remote
            // (`menu.setRemoteSlot(0, result)`) before the `broadcast_inventory` diff.
            flush_inventory_result_sends(p, &mut menu);
            // Vanilla runs that send INSIDE `clicked` and installs the client's
            // `changedSlots` claims after it (`ServerGamePacketListenerImpl
            // `setRemoteSlot` is never suppressed,
            // `AbstractContainerMenu`), so a claim on the result slot
            // overrides the remote the send just forced. Taking a result, the client
            // claims slot 0 EMPTY while the refill put the next result there, and
            // `broadcastChanges` sends slot 0 a second time: the `crafting`
            // packet_diff scenario's `take-result` (vanilla 3 `set_slot`, ours was 2).
            // A guest rewrite already resynced the client from the post-rewrite
            // world; installing a claim here would tell the tail diff the
            // client holds a value that resync replaced.
            if !plugin_rewrote {
                for (idx, hash) in &changed {
                    if *idx == 0 {
                        menu.set_remote_slot(0, hash);
                    }
                }
            }
            save_grid_to_player(p, &menu);
            // slots_changed never drops: ignore ctx2.drops.
            // Sync grid-carried back (click engine owns menu.carried).
            p.inventory.carried = menu.carried.clone();
        }
    }
    // `Player.triggerRecipeCrafted` (`Player`, `ServerPlayer`) for
    // every result take this click produced.
    // `ItemStack.onCraftedBy`: `awardStat(ITEM_CRAFTED.get(item),
    // craftCount)` for every result take of this click.
    for (item, count) in &crafted_items {
        crate::statistics::award_item_crafted(server, player_id, item, *count);
    }
    for (recipe, ingredients) in &crafted {
        crate::advancements::recipe_crafted(server, player_id, recipe, ingredients);
        // `RecipeCraftingHolder.awardUsedRecipes` (`RecipeCraftingHolder`):
        // crafting a non-special recipe also unlocks it
        // (`player.awardRecipes(Collections.singleton(recipeUsed))`).
        if !crate::advancements::is_special_recipe(recipe)
            && !crate::advancements::knows_recipe(server, player_id, recipe)
        {
            let id = recipe.clone();
            crate::advancements::unlock_recipes(server, player_id, std::slice::from_ref(&id), true);
        }
    }
    // `BrewingStandMenu.PotionSlot.onTake` → `BREWED_POTION` (`BrewingStandMenu`) for
    // every potion this click took out of the stand.
    for potion in &potions_taken {
        crate::advancements::brewed_potion(server, player_id, potion);
    }
    // The bundle click sounds, at the clicking player (`SoundSource.PLAYERS`).
    for sound in bundle_sounds {
        crate::items::play_bundle_sound(server, player_id, sound);
    }
    if use_open {
        crate::brewing::flush_open(server, player_id);
        crate::furnace::flush_open(server, player_id);
        crate::containers::flush_ender_chest(server, player_id);
        crate::containers::flush_shulker(server, player_id);
        crate::containers::flush_item_block(server, player_id);
        crate::containers::flush_chest(server, player_id);
        crate::lectern::flush_open(server, player_id);
        if let Some(open) = server.players().players.get(&player_id).and_then(|p| p.open_menu.clone()) {
            crate::containers::pulse_menu_containers(server, player_id, &open);
        }
        // `MerchantResultSlot.onTake` / `notifyTradeUpdated`: the click
        // recorded its ordered merchant events (`MerchantEvent`); apply them
        // to the trader in order (`merchant::apply_menu_events`).
        server.merchant_apply_menu_events( player_id);
        crate::vehicle::interact::flush_entity_chest(server, player_id);
        crate::vehicle::interact::flush_mount_inventory(server, player_id, mount_equip_before);
        // The click may have changed this player's own storage (inv-backed menu slots or
        // `flush_ender_chest`); the ender and inventory notifiers report it next tick.
        notify_gui_click_applied(server, player_id);
    }
    if let Some((pos, before)) = furnace_before {
        let after = server
            .players().players
            .get(&player_id)
            .and_then(|p| p.open_menu.as_ref())
            .map(|m| beichen_menu::slot_item(&m.locals[2]).count)
            .unwrap_or(0);
        if after < before {
            // `FurnaceResultSlot.checkTakeAchievements` →
            // `awardUsedRecipesAndPopExperience` (`AbstractFurnaceBlockEntity
            //  Java`): the recipes first (awardRecipes +
            // recipe_crafted per recipe), then the XP pop.
            crate::furnace::award_taken_recipes(server, player_id, pos);
            crate::furnace::award_taken_xp(server, player_id, pos);
        }
    }
    // `PrepareAnvilEvent` — the anvil result was just recomputed by
    // `slots_changed` (`AnvilMenu.createResult`).
    notify_prepare_anvil(server, player_id);
    for (stack, thrown_from_hand) in drops {
        crate::entities::drop_item_from_player(
            server,
            player_id,
            stack,
            false,
            thrown_from_hand,
            crate::entities::Prediction::Predicted,
        );
    }
    // `AnvilMenu.onTake` tail (`giveExperienceLevels(-cost)` + the 12%
    // damage roll with `levelEvent(1030)` always, `1029` when destroyed):
    // XP first so a destroyed anvil still charges, then the block write.
    if xp_drain > 0 || xp_award > 0 {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            if xp_drain > 0 && p.gamemode != beichen_player::GAMEMODE_CREATIVE {
                // (Player).
                beichen_combat::health::give_experience_levels(p, -xp_drain);
                p.xp_dirty = true;
            }
            if xp_award > 0 {
                beichen_combat::health::give_experience_points(p, xp_award);
            }
            p.sync_xp();
        }
    }
    if let Some((lid, pos, award)) = grindstone_take {
        // `GrindstoneMenu.onTake`: `level.levelEvent(LevelEvent.SOUND_GRINDSTONE_USE, pos, 0)`
        // for every successful result take, then `ExperienceOrb.award` only
        // when the enchantment min-cost calculation yields a positive award.
        server.broadcast_level_event_at(lid, 1042, pos, 0);
        if award > 0 {
            crate::entities::spawn_experience_orb(server, lid, crate::entities::block_center(pos), award);
        }
    }
    if let Some((lid, pos)) = cartography_take_at {
        // `level.playSound(null, pos, UI_CARTOGRAPHY_TABLE_TAKE_RESULT, BLOCKS, 1.0F, 1.0F)`
        // (`CartographyTableMenu`): broadcast at the table's centre.
        crate::entities::broadcast_sound(
            server,
            lid,
            "minecraft:ui.cartography_table.take_result",
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
    }
    if let Some(pos) = anvil_take_pos {
        damage_anvil_on_take(server, player_id, pos);
        // A destroyed anvil invalidates the menu — close like vanilla
        // (`stillValid` fails on the missing anvil block). The client must
        // be told: `ServerPlayer.closeContainer` sends `ContainerClose`
        // before `doCloseContainer`.
        let still = server
            .players().players
            .get(&player_id)
            .and_then(|p| p.open_menu.as_ref())
            .is_some_and(|m| crate::containers::menu_still_valid(server, player_id, m));
        if !still {
            let id = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id).unwrap_or(container);
            handle_container_close(server, player_id, container);
            if let Some(p) = server.players().players.get(&player_id) {
                use beichen_player::conn::ConnExt;
                use mc_protocol::packets::play_clientbound_world as wp2;
                p.conn.send(wp2::ContainerClose::ID, &wp2::ContainerClose { container_id: id });
            }
            return;
        }
    }
    // Plugin team holder: accepted contents go to the shared team store before another viewer can click.
    if use_open {
        server.sync_team_inventory(player_id, false);
    }
    if need_close_check {
        // Menu became invalid (e.g. block broken) — close it server-side.
        let id = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id).unwrap_or(container);
        handle_container_close(server, player_id, container);
        if let Some(p) = server.players().players.get(&player_id) {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_world as wp2;
            p.conn.send(wp2::ContainerClose::ID, &wp2::ContainerClose { container_id: id });
        }
        return;
    }
    if full_resync_needed {
        broadcast_full(server, player_id);
    } else if use_open {
        broadcast_open_menu(server, player_id);
    } else {
        broadcast_inventory(server, player_id);
    }
    // `CraftingMenu.slotsChanged` → `PrepareItemCraftEvent`: the result slot
    // is recomputed on every grid change, so the mode gets its say before the
    // client sees it.
    notify_prepare_item_craft(server, player_id, use_open);
    // Paper `ServerGamePacketListenerImpl` #71
    // (`handleContainerClick`, after the accepted click's
    // `broadcastChanges`): force the equipment/attribute refresh when
    // `GlobalConfiguration.unsupportedSettings.updateEquipmentOnPlayerActions`
    // is on (the offhand/held slots can change via menu clicks; the
    // synchronizer does not cover them). Vanilla has no hook.
    if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
        beichen_combat::health::detect_equipment_updates(server, player_id);
    }
}
/// `ServerPlayer.doCloseContainer` — flush chest contents, return combiner
/// inputs to the player inventory (`ItemCombinerMenu.removed` →
/// `clearContainer` → `dropOrPlaceInInventory`, ItemCombinerMenu),
/// drop carried, reset to container 0.
pub fn handle_container_close(server: &mut beichen_state::ServerState, player_id: i32, container: i32) {
    // Container 0 has no server-side open menu (`open_menu` is None), but
    // its 2x2 craft grid persists on the player. Vanilla's
    // `InventoryMenu.removed` (InventoryMenu) returns the grid
    // contents to the inventory on close — without this the grid items sit
    // in `craft_grid` unsynced forever and read as "eaten".
    if container == 0 && server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_none() {
        // `InventoryMenu.removed` invokes `super.removed` BEFORE clearing its
        // crafting grid. Cursor-only closes must take this path too.
        let (carried, grid) = {
            let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
            let carried = p.inventory.carried.0.take();
            let grid: Vec<_> = p.craft_grid.iter_mut().filter_map(|s| s.0.take()).collect();
            p.craft_result = Slot(None);
            (carried, grid)
        };
        for stack in carried.into_iter().chain(grid) {
            if !stack.is_empty() {
                drop_or_place_in_inventory(server, player_id, stack);
            }
        }
        restore_bedrock_virtual_gui_blocks(server, player_id);
        broadcast_inventory(server, player_id);
        return;
    }
    let mut menu = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        match p.open_menu.take() {
            Some(m) => m,
            None => return,
        }
    };
    if menu.id != container {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.open_menu = Some(menu);
        }
        return;
    }
    restore_bedrock_virtual_gui_blocks(server, player_id);
    let owner = server.plugin_guis_mut().close(player_id, &menu);
    let mut game = server.take_game_slot();
    if let Some(mode) = game.as_mut() {
        mode.on_menu_close_owned(server.as_host_ops_mut(), player_id, &menu, owner);
    }
    let _ = server.swap_game_slot(game);
    // Shared storage is written through after every click. A close must NOT
    // write its cached view over a hopper/other viewer's more recent mutation
    // (the team store's write-through lives in `handle_container_click` and
    // `gui.set-item`; `GuiState::close` writes nothing for the same reason).
    // `ChestMenu.removed` (`ChestMenu`)
    // only removes the cursor and calls stopOpen.
    if menu.block_entities_valid(&server.level(crate::containers::open_menu_level(server, player_id)).world) {
        crate::containers::pulse_menu_containers(server, player_id, &menu);
    }
    if let beichen_menu::MenuKind::Merchant { entity_id: _ } = menu.kind {
        // 26.3 deleted `Villager.stopTrading`'s `resetSpecialPrices`
        // override (`Villager` has no `stopTrading` any more; the base
        // `AbstractVillager.stopTrading` only clears the trading player,
        // `AbstractVillager`), so closing the screen no longer
        // wipes the reputation/hero discounts. They are recomputed from zero
        // at the START of the next `updateSpecialPrices`
        // (`Villager`).
    }
    // `AbstractContainerMenu.removed` → `stopOpen` side effects (barrel `open`
    // state, shulker animation, ender-chest events).
    crate::containers::on_menu_closed(server, player_id, &menu);
    // `AbstractContainerMenu.removed` returns the cursor before the subclass
    // clears input slots (`AbstractContainerMenu`).
    let carried = menu.carried.0.take();
    menu.carried = Slot(None);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.inventory.carried = Slot(None);
    }
    if let Some(stack) = carried {
        if !stack.is_empty() {
            drop_or_place_in_inventory(server, player_id, stack);
        }
    }
    return_menu_inputs_inner(server, player_id, &menu);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        transfer_state_to_inventory(p, &menu);
    }
    broadcast_inventory(server, player_id);
}

/// `ServerPlayer.doCloseContainer` → `inventoryMenu.transferState(containerMenu)`
/// (`ServerPlayer`; `AbstractContainerMenu.transferState`,
/// ): the player-inventory remotes take over the CLOSED menu's
/// remotes for the slots both menus share (`slot.container` + `containerSlot`
/// matched). While a window is open only it is broadcast (`ServerPlayer`),
/// so container 0's own remotes are stale for every flat that window synced;
/// without the transfer the closing `broadcast_inventory` diffed container 0
/// against remotes the window's clicks never updated and re-sent a `set_slot`
/// the client already had — the `extra (ours only): set_slot` row packet_diff
/// `chest` reported after every other divergence was fixed.
///
/// The client has a single cursor shared across screens: while `menu` was open,
/// `menu.remote_carried` tracked what the client believes sits on the cursor.
/// Carrying it back onto `p.inventory.remote_carried` lets the closing
/// `broadcast_inventory` emit `SetCursorItem(Empty)` whenever a carried stack
/// was cleared on close, while staying silent when the cursor was already empty.
fn transfer_state_to_inventory(p: &mut beichen_player::Player, menu: &Menu) {
    for (i, desc) in menu.slots.iter().enumerate() {
        if let beichen_menu::Backing::Inv(flat) = desc.backing {
            if let Some(dst) = p.inventory.remote_slots.get_mut(flat) {
                *dst = menu.remote_slots.get(i).cloned().unwrap_or_default();
            }
        }
    }
    p.inventory.remote_carried = menu.remote_carried.clone();
}

/// `Player.getInventory().placeItemBackInInventory(stack)` — add to the
/// player inventory, dropping the overflow at the player. Shared by
/// `AbstractContainerMenu.dropOrPlaceInInventory`
/// (`AbstractContainerMenu`) and `clearContainer`.
fn return_item_to_inventory(server: &mut beichen_state::ServerState, player_id: i32, stack: mc_protocol::item::ItemStack) {
    let left = server.players_mut().players.get_mut(&player_id).and_then(|p| {
        let conn = &p.conn;
        p.inventory.place_back(stack, |flat, contents| {
            use mc_protocol::packets::play_clientbound_world as wp;
            let slot = match flat {
                36..=44 => flat - 36,
                45 => 40,
                _ => flat,
            };
            conn.send(wp::SetPlayerInventory::ID, &wp::SetPlayerInventory {
                slot: slot as i32, contents: contents.clone(),
            });
        })
    });
    if let Some(left) = left {
        crate::entities::drop_item_from_player(
            server,
            player_id,
            left,
            false,
            false,
            crate::entities::Prediction::ServerOnly,
        );
    }
}

/// `ServerPlayer.openMenu` → `closeContainer` (`ServerPlayer`): a menu open when another one opens closes
/// first, and the client gets `ContainerClose` for the old window before the new `OpenScreen`. The close writes the old
/// menu back (`doCloseContainer` → `removed`): its cursor and input slots return to the inventory.
pub fn close_open_menu_for_replace(server: &mut beichen_state::ServerState, player_id: i32) {
    use beichen_player::conn::ConnExt;
    use mc_protocol::packets::play_clientbound_world as wp;
    let level = server.player_level(player_id);
    let Some((container, is_bedrock, container_type)) = server.players().players.get(&player_id).and_then(|p| {
        p.open_menu.as_ref().map(|menu| {
            let is_br = p.conn.is_bedrock();
            let ctype = if is_br {
                bedrock_container_type_for_menu(server, level, menu)
            } else {
                0
            };
            (menu.id, is_br, ctype)
        })
    }) else {
        return;
    };
    if let Some(p) = server.players().players.get(&player_id) {
        if is_bedrock {
            p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::CloseContainer(
                beichen_net::BedrockContainerCloseSpec {
                    window_id: container as u8,
                    container_type,
                    server_initiated: true,
                },
            ));
        } else {
            p.conn.send(wp::ContainerClose::ID, &wp::ContainerClose { container_id: container });
        }
    }
    handle_container_close(server, player_id, container);
}

/// The inventory cursor when no menu is open. `remove_player_menus` leaves the cursor on the player only while a menu is
/// open (`has_open`), so before a new menu opens it goes back into the inventory; overflow drops as
/// `dropOrPlaceInInventory` does. Otherwise the new screen does not show it and a later close wipes it.
pub fn return_cursor_to_inventory(server: &mut beichen_state::ServerState, player_id: i32) {
    let carried = server.players_mut().players.get_mut(&player_id).and_then(|p| p.inventory.carried.0.take());
    if let Some(stack) = carried.filter(|s| !s.is_empty()) {
        return_item_to_inventory(server, player_id, stack);
    }
}

fn return_menu_inputs_inner(server: &mut beichen_state::ServerState, player_id: i32, menu: &beichen_menu::Menu) {
    // `removed` → `clearContainer` returns the INPUT slots only — the result
    // slot is virtual. For the crafting table that is the grid `1..10`
    // (`CraftingMenu.removed` → `clearContainer(craftSlots)`,
    // CraftingMenu): returning `locals[0]` would dupe the
    // displayed result into the inventory.
    // `BeaconMenu.removed` (`BeaconMenu`) drops the payment slot
    // at the player (`player.drop`), it does not `clearContainer` it into
    // the inventory.
    if matches!(menu.kind, beichen_menu::MenuKind::Beacon { .. }) {
        if let Some(stack) = menu.locals.first().and_then(|s| s.0.clone()) {
            if !stack.is_empty() {
                crate::entities::drop_item_from_player(
                    server,
                    player_id,
                    stack,
                    false,
                    false,
                    crate::entities::Prediction::ServerOnly,
                );
            }
        }
        return;
    }
    let (start, n) = match menu.kind {
        beichen_menu::MenuKind::Anvil { .. } | beichen_menu::MenuKind::Grindstone { .. } => (0, 2),
        beichen_menu::MenuKind::Smithing { .. } => (0, 3),
        beichen_menu::MenuKind::Enchant { .. } => (0, 2),
        beichen_menu::MenuKind::Crafting { .. } => (1, 10),
        // `StonecutterMenu.removed` clears its input container;
        // `LoomMenu.removed` clears banner/dye/pattern;
        // `CartographyTableMenu.removed` clears map/additional.
        beichen_menu::MenuKind::Stonecutter { .. } => (0, 1),
        beichen_menu::MenuKind::Loom { .. } => (0, 3),
        beichen_menu::MenuKind::Cartography { .. } => (0, 2),
        // `MerchantMenu.removed` returns the payment slots
        // (`MerchantMenu`).
        beichen_menu::MenuKind::Merchant { .. } => (0, 2),
        _ => (0, 0),
    };
    for i in start..n {
        let stack = menu.locals.get(i).and_then(|s| s.0.clone()).unwrap_or_else(beichen_menu::empty_stack);
        if stack.is_empty() {
            continue;
        }
        // `clearContainer` → `dropOrPlaceInInventory` (`AbstractContainerMenu
        //  Java`, Paper #9): a dead or disconnected player drops the
        // input as an item entity, a live one gets it back in the inventory.
        drop_or_place_in_inventory(server, player_id, stack);
    }
}

/// `AbstractContainerMenu.dropOrPlaceInInventory` (`AbstractContainerMenu`), with
/// Paper's removal test (PR #13002, `AbstractContainerMenu`): `!player.isAlive()` in
/// place of `isRemoved()`. The player drops `stack` when removed while not alive, or when
/// disconnected; otherwise it goes back into the inventory. Rust has no `RemovalReason`: a
/// dimension change never sets `dead`, so the `CHANGED_DIMENSION` exemption holds without a check.
fn drop_or_place_in_inventory(server: &mut beichen_state::ServerState, player_id: i32, stack: mc_protocol::item::ItemStack) {
    // A missing player counts as both removed and disconnected, so the stack drops (`unwrap_or(true)`).
    let (removed_not_changing_dimension, has_disconnected) = match server.players().players.get(&player_id) {
        Some(p) => (p.dead, p.disconnected),
        None => (true, true),
    };
    if removed_not_changing_dimension || has_disconnected {
        crate::entities::drop_item_from_player(
            server,
            player_id,
            stack,
            false,
            false,
            crate::entities::Prediction::ServerOnly,
        );
    } else {
        return_item_to_inventory(server, player_id, stack);
    }
}

/// `Player.remove` (`Player`), run for every removal (death respawn, dimension change, disconnect):
/// `inventoryMenu.removed` (`InventoryMenu`: the cursor via `AbstractContainerMenu.removed`, then
/// `clearContainer(craftSlots)`), then `doCloseContainer` for an open menu. Each stack goes through
/// `dropOrPlaceInInventory` (`AbstractContainerMenu`): a dead or disconnected player drops it, anyone else
/// gets it back in the inventory. No `ContainerClose` packet goes out.
pub fn remove_player_menus(server: &mut beichen_state::ServerState, player_id: i32) {
    let has_open = server.players().players.get(&player_id).is_some_and(|p| p.open_menu.is_some());
    let (carried, grid) = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        // With a container open the cursor belongs to that menu (closed below).
        let carried = if has_open { None } else { p.inventory.carried.0.take() };
        let grid: Vec<_> = p.craft_grid.iter_mut().filter_map(|s| s.0.take()).collect();
        p.craft_result = Slot(None);
        (carried, grid)
    };
    for stack in carried.into_iter().chain(grid) {
        if !stack.is_empty() {
            drop_or_place_in_inventory(server, player_id, stack);
        }
    }
    if let Some(id) = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id) {
        handle_container_close(server, player_id, id);
    }
    restore_bedrock_virtual_gui_blocks(server, player_id);
}

/// `AnvilMenu.onTake` anvil-damage tail (AnvilMenu): 12% roll
/// (survival only) degrades anvil → chipped → damaged → destroyed (facing
/// preserved, `UPDATE_ALL`); destroyed plays `levelEvent(1029)`, otherwise
/// `levelEvent(1030)` (`block.anvil.use` vs `block.anvil.destroy`).
pub fn damage_anvil_on_take(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let level = server.player_level(player_id);
    let creative = server.players().players.get(&player_id).map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE).unwrap_or(false);
    if creative {
        server.broadcast_level_event_at(level, 1030, pos, 0);
        return;
    }
    if server.game_rng().next_f32() >= 0.12 {
        server.broadcast_level_event_at(level, 1030, pos, 0);
        return;
    }
    let cur = server.level(level).world.block_state(pos);
    let name = cur.block().name();
    let next: Option<&str> = match name {
        "minecraft:anvil" => Some("minecraft:chipped_anvil"),
        "minecraft:chipped_anvil" => Some("minecraft:damaged_anvil"),
        _ => None,
    };
    match next {
        Some(n) => {
            let facing = cur.property("facing").unwrap_or("north");
            let mut st = mc_data::block::Block::from_name(n).map(|b| b.default_state()).unwrap_or(cur);
            if let Some(s2) = st.with_property("facing", facing) {
                st = s2;
            }
            server.set_block(level, pos, st, beichen_world::update::flags::UPDATE_ALL);
            server.broadcast_level_event_at(level, 1030, pos, 0);
        }
        None => {
            server.set_block(level, pos, mc_data::block::BlockState::AIR, beichen_world::update::flags::UPDATE_ALL);
            server.broadcast_level_event_at(level, 1029, pos, 0);
        }
    }
}

/// `ServerGamePacketListenerImpl.handleContainerButtonClick`:
/// container-id match + non-spectator + `stillValid`, then
/// `clickMenuButton` (enchant table) + `broadcastChanges` on accept.
pub fn handle_container_button(server: &mut beichen_state::ServerState, player_id: i32, container: i32, button: i32) {
    if server.players().players.get(&player_id).map(|p| p.gamemode) == Some(beichen_player::GAMEMODE_SPECTATOR) {
        return;
    }
    let id_ok = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id == container).unwrap_or(false);
    if !id_ok {
        return;
    }
    let valid = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .is_some_and(|m| crate::containers::menu_still_valid(server, player_id, m));
    if !valid {
        return;
    }
    // `LecternMenu.clickMenuButton` (`LecternMenu`): page buttons and take-book run on the
    // server (the take needs the gamemode and the inventory), then the menu is flushed to the lectern.
    if matches!(server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| &m.kind), Some(beichen_menu::MenuKind::Lectern { .. })) {
        crate::lectern::click_button(server, player_id, button);
        broadcast_open_menu(server, player_id);
        return;
    }
    // Stonecutter / loom recipe+pattern selection (`clickMenuButton`,
    // `ServerGamePacketListenerImpl.handleContainerButtonClick` → the menu's
    // `clickMenuButton`).
    let selection = {
        let lid = crate::containers::open_menu_level(server, player_id);
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let map_dir = &worlds.levels[0].world.dir;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        let Some(menu) = p.open_menu.as_mut() else { return };
        let creative = p.gamemode == GAMEMODE_CREATIVE;
        let xp = p.xp_level;
        let mut ctx = MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: Some(&mut crate::maps::ServerMaps {
                store: &mut core.maps,
                dir: map_dir,
            }),
            creative,
            enchantments: &core.enchantments,
            spectator: false,
            xp_level: xp,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
        };
        match menu.kind {
            beichen_menu::MenuKind::Stonecutter { .. } => {
                beichen_menu::menus::stonecutter_click_button(&mut ctx, menu, button)
            }
            beichen_menu::MenuKind::Loom { .. } => {
                beichen_menu::menus::loom_click_button(&mut ctx, menu, button)
            }
            _ => false,
        }
    };
    if selection {
        broadcast_open_menu(server, player_id);
        return;
    }
    // `EnchantItemEvent` (`EnchantmentMenu`, Paper patch #4) — the
    // guard chain + `getEnchantmentList` run first (`enchant_offers`), then
    // the event, then the application with the (possibly rewritten) list.
    let offers = {
        let lid = crate::containers::open_menu_level(server, player_id);
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let map_dir = &worlds.levels[0].world.dir;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        let Some(menu) = p.open_menu.as_mut() else { return };
        if !matches!(menu.kind, beichen_menu::MenuKind::Enchant { .. }) {
            return;
        }
        let creative = p.gamemode == GAMEMODE_CREATIVE;
        let xp = p.xp_level;
        let ctx = MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: Some(&mut crate::maps::ServerMaps {
                store: &mut core.maps,
                dir: map_dir,
            }),
            creative,
            enchantments: &core.enchantments,
            spectator: false,
            xp_level: xp,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
        };
        beichen_menu::menus::enchant_offers(&ctx, menu, button).map(|list| {
            (
                menu.data.get(button as usize).copied().unwrap_or(0),
                list,
            )
        })
    };
    let (level_cost, mut list) = match offers {
        Some((level_cost, list)) => (level_cost, list),
        None => return,
    };
    let table_pos = {
        let lid = crate::containers::open_menu_level(server, player_id);
        let _ = lid;
        server
            .players().players
            .get(&player_id)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| match m.kind {
                beichen_menu::MenuKind::Enchant { pos } => Some(pos),
                _ => None,
            })
            .unwrap_or(mc_data::math::BlockPos { x: 0, y: 0, z: 0 })
    };
    if server.listens(beichen_state::hooks::EventKind::EnchantItem) {
        let mut offers: Vec<beichen_state::hooks::EnchantOffer> = list
            .iter()
            .map(|(id, level)| beichen_state::hooks::EnchantOffer {
                id: *id,
                name: beichen_menu::enchant::enchantment_name(*id).unwrap_or_default(),
                level: *level,
            })
            .collect();
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_enchant_item(server.as_host_ops_mut(), player_id, table_pos, level_cost as i32, button as i32, &mut offers))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return;
        }
        list = offers.into_iter().map(|o| (o.id, o.level)).collect();
    }
    let cost = {
        let lid = crate::containers::open_menu_level(server, player_id);
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let map_dir = &worlds.levels[0].world.dir;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        let Some(menu) = p.open_menu.as_mut() else { return };
        let creative = p.gamemode == GAMEMODE_CREATIVE;
        let xp = p.xp_level;
        let mut ctx = MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: Some(&mut crate::maps::ServerMaps {
                store: &mut core.maps,
                dir: map_dir,
            }),
            creative,
            enchantments: &core.enchantments,
            spectator: false,
            xp_level: xp,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
        };
        let cost = beichen_menu::menus::enchant_button_with(&mut ctx, menu, button, &list);
        // `ItemStack enchantmentItem` after the enchant loop
        // (`EnchantmentMenu`): the item as it now stands in the enchant slot, the
        // stack `ENCHANTED_ITEM` reports.
        let enchanted = cost.map(|_| beichen_menu::slot_get(menu, ctx.inv, 0));
        (cost, enchanted)
    };
    let (cost, enchanted) = cost;
    // `clickMenuButton` accepted: deduct `button+1` levels + reseed, like the
    // enchant path (`EnchantmentMenu` lapis/XP already consumed inside).
    if let Some(levels) = cost {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            if p.gamemode != beichen_player::GAMEMODE_CREATIVE {
                beichen_combat::health::give_experience_levels(p, -levels);
                p.xp_dirty = true;
            }
            // `Player.resetEnchantmentSeed` (`Player`):
            // `this.enchantmentSeed = this.random.nextInt()` — the player's
            // own `Entity.random` stream.
            p.enchantment_seed = (p.random.next_u32() as i32 & 0x7fff_ffff).max(1);
            p.sync_xp();
        }
        // `EnchantmentMenu.clickMenuButton` closes with
        // `this.enchantmentSeed.set(player.getEnchantmentSeed()); this.slotsChanged(this.enchantSlots);`
        // (`EnchantmentMenu`): the menu's seed slot takes the
        // player's NEW seed and the offer list is recomputed from it, so a
        // following item sees the rerolled table instead of the same offers.
        {
            let lid = crate::containers::open_menu_level(server, player_id);
            let (core, worlds, players, _) = server.state_split_mut();
            let world = &worlds.levels[lid.0 as usize].world;
            let map_dir = &worlds.levels[0].world.dir;
            let Some(p) = players.players.get_mut(&player_id) else { return };
            let Some(menu) = p.open_menu.as_mut() else { return };
            if let Some(slot) = menu.data.get_mut(3) {
                *slot = p.enchantment_seed;
            }
            let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
            let xp = p.xp_level;
            let mut ctx = MenuCtx {
                inv: &mut p.inventory,
                world,
                maps: Some(&mut crate::maps::ServerMaps {
                    store: &mut core.maps,
                    dir: map_dir,
                }),
                creative,
                enchantments: &core.enchantments,
                spectator: false,
                xp_level: xp,
                xp_drain: 0,
                xp_award: 0,
                drops: Vec::new(),
                equipment_dirty: false,
                crafted: Vec::new(),
                crafted_items: Vec::new(),
                potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
            };
            beichen_menu::menus::slots_changed(&mut ctx, menu);
        }
        // `CriteriaTriggers.ENCHANTED_ITEM.trigger(serverPlayer, enchantmentItem, enchantmentCost)`
        // (`EnchantmentMenu`), after `onEnchantmentPerformed`'s XP deduction.
        if let Some(stack) = enchanted.filter(|s| !s.is_empty()) {
            crate::advancements::enchanted_item(server, player_id, &stack, levels);
        }
        broadcast_open_menu(server, player_id);
        // `EnchantmentMenu.clickMenuButton`: `level.playSound(null, pos,
        // SoundEvents.ENCHANTMENT_TABLE_USE, SoundSource.BLOCKS, 1.0F,
        // level.getRandom().nextFloat() * 0.1F + 0.9F)` — only on an accepted
        // enchant (the guard chain and `EnchantItemEvent` veto return above).
        let level = server.player_level(player_id);
        let pitch = server.game_rng().next_f32() * 0.1 + 0.9;
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:block.enchantment_table.use",
            crate::entities::block_center(table_pos),
            SoundSource::Blocks,
            1.0,
            pitch,
        );
        // Paper `ServerGamePacketListenerImpl` #75
        // (`handleContainerButtonClick`, inside the accepted branch): force
        // the equipment/attribute refresh when
        // `GlobalConfiguration.unsupportedSettings
        // .updateEquipmentOnPlayerActions` is on. Vanilla has no hook.
        if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
            beichen_combat::health::detect_equipment_updates(server, player_id);
        }
    }
}

/// `ServerGamePacketListenerImpl.handleRenameItem`: anvil-only,
/// `stillValid`-gated, then `AnvilMenu.setItemName` (validated, 50-char cap,
/// change-gated) + result recompute.
pub fn handle_rename_item(server: &mut beichen_state::ServerState, player_id: i32, name: &str) {
    let is_anvil = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| matches!(m.kind, beichen_menu::MenuKind::Anvil { .. })).unwrap_or(false);
    if !is_anvil {
        return;
    }
    let valid = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .is_some_and(|m| crate::containers::menu_still_valid(server, player_id, m));
    if !valid {
        return;
    }
    let changed = {
        let lid = crate::containers::open_menu_level(server, player_id);
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let map_dir = &worlds.levels[0].world.dir;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        let Some(menu) = p.open_menu.as_mut() else { return };
        let creative = p.gamemode == GAMEMODE_CREATIVE;
        let xp = p.xp_level;
        let mut ctx = MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: Some(&mut crate::maps::ServerMaps {
                store: &mut core.maps,
                dir: map_dir,
            }),
            creative,
            enchantments: &core.enchantments,
            spectator: false,
            xp_level: xp,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
        };
        beichen_menu::menus::set_item_name(&mut ctx, menu, name)
    };
    // `PrepareAnvilEvent` — `setItemName` re-ran `createResult`
    // (`AnvilMenu`). Fires before the sync (Java computes the
    // result, fires the event, then `broadcastChanges`) so the rewritten
    // result is what the client sees first.
    let anvil_changed = notify_prepare_anvil(server, player_id);
    if changed || anvil_changed {
        broadcast_open_menu(server, player_id);
    }
}

/// held stack) / DROP_ALL_ITEMS (3, whole held stack), spectator-gated
/// .
pub fn handle_drop_items(server: &mut beichen_state::ServerState, player_id: i32, all: bool) {
    let spectator = server.players().players.get(&player_id).map(|p| p.gamemode) == Some(beichen_player::GAMEMODE_SPECTATOR);
    if spectator {
        return;
    }
    // `ServerPlayer.drop(all)` (`ServerPlayer`) calls
    // `drop(removed, true, PREDICTED)` then `resetAttackStrengthTicker()`,
    // unconditionally, so an empty hand resets too. 26.2 had no reset here.
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    // `PlayerDropItemEvent` (`LivingEntity`) — only the Q-key path
    // passes `callEvent = true` (death loot and `/give` overflow do not), so
    // this is the exact vanilla call site. Cancelled → the stack stays in
    // hand and the client gets a resync.
    if server.listens(beichen_state::hooks::EventKind::DropItem) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_drop_item(server.as_host_ops_mut(), player_id))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            // The client already took the item out of its hand (it predicts
            // the drop), and vanilla records that prediction as the remote
            // copy (`ServerPlayer.drop`: `removeFromSelected` then
            // `setRemoteSlot(slot, getSelectedItem())`). Paper's cancel puts
            // the stack back, so the next `broadcastChanges` sends the slot.
            // Without this the server's untouched slot was never dirty, nothing
            // went out, and the client kept an empty hand over a stack it
            // still owned (playtest 2026-11-13).
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                let flat = p.inventory.selected_flat();
                if let Some(cur) = p.inventory.slots[flat].0.clone() {
                    if !all && cur.count > 1 {
                        let mut predicted = cur;
                        predicted.count -= 1;
                        p.inventory.remote_slots[flat].force(&predicted);
                    } else {
                        p.inventory.remote_slots[flat].force_empty();
                    }
                    p.inventory.dirty.insert(flat);
                }
            }
            broadcast_inventory(server, player_id);
            return;
        }
    }
    let stack = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        let flat = p.inventory.selected_flat();
        let slot = &mut p.inventory.slots[flat];
        let Some(cur) = slot.0.as_mut() else { return };
        if all {
            let out = cur.clone();
            *slot = Slot(None);
            p.inventory.dirty.insert(flat);
            out
        } else {
            cur.count -= 1;
            let mut one = cur.clone();
            one.count = 1;
            if cur.count <= 0 {
                *slot = Slot(None);
            }
            p.inventory.dirty.insert(flat);
            one
        }
    };
    if !stack.is_empty() {
        // `ServerPlayer.drop` → `awardStat(Stats.ITEM_DROPPED.get(item), count)`
        // (`ServerPlayer`): the Q-key path is the `thrownFromHand`
        // one, so it awards; death loot and `/give` overflow do not.
        crate::statistics::award_item_dropped(
            server,
            player_id,
            &stack.item.name().to_string(),
            stack.count,
        );
        crate::entities::drop_item_from_player(
            server,
            player_id,
            stack,
            false,
            true,
            crate::entities::Prediction::Predicted,
        );
    }
    broadcast_inventory(server, player_id);
}

/// `PlayerAction` SWAP_ITEM_WITH_OFFHAND (6): main/off swap +
/// `stopUsingItem`, spectator-gated.
pub fn handle_swap_offhand(server: &mut beichen_state::ServerState, player_id: i32) {
    let spectator = server.players().players.get(&player_id).map(|p| p.gamemode) == Some(beichen_player::GAMEMODE_SPECTATOR);
    if spectator {
        return;
    }
    {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        let main = p.inventory.selected_flat();
        p.inventory.slots.swap(main, 45);
        p.inventory.dirty.insert(main);
        p.inventory.dirty.insert(45);
        p.equipment_dirty = true;
    }
    // `ServerGamePacketListenerImpl.handleSwapItemWithOffhand`: the swap
    // stops an active use.
    beichen_combat::health::stop_using_item(server, player_id);
    broadcast_inventory(server, player_id);
}

/// `tryPickItem`: stackable pick = merge into inventory (hotbar
/// first); creative-only new items go to selected hotbar; then resync.
pub fn handle_pick_item_block(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, include_data: bool) {
    // `handlePickItemFromBlock` (`ServerGamePacketListenerImpl`):
    // `if (this.player.isWithinBlockInteractionRange(pos, 1.0))` — the
    // `minecraft:block_interaction_range` attribute (4.5, +0.5 in creative) plus
    // the 1.0 verification buffer. The port used a fixed 6-block sphere
    // (`MAX_BREAK_DISTANCE_SQ`), so an `/attribute` change did not move the gate
    // and creative lost its extra reach.
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return };
    if !reach.within_block(pos, beichen_combat::interaction_range::BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER) {
        return;
    }
    let state = server.level(server.player_level(player_id)).world.block_state(pos);
    if state.is_air() {
        return;
    }
    let Some(block) = Some(state.block()) else { return };
    // `AttachedStemBlock.getCloneItemStack` (`AttachedStemBlock`)
    // picks the stem's *seed* item (`DataFixUtils.orElse(seed, this)`);
    // `BambooSaplingBlock.getCloneItemStack` (`BambooSaplingBlock`)
    // picks bamboo; `CropBlock.getCloneItemStack` (`CropBlock`)
    // picks `getBaseSeedId` (`BeetrootBlock` = beetroot seeds).
    let item = match block.name() {
        "minecraft:attached_pumpkin_stem" => mc_data::item::Item::from_name("minecraft:pumpkin_seeds"),
        "minecraft:attached_melon_stem" => mc_data::item::Item::from_name("minecraft:melon_seeds"),
        // `StemBlock.getCloneItemStack` (`StemBlock`) — the
        // same seed pick on the free stems.
        "minecraft:pumpkin_stem" => mc_data::item::Item::from_name("minecraft:pumpkin_seeds"),
        "minecraft:melon_stem" => mc_data::item::Item::from_name("minecraft:melon_seeds"),
        "minecraft:bamboo_sapling" => mc_data::item::Item::from_name("minecraft:bamboo"),
        // `CropBlock.getCloneItemStack` (`CropBlock`): the crop
        // row's `getBaseSeedId` (beetroot seeds `BeetrootBlock`,
        // carrot `CarrotBlock`, wheat seeds, potato `PotatoBlock`).
        n if beichen_world::blocks::misc::crop(n).is_some() => {
            beichen_world::blocks::misc::crop(n).and_then(|spec| mc_data::item::Item::from_name(spec.seed))
        }
        // `FlowerPotBlock.getCloneItemStack` (`FlowerPotBlock`): the
        // potted plant's item; the empty pot takes the default arm (the pot item).
        n if beichen_world::blocks::misc::pot_content(n).is_some() => {
            beichen_world::blocks::misc::pot_content(n).and_then(mc_data::item::Item::from_name)
        }
        // `CandleCakeBlock.getCloneItemStack` (`CandleCakeBlock`):
        // a plain cake (the candle cakes have no item form).
        n if n.ends_with("candle_cake") => mc_data::item::Item::from_name("minecraft:cake"),
        // `CaveVinesBlock.getCloneItemStack` (`CaveVinesBlock`)
        // and the body override (`CaveVinesPlantBlock`): glow
        // berries (the vine blocks have no item form).
        "minecraft:cave_vines" | "minecraft:cave_vines_plant" => {
            mc_data::item::Item::from_name("minecraft:glow_berries")
        }
        // `GrowingPlantBodyBlock.getCloneItemStack`
        // (`GrowingPlantBodyBlock`): the head block's item (the
        // nether vine bodies have no item form).
        "minecraft:twisting_vines_plant" => mc_data::item::Item::from_name("minecraft:twisting_vines"),
        "minecraft:weeping_vines_plant" => mc_data::item::Item::from_name("minecraft:weeping_vines"),
        _ => mc_data::item::Item::from_name(block.name()),
    };
    let Some(item) = item else { return };
    // `AbstractBannerBlock.getCloneItemStack` (`AbstractBannerBlock`): the picked banner is `banner.getItem()`,
    // carrying the block entity's patterns and name.
    let creative = server
        .players()
        .players
        .get(&player_id)
        .is_some_and(|p| p.gamemode == GAMEMODE_CREATIVE);
    let mut patch = if beichen_world::banner::is_banner(block.name()) {
        let world = &server.level(server.player_level(player_id)).world;
        world.block_entity(pos).map(beichen_world::banner::picked_patch).unwrap_or_default()
    } else {
        Default::default()
    };
    // Creative Ctrl+Middle-Click (`include_data = true`): attach the block
    // entity's custom NBT as `minecraft:block_entity_data` (minus x/y/z).
    if include_data && creative {
        let world = &server.level(server.player_level(player_id)).world;
        if let Some(be) = world.block_entity(pos) {
            if let Some(id_str) = be.get_str("id")
                && let Some(be_type) = mc_data::registry::protocol_id("minecraft:block_entity_type", id_str)
            {
                let mut custom = be.clone();
                custom.remove("x");
                custom.remove("y");
                custom.remove("z");
                custom.remove("keepPacked");
                patch.set_named(
                    "block_entity_data",
                    mc_protocol::item::DataComponent::BlockEntityData {
                        block_entity_type: be_type,
                        tag: custom,
                    },
                );
            }
        }
    }
    pick_item_stack(server, player_id, item, patch);
}

/// Entity pick = spawn egg by entity type (vanilla `getPickResult`);
/// non-spawnable entities are ignored.
pub fn handle_pick_item_entity(server: &mut beichen_state::ServerState, player_id: i32, target: i32) {
    // `handlePickItemFromEntity` (`ServerGamePacketListenerImpl`):
    // the id must resolve (`level.getEntityOrPart`) and the entity must sit within
    // `isWithinEntityInteractionRange(entity, 3.0)` — the
    // `minecraft:entity_interaction_range` attribute plus the 3.0 buffer. The
    // port picked any entity the client named, from any distance.
    let Some(target_box) = beichen_combat::interaction_range::entity_box(server, target) else { return };
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return };
    if !reach.within_entity(
        target_box,
        beichen_combat::interaction_range::ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER,
    ) {
        return;
    }
    // `Cushion.getPickResult` (`Cushion`): the colour's cushion item,
    // not a spawn egg.
    if let Some(item) = crate::cushion::pick_item(server, target) {
        pick_item_stack(server, player_id, item, Default::default());
        return;
    }
    let type_name = if server.players().players.get(&target).is_some() {
        Some("minecraft:player".to_string())
    } else {
        server.entity_of(target).map(|e| e.kind.type_name().to_string())
    };
    let Some(type_name) = type_name else { return };
    let egg = format!("{}_spawn_egg", type_name.trim_start_matches("minecraft:"));
    let Some(item) = mc_data::item::Item::from_name(&egg).or_else(|| mc_data::item::Item::from_name(&type_name)) else { return };
    pick_item_stack(server, player_id, item, Default::default());
}

fn find_pick_slot(
    inv: &beichen_player::Inventory,
    item: mc_data::item::Item,
    patch: &mc_protocol::item::DataComponentPatch,
) -> Option<usize> {
    // `findSlotMatchingItem` (`Inventory`): main inventory + hotbar only (`9..45`),
    // never crafting (`0..5`), armor (`5..9`), or offhand (`45`).
    (9..45).find(|&i| {
        inv.slots[i]
            .0
            .as_ref()
            .map(|st| st.item == item && &st.patch == patch)
            .unwrap_or(false)
    })
}

/// Choose a hotbar slot (`0..9`): prefer the first empty slot scanning from the
/// current selection, then the first unenchanted slot, else the current slot.
fn suitable_hotbar_slot(inv: &beichen_menu::inventory::Inventory) -> usize {
    let base = (inv.selected.clamp(0, 8)) as usize;
    for off in 0..9 {
        let s = (base + off) % 9;
        if inv.slots[36 + s].0.is_none() {
            return s;
        }
    }
    for off in 0..9 {
        let s = (base + off) % 9;
        let enchanted = inv.slots[36 + s]
            .0
            .as_ref()
            .is_some_and(|st| {
                matches!(
                    st.patch.get_named("enchantments"),
                    Some(mc_protocol::item::DataComponent::Enchantments(e)) if !e.is_empty()
                )
            });
        if !enchanted {
            return s;
        }
    }
    base
}

fn pick_item_stack(server: &mut beichen_state::ServerState, player_id: i32, item: mc_data::item::Item, patch: mc_protocol::item::DataComponentPatch) {
    use mc_protocol::item::ItemStack;
    let creative = server.players().players.get(&player_id).map(|p| p.gamemode) == Some(GAMEMODE_CREATIVE);
    let found = server.players().players.get(&player_id).and_then(|p| find_pick_slot(&p.inventory, item, &patch));
    if let Some(i) = found {
        if (36..45).contains(&i) {
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                p.inventory.selected = (i - 36) as i32;
                p.equipment_dirty = true;
            }
        } else {
            // Swap from main inventory into a suitable hotbar slot (preferring empty).
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                let target_hb = suitable_hotbar_slot(&p.inventory);
                p.inventory.selected = target_hb as i32;
                let sel = 36 + target_hb;
                p.inventory.slots.swap(sel, i);
                p.inventory.dirty.insert(sel);
                p.inventory.dirty.insert(i);
                p.equipment_dirty = true;
            }
        }
    } else if creative {
        // Place a fresh stack into a suitable hotbar slot (preferring empty).
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            let target_hb = suitable_hotbar_slot(&p.inventory);
            p.inventory.selected = target_hb as i32;
            let sel = 36 + target_hb;
            p.inventory.slots[sel] = Slot(Some(ItemStack { item, count: 1, patch }));
            p.inventory.dirty.insert(sel);
            p.equipment_dirty = true;
        }
    } else {
        return;
    }
    if let Some(p) = server.players().players.get(&player_id) {
        use mc_protocol::packets::play_clientbound_world as wp2;
        p.conn.send(wp2::SetHeldSlot::ID, &wp2::SetHeldSlot { slot: p.inventory.selected });
    }
    broadcast_inventory(server, player_id);
}

/// Craft result + grid backing: the container-0 menu is rebuilt transiently
/// per click, so `locals[0]` (result) + `locals[1..5]` (2x2 grid) persist
/// on the player across clicks. Vanilla keeps these slots live on the
/// `InventoryMenu`; without persistence the result computed by
/// `slots_changed` would be dropped before the diff sync runs.
pub fn player_menu_with_grid(p: &beichen_player::Player) -> Menu {
    let mut menu = Menu::inventory();
    menu.locals[0] = p.craft_result.clone();
    for (i, slot) in p.craft_grid.iter().enumerate().take(4) {
        menu.locals[i + 1] = slot.clone();
    }
    menu.carried = p.inventory.carried.clone();
    // Vanilla's `InventoryMenu` is one persistent object per player
    // (`Player`), so its `remoteSlots`/`remoteCarried` survive every
    // click. This one is rebuilt per click, so carry the remotes in on the way in
    // (and back out in `save_grid_to_player`); a fresh `Unknown` set would make
    // the next diff treat the whole inventory as unsynced.
    for (i, remote) in p.inventory.remote_slots.iter().enumerate() {
        if i < menu.remote_slots.len() {
            menu.remote_slots[i] = remote.clone();
        }
    }
    menu.remote_carried = p.inventory.remote_carried.clone();
    // The drag session (`quickcraftStatus/Type/Slots`) lives on the persistent
    // `InventoryMenu` in vanilla, so a right drag spanning several packets keeps
    // its state here too; a rebuilt menu would drop every drag.
    menu.qc_status = p.inventory.qc_status;
    menu.qc_type = p.inventory.qc_type;
    menu.qc_slots = p.inventory.qc_slots.clone();
    menu.state_id = p.inventory.state_id;
    menu
}

pub fn save_grid_to_player(p: &mut beichen_player::Player, menu: &Menu) {
    p.craft_result = menu.locals[0].clone();
    for (i, slot) in menu.locals.iter().skip(1).take(4).enumerate() {
        p.craft_grid[i] = slot.clone();
    }
    p.inventory.carried = menu.carried.clone();
    // Carry this click's remotes (`setRemoteSlotUnsafe` / `setRemoteCarried`
    // claims, and whatever `broadcastChanges` forced) back onto the player, and
    // the menu's state id with them: the persistent `InventoryMenu` vanilla has
    // keeps both, and the next click's `fullResyncNeeded` and slot diff read them.
    for (i, remote) in menu.remote_slots.iter().enumerate() {
        if i < p.inventory.remote_slots.len() {
            p.inventory.remote_slots[i] = remote.clone();
        }
    }
    p.inventory.remote_carried = menu.remote_carried.clone();
    p.inventory.qc_status = menu.qc_status;
    p.inventory.qc_type = menu.qc_type;
    p.inventory.qc_slots = menu.qc_slots.clone();
    p.inventory.state_id = menu.state_id;
}

/// Emit the explicit result-slot sends queued by the container-0 craft
/// refresh (`Menu::pending_result_sends`).
///
/// `CraftingMenu.slotChangedCraftingGrid` ends with
/// `menu.setRemoteSlot(0, result); connection.send(new
/// ClientboundContainerSetSlotPacket(menu.containerId, menu.incrementStateId(),
/// 0, result))` (`CraftingMenu`) — one packet per grid write,
/// unchanged or empty result included. `broadcast_inventory` is a diff and
/// would stay silent whenever the refilled result matches the client's
/// prediction (or claimed change), which is exactly the mineflayer
/// `clickWindow` hang: its `waitForWindowUpdate` waits for `updateSlot` on
/// every crafting-area click. Each send takes the next state id
/// (`ServerPlayer.sendSlotChange` → `container.incrementStateId()`,
/// ServerPlayer) and forces the menu's result remote, which
/// `save_grid_to_player` carries onto the player.
pub fn flush_inventory_result_sends(p: &mut beichen_player::Player, menu: &mut Menu) {
    use mc_protocol::packets::play_clientbound_world as wp;
    for stack in std::mem::take(&mut menu.pending_result_sends) {
        // Bump the MENU's state id and carry it onto the player, never the
        // player's alone: `save_grid_to_player` writes `menu.state_id` back over
        // `p.inventory.state_id`, so a bump applied only to the player was
        // DISCARDED while the client had already seen the increment. The client's
        // counter then ran one ahead of ours, every later click's `stateId`
        // claim mismatched, and `handleContainerClick` took the
        // `fullResyncNeeded` path — a `window_items` where vanilla sends a slot
        // diff (the `crafting` packet_diff scenario's `take-result` step).
        menu.state_id = (menu.state_id + 1) & 32767;
        p.inventory.state_id = menu.state_id;
        p.conn.send(wp::ContainerSetSlot::ID, &wp::ContainerSetSlot {
            container_id: 0,
            state_id: menu.state_id,
            slot: 0,
            stack: stack.clone(),
        });
        if let Some(remote) = menu.remote_slots.get_mut(0) {
            force_remote(remote, &stack);
        }
    }
}

/// `RemoteSlot.force` over an optional wire slot (`None` = `ItemStack.EMPTY`).
fn force_remote(remote: &mut beichen_menu::RemoteSlot, stack: &mc_protocol::item::Slot) {
    match &stack.0 {
        Some(st) => remote.force(st),
        None => remote.force_empty(),
    }
}

/// `Inventory.clearOrCountMatchingItems(predicate, countingOnly, amountToRemove, craftSlots)`
/// for one player (`Inventory`): the inventory walk, the 2x2 craft grid, then the
/// [`flush_inventory_result_sends`] for an open `CraftingMenu`: the packets
/// carry the menu's own container id and state id, and force the menu's
/// remote slot 0 (`menu.setRemoteSlot(0, result)`, CraftingMenu).
pub fn flush_open_result_sends(p: &mut beichen_player::Player, menu: &mut Menu) {
    use mc_protocol::packets::play_clientbound_world as wp;
    for stack in std::mem::take(&mut menu.pending_result_sends) {
        menu.state_id = (menu.state_id + 1) & 32767;
        p.conn.send(wp::ContainerSetSlot::ID, &wp::ContainerSetSlot {
            container_id: menu.id,
            state_id: menu.state_id,
            slot: 0,
            stack: stack.clone(),
        });
        if let Some(remote) = menu.remote_slots.get_mut(0) {
            // `menu.setRemoteSlot(0, result)` → `RemoteSlot.force` (`AbstractContainerMenu`), empty included:
            // a known-empty remote matches the empty wire slot, so `broadcast_open_menu` stays silent (one packet per write).
            force_remote(remote, &stack);
        }
    }
}

/// `AbstractContainerMenu.broadcastChanges`
/// (`AbstractContainerMenu`):
/// compare every live slot, not a mutation-site-maintained dirty subset.
pub fn broadcast_inventory(server: &mut beichen_state::ServerState, player_id: i32) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let adv = crate::advancements::inventory_snapshot(server, player_id);
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.inventory.dirty.clear();
    for slot in 0..p.inventory.slots.len() {
        let stack = match slot {
            0 => &p.craft_result,
            1..=4 => &p.craft_grid[slot - 1],
            _ => &p.inventory.slots[slot],
        };
        if p.inventory.remote_slots[slot].matches_stack(stack) {
            continue;
        }
        force_remote(&mut p.inventory.remote_slots[slot], stack);
        p.inventory.state_id = (p.inventory.state_id + 1) & 32767;
        p.conn.send(wp::ContainerSetSlot::ID, &wp::ContainerSetSlot {
            container_id: 0,
            state_id: p.inventory.state_id,
            slot: slot as i16,
            stack: stack.clone(),
        });
    }
    // `synchronizeCarriedToRemote`: only when the client's copy differs.
    if !p.inventory.remote_carried.matches_stack(&p.inventory.carried) {
        p.conn.send(wp::SetCursorItem::ID, &wp::SetCursorItem { contents: p.inventory.carried.clone() });
        match &p.inventory.carried.0 {
            Some(st) => p.inventory.remote_carried.force(st),
            None => p.inventory.remote_carried.force_empty(),
        }
    }
    if let Some(snap) = adv {
        crate::advancements::inventory_changed(server, player_id, snap);
    }
}

/// `finishPlacingRecipe` → `slotChangedCraftingGrid` for the open crafting
/// table menu (`CraftingMenu`): recompute the result from the grid
/// the recipe-book placement just wrote, queue the explicit slot-0 sends and
/// push the diff to the client.
pub fn refresh_open_crafting_result(server: &mut beichen_state::ServerState, player_id: i32) {
    let lid = crate::containers::open_menu_level(server, player_id);
    {
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        let Some(mut menu) = p.open_menu.take() else { return };
        if !matches!(menu.kind, beichen_menu::MenuKind::Crafting { .. }) {
            p.open_menu = Some(menu);
            return;
        }
        let mut ctx = beichen_menu::click::MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: None,
            creative: p.gamemode == GAMEMODE_CREATIVE,
            enchantments: &core.enchantments,
            spectator: false,
            xp_level: p.xp_level,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
            bundle_sounds: Vec::new(),
        };
        menu.inputs_dirty = true;
        beichen_menu::menus::slots_changed(&mut ctx, &mut menu);
        flush_open_result_sends(p, &mut menu);
        p.open_menu = Some(menu);
    }
    broadcast_open_menu(server, player_id);
}

/// `InventoryMenu.slotsChanged` after a recipe-book placement into the 2x2
/// grid: recompute the persisted result (`player_menu_with_grid` +
/// `slots_changed`), send the explicit slot-0 packets and the diff.
pub fn refresh_inventory_crafting_result(server: &mut beichen_state::ServerState, player_id: i32) {
    let lid = server.player_level(player_id);
    // The advancement snapshot of the inventory (dirty slots) must be taken
    // before the recompute drains them.
    let adv = crate::advancements::inventory_snapshot(server, player_id);
    {
        let (core, worlds, players, _) = server.state_split_mut();
        let world = &worlds.levels[lid.0 as usize].world;
        let Some(p) = players.players.get_mut(&player_id) else { return };
        let mut menu = player_menu_with_grid(p);
        let mut ctx = beichen_menu::click::MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: None,
            creative: p.gamemode == GAMEMODE_CREATIVE,
            enchantments: &core.enchantments,
            spectator: false,
            xp_level: p.xp_level,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
                bundle_sounds: Vec::new(),
        };
        menu.inputs_dirty = true;
        beichen_menu::menus::slots_changed(&mut ctx, &mut menu);
        flush_inventory_result_sends(p, &mut menu);
        save_grid_to_player(p, &menu);
    }
    broadcast_inventory(server, player_id);
    if let Some(snap) = adv {
        crate::advancements::inventory_changed(server, player_id, snap);
    }
}

/// Full resync (`broadcastFullState`): `ContainerSetContent` for the
/// active menu (open menu or container 0).
pub fn broadcast_full(server: &mut beichen_state::ServerState, player_id: i32) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let adv = crate::advancements::inventory_snapshot(server, player_id);
    let use_open = server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).map(|m| m.id != 0).unwrap_or(false);
    if use_open {
        broadcast_open_menu_full(server, player_id);
        return;
    }
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.inventory.state_id = (p.inventory.state_id + 1) & 32767;
        let state = p.inventory.state_id;
        p.inventory.dirty.clear();
        // ContainerSetContent covers wire slots 0..45 — splice the persisted
        // craft result + grid into positions 0..5 (their `Inventory.slots`
        // flats are unused; the menu maps them to `Backing::Local`).
        let mut items = p.inventory.slots.to_vec();
        items[0] = p.craft_result.clone();
        for (i, g) in p.craft_grid.iter().enumerate() {
            items[i + 1] = g.clone();
        }
        // `sendAllDataToRemote` (`AbstractContainerMenu`) forces
        // every remote slot and the carried remote to what it sends.
        for (remote, stack) in p.inventory.remote_slots.iter_mut().zip(&items) {
            force_remote(remote, stack);
        }
        force_remote(&mut p.inventory.remote_carried, &p.inventory.carried);
        p.conn.send(wp::ContainerSetContent::ID, &wp::ContainerSetContent {
            container_id: 0,
            state_id: state,
            items,
            carried: p.inventory.carried.clone(),
        });
    }
    if let Some(snap) = adv {
        crate::advancements::inventory_changed(server, player_id, snap);
    }
}

/// `ServerPlayer.containerMenu.forceHeldSlot(hand)` — the Paper
/// consume-cancel / item-replacement resync (`LivingEntity`):
/// resend the selected hotbar slot, then the whole container contents so a
/// client that predicted the item leaving the hand reverts cleanly.
pub fn force_held_slot(server: &mut beichen_state::ServerState, player_id: i32) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.conn.send(wp::SetHeldSlot::ID, &wp::SetHeldSlot { slot: p.inventory.selected });
    broadcast_full(server, player_id);
}

/// `ServerPlayer.tick` (`ServerPlayer`):
/// reconcile the active container every tick. The open menu already aliases
/// the player's slots; its own state id, not container 0's, must advance.
pub fn broadcast_current_menu(server: &mut beichen_state::ServerState, player_id: i32) {
    let open = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .map(|m| m.id != 0)
        .unwrap_or(false);
    if open {
        broadcast_open_menu(server, player_id);
    } else {
        broadcast_inventory(server, player_id);
    }
}

/// `AbstractContainerMenu.broadcastChanges`
/// (`AbstractContainerMenu`):
/// diff the active window in place; unchanged ticks allocate and copy nothing.
/// Clear the preview slots a gate vetoed: cost `0` and clues `-1` — the
/// exact encoding `slots_changed` uses for an empty/unenchantable slot,
/// so the client renders no offer and `enchant_offers` refuses the click
/// (no XP or lapis can be charged for a vetoed button). Pure over the
/// menu data array (`costs 0..3`, seed `3`, enchant clues `4..7`,
/// level clues `7..10`); missing verdicts allow their slot.
fn apply_enchant_preview_vetoes(data: &mut [i32], verdicts: &[bool]) {
    for slot in 0..3 {
        if verdicts.get(slot) == Some(&false) {
            if let Some(cost) = data.get_mut(slot) {
                *cost = 0;
            }
            if let Some(clue) = data.get_mut(4 + slot) {
                *clue = -1;
            }
            if let Some(clue) = data.get_mut(7 + slot) {
                *clue = -1;
            }
        }
    }
}

/// `PrepareItemEnchantEvent` preview gate (`EnchantmentMenu.slotsChanged`
/// offers): when the installed mode listens for
/// [`beichen_state::hooks::EventKind::EnchantOffers`], ask it about every
/// priced button of the player's open enchanting menu and clear the
/// vetoed previews in `menu.data` before any broadcast sends them.
/// No listener (vanilla / legacy guests) keeps previews untouched.
/// The offers the preview gate shows its listener for one enchanting menu
/// state: one `EnchantPreviewOffer` per enchantment of every priced button's
/// full offer list (`EnchantmentMenu.getEnchantmentList`'s picks for that
/// button — the same inputs `enchant_offers` reads when the button is
/// clicked), with `button_of` parallel-mapping every offer back to its
/// button. A mode that disabled one enchantment must see it even when it is
/// not the button's clue — otherwise the clue-less second enchantment of an
/// offer slips past the gate and the button stays clickable with it. The clue
/// is one of the list entries in a stock offer; it is added when distinct, so
/// the gate still names it. Pure: every input comes from the menu data array
/// and the enchant slot, so the veto pipeline is testable without a server.
fn expand_enchant_preview_offers(
    enchantments: &mc_rules::enchant::Enchantments,
    item: &mc_protocol::item::ItemStack,
    costs: [i32; 3],
    clues: [i32; 3],
    seed: i32,
    shelves: i32,
) -> (Vec<beichen_state::hooks::EnchantPreviewOffer>, Vec<usize>) {
    let mut offers = Vec::new();
    let mut button_of = Vec::new();
    for i in 0..3 {
        if costs[i] <= 0 {
            continue;
        }
        let mut names: Vec<String> =
            beichen_menu::enchant::selected_enchantments(enchantments, item, costs[i], seed, i as i32)
                .into_iter()
                .filter_map(|(ench_id, _level)| beichen_menu::enchant::enchantment_name(ench_id))
                .collect();
        if clues[i] >= 0
            && let Some(clue_name) = beichen_menu::enchant::enchantment_name(clues[i])
            && !names.contains(&clue_name)
        {
            names.push(clue_name);
        }
        for hint in names {
            offers.push(beichen_state::hooks::EnchantPreviewOffer { shelves, hint });
            button_of.push(i);
        }
    }
    (offers, button_of)
}

/// Fold one verdict per expanded offer back into per-button permissions: a
/// button is vetoed when ANY enchantment of its offer list was denied, and a
/// short verdict reply treats the missing tail as allowed.
fn fold_enchant_preview_verdicts(button_of: &[usize], verdicts: &[bool]) -> [bool; 3] {
    let mut by_slot = [true; 3];
    for (offer_idx, button) in button_of.iter().enumerate() {
        if verdicts.get(offer_idx) == Some(&false) {
            by_slot[*button] = false;
        }
    }
    by_slot
}

fn apply_enchant_preview_gate(server: &mut beichen_state::ServerState, player_id: i32) {
    if !server.listens(beichen_state::hooks::EventKind::EnchantOffers) {
        return;
    }
    let lid = server.player_level(player_id);
    let (offers, button_of): (Vec<beichen_state::hooks::EnchantPreviewOffer>, Vec<usize>) = {
        let (core, worlds, players, _) = server.state_split_mut();
        let Some(p) = players.players.get(&player_id) else {
            return;
        };
        let Some(menu) = p.open_menu.as_ref() else {
            return;
        };
        let beichen_menu::MenuKind::Enchant { pos } = menu.kind else {
            return;
        };
        let costs: [i32; 3] = [
            menu.data.get(0).copied().unwrap_or(0),
            menu.data.get(1).copied().unwrap_or(0),
            menu.data.get(2).copied().unwrap_or(0),
        ];
        if costs.iter().all(|c| *c <= 0) {
            return;
        }
        // Raw (unclamped) shelf count — the cap decision belongs to the
        // mode, which clamps against its own configured maximum.
        let shelves = beichen_menu::enchant::bookshelves(&worlds.levels[lid.0 as usize].world, pos);
        let item = beichen_menu::slot_item(menu.locals.first().unwrap_or(&mc_protocol::item::Slot(None)));
        let seed = menu.data.get(3).copied().unwrap_or(0);
        let clues: [i32; 3] = [
            menu.data.get(4).copied().unwrap_or(-1),
            menu.data.get(5).copied().unwrap_or(-1),
            menu.data.get(6).copied().unwrap_or(-1),
        ];
        expand_enchant_preview_offers(&core.enchantments, &item, costs, clues, seed, shelves)
    };
    if offers.is_empty() {
        return;
    }
    let mut g = server.take_game_slot();
    let verdicts = g
        .as_mut()
        .map(|g| g.on_enchant_offers(server.as_host_ops_mut(), &offers))
        .unwrap_or_else(|| vec![true; offers.len()]);
    let _ = server.swap_game_slot(g);
    let by_slot = fold_enchant_preview_verdicts(&button_of, &verdicts);
    if by_slot.iter().all(|v| *v) {
        return;
    }
    let (_core, _worlds, players, _) = server.state_split_mut();
    let Some(p) = players.players.get_mut(&player_id) else {
        return;
    };
    let Some(menu) = p.open_menu.as_mut() else {
        return;
    };
    apply_enchant_preview_vetoes(&mut menu.data, &by_slot);
}

pub fn broadcast_open_menu(server: &mut beichen_state::ServerState, player_id: i32) {
    apply_enchant_preview_gate(server, player_id);
    use mc_protocol::packets::play_clientbound_world as wp;
    // `AbstractContainerMenu.broadcastChanges` fires the menu's slot listeners
    // (`ServerPlayer`'s `containerListener` → `INVENTORY_CHANGED` for `slot.container ==
    // inventory`); the snapshot of the player's dirty flats is taken before the menu diff
    // and `clear_dirty_covered_by` drain them.
    let adv = crate::advancements::inventory_snapshot(server, player_id);
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(menu) = p.open_menu.as_mut() else { broadcast_inventory(server, player_id); return };
    if menu.suppress_remote {
        return;
    }
    for (i, desc) in menu.slots.iter().enumerate() {
        let stack = match desc.backing {
            beichen_menu::Backing::Inv(flat) => &p.inventory.slots[flat],
            beichen_menu::Backing::Local(local) => &menu.locals[local],
        };
        if menu.remote_slots[i].matches_stack(stack) {
            continue;
        }
        force_remote(&mut menu.remote_slots[i], stack);
        menu.state_id = (menu.state_id + 1) & 32767;
        p.conn.send(wp::ContainerSetSlot::ID, &wp::ContainerSetSlot {
            container_id: menu.id,
            state_id: menu.state_id,
            slot: i as i16,
            stack: stack.clone(),
        });
    }
    if !menu.remote_carried.matches_stack(&menu.carried) {
        force_remote(&mut menu.remote_carried, &menu.carried);
        p.conn.send(wp::SetCursorItem::ID, &wp::SetCursorItem { contents: menu.carried.clone() });
    }
    let mut data_changed = false;
    for (i, value) in menu.data.iter().copied().enumerate() {
        if menu.remote_data[i] != value {
            menu.remote_data[i] = value;
            data_changed = true;
            p.conn.send(wp::ContainerSetData::ID, &wp::ContainerSetData {
                container_id: menu.id, id: i as i16, value: value as i16,
            });
        }
    }
    if data_changed && p.conn.is_bedrock() && matches!(menu.kind, beichen_menu::MenuKind::Enchant { .. }) {
        send_bedrock_enchant_options_for_menu(&p.conn, menu);
    }
    clear_dirty_covered_by(&mut p.inventory.dirty, menu);
    if let Some(snap) = adv {
        crate::advancements::inventory_changed(server, player_id, snap);
    }
}

/// Full resync of the open menu (`sendAllDataToRemote`).
/// `AbstractContainerMenu.sendAllDataToRemote`
/// (`AbstractContainerMenu`).
pub fn broadcast_open_menu_full(server: &mut beichen_state::ServerState, player_id: i32) {
    apply_enchant_preview_gate(server, player_id);
    use mc_protocol::packets::play_clientbound_world as wp;
    // A menu that opens while the player holds a cursor stack on container 0 starts with an EMPTY `carried`
    // (`ServerPlayer.initMenu` → the new `AbstractContainerMenu` has its own `carried`), so the stack in
    // `inventory.carried` would be overwritten by the next click's mirror (`handle_container_click`) or the
    // close's reset (`handle_container_close`) and vanish. Put it back into the inventory first, as the plugin
    // GUI opener does (`return_cursor_to_inventory`); overflow drops as `dropOrPlaceInInventory` does.
    // Every vanilla opener ends in this full sync, so one check here covers them all (BUG #17).
    let stale_cursor = server.players().players.get(&player_id).is_some_and(|p| {
        p.open_menu.as_ref().is_some_and(|m| m.carried.0.as_ref().is_none_or(|s| s.is_empty()))
            && p.inventory.carried.0.as_ref().is_some_and(|s| !s.is_empty())
    });
    if stale_cursor {
        return_cursor_to_inventory(server, player_id);
    }
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(menu) = p.open_menu.as_mut() else { return };
    menu.increment_state_id();
    let mut items: Vec<Slot> = Vec::with_capacity(menu.slots.len());
    for (i, desc) in menu.slots.iter().enumerate() {
        let stack = match desc.backing {
            beichen_menu::Backing::Inv(flat) => &p.inventory.slots[flat],
            beichen_menu::Backing::Local(local) => &menu.locals[local],
        };
        force_remote(&mut menu.remote_slots[i], stack);
        items.push(stack.clone());
    }
    force_remote(&mut menu.remote_carried, &menu.carried);
    menu.remote_data.clone_from(&menu.data);
    p.conn.send(wp::ContainerSetContent::ID, &wp::ContainerSetContent {
        container_id: menu.id, state_id: menu.state_id, items, carried: menu.carried.clone(),
    });
    for (prop, value) in menu.data.iter().enumerate() {
        p.conn.send(wp::ContainerSetData::ID, &wp::ContainerSetData {
            container_id: menu.id, id: prop as i16, value: *value as i16,
        });
    }
    if p.conn.is_bedrock() && matches!(menu.kind, beichen_menu::MenuKind::Enchant { .. }) {
        send_bedrock_enchant_options_for_menu(&p.conn, menu);
    }
    clear_dirty_covered_by(&mut p.inventory.dirty, menu);
}

/// Drop from `dirty` the player-inventory flats an open window (`id != 0`)
/// covers through `Backing::Inv` (vanilla `addStandardInventorySlots`): a
/// broadcast of that window synced them. Container 0 itself is diffed by
/// [`broadcast_inventory`], which drains `dirty` on its own. Returns whether
/// any flat was dirty.
fn clear_dirty_covered_by(dirty: &mut beichen_menu::SlotDirtyMask, menu: &Menu) -> bool {
    if menu.id == 0 || dirty.is_empty() {
        return false;
    }
    let before = dirty.len();
    for desc in &menu.slots {
        if let beichen_menu::Backing::Inv(flat) = desc.backing {
            dirty.remove(&flat);
        }
    }
    dirty.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::text::{Text, TextColor, TextContent};

    #[test]
    fn enchant_preview_vetoes_clear_only_the_vetoed_slots() {
        // Menu data layout: costs 0..3, replaced seed 3, enchant clues
        // 4..7, level clues 7..10. Vetoing slot 1 clears exactly its
        // cost + both clues; allowed slots and the seed are untouched,
        // and a short verdict slice allows the missing tail.
        let mut data = [5, 12, 24, 7, 3, 9, 1, 2, 4, 3];
        apply_enchant_preview_vetoes(&mut data, &[true, false, true]);
        assert_eq!(data, [5, 0, 24, 7, 3, -1, 1, 2, -1, 3]);
        let mut data = [5, 12, 24, 7, 3, 9, 1, 2, 4, 3];
        apply_enchant_preview_vetoes(&mut data, &[false]);
        assert_eq!(data[0], 0);
        assert_eq!(data[1], 12, "missing verdicts must allow their slot");
        assert_eq!(data[2], 24);
        // A short data array (defensive) must not panic.
        let mut short = [5, 12];
        apply_enchant_preview_vetoes(&mut short, &[false, false, false]);
        assert_eq!(short, [0, 0]);
    }

    /// Regression for "a disabled enchantment still appears in the enchanting
    /// table": the gate shows its listener one offer per enchantment of every
    /// priced button's full offer list — not just the clue — so denying
    /// `minecraft:lunge` vetoes a button whether lunge is its clue or a
    /// clue-less secondary entry of the same offer.
    #[test]
    fn enchant_preview_gate_vetoes_lunge_as_clue_and_as_secondary() {
        let reg = mc_rules::enchant::registry();
        let lunge = reg.id_of("minecraft:lunge").expect("lunge is registered");
        let spear_item = mc_data::item::Item::from_name("minecraft:wooden_spear").expect("spear");
        let spear = mc_protocol::item::ItemStack { item: spear_item, count: 1, patch: Default::default() };

        // Find one seed whose offer carries lunge as the clue of its button
        // and one whose offer carries it as a non-clue secondary entry.
        let mut clue_case = None;
        let mut secondary_case = None;
        for seed in 1..20000i32 {
            if clue_case.is_some() && secondary_case.is_some() {
                break;
            }
            let (costs, clues) = beichen_menu::enchant::enchantment_costs(reg, &spear, 15, seed);
            for button in 0..3 {
                if costs[button] <= 0 {
                    continue;
                }
                let list =
                    beichen_menu::enchant::selected_enchantments(reg, &spear, costs[button], seed, button as i32);
                if !list.iter().any(|(id, _)| *id == lunge) {
                    continue;
                }
                if clues[button].0 == lunge {
                    clue_case.get_or_insert((seed, button, costs, clues));
                } else {
                    secondary_case.get_or_insert((seed, button, costs, clues));
                }
            }
        }
        let (seed, button, costs, clues) = clue_case.expect("a seed with lunge as the clue");
        let (seed2, button2, costs2, clues2) = secondary_case.expect("a seed with lunge as a secondary");

        for (seed, button, costs, clues, case) in [
            (seed, button, costs, clues, "clue"),
            (seed2, button2, costs2, clues2, "secondary"),
        ] {
            let clue_ids = [clues[0].0, clues[1].0, clues[2].0];
            let (offers, button_of) =
                expand_enchant_preview_offers(reg, &spear, costs, clue_ids, seed, 15);
            // The expansion must name lunge for the button at all — the old
            // clue-only shape missed the secondary case outright.
            assert!(
                offers.iter().zip(&button_of).any(|(o, b)| *b == button && o.hint == "minecraft:lunge"),
                "{case}: the listener never sees lunge, offers: {:?}",
                offers.iter().map(|o| o.hint.as_str()).collect::<Vec<_>>()
            );
            // The listener denies exactly the lunge offers, allows the rest.
            let verdicts: Vec<bool> =
                offers.iter().map(|o| o.hint != "minecraft:lunge").collect();
            let by_slot = fold_enchant_preview_verdicts(&button_of, &verdicts);
            assert!(!by_slot[button], "{case}: the lunge button is vetoed");
            for other in 0..3 {
                if other != button && costs[other] > 0 {
                    let other_has_lunge = beichen_menu::enchant::selected_enchantments(
                        reg, &spear, costs[other], seed, other as i32,
                    )
                    .iter()
                    .any(|(id, _)| *id == lunge);
                    assert_eq!(
                        by_slot[other], !other_has_lunge,
                        "{case}: button {other} veto tracks its own list only"
                    );
                }
            }
            // The vetoed button's preview clears exactly like the menu write does.
            let mut data = vec![0i32; 10];
            for i in 0..3 {
                data[i] = costs[i];
                data[4 + i] = clues[i].0;
                data[7 + i] = clues[i].1;
            }
            apply_enchant_preview_vetoes(&mut data, &by_slot);
            assert_eq!(data[button], 0, "{case}: vetoed cost cleared");
            assert_eq!(data[4 + button], -1, "{case}: vetoed enchant clue cleared");
            assert_eq!(data[7 + button], -1, "{case}: vetoed level clue cleared");
        }
    }

    #[test]
    fn click_guard_refuses_dead_or_dying_players() {
        // `ServerGamePacketListenerImpl` (26.3): a spectator
        // OR a dead/dying player (`isDeadOrDying()` = `getHealth() <= 0.0F ||
        // this.dead`, `LivingEntity`) is refused and resynced
        // before `stillValid`. Only a LIVE spectator keeps the host's shared
        // team-inventory access; death refuses every menu, including `/ti`.
        assert!(!click_refused_by_player_state(false, false, false));
        assert!(click_refused_by_player_state(false, true, false));
        assert!(click_refused_by_player_state(false, false, true));
        assert!(click_refused_by_player_state(false, true, true));
        assert!(click_refused_by_player_state(true, false, true));
        assert!(!click_refused_by_player_state(true, true, false));
        assert!(click_refused_by_player_state(true, true, true));
    }

    #[test]
    fn inventory_click_player_inventory_comes_from_the_raw_slot_backing() {
        // Open menu: the chest's 27 top-grid slots are `Local`; the 36
        // player rows that follow are `Inv` (`InventoryView.getInventory`
        // resolves each raw slot, and Paper's `clickedInventory` is the
        // player inventory only for the latter). The outside slot (-999)
        // has no inventory at all.
        let chest = beichen_menu::menus::chest_menu(
            mc_data::math::BlockPos::new(1, 64, 0),
            None,
            1,
            3,
            Vec::new(),
        );
        assert!(!click_is_player_inventory(Some(&chest), 0), "chest slot 0 is the top grid");
        assert!(!click_is_player_inventory(Some(&chest), 26), "chest slot 26 is the top grid");
        assert!(click_is_player_inventory(Some(&chest), 27), "the first player row follows the 27-slot chest");
        assert!(click_is_player_inventory(Some(&chest), 62), "the last player row");
        assert!(!click_is_player_inventory(Some(&chest), -999), "outside the window is no inventory");
        assert!(!click_is_player_inventory(Some(&chest), 63), "past the view is no inventory");

        // Container 0 (`InventoryMenu`) is not stored as an open menu: its
        // result and 2x2 grid are raw slots 0..=4 (`Local`), and 5..=45 are
        // armor/main/hotbar/offhand in the player inventory.
        for slot in 0..=4 {
            assert!(!click_is_player_inventory(None, slot), "craft result/grid slot {slot}");
        }
        for slot in 5..=45 {
            assert!(click_is_player_inventory(None, slot), "player inventory slot {slot}");
        }
        assert!(!click_is_player_inventory(None, -999), "outside the player menu");
        assert!(!click_is_player_inventory(None, 46), "past the player menu");
    }

    #[test]
    fn find_pick_slot_ignores_armor_crafting_and_offhand() {
        let mut inv = beichen_player::Inventory::default();
        let pumpkin = mc_data::item::Item::from_name("minecraft:carved_pumpkin").unwrap();
        let stack = mc_protocol::item::Slot(Some(mc_protocol::item::ItemStack {
            item: pumpkin,
            count: 1,
            patch: Default::default(),
        }));
        // Head armor (5), crafting (1), and offhand (45) must never be picked/swapped.
        inv.slots[1] = stack.clone();
        inv.slots[5] = stack.clone();
        inv.slots[45] = stack.clone();
        assert_eq!(find_pick_slot(&inv, pumpkin, &Default::default()), None);

        inv.slots[10] = stack.clone();
        assert_eq!(find_pick_slot(&inv, pumpkin, &Default::default()), Some(10));
        inv.slots[36] = stack;
        // Main inventory slot 10 comes before hotbar 36 in `9..45` slot scan order.
        assert_eq!(find_pick_slot(&inv, pumpkin, &Default::default()), Some(10));
    }

    #[test]
    fn anvilcolors_colorize_translates_permitted_codes_only() {
        let all = |_: &str| true;
        let none = |_: &str| false;
        // `italics: force` re-adds `§o` after every replaced code.
        assert_eq!(
            anvilcolors_colorize("&cred", Italics::Force, &all),
            ("§c§ored".to_string(), 1)
        );
        assert_eq!(
            anvilcolors_colorize("&cred &lbold", Italics::Force, &all),
            ("§c§ored §l§obold".to_string(), 2)
        );
        // Hex (`replaceHexColors`) → `§x§R§R§G§G§B§B`.
        assert_eq!(
            anvilcolors_colorize("#123456", Italics::Force, &all),
            ("§x§1§2§3§4§5§6§o".to_string(), 1)
        );
        // No permission → the codes stay literal and nothing is rewritten.
        assert_eq!(
            anvilcolors_colorize("&cred", Italics::Force, &none),
            ("&cred".to_string(), 0)
        );
        // Per-code permissions: only `&l` is granted.
        let bold_only = |n: &str| n == "anvilcolors.format.l";
        assert_eq!(
            anvilcolors_colorize("&cred &lbold", Italics::Force, &bold_only),
            ("&cred §l§obold".to_string(), 1)
        );
        // `italics: remove` prepends `§r`.
        assert_eq!(
            anvilcolors_colorize("&cred", Italics::Remove, &all),
            ("§r§cred".to_string(), 1)
        );
    }

    #[test]
    fn legacy_to_text_matches_paper_set_display_name() {
        // `§c§oMuramasa` → one styled run (the `italics: force` shape).
        let t = legacy_to_text("§c§oMuramasa");
        assert_eq!(t.content, TextContent::Text("Muramasa".to_string()));
        assert_eq!(t.style.color, Some(TextColor::named("red").unwrap()));
        assert_eq!(t.style.italic, Some(true));
        assert!(t.extra.is_empty());
        // Plain text stays a plain literal (vanilla rename shape).
        assert_eq!(legacy_to_text("Muramasa"), Text::literal("Muramasa"));
        // Adventure quirk: a `reset` immediately before a color code is
        // swallowed (AnvilColors issue #3 — `&r` does not de-italicize).
        assert_eq!(legacy_to_text("§r§cred"), legacy_to_text("§cred"));
        // A color code splits siblings (`colorIfAbsent`): "B" keeps no color.
        let t = legacy_to_text("§cA§rB");
        assert_eq!(t.content, TextContent::Text(String::new()));
        assert_eq!(t.extra.len(), 2);
        assert_eq!(t.extra[0].content, TextContent::Text("A".to_string()));
        assert_eq!(t.extra[0].style.color, Some(TextColor::named("red").unwrap()));
        assert_eq!(t.extra[1].content, TextContent::Text("B".to_string()));
        assert_eq!(t.extra[1].style, mc_protocol::text::Style::default());
    }
}

#[inline]
fn slot_eq(a: &mc_protocol::item::Slot, b: &mc_protocol::item::Slot) -> bool {
    match (&a.0, &b.0) {
        (None, None) => true,
        (Some(sa), Some(sb)) => sa.item.0 == sb.item.0 && sa.count == sb.count && sa.patch == sb.patch,
        _ => false,
    }
}

/// `EnderChestChanged` (`ender-chest-changed`): the 27 ender-chest slots of each online player that changed
/// since the previous tick, one batch per player, ascending. The same baseline contract as
/// [`notify_inventory_changes`]: kept only while a guest listens (`Server::game_hook_tick` clears it otherwise).
pub fn notify_ender_chest_changes(server: &mut beichen_state::ServerState) {
    type Change = (usize, mc_protocol::item::Slot, mc_protocol::item::Slot);
    let mut batches: Vec<(i32, Vec<Change>)> = Vec::new();
    {
        let pset = server.players_mut();
        for (&eid, p) in pset.players.iter() {
            let now = &p.ender_items;
            let Some(before) = pset.ender_baseline.get_mut(&eid) else {
                pset.ender_baseline.insert(eid, now.to_vec());
                continue;
            };
            if before.len() != now.len() {
                let mut changes = Vec::new();
                for (i, cur) in now.iter().enumerate() {
                    let prev = before.get(i).cloned().unwrap_or(mc_protocol::item::Slot(None));
                    if !slot_eq(&prev, cur) {
                        changes.push((i, prev, cur.clone()));
                    }
                }
                *before = now.to_vec();
                if !changes.is_empty() {
                    batches.push((eid, changes));
                }
                continue;
            }
            let mut changes: Vec<Change> = Vec::new();
            for (i, (prev_slot, cur_slot)) in before.iter_mut().zip(now.iter()).enumerate() {
                if !slot_eq(prev_slot, cur_slot) {
                    let next = cur_slot.clone();
                    let prev = std::mem::replace(prev_slot, next.clone());
                    changes.push((i, prev, next));
                }
            }
            if !changes.is_empty() {
                batches.push((eid, changes));
            }
        }
        // `remove_player` prunes `ender_baseline`; only sweep if a test removed a player directly.
        if pset.ender_baseline.len() > pset.players.len() {
            pset.ender_baseline.retain(|eid, _| pset.players.contains_key(eid));
        }
    }
    if batches.is_empty() {
        return;
    }
    let mut g = server.take_game_slot();
    if let Some(g) = g.as_mut() {
        for (eid, changes) in batches {
            g.on_ender_chest_changed(server.as_host_ops_mut(), eid, &changes);
        }
    }
    let _ = server.swap_game_slot(g);
}

/// `GuiClickApplied`: an allowed click on a free GUI has run the click engine, so a guest can diff the
/// top grid it mirrors. Runs only for a free GUI while a guest listens.
fn notify_gui_click_applied(server: &mut beichen_state::ServerState, player_id: i32) {
    if !server.listens(beichen_state::hooks::EventKind::GuiClickApplied) {
        return;
    }
    let free = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.open_menu.as_ref())
        .is_some_and(|m| matches!(m.kind, beichen_menu::MenuKind::FreeGui { .. }));
    if !free {
        return;
    }
    let mut g = server.take_game_slot();
    if let Some(g) = g.as_mut() {
        g.on_gui_click_applied(server.as_host_ops_mut(), player_id);
    }
    let _ = server.swap_game_slot(g);
}

/// `InventoryChanged` (`inventory-changed`): the slots of each online player's 46-slot inventory that changed
/// since the previous tick, one batch per player, ascending. Runs only while a guest listens; the baseline is
/// kept only then (`Server::game_hook_tick` clears it otherwise), so a listener's first tick takes the baseline
/// and reports nothing.
pub fn notify_inventory_changes(server: &mut beichen_state::ServerState) {
    type Change = (usize, mc_protocol::item::Slot, mc_protocol::item::Slot);
    let mut batches: Vec<(i32, Vec<Change>)> = Vec::new();
    {
        let pset = server.players_mut();
        for (&eid, p) in pset.players.iter() {
            let now = &p.inventory.slots;
            let Some(before) = pset.inventory_baseline.get_mut(&eid) else {
                pset.inventory_baseline.insert(eid, now.to_vec());
                continue;
            };
            if before.len() != now.len() {
                let mut changes = Vec::new();
                for (i, cur) in now.iter().enumerate() {
                    let prev = before.get(i).cloned().unwrap_or(mc_protocol::item::Slot(None));
                    if !slot_eq(&prev, cur) {
                        changes.push((i, prev, cur.clone()));
                    }
                }
                *before = now.to_vec();
                if !changes.is_empty() {
                    batches.push((eid, changes));
                }
                continue;
            }
            let mut changes: Vec<Change> = Vec::new();
            for (i, (prev_slot, cur_slot)) in before.iter_mut().zip(now.iter()).enumerate() {
                if !slot_eq(prev_slot, cur_slot) {
                    let next = cur_slot.clone();
                    let prev = std::mem::replace(prev_slot, next.clone());
                    changes.push((i, prev, next));
                }
            }
            if !changes.is_empty() {
                batches.push((eid, changes));
            }
        }
        // `remove_player` prunes `inventory_baseline`; only sweep if a test removed a player directly.
        if pset.inventory_baseline.len() > pset.players.len() {
            pset.inventory_baseline.retain(|eid, _| pset.players.contains_key(eid));
        }
    }
    if batches.is_empty() {
        return;
    }
    let mut g = server.take_game_slot();
    if let Some(g) = g.as_mut() {
        for (eid, changes) in batches {
            g.on_inventory_changed(server.as_host_ops_mut(), eid, &changes);
        }
    }
    let _ = server.swap_game_slot(g);
}

/// Map an open [`Menu`] to its exact Bedrock `1.26.65` `ContainerType` byte.
pub fn bedrock_container_type_for_menu(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    menu: &Menu,
) -> u8 {
    use beichen_menu::{FurnaceKind, MenuKind};
    match menu.kind {
        MenuKind::Player => 0xFF,
        MenuKind::Chest { .. }
        | MenuKind::EnderChest { .. }
        | MenuKind::Shulker { .. }
        | MenuKind::Gui { .. }
        | MenuKind::FreeGui { .. }
        | MenuKind::TeamInventory { .. } => 0,
        MenuKind::Crafting { .. } => 1,
        MenuKind::Furnace {
            kind: FurnaceKind::Furnace,
            ..
        } => 2,
        MenuKind::Enchant { .. } => 3,
        MenuKind::Brewing { .. } => 4,
        MenuKind::Anvil { .. } => 5,
        MenuKind::Dispenser { pos } => {
            if server.level(level).world.block_state(pos).block().name() == "minecraft:dropper" {
                7
            } else {
                6
            }
        }
        MenuKind::Hopper { .. } => 8,
        MenuKind::EntityChest { entity, .. } => {
            let is_boat = server.entity_of(entity).is_some_and(|e| {
                matches!(e.data, beichen_player::entity::store::EntData::Boat(_))
            });
            if is_boat { 34 } else { 10 }
        }
        MenuKind::EntityHopper { .. } => 11,
        MenuKind::MountInventory { .. } => 12,
        MenuKind::Beacon { .. } => 13,
        MenuKind::Merchant { .. } => 15,
        MenuKind::Loom { .. } => 24,
        MenuKind::Lectern { .. } => 25,
        MenuKind::Grindstone { .. } => 26,
        MenuKind::Furnace {
            kind: FurnaceKind::BlastFurnace,
            ..
        } => 27,
        MenuKind::Furnace {
            kind: FurnaceKind::Smoker,
            ..
        } => 28,
        MenuKind::Stonecutter { .. } => 29,
        MenuKind::Cartography { .. } => 30,
        MenuKind::Smithing { .. } => 33,
        MenuKind::Crafter { .. } => 36,
    }
}

/// Compute `(west_left, east_right)` coordinates for a virtual 54-slot Bedrock double chest
/// strictly inside the same 16×16 chunk (`x >> 4`) as `bx`.
///
/// Guarantees `west.x + 1 == east.x` and `(west.x >> 4) == (east.x >> 4) == (bx >> 4)` so the
/// pair never straddles a chunk boundary while keeping `facing=north` `left` (west) / `right` (east)
/// pairing valid.
#[inline]
pub fn virtual_double_chest_positions(bx: i32, by: i32, bz: i32) -> (BlockPos, BlockPos) {
    let west_x = if (bx & 15) == 15 { bx - 1 } else { bx };
    (BlockPos::new(west_x, by, bz), BlockPos::new(west_x + 1, by, bz))
}

/// Emit `BedrockOutboundEvent::OpenContainer` (plus double-chest pair BEs or temporary
/// virtual-GUI chest blocks) immediately before Java `OpenScreen` / `MountScreenOpen`.
///
/// Zero-cost no-op for Java players.
pub fn send_bedrock_open_container(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    menu: &Menu,
    java_menu_type: i32,
    title: &str,
) {
    use beichen_menu::MenuKind;
    use beichen_player::conn::ConnExt;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (is_bedrock, level, player_pos, active_use_hand) = match server.players().players.get(&player_id) {
        Some(p) => (
            p.conn.is_bedrock(),
            p.level,
            p.pos,
            p.use_item_stack.is_some().then_some(p.use_item_hand),
        ),
        None => return,
    };
    if !is_bedrock {
        return;
    }

    // Cancel any active item use before opening a container so Bedrock never keeps a stuck
    // eating/bow/shield animation behind the container screen.
    if let Some(hand) = active_use_hand {
        beichen_combat::health::stop_using_item(server, player_id);
        if let Some(p) = server.players().players.get(&player_id) {
            let (window_id, slot, flat) = if hand == 1 {
                (119u8, 0u32, 45usize)
            } else {
                let sel = (p.inventory.selected as usize).min(8);
                (0u8, sel as u32, 36 + sel)
            };
            p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::SyncSlot {
                window_id,
                slot,
                item: p.inventory.slots[flat].clone(),
            });
        }
    }

    restore_bedrock_virtual_gui_blocks(server, player_id);

    let container_type = bedrock_container_type_for_menu(server, level, menu);
    let chest_be_type =
        mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:chest")
            .unwrap_or(1);

    let (pos, entity_unique_id, virtual_rows) = match menu.kind {
        MenuKind::Chest { pos, pos2, .. } => {
            if let Some(p2) = pos2 {
                // Ensure both halves carry explicit Bedrock pairx/pairz/pairlead NBT before ContainerOpen
                // so the client opens a 54-slot double chest reliably.
                let st1 = server.level(level).world.block_state(pos);
                let st2 = server.level(level).world.block_state(p2);
                let be1_base = server.level(level).world.block_entity(pos).cloned();
                let be2_base = server.level(level).world.block_entity(p2).cloned();
                if let Some(p) = server.players().players.get(&player_id) {
                    for (cur, other, st, base, default_lead) in [
                        (pos, p2, st1, be1_base, true),
                        (p2, pos, st2, be2_base, false),
                    ] {
                        let (px, pz, lead) =
                            mc_world::bedrock_packet::chest_double_pair(cur, st)
                                .unwrap_or((other.x, other.z, default_lead));
                        let mut tag = base.unwrap_or_default();
                        tag.insert("pairx", mc_nbt::Tag::Int(px));
                        tag.insert("pairz", mc_nbt::Tag::Int(pz));
                        tag.insert("pairlead", mc_nbt::Tag::Byte(if lead { 1 } else { 0 }));
                        p.conn.send(
                            wp::BlockEntityData::ID,
                            &wp::BlockEntityData {
                                pos: cur,
                                entity_type: chest_be_type,
                                tag,
                            },
                        );
                    }
                }
            }
            ([pos.x, pos.y, pos.z], -1i64, None)
        }
        MenuKind::Crafting { pos }
        | MenuKind::Enchant { pos }
        | MenuKind::Anvil { pos }
        | MenuKind::Smithing { pos }
        | MenuKind::Grindstone { pos }
        | MenuKind::Brewing { pos }
        | MenuKind::Furnace { pos, .. }
        | MenuKind::Shulker { pos }
        | MenuKind::EnderChest { pos }
        | MenuKind::Stonecutter { pos }
        | MenuKind::Loom { pos }
        | MenuKind::Cartography { pos }
        | MenuKind::Beacon { pos }
        | MenuKind::Lectern { pos }
        | MenuKind::Hopper { pos }
        | MenuKind::Dispenser { pos }
        | MenuKind::Crafter { pos } => ([pos.x, pos.y, pos.z], -1i64, None),
        MenuKind::EntityChest { entity, .. }
        | MenuKind::EntityHopper { entity }
        | MenuKind::MountInventory { entity, .. }
        | MenuKind::Merchant { entity_id: entity } => ([0, 0, 0], i64::from(entity), None),
        MenuKind::Gui { rows }
        | MenuKind::FreeGui { rows }
        | MenuKind::TeamInventory { rows, .. } => {
            let rows_u8 = rows.clamp(1, 6) as u8;
            let bx = player_pos.x.floor() as i32;
            let by = (player_pos.y.floor() as i32 + 3).clamp(-60, 315);
            let bz = player_pos.z.floor() as i32;
            let chest_base = mc_data::block::Block::from_name("minecraft:chest")
                .map(|b| b.default_state())
                .unwrap_or(mc_data::block::BlockState(0));
            let (p1, fake_positions) = if rows_u8 > 3 {
                let (west, east) = virtual_double_chest_positions(bx, by, bz);
                if let Some(p) = server.players().players.get(&player_id) {
                    let st1 = chest_base
                        .with_property("facing", "north")
                        .and_then(|s| s.with_property("type", "left"))
                        .unwrap_or(chest_base);
                    let st2 = chest_base
                        .with_property("facing", "north")
                        .and_then(|s| s.with_property("type", "right"))
                        .unwrap_or(chest_base);
                    p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos: west, state: st1 });
                    p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos: east, state: st2 });

                    let mut t1 = mc_nbt::Compound::new();
                    t1.insert("pairx", mc_nbt::Tag::Int(east.x));
                    t1.insert("pairz", mc_nbt::Tag::Int(east.z));
                    t1.insert("pairlead", mc_nbt::Tag::Byte(0));
                    if !title.is_empty() {
                        t1.insert("CustomName", mc_nbt::Tag::String(title.to_string()));
                    }
                    let mut t2 = mc_nbt::Compound::new();
                    t2.insert("pairx", mc_nbt::Tag::Int(west.x));
                    t2.insert("pairz", mc_nbt::Tag::Int(west.z));
                    t2.insert("pairlead", mc_nbt::Tag::Byte(1));
                    if !title.is_empty() {
                        t2.insert("CustomName", mc_nbt::Tag::String(title.to_string()));
                    }
                    p.conn.send(
                        wp::BlockEntityData::ID,
                        &wp::BlockEntityData {
                            pos: west,
                            entity_type: chest_be_type,
                            tag: t1,
                        },
                    );
                    p.conn.send(
                        wp::BlockEntityData::ID,
                        &wp::BlockEntityData {
                            pos: east,
                            entity_type: chest_be_type,
                            tag: t2,
                        },
                    );
                }
                (west, vec![[west.x, west.y, west.z], [east.x, east.y, east.z]])
            } else {
                let p1 = mc_data::math::BlockPos::new(bx, by, bz);
                if let Some(p) = server.players().players.get(&player_id) {
                    let st1 = chest_base
                        .with_property("facing", "north")
                        .and_then(|s| s.with_property("type", "single"))
                        .unwrap_or(chest_base);
                    p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos: p1, state: st1 });
                    if !title.is_empty() {
                        let mut t1 = mc_nbt::Compound::new();
                        t1.insert("CustomName", mc_nbt::Tag::String(title.to_string()));
                        p.conn.send(
                            wp::BlockEntityData::ID,
                            &wp::BlockEntityData {
                                pos: p1,
                                entity_type: chest_be_type,
                                tag: t1,
                            },
                        );
                    }
                }
                (p1, vec![[p1.x, p1.y, p1.z]])
            };
            beichen_net::bedrock::record_virtual_gui_blocks(player_id, level.0, fake_positions);
            ([p1.x, p1.y, p1.z], -1i64, Some(rows_u8))
        }
        MenuKind::Player => return,
    };

    if let Some(p) = server.players().players.get(&player_id) {
        p.conn.send_bedrock(beichen_net::BedrockOutboundEvent::OpenContainer(
            beichen_net::BedrockContainerOpenSpec {
                window_id: menu.id as u8,
                container_type,
                pos,
                entity_unique_id,
                local_slot_count: menu.locals.len(),
                java_menu_type,
                virtual_rows,
                title: title.to_string(),
            },
        ));
    }
}

/// Restore any client-side temporary chest blocks placed for a Bedrock virtual plugin GUI.
pub fn restore_bedrock_virtual_gui_blocks(server: &mut beichen_state::ServerState, player_id: i32) {
    use beichen_player::conn::ConnExt;
    use mc_protocol::packets::play_clientbound_world as wp;

    if !server
        .players()
        .players
        .get(&player_id)
        .is_some_and(|p| p.conn.is_bedrock())
    {
        return;
    }
    let Some((lvl_raw, positions)) = beichen_net::bedrock::take_virtual_gui_blocks(player_id) else {
        return;
    };
    let lid = beichen_state::level::LevelId(lvl_raw);
    let Some(p) = server.players().players.get(&player_id) else {
        return;
    };
    if p.level != lid {
        return;
    }
    let world = &server.level(lid).world;
    for raw in positions {
        let pos = mc_data::math::BlockPos::new(raw[0], raw[1], raw[2]);
        let state = world.block_state(pos);
        p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos, state });
        if let Some(be) = world.block_entity(pos) {
            let be_id = be.get_str("id").unwrap_or("minecraft:chest");
            if let Some(entity_type) =
                mc_data::registry::protocol_id("minecraft:block_entity_type", be_id)
            {
                p.conn.send(
                    wp::BlockEntityData::ID,
                    &wp::BlockEntityData {
                        pos,
                        entity_type,
                        tag: be.clone(),
                    },
                );
            }
        }
    }
}

/// Map a Java `minecraft:enchantment` identifier to its Bedrock numeric enchantment ID.
/// The single name table lives with the Bedrock bridge's applied-item encoding
/// (`java_enchantment_id_to_bedrock_id`) so the preview options built here can
/// never drift from the enchantments the resulting item shows.
fn java_enchant_name_to_bedrock_id(name: &str) -> Option<u8> {
    beichen_bedrock::bridge::tables::java_enchantment_name_to_bedrock_id(name)
        .and_then(|id| u8::try_from(id).ok())
}

fn send_bedrock_enchant_options_for_menu(conn: &beichen_net::ConnHandle, menu: &Menu) {
    if !conn.is_bedrock()
        || !matches!(menu.kind, beichen_menu::MenuKind::Enchant { .. })
        || menu.data.len() < 10
    {
        return;
    }
    let mut opts = Vec::with_capacity(3);
    for i in 0..3 {
        let cost = menu.data[i];
        if cost <= 0 {
            continue;
        }
        let clue_id = menu.data[4 + i];
        let clue_lvl = menu.data[7 + i].max(1).min(u8::MAX as i32) as u8;
        let mut enchantments = Vec::new();
        if clue_id >= 0
            && let Some(name) = beichen_menu::enchant::enchantment_name(clue_id)
            && let Some(br_id) = java_enchant_name_to_bedrock_id(&name)
        {
            enchantments.push((br_id, clue_lvl));
        }
        opts.push(beichen_net::BedrockEnchantOptionData {
            cost: cost as u32,
            slot_flags: 1,
            enchantments,
            name: String::new(),
            recipe_network_id: (i + 1) as u32,
        });
    }
    conn.send_bedrock(beichen_net::BedrockOutboundEvent::EnchantOptions(opts));
}

/// Emit `PlayerEnchantOptions` for `player_id` when an enchanting menu is open on a Bedrock client.
pub fn send_bedrock_enchant_options(server: &beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else {
        return;
    };
    if let Some(menu) = p.open_menu.as_ref() {
        send_bedrock_enchant_options_for_menu(&p.conn, menu);
    }
}

/// Synchronize Java remote slot mirrors after a Bedrock `ItemStackRequest` succeeds so
/// end-of-tick `broadcast_open_menu` / `broadcast_inventory` does not re-send slots and
/// clobber Bedrock's fresh `stack_network_id`s.
pub fn sync_bedrock_remote_after_stack_request(p: &mut beichen_player::Player) {
    for i in 0..p.inventory.slots.len() {
        let stack = match i {
            0 => &p.craft_result,
            1..=4 => &p.craft_grid[i - 1],
            _ => &p.inventory.slots[i],
        };
        if let Some(rem) = p.inventory.remote_slots.get_mut(i) {
            force_remote(rem, stack);
        }
    }
    force_remote(&mut p.inventory.remote_carried, &p.inventory.carried);
    p.inventory.dirty.clear();
    if let Some(menu) = p.open_menu.as_mut() {
        for (i, desc) in menu.slots.iter().enumerate() {
            // Keep Crafter preview result slot unmasked so `broadcast_open_menu` pushes
            // newly computed preview outputs after Bedrock grid edits.
            if desc.kind == beichen_menu::SlotKind::CrafterResult {
                continue;
            }
            let stack = match desc.backing {
                beichen_menu::Backing::Inv(flat) => &p.inventory.slots[flat],
                beichen_menu::Backing::Local(local) => &menu.locals[local],
            };
            if let Some(rem) = menu.remote_slots.get_mut(i) {
                force_remote(rem, stack);
            }
        }
        force_remote(&mut menu.remote_carried, &menu.carried);
    }
}

/// Handle a Bedrock `LecternUpdate` when the client interacts with a lectern block
/// before or without an open server-side `LecternMenu` (validating reach & loaded lectern state).
pub fn handle_bedrock_lectern_direct(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    button: i32,
) {
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else {
        return;
    };
    if !reach.within_block(
        pos,
        beichen_combat::interaction_range::BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER,
    ) {
        return;
    }
    let level = server.player_level(player_id);
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:lectern" || state.property("has_book") != Some("true") {
        return;
    }
    let has_other_menu = server
        .players()
        .players
        .get(&player_id)
        .is_some_and(|p| p.open_menu.is_some());
    if has_other_menu {
        return;
    }
    let (book, page) = server
        .level(level)
        .world
        .lectern(pos)
        .map(|l| (l.book.clone().unwrap_or_else(beichen_menu::empty_stack), l.page))
        .unwrap_or_else(|| (beichen_menu::empty_stack(), 0));
    if book.is_empty() {
        return;
    }
    let transient = beichen_menu::lectern::lectern_menu(pos, 0, &book, page);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.open_menu = Some(transient);
    }
    crate::lectern::click_button(server, player_id, button);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        if p.open_menu
            .as_ref()
            .is_some_and(|m| m.id == 0 && matches!(m.kind, beichen_menu::MenuKind::Lectern { pos: mp } if mp == pos))
        {
            p.open_menu = None;
        }
    }
    if button == beichen_menu::lectern::BUTTON_TAKE_BOOK {
        broadcast_inventory(server, player_id);
    }
}

/// Flush all block-backed, entity-backed, and team-backed menus after a Bedrock `ItemStackRequest`.
pub fn flush_bedrock_open_menu(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    mount_equip_before: Option<(Slot, Slot)>,
) {
    crate::brewing::flush_open(server, player_id);
    crate::furnace::flush_open(server, player_id);
    crate::containers::flush_ender_chest(server, player_id);
    crate::containers::flush_shulker(server, player_id);
    crate::containers::flush_item_block(server, player_id);
    crate::containers::flush_chest(server, player_id);
    crate::lectern::flush_open(server, player_id);
    if let Some(open) = server
        .players()
        .players
        .get(&player_id)
        .and_then(|p| p.open_menu.clone())
    {
        crate::containers::pulse_menu_containers(server, player_id, &open);
    }
    server.merchant_apply_menu_events(player_id);
    crate::vehicle::interact::flush_entity_chest(server, player_id);
    crate::vehicle::interact::flush_mount_inventory(server, player_id, mount_equip_before);
    server.sync_team_inventory(player_id, false);
    notify_gui_click_applied(server, player_id);
}

/// Fire the plugin `on_gui_click` hook for Bedrock interactions on `MenuKind::Gui` / `FreeGui`.
/// Returns `true` if `execute_request` should proceed (`FreeGui` with `Allow`), or `false`
/// for read-only `Gui` / cancelled / closed actions.
pub fn handle_bedrock_gui_click(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    container: i32,
    slot: i32,
    is_quick_move: bool,
) -> bool {
    let Some(p) = server.players().players.get(&player_id) else {
        return false;
    };
    let Some(menu) = p.open_menu.as_ref() else {
        return true;
    };
    if menu.id != container {
        return true;
    }
    let is_display_gui = matches!(menu.kind, beichen_menu::MenuKind::Gui { .. });
    let is_free_gui = matches!(menu.kind, beichen_menu::MenuKind::FreeGui { .. });
    if !is_display_gui && !is_free_gui {
        return true;
    }
    let gui_instance = server
        .plugin_guis()
        .get(player_id, container)
        .map(|g| g.instance);
    let input = if is_quick_move { 1 } else { 0 };
    let action = if server.listens(beichen_state::hooks::EventKind::GuiClick) {
        let mut g = server.take_game_slot();
        let a = g
            .as_mut()
            .map(|g| g.on_gui_click(server.as_host_ops_mut(), player_id, slot, input, 0))
            .unwrap_or(beichen_state::hooks::GuiClick::Cancel);
        let _ = server.swap_game_slot(g);
        a
    } else if gui_instance.is_some() && is_free_gui {
        beichen_state::hooks::GuiClick::Allow
    } else {
        beichen_state::hooks::GuiClick::Cancel
    };
    if open_menu_identity(server, player_id) != Some((container, gui_instance)) {
        return false;
    }
    match action {
        beichen_state::hooks::GuiClick::Close => {
            close_mode_gui(server, player_id, container);
            false
        }
        beichen_state::hooks::GuiClick::Cancel => false,
        beichen_state::hooks::GuiClick::Allow => !is_display_gui,
    }
}

/// Handle a Bedrock hotbar `Q` / `Ctrl+Q` drop decoded from `InventoryTransaction::Normal`.
pub fn handle_bedrock_hotbar_drop(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    slot: u8,
    count: u8,
) {
    let spectator_or_dead = server
        .players()
        .players
        .get(&player_id)
        .is_none_or(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.dead || p.health <= 0.0);
    if spectator_or_dead {
        return;
    }
    let flat = if slot < 9 {
        36 + slot as usize
    } else if slot < 36 {
        slot as usize
    } else {
        return;
    };
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
    if server.listens(beichen_state::hooks::EventKind::DropItem) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_drop_item(server.as_host_ops_mut(), player_id))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            broadcast_inventory(server, player_id);
            return;
        }
    }
    let dropped = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else {
            return;
        };
        let Some(cur) = p.inventory.slots[flat].0.as_mut() else {
            return;
        };
        if cur.is_empty() {
            return;
        }
        let take = cur.count.min(i32::from(count.max(1)));
        let mut out = cur.clone();
        out.count = take;
        cur.count -= take;
        if cur.count <= 0 {
            p.inventory.slots[flat] = Slot(None);
        }
        p.inventory.dirty.insert(flat);
        if flat == p.inventory.selected_flat() {
            p.equipment_dirty = true;
        }
        out
    };
    crate::entities::drop_item_from_player(
        server,
        player_id,
        dropped,
        false,
        true,
        crate::entities::Prediction::Predicted,
    );
    broadcast_inventory(server, player_id);
}
