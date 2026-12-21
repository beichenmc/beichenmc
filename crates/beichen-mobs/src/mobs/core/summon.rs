#[allow(unused_imports)]
use rustc_hash::FxHashMap;

#[allow(unused_imports)]
use mc_ai::brain::{MemoryModuleType, MemoryValue};
#[allow(unused_imports)]
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, Vec3};
#[allow(unused_imports)]
use mc_loot::{
    base_experience_reward, DamageSourceInfo, EntityEquipment, EntityFlagsState,
    EntityInfo, EquippedItem, LootContext,
};
#[allow(unused_imports)]
use mc_physics::{BlockGetter, Kinematics, StepKind};
#[allow(unused_imports)]
use mc_protocol::item::ItemStack;
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput};
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant;
#[allow(unused_imports)]
use rand::Rng;

#[allow(unused_imports)]
use beichen_combat::health::{self, McRand};
#[allow(unused_imports)]
use beichen_player::Player;
#[allow(unused_imports)]
use beichen_player::conn::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::living::{MobData, MobVariant};
#[allow(unused_imports)]
use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt};
#[allow(unused_imports)]
use beichen_player::entity::store::{EntData, NonPlayerEntity, PhysicsWorld};
#[allow(unused_imports)]
use beichen_state::features::Feature;
#[allow(unused_imports)]
use beichen_state::level::{Level, LevelId};
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::LevelAccess as _;

#[allow(unused_imports)]
use crate::entities::{self, broadcast_entity_event, broadcast_sound};
#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::MobOps as _;
#[allow(unused_imports)]
use crate::mobs::*;
#[allow(unused_imports)]
use super::*;

/// `EntityType.canSpawn(level)` (`EntityType`, 26.2) — the
/// create-time gate every `EntityType.create(level, request)` runs unless
/// `request.ignoreChecks()` (only `BaseSpawner`'s display entity sets it):
/// `isAllowedInPeaceful() || level.getDifficulty() != Difficulty.PEACEFUL`
/// (the feature-flag arm is covered by the seams' `Feature::Mobs` gate).
/// 26.1.2 had no create-time gate (`EntityType.create` checked feature flags
/// only); the Peaceful checks that used to live in the spawn rules
/// (`Monster.checkMonsterSpawnRules`/`checkAnyLightMonsterSpawnRules`,
/// `ServerLevel.isSpawningMonsters`) moved here. `notInPeaceful()` types are
/// exactly the `peaceful: false` rows of `entities.json` (38 monsters);
/// `peaceful` is `Level.getDifficulty() == Difficulty.PEACEFUL`
/// (`Difficulty.PEACEFUL.getId() == 0`).
pub fn entity_can_spawn(entity_type: &str, peaceful: bool) -> bool {
    mc_data::entity::EntityType::from_name(entity_type)
        .map(|t| t.record().allowed_in_peaceful)
        .unwrap_or(true)
        || !peaceful
}

/// Spawn a mob of `name` at `pos` (feet) — `SummonCommand` semantics
/// (`SummonCommand`): `createAttributes` defaults, the family's
/// `registerGoals`, then `Mob.finalizeSpawn(level, difficulty, COMMAND, null)`.
pub fn summon_mob(server: &mut beichen_state::ServerState, level: LevelId, name: &str, pos: Vec3) -> Option<i32> {
    summon_mob_with_reason(server, level, name, pos, "natural")
}

/// [`summon_mob`] with the `CreatureSpawnEvent` reason the caller reports to
/// the seam. A plugin's own deliberate spawn reports `"custom"` — the Bukkit
/// `SpawnReason.CUSTOM` `World.spawn(Location, Class)` uses
/// (`CraftRegionAccessor`), which the UHC lobby's spawn veto
/// exempts (`LobbyWorldService.onCreatureSpawn`) exactly as it
/// does the donor mob hats. Everything else keeps the `"natural"` reason
/// [`summon_mob`] has always reported at the seam: neither that nor Bukkit's
/// `/summon` reason (`COMMAND`) is exempt.
pub fn summon_mob_with_reason(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    reason: &str,
) -> Option<i32> {
    let eid = spawn_mob_with_reason(server, level, name, pos, reason)?;
    let block_pos = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    let difficulty = crate::spawning::difficulty_instance(server, level, block_pos);
    crate::spawning::finalize_spawn_for_reason(server, eid, &difficulty, None, "command");
    // `Warden.finalizeSpawn` (`Warden`) for a COMMAND summon: DIG_COOLDOWN, no emerge.
    if warden::is_warden(server, eid) {
        warden::finalize_spawn(server, eid, false);
    }
    Some(eid)
}

/// [`summon_mob`] without the `finalizeSpawn` pass — the natural-spawning path
/// (`gameplay::spawning`) threads its own `SpawnGroupData` through
/// `finalize_spawn` and must not run it twice.
///
/// `CreatureSpawnEvent` (`CreatureSpawnEvent`, fired from
/// `EntityType.create` / `NaturalSpawner.spawnMob`): the seam fires
/// here — every creature birth (natural spawn, spawn-egg summon,
/// scenario trap spawns) passes through `summon_mob_raw`. `reason`
/// names the Bukkit `SpawnReason`; return `false` cancels the spawn
/// (`PurgaScen` tags TRAP-spawned trap riders). Masked by
/// `EventKind::CreatureSpawn` so modes that never override the hook
/// pay nothing.
pub fn summon_mob_raw(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
) -> Option<i32> {
    spawn_mob_with_reason(server, level, name, pos, "natural")
}

/// [`summon_mob_raw`] with an explicit Bukkit `SpawnReason` name for the
/// `CreatureSpawnEvent` seam — the raid path passes `"raid"`
/// (`EntitySpawnReason.EVENT`, `Raid.spawnGroup` (`Raid`)).
pub fn spawn_mob_with_reason(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    reason: &str,
) -> Option<i32> {
    let mob = create_mob(server, level, name, pos, reason)?;
    Some(add_mob(server, level, mob, pos, 0.0, 0.0))
}

/// The `EntityType.create(level, EntitySpawnReason.TRIGGERED)` half of
/// [`summon_mob_raw`]: the feature gate, the create gate
/// (`EntityType`, 26.2: a `notInPeaceful()` type is uncreatable
/// in Peaceful), the `CreatureSpawnEvent` seam and the mob's construction
/// (`MobData::new` + `registerGoals`). Split out for the vanilla ordering
/// around a pattern spawn — `CarvedPumpkinBlock.spawnGolemInWorld` clears
/// the pattern blocks between `create` and `addFreshEntity`
/// (`CarvedPumpkinBlock`), and `WitherSkullBlock.checkSpawn`
/// does the same (`WitherSkullBlock`).
pub fn create_mob(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    reason: &str,
) -> Option<MobData> {
    if !server.core().features.contains(Feature::Mobs) {
        return None;
    }
    if !entity_can_spawn(name, crate::spawning::difficulty_is_peaceful(server)) {
        return None;
    }
    if server.listens(beichen_state::hooks::EventKind::CreatureSpawn) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_creature_spawn(server.as_host_ops_mut(), level, name, pos, reason))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return None;
        }
    }
    let mut mob = MobData::new(name)?;
    if reason == "command" {
        mob.load_pickup_flag(None);
    }
    // `Fox.finalizeSpawn`'s biome variant (`Fox`) before `registerGoals`, whose prey goals depend on it.
    if mob.type_name() == "minecraft:fox" {
        fox::apply_biome_variant(server, level, pos, &mut mob);
    }
    // `registerGoals` (`Mob` constructor → `registerGoals`).
    register_goals(server, &mut mob);
    Some(mob)
}

/// `Mob.getBrain().getMemory(PATH)` for `InteractWithDoor.isMobComingThroughDoor`: the entity's
/// active path as `(previous node, next node)`; `None` without a brain path or once it is done.
pub fn mob_path_nodes(server: &beichen_state::ServerState, eid: i32) -> Option<(Option<BlockPos>, BlockPos)> {
    let EntData::Mob(mob) = &server.entity_of(eid)?.data else { return None };
    // A brain mob's `PATH` memory; a brainless mob (copper golem) walks its navigation path.
    let path = match mob.ai.brain.as_ref() {
        Some(brain) => match brain.get(MemoryModuleType::Path) {
            Some(MemoryValue::Path(path)) => path,
            _ => return None,
        },
        None => mob.ai.navigation.path.as_ref()?,
    };
    if path.is_done() {
        return None;
    }
    let index = path.next_node_index();
    let previous = (index > 0).then(|| path.node_pos(index - 1));
    Some((previous, path.node_pos(index)))
}

/// The level a server-side door pass reads (`DoorWorld`): its blocks and entities, for the
/// callers that run outside a brain tick (`SleepInBed`, the copper golem's navigation).
pub struct ServerDoorWorld<'a> {
    pub server: &'a beichen_state::ServerState,
    pub level: LevelId,
}

impl BlockGetter for ServerDoorWorld<'_> {
    fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
        self.server.level(self.level).world.block_state(pos)
    }
}

impl mc_ai::brain::DoorWorld for ServerDoorWorld<'_> {
    fn door_dimension(&self) -> u8 {
        self.level.0
    }
    fn door_entity(&self, id: i32) -> Option<(u16, Vec3)> {
        let e = self.server.entity_of(id)?;
        Some((entity_type_id(e), e.feet_pos()))
    }
    fn door_walker_path(&self, id: i32) -> Option<(Option<BlockPos>, BlockPos)> {
        mob_path_nodes(self.server, id)
    }
}

/// `EntityType` protocol id of an entity (`EntityRef.type_id`).
pub fn entity_type_id(e: &NonPlayerEntity) -> u16 {
    mc_data::registry::protocol_id("minecraft:entity_type", e.kind.type_name()).unwrap_or(0) as u16
}

/// Applies the `SetDoorOpen` actions of a door pass (`DoorBlock.setOpen(body, …)`), the body
/// being `eid`.
pub fn apply_door_actions(server: &mut beichen_state::ServerState, level: LevelId, eid: i32, actions: Vec<AiAction>) {
    for action in actions {
        if let AiAction::SetDoorOpen { pos, open } = action {
            set_door_open(server, level, pos, open, Some(eid));
        }
    }
}

/// The level's active mob paths, for [`LevelMobWorld::door_walker_path`]. Built only when `eid`
/// remembers doors to close, the one case where `InteractWithDoor` reads other mobs' paths
/// (`InteractWithDoor`); empty otherwise.
pub(crate) fn door_walker_view(
    server: &beichen_state::ServerState,
    eid: i32,
) -> std::collections::HashMap<i32, (Option<BlockPos>, BlockPos)> {
    let mut walkers = std::collections::HashMap::new();
    let remembers = matches!(
        server.entity_of(eid).map(|e| &e.data),
        Some(EntData::Mob(mob)) if matches!(
            mob.ai.brain.as_ref().and_then(|b| b.get(MemoryModuleType::DoorsToClose)),
            Some(MemoryValue::GlobalPosSet(doors)) if !doors.is_empty()
        )
    );
    if !remembers {
        return walkers;
    }
    for other in server.level(server.entity_level(eid)).entities.iter() {
        if let Some(path) = mob_path_nodes(server, other.eid) {
            walkers.insert(other.eid, path);
        }
    }
    walkers
}

/// Seeds a freshly spawned mob's persistent AI body with its spawn position
/// and rotation (`Entity.snapTo`). The first pairing `AddEntity` reads
/// `head_yaw_of` (`PathMob.y_head_rot`) and the entity's `y_rot`, and the
/// first tick's `BodyRotationControl` movement check compares `pos` with
/// `xo`/`zo`; leaving both at the `PathMob` default sent south-facing head
/// yaw 0 on a mob spawned facing any other way.
fn init_spawn_body(mob: &mut MobData, feet: Vec3, y_rot: f32, x_rot: f32) {
    let state = &mut *mob.ai.state;
    state.pos = feet;
    state.xo = feet.x;
    state.zo = feet.z;
    state.y_rot = y_rot;
    state.x_rot = x_rot;
    state.y_head_rot = y_rot;
    state.y_body_rot = y_rot;
}

/// `Level.addFreshEntity` for a mob built by [`create_mob`]: `feet` is the
/// vanilla `snapTo` position (`Entity.setPos` — the entity's feet), the
/// store keeps the physics centre.
pub fn add_mob(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    mut mob: MobData,
    feet: Vec3,
    y_rot: f32,
    x_rot: f32,
) -> i32 {
    init_spawn_body(&mut mob, feet, y_rot, x_rot);
    let (_, h) = mob.dims();
    entities::spawn_entity(
        server,
        level,
        EntData::Mob(Box::new(mob)),
        Vec3::new(feet.x, feet.y + h as f64 / 2.0, feet.z),
        Vec3::default(),
        y_rot,
        x_rot,
        None,
    )
}

/// `/summon <entity> <pos> <nbt>` — the NBT half of
/// `SummonCommand.createEntity` (`SummonCommand`):
/// `EntityType.loadEntityRecursive` with `EntitySpawnReason.COMMAND` and the
/// `snapTo(pos)` callback, then the level insert
/// (`ServerLevel.tryAddFreshEntityWithPassengers`).
///
/// The command passes `finalize = false` whenever an NBT argument is present
/// (`SummonCommand`), so `finalizeSpawn` never runs here: no
/// random equipment, no AI roll — `{NoAI:1b}` is honored verbatim.
/// Unspecified fields keep the loader's defaults
/// (`beichen-player/src/entity/nbt.rs`).
///
/// The living-mob half runs the `CreatureSpawnEvent` seam with the
/// `SpawnReason.COMMAND` Java gives `/summon`, before the load, so the UHC
/// lobby's spawn veto (`LobbyWorldService.onCreatureSpawn`)
/// refuses a `/summon minecraft:creeper` in the lobby exactly as it refuses
/// the no-NBT form. `finalize = false` is why the seam runs here rather than
/// inside `create_mob`, and the reason is `command` (the caller's own
/// `EntitySpawnReason`), never the `LOAD` the beehive path's NBT carries.
/// `SummonCommand.createEntity`'s two failure modes: the compound does not
/// build an entity (`ERROR_FAILED`) or `tryAddFreshEntityWithPassengers` found a
/// live UUID anywhere in the tree (`ERROR_DUPLICATE_UUID`,
/// `SummonCommand`; `ServerLevel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummonError {
    Failed,
    DuplicateUuid,
}

pub fn summon_from_nbt(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    pos: Vec3,
    nbt: &mc_nbt::Compound,
) -> Result<i32, SummonError> {
    // `EntityType.create`'s create gate (`EntityType`, 26.2):
    // `loadEntityRecursive` returns null (`ERROR_FAILED`) when the type
    // cannot spawn in this difficulty.
    if !entity_can_spawn(name, crate::spawning::difficulty_is_peaceful(server)) {
        return Err(SummonError::Failed);
    }
    // `loadEntityRecursive` builds the entity before the level insert, so the
    // seam needs the type from the tag it will load — the command's `name`
    // argument, exactly what `tag.put_str("id", name)` writes below.
    if server.listens(beichen_state::hooks::EventKind::CreatureSpawn) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_creature_spawn(server.as_host_ops_mut(), level, name, pos, "command"))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return Err(SummonError::Failed);
        }
    }
    let mut tag = nbt.clone();
    // `entityTag.putString("id", type.key().identifier().toString())` — the
    // command's type argument overrides any `id` inside the compound.
    tag.put_str("id", name);
    // `loadEntityRecursive` == null → `ERROR_FAILED`
    // (`SummonCommand`); `Discard` is a compound vanilla drops on
    // load (`ItemEntity` with an empty stack, `ItemEntity`).
    let EntityLoad::Live(mut loaded) = entity_from_nbt(&tag) else {
        return Err(SummonError::Failed);
    };
    // `snapTo(pos.x, pos.y, pos.z, e.getYRot(), e.getXRot())` — the command
    // position is the feet position; the store keeps the physics center,
    // half the mob's own box above the feet (`EntityType.create` already ran
    // the size/baby rolls that decide it).
    let half_y = loaded_half_y(&loaded);
    loaded.pos = Vec3::new(pos.x, pos.y + half_y, pos.z);
    // Seed the loaded mob's AI body from its spawn rotation and position so
    // the initial `AddEntity` carries the spawn yaw as head yaw.
    let (spawn_yaw, spawn_pitch) = (loaded.y_rot, loaded.x_rot);
    if let EntData::Mob(mob) = &mut loaded.data {
        init_spawn_body(mob, pos, spawn_yaw, spawn_pitch);
    }
    // `snapTo` on a block-attached entity: `BlockAttachedEntity.setPos` (`BlockAttachedEntity`) sets the
    // attached cell to `BlockPos.containing(x, y, z)`, and `HangingEntity.recalculateBoundingBox` then moves the
    // store position to the box centre. The NBT load ran before this, so `block_pos` from the tag is replaced here.
    if matches!(loaded.data, EntData::ItemFrame { .. } | EntData::Painting { .. }) {
        let cell = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
        let facing = match &mut loaded.data {
            EntData::ItemFrame { block_pos, facing, .. }
            | EntData::Painting { block_pos, facing, .. } => {
                *block_pos = cell;
                *facing
            }
            _ => unreachable!(),
        };
        let (y_rot, x_rot) = beichen_gameplay_world::hanging::rotation_of(facing);
        loaded.y_rot = y_rot;
        loaded.x_rot = x_rot;
        loaded.pos = beichen_player::entity::hanging::center_of(&beichen_player::entity::hanging::box_of(&loaded.data));
    }
    // `EntityType.create` runs the type constructor → `registerGoals`
    // (`Mob` constructor); the persistence loader restores state only.
    // `Feature::Mobs` gates living summons exactly like
    // [`summon_mob_raw`] (`debug_summon` rejects them without the feature).
    // `entities::add_loaded_entity` below registers the goal set (the same
    // call every other load path makes); registering here as well would
    // double the selector.
    if !server.core().features.contains(Feature::Mobs) && matches!(loaded.data, EntData::Mob(_)) {
        return Err(SummonError::Failed);
    }
    // `tryAddFreshEntityWithPassengers` (new UUID + tracking record); the saved `Passengers` ride along
    // (`EntityType.loadEntityRecursive`), each mounted on the entity above it.
    let riders = beichen_player::entity::nbt::riders_from_nbt(&tag);
    let is_player_uuid = |uuid| {
        entities::online_player_uuid_in_level(&server.players().player_uuid_index, &server.players().players, level, uuid)
    };
    if entities::loaded_tree_has_live_uuid(&server.level(level).entities, &is_player_uuid, &loaded, &riders) {
        return Err(SummonError::DuplicateUuid);
    }
    let (mut eids, dragon_parts) = alloc_loaded_tree_eids(server, &mut loaded, &riders);
    let mut eids = eids.drain(..);
    let rng_base = server.rng_base();
    let mut joins = Vec::new();
    let (core, worlds, players_dom, _) = server.state_split_mut();
    let eid = entities::add_loaded_tree(
        &mut worlds.levels[level.0 as usize].entities,
        &mut players_dom.tracker,
        &mut eids,
        level,
        *loaded,
        tag.get_str("Team").map(str::to_string),
        riders,
        beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, level),
        rng_base,
        &mut joins,
        &|uuid| entities::online_player_uuid_in_level(&players_dom.player_uuid_index, &players_dom.players, level, uuid),
    )
    .ok_or(SummonError::DuplicateUuid)?;
    if let Some(part_ids) = dragon_parts {
        for part in part_ids {
            worlds.levels[level.0 as usize].dragon_parts.insert(part, eid);
        }
    }
    // `Entity.load`'s `Team` key (`Entity`), for each entity of the tree.
    for (entry, team) in joins {
        beichen_state::scoreboard::join_loaded_entity(server.players_mut(), &entry, &team);
    }
    Ok(eid)
}

/// The family `registerGoals` dispatch (`Mob` constructor calls
/// `registerGoals`, `Mob:...`).
pub fn register_goals(server: &beichen_state::ServerState, mob: &mut MobData) {
    mob_goals(mob, server.core().config.difficulty == "hard");
}

/// [`register_goals`] for entity-load paths that only carry the knob
/// difficulty (`World`-decoded entities: `add_loaded_entity`). `hard` is the
/// only server read the dispatch performs (`wither_skeleton`'s goal set).
pub fn mob_goals(mob: &mut MobData, hard: bool) {
    let name = mob.type_name();
    match name {
        "minecraft:zombie"
        | "minecraft:husk"
        | "minecraft:drowned"
        | "minecraft:zombie_villager"
        | "minecraft:zombified_piglin" => zombie::register_goals(name, mob),
        // `Frostbite` (26.4): the ranged/melee ice-ball goal set.
        "minecraft:frostbite" => frostbite::register_goals(mob, hard),
        "minecraft:skeleton"
        | "minecraft:stray"
        | "minecraft:bogged"
        | "minecraft:parched"
        | "minecraft:wither_skeleton" => skeleton::register_goals(name, mob, hard),
        // `Creeper.registerGoals` (`Creeper`).
        "minecraft:creeper" => creeper::register_goals(mob),
        // `Spider.registerGoals` (`Spider`) / `CaveSpider` inherits.
        "minecraft:spider" | "minecraft:cave_spider" => spider::register_goals(name, mob),
        // `Enderman.registerGoals` (`Enderman`).
        "minecraft:enderman" => enderman::register_goals(mob),
        // `Witch.registerGoals` (`Witch`).
        "minecraft:witch" => witch::register_goals(mob),
        // `Slime.registerGoals` (`Slime`) / `MagmaCube`
        // inherits (`MagmaCube`).
        "minecraft:slime" | "minecraft:magma_cube" => slime::register_goals(name, mob),
        // `SulfurCube.addBehaviourGoals` (`SulfurCube`) over
        // `AbstractCubeMob.registerGoals`; `addTargetingGoals` is empty.
        "minecraft:sulfur_cube" => sulfur_cube::register_goals(name, mob),
        // `Silverfish.registerGoals` (`Silverfish`) / `Endermite`
        // (`Endermite`).
        "minecraft:silverfish" | "minecraft:endermite" => silverfish::register_goals(name, mob),
        // `Phantom.registerGoals` (`Phantom`).
        "minecraft:phantom" => phantom::register_goals(mob),
        // `Blaze.registerGoals` (`Blaze`).
        "minecraft:blaze" => nether::register_goals(mob),
        // `Ghast.registerGoals` (`Ghast`).
        "minecraft:ghast" => ghast::register_goals(mob),
        // Passive families (plan Phase 9 M2/M5): farm animals, tamable pets,
        // the misc land mobs and the water mobs — one module per group.
        "minecraft:cow"
        | "minecraft:mooshroom"
        | "minecraft:pig"
        | "minecraft:sheep"
        | "minecraft:chicken"
        | "minecraft:rabbit" => farm::register_goals(name, mob),
        "minecraft:wolf"
        | "minecraft:cat"
        | "minecraft:ocelot"
        | "minecraft:fox"
        | "minecraft:parrot" => pets::register_goals(name, mob),
        "minecraft:bat"
        | "minecraft:turtle"
        | "minecraft:polar_bear"
        | "minecraft:panda" => misc::register_goals(name, mob),
        "minecraft:squid"
        | "minecraft:glow_squid"
        | "minecraft:dolphin"
        | "minecraft:cod"
        | "minecraft:salmon"
        | "minecraft:tropical_fish"
        | "minecraft:pufferfish" => water::register_goals(name, mob),
        // Piglin family (`Piglin`/`PiglinBrute` brain providers),
        // hoglin/zoglin (`Hoglin`/`Zoglin`) and the goal-driven
        // strider (`Strider.registerGoals`, `Strider`).
        "minecraft:piglin" => piglin::make_brain_piglin(mob),
        "minecraft:piglin_brute" => piglin::make_brain_piglin_brute(mob),
        "minecraft:hoglin" | "minecraft:zoglin" => hoglin::make_brain(name, mob),
        "minecraft:strider" => strider::register_goals(mob),
        "minecraft:vindicator"
        | "minecraft:pillager"
        | "minecraft:evoker"
        | "minecraft:illusioner"
        | "minecraft:vex" => illager::register_goals(mob),
        // `WanderingTrader.registerGoals` (`WanderingTrader`).
        "minecraft:wandering_trader" => wandering_trader_goals::register_goals(mob),
        // `Villager.BRAIN_PROVIDER` (`Villager`): the villager
        // brain (Core/Work/Rest/Meet/Idle/Play/Panic); the POI/state half
        // runs in `villagers::post_travel`.
        "minecraft:villager" => villagers::make_brain(mob),
        "minecraft:guardian" | "minecraft:elder_guardian" => guardian::register_goals(mob),
        "minecraft:shulker" => shulker::register_goals(mob),
        "minecraft:snow_golem" => snowgolem::register_goals(mob),
        // `IronGolem.registerGoals` (`IronGolem`).
        "minecraft:iron_golem" => golem::register_goals(mob),
        // `WitherBoss.registerGoals` (`WitherBoss`).
        "minecraft:wither" => wither::register_goals(mob),
        // `Ravager.registerGoals` (`Ravager`).
        "minecraft:ravager" => ravager::register_goals(mob),
        // `Warden.BRAIN_PROVIDER` (`Warden`) — the warden brain
        // (`warden_brain.rs`); `Warden.registerGoals` is empty in vanilla.
        "minecraft:warden" => warden_brain::make_brain(mob),
        // `Breeze`'s look goals (`Breeze`); the shoot cycle runs from
        // `pre_tick`.
        "minecraft:breeze" => breeze::register_goals(mob),
        // `Bee`'s hive interplay (no goal set of its own; see the module).
        "minecraft:bee" => bee::register_goals(mob),
        // `Allay`'s pickup (see the module).
        "minecraft:allay" => allay::register_goals(mob),
        // `Sniffer`'s dig cycle (see the module).
        "minecraft:sniffer" => sniffer::register_goals(mob),
        // `Goat`'s look goals; the ram/long-jump machine runs from `pre_tick`.
        "minecraft:goat" => goat::register_goals(mob),
        // `Frog`'s look goals; the tongue/lay-spawn/long-jump machine runs
        // from `pre_tick`.
        "minecraft:frog" => frog::register_goals(mob),
        // `Axolotl`'s look goals; the fight/play-dead machine runs from
        // `pre_tick`.
        "minecraft:axolotl" => axolotl::register_goals(mob),
        // `Armadillo`'s look goals; the ball-up/scute machine runs from
        // `pre_tick`.
        "minecraft:armadillo" => armadillo::register_goals(mob),
        // The equine rideable family (`AbstractHorse.registerGoals`); the camel
        // inherits `AbstractHorse.registerGoals` too (`Camel.registerGoals` is
        // empty, `Camel`) and its pose/dash machine runs from
        // `pre_tick` (`mobs::camel`).
        "minecraft:camel" | "minecraft:camel_husk" => {
            horse::register_goals(name, mob);
            camel::register_goals(mob);
        }
        // `Tadpole`'s growth (see the module).
        "minecraft:tadpole" => tadpole::register_goals(mob),
        // `Creaking`'s heart link + freeze (see the module).
        "minecraft:creaking" => creaking::register_goals(mob),
        // `CopperGolem`'s look goals + weathering (see the module).
        "minecraft:copper_golem" => copper_golem::register_goals(mob),
        // The nautilus family (`AbstractNautilus`/`ZombieNautilus`).
        "minecraft:nautilus" | "minecraft:zombie_nautilus" => nautilus::register_goals(mob),
        // `HappyGhast`: the adult goals or the baby brain, by age
        // (`HappyGhast.registerGoals`, `HappyGhast`).
        "minecraft:happy_ghast" => happy_ghast::register_goals(mob),
        // The equine rideable family (`AbstractHorse.registerGoals`,
        // `AbstractHorse`; `Llama.registerGoals`,
        // `Llama`; `Camel` inherits `AbstractHorse`).
        "minecraft:horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse"
        | "minecraft:llama"
        | "minecraft:trader_llama" => horse::register_goals(name, mob),
        _ => {}
    }
}

/// `EntityType.loadEntityRecursive(input, level, EntitySpawnReason.SPAWNER,
/// snapTo)` + `tryAddFreshEntityWithPassengers` — the entity half of
/// `BaseSpawner.serverTick` (`BaseSpawner`).
///
/// **Precondition:** the caller has already run `SpawnPlacements
/// .checkSpawnRules` and `Mob.checkSpawnObstruction`, the way
/// `BaseSpawner.serverTick` tests the loaded mob before
/// `tryAddFreshEntityWithPassengers` (`BaseSpawner`): an
/// obstructed attempt must never reach this fn, or it would burn an entity id
/// and fire the `CreatureSpawn` seam for a mob vanilla discards.
///
/// The `CreatureSpawnEvent` seam fires with `"spawner"` (`SpawnReason
/// .SPAWNER`); a cancelled event reads as a failed add, which the caller
/// turns into the vanilla `delay` + return. `finalize` mirrors
/// `hasNoConfiguration` (`BaseSpawner`): only a bare `{id}`
/// compound runs `finalizeSpawn(level, difficulty, SPAWNER, null)`.
///
/// `None` (no entity) covers: feature off, cancelled seam, unported type,
/// or a non-mob type (spawners summon mobs only).
pub fn spawn_mob_from_spawner(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    nbt: &mc_nbt::Compound,
    name: &str,
    feet: Vec3,
    yaw: f32,
    finalize: bool,
) -> Option<i32> {
    spawn_mob_inner(server, level, nbt, name, feet, yaw, finalize, "spawner", false)
}

/// `TrialSpawner.spawnMob`'s entity half (`TrialSpawner`):
/// `loadEntityRecursive(..., TRIAL_SPAWNER, snapTo)` then
/// `tryAddFreshEntityWithPassengers`, with `Mob.setPersistenceRequired()`
/// before the add (`TrialSpawner`) — trial mobs never despawn.
///
/// **Precondition:** the caller has already run `checkSpawnObstruction`
/// (`TrialSpawner`, before `tryAddFreshEntityWithPassengers` at
/// ): an obstructed attempt must never reach this fn.
pub fn spawn_mob_from_trial_spawner(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    nbt: &mc_nbt::Compound,
    name: &str,
    feet: Vec3,
    yaw: f32,
    finalize: bool,
) -> Option<i32> {
    spawn_mob_inner(
        server,
        level,
        nbt,
        name,
        feet,
        yaw,
        finalize,
        "trial_spawner",
        true,
    )
}

/// `Evoker.performSpellCasting`'s `EntityType.create(level, MOB_SUMMONED)` +
/// `finalizeSpawn(..., MOB_SUMMONED, null)` + `addFreshEntityWithPassengers`
/// (`Evoker`) — a bare compound with `finalize` true.
pub fn spawn_summoned_mob(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    feet_x: f64,
    feet_y: f64,
    feet_z: f64,
) -> Option<i32> {
    spawn_mob_inner(
        server,
        level,
        &mc_nbt::Compound::new(),
        name,
        Vec3::new(feet_x, feet_y, feet_z),
        0.0,
        true,
        "mob_summoned",
        false,
    )
}

/// `EntityType.create(level, reason)` + `setPos` + `finalizeSpawn(level, difficulty, reason, null)` +
/// `addFreshEntity` (`Husk`): a mob at `feet` with `yaw`, finalized with the spawn
/// `reason`, then added.
pub fn spawn_mob_finalized(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    feet: Vec3,
    yaw: f32,
    reason: &str,
) -> Option<i32> {
    spawn_mob_inner(server, level, &mc_nbt::Compound::new(), name, feet, yaw, true, reason, false)
}

/// `PatrolSpawner.spawnPatrolMember` (`PatrolSpawner`):
/// `EntityType.create(level, PATROL)` + `setPatrolLeader(true)` /
/// `findPatrolTarget()` for the group leader, then `addFreshEntityWithPassengers`.
pub fn spawn_mob_patrol(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    feet: Vec3,
    yaw: f32,
    is_leader: bool,
) -> Option<i32> {
    let eid = spawn_mob_inner(
        server,
        level,
        &mc_nbt::Compound::new(),
        name,
        feet,
        yaw,
        true,
        "patrol",
        false,
    )?;
    // `mob.setPatrolLeader(true)` + `mob.findPatrolTarget()`
    // (`PatrolSpawner`) and `PatrollingMonster.finalizeSpawn`'s
    // `spawnReason == PATROL` → `patrolling = true`.
    illager::set_patrol_leader(server, eid, is_leader);
    Some(eid)
}

/// `new Zombie(level)` + `finalizeSpawn(level, difficulty, EVENT, null)` +
/// `snapTo(x, y, z, random.nextFloat() * 360, 0)` + `addFreshEntityWithPassengers`
/// — the `VillageSiege.trySpawn` body (`VillageSiege`). The port's
/// `spawn_mob_inner` runs the same create/finalize/insert sequence with the
/// `event` reason.
pub fn spawn_mob_event(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    name: &str,
    feet: Vec3,
    yaw: f32,
) -> Option<i32> {
    spawn_mob_inner(
        server,
        level,
        &mc_nbt::Compound::new(),
        name,
        feet,
        yaw,
        true,
        "event",
        false,
    )
}

/// `CatSpawner.spawnCat` (`CatSpawner`): `EntityTypes.CAT
/// .create(level, NATURAL)` + `finalizeSpawn(…, NATURAL, null)`, then
/// `setPersistenceRequired()` for a hut cat, `snapTo(spawnPos, 0, 0)` and
/// `addFreshEntityWithPassengers`.
pub fn spawn_cat(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    make_persistent: bool,
) -> Option<i32> {
    let feet = Vec3::new(pos.x as f64, pos.y as f64, pos.z as f64);
    let eid = spawn_mob_inner(
        server,
        level,
        &mc_nbt::Compound::new(),
        "minecraft:cat",
        feet,
        0.0,
        true,
        "natural",
        make_persistent,
    )?;
    Some(eid)
}

/// Shared body of the spawner/ trial-spawner entity paths: the
/// `CreatureSpawnEvent` seam, `EntityType.create` + NBT load, goal
/// registration, `snapTo` and the level insert.
pub fn spawn_mob_inner(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    nbt: &mc_nbt::Compound,
    name: &str,
    feet: Vec3,
    yaw: f32,
    finalize: bool,
    reason: &str,
    persistence_required: bool,
) -> Option<i32> {
    if !server.core().features.contains(Feature::Mobs) {
        return None;
    }
    // `EntityType.create`'s create gate (`EntityType`, 26.2):
    // spawner, trial-spawner and `MOB_SUMMONED` creates all pass a bare
    // `EntitySpawnReason` (ignoreChecks=false), so they fail in Peaceful
    // for `notInPeaceful()` types.
    if !entity_can_spawn(name, crate::spawning::difficulty_is_peaceful(server)) {
        return None;
    }
    // `tryAddFreshEntityWithPassengers` refuses a UUID the level already knows, players included
    // (`ServerLevel`, `PersistentEntitySectionManager.addEntityUuid`); the spawner
    // then delays (`BaseSpawner`). A `SpawnData` with a fixed `UUID` can only add once, so the
    // refusal comes before the seam, the entity id and the tracker state of an add that never happens.
    if let Some(uuid) = beichen_player::entity::nbt::read_uuid(nbt.get("UUID"))
        && server.uuid_known_in_level(level, uuid)
    {
        return None;
    }
    if server.listens(beichen_state::hooks::EventKind::CreatureSpawn) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_creature_spawn(server.as_host_ops_mut(), level, name, feet, reason))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return None;
        }
    }
    // `EntityType.loadEntityRecursive` consumes the compound verbatim; the
    // spawner's `SpawnData.getEntityToSpawn()` already carries the id.
    let mut tag = nbt.clone();
    tag.put_str("id", name);
    let EntityLoad::Live(mut loaded) = entity_from_nbt(&tag) else {
        return None;
    };
    let EntData::Mob(mob) = &mut loaded.data else {
        return None;
    };
    // `EntityType.create` runs the type constructor → `registerGoals`
    // (`Mob` constructor); the loader restores state only, and
    // `entities::add_loaded_entity` below registers the goal set (one
    // registration per load — a second one would double the selector).
    if persistence_required {
        // `mob.setPersistenceRequired()` (`TrialSpawner`).
        mob.persistence_required = true;
    }
    // `Fox.finalizeSpawn`'s biome variant (`Fox`) before `add_loaded_entity` registers the goal set.
    if finalize && mob.type_name() == "minecraft:fox" {
        fox::apply_biome_variant(server, level, feet, mob);
    }
    // `snapTo(spawnPos.x, spawnPos.y, spawnPos.z, e.getYRot(), e.getXRot())`
    // (`BaseSpawner`) then `snapTo(x, y, z, random.nextFloat() *
    // 360, 0)` — the store keeps the physics center.
    let half_y = loaded_half_y(&loaded);
    loaded.pos = Vec3::new(feet.x, feet.y + half_y, feet.z);
    loaded.y_rot = yaw;
    loaded.x_rot = 0.0;
    if let EntData::Mob(mob) = &mut loaded.data {
        init_spawn_body(mob, feet, yaw, 0.0);
    }
    let eid = server.alloc_eid();
    let dragon_parts = reserve_dragon_part_eids(server, &mut loaded);
    let rng_base = server.rng_base();
    let entry = loaded.uuid.to_string();
    let (core, worlds, players_dom, _) = server.state_split_mut();
    // A refused add is a failed spawn: nothing was tracked, so no team join, finalize or success follows.
    entities::add_loaded_entity(
        &mut worlds.levels[level.0 as usize].entities,
        &mut players_dom.tracker,
        eid,
        level,
        *loaded,
        beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, level),
        rng_base,
    )?;
    if let Some(part_ids) = dragon_parts {
        for part in part_ids {
            worlds.levels[level.0 as usize].dragon_parts.insert(part, eid);
        }
    }
    // `Entity.load`'s `Team` key (`Entity`).
    if let Some(team) = tag.get_str("Team") {
        beichen_state::scoreboard::join_loaded_entity(server.players_mut(), &entry, team);
    }
    if finalize {
        let block_pos = BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        let difficulty = crate::spawning::difficulty_instance(server, level, block_pos);
        crate::spawning::finalize_spawn_for_reason(server, eid, &difficulty, None, reason);
        // `Warden.finalizeSpawn` (`Warden`).
        if warden::is_warden(server, eid) {
            warden::finalize_spawn(server, eid, reason == "triggered");
        }
    }
    Some(eid)
}

/// `AbstractHorse.DATA_ID_FLAGS` byte
/// (`AbstractHorse`): bit 1 (2) tamed,
/// bit 3 (8) bred, bit 4 (16) eating, bit 5 (32)
/// standing, bit 6 (64) mouth-open. `setFlag`
/// (`AbstractHorse`).
pub fn horse_flags(
    tame: bool,
    bred: bool,
    eating: bool,
    standing: bool,
    mouth_open: bool,
) -> i8 {
    (if tame { 2 } else { 0 })
        | (if bred { 8 } else { 0 })
        | (if eating { 16 } else { 0 })
        | (if standing { 32 } else { 0 })
        | (if mouth_open { 64 } else { 0 })
}



#[cfg(test)]
mod tests {
    use super::entity_can_spawn;

    /// `EntityType.canSpawn` (`EntityType`, 26.2):
    /// `isAllowedInPeaceful() || difficulty != PEACEFUL`
    /// (`Difficulty.PEACEFUL.getId() == 0`). Zombie carries
    /// `notInPeaceful()` (`EntityTypes`); cow does not, so its
    /// `allowedInPeaceful` defaults to true (`EntityType`).
    /// `Piglin` is allowed in peaceful (only `PIGLIN_BRUTE` is
    /// `notInPeaceful()`, `EntityTypes`).
    #[test]
    fn entity_can_spawn_gates_not_in_peaceful_types() {
        assert!(!entity_can_spawn("minecraft:zombie", true));
        assert!(entity_can_spawn("minecraft:zombie", false));
        assert!(entity_can_spawn("minecraft:cow", true));
        assert!(entity_can_spawn("minecraft:cow", false));
        assert!(entity_can_spawn("minecraft:piglin", true));
        assert!(!entity_can_spawn("minecraft:piglin_brute", true));
        assert!(!entity_can_spawn("minecraft:slime", true));
    }

    #[test]
    fn mob_fluid_sample_matches_the_uncached_query() {
        use super::*;
        struct Columns {
            states: [mc_data::block::BlockState; 3],
            reads: std::cell::Cell<usize>,
        }
        impl BlockGetter for Columns {
            fn block_state(&self, pos: BlockPos) -> mc_data::block::BlockState {
                self.reads.set(self.reads.get() + 1);
                self.states.get(pos.y as usize).copied().unwrap_or(mc_data::block::BlockState::AIR)
            }
        }
        let water = mc_data::block::Block::from_name("minecraft:water").unwrap().default_state();
        let lava = mc_data::block::Block::from_name("minecraft:lava").unwrap().default_state();
        let wet_slab = mc_data::block::Block::from_name("minecraft:oak_slab").unwrap()
            .default_state().with_property("waterlogged", "true").unwrap();
        let states = [mc_data::block::BlockState::AIR, water,
            water.with_property("level", "3").unwrap(), lava, wet_slab];
        for lower in states {
            for upper in states {
                for above in states {
                    let world = Columns { states: [lower, upper, above], reads: Default::default() };
                    for (feet, width) in [(Vec3::new(0.5, 0.0, 0.5), 0.6),
                        (Vec3::new(-0.1, 0.25, 1.0), 1.4)] {
                        let (in_water, height, feet_state) = sample_mob_fluids(&world, feet, width);
                        assert_eq!(feet_state, lower);
                        let mut expected_water = false;
                        let mut expected_height = 0.0f64;
                        for y in 0..=1 {
                            let pos = BlockPos::new(0, y, 0);
                            if mc_ai::world::is_water_state(world.block_state(pos)) {
                                expected_water = true;
                                expected_height = expected_height.max(y as f64 + world.fluid_height_at(pos));
                            }
                        }
                        assert_eq!(in_water, expected_water);
                        assert_eq!(height, (expected_height - feet.y).max(0.0) as f32);
                    }
                }
            }
        }
        for state in states {
            let world = Columns { states: [state; 3], reads: Default::default() };
            sample_mob_fluids(&world, Vec3::new(0.5, 0.0, 0.5), 0.6);
            let expected = if mc_ai::world::is_water_state(state) { 3 } else { 2 };
            assert_eq!(world.reads.get(), expected, "each required block cell is read once");
        }
    }
}

/// `ServerPlayer.respawnEntityOnShoulder`'s entity half
/// (`ServerPlayer`): `EntityType.create(LOAD, tag)` — the tag's
/// own `id` decides the type, no difficulty gate applies (`EntitySpawnReason
/// .LOAD`) — then `addWithUUID`. The caller re-owns tamables and places the
/// entity; this only loads and registers it.
pub fn spawn_entity_from_nbt(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    nbt: &mc_nbt::Compound,
) -> Option<i32> {
    let EntityLoad::Live(mut loaded) = entity_from_nbt(nbt) else {
        return None;
    };
    // `LoadedEntity.pos` is the physics centre; the AI body stores the feet.
    let half_y = loaded_half_y(&loaded);
    let (spawn_feet, spawn_yaw, spawn_pitch) = (
        Vec3::new(loaded.pos.x, loaded.pos.y - half_y, loaded.pos.z),
        loaded.y_rot,
        loaded.x_rot,
    );
    if let EntData::Mob(mob) = &mut loaded.data {
        init_spawn_body(mob, spawn_feet, spawn_yaw, spawn_pitch);
    }
    let riders = beichen_player::entity::nbt::riders_from_nbt(nbt);
    let (mut eids, dragon_parts) = alloc_loaded_tree_eids(server, &mut loaded, &riders);
    let mut eids = eids.drain(..);
    let rng_base = server.rng_base();
    let mut joins = Vec::new();
    let (core, worlds, players_dom, _) = server.state_split_mut();
    let eid = entities::add_loaded_tree(
        &mut worlds.levels[level.0 as usize].entities,
        &mut players_dom.tracker,
        &mut eids,
        level,
        *loaded,
        nbt.get_str("Team").map(str::to_string),
        riders,
        beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, level),
        rng_base,
        &mut joins,
        &|uuid| entities::online_player_uuid_in_level(&players_dom.player_uuid_index, &players_dom.players, level, uuid),
    )?;
    if let Some(part_ids) = dragon_parts {
        for part in part_ids {
            worlds.levels[level.0 as usize].dragon_parts.insert(part, eid);
        }
    }
    // `Entity.load`'s `Team` key (`Entity`), for each entity of the tree.
    for (entry, team) in joins {
        beichen_state::scoreboard::join_loaded_entity(server.players_mut(), &entry, &team);
    }
    Some(eid)
}

fn reserve_dragon_part_eids(
    server: &mut beichen_state::ServerState,
    loaded: &mut beichen_player::entity::nbt::LoadedEntity,
) -> Option<[i32; 8]> {
    let EntData::Dragon(dragon) = &mut loaded.data else {
        return None;
    };
    let mut part_ids = [0i32; 8];
    for slot in part_ids.iter_mut() {
        *slot = server.alloc_eid();
    }
    dragon.part_ids = part_ids;
    Some(part_ids)
}

fn alloc_loaded_tree_eids(
    server: &mut beichen_state::ServerState,
    loaded: &mut beichen_player::entity::nbt::LoadedEntity,
    riders: &[beichen_player::entity::nbt::RiderLoad],
) -> (Vec<i32>, Option<[i32; 8]>) {
    let root_eid = server.alloc_eid();
    let dragon_parts = reserve_dragon_part_eids(server, loaded);
    let rider_count = beichen_player::entity::nbt::rider_tree_len(riders);
    let mut eids = Vec::with_capacity(1 + rider_count);
    eids.push(root_eid);
    for _ in 0..rider_count {
        eids.push(server.alloc_eid());
    }
    (eids, dragon_parts)
}

#[cfg(test)]
mod loot_picker_tests {
    use super::*;

    /// `Mob.aiStep`'s loot pass tests `getBoundingBox().inflate(1, 0, 1)`
    /// (`Mob`) against `ItemEntity.getBoundingBox()`, both
    /// strictly (`AABB.intersects`, `AABB`).
    ///
    /// In vanilla the entity position IS the feet and the box is
    /// `[y, y + height]` (`EntityDimensions`); this port stores the
    /// box CENTRE, so the mob's box is `[feet, feet + h]` in feet terms. That
    /// translation shipped wrong twice — once as `[feet - h/2, feet + h/2]`
    /// (a full half height low, so a resting stack at a 1.95-tall villager's
    /// feet was never in reach and three `villager_inventory` tests read 0
    /// picked up), and once as `[centre, centre + h]` (the same mistake with
    /// the opposite sign, which broke the same three tests). This test pins
    /// the geometry to the vanilla formula so neither can come back.
    #[test]
    fn the_pickup_box_is_the_vanilla_feet_anchored_box() {
        // A 0.6 x 1.95 villager standing at feet y = 201 on the testkit stone
        // platform (top of the y 200 stone layer).
        let feet = Vec3::new(2.0, 201.0, 0.0);
        let villager = pickup_box(feet, 0.6, 1.95);
        assert_eq!(villager.min_y, 201.0, "the box starts at the feet, not below them");
        // `MobData::dims` returns the f32 `1.95F`, widened — the same
        // conversion `Kinematics::default_half_extents` documents.
        assert_eq!(villager.max_y, 201.0 + 1.95_f32 as f64, "and is one full height tall");
        // x/z inflated by exactly 1 (`ITEM_PICKUP_REACH = (1, 0, 1)`).
        // 0.6F / 2 widened, the same conversion as the height.
        let half_w = 0.6_f32 as f64 / 2.0;
        assert_eq!(villager.min_x, 2.0 - half_w - 1.0);
        assert_eq!(villager.max_x, 2.0 + half_w + 1.0);
        assert_eq!(villager.min_z, -half_w - 1.0);
        assert_eq!(villager.max_z, half_w + 1.0);

        // An item resting on the platform: vanilla feet 201, box [201, 201.25],
        // stored here as the centre 201.125.
        let resting = item_box(Vec3::new(2.0, 201.125, 0.0));
        assert_eq!(resting.min_y, 201.0);
        assert_eq!(resting.max_y, 201.25);
        assert!(villager.intersects(&resting), "a stack at the villager's feet is in reach");

        // 0.25 above the mob's head is still a hit (the item's lower half
        // overlaps the box's top sliver); a full item height above is not.
        // A stack straddling the head is still in reach (its lower face is
        // below the box top); one whose lower face sits exactly on the top
        // only touches and does not intersect.
        let top = 201.0 + 1.95_f32 as f64;
        assert!(villager.intersects(&item_box(Vec3::new(2.0, top + 0.1, 0.0))));
        assert!(!villager.intersects(&item_box(Vec3::new(2.0, top + 0.125, 0.0))));
        assert!(!villager.intersects(&item_box(Vec3::new(2.0, top + 0.2, 0.0))));
        // Below the feet by an item height, nothing is in reach either.
        assert!(!villager.intersects(&item_box(Vec3::new(2.0, 201.0 - 0.25, 0.0))));
        // A box whose top face sits exactly on the mob's bottom only touches:
        // `AABB.intersects` compares with `<`/`>`, not `<=`/`>=`
        // (`AABB`), so it is NOT in reach.
        assert!(!villager.intersects(&Aabb::new(1.0, 200.75, -1.0, 3.0, 201.0, 1.0)));

        // x/z reach: the inflation is 1 from the mob's own box, so a stack
        // 1 away from the 0.3 half width is reachable and 1.5 is not.
        let edge = 2.0 + half_w + 1.0;
        assert!(villager.intersects(&item_box(Vec3::new(edge + 0.1, 201.125, 0.0))));
        assert!(!villager.intersects(&item_box(Vec3::new(edge + 0.2, 201.125, 0.0))));
    }
}

/// `Entity.canControlVehicle()` (`Entity`):
/// `!this.is(EntityTypeTags.NON_CONTROLLING_RIDER)` — slimes, magma cubes and
/// sulfur cubes cannot steer a vehicle (`data/minecraft/tags/entity_type/
/// non_controlling_rider.json`).
pub fn non_controlling_rider(e: &beichen_player::entity::store::NonPlayerEntity) -> bool {
    let id = mc_data::entity::EntityType::from_name(e.kind.type_name())
        .map(|t| t.0)
        .unwrap_or(0);
    mc_data::tags::contains("minecraft:entity_type", "non_controlling_rider", id)
}

/// `Mob.updateControlFlags` (`Mob`) with the `Ravager` override
/// (`Ravager`), dispatched by type — `Mob.tick` calls it every
/// fifth tick (`Mob`).
///
/// The base version only clears MOVE/JUMP/LOOK while a controlling passenger
/// is aboard; `Ravager` clears TARGET too and treats a `#minecraft:raiders`
/// rider as no controller (a raid wave's pillager/vindicator/evoker keeps the
/// ravager's own goals running).
pub fn update_control_flags(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    if mob.type_name() == "minecraft:ravager" {
        ravager::update_control_flags(server, eid);
        return;
    }
    let no_ai = mob.no_ai;
    let vehicle = e.vehicle;
    let first_passenger = e.passengers.first().copied();
    let in_boat = vehicle
        .and_then(|v| server.entity_of(v))
        .is_some_and(|v| matches!(v.data, EntData::Boat(_)));
    // `boolean noController = !(this.getControllingPassenger() instanceof Mob);`
    // `Mob.getControllingPassenger` (`Mob`): `!isNoAi() &&
    // firstPassenger instanceof Mob && firstPassenger.canControlVehicle()`.
    let controlling = first_passenger.filter(|_| !no_ai).filter(|p| {
        server.entity_of(*p).is_some_and(|pe| {
            matches!(pe.data, EntData::Mob(_)) && !non_controlling_rider(pe)
        })
    });
    let no_controller = controlling.is_none();
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let goals = &mut mob.ai.goals;
    goals.set_flag(mc_ai::Flag::Move, no_controller);
    goals.set_flag(mc_ai::Flag::Jump, no_controller && !in_boat);
    goals.set_flag(mc_ai::Flag::Look, no_controller);
}

#[cfg(test)]
mod head_visibility_tests {
    use super::*;

    #[test]
    fn every_head_item_resolves() {
        assert_eq!(MOB_VISIBILITY.len(), 4);
    }

    #[test]
    fn piglin_head_hides_from_piglins_and_brutes() {
        let head = mc_data::item::Item::from_name("minecraft:piglin_head").unwrap();
        let mv = head_mob_visibility(head).unwrap();
        let piglin = mc_data::entity::EntityType::from_name("minecraft:piglin").unwrap().0;
        let brute = mc_data::entity::EntityType::from_name("minecraft:piglin_brute").unwrap().0;
        assert_eq!(mv.targeting, [Some(piglin), Some(brute)]);
        assert_eq!(mv.visibility, 0.5);
        assert!(head_mob_visibility(mc_data::item::Item::AIR).is_none());
    }

    #[test]
    fn armor_cover_is_the_worn_share_of_four_slots() {
        assert_eq!(armor_cover_percentage([false; 4]), 0.0);
        assert_eq!(armor_cover_percentage([true, false, true, false]), 0.5);
        assert_eq!(armor_cover_percentage([true; 4]), 1.0);
    }
}

/// `Llama.joinCaravan(head)` (`Llama`): `head`'s caravan tail becomes the
/// acting llama. The acting llama's own head is set on the body it ticks with (the goal).
pub fn join_llama_caravan(server: &mut beichen_state::ServerState, eid: i32, head: i32) {
    set_llama_caravan_tail(server, head, Some(eid));
    if let Some(v) = server.mob_ai_mut().llama_caravan.get_mut(&eid) {
        v.head = Some(head);
    }
}

/// `Llama.leaveCaravan()` (`Llama`): `head`'s caravan tail is cleared.
pub fn leave_llama_caravan(server: &mut beichen_state::ServerState, eid: i32, head: i32) {
    set_llama_caravan_tail(server, head, None);
    if let Some(v) = server.mob_ai_mut().llama_caravan.get_mut(&eid) {
        v.head = None;
    }
}

pub(crate) fn set_llama_caravan_tail(server: &mut beichen_state::ServerState, head: i32, tail: Option<i32>) {
    if let Some(e) = server.entity_of_mut(head)
        && let EntData::Mob(m) = &mut e.data
    {
        m.ai.state.llama_caravan_tail = tail;
    }
    if let Some(v) = server.mob_ai_mut().llama_caravan.get_mut(&head) {
        v.has_tail = tail.is_some();
    }
}

/// `Dolphin.setGotFish` (`Dolphin`): the variant's `GotFish` state.
pub fn set_dolphin_got_fish(server: &mut beichen_state::ServerState, eid: i32, got_fish: bool) {
    if let Some(e) = server.entity_of_mut(eid) {
        let mut changed = false;
        if let EntData::Mob(m) = &mut e.data
            && let MobVariant::Dolphin { got_fish: g, .. } = &mut m.variant
            && *g != got_fish
        {
            *g = got_fish;
            changed = true;
        }
        if changed {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::Boolean(got_fish),
            ));
        }
    }
}

/// `Entity.moveRelative(speed, input)` (`Entity`) then `Entity.move(MoverType.SELF,
/// getDeltaMovement())` (`Entity`): the input joins the velocity, rotated by the
/// yaw, and the entity moves through collision. The living step is used, so gravity and friction
/// are not applied here; the mob's own travel applies those.
pub fn move_relative_self(server: &mut beichen_state::ServerState, eid: i32, speed: f32, input: Vec3) {
    let Some((world, e)) = server.entity_and_world_mut(eid) else { return };
    let (w, h, step_height) = match &mut e.data {
        EntData::Mob(m) => {
            let (w, h) = m.dims();
            (w, h, m.living.attributes.value("step_height") as f32)
        }
        _ => return,
    };
    let add = mc_ai::goals::input_vector(input, speed, e.y_rot);
    e.vel = Vec3::new(e.vel.x + add.x, e.vel.y + add.y, e.vel.z + add.z);
    let getter = PhysicsWorld { world };
    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height,
        on_ground: e.on_ground,
        half: Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: None,
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::Living,
    };
    mc_physics::step_move(&mut kin, &getter);
    e.pos = kin.pos;
    e.on_ground = kin.on_ground;
    e.vel = kin.vel;
}

#[cfg(test)]
mod shoot_direction_tests {
    use super::shoot_direction;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    /// `Projectile.getMovementToShoot` (`Projectile`) on a zero aim: `Vec3.normalize` returns ZERO below
    /// 9.999999747378752E-6 (`Vec3`), and the three `triangle(0, 0.0172275 * uncertainty)` draws still happen,
    /// so the spread is the whole movement and the mob's stream advances by six doubles. Without the fix the zero aim
    /// returned early: no spread and no draws.
    #[test]
    fn zero_aim_keeps_the_spread_and_its_draws() {
        let (pow, uncertainty) = (1.6_f32, 14.0_f32);
        let mut rng = StdRng::seed_from_u64(7);
        let mut reference = StdRng::seed_from_u64(7);
        let dev = 0.0172275 * uncertainty as f64;
        let mut spread = || dev * (reference.random::<f64>() - reference.random::<f64>());
        let ex = (0.0 + spread()) * pow as f64;
        let ey = (0.0 + spread()) * pow as f64;
        let ez = (0.0 + spread()) * pow as f64;
        let got = shoot_direction(0.0, 0.0, 0.0, pow, uncertainty, &mut rng);
        assert_eq!((got.x, got.y, got.z), (ex, ey, ez));
        assert_eq!(rng.random::<u64>(), reference.random::<u64>(), "six draws consumed");
    }

    /// The normalize threshold is 9.999999747378752E-6, not 1e-7 (`Vec3`): an aim of 5e-6 is ZERO, so with
    /// no uncertainty the shot has no direction at all. Without the fix the aim was normalised to (1, 0, 0).
    #[test]
    fn aim_below_the_normalize_threshold_is_zero() {
        let mut rng = StdRng::seed_from_u64(1);
        let got = shoot_direction(5.0e-6, 0.0, 0.0, 1.6, 0.0, &mut rng);
        assert_eq!((got.x, got.y, got.z), (0.0, 0.0, 0.0));
    }
}
