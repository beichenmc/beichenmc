//! Pairing metadata on the wire: `ServerEntity.trackedDataValues` is
//! `SynchedEntityData.getNonDefaultValues()` (`ServerEntity`),
//! so the first `set_entity_data` for a fresh spawn carries exactly the slots
//! whose value differs from the one `defineSynchedData` registered — not one
//! item per declared accessor. The NEXT `sendChanges` re-sends the slots the
//! constructor/`finalizeSpawn`/`load` setters left dirty
//! (`ServerEntity` → `SynchedEntityData.packDirty`), so a fresh
//! spawn with non-default values puts that set on the wire twice.
//!
//! `crates/beichen-player/src/entity/meta_defaults.rs` holds that per-accessor
//! table (26.3 `defineSynchedData` values); these tests drive the real server
//! and read what a client would receive.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "PairMetaT";
/// `LivingEntity.DATA_HEALTH_ID` (`LivingEntity`, default `1.0F`).
const HEALTH: u8 = 9;
/// `AgeableMob.DATA_BABY_ID` (`AgeableMob`, declared `false`).
const BABY: u8 = 16;
/// `Entity.DATA_NO_GRAVITY` (`Entity`, declared `false`) — a
/// BASE slot, below every type accessor, so it only reaches the wire when
/// `Entity.load`'s `setNoGravity` (`Entity`) wrote it.
const NO_GRAVITY: u8 = 5;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// The entity with `tag` of `kind` (and not removed).
fn find_tagged(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} with tag {tag:?} missing"))
}

/// The pairing packet's entries: the FIRST `set_entity_data` for `eid`
/// (`ServerEntity.sendPairingData`, `ServerEntity`). The first
/// `sendChanges` after it re-sends the slots the constructor `set` calls
/// dirtied — [`metadata_sequence`] is what measures that half.
fn pairing(c: &FakeClient, eid: i32) -> Vec<(u8, EntityDataValue)> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .find(|m| m.id == eid)
        .map(|m| m.items.into_iter().map(|it| (it.index, it.value)).collect())
        .unwrap_or_default()
}

/// Every `set_entity_data` for `eid`, in arrival order, one entry per packet:
/// `[pairing, first-sendChanges flush, …]` (`ServerEntity.sendPairingData`
/// then `sendDirtyEntityData`, `ServerEntity`).
fn metadata_sequence(c: &FakeClient, eid: i32) -> Vec<Vec<(u8, EntityDataValue)>> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .map(|m| m.items.into_iter().map(|it| (it.index, it.value)).collect())
        .collect()
}

/// Every metadata entry this client received for `eid`, across every
/// `set_entity_data` (only used to prove nothing at all was sent).
fn received(c: &FakeClient, eid: i32) -> Vec<(u8, EntityDataValue)> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .map(|it| (it.index, it.value))
        .collect()
}

/// A summoned zombie's whole client-visible metadata is its health: flags 0,
/// air 300, custom name empty, pose STANDING, mob flags 0, baby false and the
/// drowned-conversion byte false are all registered defaults
/// (`Entity`, `LivingEntity`, `Mob`,
/// `AgeableMob`, `Zombie`).
#[test]
fn a_fresh_zombie_pairs_with_only_its_health() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5 {Tags:[\"z\"]}");
    assert!(out.contains("Summoned"), "zombie summon: {out}");
    let zombie = find_tagged(&srv, "minecraft:zombie", "z");
    c.sync_settled(&mut srv, 4);

    assert_eq!(
        pairing(&c, zombie),
        vec![(HEALTH, EntityDataValue::Float(20.0))],
        "a fresh zombie pairs with health 20.0 only"
    );
}

/// The baby flag is off its `false` default, so it joins the set: exactly
/// `{9: 20.0, 16: true}`.
#[test]
fn a_baby_zombie_pairs_with_its_baby_flag() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5 {Tags:[\"b\"],IsBaby:1b}");
    assert!(out.contains("Summoned"), "baby zombie summon: {out}");
    let zombie = find_tagged(&srv, "minecraft:zombie", "b");
    c.sync(&mut srv, 4);

    assert_eq!(
        pairing(&c, zombie),
        vec![
            (HEALTH, EntityDataValue::Float(20.0)),
            (BABY, EntityDataValue::Boolean(true)),
        ],
        "the baby flag joins the health slot"
    );
}

/// An armour stand's six `Rotations` slots start at `ArmorStandPose.DEFAULT`
/// (`ArmorStand`), so a plain stand pairs with health only —
/// the client draws the default pose on its own.
#[test]
fn a_plain_armor_stand_pairs_with_health_only() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:armor_stand 2.5 201.0 0.5 {Tags:[\"s\"]}");
    assert!(out.contains("Summoned"), "stand summon: {out}");
    let stand = find_tagged(&srv, "minecraft:armor_stand", "s");
    c.sync_settled(&mut srv, 4);

    assert_eq!(
        pairing(&c, stand),
        vec![(HEALTH, EntityDataValue::Float(20.0))],
        "a plain armour stand pairs with health 20.0 only"
    );
}

/// A villager's `DATA_VILLAGER_DATA` starts at `createDefaultVillagerData()`
/// (`Villager`: plains / none / level 1), the value the port
/// spawns, and `DATA_UNHAPPY_COUNTER` starts at 0 (`AbstractVillager`):
/// both stay home. Health 20.0 is the one off-default slot.
#[test]
fn a_fresh_villager_pairs_with_health_only() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:villager 2.5 201.0 0.5 {Tags:[\"v\"]}");
    assert!(out.contains("Summoned"), "villager summon: {out}");
    let villager = find_tagged(&srv, "minecraft:villager", "v");
    c.sync(&mut srv, 4);

    assert_eq!(
        pairing(&c, villager),
        vec![(HEALTH, EntityDataValue::Float(20.0))],
        "a fresh villager pairs with health 20.0 only"
    );
}

/// `Avatar.DATA_PLAYER_MODE_CUSTOMISATION` (`Avatar`), the layer mask a
/// mannequin's constructor sets to `ALL_LAYERS` (`Mannequin`, `0x7f`).
const LAYERS: u8 = 16;

/// A fresh mannequin pairs with exactly the slots vanilla's
/// `getNonDefaultValues` keeps: its health 20.0 (the constructor's
/// `setHealth(getMaxHealth())`, `LivingEntity`, over the `max_health`
/// default of 20, `Attributes`, instead of the registered 1.0 at
/// `LivingEntity`) and the layer mask `ALL_LAYERS`. Every other slot is
/// still at its `defineSynchedData` value: `Avatar.DATA_PLAYER_MAIN_HAND` right,
/// the default profile and description, `immovable` false (`Mannequin`).
#[test]
fn a_fresh_mannequin_pairs_with_health_and_its_layer_mask() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:mannequin 2.5 201.0 0.5 {Tags:[\"m\"]}");
    assert!(out.contains("Summoned"), "mannequin summon: {out}");
    let mannequin = find_tagged(&srv, "minecraft:mannequin", "m");
    c.sync_settled(&mut srv, 4);

    assert_eq!(
        pairing(&c, mannequin),
        vec![
            (HEALTH, EntityDataValue::Float(20.0)),
            (LAYERS, EntityDataValue::Byte(0x7f)),
        ],
        "a fresh mannequin pairs with health 20.0 and the full layer mask"
    );
}

/// An entity whose every slot is at its registered default pairs with no
/// metadata packet at all: vanilla's `trackedDataValues` is `null` and
/// `sendPairingData` skips the packet (`ServerEntity`). An end
/// crystal's `beam_target` is empty and `show_bottom` is the registered `true`
/// (`EndCrystal`), and its base slots are the `Entity`
/// builder's, so the whole client-visible state is the defaults the client
/// already holds. (A ticking entity such as a primed TNT cannot carry this
/// assertion: its fuse slot is re-pushed every tick.)
#[test]
fn an_all_default_entity_pairs_without_a_metadata_packet() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:end_crystal 2.5 201.0 0.5 {Tags:[\"c\"]}");
    assert!(out.contains("Summoned"), "crystal summon: {out}");
    let crystal = find_tagged(&srv, "minecraft:end_crystal", "c");
    c.sync(&mut srv, 4);

    // Nothing at all, not "mostly defaults".
    assert!(
        c.all::<wp::SetEntityData>().iter().all(|m| m.id != crystal),
        "all-default entity must not pair with metadata: {:?}",
        received(&c, crystal)
    );
}
/// A fresh spawn's metadata reaches the client TWICE: the pairing packet
/// carries `getNonDefaultValues` (`ServerEntity`), and the
/// next `sendChanges` flushes the slots the constructor and `finalizeSpawn`
/// set — `SynchedEntityData.set` marked them dirty (`SynchedEntityData:
/// 60-71`) and `sendDirtyEntityData` packs them (`ServerEntity`).
/// `NoAI` keeps the mob's own tick out of the window, so the flush is exactly
/// the pairing set, never an AI write riding along.
#[test]
fn a_fresh_spawn_flushes_its_dirty_set_once() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5 {Tags:[\"d\"],NoAI:1b}");
    assert!(out.contains("Summoned"), "zombie summon: {out}");
    let zombie = find_tagged(&srv, "minecraft:zombie", "d");
    c.sync(&mut srv, 4);

    let seq = metadata_sequence(&c, zombie);
    assert_eq!(seq.len(), 2, "pairing set, then one dirty flush: {seq:?}");
    assert_eq!(seq[0], seq[1], "the flush re-sends the dirty set");
    assert_eq!(
        seq[0].first(),
        Some(&(HEALTH, EntityDataValue::Float(20.0))),
        "the set starts with health 20.0: {seq:?}"
    );
}

/// `/summon … {nbt}` loads through `Entity.load` (`Entity`)
/// instead of the constructor path, and `load`'s `setNoGravity`
/// (`Entity`) dirties the BASE flags slot 5 the same way a type
/// setter dirties its own slot — so `packDirty` re-sends it after the pairing
/// bundle. Base slots are not "never dirty": only slot 0 (shared flags) is,
/// because `load` writes `remainingFireTicks` straight to the field
/// (`Entity`) and `baseTick` raises the bit later
/// (`Entity`).
#[test]
fn an_nbt_summon_flushes_a_base_slot_it_loaded() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:armor_stand 2.5 201.0 0.5 {Tags:[\"g\"],NoGravity:1b}");
    assert!(out.contains("Summoned"), "stand summon: {out}");
    let stand = find_tagged(&srv, "minecraft:armor_stand", "g");
    c.sync(&mut srv, 4);

    let seq = metadata_sequence(&c, stand);
    assert_eq!(seq.len(), 2, "pairing set, then one dirty flush: {seq:?}");
    assert_eq!(
        seq[0],
        vec![
            (NO_GRAVITY, EntityDataValue::Boolean(true)),
            (HEALTH, EntityDataValue::Float(20.0)),
        ],
        "the loaded NoGravity and health are the whole set"
    );
    assert_eq!(seq[1], seq[0], "the flush re-sends the dirty set");
}

/// The constructor path, not the loader: `/summon` with no compound builds the
/// mob through `finalizeSpawn` (`SummonCommand.createEntity`, the
/// `spawn_plain` arm) and still enters its tracker with the constructor's dirty
/// set — both inserts seed through `spawn_dirty_meta`, so the wire sequence is
/// the same two packets.
#[test]
fn a_finalized_spawn_flushes_its_dirty_set_once() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // No compound means no `Tags`, so the zombie is found by the UUIDs that were
    // not there before: the seed world already holds mobs, and "the first zombie
    // in the store" picked a pre-existing one about once in thirty stress runs
    // (the failure `mob_metadata_writes::find_tagged` documents).
    let before: Vec<uuid::Uuid> = srv.server.overworld().entities.iter().map(|e| e.uuid).collect();
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5");
    assert!(out.contains("Summoned"), "zombie summon: {out}");
    let zombie = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| {
            e.kind.type_name() == "minecraft:zombie" && !e.removed && !before.contains(&e.uuid)
        })
        .map(|e| e.eid)
        .expect("the summoned zombie");
    c.sync(&mut srv, 4);

    let seq = metadata_sequence(&c, zombie);
    assert_eq!(seq.len(), 2, "pairing set, then one dirty flush: {seq:?}");
    assert_eq!(
        seq[0],
        vec![(HEALTH, EntityDataValue::Float(20.0))],
        "a freshly finalized zombie's whole set is health 20.0"
    );
    assert_eq!(seq[1], seq[0], "the flush re-sends the dirty set");
}
