//! `/transfer <hostname> [port] [players]` (`TransferCommand`). The root requires admins
//! (`TransferCommand`, `Commands.LEVEL_ADMINS`). Each target gets `ClientboundTransferPacket`, and
//! the reply goes through `RESPONSE_TRANSFER` (`TransferCommand`). The port defaults to 25565, and
//! the form without `players` takes the source player (`CommandSourceStack.getPlayerOrException`).

use mc_protocol::packets::play_clientbound_ui::Transfer;

use crate::{lang_msg, players_targets, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::conn::ConnExt;

const OP_ADMIN: u8 = 3;
/// `TransferCommand.register`: the omitted port (`transfer(…, 25565, …)`).
const DEFAULT_PORT: i32 = 25565;

pub fn register(d: &mut Dispatcher) {
    let transfer = d.literal("transfer");
    d.require(transfer, OP_ADMIN);

    let host = d.child(
        transfer,
        NodeKind::Argument { name: "hostname".into(), arg: ArgumentKind::Phrase },
        OP_ADMIN,
    );
    d.on(host, OP_ADMIN, |ctx| transfer_cmd(ctx, DEFAULT_PORT, None));

    let port = d.child(
        host,
        NodeKind::Argument {
            name: "port".into(),
            arg: ArgumentKind::IntegerRange { min: Some(1), max: Some(65535) },
        },
        OP_ADMIN,
    );
    d.on(port, OP_ADMIN, |ctx| {
        let port = port_arg(ctx)?;
        transfer_cmd(ctx, port, None)
    });

    let players = d.child(
        port,
        NodeKind::Argument { name: "players".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
        OP_ADMIN,
    );
    d.on(players, OP_ADMIN, |ctx| {
        let port = port_arg(ctx)?;
        let raw = ctx.parsed.args[2].clone();
        transfer_cmd(ctx, port, Some(raw))
    });
}

/// `IntegerArgumentType.getInteger(c, "port")`: the port token, already bounded by the argument.
fn port_arg(ctx: &CommandCtx) -> Result<i32, String> {
    let raw = &ctx.parsed.args[1];
    raw.parse().map_err(|_| lang_msg("parsing.int.invalid", &[raw]))
}

/// `TransferCommand.transfer` (`TransferCommand`): the packet to every target, then the
/// tracked reply. An empty target set is `commands.transfer.error.no_players`.
fn transfer_cmd(ctx: &mut CommandCtx, port: i32, players: Option<String>) -> Result<(), String> {
    let host = ctx.parsed.args[0].clone();
    let targets = match players {
        Some(raw) => players_targets(ctx, &raw)?,
        None => vec![ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?],
    };
    if targets.is_empty() {
        return Err(lang_msg("commands.transfer.error.no_players", &[]));
    }
    for &eid in &targets {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            p.conn.send(Transfer::ID, &Transfer { host: host.clone(), port, properties: Vec::new() });
        }
    }
    let port = port.to_string();
    let line = match targets.as_slice() {
        [one] => lang_msg(
            "commands.transfer.success.single",
            &[&crate::entity_display_name(ctx.server, *one).to_plain(), &host, &port],
        ),
        many => lang_msg("commands.transfer.success.multiple", &[&many.len().to_string(), &host, &port]),
    };
    ctx.output.push(line);
    Ok(())
}
