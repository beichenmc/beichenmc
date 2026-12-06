//! `/playsound` and `/stopsound` — vanilla `PlaySoundCommand` and `StopSoundCommand`.
//! The sound is a `minecraft:resource_location` (`IdentifierArgument.id()`) sent as a direct variable-range
//! `SoundEvent` (`SoundEvent.createVariableRangeEvent`, no fixed range); the source is the `SoundSource`
//! wire ordinal.

use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_protocol::Identifier;

use crate::response::{ElementType, ResponseTracker};
use crate::{entity_display_name, float_at, float_in, lang_msg, vec3_at, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::conn::ConnExt;

/// `Commands.LEVEL_GAMEMASTERS` (PlaySoundCommand, StopSoundCommand).
const OP: u8 = 2;

/// `SoundSource` in declaration order (SoundSource): the `source.getName()` literal and the
/// wire ordinal (`writeEnum`).
const SOURCES: [(&str, i32); 11] = [
    ("master", 0),
    ("music", 1),
    ("record", 2),
    ("weather", 3),
    ("block", 4),
    ("hostile", 5),
    ("neutral", 6),
    ("player", 7),
    ("ambient", 8),
    ("voice", 9),
    ("ui", 10),
];

/// The `sound` identifier argument at `at` (`IdentifierArgument.getId`).
fn sound_at(ctx: &CommandCtx, at: usize) -> Result<Identifier, String> {
    ctx.parsed.args[at].parse::<Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))
}

/// The parsed shape of one `/playsound` call: the `SoundSource` ordinal, where the targets and the
/// position come from (`None` = the calling player / the source position), and the three floats.
struct Play {
    source: i32,
    targets: Option<usize>,
    pos: Option<usize>,
    volume: f32,
    pitch: f32,
    min_volume: f32,
}

/// `PlaySoundCommand.playSound` (PlaySoundCommand). A target beyond the audible range is
/// skipped unless `minVolume > 0`, in which case it hears the sound two blocks toward the source at
/// `minVolume` (PlaySoundCommand). No recipient is `commands.playsound.failed`.
fn play(ctx: &mut CommandCtx, sound: Identifier, req: Play) -> Result<(), String> {
    let players: Vec<i32> = match req.targets {
        Some(at) => {
            let raw = ctx.parsed.args[at].clone();
            crate::players_targets(ctx, &raw)?
        }
        None => ctx.player.filter(|id| ctx.server.players().players.contains_key(id)).into_iter().collect(),
    };
    let position = match req.pos {
        Some(at) => vec3_at(ctx, at, true)?,
        None => ctx.source_position(),
    };
    let level = ctx.source_level();
    // `SoundEvent.getRange(volume)` (SoundEvent), squared as float (`Mth.square`).
    let range: f32 = if req.volume > 1.0 { 16.0 * req.volume } else { 16.0 };
    let max_dist_sq = (range * range) as f64;
    // `level.getRandom().nextLong()` is drawn once per call, before the player loop (PlaySoundCommand).
    let seed = ctx.server.level_mut(level).world_ticks.random.next_long();
    let (px, py, pz) = position;
    // `CommandResponseTracker<ServerPlayer> tracker` (PlaySoundCommand): one track per recipient.
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for eid in players {
        let Some(p) = ctx.server.players().players.get(&eid) else { continue };
        if p.level != level {
            continue;
        }
        let (dx, dy, dz) = (px - p.pos.x, py - p.pos.y, pz - p.pos.z);
        let dist_sq = dx * dx + dy * dy + dz * dz;
        let (at, volume) = if dist_sq > max_dist_sq {
            if req.min_volume <= 0.0 {
                continue;
            }
            let distance = dist_sq.sqrt();
            (
                (p.pos.x + dx / distance * 2.0, p.pos.y + dy / distance * 2.0, p.pos.z + dz / distance * 2.0),
                req.min_volume,
            )
        } else {
            (position, req.volume)
        };
        // `ClientboundSoundPacket`: fixed-point x*8 coordinates (ClientboundSoundPacket).
        let packet = wp::Sound {
            sound: SoundEvent::Direct { name: sound.clone(), fixed_range: None },
            source: req.source,
            x: (at.0 * 8.0) as i32,
            y: (at.1 * 8.0) as i32,
            z: (at.2 * 8.0) as i32,
            volume,
            pitch: req.pitch,
            seed,
        };
        p.conn.send(wp::Sound::ID, &packet);
        tracker.track(eid, 1);
    }
    // `ERROR_TOO_FAR` when no recipient was reached (`messages(ERROR_TOO_FAR, …)`, PlaySoundCommand):
    // `tracker.sendFeedback(source, true, RESPONSE_PLAY, sound)` is NON_ZERO.
    if tracker.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.playsound.failed", &[]));
    }
    let name = sound.to_string();
    let message = tracker.dispatch(
        ElementType::NonZero,
        |&eid, _| {
            Text::translatable_with(
                "commands.playsound.success.single",
                vec![Text::literal(name.clone()), entity_display_name(ctx.server, eid)],
            )
        },
        |n, _| {
            Text::translatable_with(
                "commands.playsound.success.multiple",
                vec![Text::literal(name.clone()), Text::literal(n.to_string())],
            )
        },
    );
    // The total is one per recipient (`track(player)`, value 1).
    ctx.result = Some((true, tracker.total_value()));
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}

/// `StopSoundCommand.stopSound` (StopSoundCommand): the packet goes to every target, whatever
/// their level, and the feedback names the source and sound that were given.
fn stop(ctx: &mut CommandCtx, source: Option<(&'static str, i32)>, sound: Option<Identifier>) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets: Vec<i32> = crate::players_targets(ctx, &raw)?;
    let packet = wp::StopSound { source: source.map(|(_, ordinal)| ordinal), name: sound.clone() };
    for eid in &targets {
        if let Some(p) = ctx.server.players().players.get(eid) {
            p.conn.send(wp::StopSound::ID, &packet);
        }
    }
    let message = match (source, sound) {
        (Some((name, _)), Some(sound)) => Text::translatable_with(
            "commands.stopsound.success.source.sound",
            vec![Text::literal(sound.to_string()), Text::literal(name)],
        ),
        (Some((name, _)), None) => Text::translatable_with("commands.stopsound.success.source.any", vec![Text::literal(name)]),
        (None, Some(sound)) => {
            Text::translatable_with("commands.stopsound.success.sourceless.sound", vec![Text::literal(sound.to_string())])
        }
        (None, None) => Text::translatable_with("commands.stopsound.success.sourceless.any", vec![]),
    };
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}

/// The `sound` argument's provider: `SuggestionProviders.AVAILABLE_SOUNDS` — the wire id plus the
/// `sound_event` registry values (`SuggestionProviders`).
fn sound_hint(d: &mut Dispatcher, node: usize) {
    d.nodes[node].suggestion = Some("minecraft:available_sounds".parse().expect("static id"));
    d.suggests(node, crate::suggest::Values::Sounds);
}

/// Register `/playsound` (PlaySoundCommand) and `/stopsound` (StopSoundCommand).
pub fn register(d: &mut Dispatcher) {
    let players = || ArgumentKind::Entity { single: false, players_only: true };

    // playsound <sound> [<source> [<targets> [<pos> [<volume> [<pitch> [<minVolume>]]]]]]
    let root = d.literal("playsound");
    d.require(root, OP);
    let sound = d.child(root, NodeKind::Argument { name: "sound".into(), arg: ArgumentKind::ResourceLocation }, OP);
    // `SuggestionProviders.AVAILABLE_SOUNDS` (`SuggestionProviders`).
    sound_hint(d, sound);
    d.on(sound, OP, |ctx| {
        let s = sound_at(ctx, 0)?;
        play(ctx, s, Play { source: 0, targets: None, pos: None, volume: 1.0, pitch: 1.0, min_volume: 0.0 })
    });
    for (literal, source) in SOURCES {
        let src = d.child(sound, NodeKind::Literal(literal.into()), OP);
        d.on(src, OP, move |ctx| {
            let s = sound_at(ctx, 0)?;
            play(ctx, s, Play { source, targets: None, pos: None, volume: 1.0, pitch: 1.0, min_volume: 0.0 })
        });
        // Argument indices: sound 0, targets 1, pos 2..5, volume 5, pitch 6, minVolume 7.
        let targets = d.child(src, NodeKind::Argument { name: "targets".into(), arg: players() }, OP);
        d.on(targets, OP, move |ctx| {
            let s = sound_at(ctx, 0)?;
            play(ctx, s, Play { source, targets: Some(1), pos: None, volume: 1.0, pitch: 1.0, min_volume: 0.0 })
        });
        let pos = d.child(targets, NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::Vec3 }, OP);
        d.on(pos, OP, move |ctx| {
            let s = sound_at(ctx, 0)?;
            play(ctx, s, Play { source, targets: Some(1), pos: Some(2), volume: 1.0, pitch: 1.0, min_volume: 0.0 })
        });
        // `volume` — `floatArg(0.0F)`; `pitch` — `floatArg(0.0F, 2.0F)`; `minVolume` — `floatArg(0.0F, 1.0F)`
        // (PlaySoundCommand).
        let volume = d.child(pos, NodeKind::Argument { name: "volume".into(), arg: ArgumentKind::FloatMin { min: 0.0 } }, OP);
        d.on(volume, OP, move |ctx| {
            let s = sound_at(ctx, 0)?;
            let volume = float_at(ctx, 5, 0.0)?;
            play(ctx, s, Play { source, targets: Some(1), pos: Some(2), volume, pitch: 1.0, min_volume: 0.0 })
        });
        let pitch = d.child(
            volume,
            NodeKind::Argument { name: "pitch".into(), arg: ArgumentKind::FloatBounded { min: 0.0, max: 2.0 } },
            OP,
        );
        d.on(pitch, OP, move |ctx| {
            let s = sound_at(ctx, 0)?;
            let volume = float_at(ctx, 5, 0.0)?;
            let pitch = float_in(ctx, 6, 0.0, 2.0)?;
            play(ctx, s, Play { source, targets: Some(1), pos: Some(2), volume, pitch, min_volume: 0.0 })
        });
        let min_volume = d.child(
            pitch,
            NodeKind::Argument { name: "minVolume".into(), arg: ArgumentKind::FloatBounded { min: 0.0, max: 1.0 } },
            OP,
        );
        d.on(min_volume, OP, move |ctx| {
            let s = sound_at(ctx, 0)?;
            let volume = float_at(ctx, 5, 0.0)?;
            let pitch = float_in(ctx, 6, 0.0, 2.0)?;
            let min_volume = float_in(ctx, 7, 0.0, 1.0)?;
            play(ctx, s, Play { source, targets: Some(1), pos: Some(2), volume, pitch, min_volume })
        });
    }

    // stopsound <targets> [* <sound> | <source> [<sound>]]
    let root = d.literal("stopsound");
    d.require(root, OP);
    let targets = d.child(root, NodeKind::Argument { name: "targets".into(), arg: players() }, OP);
    d.on(targets, OP, |ctx| stop(ctx, None, None));
    let all = d.child(targets, NodeKind::Literal("*".into()), OP);
    let all_sound = d.child(all, NodeKind::Argument { name: "sound".into(), arg: ArgumentKind::ResourceLocation }, OP);
    sound_hint(d, all_sound);
    d.on(all_sound, OP, |ctx| {
        let s = sound_at(ctx, 1)?;
        stop(ctx, None, Some(s))
    });
    for (literal, source) in SOURCES {
        let src = d.child(targets, NodeKind::Literal(literal.into()), OP);
        d.on(src, OP, move |ctx| stop(ctx, Some((literal, source)), None));
        let src_sound = d.child(src, NodeKind::Argument { name: "sound".into(), arg: ArgumentKind::ResourceLocation }, OP);
        sound_hint(d, src_sound);
        d.on(src_sound, OP, move |ctx| {
            let s = sound_at(ctx, 1)?;
            stop(ctx, Some((literal, source)), Some(s))
        });
    }
}
