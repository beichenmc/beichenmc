//! `/experience` and its `/xp` alias — vanilla `ExperienceCommand`
//! (`xp` is `.redirect(command)`, ExperienceCommand).
//!
//! `add`/`set` take `points` (the default) or `levels`; `query` requires one.
//! The point arithmetic is `Player.giveExperiencePoints` (Player),
//! `giveExperienceLevels`, `getXpNeededForNextLevel`.

use crate::response::{ElementType, ResponseTracker};
use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use mc_rules::experience::xp_needed;
use mc_protocol::text::Text;

/// `Commands.LEVEL_GAMEMASTERS` (ExperienceCommand).
const OP: u8 = 2;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/experience`, and `/xp` as its redirect (`literal("xp").redirect(experience)`, vanilla
/// `ExperienceCommand`): the tree is registered once.
pub fn register(d: &mut Dispatcher) {
    let experience = register_tree(d, "experience");
    let xp = d.literal("xp");
    d.nodes[xp].redirect = Some(experience);
    d.nodes[xp].executable = false;
    // `Commands.literal("xp").requires(hasPermission(LEVEL_GAMEMASTERS))` (ExperienceCommand).
    d.nodes[xp].op = 2;
}

fn register_tree(d: &mut Dispatcher, root_name: &str) -> usize {
    let root = d.literal(root_name);
    d.require(root, OP);

    // add <targets> <amount> [points|levels]
    let add = d.child(root, literal("add"), OP);
    let targets = d.child(add, arg("target", ArgumentKind::Entity { single: false, players_only: true }), OP);
    let amount = d.child(targets, arg("amount", ArgumentKind::Integer), OP);
    d.on(amount, OP, |ctx| add_cmd(ctx, Kind::Points));
    let p = d.child(amount, literal("points"), OP);
    d.on(p, OP, |ctx| add_cmd(ctx, Kind::Points));
    let l = d.child(amount, literal("levels"), OP);
    d.on(l, OP, |ctx| add_cmd(ctx, Kind::Levels));

    // set <targets> <amount> [points|levels]
    let set = d.child(root, literal("set"), OP);
    let targets = d.child(set, arg("target", ArgumentKind::Entity { single: false, players_only: true }), OP);
    let amount = d.child(targets, arg("amount", ArgumentKind::IntegerRange { min: Some(0), max: None }), OP);
    d.on(amount, OP, |ctx| set_cmd(ctx, Kind::Points));
    let p = d.child(amount, literal("points"), OP);
    d.on(p, OP, |ctx| set_cmd(ctx, Kind::Points));
    let l = d.child(amount, literal("levels"), OP);
    d.on(l, OP, |ctx| set_cmd(ctx, Kind::Levels));

    // query <target> points|levels
    let query = d.child(root, literal("query"), OP);
    let target = d.child(query, arg("target", ArgumentKind::Entity { single: true, players_only: true }), OP);
    let p = d.child(target, literal("points"), OP);
    d.on(p, OP, |ctx| query_cmd(ctx, Kind::Points));
    let l = d.child(target, literal("levels"), OP);
    d.on(l, OP, |ctx| query_cmd(ctx, Kind::Levels));
    root
 }

/// `ExperienceCommand.Type` (`ExperienceCommand`), its `queryResponse` (`ExperienceCommand`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Points,
    Levels,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Points => "points",
            Kind::Levels => "levels",
        }
    }

    /// The type word in the arguments: `points` is the default (an absent word).
    fn from_arg(ctx: &CommandCtx, idx: usize, default: Kind) -> Kind {
        match ctx.parsed.args.get(idx).map(String::as_str) {
            Some("levels") => Kind::Levels,
            Some("points") => Kind::Points,
            _ => default,
        }
    }
}

/// Player targets (`EntityArgument.players()`): selectors filtered to players.
fn player_targets(ctx: &mut CommandCtx, raw: &str) -> Result<Vec<i32>, String> {
    let all = crate::resolve_entity_list(ctx, raw)?;
    Ok(all.into_iter().filter(|e| ctx.server.players().players.contains_key(e)).collect())
}

/// `ExperienceCommand.addExperience` (ExperienceCommand): each player gets the points or
/// levels and is tracked once (`tracker.track(player)`); the reply is NON_ZERO over them.
fn add_cmd(ctx: &mut CommandCtx, default: Kind) -> Result<(), String> {
    let kind = Kind::from_arg(ctx, 2, default);
    let raw = ctx.parsed.args[0].clone();
    let amount: i32 = ctx.parsed.args[1].parse().map_err(|_| lang_msg("parsing.int.invalid", &[&ctx.parsed.args[1]]))?;
    // `EntityArgument.getPlayers` (EntityArgument): no player is `argument.entity.notfound.player`.
    let players = crate::players_targets(ctx, &raw)?;
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for &pid in &players {
        match kind {
            Kind::Points => ctx.server.give_experience_points(pid, amount),
            Kind::Levels => ctx.server.give_experience_levels(pid, amount),
        }
        if let Some(p) = ctx.server.players_mut().players.get_mut(&pid) {
            p.sync_xp();
        }
        tracker.track(pid, 1);
    }
    respond(ctx, "add", kind, &tracker, amount);
    Ok(())
}

/// `ExperienceCommand.setExperience` (`ExperienceCommand`): each player is tracked with
/// whether its value was accepted (`track(player, set.test(player, amount))`). A points value at
/// or above the next level's requirement is refused for that player; no accepted player is
/// `commands.experience.set.points.invalid` (`ERROR_SET_POINTS_INVALID`).
fn set_cmd(ctx: &mut CommandCtx, default: Kind) -> Result<(), String> {
    let kind = Kind::from_arg(ctx, 2, default);
    let raw = ctx.parsed.args[0].clone();
    let amount: i32 = ctx.parsed.args[1].parse().map_err(|_| lang_msg("parsing.int.invalid", &[&ctx.parsed.args[1]]))?;
    let players = crate::players_targets(ctx, &raw)?;
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for &pid in &players {
        let Some(p) = ctx.server.players_mut().players.get_mut(&pid) else { continue };
        let mut bar = mc_rules::experience::ExperienceBar { level: p.xp_level, progress: p.xp_progress, total: p.xp_total };
        let accepted = match kind {
            Kind::Points => bar.set_points(amount),
            Kind::Levels => {
                bar.set_levels(amount);
                true
            }
        };
        p.xp_level = bar.level;
        p.xp_progress = bar.progress;
        p.xp_total = bar.total;
        if accepted {
            p.sync_xp();
        }
        tracker.track(pid, accepted as i32);
    }
    if tracker.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.experience.set.points.invalid", &[]));
    }
    respond(ctx, "set", kind, &tracker, amount);
    Ok(())
}

/// `ExperienceCommand.queryExperience` (`ExperienceCommand`): points are
/// `Mth.floor(experienceProgress * getXpNeededForNextLevel())`, levels the level.
fn query_cmd(ctx: &mut CommandCtx, kind: Kind) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let players = player_targets(ctx, &raw)?;
    // `EntityArgument.getPlayer` → `ERROR_NO_PLAYER` (`EntityArgument`), an
    // EXECUTION error: plain `create()`, so no `<--[HERE]` suffix.
    let pid = *players.first().ok_or_else(|| lang_msg("argument.entity.notfound.player", &[]))?;
    let value = {
        let p = ctx.server.players().players.get(&pid).ok_or_else(|| lang_msg("argument.entity.notfound.player", &[]))?;
        match kind {
            Kind::Points => (p.xp_progress * xp_needed(p.xp_level) as f32).floor() as i32,
            Kind::Levels => p.xp_level,
        }
    };
    let display = crate::entity_display_name(ctx.server, pid);
    player_cmds::send_feedback(
        ctx,
        Text::translatable_with(
            &format!("commands.experience.query.{}", kind.name()),
            vec![display, Text::literal(value.to_string())],
        ),
    );
    // `return result` (ExperienceCommand): the queried value.
    ctx.result = Some((true, value));
    Ok(())
}

/// `ExperienceCommand.addResponse` / `setResponse` (ExperienceCommand): NON_ZERO over the
/// tracked players, named when one counts, else counted; the total is the tracker's sum.
fn respond(ctx: &mut CommandCtx, verb: &str, kind: Kind, tracker: &ResponseTracker<i32>, amount: i32) {
    let key = format!("commands.experience.{verb}.{}.success", kind.name());
    let message = tracker.dispatch(
        ElementType::NonZero,
        |&pid, _| {
            Text::translatable_with(
                format!("{key}.single"),
                vec![Text::literal(amount.to_string()), crate::entity_display_name(ctx.server, pid)],
            )
        },
        |n, _| {
            Text::translatable_with(
                format!("{key}.multiple"),
                vec![Text::literal(amount.to_string()), Text::literal(n.to_string())],
            )
        },
    );
    // `return tracker.sendFeedback(...)` (ExperienceCommand): the tracked total.
    ctx.result = Some((true, tracker.total_value()));
    player_cmds::send_success(ctx, message);
}
