//! `/recipe give|take` — vanilla `RecipeCommand` (26.3,
//! `RecipeCommand`). The book state and the packets live in
//! `gameplay::advancements`; this file parses the arguments and words the
//! replies with vanilla's `commands.recipe.*` keys.

use mc_protocol::text::Text;

use crate::response::{ElementType, ResponseTracker};
use crate::{lang_msg, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (`RecipeCommand`).
const OP: u8 = 2;

/// Register `recipe give|take` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("recipe");
    d.require(root, OP);
    for label in ["give", "take"] {
        let act = d.child(root, NodeKind::Literal(label.into()), OP);
        let targets = d.child(
            act,
            NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
            OP,
        );
        // `give <targets> <recipe>` / `take <targets> <recipe>`.
        let recipe = d.child(targets, recipe_arg(), OP);
        let give = label == "give";
        d.on(recipe, OP, move |ctx| recipe_cmd(ctx, give, false));
        // `give <targets> *` / `take <targets> *`.
        let all = d.child(targets, NodeKind::Literal("*".into()), OP);
        d.on(all, OP, move |ctx| recipe_cmd(ctx, give, true));
    }
}

fn recipe_arg() -> NodeKind {
    NodeKind::Argument { name: "recipe".into(), arg: ArgumentKind::ResourceKey { registry: "minecraft:recipe" } }
}

/// The `targets` argument as `EntityArgument.players()`.
fn target_players(ctx: &mut CommandCtx) -> Result<Vec<i32>, String> {
    let raw = ctx.parsed.args[0].clone();
    let matched = crate::resolve_entities(ctx, &raw)?;
    let players: Vec<i32> = matched.into_iter().filter(|id| ctx.server.players().players.contains_key(id)).collect();
    if players.is_empty() {
        return Err(lang_msg("argument.player.unknown", &[]));
    }
    Ok(players)
}

/// `ResourceKeyArgument.getRecipe` (`ResourceKeyArgument`, 26.3):
/// the id with the default `minecraft` namespace, which must be a learnable
/// recipe (`filter(r -> !r.value().isSpecial())`), else `recipe.notFound`
/// (`ERROR_INVALID_RECIPE`, `ResourceKeyArgument`).
fn recipe_at(ctx: &CommandCtx, at: usize) -> Result<String, String> {
    let raw = &ctx.parsed.args[at];
    let id = if raw.contains(':') { raw.clone() } else { format!("minecraft:{raw}") };
    if !beichen_menu::recipebook::learnable_recipes().any(|m| m.id == id) {
        return Err(lang_msg("recipe.notFound", &[id.as_str()]));
    }
    Ok(id)
}

fn player_name(ctx: &CommandCtx, eid: i32) -> String {
    ctx.server.players().players.get(&eid).map(|p| p.identity.name.clone()).unwrap_or_default()
}

fn num(n: impl std::fmt::Display) -> Text {
    Text::literal(n.to_string())
}

/// `giveRecipes`/`takeRecipes` (`RecipeCommand`, 26.3): each player
/// is tracked with the recipes it gained or lost (`player.awardRecipes` /
/// `resetRecipes`), and the reply and the zero-result error come from
/// `RESPONSE_GIVE` / `RESPONSE_TAKE` (`RecipeCommand`).
fn recipe_cmd(ctx: &mut CommandCtx, give: bool, all: bool) -> Result<(), String> {
    let players = target_players(ctx)?;
    // `*` = every learnable recipe (`getLearnableRecipes()`, `RecipeCommand`).
    let recipe_ids: Vec<String> = if all {
        beichen_menu::recipebook::learnable_recipes().map(|m| m.id.to_owned()).collect()
    } else {
        vec![recipe_at(ctx, 1)?]
    };
    let mut response = ResponseTracker::new();
    for &eid in &players {
        let n = if give {
            ctx.server.unlock_recipes(eid, &recipe_ids, true)
        } else {
            ctx.server.forget_recipes(eid, &recipe_ids)
        };
        response.track(eid, n as i32);
    }
    let verb = if give { "give" } else { "take" };
    // `throwIfZero` on the non-zero count (`CommandResponseTracker`).
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg(&format!("commands.recipe.{verb}.failed"), &[]));
    }
    let message = response.dispatch(
        ElementType::NonZero,
        |&eid, total| {
            Text::translatable_with(
                format!("commands.recipe.{verb}.success.single"),
                vec![num(total), Text::literal(player_name(ctx, eid))],
            )
        },
        |count, total| {
            Text::translatable_with(format!("commands.recipe.{verb}.success.multiple"), vec![num(total), num(count)])
        },
    );
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}
