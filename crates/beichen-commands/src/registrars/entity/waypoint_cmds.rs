//! `/waypoint` — `WaypointCommand`.
//!
//! Vanilla's waypoints are the locator-bar transmitters of a level
//! (`ServerWaypointManager`, `server/waypoints/ServerWaypointManager`):
//! every tracked `WaypointTransmitter` (a player, or an entity that transmits)
//! keeps a per-receiver `Connection` that sends
//! `ClientboundTrackedWaypointPacket` TRACK/UPDATE/UNTRACK messages. A
//! connection exists only when the locator bar is enabled for the receiver and
//! the source is not `doesSourceIgnoreReceiver` in range
//! (`WaypointTransmitter`), and breaks once the source's chunk is
//! inside the receiver's view (`isChunkVisible`), so `list` and the packets
//! both run those gates.
//!
//! The port keys the manager by level (`Level.getWaypointManager`): one table
//! of `WaypointSource` (entity id + icon) per dimension. `/waypoint modify`
//! untracks, edits the icon and re-tracks the source
//! (`WaypointCommand`), which re-sends TRACK with the new icon.

use mc_protocol::packets::tracked_waypoint::{STYLE_BOWTIE, STYLE_DEFAULT};
use mc_protocol::text::Text;
use uuid::Uuid;

pub use beichen_state::waypoints::{WaypointIcon, WaypointManager, WaypointSource};

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use crate::host::CommandHost;

/// `Commands.LEVEL_GAMEMASTERS`.
const GAMEMASTERS: u8 = 2;

/// `WaypointCommand.register` (`WaypointCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("waypoint");
    d.require(root, GAMEMASTERS);
    let list = d.child(root, NodeKind::Literal("list".into()), GAMEMASTERS);
    d.on(list, GAMEMASTERS, list_waypoints);
    let modify = d.child(root, NodeKind::Literal("modify".into()), GAMEMASTERS);
    let target = d.child(
        modify,
        NodeKind::Argument {
            name: "waypoint".into(),
            arg: ArgumentKind::Entity { single: true, players_only: false },
        },
        GAMEMASTERS,
    );
    // `modify <waypoint> color <teamColor>` (`WaypointCommand`), `color hex <color>` (`WaypointCommand`)
    // and `color reset` (`resetWaypointColor`, `WaypointCommand`). The literal children come
    // first: children match in insertion order, and the team-color argument
    // would otherwise swallow `reset`/`hex` as a colour name.
    let color = d.child(target, NodeKind::Literal("color".into()), GAMEMASTERS);
    let reset = d.child(color, NodeKind::Literal("reset".into()), GAMEMASTERS);
    d.on(reset, GAMEMASTERS, |ctx| {
        let eid = waypoint_at(ctx)?;
        mutate_icon(ctx, eid, |icon| icon.color = None);
        player_cmds::send_feedback(
            ctx,
            Text::literal(lang_msg("commands.waypoint.modify.color.reset", &[])),
        );
        ctx.result = Some((true, 0));
        Ok(())
    });
    let hex = d.child(color, NodeKind::Literal("hex".into()), GAMEMASTERS);
    let hex_color = d.child(
        hex,
        NodeKind::Argument { name: "color".into(), arg: ArgumentKind::HexColor },
        GAMEMASTERS,
    );
    d.on(hex_color, GAMEMASTERS, |ctx| {
        let raw = ctx.parsed.args.get(1).cloned().unwrap_or_default();
        let rgb = parse_hex_color(&raw)?;
        set_color(ctx, rgb, None)
    });
    let team_color = d.child(
        color,
        NodeKind::Argument { name: "color".into(), arg: ArgumentKind::TeamColor },
        GAMEMASTERS,
    );
    d.on(team_color, GAMEMASTERS, |ctx| {
        let name = ctx.parsed.args.get(1).cloned().unwrap_or_default();
        let Some(rgb) = team_color_rgb(&name) else {
            return Err(lang_msg("argument.color.invalid", &[&name]));
        };
        set_color(ctx, rgb, Some(name))
    });
    // `modify <waypoint> style reset|set <style>` (`setWaypointStyle`, `WaypointCommand`).
    let style = d.child(target, NodeKind::Literal("style".into()), GAMEMASTERS);
    let style_reset = d.child(style, NodeKind::Literal("reset".into()), GAMEMASTERS);
    d.on(style_reset, GAMEMASTERS, |ctx| {
        let eid = waypoint_at(ctx)?;
        mutate_icon(ctx, eid, |icon| icon.style = STYLE_DEFAULT.into());
        player_cmds::send_feedback(
            ctx,
            Text::literal(lang_msg("commands.waypoint.modify.style", &[])),
        );
        ctx.result = Some((true, 0));
        Ok(())
    });
    let style_set = d.child(style, NodeKind::Literal("set".into()), GAMEMASTERS);
    let style_id = d.child(
        style_set,
        NodeKind::Argument { name: "style".into(), arg: ArgumentKind::ResourceLocation },
        GAMEMASTERS,
    );
    d.on(style_id, GAMEMASTERS, |ctx| {
        let raw = ctx.parsed.args.get(1).cloned().unwrap_or_default();
        let _ = STYLE_BOWTIE;
        let style = raw.parse::<mc_protocol::Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))?;
        let eid = waypoint_at(ctx)?;
        mutate_icon(ctx, eid, |icon| icon.style = style.to_string());
        player_cmds::send_feedback(
            ctx,
            Text::literal(lang_msg("commands.waypoint.modify.style", &[])),
        );
        ctx.result = Some((true, 0));
        Ok(())
    });
}

/// `WaypointArgument.getWaypoint` (`WaypointArgument`): the target
/// must resolve to a single waypoint transmitter (here: a player or any
/// entity that can carry a locator-bar icon).
fn waypoint_at(ctx: &mut CommandCtx) -> Result<i32, String> {
    let raw = ctx.parsed.args.first().cloned().unwrap_or_default();
    let eid = crate::resolve_entity(ctx, &raw)
        .map_err(|_| lang_msg("argument.waypoint.invalid", &[]))?;
    let known = ctx.server.players().players.contains_key(&eid) || ctx.server.entity_of(eid).is_some();
    // A hidden player answers like a name that is not online, so `modify` is no presence oracle.
    if !known || ctx.source_hides(eid) {
        return Err(lang_msg("argument.waypoint.invalid", &[]));
    }
    Ok(eid)
}

/// `mutateIcon` (`WaypointCommand`): untrack, edit, re-track.
fn mutate_icon(ctx: &mut CommandCtx, eid: i32, edit: impl FnOnce(&mut WaypointIcon)) {
    let mut icon = match ctx.server.players().players.get(&eid) {
        Some(p) => p.locator_icon.clone(),
        None => {
            let level = ctx.server.entity_level(eid);
            ctx.server
                .waypoints(level)
                .sources()
                .iter()
                .find(|s| s.eid == eid)
                .map(|s| s.icon.clone())
                .unwrap_or_else(WaypointIcon::null)
        }
    };
    edit(&mut icon);
    ctx.server.waypoints_set_icon(eid, icon);
}

/// `setWaypointColor` (`WaypointCommand`, both overloads): `sendSuccess(..., false)`.
fn set_color(ctx: &mut CommandCtx, rgb: i32, team_name: Option<String>) -> Result<(), String> {
    let eid = waypoint_at(ctx)?;
    mutate_icon(ctx, eid, |icon| icon.color = Some(rgb));
    // `Component.literal(<name|hex>).withColor(...)`: the reply is the colour
    // name (team colour form) or the uppercase hex.
    let label = match team_name {
        Some(name) => name,
        None => format!("#{:06X}", rgb & 0xFF_FFFF),
    };
    player_cmds::send_feedback(
        ctx,
        Text::literal(lang_msg("commands.waypoint.modify.color", &[&label])),
    );
    ctx.result = Some((true, 0));
    Ok(())
}

/// `Commands.argument("color", HexColorArgument.hexColor())` — `#RRGGBB`,
/// the 6 hex digits required (a bare number is accepted too, like
/// `HexColorArgument`).
fn parse_hex_color(raw: &str) -> Result<i32, String> {
    let digits = raw.strip_prefix('#').unwrap_or(raw);
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(lang_msg("argument.color.invalid", &[raw]));
    }
    i32::from_str_radix(digits, 16).map_err(|_| lang_msg("argument.color.invalid", &[raw]))
}

/// `TeamColor.rgb()` for a `TeamColorArgument` name. The port's team colours
/// are the 16 chat colours (`scoreboard::TEAM_COLOR_NAMES`); `black` is the
/// darkened `-13619152` vanilla uses for waypoint icons
/// (`Waypoint`).
fn team_color_rgb(name: &str) -> Option<i32> {
    let idx = beichen_state::scoreboard::TEAM_COLOR_NAMES.iter().position(|c| *c == name)?;
    Some(match idx {
        0 => -13619152,          // black
        1 => 0x0000AA,           // dark_blue
        2 => 0x00AA00,           // dark_green
        3 => 0x00AAAA,           // dark_aqua
        4 => 0xAA0000,           // dark_red
        5 => 0xAA00AA,           // dark_purple
        6 => 0xFFAA00,           // gold
        7 => 0xAAAAAA,           // gray
        8 => 0x555555,           // dark_gray
        9 => 0x5555FF,           // blue
        10 => 0x55FF55,          // green
        11 => 0x55FFFF,          // aqua
        12 => 0xFF5555,          // red
        13 => 0xFF55FF,          // light_purple
        14 => 0xFFFF55,          // yellow
        _ => 0xFFFFFF,           // white
    })
}

/// `WaypointCommand.listWaypoints`: the level's transmitters,
/// name-sorted for determinism, or the `list.empty` line.
fn list_waypoints(ctx: &mut CommandCtx) -> Result<(), String> {
    let level = ctx.source_level();
    let dimension = ctx.server.level(level).dimension.to_string();
    let manager = ctx.server.waypoints(level);
    let sources = manager.sources();
    let names: Vec<String> = manager
        .hash_order()
        .into_iter()
        // A transmitter the source has hidden (a vanished player) is not listed, like `/list`.
        .filter(|&i| !ctx.source_hides(sources[i].eid))
        .map(|i| crate::entity_display_name(ctx.server, sources[i].eid).to_plain())
        .collect();
    if names.is_empty() {
        player_cmds::send_feedback(
            ctx,
            Text::literal(lang_msg("commands.waypoint.list.empty", &[&dimension])),
        );
        ctx.result = Some((true, 0));
        return Ok(());
    }
    let line = lang_msg(
        "commands.waypoint.list.success",
        &[&names.len().to_string(), &dimension, &names.join(", ")],
    );
    player_cmds::send_feedback(ctx, Text::literal(line));
    ctx.result = Some((true, names.len() as i32));
    Ok(())
}

/// `Entity.getUUID()` for a player or a non-player entity.
pub fn entity_uuid(server: &dyn CommandHost, eid: i32) -> Uuid {
    if let Some(p) = server.players().players.get(&eid) {
        return p.identity.uuid;
    }
    server.entity_of(eid).map(|e| e.uuid).unwrap_or(Uuid::nil())
}



