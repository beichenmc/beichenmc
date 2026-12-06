//! `/clear` — `ClearInventoryCommands` (26.3).
//!
//! `clear [targets] [item] [maxCount]`: remove, or with `maxCount` 0 only count, the
//! matching items of each target player. The walk follows
//! `Inventory.clearOrCountMatchingItems` (Inventory): the `Inventory`
//! container (hotbar and main, then the feet/legs/chest/head/offhand equipment slots),
//! the 2x2 craft grid, then the cursor. `maxCount` is a budget shared across that walk;
//! a negative budget (no `maxCount`) removes everything that matches.

use mc_protocol::text::Text;

use crate::item_cmds;
use crate::item_predicate::{self, ItemPredicate};
use crate::response::{ElementType, ResponseTracker};
use crate::{entity_display_name, lang_msg, player_cmds, players_targets, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `/clear` is a game-master command (`Commands.LEVEL_GAMEMASTERS`).
const OP: u8 = 2;

pub fn register(d: &mut Dispatcher) {
    let clear = d.literal("clear");
    d.on(clear, OP, clear_handler);
    let targets = d.child(
        clear,
        NodeKind::Argument {
            name: "targets".into(),
            arg: ArgumentKind::Entity { single: false, players_only: true },
        },
        OP,
    );
    d.on(targets, OP, clear_handler);
    let item = d.child(
        targets,
        NodeKind::Argument { name: "item".into(), arg: ArgumentKind::ItemPredicate },
        OP,
    );
    d.on(item, OP, clear_handler);
    let max = d.child(
        item,
        NodeKind::Argument { name: "maxCount".into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: None } },
        OP,
    );
    d.on(max, OP, clear_handler);
}

/// The four forms share one handler: `args` holds whichever of `targets`, `item`
/// and `maxCount` were typed.
fn clear_handler(ctx: &mut CommandCtx) -> Result<(), String> {
    let args = ctx.parsed.args.clone();
    let predicate = match args.get(1) {
        Some(text) => item_predicate::parse(text)?,
        None => item_predicate::parse("*")?,
    };
    let max = match args.get(2) {
        Some(text) => {
            let n: i32 = text.parse().map_err(|_| lang_msg("argument.integer.low", &["0", text]))?;
            if n < 0 {
                return Err(lang_msg("argument.integer.low", &["0", &n.to_string()]));
            }
            n
        }
        None => -1,
    };
    let targets = match args.first() {
        Some(raw) => players_targets(ctx, raw)?,
        None => match ctx.player {
            Some(id) => vec![id],
            None => return Err("Only players can use /clear without a target".into()),
        },
    };
    clear_players(ctx, &targets, &predicate, max)
}

/// `ClearInventoryCommands.clearInventory`: clear or count the matching items of
/// each target, then report the total. `counting_only` is `maxCount == 0`.
fn clear_players(ctx: &mut CommandCtx, targets: &[i32], predicate: &ItemPredicate, max: i32) -> Result<(), String> {
    let counting_only = max == 0;
    // `CommandResponseTracker<ServerPlayer>` (ClearInventoryCommands): each target is tracked
    // with the count it cleared or counted.
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for &pid in targets {
        let count = ctx.server.clear_or_count_matching_items(
            pid, predicate, counting_only, max,
        );
        if !counting_only {
            // `inventoryMenu.slotsChanged(inventory)` then `containerMenu.broadcastChanges()`
            // (vanilla broadcasts first). Rust has no per-tick menu broadcast, so a
            // removal recomputes the result before the diff goes out. An unchanged result is not
            // recomputed: `recompute_craft_grid` force-sends slot 0 (`flush_inventory_result_sends`,
            // inventory.rs:2047), which vanilla's `broadcastChanges` diff never sends.
            if count > 0 {
                item_cmds::recompute_craft_grid(ctx.server, pid);
            }
            item_cmds::broadcast_menu_changes(ctx.server, pid);
        }
        tracker.track(pid, count);
    }
    // `tracker.totalValue() == 0` → `dispatch(ElementType.ANY, ERROR_DISPATCH)`: the one
    // target by name, else the tracked count.
    if tracker.total_value() == 0 {
        let err = tracker.dispatch(
            ElementType::Any,
            |&pid, _| Text::translatable_with("clear.failed.single", vec![entity_display_name(ctx.server, pid)]),
            |n, _| Text::translatable_with("clear.failed.multiple", vec![num(n)]),
        );
        return Err(err.to_plain());
    }
    // `sendFeedback(source, true, NON_ZERO, maxCount == 0 ? RESPONSE_TEST : RESPONSE_CLEAR)`:
    // the one target that counted by name, else the number of targets that counted.
    let key = if counting_only { "commands.clear.test" } else { "commands.clear.success" };
    let message = tracker.dispatch(
        ElementType::NonZero,
        |&pid, total| {
            Text::translatable_with(format!("{key}.single"), vec![num(total), entity_display_name(ctx.server, pid)])
        },
        |n, total| Text::translatable_with(format!("{key}.multiple"), vec![num(total), num(n)]),
    );
    let total = tracker.total_value();
    player_cmds::send_success(ctx, message);
    ctx.result = Some((true, total));
    Ok(())
}

fn num(n: impl std::fmt::Display) -> Text {
    Text::literal(n.to_string())
}
