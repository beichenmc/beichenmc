//! `/particle` — vanilla `ParticleCommand` over the `minecraft:particle` argument
//! (`ParticleArgument`): a particle type id, optionally followed by an SNBT compound that
//! the type's `MapCodec` decodes (the `*ParticleOption*` codecs under `core/particles/`). The result is
//! one `ClientboundLevelParticlesPacket` per viewer in the source level within range
//! (`ServerLevel.sendParticles`, ServerLevel).

use bytes::Bytes;
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_protocol::metadata::{ParticleData, ParticleOptions, PositionSource};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_protocol::Encode;

use crate::{float_at, int_min_at, lang_msg, vec3_at, world_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::conn::ConnExt;

/// `Commands.LEVEL_GAMEMASTERS` (ParticleCommand).
const OP: u8 = 2;

/// Registry key of `Registries.PARTICLE_TYPE`.
const PARTICLE_TYPE: &str = "minecraft:particle_type";

/// Tokens the `minecraft:particle` argument spans at the head of `tokens` (ParticleArgument):
/// the type id and, only when `{` directly follows it, the SNBT options compound. The compound may hold
/// spaces, so it spans as many whitespace tokens as its braces need. 0 when no complete argument starts here.
pub(crate) fn particle_token_count(tokens: &[&str]) -> usize {
    let Some(first) = tokens.first() else { return 0 };
    let Some(open) = first.find('{') else { return 1 };
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, tok) in tokens.iter().enumerate() {
        let from = if i == 0 { open } else { 0 };
        for c in tok[from..].chars() {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => quote = Some(c),
                '{' => depth += 1,
                '}' => {
                    // The scan starts on the opening `{`, so `depth` is at least 1 here.
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
    }
    0
}

/// `ParticleArgument.readParticle` (ParticleArgument): `Identifier.read`, the registry lookup
/// (`particle.notFound`), the optional `{…}` options, then the type codec (`particle.invalidOptions`).
pub fn parse_particle(raw: &str) -> Result<ParticleOptions, String> {
    let (name, options) = match raw.find('{') {
        Some(i) => (&raw[..i], &raw[i..]),
        None => (raw, ""),
    };
    let id: mc_protocol::Identifier = name.parse().map_err(|_| lang_msg("argument.id.invalid", &[]))?;
    let key = id.to_string();
    let particle_type = mc_data::registry::protocol_id(PARTICLE_TYPE, &key)
        .ok_or_else(|| lang_msg("particle.notFound", &[key.as_str()]))?;
    let compound = if options.is_empty() {
        Compound::default()
    } else {
        mc_nbt::snbt::parse_compound(options).map_err(|e| lang_msg("particle.invalidOptions", &[e.to_string().as_str()]))?
    };
    let data = particle_data(&key, &compound).map_err(|e| lang_msg("particle.invalidOptions", &[e.as_str()]))?;
    Ok(ParticleOptions { particle_type, data })
}

/// The per-type options codec of `ParticleTypes` (the `CODEC`/`codec` of each `*ParticleOption`). Simple
/// particles ignore their options (`MapCodec.unit`), so any compound is accepted for them.
fn particle_data(key: &str, c: &Compound) -> Result<ParticleData, String> {
    let short = key.strip_prefix("minecraft:").unwrap_or(key);
    Ok(match short {
        // BlockParticleOption.codec: `block_state` (BlockParticleOption).
        "block" | "block_marker" | "falling_dust" | "dust_pillar" | "block_crumble" => {
            ParticleData::BlockState(block_state(required(c, "block_state")?)?.0 as i32)
        }
        // DustParticleOptions.CODEC: `color` RGB, `scale` (DustParticleOptions).
        "dust" => ParticleData::Dust {
            color: rgb(required(c, "color")?)?,
            scale: scale(required(c, "scale")?)?,
        },
        // DustColorTransitionOptions.CODEC: `from_color`, `to_color`, `scale`.
        "dust_color_transition" => ParticleData::DustTransition {
            from_color: rgb(required(c, "from_color")?)?,
            to_color: rgb(required(c, "to_color")?)?,
            scale: scale(required(c, "scale")?)?,
        },
        // ColorParticleOption.codec: ARGB `color` (ColorParticleOption).
        "entity_effect" | "tinted_leaves" | "flash" => ParticleData::Color(argb(required(c, "color")?)?),
        // SpellParticleOption.codec: optional RGB `color` (default -1) and `power` (default 1).
        "effect" | "instant_effect" => ParticleData::Spell {
            color: match c.get("color") {
                Some(t) => rgb(t)?,
                None => -1,
            },
            power: match c.get("power") {
                Some(t) => as_float(t)?,
                None => 1.0,
            },
        },
        // PowerParticleOption.codec: optional `power`, default 1 (PowerParticleOption).
        "dragon_breath" => ParticleData::Power(match c.get("power") {
            Some(t) => as_float(t)?,
            None => 1.0,
        }),
        // ItemParticleOption.codec: `item` as an ItemStackTemplate (ItemParticleOption).
        "item" => ParticleData::Item(Box::new(item_template(required(c, "item")?)?)),
        // SculkChargeParticleOptions.CODEC: `roll`.
        "sculk_charge" => ParticleData::SculkCharge(as_float(required(c, "roll")?)?),
        // ShriekParticleOption.CODEC: `delay` (Codec.INT).
        "shriek" => ParticleData::Shriek(as_int(required(c, "delay")?)?),
        // TrailParticleOption.CODEC: `target` Vec3, `color` RGB, `duration` POSITIVE_INT.
        "trail" => ParticleData::Trail {
            target: vec3(required(c, "target")?)?,
            color: rgb(required(c, "color")?)?,
            duration: positive(required(c, "duration")?)?,
        },
        // VibrationParticleOption.CODEC: `destination` (block sources only), `arrival_in_ticks`.
        "vibration" => ParticleData::Vibration {
            source: position_source(required(c, "destination")?)?,
            arrival_in_ticks: as_int(required(c, "arrival_in_ticks")?)?,
        },
        // GeyserParticleOptions.codec: `water_blocks` POSITIVE_INT (GeyserParticleOptions).
        "geyser" | "geyser_plume" => ParticleData::Geyser {
            water_blocks: positive(required(c, "water_blocks")?)?,
        },
        // GeyserBaseParticleOptions.codec: `water_blocks` then `burst_impulse_base` (GeyserBaseParticleOptions).
        "geyser_base" | "geyser_poof" => ParticleData::GeyserBase {
            water_blocks: positive(required(c, "water_blocks")?)?,
            burst_impulse_base: as_float(required(c, "burst_impulse_base")?)?,
        },
        _ => ParticleData::None,
    })
}

fn required<'a>(c: &'a Compound, key: &str) -> Result<&'a Tag, String> {
    c.get(key).ok_or_else(|| format!("No key {key} in MapLike"))
}

fn as_float(tag: &Tag) -> Result<f32, String> {
    Ok(as_double(tag)? as f32)
}

fn as_int(tag: &Tag) -> Result<i32, String> {
    Ok(as_double(tag)? as i32)
}

fn as_double(tag: &Tag) -> Result<f64, String> {
    tag.as_f64().ok_or_else(|| format!("Not a number: {}", tag.to_snbt()))
}

/// `ExtraCodecs.POSITIVE_INT` (ExtraCodecs).
fn positive(tag: &Tag) -> Result<i32, String> {
    let v = as_int(tag)?;
    if v < 1 {
        return Err(format!("Value must be positive: {v}"));
    }
    Ok(v)
}

/// `ScalableParticleOptionsBase.SCALE` — `Codec.FLOAT` within `[0.01; 4.0]`.
fn scale(tag: &Tag) -> Result<f32, String> {
    let v = as_float(tag)?;
    if !(0.01..=4.0).contains(&v) {
        return Err(format!("Value must be within range [0.01;4.0]: {v}"));
    }
    Ok(v)
}

/// `ExtraCodecs.RGB_COLOR_CODEC` / `ARGB_COLOR_CODEC` (ExtraCodecs): a bare int, or the
/// float channels of `ARGB.colorFromFloat` (`Mth.floor(v * 255)` per channel; RGB is opaque).
fn color(tag: &Tag, with_alpha: bool) -> Result<i32, String> {
    let Tag::List(list) = tag else {
        return as_int(tag);
    };
    let want = if with_alpha { 4 } else { 3 };
    let v: Vec<f32> = list.iter().map(as_float).collect::<Result<_, _>>()?;
    if v.len() != want {
        return Err(format!("Expected {want} floats, got {}", v.len()));
    }
    let channel = |f: f32| ((f * 255.0).floor() as i32) & 0xFF;
    let (alpha, rgb) = if with_alpha { (channel(v[3]), &v[..3]) } else { (255, &v[..]) };
    Ok(alpha << 24 | channel(rgb[0]) << 16 | channel(rgb[1]) << 8 | channel(rgb[2]))
}

fn rgb(tag: &Tag) -> Result<i32, String> {
    color(tag, false)
}

fn argb(tag: &Tag) -> Result<i32, String> {
    color(tag, true)
}

/// `Vec3.CODEC` — a list of three doubles (Vec3).
fn vec3(tag: &Tag) -> Result<Vec3, String> {
    let Tag::List(list) = tag else {
        return Err("Expected a list of 3 numbers".into());
    };
    let v: Vec<f64> = list.iter().map(as_double).collect::<Result<_, _>>()?;
    match v.as_slice() {
        &[x, y, z] => Ok(Vec3::new(x, y, z)),
        _ => Err(format!("Expected 3 numbers, got {}", v.len())),
    }
}

/// `BlockState` codec with the string alternative (BlockParticleOption): a `name[k=v]` string,
/// or `{Name, Properties}`.
fn block_state(tag: &Tag) -> Result<mc_data::block::BlockState, String> {
    match tag {
        Tag::String(s) => world_cmds::parse_block_state(s),
        Tag::Compound(c) => {
            let name = c.get_str("Name").ok_or("No key Name in MapLike")?;
            let mut spec = name.to_string();
            if let Some(props) = c.get_compound("Properties") {
                let mut parts = Vec::with_capacity(props.len());
                for (k, v) in props.iter() {
                    let v = v.as_str().ok_or_else(|| format!("Property {k} must be a string"))?;
                    parts.push(format!("{k}={v}"));
                }
                if !parts.is_empty() {
                    spec = format!("{name}[{}]", parts.join(","));
                }
            }
            world_cmds::parse_block_state(&spec)
        }
        _ => Err("block_state must be a string or a compound".into()),
    }
}

/// `ItemStackTemplate.CODEC` — an item id string, or the `{id, count, components}` map.
fn item_template(tag: &Tag) -> Result<mc_protocol::item::ItemStackTemplate, String> {
    match tag {
        Tag::String(id) => {
            let mut c = Compound::default();
            c.put_str("id", id.as_str());
            crate::snbt_stack_template(&c)
        }
        Tag::Compound(c) => crate::snbt_stack_template(c),
        _ => Err("item must be an item id or a compound".into()),
    }
}

/// `PositionSource.CODEC` restricted by `VibrationParticleOption`'s `SAFE_POSITION_SOURCE_CODEC`
/// (VibrationParticleOption): the `block` source only, `{type, pos}` with `pos` the `BlockPos` int triple.
fn position_source(tag: &Tag) -> Result<PositionSource, String> {
    let c = tag.as_compound().ok_or("destination must be a compound")?;
    match c.get_str("type") {
        Some("minecraft:block") => {}
        Some("minecraft:entity") => return Err("Entity position sources are not allowed".into()),
        Some(other) => return Err(format!("Unknown position source type {other}")),
        None => return Err("No key type in MapLike".into()),
    }
    let v: Vec<i32> = match required(c, "pos")? {
        Tag::IntArray(v) => v.clone(),
        Tag::List(l) => l.iter().map(as_int).collect::<Result<_, _>>()?,
        _ => return Err("pos must be an int array of 3".into()),
    };
    match v.as_slice() {
        &[x, y, z] => Ok(PositionSource::Block(BlockPos::new(x, y, z))),
        _ => Err(format!("Expected 3 ints, got {}", v.len())),
    }
}

/// The `/particle` arguments after the type: the source/resolved position, spread, speed, count, the
/// force flag, and the viewers (`None` = every online player).
struct Call {
    pos: (f64, f64, f64),
    delta: (f64, f64, f64),
    speed: f32,
    count: i32,
    force: bool,
    viewers: Option<String>,
}

/// `ParticleCommand.sendParticles` (ParticleCommand): the packet goes to every viewer in the
/// source level whose block center is closer than 32 blocks (512 when forced, ServerLevel).
/// Zero recipients is `commands.particle.failed`; otherwise the registry key is echoed.
fn send(ctx: &mut CommandCtx, call: Call) -> Result<(), String> {
    let particle = parse_particle(&ctx.parsed.args[0])?;
    let type_key = mc_data::registry::entry_name(PARTICLE_TYPE, particle.particle_type).unwrap_or("minecraft:unknown");
    // `EntityArgument.getPlayers` (EntityArgument): an empty selector is `argument.entity.notfound.player`.
    let viewers: Vec<i32> = match &call.viewers {
        Some(raw) => crate::players_targets(ctx, raw)?,
        None => ctx.server.players().players.keys().copied().collect(),
    };
    let level = ctx.source_level();
    let (x, y, z) = call.pos;
    let range = if call.force { 512.0 } else { 32.0 };
    let mut body = Vec::with_capacity(64);
    // `/particle` uses the 11-argument constructor: one speed for every axis
    // and `RandomizationType.DEFAULT` (`LevelParticlesPacket` ctor,
    // `ParticleCommand`).
    wp::LevelParticles {
        override_limiter: call.force,
        ..wp::LevelParticles::uniform(
            particle,
            x,
            y,
            z,
            (call.delta.0 as f32, call.delta.1 as f32, call.delta.2 as f32),
            call.speed,
            call.count,
        )
    }
    .encode(&mut body);
    let bytes = Bytes::from(body);
    let mut sent = 0usize;
    for eid in viewers {
        let Some(p) = ctx.server.players().players.get(&eid) else { continue };
        if p.level != level {
            continue;
        }
        // `Vec3i.distToCenterSqr` against the player's block position (`blockPosition()`).
        let dx = p.pos.x.floor() + 0.5 - x;
        let dy = p.pos.y.floor() + 0.5 - y;
        let dz = p.pos.z.floor() + 0.5 - z;
        if dx * dx + dy * dy + dz * dz >= range * range {
            continue;
        }
        p.conn.send_shared(wp::LevelParticles::ID, bytes.clone());
        sent += 1;
    }
    if sent == 0 {
        return Err(lang_msg("commands.particle.failed", &[]));
    }
    crate::player_cmds::send_success(
        ctx,
        Text::translatable_with("commands.particle.success", vec![Text::literal(type_key)]),
    );
    Ok(())
}

/// The full form `particle <name> <pos> <delta> <speed> <count> …`: particle at 0, pos at 1..4, delta at
/// 4..7, speed at 7, count at 8 (ParticleCommand). `pos` centers, `delta` does not
/// (`Vec3Argument.vec3()` / `vec3(false)`).
fn spread(ctx: &mut CommandCtx, force: bool, viewers: Option<String>) -> Result<(), String> {
    let pos = vec3_at(ctx, 1, true)?;
    let delta = vec3_at(ctx, 4, false)?;
    let speed = float_at(ctx, 7, 0.0)?;
    let count = int_min_at(ctx, 8, 0)?;
    send(ctx, Call { pos, delta, speed, count, force, viewers })
}

/// Register `/particle` (ParticleCommand).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("particle");
    d.require(root, OP);
    let name = d.child(root, NodeKind::Argument { name: "name".into(), arg: ArgumentKind::Particle }, OP);
    // particle <name> — the source position, no spread, speed 0, count 0, every player.
    d.on(name, OP, |ctx| {
        let pos = ctx.source_position();
        send(ctx, Call { pos, delta: (0.0, 0.0, 0.0), speed: 0.0, count: 0, force: false, viewers: None })
    });
    let pos = d.child(name, NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::Vec3 }, OP);
    d.on(pos, OP, |ctx| {
        let at = vec3_at(ctx, 1, true)?;
        send(ctx, Call { pos: at, delta: (0.0, 0.0, 0.0), speed: 0.0, count: 0, force: false, viewers: None })
    });
    let delta = d.child(pos, NodeKind::Argument { name: "delta".into(), arg: ArgumentKind::Vec3 }, OP);
    d.wire_raw(delta, "minecraft:vec3", vec![0]);
    let speed = d.child(delta, NodeKind::Argument { name: "speed".into(), arg: ArgumentKind::FloatMin { min: 0.0 } }, OP);
    let count = d.child(
        speed,
        NodeKind::Argument { name: "count".into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: None } },
        OP,
    );
    d.on(count, OP, |ctx| spread(ctx, false, None));

    // … [force|normal] [viewers] — `force` and `normal` are literals, `viewers` is `EntityArgument.players()`.
    let viewers_kind = || ArgumentKind::Entity { single: false, players_only: true };
    let force = d.child(count, NodeKind::Literal("force".into()), OP);
    d.on(force, OP, |ctx| spread(ctx, true, None));
    let force_viewers = d.child(force, NodeKind::Argument { name: "viewers".into(), arg: viewers_kind() }, OP);
    d.on(force_viewers, OP, |ctx| {
        let viewers = ctx.parsed.args[9].clone();
        spread(ctx, true, Some(viewers))
    });
    let normal = d.child(count, NodeKind::Literal("normal".into()), OP);
    d.on(normal, OP, |ctx| spread(ctx, false, None));
    let normal_viewers = d.child(normal, NodeKind::Argument { name: "viewers".into(), arg: viewers_kind() }, OP);
    d.on(normal_viewers, OP, |ctx| {
        let viewers = ctx.parsed.args[9].clone();
        spread(ctx, false, Some(viewers))
    });
}
