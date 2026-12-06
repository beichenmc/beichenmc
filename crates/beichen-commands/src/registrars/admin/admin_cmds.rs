//! Server-level admin commands: `/save-all [flush]`, `/save-on`, `/save-off`
//! (SaveAllCommand, SaveOnCommand, SaveOffCommand) and
//! `/defaultgamemode <gamemode>` (DefaultGameModeCommands), 26.2.

use mc_protocol::text::Text;

use crate::{gamemode_at, gamemode_text, lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_OWNERS` (SaveAllCommand, SaveOnCommand, SaveOffCommand).
const OWNERS: u8 = 4;
/// `Commands.LEVEL_GAMEMASTERS` (DefaultGameModeCommands).
const GAMEMASTERS: u8 = 2;

/// Register `/save-all`, `/save-on`, `/save-off`, `/defaultgamemode` (called once from
/// `Dispatcher::register_builtins`). The `save-all` tree is `SaveAllCommand.register` (SaveAllCommand):
/// `save-all` requires `LEVEL_OWNERS`, and `flush` is its child that saves with `flush = true`.
pub fn register(d: &mut Dispatcher) {
    let save_all = d.literal("save-all");
    d.on(save_all, OWNERS, |ctx| save_all_cmd(ctx, false));
    let flush = d.child(save_all, NodeKind::Literal("flush".into()), OWNERS);
    d.on(flush, OWNERS, |ctx| save_all_cmd(ctx, true));

    let save_on = d.literal("save-on");
    d.on(save_on, OWNERS, |ctx| set_auto_save(ctx, true));
    let save_off = d.literal("save-off");
    d.on(save_off, OWNERS, |ctx| set_auto_save(ctx, false));

    let default_mode = d.literal("defaultgamemode");
    d.require(default_mode, GAMEMASTERS); // DefaultGameModeCommands
    let mode = d.child(
        default_mode,
        NodeKind::Argument { name: "gamemode".into(), arg: ArgumentKind::Gamemode },
        GAMEMASTERS,
    );
    d.on(mode, GAMEMASTERS, default_gamemode);
}

/// `SaveAllCommand.saveAll` (SaveAllCommand): "Saving the game (this may take a moment!)" as
/// feedback to the source, `MinecraftServer.saveEverything`, then "Saved the game" to the admins. The command
/// returns 1. `saveEverything` cannot fail in this port, so `commands.save.failed` never fires.
fn save_all_cmd(ctx: &mut CommandCtx, flush: bool) -> Result<(), String> {
    player_cmds::send_feedback(ctx, Text::literal(lang_msg("commands.save.saving", &[])));
    ctx.server.save_everything(flush);
    player_cmds::send_success(ctx, Text::literal(lang_msg("commands.save.success", &[])));
    ctx.result = Some((true, 1));
    Ok(())
}

/// `ServerLevel.noSave` for every level (`MinecraftServer.setAutoSave`, MinecraftServer).
/// Enabling succeeds when some level was off, disabling when some level was on; otherwise the
/// command reports it was already in that state.
fn set_auto_save(ctx: &mut CommandCtx, enable: bool) -> Result<(), String> {
    let mut changed = false;
    for level in ctx.server.worlds_mut().levels.iter_mut() {
        if level.world.no_save == enable {
            level.world.no_save = !enable;
            changed = true;
        }
    }
    if !changed {
        return Err(lang_msg(if enable { "commands.save.alreadyOn" } else { "commands.save.alreadyOff" }, &[]));
    }
    let line = lang_msg(if enable { "commands.save.enabled" } else { "commands.save.disabled" }, &[]);
    player_cmds::send_success(ctx, Text::literal(line));
    Ok(())
}

/// `DefaultGameModeCommands.setMode` (DefaultGameModeCommands): `setDefaultGameType`
/// sets the game type new players join with (the port's `config.gamemode`, read by the join path).
/// `enforceGameTypeForPlayers(getForcedGameType())` only changes players under `force-gamemode`,
/// which this port does not model, so no online player changes mode.
fn default_gamemode(ctx: &mut CommandCtx) -> Result<(), String> {
    let mode = gamemode_at(ctx, 0)?;
    let name = ["survival", "creative", "adventure", "spectator"][mode as usize];
    ctx.server.core_mut().config.gamemode = name.to_string();
    let line = lang_msg("commands.defaultgamemode.success", &[&gamemode_text(mode)]);
    player_cmds::send_success(ctx, Text::literal(line));
    ctx.result = Some((true, 0));
    Ok(())
}
