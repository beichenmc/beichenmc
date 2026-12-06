//! `/seed` — vanilla `SeedCommand`. `Commands` passes `checkPermissions` true on a dedicated
//! server, so the command needs `LEVEL_GAMEMASTERS`. The seed is the world's (`Level.getSeed`,
//! `Level`: the world-gen options seed, shared by every dimension).

use mc_protocol::text::{ClickEvent, HoverEvent, Text};

use crate::{player_cmds, CommandCtx, Dispatcher};

/// `Commands.LEVEL_GAMEMASTERS` (SeedCommand).
const OP: u8 = 2;

/// `ComponentUtils.copyOnClickText` (ComponentUtils): the number in green, with a
/// copy-to-clipboard click and the `chat.copy.click` hover, inside `chat.square_brackets`.
fn copy_on_click_text(text: &str) -> Text {
    let number = Text::literal(text)
        .named("green")
        .click(ClickEvent::CopyToClipboard(text.to_string()))
        .hover(HoverEvent::ShowText(Box::new(Text::translatable("chat.copy.click"))));
    Text::translatable_with("chat.square_brackets", vec![number])
}

/// `SeedCommand` body: `sendSuccess(commands.seed.success, false)` — the source's line only, no admin copy.
fn seed(ctx: &mut CommandCtx) -> Result<(), String> {
    let seed = ctx.server.level(ctx.source_level()).world.level_dat.seed;
    let text = Text::translatable_with("commands.seed.success", vec![copy_on_click_text(&seed.to_string())]);
    player_cmds::send_feedback(ctx, text);
    Ok(())
}

/// Register `/seed` (SeedCommand).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("seed");
    d.require(root, OP);
    d.on(root, OP, seed);
}
