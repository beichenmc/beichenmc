//! `/advancement grant|revoke` — vanilla `AdvancementCommands` (26.2, `AdvancementCommands`).
//! The actions, the target expansion and the progress live in `gameplay::advancements`; this file
//! parses the arguments and words the replies with vanilla's `commands.advancement.*` keys. Vanilla
//! 26.2 registers no other subcommand.

use mc_protocol::text::Text;

use crate::response::{ElementType, ResponseTracker};
use crate::{lang_msg, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use crate::host::AdvancementAction as Action;

/// `Commands.LEVEL_GAMEMASTERS` (AdvancementCommands).
const OP: u8 = 2;

/// `AdvancementCommands.Mode`: which advancements around the target are included.
#[derive(Clone, Copy)]
enum Mode {
    Only,
    From,
    Until,
    Through,
}

impl Mode {
    /// `getAdvancements` for this mode: `(parents, children)` as the vanilla enum's flags.
    fn expand(self, server: &dyn crate::host::CommandHost, idx: usize) -> Vec<usize> {
        let (parents, children) = match self {
            Mode::Only => (false, false),
            Mode::From => (false, true),
            Mode::Until => (true, false),
            Mode::Through => (true, true),
        };
        server.advancement_command_targets(idx, parents, children)
    }
}

/// Register `advancement grant|revoke` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("advancement");
    d.require(root, OP);
    for (label, action) in [("grant", Action::Grant), ("revoke", Action::Revoke)] {
        let act = d.child(root, NodeKind::Literal(label.into()), OP);
        let targets = d.child(
            act,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
            OP,
        );
        // `only <advancement> [<criterion>]` (AdvancementCommands).
        let only = d.child(targets, NodeKind::Literal("only".into()), OP);
        let only_adv = d.child(only, advancement_arg(), OP);
        d.on(only_adv, OP, move |ctx| advancement_cmd(ctx, action, Mode::Only));
        let criterion = d.child(only_adv, NodeKind::Argument { name: "criterion".into(), arg: ArgumentKind::Greedy }, OP);
        // `AdvancementCommands`: the parsed advancement's criteria.
        d.ask_server(criterion);
        d.suggests(criterion, crate::suggest::Values::AdvancementCriteria);
        d.on(criterion, OP, move |ctx| criterion_cmd(ctx, action));
        // `from|until|through <advancement>` (AdvancementCommands).
        for (label, mode) in [("from", Mode::From), ("until", Mode::Until), ("through", Mode::Through)] {
            let lit = d.child(targets, NodeKind::Literal(label.into()), OP);
            let adv = d.child(lit, advancement_arg(), OP);
            d.on(adv, OP, move |ctx| advancement_cmd(ctx, action, mode));
        }
        // `everything` (AdvancementCommands).
        let everything = d.child(targets, NodeKind::Literal("everything".into()), OP);
        d.on(everything, OP, move |ctx| everything_cmd(ctx, action));
    }
}

fn advancement_arg() -> NodeKind {
    NodeKind::Argument { name: "advancement".into(), arg: ArgumentKind::ResourceKey { registry: "minecraft:advancement" } }
}

/// The `targets` argument as `EntityArgument.players()`: a name or selector, players only. Matches
/// that are not players are dropped; no player left is `argument.player.unknown`.
fn target_players(ctx: &mut CommandCtx) -> Result<Vec<i32>, String> {
    let raw = ctx.parsed.args[0].clone();
    let matched = crate::resolve_entities(ctx, &raw)?;
    let players: Vec<i32> = matched.into_iter().filter(|id| ctx.server.players().players.contains_key(id)).collect();
    if players.is_empty() {
        return Err(lang_msg("argument.player.unknown", &[]));
    }
    Ok(players)
}

/// The `advancement` argument as `ResourceArgument.getAdvancement` (ResourceArgument):
/// the id with the default `minecraft` namespace, or the 26.4 resource error
/// `argument.resource.not_found` ("Can't find element '%s' of type '%s'") with
/// the element id and the `minecraft:advancement` registry id. The 26.3-only
/// `advancement.advancementNotFound` key no longer exists in the 26.4 lang
/// table, so resolving it would emit the raw key to the player.
fn advancement_at(ctx: &mut CommandCtx, at: usize) -> Result<usize, String> {
    let raw = &ctx.parsed.args[at];
    let id = if raw.contains(':') { raw.clone() } else { format!("minecraft:{raw}") };
    beichen_state::advancements::tree().index_of(&id).ok_or_else(|| {
        lang_msg("argument.resource.not_found", &[&id, "minecraft:advancement"])
    })
}

fn player_name(ctx: &CommandCtx, eid: i32) -> String {
    ctx.server.players().players.get(&eid).map(|p| p.identity.name.clone()).unwrap_or_default()
}

fn num(n: usize) -> Text {
    Text::literal(n.to_string())
}

/// `/advancement <grant|revoke> <targets> only|from|until|through <advancement>`.
fn advancement_cmd(ctx: &mut CommandCtx, action: Action, mode: Mode) -> Result<(), String> {
    let players = target_players(ctx)?;
    let idx = advancement_at(ctx, 1)?;
    let ids = mode.expand(ctx.server, idx);
    perform(ctx, action, &players, &ids, true)
}

/// `/advancement <grant|revoke> <targets> everything`. `grant everything` is silent
/// (`showAdvancements = false`, AdvancementCommands); `revoke everything` is not.
fn everything_cmd(ctx: &mut CommandCtx, action: Action) -> Result<(), String> {
    let players = target_players(ctx)?;
    let show = action == Action::Revoke;
    let all: Vec<usize> = (0..beichen_state::advancements::tree().len()).collect();
    perform(ctx, action, &players, &all, show)
}

/// `/advancement <grant|revoke> <targets> only <advancement> <criterion>`.
fn criterion_cmd(ctx: &mut CommandCtx, action: Action) -> Result<(), String> {
    let players = target_players(ctx)?;
    let idx = advancement_at(ctx, 1)?;
    let criterion = ctx.parsed.args[2].clone();
    if beichen_state::advancements::tree().node(idx).trigger(&criterion).is_none() {
        return Err(Text::translatable_with(
            "commands.advancement.criterionNotFound",
            vec![ctx.server.advancement_name(idx), Text::literal(criterion)],
        )
        .to_plain());
    }
    // `CommandResponseTracker<ServerPlayer>` (AdvancementCommands): each target is tracked with
    // whether its criterion changed (`track(player, performCriterion)`).
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for &eid in &players {
        tracker.track(eid, ctx.server.advancement_perform_criterion_action(eid, action, idx, &criterion) as i32);
    }
    let stem = format!("{}.criterion.to", action.key());
    let adv_name = ctx.server.advancement_name(idx);
    finish(ctx, &tracker, &stem, &[Text::literal(criterion), adv_name])
}

/// `AdvancementCommands.perform`: each target is tracked with the count of advancements it
/// changed (`track(player, action.perform(...))`). The many-advancements count is
/// `advancements.size()`: the requested advancements, not the changed ones.
fn perform(ctx: &mut CommandCtx, action: Action, players: &[i32], ids: &[usize], show: bool) -> Result<(), String> {
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for &eid in players {
        tracker.track(eid, ctx.server.advancement_perform_action(eid, action, ids, show) as i32);
    }
    let (adv_shape, first) = if ids.len() == 1 {
        ("one", ctx.server.advancement_name(ids[0]))
    } else {
        ("many", num(ids.len()))
    };
    let stem = format!("{}.{adv_shape}.to", action.key());
    finish(ctx, &tracker, &stem, &[first])
}

/// The reply of `AdvancementCommands.perform` / `performCriterion` over a tracker. `stem` is
/// `commands.advancement.<action>.<shape>.to` and `fixed` the leading arguments; the trailing argument is
/// the lone target's name (`.one`) or the target count (`.many`). A zero total is the command error,
/// ANY-element over the targets; otherwise the NON_ZERO reply.
fn finish(ctx: &mut CommandCtx, tracker: &ResponseTracker<i32>, stem: &str, fixed: &[Text]) -> Result<(), String> {
    let total = tracker.total_value();
    let failed = total == 0;
    let suffix = if failed { "failure" } else { "success" };
    let ty = if failed { ElementType::Any } else { ElementType::NonZero };
    let message = tracker.dispatch(
        ty,
        |&eid, _| Text::translatable_with(format!("{stem}.one.{suffix}"), with_last(fixed, Text::literal(player_name(ctx, eid)))),
        |n, _| Text::translatable_with(format!("{stem}.many.{suffix}"), with_last(fixed, num(n))),
    );
    if failed {
        return Err(message.to_plain());
    }
    // `return tracker.sendFeedback(...)` (AdvancementCommands, 261, 286): the summed change counts.
    ctx.result = Some((true, total));
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}

fn with_last(fixed: &[Text], last: Text) -> Vec<Text> {
    let mut args = fixed.to_vec();
    args.push(last);
    args
}
