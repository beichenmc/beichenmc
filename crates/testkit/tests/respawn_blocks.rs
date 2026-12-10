//! D3 acceptance: BedBlock, RespawnAnchorBlock,
//! ServerPlayer, CompassItem, LodestoneTracker.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use beichen_net::{ConnHandle, OutBatch, OutMsg};
use beichen_player::RespawnConfig;
use beichen_server::gameplay::{blocks, health};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{state_from_name_and_props, BlockState};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::codec::FrameDecoder;
use mc_protocol::item::{DataComponent, GlobalPos, LodestoneTracker, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{Decode, Encode, Identifier, VarInt};
use parking_lot::Mutex;

const NAME: &str = "D3Player";
const NETHER: LevelId = LevelId(1);
const END: LevelId = LevelId(2);
const FOOT: BlockPos = BlockPos::new(38, 201, 38);
const HEAD: BlockPos = BlockPos::new(39, 201, 38);

fn boot() -> (TestServer, FakeClient) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures).expect("boot D3 fixture");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("gamerule fire_spread_radius_around_player 0");
    let mut client = FakeClient::connect(&mut srv, NAME);
    srv.tp(NAME, 0.5, 201.0, 0.5);
    client.sync(&mut srv, 8);
    (srv, client)
}

fn platform(srv: &mut TestServer, client: &mut FakeClient, level: LevelId) {
    let dimension = srv.server.level(level).dimension.to_string();
    srv.cmd(&format!("execute in {dimension} run forceload add 32 32 63 63"));
    client.until_server(srv, "D3 platform chunks", 2000, move |s| {
        (2..=3).all(|x| (2..=3).all(|z| s.level(level).world.chunk(ChunkPos::new(x, z)).is_some()))
    });
    for command in [
        "fill 32 200 32 63 200 63 minecraft:bedrock",
        "fill 32 201 32 63 214 63 minecraft:air",
    ] {
        let result = srv.cmd(&format!("execute in {dimension} run {command}"));
        assert!(result.contains("filled"), "{command}: {result}");
    }
    let eid = srv.eid(NAME);
    srv.server.teleport_player(eid, level, Vec3::new(35.5, 201.0, 40.5), 0.0, 0.0);
    client.sync(srv, 8);
    assert_eq!(srv.player(NAME).level, level);
}

fn state(srv: &TestServer, level: LevelId, pos: BlockPos) -> BlockState {
    srv.server.level(level).world.block_state(pos)
}

fn set(srv: &mut TestServer, level: LevelId, pos: BlockPos, name: &str, props: &[(&str, &str)]) {
    let block = state_from_name_and_props(name, props).expect("fixture block state");
    assert!(srv.server.set_block(level, pos, block, 3).is_some(), "fixture chunk must be loaded");
}

fn bed(srv: &mut TestServer, level: LevelId) {
    // BedBlock: paired writes bypass neighbour-shape validation until both exist.
    let head = state_from_name_and_props("minecraft:red_bed", &[("facing", "east"), ("part", "head")]).unwrap();
    let foot = state_from_name_and_props("minecraft:red_bed", &[("facing", "east"), ("part", "foot")]).unwrap();
    assert!(srv.server.level_mut(level).world.set_block(HEAD, head));
    assert!(srv.server.level_mut(level).world.set_block(FOOT, foot));
}

// ConnHandle/ClientboundSoundPacket (RespawnAnchorBlock): intercept and
// forward actual framed output because FakeClient does not expose sound packet bodies.
fn capture_output(
    srv: &mut TestServer,
    client: &mut FakeClient,
    action: impl FnOnce(&mut TestServer, &mut FakeClient),
) -> Vec<(i32, Bytes)> {
    let original = srv.player(NAME).conn.clone();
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
        uuid: Mutex::new(Some(srv.player(NAME).identity.uuid)),
        name: Mutex::new(Some(NAME.into())),
        protocol: original.protocol.clone(),
        sink: false,
    });
    srv.player_mut(NAME).conn = intercepted.clone();
    action(srv, client);
    srv.player_mut(NAME).conn = original.clone();
    let mut decoder = FrameDecoder::new();
    if let Some(threshold) = original.threshold() { decoder.set_threshold(threshold); }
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

fn use_captured(srv: &mut TestServer, client: &mut FakeClient, pos: BlockPos) -> Vec<(i32, Bytes)> {
    capture_output(srv, client, |srv, _| {
        let eid = srv.eid(NAME);
        blocks::handle_use_item_on(&mut srv.server, eid, mc_protocol::BlockHitResult {
            pos, direction: 1, cursor: Vec3::new(0.5, 0.5, 0.5), inside: false, world_border_hit: false,
        }, 0, 0);
    })
}

fn assert_sound(packets: &[(i32, Bytes)], name: &str, pos: BlockPos, source: i32, centered: bool) {
    let offset = if centered { 4 } else { 0 };
    assert!(packets.iter().any(|(id, bytes)| {
        if *id != wp::Sound::ID { return false; }
        let mut input = &bytes[..];
        let sound = SoundEvent::decode(&mut input).unwrap();
        let category = VarInt::decode(&mut input).unwrap().0;
        let xyz = (i32::decode(&mut input).unwrap(), i32::decode(&mut input).unwrap(), i32::decode(&mut input).unwrap());
        let volume = f32::decode(&mut input).unwrap();
        let pitch = f32::decode(&mut input).unwrap();
        sound == SoundEvent::named(name) && category == source
            && xyz == (pos.x * 8 + offset, pos.y * 8 + offset, pos.z * 8 + offset)
            && volume == 1.0 && pitch == 1.0
    }), "missing {name} at {pos:?}");
}

fn assert_bed_explosion(level: LevelId, clicked: BlockPos) {
    let (mut srv, mut client) = boot();
    platform(&mut srv, &mut client, level);
    bed(&mut srv, level);
    srv.player_mut(NAME).health = 100.0;
    let explosions = client.count(wp::Explode::ID);
    let packets = use_captured(&mut srv, &mut client, clicked);
    assert_eq!(client.count(wp::Explode::ID), explosions + 1);
    let (_, explosion) = packets.iter().find(|(id, _)| *id == wp::Explode::ID).expect("bed explosion packet");
    let mut input = &explosion[..];
    assert_eq!(Vec3::decode(&mut input).unwrap(), Vec3::new(39.5, 201.5, 38.5));
    assert_eq!(f32::decode(&mut input).unwrap(), 5.0);
    assert_ne!(state(&srv, level, FOOT).block().name(), "minecraft:red_bed");
    assert_ne!(state(&srv, level, HEAD).block().name(), "minecraft:red_bed");
    assert!(srv.health(NAME) < 100.0, "bad-respawn explosion must hurt the nearby player");
    let damage = packets.iter()
        .filter(|(id, _)| *id == wp::DamageEvent::ID)
        .map(|(_, body)| wp::DamageEvent::decode(&mut &body[..]).expect("valid damage event"))
        .find(|p| p.entity_id == srv.eid(NAME)).expect("bed damage event");
    assert_eq!(damage.source_position, Some(Vec3::new(39.5, 201.5, 38.5)));
    let fire = (32..=47).any(|x| (32..=47).any(|z| {
        state(&srv, level, BlockPos::new(x, 201, z)).block().name() == "minecraft:fire"
    }));
    assert!(fire, "bed explosion must ignite air over the surviving bedrock floor");
    assert!(!srv.server.level(level).entities.iter().any(|e| {
        matches!(&e.data, beichen_player::entity::store::EntData::Item { stack, .. }
            if stack.item.name() == "minecraft:red_bed")
    }), "removed bed halves must not drop bed items");
}

#[test]
fn nether_bed_foot_explodes_at_head_hurts_and_ignites() {
    assert_bed_explosion(NETHER, FOOT);
}

#[test]
fn end_bed_head_explodes_hurts_and_ignites() {
    assert_bed_explosion(END, HEAD);
}

/// `StrawBedBlock.destroyOnUse` (`StrawBedBlock`): a nether straw bed
/// clicked on the foot resolves to the head (`AbstractBedBlock.useWithoutItem`)
/// and `destroyBed` removes that head; the foot follows through `updateShape`, with no explosion and no damage.
#[test]
fn nether_straw_bed_use_destroys_the_resolved_head_and_its_foot() {
    let (mut srv, mut client) = boot();
    platform(&mut srv, &mut client, NETHER);
    set(&mut srv, NETHER, HEAD, "minecraft:straw_bed", &[("facing", "east"), ("part", "head")]);
    set(&mut srv, NETHER, FOOT, "minecraft:straw_bed", &[("facing", "east"), ("part", "foot")]);
    srv.player_mut(NAME).health = 100.0;
    let explosions = client.count(wp::Explode::ID);
    let packets = use_captured(&mut srv, &mut client, FOOT);
    assert!(!packets.iter().any(|(id, _)| *id == wp::Explode::ID), "straw has no explosion");
    assert_eq!(client.count(wp::Explode::ID), explosions);
    assert_eq!(state(&srv, NETHER, HEAD).block().name(), "minecraft:air");
    assert_eq!(state(&srv, NETHER, FOOT).block().name(), "minecraft:air");
    assert_eq!(srv.health(NAME), 100.0);
}

#[test]
fn overworld_bed_does_not_explode() {
    let (mut srv, mut client) = boot();
    platform(&mut srv, &mut client, LevelId::OVERWORLD);
    bed(&mut srv, LevelId::OVERWORLD);
    let explosions = client.count(wp::Explode::ID);
    client.place(&mut srv, FOOT, 1);
    client.barrier(&mut srv);
    assert_eq!(client.count(wp::Explode::ID), explosions);
    assert_eq!(state(&srv, LevelId::OVERWORLD, FOOT).block().name(), "minecraft:red_bed");
    assert_eq!(state(&srv, LevelId::OVERWORLD, HEAD).block().name(), "minecraft:red_bed");
    assert_eq!(srv.health(NAME), 20.0);
}

#[test]
fn anchor_charges_sets_spawn_and_cross_dimension_respawn_depletes() {
    let (mut srv, mut client) = boot();
    platform(&mut srv, &mut client, NETHER);
    set(&mut srv, NETHER, FOOT, "minecraft:respawn_anchor", &[]);
    srv.give(NAME, "glowstone", 4);
    client.sync(&mut srv, 3);
    client.hold(&mut srv, "glowstone");
    for charges in 1..=4 {
        let packets = use_captured(&mut srv, &mut client, FOOT);
        assert_sound(&packets, "minecraft:block.respawn_anchor.charge", FOOT, 4, true);
        assert_eq!(beichen_world::blocks::prop(state(&srv, NETHER, FOOT), "charges"), Some(charges.to_string().as_str()));
        assert_eq!(srv.count_item(NAME, "glowstone"), 4 - charges);
    }
    assert!(srv.player(NAME).inventory.main_hand().0.is_none());
    let packets = use_captured(&mut srv, &mut client, FOOT);
    assert_sound(&packets, "minecraft:block.respawn_anchor.set_spawn", FOOT, 4, true);
    assert_eq!(srv.player(NAME).respawn_point.as_ref(), Some(&RespawnConfig {
        pos: FOOT, dimension: "minecraft:the_nether".into(), angle: 0.0, pitch: 0.0, forced: false,
    }));
    let packets = use_captured(&mut srv, &mut client, FOOT);
    assert!(!packets.iter().any(|(id, _)| *id == wp::Sound::ID), "same spawn must not replay set-spawn sound");
    srv.give(NAME, "glowstone", 1);
    client.sync(&mut srv, 3);
    client.hold(&mut srv, "glowstone");
    use_captured(&mut srv, &mut client, FOOT);
    assert_eq!(srv.count_item(NAME, "glowstone"), 1, "four charges is the cap");
    assert_eq!(beichen_world::blocks::prop(state(&srv, NETHER, FOOT), "charges"), Some("4"));
    let eid = srv.eid(NAME);
    srv.server.teleport_player(eid, LevelId::OVERWORLD, Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    client.sync(&mut srv, 8);
    srv.cmd("gamerule keep_inventory false");
    health::kill_player(&mut srv.server, eid);
    assert!(srv.player(NAME).dead);
    // The capture window must cover the server's respawn: `respawn` returns after two
    // fixed ticks, and under load the respawn can be dispatched later. Wait on the dead
    // flag (set false inside `health::respawn`, whose deplete sound is sent in the same call).
    let packets = capture_output(&mut srv, &mut client, |srv, client| {
        client.respawn(srv);
        client.until_server(srv, "respawn processed", 3000, |s| {
            s.players.players.values().any(|p| p.identity.name == NAME && !p.dead)
        });
    });
    assert_sound(&packets, "minecraft:block.respawn_anchor.deplete", FOOT, 4, false);
    client.sync(&mut srv, 8);
    assert!(!srv.player(NAME).dead);
    assert_eq!(srv.player(NAME).level, NETHER, "respawn config dimension must override the death dimension");
    assert_eq!(client.last::<wp::Respawn>().unwrap().common.dimension, Identifier::vanilla("the_nether"));
    // `CommonPlayerSpawnInfo.sea_level` is the *destination* generator's
    // (`noise_settings/nether.json` sea_level 32), not the overworld's 63.
    assert_eq!(
        client.last::<wp::Respawn>().unwrap().common.sea_level,
        32,
        "death-respawn Respawn packet must carry the nether's sea level"
    );
    assert_eq!(srv.player(NAME).pos, Vec3::new(38.5, 201.0, 37.5));
    assert_eq!(beichen_world::blocks::prop(state(&srv, NETHER, FOOT), "charges"), Some("3"));
    assert_eq!(srv.health(NAME), 20.0);
}

#[test]
fn charged_anchor_explodes_in_overworld_but_empty_anchor_does_not() {
    let (mut srv, mut client) = boot();
    platform(&mut srv, &mut client, LevelId::OVERWORLD);
    set(&mut srv, LevelId::OVERWORLD, FOOT, "minecraft:respawn_anchor", &[]);
    let explosions = client.count(wp::Explode::ID);
    use_captured(&mut srv, &mut client, FOOT);
    assert_eq!(client.count(wp::Explode::ID), explosions);
    srv.give(NAME, "glowstone", 1);
    client.sync(&mut srv, 3);
    client.hold(&mut srv, "glowstone");
    let packets = use_captured(&mut srv, &mut client, FOOT);
    assert_sound(&packets, "minecraft:block.respawn_anchor.charge", FOOT, 4, true);
    srv.player_mut(NAME).health = 100.0;
    let packets = use_captured(&mut srv, &mut client, FOOT);
    let (_, explosion) = packets.iter().find(|(id, _)| *id == wp::Explode::ID).unwrap();
    let mut input = &explosion[..];
    assert_eq!(Vec3::decode(&mut input).unwrap(), Vec3::new(38.5, 201.5, 38.5));
    assert_eq!(f32::decode(&mut input).unwrap(), 5.0);
    assert_eq!(client.count(wp::Explode::ID), explosions + 1);
    assert_ne!(state(&srv, LevelId::OVERWORLD, FOOT).block().name(), "minecraft:respawn_anchor");
    assert!(srv.health(NAME) < 100.0);
    assert!((32..=47).any(|x| (32..=47).any(|z| {
        state(&srv, LevelId::OVERWORLD, BlockPos::new(x, 201, z)).block().name() == "minecraft:fire"
    })), "charged anchor explosion must ignite fire");
    assert!(srv.player(NAME).respawn_point.is_none());
}

/// Breaks the stone floor `36..=40` around the anchor at `FOOT` with a charged anchor's blast, and returns how many of
/// those stone cells the blast removed. With `water_west` a water source sits on the anchor's west face.
fn anchor_blast_destroyed_stone(water_west: bool) -> usize {
    let (mut srv, mut client) = boot();
    platform(&mut srv, &mut client, LevelId::OVERWORLD);
    for x in 36..=40 {
        for z in 36..=40 {
            set(&mut srv, LevelId::OVERWORLD, BlockPos::new(x, 201, z), "minecraft:stone", &[]);
        }
    }
    let water = BlockPos::new(37, 201, 38);
    if water_west {
        set(&mut srv, LevelId::OVERWORLD, water, "minecraft:water", &[("level", "0")]);
    }
    set(&mut srv, LevelId::OVERWORLD, FOOT, "minecraft:respawn_anchor", &[("charges", "1")]);
    srv.player_mut(NAME).health = 100.0;
    let explosions = client.count(wp::Explode::ID);
    use_captured(&mut srv, &mut client, FOOT);
    assert_eq!(client.count(wp::Explode::ID), explosions + 1, "the charged anchor explodes");
    (36..=40)
        .flat_map(|x| (36..=40).map(move |z| BlockPos::new(x, 201, z)))
        .filter(|&p| p != FOOT && !(water_west && p == water))
        .filter(|&p| state(&srv, LevelId::OVERWORLD, p).block().name() != "minecraft:stone")
        .count()
}

/// `RespawnAnchorBlock.explode` (`RespawnAnchorBlock`) with nothing beside the anchor: the 5.0 blast breaks
/// the stone on the anchor's faces. The control for the water test below.
#[test]
fn dry_charged_anchor_blast_breaks_the_stone_around_it() {
    let broken = anchor_blast_destroyed_stone(false);
    assert!(broken >= 4, "the blast breaks the stone on the anchor's faces: {broken}");
}

/// Water beside the anchor makes `inWater` true (`RespawnAnchorBlock`, `isWaterThatWouldFlow`).
/// The anchor cell then resists as `Blocks.WATER` (100, `getBlockExplosionResistance`). Every ray starts
/// at the anchor cell, so the first step costs 30 of the blast's 5 power and no ray reaches the stone.
#[test]
fn charged_anchor_with_water_beside_resists_the_blast_like_water() {
    let broken = anchor_blast_destroyed_stone(true);
    assert_eq!(broken, 0, "the water-resistant anchor cell stops every ray at the center");
}

fn tracker(srv: &TestServer) -> LodestoneTracker {
    let stack = srv.player(NAME).inventory.main_hand().0.as_ref().expect("held compass");
    match stack.patch.get_named("lodestone_tracker") {
        Some(DataComponent::LodestoneTracker(value)) => value.clone(),
        other => panic!("missing lodestone component: {other:?}"),
    }
}

#[test]
fn lodestone_compass_tracks_negative_coordinates_roundtrips_and_clears_missing_target() {
    let (mut srv, mut client) = boot();
    let pos = BlockPos::new(-2, 201, 1);
    set(&mut srv, LevelId::OVERWORLD, pos, "minecraft:lodestone", &[]);
    srv.give(NAME, "compass", 1);
    client.sync(&mut srv, 3);
    client.hold(&mut srv, "compass");
    let packets = use_captured(&mut srv, &mut client, pos);
    assert_sound(&packets, "minecraft:item.lodestone_compass.lock", pos, 7, true);
    let expected = LodestoneTracker {
        target: Some(GlobalPos { dimension: Identifier::vanilla("overworld"), pos }), tracked: true,
    };
    assert_eq!(tracker(&srv), expected, "negative coordinates are inside the vanilla world bounds");
    let stack = srv.player(NAME).inventory.main_hand().0.as_ref().unwrap();
    let nbt = beichen_world::items_nbt::stack_to_nbt(stack);
    let restored = beichen_world::items_nbt::stack_from_nbt(&nbt).unwrap();
    assert_eq!(&restored, stack);
    let wire_stack = client.inv.iter().filter_map(|slot| slot.0.as_ref())
        .find(|stack| stack.item.name() == "minecraft:compass").expect("client bound compass");
    assert_eq!(wire_stack.patch.get_named("lodestone_tracker"),
        Some(&DataComponent::LodestoneTracker(expected.clone())));
    // LodestoneTracker: only the tracked dimension validates a missing lodestone.
    platform(&mut srv, &mut client, NETHER);
    set(&mut srv, LevelId::OVERWORLD, pos, "minecraft:air", &[]);
    client.sync(&mut srv, 3);
    assert_eq!(tracker(&srv), expected, "other dimensions must keep the target");
    let eid = srv.eid(NAME);
    srv.server.teleport_player(eid, LevelId::OVERWORLD, Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    client.sync(&mut srv, 8);
    assert_eq!(tracker(&srv), LodestoneTracker { target: None, tracked: true });
}

#[test]
fn lodestone_tracker_wire_uses_vanilla_packed_block_position() {
    // BlockPos -> FriendlyByteBuf.writeBlockPos: one packed long, not three VarInts.
    let tracker = LodestoneTracker {
        target: Some(GlobalPos { dimension: Identifier::vanilla("the_nether"), pos: BlockPos::new(-123, 201, 456) }),
        tracked: true,
    };
    let mut expected = Vec::new();
    true.encode(&mut expected);
    Identifier::vanilla("the_nether").encode(&mut expected);
    BlockPos::new(-123, 201, 456).encode(&mut expected);
    true.encode(&mut expected);
    let mut actual = Vec::new();
    tracker.encode(&mut actual);
    assert_eq!(actual, expected);
    let mut input = &actual[..];
    assert_eq!(LodestoneTracker::decode(&mut input).unwrap(), tracker);
    assert!(input.is_empty());
}
