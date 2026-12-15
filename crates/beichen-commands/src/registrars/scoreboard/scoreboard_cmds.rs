//! `/scoreboard` (objectives and players) and `/trigger` — vanilla `ScoreboardCommand`
//! and `TriggerCommand`. The model, packets and save live in `crate::scoreboard`; this
//! file parses the tree, resolves score holders the way `ScoreHolderArgument` does and words the
//! replies with vanilla's `commands.scoreboard.*` / `commands.trigger.*` keys.

use mc_nbt::Tag;
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::text::Text;
use uuid::Uuid;

use crate::{lang_msg, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_state::level::LevelId;
use beichen_state::scoreboard::{self as board, Criteria, Objective, RenderType, DISPLAY_SLOT_NAMES};
use crate::host::CommandHost;

/// `Commands.LEVEL_GAMEMASTERS` (ScoreboardCommand).
const OP: u8 = 2;

/// One resolved score holder (`ScoreHolder`): the key the scoreboard stores it under and the
/// name feedback shows (`getFeedbackDisplayName`).
struct Holder {
    key: String,
    feedback: Text,
}

fn tr(key: &str, args: Vec<Text>) -> Text {
    Text::translatable_with(key, args)
}

fn fail(key: &str, args: Vec<Text>) -> String {
    tr(key, args).to_plain()
}

fn lit(s: impl Into<String>) -> Text {
    Text::literal(s)
}

fn int(v: impl std::fmt::Display) -> Text {
    Text::literal(v.to_string())
}

/// `ComponentUtils.formatList`: the items joined with `, `.
fn join(items: Vec<Text>) -> Text {
    let mut out = lit("");
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out = out.then(lit(", "));
        }
        out = out.then(item);
    }
    out
}

/// `CommandSourceStack.sendSuccess`: `broadcast` also reaches the operators (`sendToAdmins`).
fn feedback(ctx: &mut CommandCtx, message: Text, broadcast: bool) {
    if broadcast {
        crate::player_cmds::send_success(ctx, message);
    } else if let Some(eid) = ctx.player {
        crate::player_cmds::send_system(ctx.server, eid, message);
    } else {
        ctx.output.push(message.to_plain());
    }
}

/// `ComponentArgument.textComponent`: an SNBT value (`"text"`, `{text:"…"}`, a JSON component). A
/// bare phrase that is not SNBT is the literal text, the greedy form the tree captures it in.
fn component(raw: &str) -> Result<Text, String> {
    match mc_nbt::snbt::parse(raw) {
        Ok(tag) => Text::from_nbt(&tag).map_err(|_| fail("argument.component.invalid", vec![lit(raw)])),
        Err(_) => Ok(lit(raw)),
    }
}

/// `StyleArgument.style`: an SNBT compound of style fields.
fn style(raw: &str) -> Result<mc_protocol::text::Style, String> {
    let tag = mc_nbt::snbt::parse(raw).map_err(|_| fail("argument.style.invalid", vec![lit(raw)]))?;
    if !matches!(tag, Tag::Compound(_)) {
        return Err(fail("argument.style.invalid", vec![lit(raw)]));
    }
    Text::from_nbt(&tag).map(|t| t.style).map_err(|_| fail("argument.style.invalid", vec![lit(raw)]))
}

fn int_at(ctx: &CommandCtx, at: usize) -> Result<i32, String> {
    let raw = &ctx.parsed.args[at];
    raw.parse::<i32>().map_err(|_| lang_msg("parsing.int.invalid", &[raw.as_str()]))
}

/// The objective named at `at`: `ObjectiveArgument.getObjective`, or `getWritableObjective`
/// (read-only criteria refused, `arguments.objective.readonly`).
fn objective_at(ctx: &CommandCtx, at: usize, writable: bool) -> Result<String, String> {
    let name = ctx.parsed.args[at].clone();
    let Some(objective) = ctx.server.players().scoreboard.objective(&name) else {
        return Err(fail("arguments.objective.notFound", vec![lit(&name)]));
    };
    if writable && objective.criteria.is_read_only() {
        return Err(fail("arguments.objective.readonly", vec![lit(&name)]));
    }
    Ok(name)
}

/// The display-slot argument (`ScoreboardSlotArgument.displaySlot`).
fn slot_at(ctx: &CommandCtx, at: usize) -> Result<usize, String> {
    let raw = &ctx.parsed.args[at];
    DISPLAY_SLOT_NAMES
        .iter()
        .position(|n| n == raw)
        .ok_or_else(|| fail("argument.scoreboardDisplaySlot.invalid", vec![lit(raw)]))
}

/// The formatted name of an existing objective (`Objective.getFormattedDisplayName`).
fn formatted(server: &dyn CommandHost, name: &str) -> Text {
    server.players().scoreboard.objective(name).map(Objective::formatted_display_name).unwrap_or_else(|| lit(name))
}

/// The holder of an entity id: a player by name, otherwise its UUID with its custom name or its
/// type's translated name (`Entity.getScoreboardName` / `getFeedbackDisplayName`).
fn holder_of_eid(ctx: &CommandCtx, eid: i32) -> Option<Holder> {
    if let Some(p) = ctx.server.players().players.get(&eid) {
        let name = p.identity.name.clone();
        return Some(Holder { key: name.clone(), feedback: lit(name) });
    }
    (0..ctx.server.worlds().levels.len()).map(|i| LevelId(i as u8)).find_map(|lid| {
        let e = ctx.server.level(lid).entities.get(eid)?;
        let feedback = e.custom_name.as_deref().cloned().unwrap_or_else(|| tr(&format!("entity.{}", e.kind.type_name().replace(':', ".")), vec![]));
        Some(Holder { key: e.uuid.to_string(), feedback })
    })
}

/// `ScoreHolderArgument.getNames`. `*` is every tracked holder when `wildcard` (the
/// `getNamesWithDefaultWildcard` form) and nothing otherwise. A selector is its matches; a UUID
/// is the player or entity with it; `#name` and any other text are the holder itself, a player's
/// name resolving to that player (`PlayerList.getPlayerByName`). `single` refuses a selector that
/// may match several entities (`EntityArgument.ERROR_NOT_SINGLE_ENTITY`).
fn holders(ctx: &mut CommandCtx, raw: &str, wildcard: bool, single: bool) -> Result<Vec<Holder>, String> {
    let found: Vec<Holder> = if raw == "*" {
        if !wildcard {
            return Err(lang_msg("argument.scoreHolder.empty", &[]));
        }
        let names = ctx.server.players().scoreboard.tracked_holders();
        if names.is_empty() {
            return Err(lang_msg("argument.scoreHolder.empty", &[]));
        }
        names.into_iter().map(|k| Holder { feedback: lit(&k), key: k }).collect()
    } else if raw.starts_with('@') {
        let sel = crate::selectors::EntitySelector::parse(raw)?;
        let max = sel.max_results();
        if single && max > 1 {
            return Err(lang_msg("argument.entity.toomany", &[]));
        }
        let matched = sel.resolve(ctx)?;
        let found: Vec<Holder> = matched.into_iter().filter_map(|m| holder_of_eid(ctx, m.id)).collect();
        if found.is_empty() {
            return Err(lang_msg("argument.entity.notfound.entity", &[]));
        }
        found
    } else if let Ok(uuid) = Uuid::parse_str(raw) {
        match ctx.server.players().players.values().find(|p| p.identity.uuid == uuid).map(|p| p.eid).and_then(|eid| holder_of_eid(ctx, eid)) {
            Some(h) => vec![h],
            None => vec![Holder { key: raw.to_string(), feedback: lit(raw) }],
        }
    } else if let Some(eid) = ctx.server.find_player(raw) {
        let name = ctx.server.players().players.get(&eid).map(|p| p.identity.name.clone()).unwrap_or_else(|| raw.to_string());
        vec![Holder { key: name.clone(), feedback: lit(name) }]
    } else {
        vec![Holder { key: raw.to_string(), feedback: lit(raw) }]
    };
    Ok(found)
}

/// One operand of `execute if|unless score` (`ExecuteCommand.checkScore`, ExecuteCommand): the holder
/// is `ScoreHolderArgument.getName` (a single holder: `*` has nothing to pick from, and a selector's first match),
/// the objective must exist (`arguments.objective.notFound`), and the value is `getPlayerScoreInfo`'s, or `None` when
/// the holder has no score on that objective.
pub(crate) fn condition_score(ctx: &mut CommandCtx, raw: &str, objective: &str) -> Result<Option<i32>, String> {
    let holder = holders(ctx, raw, false, true)?
        .into_iter()
        .next()
        .ok_or_else(|| lang_msg("argument.scoreHolder.empty", &[]))?;
    if ctx.server.players().scoreboard.objective(objective).is_none() {
        return Err(lang_msg("arguments.objective.notFound", &[objective]));
    }
    Ok(ctx.server.players().scoreboard.score(&holder.key, objective).map(|s| s.value))
}

/// The scoreboard keys of an `Entity` selector's matches (`ScoreHolderArgument.SelectorResult`):
/// a player by name, a non-player entity by UUID.
pub(crate) fn holder_keys(ctx: &mut CommandCtx, raw: &str) -> Result<Vec<String>, String> {
    let sel = crate::selectors::EntitySelector::parse(raw)?;
    let matched = sel.resolve(ctx)?;
    let keys: Vec<String> = matched
        .into_iter()
        .filter_map(|m| holder_of_eid(ctx, m.id).map(|h| h.key))
        .collect();
    if keys.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    Ok(keys)
}

/// `Entity.getScoreboardName` for the display-name auto update: an online player shows its name.
fn auto_display(server: &dyn CommandHost, holder: &str) -> Option<Text> {
    server.find_player(holder).and_then(|eid| server.players().players.get(&eid)).map(|p| lit(p.identity.name.clone()))
}

/// `ScoreAccess.set`: the value, and the display name when the objective auto-updates it.
fn set_value(server: &mut dyn CommandHost, holder: &str, objective: &str, value: i32) {
    let auto = server.players().scoreboard.objective(objective).is_some_and(|o| o.display_auto_update);
    let display = if auto { auto_display(server, holder) } else { None };
    board::edit_score(server.players_mut(), holder, objective, |s| {
        if let Some(d) = display {
            if s.display.as_ref() != Some(&d) {
                s.display = Some(d);
            }
        }
        s.value = value;
    });
}

fn value_of(server: &dyn CommandHost, holder: &str, objective: &str) -> i32 {
    server.players().scoreboard.score(holder, objective).map_or(0, |s| s.value)
}

/// `Scoreboard.getOrCreatePlayerScore` with no write: creates the score (and sends it) if missing.
fn ensure_score(server: &mut dyn CommandHost, holder: &str, objective: &str) {
    board::edit_score(server.players_mut(), holder, objective, |_| {});
}

// ---------------------------------------------------------------------------
// objectives
// ---------------------------------------------------------------------------

/// `ScoreboardCommand.listObjectives` (ScoreboardCommand).
fn objectives_list(ctx: &mut CommandCtx) -> Result<(), String> {
    // Vanilla lists by the Java HashMap bucket of the internal name,
    // preserving creation order within a bucket (not the displayed text).
    let objectives = ctx.server.players().scoreboard.objectives();
    let mask = (objectives.len() * 4).div_ceil(3).next_power_of_two().max(16) - 1;
    let mut ordered: Vec<_> = objectives.iter().collect();
    ordered.sort_by_key(|objective| {
        let hash = mc_random::java_string_hash(&objective.name) as u32;
        (hash ^ (hash >> 16)) as usize & mask
    });
    let names: Vec<Text> = ordered.into_iter().map(Objective::formatted_display_name).collect();
    let count = names.len() as i32;
    let message = if names.is_empty() {
        tr("commands.scoreboard.objectives.list.empty", vec![])
    } else {
        tr("commands.scoreboard.objectives.list.success", vec![int(names.len()), join(names)])
    };
    feedback(ctx, message, false);
    ctx.result = Some((true, count));
    Ok(())
}

/// `ScoreboardCommand.addObjective` (ScoreboardCommand). Args: name, criteria, [display name].
fn objectives_add(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = ctx.parsed.args[0].clone();
    let criteria_raw = ctx.parsed.args[1].clone();
    let criteria = Criteria::by_name(&criteria_raw).ok_or_else(|| fail("argument.criteria.invalid", vec![lit(&criteria_raw)]))?;
    if ctx.server.players().scoreboard.objective(&name).is_some() {
        return Err(fail("commands.scoreboard.objectives.add.duplicate", vec![]));
    }
    let display_name = match ctx.parsed.args.get(2).cloned() {
        Some(raw) => component(&raw)?,
        None => lit(&name),
    };
    board::add_objective(
        ctx.server.players_mut(),
        Objective {
            name: name.clone(),
            criteria,
            display_name,
            render_type: criteria.default_render_type(),
            display_auto_update: false,
            number_format: None,
        },
    );
    let message = tr("commands.scoreboard.objectives.add.success", vec![formatted(ctx.server, &name)]);
    feedback(ctx, message, true);
    ctx.result = Some((true, ctx.server.players().scoreboard.objectives().len() as i32));
    Ok(())
}

/// `ScoreboardCommand.setDisplayName` (`ScoreboardCommand`).
fn modify_displayname(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let name = objective_at(ctx, 0, false)?;
    let display = component(&ctx.parsed.args[1].clone())?;
    if board::objective_mut(ctx.server.players_mut(), &name).is_some_and(|o| o.display_name == display) {
        return Ok(());
    }
    if let Some(o) = board::objective_mut(ctx.server.players_mut(), &name) {
        o.display_name = display;
    }
    board::objective_changed(ctx.server.players_mut(), &name);
    let message = tr("commands.scoreboard.objectives.modify.displayname", vec![lit(&name), formatted(ctx.server, &name)]);
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.createRenderTypeModify` (`ScoreboardCommand`) and its `setRenderType`.
fn modify_rendertype(ctx: &mut CommandCtx, id: &str) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let name = objective_at(ctx, 0, false)?;
    let render = RenderType::by_id(id).unwrap_or_default();
    if board::objective_mut(ctx.server.players_mut(), &name).is_some_and(|o| o.render_type == render) {
        return Ok(());
    }
    if let Some(o) = board::objective_mut(ctx.server.players_mut(), &name) {
        o.render_type = render;
    }
    board::objective_changed(ctx.server.players_mut(), &name);
    feedback(ctx, tr("commands.scoreboard.objectives.modify.rendertype", vec![formatted(ctx.server, &name)]), true);
    Ok(())
}

/// `ScoreboardCommand.setDisplayAutoUpdate` (ScoreboardCommand).
fn modify_autoupdate(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let name = objective_at(ctx, 0, false)?;
    let value = ctx.parsed.args[1] == "true";
    if board::objective_mut(ctx.server.players_mut(), &name).is_some_and(|o| o.display_auto_update == value) {
        return Ok(());
    }
    if let Some(o) = board::objective_mut(ctx.server.players_mut(), &name) {
        o.display_auto_update = value;
    }
    board::objective_changed(ctx.server.players_mut(), &name);
    let key = if value {
        "commands.scoreboard.objectives.modify.displayAutoUpdate.enable"
    } else {
        "commands.scoreboard.objectives.modify.displayAutoUpdate.disable"
    };
    feedback(ctx, tr(key, vec![lit(&name), formatted(ctx.server, &name)]), true);
    Ok(())
}

/// `ScoreboardCommand.setObjectiveFormat` (ScoreboardCommand).
fn modify_numberformat(ctx: &mut CommandCtx, format: Option<cbui::NumberFormat>) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let name = objective_at(ctx, 0, false)?;
    let set = format.is_some();
    if let Some(o) = board::objective_mut(ctx.server.players_mut(), &name) {
        o.number_format = format;
    }
    board::objective_changed(ctx.server.players_mut(), &name);
    let key = if set {
        "commands.scoreboard.objectives.modify.objectiveFormat.set"
    } else {
        "commands.scoreboard.objectives.modify.objectiveFormat.clear"
    };
    feedback(ctx, tr(key, vec![lit(&name)]), true);
    Ok(())
}

/// `ScoreboardCommand.removeObjective` (ScoreboardCommand).
fn objectives_remove(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = objective_at(ctx, 0, false)?;
    let shown = formatted(ctx.server, &name);
    board::remove_objective(ctx.server.players_mut(), &name);
    feedback(ctx, tr("commands.scoreboard.objectives.remove.success", vec![shown]), true);
    ctx.result = Some((true, ctx.server.players().scoreboard.objectives().len() as i32));
    Ok(())
}

/// `ScoreboardCommand.clearDisplaySlot` (`ScoreboardCommand`).
fn setdisplay_clear(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let slot = slot_at(ctx, 0)?;
    if ctx.server.players().scoreboard.display_slot(slot).is_none() {
        return Err(fail("commands.scoreboard.objectives.display.alreadyEmpty", vec![]));
    }
    board::set_display_slot(ctx.server.players_mut(), slot, None);
    feedback(ctx, tr("commands.scoreboard.objectives.display.cleared", vec![lit(DISPLAY_SLOT_NAMES[slot])]), true);
    Ok(())
}

/// `ScoreboardCommand.setDisplaySlot` (ScoreboardCommand).
fn setdisplay_set(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let slot = slot_at(ctx, 0)?;
    let name = objective_at(ctx, 1, false)?;
    if ctx.server.players().scoreboard.display_slot(slot) == Some(name.as_str()) {
        return Err(fail("commands.scoreboard.objectives.display.alreadySet", vec![]));
    }
    board::set_display_slot(ctx.server.players_mut(), slot, Some(&name));
    let display = ctx.server.players().scoreboard.objective(&name).map(|o| o.display_name.clone()).unwrap_or_else(|| lit(&name));
    feedback(ctx, tr("commands.scoreboard.objectives.display.set", vec![lit(DISPLAY_SLOT_NAMES[slot]), display]), true);
    Ok(())
}

// ---------------------------------------------------------------------------
// players
// ---------------------------------------------------------------------------

/// `ScoreboardCommand.listTrackedPlayers` (ScoreboardCommand).
fn players_list_all(ctx: &mut CommandCtx) -> Result<(), String> {
    let names: Vec<Text> = ctx.server.players().scoreboard.tracked_holders().into_iter().map(lit).collect();
    let count = names.len() as i32;
    let message = if names.is_empty() {
        tr("commands.scoreboard.players.list.empty", vec![])
    } else {
        tr("commands.scoreboard.players.list.success", vec![int(names.len()), join(names)])
    };
    feedback(ctx, message, false);
    ctx.result = Some((true, count));
    Ok(())
}

/// `ScoreboardCommand.listTrackedPlayerScores` (ScoreboardCommand).
fn players_list_target(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let target = holders(ctx, &raw, false, true)?.remove(0);
    let scores: Vec<(String, i32)> =
        ctx.server.players().scoreboard.holder_scores(&target.key).into_iter().map(|(o, s)| (o.to_string(), s.value)).collect();
    ctx.result = Some((true, scores.len() as i32));
    if scores.is_empty() {
        feedback(ctx, tr("commands.scoreboard.players.list.entity.empty", vec![target.feedback]), false);
        return Ok(());
    }
    feedback(ctx, tr("commands.scoreboard.players.list.entity.success", vec![target.feedback, int(scores.len())]), false);
    for (objective, value) in scores {
        let shown = formatted(ctx.server, &objective);
        feedback(ctx, tr("commands.scoreboard.players.list.entity.entry", vec![shown, int(value)]), false);
    }
    Ok(())
}

/// `ScoreboardCommand.setScore` (ScoreboardCommand).
fn players_set(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let objective = objective_at(ctx, 1, true)?;
    let value = int_at(ctx, 2)?;
    for h in &targets {
        set_value(ctx.server, &h.key, &objective, value);
    }
    let shown = formatted(ctx.server, &objective);
    // `RESPONSE_SCORE_SET` (ScoreboardCommand) is NON_ZERO: a zero value tracks no
    // element, so `CommandResponseTracker.dispatch` takes the multiple form with count 0.
    let counted = if value == 0 { 0 } else { targets.len() };
    let message = if counted == 1 {
        tr("commands.scoreboard.players.set.success.single", vec![shown, targets[0].feedback.clone(), int(value)])
    } else {
        tr("commands.scoreboard.players.set.success.multiple", vec![shown, int(counted), int(value)])
    };
    // `return tracker.sendFeedback(...)` (ScoreboardCommand): each target is tracked with `value`, so the total is value * targets.
    ctx.result = Some((true, value.wrapping_mul(targets.len() as i32)));
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.getScore` (ScoreboardCommand).
fn players_get(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let target = holders(ctx, &raw, false, true)?.remove(0);
    let objective = objective_at(ctx, 1, false)?;
    let Some(value) = ctx.server.players().scoreboard.score(&target.key, &objective).map(|s| s.value) else {
        return Err(fail("commands.scoreboard.players.get.null", vec![lit(&objective), target.feedback]));
    };
    let shown = formatted(ctx.server, &objective);
    feedback(ctx, tr("commands.scoreboard.players.get.success", vec![target.feedback, int(value), shown]), false);
    ctx.result = Some((true, value));
    Ok(())
}

/// `ScoreboardCommand.addScore` (`ScoreboardCommand`) and `removeScore` (`ScoreboardCommand`):
/// the per-target result is the score after the change; the total wraps like Java `int`.
fn players_add_remove(ctx: &mut CommandCtx, add: bool) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let objective = objective_at(ctx, 1, true)?;
    let value = int_at(ctx, 2)?;
    let mut result: i32 = 0;
    for h in &targets {
        ensure_score(ctx.server, &h.key, &objective);
        let current = value_of(ctx.server, &h.key, &objective);
        let next = if add { current.wrapping_add(value) } else { current.wrapping_sub(value) };
        set_value(ctx.server, &h.key, &objective, next);
        result = result.wrapping_add(next);
    }
    let shown = formatted(ctx.server, &objective);
    let (single, multiple) = if add {
        ("commands.scoreboard.players.add.success.single", "commands.scoreboard.players.add.success.multiple")
    } else {
        ("commands.scoreboard.players.remove.success.single", "commands.scoreboard.players.remove.success.multiple")
    };
    let message = if targets.len() == 1 {
        tr(single, vec![int(value), shown, targets[0].feedback.clone(), int(result)])
    } else {
        tr(multiple, vec![int(value), shown, int(targets.len())])
    };
    // `return tracker.sendFeedback(...)` (ScoreboardCommand add, remove, ANY): summed post-change scores.
    ctx.result = Some((true, result));
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.resetScores` (ScoreboardCommand).
fn players_reset_all(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    for h in &targets {
        board::reset_holder(ctx.server.players_mut(), &h.key);
    }
    let message = if targets.len() == 1 {
        tr("commands.scoreboard.players.reset.all.single", vec![targets[0].feedback.clone()])
    } else {
        tr("commands.scoreboard.players.reset.all.multiple", vec![int(targets.len())])
    };
    // `return tracker.sendFeedback(...)` (ScoreboardCommand): one track per target.
    ctx.result = Some((true, targets.len() as i32));
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.resetScore` (ScoreboardCommand).
fn players_reset_one(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let objective = objective_at(ctx, 1, false)?;
    for h in &targets {
        board::reset_score(ctx.server.players_mut(), &h.key, &objective);
    }
    let shown = formatted(ctx.server, &objective);
    let message = if targets.len() == 1 {
        tr("commands.scoreboard.players.reset.specific.single", vec![shown, targets[0].feedback.clone()])
    } else {
        tr("commands.scoreboard.players.reset.specific.multiple", vec![shown, int(targets.len())])
    };
    // `return tracker.sendFeedback(...)` (ScoreboardCommand): one track per target.
    ctx.result = Some((true, targets.len() as i32));
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.enableTrigger` (ScoreboardCommand): unlocks the trigger scores
/// that are locked (a missing score is created locked first, as `getOrCreatePlayerScore` does).
fn players_enable(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let objective = objective_at(ctx, 1, false)?;
    if ctx.server.players().scoreboard.objective(&objective).map(|o| o.criteria) != Some(Criteria::Trigger) {
        return Err(fail("commands.scoreboard.players.enable.invalid", vec![]));
    }
    // `enableTrigger` (ScoreboardCommand) tracks only the targets it unlocks, so the
    // reply's single/multiple form follows that tracked list (`RESPONSE_ENABLE`).
    let mut unlocked: Vec<Text> = Vec::new();
    for h in &targets {
        let mut was_locked = false;
        board::edit_score(ctx.server.players_mut(), &h.key, &objective, |s| {
            if s.locked {
                s.locked = false;
                was_locked = true;
            }
        });
        if was_locked {
            unlocked.push(h.feedback.clone());
        }
    }
    if unlocked.is_empty() {
        return Err(fail("commands.scoreboard.players.enable.failed", vec![]));
    }
    let shown = formatted(ctx.server, &objective);
    let message = match unlocked.as_slice() {
        [only] => tr("commands.scoreboard.players.enable.success.single", vec![shown, only.clone()]),
        _ => tr("commands.scoreboard.players.enable.success.multiple", vec![shown, int(unlocked.len())]),
    };
    // `return tracker.sendFeedback(...)` (ScoreboardCommand): only the unlocked targets are tracked.
    ctx.result = Some((true, unlocked.len() as i32));
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.setScoreDisplay` (ScoreboardCommand). Args: targets, objective, [name].
fn players_display_name(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let objective = objective_at(ctx, 1, false)?;
    let display = match ctx.parsed.args.get(2).cloned() {
        Some(raw) => Some(component(&raw)?),
        None => None,
    };
    for h in &targets {
        board::edit_score(ctx.server.players_mut(), &h.key, &objective, |s| s.display = display.clone());
    }
    let shown = formatted(ctx.server, &objective);
    let message = match (&display, targets.len()) {
        (None, 1) => tr("commands.scoreboard.players.display.name.clear.success.single", vec![targets[0].feedback.clone(), shown]),
        (None, n) => tr("commands.scoreboard.players.display.name.clear.success.multiple", vec![int(n), shown]),
        (Some(d), 1) => tr("commands.scoreboard.players.display.name.set.success.single", vec![d.clone(), targets[0].feedback.clone(), shown]),
        (Some(d), n) => tr("commands.scoreboard.players.display.name.set.success.multiple", vec![d.clone(), int(n), shown]),
    };
    // `return display == null ? ... : ...` (ScoreboardCommand): one track per target.
    ctx.result = Some((true, targets.len() as i32));
    feedback(ctx, message, true);
    Ok(())
}

/// `ScoreboardCommand.setScoreNumberFormat` (ScoreboardCommand). Args: targets, objective, [format].
fn players_display_numberformat(ctx: &mut CommandCtx, format: Option<cbui::NumberFormat>) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let objective = objective_at(ctx, 1, false)?;
    for h in &targets {
        board::edit_score(ctx.server.players_mut(), &h.key, &objective, |s| s.number_format = format.clone());
    }
    let shown = formatted(ctx.server, &objective);
    let message = match (format.is_some(), targets.len()) {
        (false, 1) => tr("commands.scoreboard.players.display.numberFormat.clear.success.single", vec![targets[0].feedback.clone(), shown]),
        (false, n) => tr("commands.scoreboard.players.display.numberFormat.clear.success.multiple", vec![int(n), shown]),
        (true, 1) => tr("commands.scoreboard.players.display.numberFormat.set.success.single", vec![targets[0].feedback.clone(), shown]),
        (true, n) => tr("commands.scoreboard.players.display.numberFormat.set.success.multiple", vec![int(n), shown]),
    };
    // `return numberFormat == null ? ... : ...` (ScoreboardCommand): one track per target.
    ctx.result = Some((true, targets.len() as i32));
    feedback(ctx, message, true);
    Ok(())
}

/// `OperationArgument.Operation` (OperationArgument).
#[derive(Clone, Copy)]
enum Op {
    Set,
    Swap,
    Min,
    Max,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl Op {
    fn parse(raw: &str) -> Result<Self, String> {
        Ok(match raw {
            "=" => Self::Set,
            "+=" => Self::Add,
            "-=" => Self::Sub,
            "*=" => Self::Mul,
            "/=" => Self::Div,
            "%=" => Self::Mod,
            "<" => Self::Min,
            ">" => Self::Max,
            "><" => Self::Swap,
            _ => return Err(lang_msg("arguments.operation.invalid", &[])),
        })
    }
}

/// `Math.floorDiv(int, int)`, wrapping like Java on `MIN / -1`.
fn floor_div(a: i32, b: i32) -> i32 {
    let q = a.wrapping_div(b);
    if a.wrapping_rem(b) != 0 && ((a < 0) != (b < 0)) {
        q.wrapping_sub(1)
    } else {
        q
    }
}

/// `Math.floorMod(int, int)` (`Mth.positiveModulo`).
fn floor_mod(a: i32, b: i32) -> i32 {
    let m = a.wrapping_rem(b);
    if m != 0 && ((m < 0) != (b < 0)) {
        m.wrapping_add(b)
    } else {
        m
    }
}

/// `ScoreboardCommand.performOperation` (ScoreboardCommand).
/// Args: targets, target objective, operation, sources, source objective.
fn players_operation(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = holders(ctx, &raw, true, false)?;
    let target_objective = objective_at(ctx, 1, true)?;
    let op = Op::parse(&ctx.parsed.args[2].clone())?;
    let raw_sources = ctx.parsed.args[3].clone();
    let sources = holders(ctx, &raw_sources, true, false)?;
    let source_objective = objective_at(ctx, 4, false)?;
    let mut result: i32 = 0;
    for t in &targets {
        ensure_score(ctx.server, &t.key, &target_objective);
        for f in &sources {
            ensure_score(ctx.server, &f.key, &source_objective);
            let a = value_of(ctx.server, &t.key, &target_objective);
            let b = value_of(ctx.server, &f.key, &source_objective);
            match op {
                Op::Set => set_value(ctx.server, &t.key, &target_objective, b),
                Op::Swap => {
                    set_value(ctx.server, &t.key, &target_objective, b);
                    set_value(ctx.server, &f.key, &source_objective, a);
                }
                _ => {
                    let v = match op {
                        Op::Min => a.min(b),
                        Op::Max => a.max(b),
                        Op::Add => a.wrapping_add(b),
                        Op::Sub => a.wrapping_sub(b),
                        Op::Mul => a.wrapping_mul(b),
                        Op::Div if b == 0 => return Err(lang_msg("arguments.operation.div0", &[])),
                        Op::Div => floor_div(a, b),
                        Op::Mod if b == 0 => return Err(lang_msg("arguments.operation.div0", &[])),
                        Op::Mod => floor_mod(a, b),
                        Op::Set | Op::Swap => unreachable!("handled above"),
                    };
                    set_value(ctx.server, &t.key, &target_objective, v);
                }
            }
        }
        result = result.wrapping_add(value_of(ctx.server, &t.key, &target_objective));
    }
    let shown = formatted(ctx.server, &target_objective);
    let message = if targets.len() == 1 {
        tr("commands.scoreboard.players.operation.success.single", vec![shown, targets[0].feedback.clone(), int(result)])
    } else {
        tr("commands.scoreboard.players.operation.success.multiple", vec![shown, int(targets.len())])
    };
    // `return tracker.sendFeedback(...)` (ScoreboardCommand, ANY): the summed post-operation scores.
    ctx.result = Some((true, result));
    feedback(ctx, message, true);
    Ok(())
}

// ---------------------------------------------------------------------------
// trigger
// ---------------------------------------------------------------------------

/// `TriggerCommand.getScore` (TriggerCommand): the executor's trigger score must be
/// on a `trigger` objective and unlocked; it is locked again by the use.
fn primed_trigger(ctx: &mut CommandCtx) -> Result<(String, String), String> {
    let Some(eid) = ctx.player else {
        return Err(lang_msg("permissions.requires.player", &[]));
    };
    let objective = objective_at(ctx, 0, false)?;
    if ctx.server.players().scoreboard.objective(&objective).map(|o| o.criteria) != Some(Criteria::Trigger) {
        return Err(fail("commands.trigger.failed.invalid", vec![]));
    }
    let name = ctx.server.players().players.get(&eid).map(|p| p.identity.name.clone()).unwrap_or_default();
    match ctx.server.players().scoreboard.score(&name, &objective) {
        Some(s) if !s.locked => {}
        _ => return Err(fail("commands.trigger.failed.unprimed", vec![])),
    }
    board::edit_score(ctx.server.players_mut(), &name, &objective, |s| s.locked = true);
    Ok((name, objective))
}

/// `TriggerCommand.simpleTrigger` (TriggerCommand).
fn trigger_simple(ctx: &mut CommandCtx) -> Result<(), String> {
    let (name, objective) = primed_trigger(ctx)?;
    let next = value_of(ctx.server, &name, &objective).wrapping_add(1);
    set_value(ctx.server, &name, &objective, next);
    feedback(ctx, tr("commands.trigger.simple.success", vec![formatted(ctx.server, &objective)]), true);
    // `return newValue` (`TriggerCommand`).
    ctx.result = Some((true, next));
    Ok(())
}

/// `TriggerCommand.addValue` / `setValue` (TriggerCommand).
fn trigger_with_value(ctx: &mut CommandCtx, add: bool) -> Result<(), String> {
    let (name, objective) = primed_trigger(ctx)?;
    // `trigger <objective> add|set <value>`: `add`/`set` are literals, so the value is `args[1]`.
    let amount = int_at(ctx, 1)?;
    let next = if add { value_of(ctx.server, &name, &objective).wrapping_add(amount) } else { amount };
    set_value(ctx.server, &name, &objective, next);
    let key = if add { "commands.trigger.add.success" } else { "commands.trigger.set.success" };
    feedback(ctx, tr(key, vec![formatted(ctx.server, &objective), int(amount)]), true);
    // `addValue` returns `score.add(amount)`'s new value; `setValue` returns `amount`.
    ctx.result = Some((true, next));
    Ok(())
}

// ---------------------------------------------------------------------------
// tree
// ---------------------------------------------------------------------------

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// `ScoreboardCommand.addNumberFormats` (ScoreboardCommand) on `parent`: `blank`,
/// `fixed <contents>`, `styled <style>`, and the bare form (`None`, which clears the format).
fn number_format_children(d: &mut Dispatcher, parent: usize, run: fn(&mut CommandCtx, Option<cbui::NumberFormat>) -> Result<(), String>) {
    d.on(parent, OP, move |ctx| run(ctx, None));
    let blank = d.child(parent, literal("blank"), OP);
    d.on(blank, OP, move |ctx| run(ctx, Some(cbui::NumberFormat::Blank)));
    let fixed = d.child(parent, literal("fixed"), OP);
    let fixed_c = d.child(fixed, arg("contents", ArgumentKind::Component), OP);
    d.on(fixed_c, OP, move |ctx| {
        let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
        let text = component(&raw)?;
        run(ctx, Some(cbui::NumberFormat::Fixed(text)))
    });
    let styled = d.child(parent, literal("styled"), OP);
    let styled_s = d.child(styled, arg("style", ArgumentKind::Style), OP);
    d.on(styled_s, OP, move |ctx| {
        let raw = ctx.parsed.args.last().cloned().unwrap_or_default();
        let s = style(&raw)?;
        run(ctx, Some(cbui::NumberFormat::Styled(s)))
    });
}

/// Register `/scoreboard` and `/trigger` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("scoreboard");
    d.require(root, OP);

    // scoreboard objectives …
    let objectives = d.child(root, literal("objectives"), OP);
    let list = d.child(objectives, literal("list"), OP);
    d.on(list, OP, objectives_list);
    let add = d.child(objectives, literal("add"), OP);
    let add_name = d.child(add, arg("objective", ArgumentKind::Word), OP);
    let add_criteria = d.child(add_name, arg("criteria", ArgumentKind::ObjectiveCriteria), OP);
    d.on(add_criteria, OP, objectives_add);
    let add_display = d.child(add_criteria, arg("displayName", ArgumentKind::Component), OP);
    d.on(add_display, OP, objectives_add);

    let modify = d.child(objectives, literal("modify"), OP);
    let modify_obj = d.child(modify, arg("objective", ArgumentKind::Objective), OP);
    let displayname = d.child(modify_obj, literal("displayname"), OP);
    let displayname_v = d.child(displayname, arg("displayName", ArgumentKind::Component), OP);
    d.on(displayname_v, OP, modify_displayname);
    let rendertype = d.child(modify_obj, literal("rendertype"), OP);
    for id in ["integer", "hearts"] {
        let node = d.child(rendertype, literal(id), OP);
        d.on(node, OP, move |ctx| modify_rendertype(ctx, id));
    }
    let autoupdate = d.child(modify_obj, literal("displayautoupdate"), OP);
    let autoupdate_v = d.child(autoupdate, arg("value", ArgumentKind::Bool), OP);
    d.on(autoupdate_v, OP, modify_autoupdate);
    let modify_nf = d.child(modify_obj, literal("numberformat"), OP);
    number_format_children(d, modify_nf, modify_numberformat);

    let remove = d.child(objectives, literal("remove"), OP);
    let remove_obj = d.child(remove, arg("objective", ArgumentKind::Objective), OP);
    d.on(remove_obj, OP, objectives_remove);

    let setdisplay = d.child(objectives, literal("setdisplay"), OP);
    let setdisplay_slot = d.child(setdisplay, arg("slot", ArgumentKind::ScoreboardSlot), OP);
    d.on(setdisplay_slot, OP, setdisplay_clear);
    let setdisplay_obj = d.child(setdisplay_slot, arg("objective", ArgumentKind::Objective), OP);
    d.on(setdisplay_obj, OP, setdisplay_set);

    // scoreboard players …
    let players = d.child(root, literal("players"), OP);
    let p_list = d.child(players, literal("list"), OP);
    d.on(p_list, OP, players_list_all);
    let p_list_t = d.child(p_list, arg("target", ArgumentKind::ScoreHolderOne), OP);
    d.ask_server(p_list_t);
    d.on(p_list_t, OP, players_list_target);

    let p_set = d.child(players, literal("set"), OP);
    let p_set_t = d.child(p_set, arg("targets", ArgumentKind::ScoreHolder), OP);
    d.ask_server(p_set_t);
    let p_set_o = d.child(p_set_t, arg("objective", ArgumentKind::Objective), OP);
    let p_set_v = d.child(p_set_o, arg("score", ArgumentKind::Integer), OP);
    d.on(p_set_v, OP, players_set);

    let p_get = d.child(players, literal("get"), OP);
    let p_get_t = d.child(p_get, arg("target", ArgumentKind::ScoreHolderOne), OP);
    d.ask_server(p_get_t);
    let p_get_o = d.child(p_get_t, arg("objective", ArgumentKind::Objective), OP);
    d.on(p_get_o, OP, players_get);

    for (name, add) in [("add", true), ("remove", false)] {
        let node = d.child(players, literal(name), OP);
        let targets = d.child(node, arg("targets", ArgumentKind::ScoreHolder), OP);
        d.ask_server(targets);
        let obj = d.child(targets, arg("objective", ArgumentKind::Objective), OP);
        let score = d.child(obj, arg("score", ArgumentKind::IntegerRange { min: Some(0), max: None }), OP);
        d.on(score, OP, move |ctx| players_add_remove(ctx, add));
    }

    let p_reset = d.child(players, literal("reset"), OP);
    let p_reset_t = d.child(p_reset, arg("targets", ArgumentKind::ScoreHolder), OP);
    d.ask_server(p_reset_t);
    d.on(p_reset_t, OP, players_reset_all);
    let p_reset_o = d.child(p_reset_t, arg("objective", ArgumentKind::Objective), OP);
    d.on(p_reset_o, OP, players_reset_one);

    let p_enable = d.child(players, literal("enable"), OP);
    let p_enable_t = d.child(p_enable, arg("targets", ArgumentKind::ScoreHolder), OP);
    d.ask_server(p_enable_t);
    let p_enable_o = d.child(p_enable_t, arg("objective", ArgumentKind::Objective), OP);
    d.ask_server(p_enable_o);
    d.on(p_enable_o, OP, players_enable);

    let p_display = d.child(players, literal("display"), OP);
    let pd_name = d.child(p_display, literal("name"), OP);
    let pd_name_t = d.child(pd_name, arg("targets", ArgumentKind::ScoreHolder), OP);
    d.ask_server(pd_name_t);
    let pd_name_o = d.child(pd_name_t, arg("objective", ArgumentKind::Objective), OP);
    d.on(pd_name_o, OP, players_display_name);
    let pd_name_v = d.child(pd_name_o, arg("name", ArgumentKind::Component), OP);
    d.on(pd_name_v, OP, players_display_name);
    let pd_nf = d.child(p_display, literal("numberformat"), OP);
    let pd_nf_t = d.child(pd_nf, arg("targets", ArgumentKind::ScoreHolder), OP);
    d.ask_server(pd_nf_t);
    let pd_nf_o = d.child(pd_nf_t, arg("objective", ArgumentKind::Objective), OP);
    number_format_children(d, pd_nf_o, players_display_numberformat);

    let p_op = d.child(players, literal("operation"), OP);
    let op_t = d.child(p_op, arg("targets", ArgumentKind::ScoreHolder), OP);
    d.ask_server(op_t);
    let op_to = d.child(op_t, arg("targetObjective", ArgumentKind::Objective), OP);
    let op_op = d.child(op_to, arg("operation", ArgumentKind::Operation), OP);
    let op_src = d.child(op_op, arg("source", ArgumentKind::ScoreHolder), OP);
    d.ask_server(op_src);
    let op_so = d.child(op_src, arg("sourceObjective", ArgumentKind::Objective), OP);
    d.on(op_so, OP, players_operation);

    // /trigger <objective> [add <value>|set <value>] — no permission requirement (TriggerCommand).
    let trigger = d.literal("trigger");
    let trigger_o = d.child(trigger, arg("objective", ArgumentKind::Objective), 0);
    // `TriggerCommand.suggestObjectives` (TriggerCommand): the executor's unlocked trigger objectives,
    // asked from the server (`ask_server` is the wire id, the provider reads the executor's entity).
    d.ask_server(trigger_o);
    d.suggests(trigger_o, crate::suggest::Values::TriggerObjectives);
    d.on(trigger_o, 0, trigger_simple);
    let trigger_add = d.child(trigger_o, literal("add"), 0);
    let trigger_add_v = d.child(trigger_add, arg("value", ArgumentKind::Integer), 0);
    d.on(trigger_add_v, 0, |ctx| trigger_with_value(ctx, true));
    let trigger_set = d.child(trigger_o, literal("set"), 0);
    let trigger_set_v = d.child(trigger_set, arg("value", ArgumentKind::Integer), 0);
    d.on(trigger_set_v, 0, |ctx| trigger_with_value(ctx, false));
}
