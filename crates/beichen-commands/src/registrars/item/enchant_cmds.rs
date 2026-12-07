//! `/enchant` — vanilla `EnchantCommand` (26.2).
//!
//! `enchant <targets> <enchantment> [<level>]`: each living target's main-hand item gets the
//! enchantment when `Enchantment.canEnchant` (the item is in `supported_items`) and
//! `EnchantmentHelper.isEnchantmentCompatible` both hold. Players hold it in the selected
//! hotbar slot, mobs in `equipment[0]` (`EquipmentSlot.MAINHAND`).

use beichen_player::entity::store::EntData;
use crate::host::CommandHost;
use mc_protocol::item::ItemStack;
use mc_protocol::text::Text;

use crate::response::{ElementType, ResponseTracker};

use crate::{entity_display_name, item_cmds, int_min_at, lang_msg, resolve_entities, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (EnchantCommand).
const OP: u8 = 2;

/// Register `/enchant` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("enchant");
    d.require(root, OP);
    let targets = d.child(
        root,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
        OP,
    );
    let enchantment = d.child(
        targets,
        NodeKind::Argument { name: "enchantment".into(), arg: ArgumentKind::Resource { registry: "minecraft:enchantment" } },
        OP,
    );
    d.on(enchantment, OP, |ctx| enchant(ctx, 1));
    // `IntegerArgumentType.integer(0)` (EnchantCommand).
    let level = d.child(enchantment, NodeKind::Argument { name: "level".into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: None } }, OP);
    d.on(level, OP, |ctx| {
        let level = int_min_at(ctx, 2, 0)?;
        enchant(ctx, level)
    });
}

/// `EnchantCommand.enchant` (EnchantCommand).
fn enchant(ctx: &mut CommandCtx, level: i32) -> Result<(), String> {
    // One `Arc` clone so the borrow outlives the `&mut ctx` calls below.
    let registry = ctx.server.core().enchantments.clone();
    // `ResourceArgument.resource(Registries.ENCHANTMENT)`: an unknown id is a parse error, with no callback (`ResourceArgument`).
    let raw_enchantment = crate::resource_at(ctx, 1, "minecraft:enchantment", |id| registry.get(id).is_some())?;
    let def = registry.get(&raw_enchantment).ok_or_else(|| lang_msg("argument.id.unknown", &[&raw_enchantment]))?;
    let name = def.name.as_str();
    let max_level = def.max_level;
    if ctx.server.core().knobs.purpur.enchantment_clamp_levels && level > max_level {
        return Err(lang_msg("commands.enchant.failed.level", &[&level.to_string(), &max_level.to_string()]));
    }
    let raw_targets = ctx.parsed.args[0].clone();
    let targets = resolve_entities(ctx, &raw_targets)?;
    let single = targets.len() == 1;

    // `CommandResponseTracker<Entity>` (EnchantCommand): only the targets that took the
    // enchantment are tracked.
    let mut response = ResponseTracker::new();
    for &eid in &targets {
        let target_name = entity_display_name(ctx.server, eid).to_plain();
        let Some(held) = held_item(ctx.server, eid) else {
            // Not `LivingEntity`: only a single target is an error (EnchantCommand).
            if single {
                return Err(lang_msg("commands.enchant.failed.entity", &[&target_name]));
            }
            continue;
        };
        if held.is_empty() {
            if single {
                return Err(lang_msg("commands.enchant.failed.itemless", &[&target_name]));
            }
            continue;
        }
        // `Enchantment.canEnchant(item)` (`Enchantment`)
        // — the shared applicability predicate every enchanting source uses
        // (`supported_items` admits the item).
        let can_enchant = def.is_supported_item(held.item);
        // `EnchantmentHelper.isEnchantmentCompatible(getEnchantmentsForCrafting(item), holder)`.
        let existing: Option<Vec<&str>> = beichen_menu::enchantments_for_crafting(&held)
            .iter()
            .map(|(id, _)| registry.name_of(*id))
            .collect();
        let compatible = existing.is_some_and(|names| mc_rules::enchant::is_enchantment_compatible(&registry, &names, name));
        if can_enchant && compatible {
            let mut out = held.clone();
            // `ItemStack.enchant` → `ItemEnchantments.Mutable.upgrade` (ItemEnchantments):
            // a level of 0 adds nothing.
            if level > 0 {
                let sid = registry
                    .id_of(name)
                    .ok_or_else(|| lang_msg("argument.id.unknown", &[name]))?;
                beichen_menu::enchant(&mut out, sid, level);
            }
            set_held_item(ctx.server, eid, out);
            response.track(eid, 1);
        } else if single {
            // `ERROR_INCOMPATIBLE.create(item.getHoverName().getString())` (EnchantCommand): no brackets.
            let item_name = item_cmds::item_hover_name(&held).to_plain();
            return Err(lang_msg("commands.enchant.failed.incompatible", &[&item_name]));
        }
    }

    // `tracker.sendFeedback` (EnchantCommand): none tracked → `commands.enchant.failed`
    // (`RESPONSE_ENCHANT`); otherwise single names the target, multiple counts them.
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.enchant.failed", &[]));
    }
    let full = enchantment_full_name(name, level, max_level);
    let server = &*ctx.server;
    let message = response.dispatch(
        ElementType::NonZero,
        |e, _| {
            Text::translatable_with(
                "commands.enchant.success.single",
                vec![Text::literal(full.clone()), entity_display_name(server, *e)],
            )
        },
        |n, _| {
            Text::translatable_with(
                "commands.enchant.success.multiple",
                vec![Text::literal(full.clone()), Text::literal(n.to_string())],
            )
        },
    );
    // `return tracker.sendFeedback(...)` (EnchantCommand): the tracked total is the count enchanted.
    ctx.result = Some((true, response.total_value()));
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}

/// The stack a target holds in its main hand, or `None` when the target is not living.
fn held_item(server: &dyn CommandHost, eid: i32) -> Option<ItemStack> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(beichen_menu::slot_item(p.inventory.main_hand()));
    }
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => Some(mob.living.equipment[0].clone()),
        _ => None,
    }
}

/// Writes the main-hand stack back (the same slots `held_item` reads).
fn set_held_item(server: &mut dyn CommandHost, eid: i32, stack: ItemStack) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        let flat = 36 + p.inventory.selected as usize;
        p.inventory.slots[flat] = beichen_menu::to_slot(stack);
        p.inventory.dirty.insert(flat);
        p.equipment_dirty = true;
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.living.equipment[0] = stack;
        }
    }
}



/// `Enchantment.getFullname` (Enchantment): the description, plus the roman level
/// unless the enchantment is level 1 of a max-1 enchantment.
fn enchantment_full_name(name: &str, level: i32, max_level: i32) -> String {
    let mut out = lang_msg(&format!("enchantment.{}", name.replace(':', ".")), &[]);
    if level != 1 || max_level != 1 {
        out.push(' ');
        out.push_str(&lang_msg(&format!("enchantment.level.{level}"), &[]));
    }
    out
}
