//! `/place` — vanilla `PlaceCommand`.
//!
//! All four paths: `place feature <feature> [<pos>]`, `place jigsaw <pool>
//! <target> <max_depth> [<pos>]`, `place structure <structure> [<pos>]` and
//! `place template <template> [<pos>] [<rotation>] [<mirror>] [<integrity>]
//! [<seed>] [<strict>]`.

use mc_data::math::BlockPos;
use mc_protocol::text::Text;
use mc_random::RandomSource;
use mc_worldgen::structure::piece::{Mirror, Rotation};
use mc_worldgen::structure::processor::{BlockRotProcessor, Processor};
use mc_worldgen::structure::template::StructurePlaceSettings;

use crate::{int_at, lang_msg, player_cmds, world_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (PlaceCommand).
const OP: u8 = 2;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/place` (`PlaceCommand.register`, PlaceCommand).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("place");
    d.require(root, OP);
    let feature = d.child(root, literal("feature"), OP);
    let name = d.child(
        feature,
        arg("feature", ArgumentKind::Feature),
        OP,
    );
    d.on(name, OP, |ctx| feature_cmd(ctx, None));
    let pos = d.child(name, arg("pos", ArgumentKind::BlockPos), OP);
    d.on(pos, OP, |ctx| feature_cmd(ctx, Some(1)));

    // `PlaceCommand.register`'s structure branch (PlaceCommand).
    let structure = d.child(root, literal("structure"), OP);
    let stru = d.child(structure, arg("structure", ArgumentKind::ResourceKey { registry: "minecraft:worldgen/structure" }), OP);
    d.on(stru, OP, |ctx| structure_cmd(ctx, None));
    let spos = d.child(stru, arg("pos", ArgumentKind::BlockPos), OP);
    d.on(spos, OP, |ctx| structure_cmd(ctx, Some(1)));

    // `PlaceCommand.register`'s jigsaw branch (PlaceCommand).
    let jigsaw = d.child(root, literal("jigsaw"), OP);
    let pool = d.child(jigsaw, arg("pool", ArgumentKind::ResourceKey { registry: "minecraft:worldgen/template_pool" }), OP);
    let target = d.child(pool, arg("target", ArgumentKind::ResourceLocation), OP);
    let depth = d.child(target, arg("max_depth", ArgumentKind::IntegerRange { min: Some(1), max: Some(20) }), OP);
    d.on(depth, OP, |ctx| jigsaw_cmd(ctx, None));
    let jpos = d.child(depth, arg("position", ArgumentKind::BlockPos), OP);
    d.on(jpos, OP, |ctx| jigsaw_cmd(ctx, Some(3)));

    // `PlaceCommand.register`'s template branch (PlaceCommand): each optional
    // argument extends the chain, and every link executes.
    let template = d.child(root, literal("template"), OP);
    let tpl = d.child(template, arg("template", ArgumentKind::ResourceLocation), OP);
    // `PlaceCommand.SUGGEST_TEMPLATES` (`PlaceCommand`).
    d.ask_server(tpl);
    d.suggests(tpl, crate::suggest::Values::Templates);
    d.on(tpl, OP, |ctx| template_cmd(ctx, TemplateShape::default()));
    let mut parent = d.child(tpl, arg("pos", ArgumentKind::BlockPos), OP);
    let mut shape = TemplateShape { pos: true, ..TemplateShape::default() };
    d.on(parent, OP, move |ctx| template_cmd(ctx, shape));
    shape.rotation = true;
    parent = d.child(parent, arg("rotation", ArgumentKind::TemplateRotation), OP);
    d.on(parent, OP, move |ctx| template_cmd(ctx, shape));
    shape.mirror = true;
    parent = d.child(parent, arg("mirror", ArgumentKind::TemplateMirror), OP);
    d.on(parent, OP, move |ctx| template_cmd(ctx, shape));
    shape.integrity = true;
    parent = d.child(parent, arg("integrity", ArgumentKind::FloatBounded { min: 0.0, max: 1.0 }), OP);
    d.on(parent, OP, move |ctx| template_cmd(ctx, shape));
    shape.seed = true;
    parent = d.child(parent, arg("seed", ArgumentKind::Integer), OP);
    d.on(parent, OP, move |ctx| template_cmd(ctx, shape));
    shape.strict = true;
    parent = d.child(parent, NodeKind::Literal("strict".into()), OP);
    d.on(parent, OP, move |ctx| template_cmd(ctx, shape));
}

/// A namespaced id as `ResourceLocation.parse` reads it (`minecraft` by default).
fn namespaced(raw: &str) -> String {
    if raw.contains(':') { raw.to_string() } else { format!("minecraft:{raw}") }
}

/// The locator the placement commands run on: the live generator's when the level runs one;
/// otherwise a driver of the command's own (vanilla always has a generator, the port's test
/// worlds may not).
fn locator_for(ctx: &CommandCtx, level: beichen_state::level::LevelId) -> beichen_world::chunkgen::LocatorHandle {
    let lvl = ctx.server.level(level);
    match lvl.world.generator.as_ref() {
        Some(g) => g.locator(),
        None => beichen_world::chunkgen::LocatorHandle::standalone_with_config(
            lvl.worldgen.seed,
            beichen_state::level::preset_for(&lvl.dimension),
            Some(lvl.worldgen_data.clone()),
            lvl.spec.min_y,
            lvl.spec.max_y - lvl.spec.min_y,
            lvl.world.worldgen_config,
        ),
    }
}

/// `PlaceCommand.placeStructure` (PlaceCommand): the start must be valid
/// ("Failed to place structure"), its chunks loaded, then it is placed chunk by chunk.
fn structure_cmd(ctx: &mut CommandCtx, pos_at: Option<usize>) -> Result<(), String> {
    let args = ctx.parsed.args.clone();
    let level = ctx.source_level();
    let id = namespaced(&args[0]);
    let known = ctx.server.level(level).worldgen_data.clone().structure_registry().structure(&id).is_some();
    if !known {
        return Err(lang_msg("argument.resource.not_found", &[&id, "minecraft:structure"]));
    }
    let pos = match pos_at {
        Some(at) => {
            let p = world_cmds::parse_block_pos_at(ctx, &args[at..at + 3], level)?;
            world_cmds::check_loaded_in(ctx, p, level)?;
            p
        }
        None => {
            let (x, y, z) = ctx.source_position();
            BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32)
        }
    };
    let locator = locator_for(ctx, level);
    let seed = ctx.server.level(level).worldgen.seed;
    // `MH-066`: generate the structure start ONCE, check loaded chunks, and place from it directly.
    let start = ctx.server.generate_structure_start(&locator, seed, &id, pos)
        .ok_or_else(|| lang_msg("commands.place.structure.failed", &[]))?;
    let bb = start.get_bounding_box();
    let (min_c, max_c) = (
        mc_data::math::ChunkPos::new(bb.min_x >> 4, bb.min_z >> 4),
        mc_data::math::ChunkPos::new(bb.max_x >> 4, bb.max_z >> 4),
    );
    // `checkLoaded(level, chunkMin, chunkMax)` (PlaceCommand).
    for cz in min_c.z..=max_c.z {
        for cx in min_c.x..=max_c.x {
            if ctx.server.level(level).world.chunk(mc_data::math::ChunkPos::new(cx, cz)).is_none() {
                return Err(lang_msg("argument.pos.unloaded", &[]));
            }
        }
    }
    ctx.server.place_structure_start(level, &locator, &start);
    player_cmds::send_success(
        ctx,
        Text::translatable_with(
            "commands.place.structure.success",
            vec![
                Text::literal(id),
                Text::literal(pos.x.to_string()),
                Text::literal(pos.y.to_string()),
                Text::literal(pos.z.to_string()),
            ],
        ),
    );
    Ok(())
}

/// `PlaceCommand.placeJigsaw` (PlaceCommand): `generateJigsaw` into the live level.
fn jigsaw_cmd(ctx: &mut CommandCtx, pos_at: Option<usize>) -> Result<(), String> {
    let args = ctx.parsed.args.clone();
    let level = ctx.source_level();
    let pool = namespaced(&args[0]);
    let target = namespaced(&args[1]);
    // `IntegerArgumentType.integer(1, 20)` (PlaceCommand).
    let max_depth = int_at(ctx, 2, 1, 20)?;
    let pos = match pos_at {
        Some(at) => world_cmds::parse_block_pos_at(ctx, &args[at..at + 3], level)?,
        None => {
            let (x, y, z) = ctx.source_position();
            BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32)
        }
    };
    // `checkLoaded(level, chunk, chunk)` (PlaceCommand).
    if ctx.server.level(level).world.chunk(mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4)).is_none() {
        return Err(lang_msg("argument.pos.unloaded", &[]));
    }
    // `ResourceKeyArgument.key(Registries.TEMPLATE_POOL)`: an unknown pool is the argument's not-found error.
    let known = ctx
        .server
        .level(level)
        .worldgen_data
        .clone()
        .structure_registry()
        .pool(&pool)
        .is_some();
    if !known {
        return Err(lang_msg("argument.resource.not_found", &[&pool, "minecraft:template_pool"]));
    }
    // The live generator's locator when the level runs one; otherwise a driver of the
    // command's own (vanilla always has a generator, the port's test worlds may not).
    let locator = locator_for(ctx, level);
    let placed = ctx.server.place_jigsaw(level, &locator, &pool, &target, max_depth, pos);
    if !placed {
        return Err(lang_msg("commands.place.jigsaw.failed", &[]));
    }
    player_cmds::send_success(
        ctx,
        Text::translatable_with(
            "commands.place.jigsaw.success",
            vec![
                Text::literal(pos.x.to_string()),
                Text::literal(pos.y.to_string()),
                Text::literal(pos.z.to_string()),
            ],
        ),
    );
    Ok(())
}

/// Which optional arguments of `place template` were given.
#[derive(Clone, Copy, Default)]
struct TemplateShape {
    pos: bool,
    rotation: bool,
    mirror: bool,
    integrity: bool,
    seed: bool,
    strict: bool,
}

/// `PlaceCommand.createRandom`-equivalent: `StructureBlockEntity.createRandom(seed)`.
/// A zero seed draws from the clock, as vanilla does.
fn template_random(seed: i32) -> RandomSource {
    if seed == 0 {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        RandomSource::create(millis)
    } else {
        RandomSource::create(i64::from(seed))
    }
}

/// `PlaceCommand.placeTemplate` (PlaceCommand).
fn template_cmd(ctx: &mut CommandCtx, shape: TemplateShape) -> Result<(), String> {
    let args = ctx.parsed.args.clone();
    let id = if args[0].contains(':') { args[0].clone() } else { format!("minecraft:{}", args[0]) };
    let level = ctx.source_level();
    let mut at = 1;
    let pos = if shape.pos {
        let p = world_cmds::parse_block_pos_at(ctx, &args[at..at + 3], level)?;
        at += 3;
        p
    } else {
        let (x, y, z) = ctx.source_position();
        BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32)
    };
    let rotation = if shape.rotation {
        let r = match args[at].as_str() {
            "clockwise_90" => Rotation::Clockwise90,
            "180" => Rotation::Clockwise180,
            "counterclockwise_90" => Rotation::CounterClockwise90,
            _ => Rotation::None,
        };
        at += 1;
        r
    } else {
        Rotation::None
    };
    let mirror = if shape.mirror {
        let m = match args[at].as_str() {
            "left_right" => Mirror::LeftRight,
            "front_back" => Mirror::FrontBack,
            _ => Mirror::None,
        };
        at += 1;
        m
    } else {
        Mirror::None
    };
    let integrity = if shape.integrity {
        let v: f32 = args[at].parse().map_err(|_| lang_msg("parsing.float.invalid", &[&args[at]]))?;
        at += 1;
        v
    } else {
        1.0
    };
    let seed = if shape.seed {
        let v: i32 = args[at].parse().map_err(|_| lang_msg("parsing.int.invalid", &[&args[at]]))?;
        v
    } else {
        0
    };
    // The `strict` literal carries no argument (PlaceCommand): its presence is the flag.
    let strict = shape.strict;

    let template = ctx
        .server
        .level(level)
        .worldgen_data
        .clone()
        .structure_registry()
        .templates
        .get(&id)
        .ok_or_else(|| lang_msg("commands.place.template.invalid", &[&id]))?;

    // `checkLoaded(level, containing(pos), containing(pos.offset(size)))` (PlaceCommand).
    let (sx, sy, sz) = template.size();
    let (min_c, max_c) = ((pos.x >> 4, pos.z >> 4), ((pos.x + sx) >> 4, (pos.z + sz) >> 4));
    let _ = sy;
    for cz in min_c.1..=max_c.1 {
        for cx in min_c.0..=max_c.0 {
            if ctx.server.level(level).world.chunk(mc_data::math::ChunkPos::new(cx, cz)).is_none() {
                return Err(lang_msg("argument.pos.unloaded", &[]));
            }
        }
    }

    let mut settings = StructurePlaceSettings::default();
    settings.set_mirror(mirror).set_rotation(rotation).set_known_shape(strict);
    if integrity < 1.0 {
        settings
            .clear_processors()
            .add_processor(Processor::BlockRot(BlockRotProcessor { rottable_blocks: None, integrity }))
            .set_random(template_random(seed));
    }
    let mut random = template_random(seed);
    // `2 | (strict ? 816 : 0)` (PlaceCommand).
    let flags = 2 | if strict { 816 } else { 0 };
    let placed = ctx.server.place_template(level, &template, pos, &mut settings, &mut random, flags);
    if !placed {
        return Err(lang_msg("commands.place.template.failed", &[]));
    }
    player_cmds::send_success(
        ctx,
        Text::translatable_with(
            "commands.place.template.success",
            vec![
                Text::literal(id),
                Text::literal(pos.x.to_string()),
                Text::literal(pos.y.to_string()),
                Text::literal(pos.z.to_string()),
            ],
        ),
    );
    Ok(())
}

/// `PlaceCommand.placeFeature` (PlaceCommand). `pos_at` is the
/// capture index of the position; without one the source position is used
/// (`BlockPos.containing(source.getPosition())`).
fn feature_cmd(ctx: &mut CommandCtx, pos_at: Option<usize>) -> Result<(), String> {
    let level = ctx.source_level();
    let raw = ctx.parsed.args[0].clone();
    // `ResourceOrIdArgument.feature` resolves at parse time, before `pos` (ResourceOrIdArgument).
    // An inline `{…}` is a `Feature.DIRECT_CODEC` document (ResourceOrIdArgument); an id must be in the
    // registry (`argument.resource_or_id.no_such_element`). The Rust registry holds every `worldgen/feature` entry
    // (26.3 renamed the configured feature to `Feature`).
    let source = if raw.starts_with('{') {
        FeatureSource::Inline(inline_feature(&raw)?)
    } else {
        let id = if raw.contains(':') { raw } else { format!("minecraft:{raw}") };
        let known = ctx.server.level(level).worldgen_data.feature_registry().configured_by_id(&id).is_some();
        if !known {
            return Err(lang_msg("argument.resource_or_id.no_such_element", &[&id, "minecraft:worldgen/feature"]));
        }
        FeatureSource::Id(id)
    };

    let pos = match pos_at {
        Some(at) => {
            // BlockPosArgument.getLoadedBlockPos (BlockPosArgument).
            let p = world_cmds::parse_block_pos_at(ctx, &ctx.parsed.args[at..at + 3], level)?;
            world_cmds::check_loaded_in(ctx, p, level)?;
            p
        }
        None => {
            let (x, y, z) = ctx.source_position();
            BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32)
        }
    };

    // `checkLoaded(level, chunk-1 .. chunk+1)` (PlaceCommand).
    let (cx, cz) = (pos.x >> 4, pos.z >> 4);
    for dz in -1..=1 {
        for dx in -1..=1 {
            let cp = mc_data::math::ChunkPos::new(cx + dx, cz + dz);
            if ctx.server.level(level).world.chunk(cp).is_none() {
                return Err(lang_msg("argument.pos.unloaded", &[]));
            }
        }
    }

    // `Feature.place(level, generator, level.getRandom(), pos)` (PlaceCommand).
    let placed = match &source {
        FeatureSource::Id(id) => ctx.server.place_configured_feature(level, id, pos),
        FeatureSource::Inline(feature) => ctx.server.place_inline_feature(level, feature, pos),
    };
    if !placed {
        return Err(lang_msg("commands.place.feature.failed", &[]));
    }

    // `featureHolder.getRegisteredNameIfPresent()` (PlaceCommand): a named holder reports its id; an
    // inline feature has no name and reports the position only.
    let (x, y, z) = (Text::literal(pos.x.to_string()), Text::literal(pos.y.to_string()), Text::literal(pos.z.to_string()));
    let message = match source {
        FeatureSource::Id(id) => Text::translatable_with("commands.place.feature.success", vec![Text::literal(id), x, y, z]),
        FeatureSource::Inline(_) => Text::translatable_with("commands.place.feature.success.inline", vec![x, y, z]),
    };
    player_cmds::send_success(ctx, message);
    Ok(())
}

/// The `place feature` operand: a registry id, or an inline feature document.
enum FeatureSource {
    Id(String),
    Inline(mc_worldgen::feature::config::ConfiguredFeature),
}

/// `ResourceOrIdArgument.createGrammar`'s inline branch for `minecraft:feature`: the SNBT is parsed, checked against
/// the `Feature.DIRECT_CODEC` shape (`validate_configured_feature`), and built (`ConfiguredFeature::parse`). A
/// failure is `argument.resource_or_id.failed_to_parse`.
fn inline_feature(raw: &str) -> Result<mc_worldgen::feature::config::ConfiguredFeature, String> {
    let parse_error = |detail: &str| lang_msg("argument.resource_or_id.failed_to_parse", &[detail]);
    let compound = mc_nbt::snbt::parse_compound(raw).map_err(|e| parse_error(&e.to_string()))?;
    let json = mc_nbt::json::nbt_to_json(&mc_nbt::Tag::Compound(compound));
    mc_worldgen::feature::validate::validate_configured_feature(&json).map_err(|e| parse_error(&e))?;
    Ok(mc_worldgen::feature::config::ConfiguredFeature::parse(&json))
}
