//! `/bossbar` — `BossBarCommands` (`commands
//! BossBarCommands`) over the port's `BossBar` packet type, plus the
//! `CustomBossEvents` saved data the `execute store … bossbar` sink writes.
//!
//! `CustomBossEvent` (`server/bossevents/CustomBossEvent`) adds a
//! `value`/`max` pair on top of `ServerBossEvent`: `progress` is always
//! `clamp(value / max, 0, 1)`, `max` defaults to 100
//! and `create` mints an insecure UUID (`CustomBossEvents`).

use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::Text;
use mc_protocol::Identifier;

pub use beichen_state::custom_bossbars::{
    BOSS_EVENTS_FILE, CustomBossBar, CustomBossEvents, color_by_name, color_name, load,
    overlay_by_name, overlay_name, save,
};

use crate::{lang_msg, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_state::boss_bar::BossBar;

/// `BossBarCommands.ERROR_DOESNT_EXIST` (`BossBarCommands`).
fn error_unknown(id: &Identifier) -> String {
    lang_msg("commands.bossbar.unknown", &[&id.to_string()])
}

/// `BossBarCommands.getBossBar` (`BossBarCommands`).
fn bar<'a>(ctx: &'a CommandCtx, id: &Identifier) -> Result<&'a CustomBossBar, String> {
    ctx.server.players().custom_bossbars.get(id).ok_or_else(|| error_unknown(id))
}

/// `BossBarCommands.register` (`BossBarCommands`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("bossbar");
    d.require(root, 2);

    // `add <id> <name>` (`BossBarCommands`).
    let add = d.child(root, NodeKind::Literal("add".into()), 2);
    let add_id = d.child(add, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, 2);
    let add_name = d.child(add_id, NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Component }, 2);
    d.on(add_name, 2, add_bar);

    // `remove <id>` (`BossBarCommands`).
    let remove = d.child(root, NodeKind::Literal("remove".into()), 2);
    let remove_id = d.child(remove, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, 2);
    d.ask_server(remove_id);
    d.on(remove_id, 2, remove_bar);

    // `list` (`BossBarCommands`).
    let list = d.child(root, NodeKind::Literal("list".into()), 2);
    d.on(list, 2, list_bars);

    // `set <id> …` (`BossBarCommands`).
    let set = d.child(root, NodeKind::Literal("set".into()), 2);
    let set_id = d.child(set, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, 2);
    d.ask_server(set_id);
    let set_name = d.child(set_id, NodeKind::Literal("name".into()), 2);
    let set_name_arg = d.child(set_name, NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Component }, 2);
    d.on(set_name_arg, 2, set_name_bar);
    let color = d.child(set_id, NodeKind::Literal("color".into()), 2);
    for (lit, col) in [
        ("pink", up::BossBarColor::Pink),
        ("blue", up::BossBarColor::Blue),
        ("red", up::BossBarColor::Red),
        ("green", up::BossBarColor::Green),
        ("yellow", up::BossBarColor::Yellow),
        ("purple", up::BossBarColor::Purple),
        ("white", up::BossBarColor::White),
    ] {
        let c = d.child(color, NodeKind::Literal(lit.into()), 2);
        d.on(c, 2, move |ctx| set_color(ctx, col));
    }
    let style = d.child(set_id, NodeKind::Literal("style".into()), 2);
    for (lit, ov) in [
        ("progress", up::BossBarOverlay::Progress),
        ("notched_6", up::BossBarOverlay::Notched6),
        ("notched_10", up::BossBarOverlay::Notched10),
        ("notched_12", up::BossBarOverlay::Notched12),
        ("notched_20", up::BossBarOverlay::Notched20),
    ] {
        let s = d.child(style, NodeKind::Literal(lit.into()), 2);
        d.on(s, 2, move |ctx| set_style(ctx, ov));
    }
    let value = d.child(set_id, NodeKind::Literal("value".into()), 2);
    let value_arg = d.child(value, NodeKind::Argument { name: "value".into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: None } }, 2);
    d.on(value_arg, 2, set_value_bar);
    let max = d.child(set_id, NodeKind::Literal("max".into()), 2);
    let max_arg = d.child(max, NodeKind::Argument { name: "max".into(), arg: ArgumentKind::IntegerRange { min: Some(1), max: None } }, 2);
    d.on(max_arg, 2, set_max_bar);
    let visible = d.child(set_id, NodeKind::Literal("visible".into()), 2);
    let visible_arg = d.child(visible, NodeKind::Argument { name: "visible".into(), arg: ArgumentKind::Bool }, 2);
    d.on(visible_arg, 2, set_visible_bar);
    let players = d.child(set_id, NodeKind::Literal("players".into()), 2);
    d.on(players, 2, |ctx| set_players(ctx, false));
    let players_arg = d.child(players, NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } }, 2);
    d.on(players_arg, 2, |ctx| set_players(ctx, true));

    // `get <id> value|max|visible|players` (`BossBarCommands`).
    let get = d.child(root, NodeKind::Literal("get".into()), 2);
    let get_id = d.child(get, NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation }, 2);
    d.ask_server(get_id);
    let get_value = d.child(get_id, NodeKind::Literal("value".into()), 2);
    d.on(get_value, 2, |ctx| get_field(ctx, "value"));
    let get_max = d.child(get_id, NodeKind::Literal("max".into()), 2);
    d.on(get_max, 2, |ctx| get_field(ctx, "max"));
    let get_visible = d.child(get_id, NodeKind::Literal("visible".into()), 2);
    d.on(get_visible, 2, |ctx| get_field(ctx, "visible"));
    let get_players = d.child(get_id, NodeKind::Literal("players".into()), 2);
    d.on(get_players, 2, |ctx| get_field(ctx, "players"));
}

/// The `id` capture of a `/bossbar` dispatch (`ctx.parsed.args[0]`).
fn id_of(ctx: &CommandCtx) -> Result<Identifier, String> {
    let raw = ctx.parsed.args.first().cloned().unwrap_or_default();
    raw.parse::<Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))
}

/// `BossBarCommands.createBar` (`BossBarCommands`).
fn add_bar(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_of(ctx)?;
    let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
    let name = component(&raw);
    if ctx.server.players().custom_bossbars.get(&id).is_some() {
        return Err(lang_msg("commands.bossbar.create.failed", &[&id.to_string()]));
    }
    // `Mth.createInsecureUUID(random)` (`Mth`).
    let draw = |n: u64| {
        let mut seed = ctx.server.core().tick_count.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(n);
        seed ^= seed >> 33;
        seed = seed.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        seed ^= seed >> 33;
        seed as i64
    };
    let uuid = BossBar::insecure_uuid(draw(1), draw(2));
    let name = ctx.server.players_mut().custom_bossbars.create(id, name, uuid).display_name();
    ctx.output.push(lang_msg("commands.bossbar.create.success", &[&name]));
    ctx.result = Some((true, 1));
    Ok(())
}

/// `BossBarCommands.removeBar` (`BossBarCommands`): `bossBar.removeAllPlayers()` runs
/// first, which sends the boss-event remove packet to every subscriber
/// (`ServerBossEvent.removeAllPlayers`), then the store drops the record; the command returns the
/// number of bars left (`events.getEvents().size()`).
fn remove_bar(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_of(ctx)?;
    let name = bar(ctx, &id)?.display_name();
    let removed = ctx.server.players_mut().custom_bossbars.take(&id);
    if let Some(mut b) = removed {
        b.bar.remove_all(ctx.server.players());
    }
    ctx.server.players_mut().custom_bossbars.remove(&id);
    let count = ctx.server.players().custom_bossbars.bars.len();
    ctx.output.push(lang_msg("commands.bossbar.remove.success", &[&name]));
    ctx.result = Some((true, count as i32));
    Ok(())
}

/// `BossBarCommands.listBars` (`BossBarCommands`).
fn list_bars(ctx: &mut CommandCtx) -> Result<(), String> {
    let names: Vec<String> = ctx.server.players().custom_bossbars.bars.iter().map(|b| b.display_name()).collect();
    if names.is_empty() {
        ctx.output.push(lang_msg("commands.bossbar.list.bars.none", &[]));
    } else {
        ctx.output.push(lang_msg(
            "commands.bossbar.list.bars.some",
            &[&names.len().to_string(), &names.join(", ")],
        ));
    }
    ctx.result = Some((true, names.len() as i32));
    Ok(())
}

/// `BossBarCommands.setName` (`BossBarCommands`).
fn set_name_bar(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_of(ctx)?;
    let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
    let name = component(&raw);
    let bar = ctx
        .server
        .players_mut().custom_bossbars
        .get_mut(&id)
        .ok_or_else(|| error_unknown(&id))?;
    if bar.bar.name == name {
        return Err(lang_msg("commands.bossbar.set.name.unchanged", &[]));
    }
    bar.bar.name = name.clone();
    let display = format!("[{}]", name.to_plain());
    ctx.output.push(lang_msg("commands.bossbar.set.name.success", &[&display]));
    ctx.result = Some((true, 0));
    Ok(())
}

/// `BossBarCommands.setColor` (`BossBarCommands`).
fn set_color(ctx: &mut CommandCtx, color: up::BossBarColor) -> Result<(), String> {
    let id = id_of(ctx)?;
    let bar = ctx
        .server
        .players_mut().custom_bossbars
        .get_mut(&id)
        .ok_or_else(|| error_unknown(&id))?;
    if bar.bar.color == color {
        return Err(lang_msg("commands.bossbar.set.color.unchanged", &[]));
    }
    bar.bar.color = color;
    let name = format!("[{}]", bar.bar.name.to_plain());
    ctx.output.push(lang_msg("commands.bossbar.set.color.success", &[&name]));
    ctx.result = Some((true, 0));
    Ok(())
}

/// `BossBarCommands.setStyle` (`BossBarCommands`).
fn set_style(ctx: &mut CommandCtx, overlay: up::BossBarOverlay) -> Result<(), String> {
    let id = id_of(ctx)?;
    let bar = ctx
        .server
        .players_mut().custom_bossbars
        .get_mut(&id)
        .ok_or_else(|| error_unknown(&id))?;
    if bar.bar.overlay == overlay {
        return Err(lang_msg("commands.bossbar.set.style.unchanged", &[]));
    }
    bar.bar.overlay = overlay;
    let name = format!("[{}]", bar.bar.name.to_plain());
    ctx.output.push(lang_msg("commands.bossbar.set.style.success", &[&name]));
    ctx.result = Some((true, 0));
    Ok(())
}

/// `BossBarCommands.setValue` (`BossBarCommands`).
fn set_value_bar(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_of(ctx)?;
    let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
    let value = raw.parse::<i32>().map_err(|_| lang_msg("parsing.int.invalid", &[&raw]))?;
    let bar = ctx
        .server
        .players_mut().custom_bossbars
        .get_mut(&id)
        .ok_or_else(|| error_unknown(&id))?;
    if bar.value == value {
        return Err(lang_msg("commands.bossbar.set.value.unchanged", &[]));
    }
    bar.set_value(value);
    let name = format!("[{}]", bar.bar.name.to_plain());
    ctx.output.push(lang_msg("commands.bossbar.set.value.success", &[&name, &value.to_string()]));
    ctx.result = Some((true, value));
    Ok(())
}

/// `BossBarCommands.setMax` (`BossBarCommands`).
fn set_max_bar(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_of(ctx)?;
    let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
    let value = raw.parse::<i32>().map_err(|_| lang_msg("parsing.int.invalid", &[&raw]))?;
    let bar = ctx
        .server
        .players_mut().custom_bossbars
        .get_mut(&id)
        .ok_or_else(|| error_unknown(&id))?;
    if bar.max == value {
        return Err(lang_msg("commands.bossbar.set.max.unchanged", &[]));
    }
    bar.set_max(value);
    let name = format!("[{}]", bar.bar.name.to_plain());
    ctx.output.push(lang_msg("commands.bossbar.set.max.success", &[&name, &value.to_string()]));
    ctx.result = Some((true, value));
    Ok(())
}

/// `BossBarCommands.setVisible` (`BossBarCommands`).
fn set_visible_bar(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_of(ctx)?;
    let visible = ctx.parsed.args.last().map(|s| s == "true").unwrap_or(false);
    let bar = ctx
        .server
        .players_mut().custom_bossbars
        .get_mut(&id)
        .ok_or_else(|| error_unknown(&id))?;
    if bar.bar.visible == visible {
        return Err(lang_msg(
            if visible { "commands.bossbar.set.visibility.unchanged.visible" } else { "commands.bossbar.set.visibility.unchanged.hidden" },
            &[],
        ));
    }
    bar.bar.visible = visible;
    let name = format!("[{}]", bar.bar.name.to_plain());
    ctx.output.push(lang_msg(
        if visible { "commands.bossbar.set.visible.success.visible" } else { "commands.bossbar.set.visible.success.hidden" },
        &[&name],
    ));
    ctx.result = Some((true, 0));
    Ok(())
}

/// `BossBarCommands.setPlayers` (`BossBarCommands`).
fn set_players(ctx: &mut CommandCtx, with_targets: bool) -> Result<(), String> {
    let id = id_of(ctx)?;
    let targets: Vec<i32> = if with_targets {
        let raw = ctx.parsed.args.get(1).cloned().unwrap_or_default();
        if crate::selectors::EntitySelector::is_selector(&raw) {
            let sel = crate::selectors::EntitySelector::parse(&raw)?;
            sel.resolve(ctx)?.into_iter().map(|m| m.id).collect()
        } else {
            ctx.server.find_player(&raw).into_iter().collect()
        }
    } else {
        Vec::new()
    };
    let Some(bar) = ctx.server.players_mut().custom_bossbars.get_mut(&id) else {
        return Err(error_unknown(&id));
    };
    let changed = bar.bar.players != targets;
    if !changed {
        return Err(lang_msg("commands.bossbar.set.players.unchanged", &[]));
    }
    bar.bar.players = targets.clone();
    let name = format!("[{}]", bar.bar.name.to_plain());
    if targets.is_empty() {
        ctx.output.push(lang_msg("commands.bossbar.set.players.success.none", &[&name]));
    } else {
        let list: Vec<String> = targets
            .iter()
            .filter_map(|eid| ctx.server.players().players.get(eid).map(|p| p.identity.name.clone()))
            .collect();
        ctx.output.push(lang_msg(
            "commands.bossbar.set.players.success.some",
            &[&name, &targets.len().to_string(), &list.join(", ")],
        ));
    }
    ctx.result = Some((true, targets.len() as i32));
    Ok(())
}

/// `BossBarCommands.getValue` (`BossBarCommands`), `getMax` (`BossBarCommands`),
/// `getVisible` (`BossBarCommands`) and `getPlayers` (`BossBarCommands`): the four
/// `get` branches of `BossBarCommands.register`, sharing one reply shape.
fn get_field(ctx: &mut CommandCtx, field: &str) -> Result<(), String> {
    let id = id_of(ctx)?;
    let bar = bar(ctx, &id)?;
    let name = bar.display_name();
    let line = match field {
        "value" => lang_msg("commands.bossbar.get.value", &[&name, &bar.value.to_string()]),
        "max" => lang_msg("commands.bossbar.get.max", &[&name, &bar.max.to_string()]),
        "visible" => lang_msg(
            if bar.bar.visible { "commands.bossbar.get.visible.visible" } else { "commands.bossbar.get.visible.hidden" },
            &[&name],
        ),
        _ => {
            if bar.bar.players.is_empty() {
                lang_msg("commands.bossbar.get.players.none", &[&name])
            } else {
                let list: Vec<String> = bar
                    .bar
                    .players
                    .iter()
                    .filter_map(|eid| ctx.server.players().players.get(eid).map(|p| p.identity.name.clone()))
                    .collect();
                lang_msg(
                    "commands.bossbar.get.players.some",
                    &[&name, &bar.bar.players.len().to_string(), &list.join(", ")],
                )
            }
        }
    };
    ctx.result = Some((true, match field {
        "value" => bar.value,
        "max" => bar.max,
        "visible" => i32::from(bar.bar.visible),
        _ => bar.bar.players.len() as i32,
    }));
    ctx.output.push(line);
    Ok(())
}

/// `ComponentArgument.getResolvedComponent` for the port: an SNBT text
/// component, or the literal text when it does not parse as one.
fn component(raw: &str) -> Text {
    match mc_nbt::snbt::parse(raw) {
        Ok(tag) => Text::from_nbt(&tag).unwrap_or_else(|_| Text::literal(raw)),
        Err(_) => Text::literal(raw),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> CustomBossBar {
        CustomBossBar::new("test:b".parse().unwrap(), Text::literal("b"), uuid::Uuid::nil())
    }

    /// R6-75: `setValue`/`setMax` store `Mth.clamp((float)value / max, 0.0F, 1.0F)` with no `max == 0` guard
    /// (`CustomBossEvent`; `Mth.clamp(float)` is `value < min ? min : Math.min(value, max)`,
    /// `Mth`): a positive value over 0 is +Infinity and clamps to 1.0, a negative one to 0.0, and
    /// 0 / 0 is NaN, which neither comparison catches. A saved `Max: 0` reaches `setMax(0)` on load
    /// (`CustomBossEvent`).
    #[test]
    fn progress_over_a_zero_max_follows_the_float_division() {
        let mut b = bar();
        b.set_value(5);
        b.set_max(0);
        assert_eq!(b.bar.progress, 1.0);
        b.set_value(-5);
        assert_eq!(b.bar.progress, 0.0);
        b.set_value(0);
        assert!(b.bar.progress.is_nan());
        b.set_max(10);
        b.set_value(25);
        assert_eq!(b.bar.progress, 1.0);
        b.set_value(5);
        assert_eq!(b.bar.progress, 0.5);
        b.set_value(-3);
        assert_eq!(b.bar.progress, 0.0);
    }
}
