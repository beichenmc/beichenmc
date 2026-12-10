//! `MobBucketItem` + `Bucketable` (B5 S03) — the bucket capture/release round
//! trip.
//!
//! Capture (`Bucketable.bucketMobPickup`, `Bucketable`): a water
//! bucket on a live bucketable mob plays `getPickupSound`, writes
//! `BUCKET_ENTITY_DATA` + `CUSTOM_NAME` (`saveDefaultDataToBucketTag`,
//! ) and swaps the hand through `ItemUtils.createFilledResult(...,
//! false)` (`ItemUtils`).
//!
//! Release (`MobBucketItem`): `getFluidContext` is always `NONE`
//! `emptyContents` places the water content
//! (`BucketItem`), `playEmptySound` plays the bucket's
//! `emptySound` at `SoundSource.NEUTRAL` and `checkExtraContent`
//!  spawns the mob at `placePos` with the stack's `BUCKET_ENTITY_DATA`
//! (`spawn`) — `setFromBucket(true)` and the `CUSTOM_NAME` copy
//! included.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;

use beichen_net::{ConnHandle, OutBatch, OutMsg};
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::items;
use beichen_testkit::{coord, FakeClient, TestServer};
use bytes::{Bytes, BytesMut};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::codec::FrameDecoder;
use mc_protocol::item::{DataComponent, ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{Decode, Text, VarInt};
use parking_lot::Mutex;

const N: &str = "BktA";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn count(srv: &TestServer, kind: &str) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == kind)
        .count()
}

fn find(srv: &TestServer, kind: &str) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind)
        .map(|e| e.eid)
}

/// Main-hand stack from the SERVER's inventory (the authoritative state the
/// bucket click changed — `buckets.rs`' `held`).
fn held(srv: &TestServer) -> Option<ItemStack> {
    srv.player(N).inventory.main_hand().0.clone()
}

fn held_name(srv: &TestServer) -> Option<String> {
    held(srv).map(|s| s.item.name().to_string())
}

/// Summon `kind` through the NBT branch (`SummonCommand.createEntity`,
/// SummonCommand — no `finalizeSpawn`, so `{NoAI:1b}` sticks).
fn summon(srv: &mut TestServer, kind: &str, pos: (f64, f64, f64), nbt: &str) -> i32 {
    let (x, y, z) = (coord(pos.0), coord(pos.1), coord(pos.2));
    let line = if nbt.is_empty() {
        format!("summon {kind} {x} {y} {z}")
    } else {
        format!("summon {kind} {x} {y} {z} {nbt}")
    };
    let out = srv.cmd(&line);
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    find(srv, kind).expect("summoned mob is live")
}

/// `ItemStack.patch`'s `BUCKET_ENTITY_DATA` compound.
fn bucket_tag(stack: &ItemStack) -> mc_nbt::Compound {
    match stack.patch.get_named("bucket_entity_data") {
        Some(DataComponent::Nbt(mc_nbt::Tag::Compound(tag))) => tag.clone(),
        other => panic!("bucket_entity_data compound expected, got {other:?}"),
    }
}

fn bucket_custom_name(stack: &ItemStack) -> Option<mc_nbt::Tag> {
    match stack.patch.get_named("custom_name") {
        Some(DataComponent::Component(text)) => Some(text.to_nbt()),
        _ => None,
    }
}

/// Look down at the platform top in front of the player and use the held
/// item — the `BucketItem.use` ray hits the stone at (2, 200, 2) top face, so
/// `placePos` is (2, 201, 2) (`BucketItem`).
fn release_at_floor(srv: &mut TestServer, c: &mut FakeClient) {
    c.look_at(srv, Vec3::new(2.5, 201.0, 2.5));
    c.sync(srv, 2);
    c.use_item(srv, 0);
    c.sync(srv, 2);
}

/// `cod_bucket`: capture + release with the whole `saveDefaultDataToBucketTag`
/// payload (`Bucketable`) and the `CUSTOM_NAME` copy.
#[test]
fn cod_bucket_captures_and_releases_with_stack_data() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv, "minecraft:cod", (2.5, 201.0, 2.5), "");
    {
        let store = &mut srv.server.level_mut(Default::default()).entities;
        let e = store.get_mut(eid).expect("cod live");
        e.custom_name = Some(Box::new(Text::literal("Nemo")));
        e.silent = true;
        e.no_gravity = true;
        e.permanently_invulnerable = true;
        if let EntData::Mob(m) = &mut e.data {
            m.no_ai = true;
            m.persistence_required = true;
            m.living.health = 1.5;
        }
    }

    srv.give(N, "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    c.interact_entity(&mut srv, eid, 0);

    // `bucketMobPickup` discards the mob and swaps the hand
    // (`ItemUtils.createFilledResult(..., false)`, ItemUtils).
    assert_eq!(count(&srv, "minecraft:cod"), 0, "the cod is bucketed away");
    let bucket = held(&srv).expect("bucket in hand");
    assert_eq!(bucket.item.name(), "minecraft:cod_bucket", "the hand holds the cod bucket");
    assert_eq!(bucket.count, 1);
    assert_eq!(bucket_custom_name(&bucket), Some(Text::literal("Nemo").to_nbt()), "CUSTOM_NAME copy");
    let tag = bucket_tag(&bucket);
    assert_eq!(tag.get_byte("NoAI"), Some(1), "NoAI: {tag:?}");
    assert_eq!(tag.get_byte("Silent"), Some(1), "Silent: {tag:?}");
    assert_eq!(tag.get_byte("NoGravity"), Some(1), "NoGravity: {tag:?}");
    assert_eq!(tag.get_byte("Invulnerable"), Some(1), "Invulnerable: {tag:?}");
    assert_eq!(tag.get_byte("PersistenceRequired"), Some(1), "PersistenceRequired: {tag:?}");
    assert_eq!(tag.get_float("Health"), Some(1.5), "Health: {tag:?}");
    assert_eq!(tag.get_int("Age"), None, "a cod carries no Age: {tag:?}");

    // Release (`MobBucketItem.checkExtraContent` → `spawn`): the water
    // content lands at `placePos` (2, 201, 2) and the cod comes back with the
    // stack data and `setFromBucket(true)`.
    release_at_floor(&mut srv, &mut c);
    assert_eq!(held_name(&srv).as_deref(), Some("minecraft:bucket"), "the bucket empties");
    assert_eq!(srv.block_name(BlockPos::new(2, 201, 2)), "minecraft:water", "water at placePos");
    assert_eq!(count(&srv, "minecraft:cod"), 1, "one cod released");
    let eid = find(&srv, "minecraft:cod").expect("released cod");
    let e = srv.server.overworld().entities.get(eid).expect("cod live");
    assert_eq!(e.custom_name.as_ref().map(|t| t.to_nbt()), Some(Text::literal("Nemo").to_nbt()), "name kept");
    assert!(e.silent && e.no_gravity && e.permanently_invulnerable, "entity flags kept");
    assert!((e.pos.x - 2.5).abs() < 0.2 && (e.pos.z - 2.5).abs() < 0.2, "released at placePos: {:?}", e.pos);
    assert!((e.pos.y - 201.15).abs() < 0.4, "feet in the water cell: {:?}", e.pos);
    let EntData::Mob(m) = &e.data else { panic!("a mob record") };
    assert!(m.no_ai, "NoAI kept");
    assert!(m.persistence_required, "PersistenceRequired kept");
    assert!((m.living.health - 1.5).abs() < 0.01, "Health kept: {}", m.living.health);
    assert!(matches!(m.variant, MobVariant::Cod { from_bucket: true }), "setFromBucket(true)");
}

/// `tadpole_bucket`: the per-type `Age`/`AgeLocked` keys of
/// `Tadpole.saveToBucketTag`/`loadFromBucketTag` (`Tadpole`)
/// survive the round trip. `AgeLocked` also freezes the growth counter
/// (`Tadpole.aiStep`), so the captured `Age` is exact.
#[test]
fn tadpole_bucket_keeps_age_and_age_lock() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv, "minecraft:tadpole", (2.5, 201.0, 2.5), "{Age:500,AgeLocked:1b}");

    srv.give(N, "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(count(&srv, "minecraft:tadpole"), 0, "the tadpole is bucketed away");
    let bucket = held(&srv).expect("bucket in hand");
    assert_eq!(bucket.item.name(), "minecraft:tadpole_bucket");
    let tag = bucket_tag(&bucket);
    assert_eq!(tag.get_int("Age"), Some(500), "Age: {tag:?}");
    assert_eq!(tag.get_byte("AgeLocked"), Some(1), "AgeLocked: {tag:?}");

    release_at_floor(&mut srv, &mut c);
    assert_eq!(held_name(&srv).as_deref(), Some("minecraft:bucket"), "the bucket empties");
    assert_eq!(count(&srv, "minecraft:tadpole"), 1, "one tadpole released");
    let eid = find(&srv, "minecraft:tadpole").expect("released tadpole");
    let e = srv.server.overworld().entities.get(eid).expect("tadpole live");
    let EntData::Mob(m) = &e.data else { panic!("a mob record") };
    assert_eq!(m.age, 500, "Age kept");
    assert!(m.age_locked, "AgeLocked kept");
}

// ConnHandle/ClientboundSoundPacket: intercept and forward the actual framed
// output because FakeClient does not expose sound packet bodies (the same
// seam as `respawn_blocks.rs`' `capture_output`).
fn capture_output(
    srv: &mut TestServer,
    client: &mut FakeClient,
    action: impl FnOnce(&mut TestServer, &mut FakeClient),
) -> Vec<(i32, Bytes)> {
    let original = srv.player(N).conn.clone();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let intercepted = Arc::new(ConnHandle {
        id: original.id,
        tx: tx.clone(),
        out: OutBatch::new(tx),
        addr: original.addr,
        compression: AtomicI32::new(original.compression.load(Ordering::Relaxed)),
        closed: AtomicBool::new(false),
        terminal: AtomicBool::new(false),
        recv_play: AtomicU64::new(0),
        uuid: Mutex::new(Some(srv.player(N).identity.uuid)),
        name: Mutex::new(Some(N.into())),
        protocol: original.protocol.clone(),
        sink: false,
    });
    srv.player_mut(N).conn = intercepted.clone();
    action(srv, client);
    srv.player_mut(N).conn = original.clone();
    let mut decoder = FrameDecoder::new();
    if let Some(threshold) = original.threshold() {
        decoder.set_threshold(threshold);
    }
    let mut packets = Vec::new();
    while let Ok(message) = rx.try_recv() {
        if let OutMsg::Frame(frame) = &message {
            let mut bytes = BytesMut::from(frame.as_ref());
            for decoded in decoder.decode(&mut bytes).expect("decode production frame") {
                let mut body = &decoded[..];
                let id = VarInt::decode(&mut body).unwrap().0;
                packets.push((id, Bytes::copy_from_slice(body)));
            }
        }
        intercepted.forward_captured(message, &original);
    }
    client.sync(srv, 3);
    packets
}

/// A `ClientboundSoundPacket` named `name` at `SoundSource` ordinal `source`,
/// volume/pitch 1.0 (the position is the release cell's centre — not pinned
/// here so the assertion does not couple to the raycast's exact hit).
fn has_sound(packets: &[(i32, Bytes)], name: &str, source: i32) -> bool {
    packets.iter().any(|(id, bytes)| {
        if *id != wp::Sound::ID {
            return false;
        }
        let mut input = &bytes[..];
        let sound = SoundEvent::decode(&mut input).unwrap();
        let category = VarInt::decode(&mut input).unwrap().0;
        let volume = {
            let _xyz = (
                i32::decode(&mut input).unwrap(),
                i32::decode(&mut input).unwrap(),
                i32::decode(&mut input).unwrap(),
            );
            f32::decode(&mut input).unwrap()
        };
        let pitch = f32::decode(&mut input).unwrap();
        sound == SoundEvent::named(name) && category == source && volume == 1.0 && pitch == 1.0
    })
}

/// `axolotl_bucket`: capture + release, and the release plays the bucket's
/// own `emptySound` (`BUCKET_EMPTY_AXOLOTL`, Items) at NEUTRAL
/// (`MobBucketItem.playEmptySound`, `MobBucketItem`) — not the
/// generic fish sound — through `level.playSound(user, …)`: `user` is the
/// `except` player, so an OBSERVER hears it and the releasing player's own
/// connection does not (its client plays the sound locally).
/// The age fixture is a LOCKED baby (`Age:-20`): `AgeableMob.canAgeUp` is
/// `isBaby() && !isAgeLocked()` (`AgeableMob`) and the positive
/// cooldown branch never fires for a negative age, so the counter is frozen
/// (`AgeableMob`) and the round trip is exact.
#[test]
fn axolotl_bucket_release_plays_the_axolotl_empty_sound() {
    let (mut srv, mut c) = boot();
    let mut obs = FakeClient::connect(&mut srv, "BktObs");
    srv.tp("BktObs", 4.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);
    let eid = summon(&mut srv, "minecraft:axolotl", (2.5, 201.0, 2.5), "{Age:-20,AgeLocked:1b}");

    srv.give(N, "water_bucket", 1);
    c.hold(&mut srv, "water_bucket");
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(count(&srv, "minecraft:axolotl"), 0, "the axolotl is bucketed away");
    let bucket = held(&srv).expect("bucket in hand");
    assert_eq!(bucket.item.name(), "minecraft:axolotl_bucket");
    let tag = bucket_tag(&bucket);
    assert_eq!(tag.get_int("Age"), Some(-20), "Age: {tag:?}");
    assert_eq!(tag.get_byte("AgeLocked"), Some(1), "AgeLocked: {tag:?}");

    // Release with the conn intercepted so the actor's own packet bodies are
    // observable.
    c.look_at(&mut srv, Vec3::new(2.5, 201.0, 2.5));
    c.sync(&mut srv, 2);
    let eid_player = srv.eid(N);
    let mut released_age = None;
    let mut released_in_water = None;
    let packets = capture_output(&mut srv, &mut c, |srv, _| {
        items::use_item(&mut srv.server, eid_player, 0);
        // Read the released mob before any tick can touch it.
        let fresh = find(srv, "minecraft:axolotl").expect("released axolotl");
        let e = srv.server.overworld().entities.get(fresh).expect("axolotl live");
        let EntData::Mob(m) = &e.data else { panic!("a mob record") };
        released_age = Some(m.age);
        released_in_water = Some(m.ai.state.in_water);
    });
    let empty = "minecraft:item.bucket.empty_axolotl";
    assert!(
        !has_sound(&packets, empty, 6),
        "the releasing player is playSound's `except` (MobBucketItem)"
    );
    obs.sync(&mut srv, 3);
    assert!(
        obs.all::<wp::Sound>()
            .iter()
            .any(|s| s.sound == SoundEvent::named(empty) && s.source == 6),
        "an observer hears {empty} on NEUTRAL (6)"
    );

    let ambient = if released_in_water.expect("water state") {
        "minecraft:entity.axolotl.idle_water"
    } else {
        "minecraft:entity.axolotl.idle_air"
    };
    assert!(
        obs.all::<wp::Sound>()
            .iter()
            .any(|s| s.sound == SoundEvent::named(ambient) && s.source == 6),
        "MobBucketItem.spawn calls mob.playAmbientSound (`MobBucketItem`): an observer hears {ambient}"
    );

    assert_eq!(held_name(&srv).as_deref(), Some("minecraft:bucket"), "the bucket empties");
    assert_eq!(count(&srv, "minecraft:axolotl"), 1, "one axolotl released");
    assert_eq!(released_age, Some(-20), "Age round-trips through the bucket");
    let eid = find(&srv, "minecraft:axolotl").expect("released axolotl");
    let e = srv.server.overworld().entities.get(eid).expect("axolotl live");
    let EntData::Mob(m) = &e.data else { panic!("a mob record") };
    assert!(m.age_locked, "AgeLocked kept");
    assert!(matches!(m.variant, MobVariant::Axolotl { from_bucket: true, .. }), "setFromBucket(true)");
}

/// Every mob bucket releases its own entity (`MobBucketItem.type`,
/// `Items`) and empties to a plain bucket
/// (`getEmptySuccessItem`, BucketItem).
#[test]
fn each_mob_bucket_releases_its_mob() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    for (bucket, kind) in [
        ("cod_bucket", "minecraft:cod"),
        ("salmon_bucket", "minecraft:salmon"),
        ("tropical_fish_bucket", "minecraft:tropical_fish"),
        ("pufferfish_bucket", "minecraft:pufferfish"),
        ("axolotl_bucket", "minecraft:axolotl"),
        ("tadpole_bucket", "minecraft:tadpole"),
    ] {
        let before = count(&srv, kind);
        srv.give(N, bucket, 1);
        c.hold(&mut srv, bucket);
        release_at_floor(&mut srv, &mut c);
        assert_eq!(count(&srv, kind), before + 1, "{bucket} released one {kind}");
        assert_eq!(held_name(&srv).as_deref(), Some("minecraft:bucket"), "{bucket} emptied");
    }
}
