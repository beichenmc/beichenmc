//! Entity persistence — the `EntityStorage` / `PersistentEntitySectionManager`
//! port, end to end:
//!
//! - a summoned zombie (custom name, non-default health) and a dropped item
//!   survive `stop` + restart at the same position with the same state
//!   (`EntityStorage.storeEntities` → `loadEntities`, `Entity.saveWithoutId`
//!   field set: `Pos`, `UUID`, `CustomName`, `Health`, `Age`);
//! - an entity id this build does not simulate (a vanilla-shaped payload
//!   under a still-unmodeled id) round-trips
//!   byte-identically through a save/load cycle
//!   (`EntityType.loadEntityRecursive` cannot resolve it → kept raw);
//! - a real `oracle-copy` entity chunk decodes every loader-supported type
//!   into live entities, while any compounds whose ids the loader does not
//!   support stay raw.
//!
//! Vanilla anchors: `EntityStorage` (load/store), the per-chunk
//! `EntitySection` / `EntitySectionStorage` that hold the loaded entities,
//! `PersistentEntitySectionManager` (`addEntityUuid` drops
//! duplicates), `Entity` (`saveAsPassenger`/`saveWithoutId`),
//! `Entity` (`load`), `ItemEntity`,
//! `AgeableMob` (`Age`),
//! `Allay` (`Inventory`, `listener`, `DuplicationCooldown`).

use std::path::{Path, PathBuf};

use beichen_player::entity::nbt::{entity_from_nbt, EntityLoad};
use beichen_player::entity::store::EntData;
use beichen_testkit::{TestServer, IO_WAIT_TICKS};
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::Text;

/// A dir under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-entpersist-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Encode one entity compound through `write_named` (the root must be a
/// compound, so the tag is wrapped under a fixed key — both sides of every
/// byte comparison use the same wrapper).
fn encode_entity(tag: &Compound) -> Vec<u8> {
    let mut root = Compound::new();
    root.insert("e", Tag::Compound(tag.clone()));
    let mut buf = Vec::new();
    mc_nbt::write_named("", &root, &mut buf).expect("encode");
    buf
}

/// A vanilla-shaped allay compound (26.1.2 field set). Fields:
/// `Entity.saveWithoutId` (`Entity`),
/// `LivingEntity.addAdditionalSaveData` (`LivingEntity`,
/// always-written subset: `Health`/`HurtTime`/`DeathTime`/
/// `AbsorptionAmount`/`current_impulse_context_reset_grace_time`/`attributes`/
/// `FallFlying`/`Brain`; `equipment` appears because this allay carries an
/// item), `Mob.addAdditionalSaveData` (`Mob`: `CanPickUpLoot`,
/// `PersistenceRequired`, `LeftHanded`) and `Allay.addAdditionalSaveData`
/// (`Allay`: `Inventory` + `listener` (`VibrationSystem.Data`
/// codec: `selector`/`event_delay`) + `DuplicationCooldown`). The
/// `HurtByTimestamp` key below is 26.1.2-only: 26.2 drops it from both the
/// write and the read and keeps only `ticks_since_last_hurt_by_mob`
/// (`LivingEntity`), whose load sign flips to
/// `tickCount - value` (`LivingEntity`), so
/// this fixture keeps it deliberately — old saves must keep loading (the
/// key is ignored) and the opaque round-trip must preserve it verbatim.
/// The opaque round-trip test reuses this realistic payload under the id of
/// an entity type the loader does not model yet ([`unsupported_entity_id`]).
fn allay_nbt() -> Compound {
    let mut c = Compound::new();
    c.put_str("id", "minecraft:allay");
    c.insert(
        "Pos",
        Tag::List(List::from_vec(vec![
            Tag::Double(-133.0),
            Tag::Double(69.0),
            Tag::Double(-95.0),
        ])),
    );
    c.insert(
        "Motion",
        Tag::List(List::from_vec(vec![Tag::Double(0.0), Tag::Double(0.0), Tag::Double(0.0)])),
    );
    c.insert(
        "Rotation",
        Tag::List(List::from_vec(vec![Tag::Float(19.991127), Tag::Float(0.0)])),
    );
    c.put_double("fall_distance", 0.0);
    c.put_short("Fire", 0);
    c.put_short("Air", 300);
    c.put_bool("OnGround", false);
    c.put_bool("Invulnerable", false);
    c.put_int("PortalCooldown", 0);
    c.insert("UUID", Tag::IntArray(vec![1, 2, 3, 4]));
    c.put_float("Health", 20.0);
    c.put_short("HurtTime", 0);
    c.put_int("HurtByTimestamp", 0);
    c.put_short("DeathTime", 0);
    c.put_float("AbsorptionAmount", 0.0);
    c.put_int("current_impulse_context_reset_grace_time", 0);
    // `AttributeInstance.Packed` (`{id, base, modifiers?}`); subset of the
    // allay attribute set (`Allay` over `Mob`).
    let attr = |id: &str, base: f64| {
        let mut a = Compound::new();
        a.put_str("id", id);
        a.put_double("base", base);
        Tag::Compound(a)
    };
    c.insert(
        "attributes",
        Tag::List(List::from_vec(vec![
            attr("minecraft:max_health", 20.0),
            attr("minecraft:movement_speed", 0.10000000149011612),
            attr("minecraft:flying_speed", 0.10000000149011612),
            attr("minecraft:attack_damage", 2.0),
            attr("minecraft:follow_range", 16.0),
        ])),
    );
    c.put_bool("FallFlying", false);
    // `Brain.Packed` = `{memories: {…}}`; a calm allay carries none.
    let mut brain = Compound::new();
    brain.insert("memories", Tag::Compound(Compound::new()));
    c.insert("Brain", Tag::Compound(brain));
    // `EntityEquipment.CODEC` — the held item lives in the `mainhand` slot.
    let mut equipment = Compound::new();
    let mut mainhand = Compound::new();
    mainhand.put_str("id", "minecraft:cookie");
    mainhand.put_int("count", 1);
    equipment.insert("mainhand", Tag::Compound(mainhand));
    c.insert("equipment", Tag::Compound(equipment));
    c.put_bool("CanPickUpLoot", true);
    c.put_bool("PersistenceRequired", false);
    c.put_bool("LeftHanded", false);
    // `InventoryCarrier.writeInventoryToTag` — extra stacks of the held item.
    let mut stack = Compound::new();
    stack.put_str("id", "minecraft:cookie");
    stack.put_int("count", 32);
    c.insert(
        "Inventory",
        Tag::List(List::from_vec(vec![Tag::Compound(stack)])),
    );
    // `VibrationSystem.Data.CODEC` at rest: `event` absent, `tick = -1`,
    // `event_delay` 0.
    let mut listener = Compound::new();
    let mut selector = Compound::new();
    selector.put_long("tick", -1);
    listener.insert("selector", Tag::Compound(selector));
    listener.put_int("event_delay", 0);
    c.insert("listener", Tag::Compound(listener));
    c.put_long("DuplicationCooldown", 0);
    c
}

/// The set of entity ids the loader instantiates (`EntityType.create` +
/// `Entity.load` ports), derived by probing `entity_from_nbt` itself rather
/// than a hand-maintained list: a probe compound carrying a superset of the
/// required per-kind payloads (`Item` stack, `BlockState`) decodes as
/// `Live`/`Discard` for ported ids and `Opaque` for everything else.
fn supported_entity_ids() -> std::collections::HashSet<String> {
    let mut item = Compound::new();
    item.put_str("id", "minecraft:iron_ingot");
    item.put_int("count", 1);
    let mut block = Compound::new();
    block.put_str("Name", "minecraft:tnt");
    let mut probe_tag = Compound::new();
    probe_tag.insert("Item", Tag::Compound(item));
    probe_tag.insert("BlockState", Tag::Compound(block));
    mc_data::registry::ALL
        .iter()
        .find(|r| r.name == "minecraft:entity_type")
        .map(|r| r.entries_by_id)
        .unwrap_or(&[])
        .iter()
        .filter(|id| {
            probe_tag.put_str("id", **id);
            !matches!(entity_from_nbt(&probe_tag), EntityLoad::Opaque)
        })
        .map(|s| (*s).to_string())
        .collect()
}

/// A registry entity type `entity_from_nbt` still decodes as
/// `EntityLoad::Opaque` (first by id), or `None` once every type is modeled.
fn unsupported_entity_id() -> Option<String> {
    let supported = supported_entity_ids();
    let mut ids: Vec<&str> = mc_data::registry::ALL
        .iter()
        .find(|r| r.name == "minecraft:entity_type")
        .map(|r| r.entries_by_id)
        .unwrap_or(&[])
        .iter()
        .copied()
        .filter(|id| *id != "minecraft:player" && !supported.contains(*id))
        .collect();
    ids.sort_unstable();
    ids.first().map(|id| (*id).to_string())
}

/// Unknown/unmodelled entities decode as `EntityLoad::Opaque` (the caller
/// stores the compound verbatim), and a save/load round trip through the
/// world's `entities/` region set is byte-identical.
#[test]
fn unknown_entity_nbt_round_trips_byte_identical() {
    let Some(id) = unsupported_entity_id() else {
        eprintln!("every entity type is modeled — no opaque decode path left to exercise");
        return;
    };
    let mut raw = allay_nbt();
    raw.put_str("id", &id);
    assert!(
        matches!(entity_from_nbt(&raw), EntityLoad::Opaque),
        "{id} is not modeled — must stay raw"
    );

    let dir = TempDir::new("raw");
    let mut world = beichen_world::World::open(dir.path().to_path_buf(), None).expect("world");
    let pos = ChunkPos::new(2, 5);
    let payload = beichen_world::entityio::chunk_entities_nbt(pos, vec![raw.clone()]);
    world.save_entities(pos, Some(payload));
    world.io.flush();

    // Read it back through the pool (`EntityStorage.loadEntities`); the
    // payload is only handed over once the chunk is resident
    // (`processPendingLoads` runs on ticking chunks).
    world.request_load(pos);
    world.set_frame_threshold(None);
    let mut stored: Option<Vec<Compound>> = None;
    for _ in 0..2000 {
        if stored.is_some() {
            break;
        }
        let resps = world.io.drain();
        for resp in resps {
            for rc in world.on_io_resp(resp) {
                if rc.pos == pos {
                    stored = rc.entities;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let stored = stored.expect("entity payload arrived");
    assert_eq!(stored.len(), 1);
    assert_eq!(
        encode_entity(&stored[0]),
        encode_entity(&raw),
        "unknown entity NBT must round-trip byte-identically"
    );
}

/// A deferred or ordinary unload must not persist an entity the session
/// still holds live. `World::tick` hands the eviction the payload it had
/// already read (`UnloadedChunk.entities`) while the live entities stay in
/// the store; `unload_entity_chunk` then serializes that payload **and**
/// every live entity of the chunk, so the file holds two copies of the same
/// UUID and the next load's `addEntityUuid` refuses the second one
/// (`PersistentEntitySectionManager`) — the staging soak of
/// 2026-10-21 logged that 118 times as `dropping duplicate UUID`.
///
/// Vanilla never reaches this state: `processChunkUnload` runs
/// `storeChunkSections` with `unloadEntity` as the saved-entity visitor
/// so an entity is either unloaded or not stored — never both.
#[test]
fn unload_does_not_store_an_entity_that_stays_live() {
    let dir = TempDir::new("uuiddup");
    let mut level = beichen_server::level::Level::overworld(
        beichen_world::World::open(dir.path().to_path_buf(), None).expect("world"),
    );
    // The fixture's `Pos` is (-133, 69, -95) → chunk (-9, -6).
    let pos = ChunkPos::new(-9, -6);

    // Session: the chunk's entity read landed (that is what makes its
    // entities live), and one of them is in the store.
    let stored = allay_nbt();
    let EntityLoad::Live(live) = entity_from_nbt(&stored) else {
        panic!("the fixture must decode to a live entity");
    };
    let mut tracker = beichen_player::entity::EntityTracker::default();
    let eid = beichen_server::gameplay::entities::add_loaded_entity(
        &mut level.entities,
        &mut tracker,
        1,
        beichen_server::level::LevelId::OVERWORLD,
        *live,
        &beichen_paper::Knobs::base(beichen_paper::KnobBase::Vanilla),
        0,
    )
    .expect("the chunk's store holds no copy of this UUID");
    assert_eq!(level.entity_ids_in_chunk(pos), vec![eid], "the entity is live");

    // The session read this chunk (`ensureChunkQueuedForLoad`): its slot is
    // LOADED, which is what lets `storeChunkSections` write it at all.
    level.world.request_entities(pos);
    for _ in 0..4000 {
        let resps = level.world.io.drain();
        for resp in resps {
            level.world.on_io_resp(resp);
        }
        if level.world.entities_loaded(pos) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(level.world.entities_loaded(pos), "the chunk's entity read landed");

    // The eviction, exactly as `Server::tick` runs it: the world hands over
    // the payload it had read, and only a successful store unloads the live
    // entities.
    let stored_payload = vec![stored.clone()];
    assert!(
        level.unload_entity_chunk(pos, Some(stored_payload)),
        "the store must not defer: the chunk was read"
    );

    // What landed on disk: one entity, not the payload plus the live copy.
    // The worker answers the store with `EntitiesSaved` in FIFO order with
    // the earlier entity read, so wait for that marker (polling the file
    // itself, or flushing, raced the writer under load), then read the entry
    // back through the same worker.
    for _ in 0..4000 {
        let resps = level.world.io.drain();
        let saved = resps
            .iter()
            .any(|r| matches!(r, beichen_world::chunkio::IoResp::EntitiesSaved { pos: p, .. } if *p == pos));
        for resp in resps {
            level.world.on_io_resp(resp);
        }
        if saved {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // Read it back off disk (`EntityStorage.loadEntities`' read half).
    let mut files = mc_world::RegionCache::new(level.world.io.entity_dir.clone());
    let payload = beichen_world::entityio::load_entity_chunk(
        &mut files,
        pos,
        &mut mc_world::ReadScratch::new(),
    )
    .expect("entity chunk readable")
    .unwrap_or_else(|| panic!("the unload wrote the chunk's entity file"));
    let uuids: Vec<Vec<i32>> = payload
        .iter()
        .filter_map(|c| match c.get("UUID") {
            Some(Tag::IntArray(u)) => Some(u.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        uuids.len(),
        1,
        "the stored chunk holds one entity, not the read payload plus the still-live copy: {} ({uuids:?})",
        uuids.len()
    );
}

/// A `oracle-copy` entity chunk set: every live entity decoded inside the
/// spawn radius must be a type the loader claims to support, and every raw
/// compound must carry an id the loader does *not* support (a ported type
/// surviving as opaque bytes would mean silent decode loss). If the sampled
/// region happens to contain only ported ids, `raw` legitimately stays 0 —
/// the second assertion is over the ids that are found, not a minimum count.
#[test]
fn oracle_animals_decode_and_unported_ids_stay_raw() {
    let world_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../run/worlds/oracle-copy");
    let entities = world_dir.join("dimensions/minecraft/overworld/entities");
    if !entities.is_dir() {
        eprintln!("oracle-copy entities dir missing at {} — skipping", entities.display());
        return;
    }
    let supported = supported_entity_ids();
    let mut world = beichen_world::World::open(world_dir.clone(), None).expect("world");
    let spawn = world.level_dat.spawn;
    // The oracle's generative spawning writes around the world spawn; read
    // the chunks inside a 64-block radius (plus a margin for entities that
    // straddle the boundary).
    let c0 = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
    let radius = 64 / 16 + 2;
    let mut wanted = Vec::new();
    for cx in -radius..=radius {
        for cz in -radius..=radius {
            let pos = ChunkPos::new(c0.x + cx, c0.z + cz);
            wanted.push(pos);
            world.request_load(pos);
        }
    }
    let mut pending: std::collections::HashSet<ChunkPos> = wanted.iter().copied().collect();
    let mut live: Vec<(String, f64, f64)> = Vec::new();
    let mut raw_ids: Vec<String> = Vec::new();
    let mut raw_no_id = 0usize;
    let mut discarded = 0usize;
    for _ in 0..4000 {
        if pending.is_empty() {
            break;
        }
        let resps = world.io.drain();
        for resp in resps {
            for rc in world.on_io_resp(resp) {
                if !pending.remove(&rc.pos) {
                    continue;
                }
                let Some(list) = rc.entities else { continue };
                for tag in list {
                    let id = tag
                        .get_str("id")
                        .map(|id| {
                            if id.contains(':') {
                                id.to_string()
                            } else {
                                format!("minecraft:{id}")
                            }
                        })
                        .unwrap_or_else(|| "<missing id>".to_string());
                    match entity_from_nbt(&tag) {
                        EntityLoad::Live(e) => {
                            // The stored `Pos` is the feet position; the
                            // radius check is XZ-only, so the centre
                            // conversion is irrelevant here.
                            live.push((id, e.pos.x, e.pos.z));
                        }
                        EntityLoad::Opaque => {
                            if tag.get_str("id").is_some() {
                                raw_ids.push(id);
                            } else {
                                raw_no_id += 1;
                            }
                        }
                        EntityLoad::Discard => discarded += 1,
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
    for (name, x, z) in &live {
        let dx = x - spawn.x as f64;
        let dz = z - spawn.z as f64;
        if dx * dx + dz * dz <= 64.0 * 64.0 {
            *counts.entry(name.as_str()).or_default() += 1;
        }
    }
    eprintln!(
        "spawn {:?}: {} live decoded, raw (unported ids) {}, raw without id {raw_no_id}, discarded {discarded}, in-radius {counts:?}",
        spawn,
        live.len(),
        raw_ids.len(),
    );
    assert!(
        counts.keys().all(|t| supported.contains(*t)),
        "unexpected live types in radius: {counts:?} (unsupported by the loader)"
    );
    assert!(
        raw_ids.iter().all(|id| !supported.contains(id)),
        "loader-supported ids must not stay raw: {raw_ids:?}"
    );
}

/// The acceptance case: a named, damaged zombie and a dropped item survive
/// `stop` + restart.
#[test]
fn zombie_and_item_survive_stop_restart() {
    let dir = TempDir::new("restart");
    let world_dir = dir.path().to_path_buf();
    const PLATFORM: BlockPos = BlockPos::new(0, 201, 0);

    // ---- session 1: summon, mutate, stop
    let (zombie_uuid, zombie_pos, zombie_health, item_uuid, item_pos, item_age, item_count) = {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        srv.setup_platform();
        // Night, day clock frozen: at day the sky-exposed zombie burns in
        // sunlight (`Mob.burnUndead`, `Mob`) and the 1.0
        // `on_fire` ticks (`Entity.baseTick`, `Entity`) break
        // "Health survives" nondeterministically. `advance_time` is this
        // server's `doDaylightCycle` (`Server`'s per-tick `time_of_day += 1`
        // gate) — the guard is asserted to stick because the old
        // `do_daylight_cycle` spelling silently no-op'd as an unknown rule.
        srv.cmd("time set 18000");
        let out = srv.cmd("gamerule advance_time false");
        assert!(
            out.contains("Game rule advance_time is now set to false"),
            "the day-cycle guard must stick: {out}"
        );
        let out = srv.cmd("summon minecraft:zombie 0 201 0 {}");
        assert!(out.contains("Summoned"), "summon failed: {out}");
        // An item with no `Item` is discarded on load (`ItemEntity`), so the summon names a stack.
        let out = srv.cmd(r#"summon item 2 201 2 {Item:{id:"minecraft:stone",count:1}}"#);
        assert!(out.contains("Summoned"), "item summon failed: {out}");
        srv.tick_n(2);

        // Custom name + a non-default health on the zombie, a distinctive
        // stack on the item (what `Entity.saveWithoutId` must round-trip).
        let (zombie_eid, item_eid) = {
            let entities = &srv.server.overworld().entities;
            let z = entities
                .iter()
                .find(|e| e.kind.is_mob() && e.kind.type_name() == "minecraft:zombie")
                .expect("zombie spawned");
            let i = entities
                .iter()
                .find(|e| matches!(e.data, EntData::Item { .. }))
                .expect("item spawned");
            (z.eid, i.eid)
        };
        {
            let store = &mut srv.server.level_mut(Default::default()).entities;
            let z = store.get_mut(zombie_eid).expect("zombie live");
            z.custom_name = Some(Box::new(Text::literal("Bobby")));
            if let EntData::Mob(mob) = &mut z.data {
                mob.living.health = 13.5;
            }
            let i = store.get_mut(item_eid).expect("item live");
            if let EntData::Item { stack, age, .. } = &mut i.data {
                stack.item = mc_data::item::Item::from_name("minecraft:diamond").expect("diamond");
                stack.count = 7;
                *age = 42;
            }
        }
        srv.tick_n(1);
        let (zombie_uuid, zombie_pos, zombie_health) = {
            let z = srv.server.overworld().entities.get(zombie_eid).expect("zombie live");
            let health = match &z.data {
                EntData::Mob(m) => m.living.health,
                _ => panic!("not a mob"),
            };
            (z.uuid, z.pos, health)
        };
        let (item_uuid, item_pos, item_age, item_count) = {
            let i = srv.server.overworld().entities.get(item_eid).expect("item live");
            match &i.data {
                EntData::Item { stack, age, .. } => (i.uuid, i.pos, *age, stack.count),
                _ => panic!("not an item"),
            }
        };

        // `MinecraftServer.stopServer` → entity chunks stored, region files
        // closed by `ChunkIo::drop`.
        srv.server.save_all();
        drop(srv);
        (zombie_uuid, zombie_pos, zombie_health, item_uuid, item_pos, item_age, item_count)
    };

    // ---- the stored file itself (deterministic): `Entity.saveWithoutId`
    // wrote `Pos`/`UUID`/`CustomName`/`Health` and `ItemEntity`'s `Age`.
    {
        let mut world = beichen_world::World::open(world_dir.clone(), None).expect("world reopen");
        let pos = ChunkPos::new(0, 0);
        world.request_load(pos);
        let mut stored: Option<Vec<Compound>> = None;
        for _ in 0..2000 {
            if stored.is_some() {
                break;
            }
            let resps = world.io.drain();
            for resp in resps {
                for rc in world.on_io_resp(resp) {
                    if rc.pos == pos {
                        stored = rc.entities;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let stored = stored.expect("stored entity payload");
        let zombie_tag = stored
            .iter()
            .find(|c| c.get_str("id") == Some("minecraft:zombie"))
            .expect("stored zombie");
        assert_eq!(
            zombie_tag.get_float("Health"),
            Some(zombie_health),
            "stored Health"
        );
        assert_eq!(
            zombie_tag.get("CustomName").cloned(),
            Some(Text::literal("Bobby").to_nbt()),
            "stored CustomName"
        );
        let item_tag = stored
            .iter()
            .find(|c| c.get_str("id") == Some("minecraft:item"))
            .expect("stored item");
        assert_eq!(item_tag.get_short("Age"), Some(item_age as i16), "stored Age");
        assert_eq!(
            item_tag
                .get_compound("Item")
                .and_then(|c| c.get_str("id")),
            Some("minecraft:diamond"),
            "stored item stack"
        );
    }

    // ---- session 2: the same world dir, entities restored from `entities/`
    let mut srv = TestServer::over_world(world_dir.clone()).expect("reboot");
    // `DayTime` must round-trip through the stop (written like vanilla
    // `LevelStorageAccess.saveDataTag`, `LevelStorageSource`):
    // a reboot at the default noon reopens the sunburn window above.
    assert_eq!(
        srv.server.overworld().world.level_dat.time_of_day,
        18000,
        "DayTime survives stop"
    );
    srv.cmd("gamerule advance_time false");
    srv.ensure_chunks(PLATFORM, 1);
    srv.tick_until("entities restored", 400, |s| {
        let entities = &s.overworld().entities;
        entities.iter().any(|e| e.uuid == zombie_uuid)
            && entities.iter().any(|e| e.uuid == item_uuid)
    });

    let zombie = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.uuid == zombie_uuid)
        .expect("zombie restored");
    assert_eq!(zombie.kind.type_name(), "minecraft:zombie");
    assert_eq!(
        zombie.custom_name.as_ref().map(|t| t.to_nbt()),
        Some(Text::literal("Bobby").to_nbt()),
        "CustomName survives"
    );
    assert_eq!(zombie.pos.x, zombie_pos.x, "same x");
    assert_eq!(zombie.pos.y, zombie_pos.y, "same y");
    assert_eq!(zombie.pos.z, zombie_pos.z, "same z");
    let health = match &zombie.data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    };
    assert_eq!(health, zombie_health, "Health survives");

    let item = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.uuid == item_uuid)
        .expect("item restored");
    match &item.data {
        EntData::Item { stack, age, .. } => {
            assert_eq!(stack.item.name(), "minecraft:diamond");
            assert_eq!(stack.count, item_count, "stack count survives");
            // The restored item keeps ticking: `Age` continues from the
            // stored value rather than restarting at 0.
            //
            // The window is wide because the dimension is now ACTIVE for the
            // whole session. `/forceload` survives a restart in 26.2
            // (`TicketStorage`'s FORCED tickets, `TicketType`'s
            // `FLAG_KEEP_DIMENSION_ACTIVE`), and `setup_platform` force-loads
            // this platform, so the reloaded level ticks every tick instead of
            // idling without players — `Age` gained 5 across the load window
            // rather than the 1-2 an idle level gave. The assertion still
            // catches the bug it was written for (a reset to 0, or a value
            // that fails to resume at all).
            assert!(
                *age >= item_age && *age <= item_age + 20,
                "ItemEntity Age resumes from the stored value (stored {item_age}, live {age})"
            );
        }
        _ => panic!("item entity expected"),
    }
    assert_eq!(item.pos.x, item_pos.x);
    assert_eq!(item.pos.z, item_pos.z);

    // ---- session 3: a second stop+restart must not lose them either
    srv.server.save_all();
    drop(srv);
    let mut srv2 = TestServer::over_world(world_dir).expect("reboot 2");
    srv2.cmd("gamerule advance_time false");
    srv2.ensure_chunks(PLATFORM, 1);
    srv2.tick_until("entities restored again", 400, |s| {
        s.overworld().entities.iter().any(|e| e.uuid == zombie_uuid)
    });
    let zombie = srv2
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.uuid == zombie_uuid)
        .expect("zombie restored after the second restart");
    assert_eq!(
        zombie.custom_name.as_ref().map(|t| t.to_nbt()),
        Some(Text::literal("Bobby").to_nbt())
    );
}

/// Generation-soak regression — `storeChunkSections` must answer from the
/// ROOT-ENTITY LIST before it consults the chunk's load status.
///
/// Vanilla order (`PersistentEntitySectionManager`):
///
/// ```text
/// if (status == PENDING) return false;
/// rootEntitiesToSave = <live, saved entities of this chunk>;
/// if (rootEntitiesToSave.isEmpty()) {
///     if (status == LOADED) storeEntities(empty);
///     return true;                       // <-- nothing to save: done
/// } else if (status == FRESH) { requestChunkLoad(); return false; }
/// else { storeEntities(rootEntitiesToSave); ... return true; }
/// ```
///
/// An empty chunk therefore stores (and unloads) on the FIRST pass whatever
/// its status was, including FRESH — there is no file to protect when there is
/// nothing to write. (The PENDING early-out still comes first; that is what
/// keeps a chunk whose read is in flight from dropping its entities.)
///
/// The port had the FRESH check first, so an empty chunk that had never been
/// read deferred, requested a read, and stayed queued in `deferred_unloads`
/// until the answer landed. On a generating world most evicted chunks are
/// empty (fresh terrain, no mobs yet), so the retry loop churned constantly and
/// a chunk re-loaded and re-evicted before its read answered never drained —
/// the `entity store still deferred after 600 retries` warnings the 60-minute
/// generation soak logged 27 times.
#[test]
fn an_empty_chunk_stores_on_the_first_pass_even_before_its_read_lands() {
    let mut srv = TestServer::with_profile("vanilla-generate").expect("boot vanilla-generate");
    srv.cmd("gamerule advance_time false");

    // A position nothing loaded: FRESH (never read) and holding no entities.
    let pos = ChunkPos::new(-73, 41);
    let level = &mut srv.server.worlds.levels[0];
    assert!(
        !level.world.entities_loaded(pos),
        "the position has not been read this session (FRESH)"
    );
    assert!(
        !level.world.entity_chunks.contains_key(&pos),
        "no load status entry exists yet (vanilla defaultReturnValue FRESH)"
    );
    assert!(
        !level.entities.iter().any(|e| !e.removed && e.feet_pos().x.floor() as i32 >> 4 == pos.x
            && e.feet_pos().z.floor() as i32 >> 4 == pos.z),
        "the chunk holds no live entities"
    );

    // `storeChunkSections`: empty chunk → store the empty marker and succeed on
    // the first pass (`return true`), whatever the load status.
    assert!(
        level.save_entity_chunk(pos),
        "an empty chunk is stored (and its unload completed) on the first pass; \
         deferring it is what queued it in deferred_unloads for ever on a \
         generating world"
    );
}

/// The stale-copy regression behind the staging duplicate-UUID warnings (2026-11-06 02:03 UTC, chunks 245,-8 and 245,-9). An entity
/// whose chunk file still holds its old compound while it is live in another chunk: a store of the file's chunk with that compound
/// in its payload (the deferred-unload retry hands over the file's content) must not keep the compound. Keeping it wrote the stale
/// copy back into the chunk's file, so the next load's `addEntityUuid` refused it as a duplicate, and after a restart the stale
/// copy would win over the live state (a rollback, or a looted chest that refills).
///
/// Vanilla writes only the chunk's live root entities (`storeChunkSections`, PersistentEntitySectionManager) and refuses a
/// UUID that is already known (`addEntityUuid`), so a stale copy is never written back.
#[test]
fn a_stale_payload_copy_of_an_entity_live_elsewhere_is_not_kept() {
    let dir = TempDir::new("stale-payload");
    let mut level = beichen_server::level::Level::overworld(
        beichen_world::World::open(dir.path().to_path_buf(), None).expect("world"),
    );
    // The fixture's Pos (-133, 69, -95) is in chunk (-9, -6): that chunk holds the entity live.
    let chunk_b = ChunkPos::new(-9, -6);
    let chunk_a = ChunkPos::new(-9, -7);
    let stored = allay_nbt();
    let EntityLoad::Live(live) = entity_from_nbt(&stored) else {
        panic!("the fixture must decode to a live entity");
    };
    let mut tracker = beichen_player::entity::EntityTracker::default();
    let eid = beichen_server::gameplay::entities::add_loaded_entity(
        &mut level.entities,
        &mut tracker,
        1,
        beichen_server::level::LevelId::OVERWORLD,
        *live,
        &beichen_paper::Knobs::base(beichen_paper::KnobBase::Vanilla),
        0,
    )
    .expect("the chunk's store holds no copy of this UUID");
    assert_eq!(level.entity_ids_in_chunk(chunk_b), vec![eid], "the entity is live in chunk B");

    // Chunk A's entity read lands, so A's slot is LOADED and its store can write.
    level.world.request_entities(chunk_a);
    for _ in 0..4000 {
        for resp in level.world.io.drain() {
            level.world.on_io_resp(resp);
        }
        if level.world.entities_loaded(chunk_a) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(level.world.entities_loaded(chunk_a), "chunk A's entity read landed");

    // A's eviction hands over the payload with the stale copy of the entity that now lives in chunk B.
    assert!(
        level.unload_entity_chunk(chunk_a, Some(vec![stored.clone()])),
        "the store must not defer: chunk A was read"
    );
    for _ in 0..4000 {
        let resps = level.world.io.drain();
        let saved = resps
            .iter()
            .any(|r| matches!(r, beichen_world::chunkio::IoResp::EntitiesSaved { pos: p, .. } if *p == chunk_a));
        for resp in resps {
            level.world.on_io_resp(resp);
        }
        if saved {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let on_disk = beichen_world::entityio::load_entity_chunk(
        &mut mc_world::RegionCache::new(level.world.io.entity_dir.clone()),
        chunk_a,
        &mut mc_world::ReadScratch::new(),
    )
        .expect("entity chunk readable")
        .unwrap_or_default();
    let copies = on_disk.iter().filter(|c| c.get("UUID") == stored.get("UUID")).count();
    assert_eq!(
        copies, 0,
        "chunk A's file must not hold the entity that is live in chunk B ({copies} stale copies written back)"
    );
}

/// A chest minecart (`MineshaftPieces`), the payload an entity read hands over.
fn held_cart_payload() -> Compound {
    let mut tag = Compound::new();
    tag.insert("id", Tag::String("minecraft:chest_minecart".into()));
    tag.insert("Pos", Tag::List(List::from_vec(vec![Tag::Double(0.5), Tag::Double(201.0), Tag::Double(0.5)])));
    tag
}

/// An entity read can answer for a chunk that is resident but not ticking: the payload then waits in the chunk's
/// entity slot (`EntityChunkState::Loaded`) until promotion. A stop must store it. Before the fix the stop found no
/// live entity in the chunk, so `save_entity_chunk` wrote the chunk empty over its file and the restart lost the cart.
/// Vanilla adds every answered read before it stores (`PersistentEntitySectionManager.saveAll`, through
/// `processPendingLoads`).
#[test]
fn a_payload_held_for_a_non_ticking_chunk_survives_stop() {
    let dir = TempDir::new("held-payload");
    let world_dir = dir.path().to_path_buf();
    {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        srv.setup_platform();
        srv.server
            .overworld_mut()
            .world
            .entity_chunks
            .insert(ChunkPos::new(0, 0), beichen_world::state::EntityChunkState::Loaded(vec![held_cart_payload()]));
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(world_dir).expect("reboot");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 0);
    srv.tick_until("the held cart is back after the restart", IO_WAIT_TICKS, |s| {
        s.overworld().entities.iter().any(|e| e.kind.type_name() == "minecraft:chest_minecart")
    });
}

/// A live entity in a chunk whose entity read is still in flight at stop is stored once the read lands
/// (`storeChunkSections` waits on `PENDING`, `PersistentEntitySectionManager`; `saveAll` loops until every
/// chunk is stored). The stop must not drop the zombie, and must not write the chunk before its file was read.
#[test]
fn a_live_entity_in_a_chunk_whose_read_is_pending_survives_stop() {
    let dir = TempDir::new("pending-read");
    let world_dir = dir.path().to_path_buf();
    const AT: BlockPos = BlockPos::new(50, 201, 50);
    {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        srv.setup_platform();
        srv.server.overworld_mut().world.request_entities(ChunkPos::new(3, 3));
        srv.summon_plain("minecraft:zombie", 50.5, 201.0, 50.5);
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(world_dir).expect("reboot");
    srv.ensure_chunks(AT, 0);
    srv.tick_until("the zombie is back after the restart", IO_WAIT_TICKS, |s| {
        s.overworld().entities.iter().any(|e| e.kind.type_name() == "minecraft:zombie")
    });
}

/// A stop with entity reads already answered and parked in the level's IO backlog. The tick path moves finished IO
/// responses into `io_backlog` (`World::begin_io_tick`) and applies them over later ticks; the stop drain has to apply
/// the entity reads still parked there too. The rehearsal of 069ddb385 (`run069`, boot 2) stalled the same way:
/// 164 reads pending at 30 s and `not stored`; a repeat with the 069 binary gave 30.4 s and 166 pending. Its backlog was
/// not inspected. The stop must apply the answered reads, return promptly, and keep the stored zombie. Before the fix
/// the drain read only the channel and waited the full 30 s.
#[test]
fn stop_with_entity_reads_parked_in_the_io_backlog_is_prompt_and_loses_nothing() {
    let dir = TempDir::new("parked-backlog");
    let world_dir = dir.path().to_path_buf();
    {
        let mut srv = TestServer::over_world(world_dir.clone()).expect("boot");
        srv.setup_platform();
        srv.summon_plain("minecraft:zombie", 0.5, 201.0, 0.5);
        srv.server.save_all();
    }
    let mut srv = TestServer::over_world(world_dir.clone()).expect("reboot");
    // Boot's own entity reads land first, so only the burst below is outstanding.
    srv.settle_entities();
    const READS: usize = 144;
    // Far from spawn, so every chunk is a fresh request (the spawn chunks already had their reads at boot and
    // `request_entities` skips them).
    for i in 36..48 {
        for j in -6..6 {
            srv.server.overworld_mut().world.request_entities(ChunkPos::new(i, j));
        }
    }
    // Move the answered reads from the channel into the backlog without applying them (what a tick does first).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while srv.server.overworld().world.io_backlog_len() < READS {
        srv.server.overworld_mut().world.begin_io_tick();
        assert!(std::time::Instant::now() < deadline, "the entity reads never answered");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(srv.server.overworld().world.entity_loads_pending(), READS, "every read is still unapplied");

    let start = std::time::Instant::now();
    srv.server.save_all();
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(2), "stop took {took:?} with reads parked in the backlog");
    assert_eq!(srv.server.overworld().world.entity_loads_pending(), 0, "no entity read is left pending");
    drop(srv);

    let mut srv = TestServer::over_world(world_dir).expect("reboot 2");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 0);
    srv.tick_until("the zombie is back after the restart", IO_WAIT_TICKS, |s| {
        s.overworld().entities.iter().any(|e| e.kind.type_name() == "minecraft:zombie")
    });
}
