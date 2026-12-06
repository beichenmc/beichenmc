//! Debug `/summon` for entity slice verification (E2).
//!
//! Vanilla anchor: `SummonCommand` (`commands/SummonCommand`) —
//! `summon <entity> [<pos>] [<nbt>]`. We support the debug subset:
//! `/summon <arrow|tnt|item|firework|snowball|pearl|potion|wind|falling|minecart|orb>
//! [x y z]` — positions default to the executor (or world spawn for
//! console), the spawned velocity is the per-arm debug default.
//! Routes into `gameplay::entities::debug_summon` so tick/physics/packets
//! run the real path bots observe. With an `<nbt>` argument the entity is
//! loaded through the persistence codec instead
//! (`SummonCommand.createEntity`'s `loadEntityRecursive` branch — see
//! `gameplay::mobs::summon_from_nbt`), which skips `finalizeSpawn`.

use mc_data::math::Vec3;
use mc_nbt::Compound;

use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// Register `/summon` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    // /summon <entity:Resource(entity_type)> — vanilla
    // `SummonCommand.register` (`SummonCommand`):
    //   summon <entity> [<pos:Vec3>] [<nbt:NbtCompound>]
    // The `entity` argument is `minecraft:resource` with the
    // `minecraft:entity_type` registry and the
    // `minecraft:summonable_entities` suggestion provider
    // (`SuggestionProviders.SUMMONABLE_ENTITIES`,
    // `SuggestionProviders`) — the client
    // completes `z<TAB>` → `minecraft:zombie` itself.
    let s = d.literal("summon");
    d.require(s, 2); // SummonCommand
    let what = d.child(
        s,
        NodeKind::Argument {
            name: "entity".into(),
            arg: ArgumentKind::Resource {
                registry: "minecraft:entity_type",
            },
        },
        2,
    );
    d.nodes[what].suggestion = Some("minecraft:summonable_entities".parse().unwrap());
    d.on(what, 2, |ctx| summon_impl(ctx, None, None));
    // /summon <entity> <x> <y> <z> — vanilla's `pos` is `Vec3Argument.vec3()`
    // (`SummonCommand`): the shared `vec3_at` read applies the x/z
    // centre correction for a coordinate written without a decimal and
    // `LocalCoordinates` for a `^` token (`WorldCoordinate`,
    // `Vec3Argument`).
    let pos = d.child(
        what,
        NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::Vec3 },
        2,
    );
    d.on(pos, 2, |ctx| {
        let (x, y, z) = crate::vec3_at(ctx, 1, true)?;
        summon_impl(ctx, Some(Vec3::new(x, y, z)), None)
    });
    // /summon <entity> <x> <y> <z> <nbt> — vanilla's
    // `nbt` node: `CompoundTagArgument` (`SummonCommand`)
    // and `createEntity(..., finalize = false)`.
    let nbt = d.child(
        pos,
        NodeKind::Argument { name: "nbt".into(), arg: ArgumentKind::NbtCompound },
        2,
    );
    d.on(nbt, 2, |ctx| {
        let (x, y, z) = crate::vec3_at(ctx, 1, true)?;
        let nbt = parse_nbt(ctx, ctx.parsed.args.len() - 1)?;
        summon_impl(ctx, Some(Vec3::new(x, y, z)), Some(nbt))
    });
}

/// `CompoundTagArgument.compoundTag()` (`CompoundTagArgument`) —
/// `TagParser.parseCompoundFully` via the ported SNBT grammar.
fn parse_nbt(ctx: &CommandCtx, at: usize) -> Result<Compound, String> {
    let text = &ctx.parsed.args[at];
    mc_nbt::snbt::parse_compound(text).map_err(|e| match e.message.strip_prefix("expected '").and_then(|m| m.strip_suffix('\'')) {
        // `TagParser`'s `expect(c)` is `StringReader.expect`, which raises `argument.literal.incorrect`
        // at the reader (`Expected literal :`, the context ends where the reader stopped).
        Some(symbol) => crate::parse_error(ctx, ctx.arg_start(at) + e.pos, "argument.literal.incorrect", &[symbol]),
        None => format!("invalid NBT: {e}"),
    })
}

/// The `/summon` type argument resolved to an entity id — vanilla resolves
/// it against `Registries.ENTITY_TYPE` (`ResourceArgument`,
/// `SummonCommand`) and `createEntity` writes
/// `type.key().identifier()` into the tag (`SummonCommand`). Bare
/// names default to `minecraft:`; the debug aliases of
/// `gameplay::entities::debug_summon` whose canonical id differs are mapped.
fn entity_type_id(what: &str) -> String {
    let name = if what.contains(':') {
        what.to_string()
    } else {
        format!("minecraft:{what}")
    };
    match name.as_str() {
        "minecraft:xp" | "minecraft:orb" => "minecraft:experience_orb".into(),
        "minecraft:spectral" => "minecraft:spectral_arrow".into(),
        "minecraft:falling" => "minecraft:falling_block".into(),
        _ => name,
    }
}

/// `EntityType.getDescription()`: the translated name of a type, `entity.<namespace>.<path>` (`SummonCommand`
/// reports it through `entity.getDisplayName()` for a discarded entity).
fn type_display(id: &str) -> String {
    mc_protocol::text::Text::translatable_with(&format!("entity.{}", id.replace(':', ".")), vec![]).to_plain()
}

/// The name `SummonCommand.createEntity`'s success reports for an entity its load discarded (`SummonCommand`):
/// an `ItemEntity` names its empty stack, Air (`ItemEntity`); any other type its translated type name.
fn discarded_summon_name(name: &str) -> String {
    if name == "minecraft:item" {
        mc_protocol::text::Text::translatable_with("block.minecraft.air", vec![]).to_plain()
    } else {
        type_display(name)
    }
}

fn summon_impl(
    ctx: &mut CommandCtx,
    pos: Option<Vec3>,
    nbt: Option<Compound>,
) -> Result<(), String> {
    ctx.result = Some((true, 1));
    // `EntitySummonArgument` is a `ResourceArgument` over `Registries.ENTITY_TYPE`: an unknown
    // type is the PARSE error `argument.resource.not_found` (`ResourceArgument`),
    // raised before anything executes. The port's aliases (`xp`, `orb`, …) resolve first.
    crate::resource_at(ctx, 0, "minecraft:entity_type", |id| {
        mc_data::registry::protocol_id("minecraft:entity_type", &entity_type_id(id)).is_some()
    })?;
    let what = ctx.parsed.args[0].clone();
    // `ResourceArgument.getSummonableEntityType` (`SummonCommand`): the `noSummon` types are refused before anything spawns.
    if NO_SUMMON.contains(&entity_type_id(&what).as_str()) {
        return Err(crate::lang_msg("entity.not_summonable", &[&entity_type_id(&what)]));
    }
    let p = match pos {
        Some(p) => p,
        None => match ctx.player {
            // Source position (`CommandSourceStack.getPosition`), scaled by
            // any `/execute in` level change.
            Some(_) => {
                let (x, y, z) = ctx.source_position();
                Vec3::new(x, y, z)
            }
            // Console/RCON keep the historical world-spawn default.
            None => {
                let s = ctx.server.spawn_block();
                Vec3::new(s.x as f64 + 0.5, s.y as f64, s.z as f64 + 0.5)
            }
        },
    };
    let owner = ctx.player;
    let level = ctx.source_level();
    // `Level.isInSpawnableBounds(BlockPos.containing(pos))` → `commands.summon.invalidPosition`
    // (`SummonCommand`), before the difficulty and NBT work. The
    // chunk is NOT consulted: vanilla summons into unloaded chunks (`createEntity` has no loaded check —
    // `Level.isInSpawnableBounds` is a bounds test, not a residency one).
    if !crate::is_in_spawnable_bounds(p.x, p.y, p.z) {
        return Err(crate::lang_msg("commands.summon.invalidPosition", &[]));
    }
    // `SummonCommand.createEntity`'s NBT branch (`SummonCommand`):
    // the compound is loaded through the persistence codec and `finalize` is
    // false, so a mob never runs `finalizeSpawn` (no random equipment, no
    // AI roll — `{NoAI:1b}` is honored). The NBT nodes always carry the
    // `pos` argument.
    if let Some(nbt) = nbt {
        let name = entity_type_id(&what);
        // `loadEntityRecursive` hands back an entity its load discarded (an `ItemEntity` with no `Item`, `ItemEntity`).
        // `tryAddFreshEntityWithPassengers` refuses it inside `ServerLevel.addEntity` (a removed entity) but still returns true
        // (`ServerLevel`), so the command reports the success under the type's translated name (`SummonCommand`).
        let mut loaded = nbt.clone();
        loaded.put_str("id", &name);
        if matches!(beichen_player::entity::nbt::entity_from_nbt(&loaded), beichen_player::entity::nbt::EntityLoad::Discard) {
            let display = discarded_summon_name(&name);
            ctx.output.push(crate::lang_msg("commands.summon.success", &[&display]));
            return Ok(());
        }
        return match ctx.server.summon_from_nbt(level, &name, p, &nbt) {
            Ok(eid) => {
                // `SummonCommand` — `commands.summon.success` with the
                // entity's display name (`entity.getDisplayName()`).
                let name = crate::entity_display_name(ctx.server, eid).to_plain();
                ctx.output
                    .push(crate::lang_msg("commands.summon.success", &[&name]));
                Ok(())
            }
            // `SummonCommand.ERROR_DUPLICATE_UUID` (`SummonCommand`).
            Err(crate::host::SummonError::DuplicateUuid) => {
                Err(crate::lang_msg("commands.summon.failed.uuid", &[]))
            }
            // `SummonCommand.ERROR_FAILED` (`SummonCommand`): the
            // loader could not build an entity (unmodelled type or a
            // compound vanilla drops on load).
            Err(crate::host::SummonError::Failed) => {
                Err(crate::lang_msg("commands.summon.failed", &[]))
            }
        };
    }
    // The no-NBT form loads an empty compound too (`SummonCommand`), so an `ItemEntity` is discarded on load
    // (`ItemEntity`) and nothing spawns.
    if entity_type_id(&what) == "minecraft:item" {
        let display = discarded_summon_name("minecraft:item");
        ctx.output.push(crate::lang_msg("commands.summon.success", &[&display]));
        return Ok(());
    }
    match spawn_plain(ctx.server, level, &entity_type_id(&what), p, owner) {
        Some(eid) => {
            // `SummonCommand`.
            let name = crate::entity_display_name(ctx.server, eid).to_plain();
            ctx.output
                .push(crate::lang_msg("commands.summon.success", &[&name]));
            Ok(())
        }
        // A registered type the port cannot build: `SummonCommand.ERROR_FAILED`.
        None => Err(crate::lang_msg("commands.summon.failed", &[])),
    }
}

/// The types built with `noSummon()` (`EntityTypes`: `PLAYER`, `FISHING_BOBBER`). `ResourceArgument.getSummonableEntityType`
/// refuses them with `entity.not_summonable` (`ResourceArgument`), for `/summon` and `execute summon` alike.
const NO_SUMMON: &[&str] = &["minecraft:player", "minecraft:fishing_bobber"];

/// `SummonCommand.createEntity` with no NBT (`SummonCommand`, `finalize = true`) at `pos`:
/// `debug_summon` builds first (the debug arms and every living mob through
/// `summon_mob_with_reason`, which finalizes), then the NBT loader on an empty
/// compound for every other type. Returns the new entity id, `None` when
/// neither builds it.
///
/// The living-mob arm reports the Bukkit reason Java gives `/summon`:
/// `SpawnReason.COMMAND`, which the UHC lobby's spawn veto
/// (`LobbyWorldService.onCreatureSpawn`) does not exempt. The
/// pre-reason form went through `debug_summon`'s `summon_mob` default
/// (`"natural"`), which the veto also does not exempt — so the observable
/// verdict is unchanged for a lobby summon, but the seam now sees the reason
/// Java reports.
fn spawn_plain(server: &mut dyn crate::host::CommandHost, level: beichen_state::level::LevelId, what: &str, pos: Vec3, owner: Option<i32>) -> Option<i32> {
    if let Some(eid) = server.debug_summon(level, what, pos, None, owner) {
        return Some(eid);
    }
    if let Some(eid) = server.summon_mob_with_reason(level, what, pos, "command") {
        return Some(eid);
    }
    server.summon_from_nbt(level, what, pos, &Compound::new()).ok()
}

/// The type argument of `/summon` and `execute summon` (`ResourceArgument.getSummonableEntityType`): the registry id, then the
/// `noSummon` refusal. An unknown id is the parse error `argument.resource.not_found` (`ResourceArgument`); the
/// refusal is `entity.not_summonable`, both with the full id.
fn summonable_id(raw: &str) -> Result<String, String> {
    let what = entity_type_id(raw);
    if mc_data::registry::protocol_id("minecraft:entity_type", &what).is_none() {
        return Err(crate::lang_msg("argument.resource.not_found", &[&what, "minecraft:entity_type"]));
    }
    if NO_SUMMON.contains(&what.as_str()) {
        return Err(crate::lang_msg("entity.not_summonable", &[&what]));
    }
    Ok(what)
}

/// `execute summon <entity>` (`ExecuteCommand`, `spawnEntityAndRedirect`): the entity is created at the
/// source position with no NBT and finalized (`SummonCommand.createEntity`). It has no owner, as vanilla sets none. Returns the
/// new entity id.
pub(crate) fn summon_for_execute(
    server: &mut dyn crate::host::CommandHost,
    level: beichen_state::level::LevelId,
    raw: &str,
    pos: Vec3,
) -> Result<i32, String> {
    let what = summonable_id(raw)?;
    // `createEntity` loads the empty compound through `EntityType.loadEntityRecursive`, so an `ItemEntity`
    // spawns with an empty stack and `ItemEntity.readAdditionalSaveData` discards it on load
    // (`ItemEntity`). `tryAddFreshEntityWithPassengers` still accepts the removed entity and
    // `spawnEntityAndRedirect` hands it on as the new source (`ExecuteCommand`) — the same
    // shape `/summon minecraft:item` reports as "Air". `spawn_plain` never reaches the NBT arm for `item`
    // (its `debug_summon` arm gives it a stone stack), so the discard is handled here.
    if &what == "minecraft:item" {
        let eid = spawn_plain(server, level, &what, pos, None)
            .ok_or_else(|| crate::lang_msg("commands.summon.failed", &[]))?;
        server.remove_entity(eid);
        return Ok(eid);
    }
    spawn_plain(server, level, &what, pos, None).ok_or_else(|| crate::lang_msg("commands.summon.failed", &[]))
}
