//! `/worldborder` — vanilla `WorldBorderCommand`. Writes the shared per-level
//! `WorldBorderState` (the same state the Meetups/UHC borders use) and pushes each change to every
//! client through the matching `ClientboundSetBorder*Packet`, which is what vanilla's
//! `BorderChangeListener` (`ServerBorderListener`) does. Damage and buffer are server-side only:
//! vanilla sends no packet for them.

use bytes::Bytes;

use crate::{double_at, fixed, float_at, int_min_at, lang_msg, sci_double, time_at, vec2_at, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use mc_protocol::text::Text;
use mc_protocol::Encode;

/// A translated success line (`CommandSourceStack.sendSuccess` takes the component, not a string).
fn tr(key: &str, args: Vec<Text>) -> Text {
    Text::translatable_with(key, args)
}

fn t(value: impl Into<String>) -> Text {
    Text::literal(value)
}

/// `Commands.LEVEL_GAMEMASTERS` (WorldBorderCommand).
const OP: u8 = 2;

/// `WorldBorder.MAX_SIZE = 59999968` — the `add`/`set` distance bound (WorldBorderCommand).
const MAX_SIZE: f64 = 59_999_968.0;
/// The center bound `29999984` (WorldBorderCommand).
const MAX_CENTER: f64 = 29_999_984.0;

/// `PlayerList.addWorldborderListener` (`PlayerList`): every
/// `onSetSize`/`onLerpSize`/`onSetCenter`/`onSetWarning*` callback calls
/// `broadcastAll(packet, to.dimension())`, i.e. only the players OF THE LEVEL
/// the border belongs to. The port had `broadcast_raw` here, which pushed an
/// overworld resize into every nether player's client.
fn broadcast<P: Encode>(
    server: &dyn crate::host::CommandHost,
    level: beichen_state::level::LevelId,
    id: i32,
    packet: &P,
) {
    let mut body = Vec::with_capacity(24);
    packet.encode(&mut body);
    server.broadcast_to_level(level, id, Bytes::from(body));
}

/// `WorldBorderCommand.setSize` (WorldBorderCommand): `ticks > 0` lerps, otherwise
/// the size jumps (`WorldBorder.setSize`) — both send their packet through the border listener.
fn set_size(ctx: &mut CommandCtx, distance: f64, ticks: u64) -> Result<(), String> {
    let lid = ctx.source_level();
    let current = ctx.server.level(lid).border.size;
    if current == distance {
        return Err(lang_msg("commands.worldborder.set.failed.nochange", &[]));
    }
    if distance < 1.0 {
        return Err(lang_msg("commands.worldborder.set.failed.small", &[]));
    }
    if distance > MAX_SIZE {
        return Err(lang_msg("commands.worldborder.set.failed.big", &[&sci_double(MAX_SIZE)]));
    }
    let formatted = fixed(distance, 1);
    let message = if ticks > 0 {
        let seconds = format_ticks_to_seconds(ticks as i64);
        let key = if distance > current {
            "commands.worldborder.set.grow"
        } else {
            "commands.worldborder.set.shrink"
        };
        tr(key, vec![t(formatted), t(seconds)])
    } else {
        tr("commands.worldborder.set.immediate", vec![t(formatted)])
    };
    let border = &mut ctx.server.level_mut(lid).border;
    if ticks > 0 {
        border.lerp_size_between(current, distance, ticks);
    } else {
        border.set_size(distance);
    }
    ctx.server.world_border_sync_collision(lid);
    if ticks > 0 {
        let packet = ctx.server.level(lid).border.lerp_packet();
        broadcast(
            &*ctx.server,
            lid,
            mc_protocol::packets::play_clientbound_ui::SetBorderLerpSize::ID,
            &packet,
        );
    } else {
        let packet = ctx.server.level(lid).border.size_packet();
        broadcast(&*ctx.server, lid, mc_protocol::packets::play_clientbound_ui::SetBorderSize::ID, &packet);
    }
    crate::player_cmds::send_success(ctx, message);
    // `return (int)(distance - current)` (`WorldBorderCommand`).
    ctx.result = Some((true, (distance - current) as i32));
    Ok(())
}

/// `WorldBorderCommand.setCenter` (WorldBorderCommand).
fn set_center(ctx: &mut CommandCtx) -> Result<(), String> {
    let (x, z) = vec2_at(ctx, 0)?;
    let lid = ctx.source_level();
    let border = &ctx.server.level(lid).border;
    if border.center_x == x && border.center_z == z {
        return Err(lang_msg("commands.worldborder.center.failed", &[]));
    }
    if x.abs() > MAX_CENTER || z.abs() > MAX_CENTER {
        return Err(lang_msg("commands.worldborder.set.failed.far", &[&sci_double(MAX_CENTER)]));
    }
    ctx.server.level_mut(lid).border.set_center(x, z);
    ctx.server.world_border_sync_collision(lid);
    let packet = ctx.server.level(lid).border.center_packet();
    broadcast(
        &*ctx.server,
        lid,
        mc_protocol::packets::play_clientbound_ui::SetBorderCenter::ID,
        &packet,
    );
    crate::player_cmds::send_success(ctx, tr("commands.worldborder.center.success", vec![t(fixed(x, 2)), t(fixed(z, 2))]));
    // `return 0` (`WorldBorderCommand`).
    ctx.result = Some((true, 0));
    Ok(())
}

/// `WorldBorderCommand.setDamageBuffer` (`WorldBorderCommand`) and `setDamageAmount` (`WorldBorderCommand`):
/// server-side only, no packet.
fn damage(ctx: &mut CommandCtx, amount: bool) -> Result<(), String> {
    let value = float_at(ctx, 0, 0.0)? as f64;
    let lid = ctx.source_level();
    let border = &mut ctx.server.level_mut(lid).border;
    if amount {
        if border.damage_per_block == value {
            return Err(lang_msg("commands.worldborder.damage.amount.failed", &[]));
        }
        border.damage_per_block = value;
    } else {
        if border.safe_zone == value {
            return Err(lang_msg("commands.worldborder.damage.buffer.failed", &[]));
        }
        border.safe_zone = value;
    }
    let key = if amount {
        "commands.worldborder.damage.amount.success"
    } else {
        "commands.worldborder.damage.buffer.success"
    };
    crate::player_cmds::send_success(ctx, tr(key, vec![t(fixed(value, 2))]));
    // `return (int)distance` / `return (int)damagePerBlock` (`WorldBorderCommand`).
    ctx.result = Some((true, value as i32));
    Ok(())
}

/// `WorldBorderCommand.formatTicksToSeconds` (`WorldBorderCommand`): `%.2f` of `ticks / 20.0`.
fn format_ticks_to_seconds(ticks: i64) -> String {
    fixed(ticks as f64 / 20.0, 2)
}

/// `WorldBorderCommand.setWarningTime` (WorldBorderCommand): the raw tick count is
/// stored and sent (`getWarningTime` → `ClientboundSetBorderWarningDelayPacket`); the reply shows
/// seconds (`formatTicksToSeconds`).
fn warning_time(ctx: &mut CommandCtx) -> Result<(), String> {
    let ticks = time_at(ctx, 0)?;
    let lid = ctx.source_level();
    let border = &mut ctx.server.level_mut(lid).border;
    if border.warn_ticks == ticks {
        return Err(lang_msg("commands.worldborder.warning.time.failed", &[]));
    }
    border.warn_ticks = ticks;
    let packet = ctx.server.level(lid).border.warning_delay_packet();
    broadcast(
        &*ctx.server,
        lid,
        mc_protocol::packets::play_clientbound_ui::SetBorderWarningDelay::ID,
        &packet,
    );
    crate::player_cmds::send_success(
        ctx,
        tr("commands.worldborder.warning.time.success", vec![t(format_ticks_to_seconds(i64::from(ticks)))]),
    );
    // `return ticks` (`WorldBorderCommand`).
    ctx.result = Some((true, ticks));
    Ok(())
}

/// `WorldBorderCommand.setWarningDistance` (WorldBorderCommand).
fn warning_distance(ctx: &mut CommandCtx) -> Result<(), String> {
    let distance = int_min_at(ctx, 0, 0)?;
    let lid = ctx.source_level();
    let border = &mut ctx.server.level_mut(lid).border;
    if border.warn_blocks == distance {
        return Err(lang_msg("commands.worldborder.warning.distance.failed", &[]));
    }
    border.warn_blocks = distance;
    let packet = ctx.server.level(lid).border.warning_distance_packet();
    broadcast(
        &*ctx.server,
        lid,
        mc_protocol::packets::play_clientbound_ui::SetBorderWarningDistance::ID,
        &packet,
    );
    crate::player_cmds::send_success(ctx, tr("commands.worldborder.warning.distance.success", vec![t(distance.to_string())]));
    // `return distance` (`WorldBorderCommand`).
    ctx.result = Some((true, distance));
    Ok(())
}

/// `WorldBorderCommand.getSize` (WorldBorderCommand): `%.0f`, broadcast off, and the
/// command returns `Mth.floor(size + 0.5)`.
fn get_size(ctx: &mut CommandCtx) -> Result<(), String> {
    let size = ctx.server.level(ctx.source_level()).border.size;
    // `getSize` broadcasts off: only the source sees the line.
    let message = tr("commands.worldborder.get", vec![t(fixed(size, 0))]);
    if let Some(eid) = ctx.player {
        crate::player_cmds::send_system(ctx.server, eid, message);
    } else {
        ctx.output.push(message.to_plain());
    }
    ctx.result = Some((true, (size + 0.5).floor() as i32));
    Ok(())
}

/// Register `/worldborder` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("worldborder");
    d.require(root, OP);
    let double = |name: &str| NodeKind::Argument {
        name: name.into(),
        arg: ArgumentKind::DoubleRange { min: Some(-MAX_SIZE), max: Some(MAX_SIZE) },
    };
    let time = |name: &str| NodeKind::Argument { name: name.into(), arg: ArgumentKind::Time { min: 0 } };

    // worldborder add <distance> [<time>]
    let add = d.child(root, NodeKind::Literal("add".into()), OP);
    let add_distance = d.child(add, double("distance"), OP);
    d.on(add_distance, OP, |ctx| {
        let addend = double_at(ctx, 0, -MAX_SIZE, MAX_SIZE)?;
        let size = ctx.server.level(ctx.source_level()).border.size;
        set_size(ctx, size + addend, 0)
    });
    let add_time = d.child(add_distance, time("time"), OP);
    d.on(add_time, OP, |ctx| {
        let addend = double_at(ctx, 0, -MAX_SIZE, MAX_SIZE)?;
        let extra = time_at(ctx, 1)? as u64;
        // `setSize(getSize() + distance, getLerpTime() + time)` (WorldBorderCommand).
        let (size, ticks) = {
            let border = &ctx.server.level(ctx.source_level()).border;
            (border.size + addend, border.lerp_ticks_left + extra)
        };
        set_size(ctx, size, ticks)
    });

    // worldborder set <distance> [<time>]
    let set = d.child(root, NodeKind::Literal("set".into()), OP);
    let set_distance = d.child(set, double("distance"), OP);
    d.on(set_distance, OP, |ctx| {
        let distance = double_at(ctx, 0, -MAX_SIZE, MAX_SIZE)?;
        set_size(ctx, distance, 0)
    });
    let set_time = d.child(set_distance, time("time"), OP);
    d.on(set_time, OP, |ctx| {
        let distance = double_at(ctx, 0, -MAX_SIZE, MAX_SIZE)?;
        let ticks = time_at(ctx, 1)? as u64;
        set_size(ctx, distance, ticks)
    });

    // worldborder center <pos:Vec2>
    let center = d.child(root, NodeKind::Literal("center".into()), OP);
    let center_pos = d.child(
        center,
        NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::Vec2 },
        OP,
    );
    d.on(center_pos, OP, set_center);

    // worldborder damage amount|buffer <value:Float min 0>
    let damage_root = d.child(root, NodeKind::Literal("damage".into()), OP);
    for (kind, amount) in [("amount", true), ("buffer", false)] {
        let node = d.child(damage_root, NodeKind::Literal(kind.into()), OP);
        let value = d.child(
            node,
            NodeKind::Argument { name: if amount { "damagePerBlock" } else { "distance" }.into(), arg: ArgumentKind::FloatMin { min: 0.0 } },
            OP,
        );
        d.on(value, OP, move |ctx| damage(ctx, amount));
    }

    // worldborder get
    let get = d.child(root, NodeKind::Literal("get".into()), OP);
    d.on(get, OP, get_size);

    // worldborder warning distance|time <value:Time min 0>
    let warning = d.child(root, NodeKind::Literal("warning".into()), OP);
    for kind in ["distance", "time"] {
        let node = d.child(warning, NodeKind::Literal(kind.into()), OP);
        // `warning distance` is `IntegerArgumentType.integer(0)`, `warning time` is `TimeArgument`.
        let arg_name = if kind == "time" { "time" } else { "distance" };
        let value = if kind == "time" {
            d.child(node, time(arg_name), OP)
        } else {
            d.child(
                node,
                NodeKind::Argument { name: arg_name.into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: None } },
                OP,
            )
        };
        d.on(value, OP, move |ctx| {
            if kind == "time" {
                warning_time(ctx)
            } else {
                warning_distance(ctx)
            }
        });
    }
}
