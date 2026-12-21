//! `/locate` — vanilla `LocateCommand` (26.2): `structure`, `biome`, `poi`.
//!
//! The target is a `ResourceOrTag`: an element id, or `#` + a tag id. `structure` searches the
//! chunk generator's structure starts (`ChunkGenerator.findNearestMapStructure`, 100 chunks, no
//! reference taken); `biome` samples the noise biome source in 3D out to 6400 blocks
//! (`ServerLevel.findClosestBiome3d`, 32 horizontal and 64 vertical); `poi` searches the level's POI
//! store out to 256 blocks (`PoiManager.findClosestWithType`, `Occupancy.ANY`).

use beichen_world::poi::{Occupancy, POI_TYPES};
use mc_data::math::BlockPos;
use mc_protocol::text::Text;

use crate::attribute_cmds::normalize_id;
use crate::{lang_msg, player_cmds::send_feedback, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (LocateCommand).
const OP: u8 = 2;
/// `MAX_STRUCTURE_SEARCH_RADIUS` (LocateCommand), in chunks.
const STRUCTURE_RADIUS: i32 = 100;
/// `MAX_BIOME_SEARCH_RADIUS`.
const BIOME_RADIUS: i32 = 6400;
/// `BIOME_SAMPLE_RESOLUTION_HORIZONTAL` / `_VERTICAL`.
const BIOME_SAMPLE_H: i32 = 32;
const BIOME_SAMPLE_V: i32 = 64;
/// `POI_SEARCH_RADIUS`.
const POI_RADIUS: i32 = 256;

const STRUCTURE_REGISTRY: &str = "minecraft:worldgen/structure";
const BIOME_REGISTRY: &str = "minecraft:worldgen/biome";
const POI_REGISTRY: &str = "minecraft:point_of_interest_type";

/// Register `/locate` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("locate");
    d.require(root, OP);

    let structure = d.child(root, NodeKind::Literal("structure".into()), OP);
    let structure_arg = d.child(
        structure,
        NodeKind::Argument { name: "structure".into(), arg: ArgumentKind::ResourceOrTagKey { registry: STRUCTURE_REGISTRY } },
        OP,
    );
    d.on(structure_arg, OP, locate_structure);

    let biome = d.child(root, NodeKind::Literal("biome".into()), OP);
    let biome_arg = d.child(
        biome,
        NodeKind::Argument { name: "biome".into(), arg: ArgumentKind::ResourceOrTag { registry: BIOME_REGISTRY } },
        OP,
    );
    d.on(biome_arg, OP, locate_biome);

    let poi = d.child(root, NodeKind::Literal("poi".into()), OP);
    let poi_arg = d.child(
        poi,
        NodeKind::Argument { name: "poi".into(), arg: ArgumentKind::ResourceOrTag { registry: POI_REGISTRY } },
        OP,
    );
    d.on(poi_arg, OP, locate_poi);
}

/// A `ResourceOrTag` argument: one element, or a `#tag` (`ResourceOrTagArgument.Result`).
enum Wanted {
    Element(String),
    Tag(String),
}

impl Wanted {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.strip_prefix('#') {
            Some(tag) => Ok(Wanted::Tag(normalize_id(tag)?)),
            None => Ok(Wanted::Element(normalize_id(raw)?)),
        }
    }

    /// `asPrintable()`: the element id, or `#` + the tag id.
    fn printable(&self) -> String {
        match self {
            Wanted::Element(id) => id.clone(),
            Wanted::Tag(tag) => format!("#{tag}"),
        }
    }

    /// The name a success line shows (`showLocateResult`, LocateCommand): the element
    /// id, or `#tag (<registered name of the found entry>)`.
    fn found_name(&self, found: &str) -> String {
        match self {
            Wanted::Element(id) => id.clone(),
            Wanted::Tag(_) => format!("{} ({found})", self.printable()),
        }
    }

    /// `ResourceArgument.ERROR_UNKNOWN_RESOURCE` (`argument.resource.not_found`) for an element and
    /// `ResourceOrTagArgument.ERROR_UNKNOWN_TAG` (`argument.resource_tag.not_found`) for a tag.
    fn unknown(&self, registry: &str) -> String {
        match self {
            Wanted::Element(id) => lang_msg("argument.resource.not_found", &[id, registry]),
            Wanted::Tag(tag) => lang_msg("argument.resource_tag.not_found", &[tag, registry]),
        }
    }
}

/// `BlockPos.containing(source.getPosition())`.
fn block_pos_of(p: (f64, f64, f64)) -> BlockPos {
    BlockPos::new(p.0.floor() as i32, p.1.floor() as i32, p.2.floor() as i32)
}

/// `LocateCommand.showLocateResult` (LocateCommand): logs elapsed search time,
/// formats the found position in square brackets (`chat.coordinates`), the distance
/// in blocks (floored), and the `key` line. `include_y` (biome) measures the 3D
/// distance and shows the Y; otherwise `~` and the horizontal distance.
/// `sendSuccess(..., false)` and the command returns the distance (`LocateCommand`).
#[allow(clippy::too_many_arguments)]
fn show(
    ctx: &mut CommandCtx,
    element: &str,
    elapsed: std::time::Duration,
    name: &str,
    origin: BlockPos,
    found: BlockPos,
    key: &str,
    include_y: bool,
) {
    tracing::info!("Locating element {element} took {} ms", elapsed.as_millis());
    let distance = if include_y {
        let (dx, dy, dz) = ((found.x - origin.x) as i64, (found.y - origin.y) as i64, (found.z - origin.z) as i64);
        // `Mth.floor(Mth.sqrt((float) sourcePos.distSqr(foundPos)))`.
        ((dx * dx + dy * dy + dz * dz) as f32).sqrt().floor() as i32
    } else {
        // `dist(x1, z1, x2, z2)` (LocateCommand): `Mth.floor(Mth.sqrt(dx*dx + dz*dz))`.
        let (dx, dz) = ((found.x - origin.x) as i64, (found.z - origin.z) as i64);
        ((dx * dx + dz * dz) as f32).sqrt().floor() as i32
    };
    let shown_y = if include_y { found.y.to_string() } else { "~".to_string() };
    let tp_cmd = format!("/tp @s {} {shown_y} {}", found.x, found.z);
    let coordinates = Text::literal("[")
        .named("green")
        .click(mc_protocol::text::ClickEvent::SuggestCommand(tp_cmd))
        .hover(mc_protocol::text::HoverEvent::ShowText(Box::new(Text::translatable(
            "chat.coordinates.tooltip",
        ))))
        .then(Text::translatable_with(
            "chat.coordinates",
            vec![
                Text::literal(found.x.to_string()),
                Text::literal(shown_y),
                Text::literal(found.z.to_string()),
            ],
        ))
        .then(Text::literal("]"));
    send_feedback(
        ctx,
        Text::translatable_with(
            key,
            vec![Text::literal(name.to_string()), coordinates, Text::literal(distance.to_string())],
        ),
    );
    ctx.result = Some((true, distance));
}

/// `LocateCommand.getHolders` (LocateCommand): the structure set an element or a tag names.
/// An element is `registry.get(id)` wrapped as a direct set; a tag is `registry.get(tagKey)`. `None`
/// is the `Optional.empty()` that `locateStructure` turns into `commands.locate.structure.invalid`
/// (LocateCommand). An empty tag is also `None` here: `structure_tag` cannot tell an empty
/// tag from a missing one, and no shipped structure tag is empty.
fn get_holders(wanted: &Wanted) -> Option<Vec<String>> {
    match wanted {
        Wanted::Element(id) => mc_worldgen::structure::assets::structure_json(id).map(|_| vec![id.clone()]),
        Wanted::Tag(tag) => {
            let members = mc_worldgen::structure::assets::structure_tag(tag);
            (!members.is_empty()).then_some(members)
        }
    }
}

/// `LocateCommand.locateStructure` (LocateCommand).
fn locate_structure(ctx: &mut CommandCtx) -> Result<(), String> {
    let wanted = Wanted::parse(&ctx.parsed.args[0])?;
    let ids = get_holders(&wanted)
        .ok_or_else(|| lang_msg("commands.locate.structure.invalid", &[&wanted.printable()]))?;
    let level = ctx.source_level();
    let origin = block_pos_of(ctx.source_position());
    let started = std::time::Instant::now();
    let found = ctx.server.find_nearest_structures(level, origin, ids, STRUCTURE_RADIUS, false);
    let elapsed = started.elapsed();
    let Some(found) = found else {
        return Err(lang_msg("commands.locate.structure.not_found", &[&wanted.printable()]));
    };
    let name = wanted.found_name(&found.structure);
    show(
        ctx,
        &wanted.printable(),
        elapsed,
        &name,
        origin,
        found.pos,
        "commands.locate.structure.success",
        false,
    );
    Ok(())
}

/// `LocateCommand.locateBiome` (LocateCommand): `ServerLevel.findClosestBiome3d` with
/// the biome test of the element or tag. Biome ids are the synced `minecraft:worldgen/biome` ids.
fn locate_biome(ctx: &mut CommandCtx) -> Result<(), String> {
    let wanted = Wanted::parse(&ctx.parsed.args[0])?;
    let level = ctx.source_level();
    let wg_data = ctx.server.level(level).worldgen_data.clone();
    let members: Vec<u16> = match &wanted {
        Wanted::Element(id) => match wg_data.biome_id_checked(id) {
            Some(biome) => vec![biome],
            None => return Err(wanted.unknown(BIOME_REGISTRY)),
        },
        Wanted::Tag(tag) => match wg_data.biome_tag(tag) {
            Some(ids) => ids,
            None => match mc_data::tags::get(BIOME_REGISTRY, tag) {
                Some(ids) => ids.iter().filter_map(|&id| u16::try_from(id).ok()).collect(),
                None => return Err(wanted.unknown(BIOME_REGISTRY)),
            },
        },
    };
    let not_found = || lang_msg("commands.locate.biome.not_found", &[&wanted.printable()]);
    // The candidate set as a bitmap over the biome ids: `BiomeSource.findClosestBiome3d` accepts a
    // sample whose biome is a member. An empty set is `null` at once (BiomeSource).
    let Some(&max_id) = members.iter().max() else {
        return Err(not_found());
    };
    let mut allowed = vec![false; max_id as usize + 1];
    for id in members {
        allowed[id as usize] = true;
    }
    let origin = block_pos_of(ctx.source_position());
    let (min_y, max_y) = {
        let spec = &ctx.server.level(level).spec;
        (spec.min_y, spec.max_y)
    };
    let started = std::time::Instant::now();
    let found = match ctx.server.level(level).world.generator.as_ref() {
        Some(generator) => generator.find_closest_biome_3d(
            (origin.x, origin.y, origin.z),
            BIOME_RADIUS,
            BIOME_SAMPLE_H,
            BIOME_SAMPLE_V,
            min_y,
            // `getMaxY()` is inclusive; `spec.max_y` is the exclusive ceiling.
            max_y - 1,
            &|biome: u16| allowed.get(biome as usize).copied().unwrap_or(false),
        ),
        None => None,
    };
    let elapsed = started.elapsed();
    let Some(((x, y, z), biome)) = found else {
        return Err(not_found());
    };
    let name = wanted.found_name(wg_data.biome_name(biome));
    show(
        ctx,
        &wanted.printable(),
        elapsed,
        &name,
        origin,
        BlockPos::new(x, y, z),
        "commands.locate.biome.success",
        true,
    );
    Ok(())
}

/// `LocateCommand.locatePoi` (LocateCommand): the nearest POI of the type or tag.
fn locate_poi(ctx: &mut CommandCtx) -> Result<(), String> {
    let wanted = Wanted::parse(&ctx.parsed.args[0])?;
    let level = ctx.source_level();
    let origin = block_pos_of(ctx.source_position());
    // `PoiManager.findClosestWithType(holder, …)`: the predicate is the type itself, or its
    // membership in the POI tag (`tags.json` `minecraft:point_of_interest_type`, whose ids are
    // the `PoiTypes.bootstrap` order, i.e. the index in `POI_TYPES`).
    let started = std::time::Instant::now();
    let found = match &wanted {
        Wanted::Element(id) => {
            let Some(name) = POI_TYPES.iter().find(|d| d.name == id.as_str()).map(|d| d.name) else {
                return Err(wanted.unknown(POI_REGISTRY));
            };
            ctx.server.level_mut(level).poi.find_closest_with_type(
                move |def| def.name == name,
                origin,
                POI_RADIUS,
                Occupancy::Any,
            )
        }
        Wanted::Tag(tag) => {
            let Some(members) = mc_data::tags::get(POI_REGISTRY, tag) else {
                return Err(wanted.unknown(POI_REGISTRY));
            };
            ctx.server.level_mut(level).poi.find_closest_with_type(
                move |def| {
                    POI_TYPES
                        .iter()
                        .position(|d| d.name == def.name)
                        .is_some_and(|index| members.contains(&(index as i32)))
                },
                origin,
                POI_RADIUS,
                Occupancy::Any,
            )
        }
    };
    let elapsed = started.elapsed();
    let Some((pos, def)) = found else {
        return Err(lang_msg("commands.locate.poi.not_found", &[&wanted.printable()]));
    };
    let name = wanted.found_name(def.name);
    show(
        ctx,
        &wanted.printable(),
        elapsed,
        &name,
        origin,
        pos,
        "commands.locate.poi.success",
        false,
    );
    Ok(())
}
