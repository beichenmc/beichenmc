//! Server-level admin commands: `/save-all [flush]`, `/save-on`, `/save-off`
//! (SaveAllCommand, SaveOnCommand, SaveOffCommand),
//! `/defaultgamemode <gamemode>` (DefaultGameModeCommands), and
//! `/viewdistance [chunks]` (runtime view-distance control).

use mc_protocol::text::Text;

use crate::{gamemode_at, gamemode_text, int_min_at, lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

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

    let view_distance = d.literal("viewdistance");
    d.require(view_distance, GAMEMASTERS);
    d.permission(view_distance, "beichen.viewdistance");
    d.on(view_distance, GAMEMASTERS, view_distance_query);
    let chunks = d.child(
        view_distance,
        NodeKind::Argument {
            name: "chunks".into(),
            arg: ArgumentKind::IntegerRange { min: Some(2), max: None },
        },
        GAMEMASTERS,
    );
    d.on(chunks, GAMEMASTERS, view_distance_set);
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

/// `/viewdistance`: report the live server view distance, configured ceiling,
/// and simulation distance.
fn view_distance_query(ctx: &mut CommandCtx) -> Result<(), String> {
    let core = ctx.server.core();
    let current = core.config.view_distance;
    let max_vd = core.knobs.beichen.view_distance.max.clamp(2, 32);
    let sim = core.config.simulation_distance;
    player_cmds::send_feedback(
        ctx,
        Text::literal(format!(
            "View distance is {current} chunks (max: {max_vd}, simulation distance: {sim})."
        )),
    );
    ctx.result = Some((true, current));
    Ok(())
}

/// `/viewdistance <chunks>`: live runtime-only view-distance update (does not
/// modify `server.properties`). Values above `beichen.view-distance.max` return
/// an error rather than silently clamping.
fn view_distance_set(ctx: &mut CommandCtx) -> Result<(), String> {
    let chunks = int_min_at(ctx, 0, 2)?;
    let max_vd = ctx.server.core().knobs.beichen.view_distance.max.clamp(2, 32);
    if chunks > max_vd {
        return Err(format!(
            "View distance {chunks} exceeds the configured maximum of {max_vd} (beichen.view-distance.max)."
        ));
    }
    let (old_vd, resized) = ctx.server.set_view_distance(chunks);
    let line = if old_vd == chunks {
        format!("View distance is already {chunks} chunks.")
    } else {
        let noun = if resized == 1 { "player" } else { "players" };
        format!(
            "Set view distance from {old_vd} to {chunks} chunks ({resized} {noun} resized; runtime only)."
        )
    };
    player_cmds::send_success(ctx, Text::literal(line));
    ctx.result = Some((true, chunks));
    Ok(())
}
