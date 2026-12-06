//! `/random` (RandomCommand, 26.2) and the server's named random sequences
//! (`world/RandomSequences`, `world/RandomSequence`).
//!
//! A named sequence is a `XoroshiroRandomSource` keyed by its id: its seed is the world seed (or 0)
//! XOR the salt, upgraded to 128 bits, XORed with the hash of the id when ids are included, then
//! mixed. A sequence-less `value`/`roll` draws from an unseeded source, as vanilla draws from
//! `ServerLevel.getRandom()`.

pub use beichen_world::random_sequences::{load_random_sequences, RandomSequences};

use mc_protocol::text::Text;
use mc_random::XoroshiroRandomSource;

use crate::attribute_cmds::normalize_id;
use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (RandomCommand: the sequence and `reset` forms).
const GAMEMASTERS: u8 = 2;

/// Register `/random` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("random");
    // `RandomCommand.drawRandomValueTree` (RandomCommand), for `value` (announce false) and `roll` (announce true).
    for (word, announce) in [("value", false), ("roll", true)] {
        let draw = d.child(root, NodeKind::Literal(word.into()), 0);
        let range = d.child(draw, NodeKind::Argument { name: "range".into(), arg: ArgumentKind::IntRange }, 0);
        d.on(range, 0, move |ctx| sample(ctx, announce));
        let seq = d.child(range, NodeKind::Argument { name: "sequence".into(), arg: ArgumentKind::ResourceLocation }, GAMEMASTERS);
        // The sequence argument carries vanilla's own `.requires(LEVEL_GAMEMASTERS)` (`RandomCommand`), unlike
        // the rest of the draw tree, and Paper gives it its own Bukkit node
        // (`minecraft.command.random.sequence.roll`/`.value`, Paper's RandomCommand patch): the node opens it for a
        // holder of any op level, while the wire `restricted` bit mirrors the vanilla declaration.
        d.restrict(seq);
        d.permission(seq, format!("minecraft.command.random.sequence.{word}"));
        // `RandomCommand.suggestRandomSequence` (`RandomCommand`).
        d.ask_server(seq);
        d.suggests(seq, crate::suggest::Values::RandomSequences);
        d.on(seq, GAMEMASTERS, move |ctx| sample(ctx, announce));
    }

    let reset = d.child(root, NodeKind::Literal("reset".into()), GAMEMASTERS);
    // `reset` carries vanilla's own `.requires(LEVEL_GAMEMASTERS)` (`RandomCommand`); Paper replaces it with
    // the `minecraft.command.random.reset` Bukkit node (Paper's RandomCommand patch), which opens it for a holder of
    // any op level.
    d.restrict(reset);
    d.permission(reset, "minecraft.command.random.reset");
    // `reset * [seed [includeWorldSeed [includeSequenceId]]]` (RandomCommand).
    let all = d.child(reset, NodeKind::Literal("*".into()), GAMEMASTERS);
    d.on(all, GAMEMASTERS, |ctx| reset_all(ctx, None));
    let all_seed = d.child(all, NodeKind::Argument { name: "seed".into(), arg: ArgumentKind::Integer }, GAMEMASTERS);
    d.on(all_seed, GAMEMASTERS, |ctx| {
        let defaults = seed_flags(ctx, 0)?;
        reset_all(ctx, Some(defaults))
    });
    let all_world = d.child(all_seed, NodeKind::Argument { name: "includeWorldSeed".into(), arg: ArgumentKind::Bool }, GAMEMASTERS);
    d.on(all_world, GAMEMASTERS, |ctx| {
        let defaults = seed_flags(ctx, 0)?;
        reset_all(ctx, Some(defaults))
    });
    let all_id = d.child(all_world, NodeKind::Argument { name: "includeSequenceId".into(), arg: ArgumentKind::Bool }, GAMEMASTERS);
    d.on(all_id, GAMEMASTERS, |ctx| {
        let defaults = seed_flags(ctx, 0)?;
        reset_all(ctx, Some(defaults))
    });

    // `reset <sequence> [seed [includeWorldSeed [includeSequenceId]]]` (RandomCommand).
    let one = d.child(reset, NodeKind::Argument { name: "sequence".into(), arg: ArgumentKind::ResourceLocation }, GAMEMASTERS);
    d.ask_server(one);
    d.suggests(one, crate::suggest::Values::RandomSequences);
    d.on(one, GAMEMASTERS, |ctx| reset_one(ctx, None));
    let one_seed = d.child(one, NodeKind::Argument { name: "seed".into(), arg: ArgumentKind::Integer }, GAMEMASTERS);
    d.on(one_seed, GAMEMASTERS, |ctx| {
        let flags = seed_flags(ctx, 1)?;
        reset_one(ctx, Some(flags))
    });
    let one_world =
        d.child(one_seed, NodeKind::Argument { name: "includeWorldSeed".into(), arg: ArgumentKind::Bool }, GAMEMASTERS);
    d.on(one_world, GAMEMASTERS, |ctx| {
        let flags = seed_flags(ctx, 1)?;
        reset_one(ctx, Some(flags))
    });
    let one_id =
        d.child(one_world, NodeKind::Argument { name: "includeSequenceId".into(), arg: ArgumentKind::Bool }, GAMEMASTERS);
    d.on(one_id, GAMEMASTERS, |ctx| {
        let flags = seed_flags(ctx, 1)?;
        reset_one(ctx, Some(flags))
    });
}

/// `(salt, includeWorldSeed, includeSequenceId)` from the arguments starting at `at`: the integer
/// salt, then the optional booleans (default `true`, RandomCommand).
fn seed_flags(ctx: &CommandCtx, at: usize) -> Result<(i32, bool, bool), String> {
    let salt = ctx.parsed.args[at].parse::<i32>().map_err(|_| lang_msg("parsing.int.invalid", &[&ctx.parsed.args[at]]))?;
    let flag = |i: usize| -> Result<bool, String> {
        match ctx.parsed.args.get(i) {
            None => Ok(true),
            Some(raw) => raw.parse::<bool>().map_err(|_| lang_msg("parsing.bool.invalid", &[raw])),
        }
    };
    Ok((salt, flag(at + 1)?, flag(at + 2)?))
}

/// `MinMaxBounds.Ints.fromReader`: `a`, `a..b`, `a..`, `..b`.
pub(crate) fn parse_int_range(raw: &str) -> Result<(Option<i32>, Option<i32>), String> {
    let bound = |s: &str| -> Result<Option<i32>, String> {
        if s.is_empty() {
            return Ok(None);
        }
        s.parse::<i32>().map(Some).map_err(|_| lang_msg("parsing.int.invalid", &[s]))
    };
    match raw.split_once("..") {
        Some((lo, hi)) => Ok((bound(lo)?, bound(hi)?)),
        None => {
            let value = bound(raw)?.ok_or_else(|| lang_msg("parsing.int.invalid", &[raw]))?;
            Ok((Some(value), Some(value)))
        }
    }
}

/// `RandomCommand.randomSample` (RandomCommand): `Mth.randomBetweenInclusive` over the
/// range, drawn from the named sequence when one is given. `roll` announces to every player.
fn sample(ctx: &mut CommandCtx, announce: bool) -> Result<(), String> {
    let raw_range = ctx.parsed.args[0].clone();
    let (lo, hi) = parse_int_range(&raw_range)?;
    let min = lo.unwrap_or(i32::MIN);
    let max = hi.unwrap_or(i32::MAX);
    let span = i64::from(max) - i64::from(min);
    if span == 0 {
        return Err(lang_msg("commands.random.error.range_too_small", &[]));
    }
    if span >= i64::from(i32::MAX) {
        return Err(lang_msg("commands.random.error.range_too_large", &[]));
    }
    // `random.nextInt(max - min + 1) + min`; `span + 1` fits an i32 because `span < i32::MAX`.
    let bound = (span + 1) as i32;
    let offset = match ctx.parsed.args.get(1).cloned() {
        Some(raw_sequence) => {
            let key = normalize_id(&raw_sequence)?;
            let world_seed = ctx.server.core().profile.world.seed;
            ctx.server.core_mut().random_sequences.get(&key, world_seed).next_int_bound(bound)
        }
        None => {
            // `ServerLevel.getRandom()`: an unseeded source (`SpreadCommand` draws its per-command seed
            // from `rand::random` the same way).
            XoroshiroRandomSource::new(rand::random::<i64>()).next_int_bound(bound)
        }
    };
    let value = offset.wrapping_add(min);
    if announce {
        // `RandomCommand`: the roll is announced under `source.getDisplayName()`.
        let who = crate::message_cmds::sender_display(ctx).to_plain();
        let line = lang_msg("commands.random.roll", &[&who, &value.to_string(), &min.to_string(), &max.to_string()]);
        ctx.server.broadcast_system_chat(Text::literal(line));
    } else {
        // `sendSuccess(..., false)` (`RandomCommand`) and `return value`.
        player_cmds::send_feedback(
            ctx,
            Text::translatable_with("commands.random.sample.success", vec![Text::literal(value.to_string())]),
        );
    }
    // `return value` (`RandomCommand`).
    ctx.result = Some((true, value));
    Ok(())
}

/// `RandomCommand.resetSequence` (RandomCommand): `reset(id, worldSeed)` or
/// `reset(id, worldSeed, salt, includeWorldSeed, includeSequenceId)`.
fn reset_one(ctx: &mut CommandCtx, explicit: Option<(i32, bool, bool)>) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let key = normalize_id(&raw)?;
    let world_seed = ctx.server.core().profile.world.seed;
    ctx.server.core_mut().random_sequences.reset(&key, world_seed, explicit);
    player_cmds::send_feedback(
        ctx,
        Text::translatable_with("commands.random.reset.success", vec![Text::literal(key.clone())]),
    );
    // `return 1` (`RandomCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}

/// `RandomCommand.resetAllSequences` (RandomCommand) and `resetAllSequencesAndSetNewDefaults`
/// (RandomCommand): optionally set the defaults, then clear every sequence.
fn reset_all(ctx: &mut CommandCtx, defaults: Option<(i32, bool, bool)>) -> Result<(), String> {
    if let Some((salt, world, id)) = defaults {
        ctx.server.core_mut().random_sequences.set_defaults(salt, world, id);
    }
    let count = ctx.server.core_mut().random_sequences.clear();
    player_cmds::send_feedback(
        ctx,
        Text::translatable_with("commands.random.reset.all.success", vec![Text::literal(count.to_string())]),
    );
    // `return count` (`RandomCommand`).
    ctx.result = Some((true, count as i32));
    Ok(())
}

