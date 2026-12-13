//! Playtest #9 / N05 regression fixture: a real 1.21.4 (769) client mining
//! against the native 26.4 (778) backend through `beichen-via`.
//!
//! The 769 packet IDs and field layouts below are the *real* 1.21.4 wire
//! values (Prismarine minecraft-data protocol table for pc/1.21.4:
//! block_dig serverbound 0x27 with status START=0/ABORT=1/STOP=2, and the
//! clientbound ids annotated per assertion). They are deliberately NOT
//! derived from the generated mapping tables under test — a prior review
//! only checked the tables against themselves ("echo") and missed the
//! live disconnect. Input bodies are encoded in the backend's native
//! 778 formats (mirroring `mc-protocol`'s own encoders); outputs are
//! decoded with hand-written 769 decoders, so a mistranslation that
//! would make a vanilla 769 client throw on decode fails here instead.
//!
//! Vanilla 26.3/26.4 controls are the passthrough/session identity cases
//! in beichen-via's own suites; this file pins the 769 leg only.

use beichen_via::text::read_text_ver;
use beichen_via::wire::{
    read_bool, read_f32, read_f64, read_i8, read_i16, read_i32, read_i64, read_u8, read_uuid,
    read_varint, read_varlong, write_bool, write_nbt, write_varint,
};
use beichen_via::{
    Phase, PlayClientbound, PlayServerbound, ProtocolVersion, RegistryKind, ViaMappings,
    ViaSession,
};
use mc_data::block::BlockState;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, Tag};
use mc_protocol::packets::play_clientbound_world::{
    AddEntity as NativeAddEntity, ContainerSetContent as NativeContainerSetContent,
    RemoveEntities as NativeRemoveEntities, SectionBlockChange,
    SectionBlocksUpdate as NativeSectionBlocksUpdate, SetEntityData as NativeSetEntityData,
};
use mc_protocol::packets::play_serverbound::PlayerAction as NativePlayerAction;
use mc_protocol::{
    Angle, DataComponentPatch, Decode, Encode, EntityDataItem, EntityDataValue, ItemStack, Slot,
};
use uuid::Uuid;

// Real 1.21.4 (769) clientbound packet IDs (minecraft-data pc/1.21.4).
const ID_ADD_ENTITY_769: i32 = 0x01;
const ID_ADD_EXPERIENCE_ORB_769: i32 = 0x02;
const ID_ANIMATION_769: i32 = 0x03;
const ID_STATISTICS_769: i32 = 0x04;
const ID_BLOCK_CHANGED_ACK_769: i32 = 0x05;
const ID_BLOCK_DESTRUCTION_769: i32 = 0x06;
const ID_BLOCK_EVENT_769: i32 = 0x08;
const ID_BLOCK_UPDATE_769: i32 = 0x09;
const ID_CONTAINER_SET_CONTENT_769: i32 = 0x13;
const ID_CONTAINER_SET_SLOT_769: i32 = 0x15;
const ID_ENTITY_STATUS_769: i32 = 0x1f;
const ID_LEVEL_EVENT_769: i32 = 0x29;
const ID_LEVEL_PARTICLES_769: i32 = 0x2a;
const ID_REMOVE_ENTITIES_769: i32 = 0x47;
const ID_SECTION_BLOCKS_UPDATE_769: i32 = 0x4e;
const ID_SET_ENTITY_DATA_769: i32 = 0x5d;
const ID_SET_EQUIPMENT_769: i32 = 0x60;
const ID_SET_HELD_SLOT_769: i32 = 0x63;
const ID_SET_PLAYER_INVENTORY_769: i32 = 0x66;
const ID_SOUND_ENTITY_769: i32 = 0x6e;
const ID_SOUND_769: i32 = 0x6f;
const ID_SYSTEM_CHAT_769: i32 = 0x73;
const ID_TAKE_ITEM_ENTITY_769: i32 = 0x76;

// Real 1.21.4 (769) serverbound packet IDs.
const ID_BLOCK_DIG_769: i32 = 0x27;
const ID_ARM_ANIMATION_769: i32 = 0x3a;

fn session() -> ViaSession {
    ViaSession::new(ProtocolVersion::V1_21_4, ProtocolVersion::V26_4)
}

fn maps() -> &'static ViaMappings {
    ViaMappings::global()
}

fn backend_id(canon: PlayClientbound) -> i32 {
    maps()
        .play_s2c(ProtocolVersion::V26_4, canon)
        .expect("778 clientbound id")
}

fn to_client(sess: &mut ViaSession, canon: PlayClientbound, body: &[u8]) -> Vec<(i32, Vec<u8>)> {
    sess.translate_clientbound(Phase::Play, backend_id(canon), body)
        .expect("778 -> 769 translation must not error")
}

fn one(packets: Vec<(i32, Vec<u8>)>) -> (i32, Vec<u8>) {
    assert_eq!(packets.len(), 1, "exactly one packet expected: {packets:?}");
    packets.into_iter().next().unwrap()
}

/// The generated tables must agree with the real 1.21.4 wire IDs above —
/// this is the pin a self-referential ("echo") fixture cannot provide.
#[test]
fn generated_tables_match_real_769_packet_ids() {
    let m = maps();
    let c2s = |c: PlayServerbound| m.play_c2s(ProtocolVersion::V1_21_4, c);
    assert_eq!(c2s(PlayServerbound::PlayerAction), Some(ID_BLOCK_DIG_769));
    assert_eq!(c2s(PlayServerbound::Swing), Some(ID_ARM_ANIMATION_769));

    let s2c = |c: PlayClientbound| m.play_s2c(ProtocolVersion::V1_21_4, c);
    for (canon, want) in [
        (PlayClientbound::AddEntity, ID_ADD_ENTITY_769),
        (PlayClientbound::AddExperienceOrb, ID_ADD_EXPERIENCE_ORB_769),
        (PlayClientbound::Animate, ID_ANIMATION_769),
        (PlayClientbound::AwardStats, ID_STATISTICS_769),
        (PlayClientbound::BlockChangedAck, ID_BLOCK_CHANGED_ACK_769),
        (PlayClientbound::BlockDestruction, ID_BLOCK_DESTRUCTION_769),
        (PlayClientbound::BlockEvent, ID_BLOCK_EVENT_769),
        (PlayClientbound::BlockUpdate, ID_BLOCK_UPDATE_769),
        (PlayClientbound::ContainerSetContent, ID_CONTAINER_SET_CONTENT_769),
        (PlayClientbound::ContainerSetSlot, ID_CONTAINER_SET_SLOT_769),
        (PlayClientbound::EntityEvent, ID_ENTITY_STATUS_769),
        (PlayClientbound::LevelEvent, ID_LEVEL_EVENT_769),
        (PlayClientbound::LevelParticles, ID_LEVEL_PARTICLES_769),
        (PlayClientbound::RemoveEntities, ID_REMOVE_ENTITIES_769),
        (PlayClientbound::SectionBlocksUpdate, ID_SECTION_BLOCKS_UPDATE_769),
        (PlayClientbound::SetEntityData, ID_SET_ENTITY_DATA_769),
        (PlayClientbound::SetEquipment, ID_SET_EQUIPMENT_769),
        (PlayClientbound::SetHeldSlot, ID_SET_HELD_SLOT_769),
        (PlayClientbound::SetPlayerInventory, ID_SET_PLAYER_INVENTORY_769),
        (PlayClientbound::SoundEntity, ID_SOUND_ENTITY_769),
        (PlayClientbound::Sound, ID_SOUND_769),
        (PlayClientbound::SystemChat, ID_SYSTEM_CHAT_769),
        (PlayClientbound::TakeItemEntity, ID_TAKE_ITEM_ENTITY_769),
    ] {
        assert_eq!(s2c(canon), Some(want), "{canon:?}");
    }
}

// A 769 client sends teleport_confirm followed by position_look, even
// when a second correction arrives before its first tick_end.
fn confirm_teleport(sess: &mut ViaSession, tid: i32, x: f64) -> Vec<u8> {
    let mut packet = Vec::new();
    write_varint(&mut packet, tid);
    for v in [x, 201.0, 0.5, 0.0, 0.0, 0.0] {
        v.encode(&mut packet);
    }
    30f32.encode(&mut packet);
    (-15f32).encode(&mut packet);
    0i32.encode(&mut packet);
    let (id, _) = one(to_client(sess, PlayClientbound::PlayerPosition, &packet));
    assert_eq!(id, 0x42);
    let mut ack = Vec::new();
    write_varint(&mut ack, tid);
    let (id, body) = one(sess.translate_serverbound(Phase::Play, 0x00, &ack).unwrap());
    assert_eq!(Some(id), maps().play_c2s(ProtocolVersion::V26_4, PlayServerbound::AcceptTeleportation));
    let mut echo = Vec::new();
    for v in [x, 201.0, 0.5] {
        v.encode(&mut echo);
    }
    30f32.encode(&mut echo);
    (-15f32).encode(&mut echo);
    ack.extend_from_slice(&echo);
    assert_eq!(body, ack, "the native ACK carries the full legacy echo");
    echo.push(0);
    echo
}

#[test]
fn two_teleports_before_tick_end_leave_room_for_the_real_move() {
    let mut sess = session();
    for (tid, x) in [(1, 0.5), (2, 0.0)] {
        let echo = confirm_teleport(&mut sess, tid, x);
        assert!(sess.translate_serverbound(Phase::Play, 0x1d, &echo).unwrap().is_empty());
    }
    let mut movement = Vec::new();
    for v in [0.125f64, 201.0, 0.5] {
        v.encode(&mut movement);
    }
    movement.push(1);
    let (id, body) = one(sess.translate_serverbound(Phase::Play, 0x1c, &movement).unwrap());
    assert_eq!(Some(id), maps().play_c2s(ProtocolVersion::V26_4, PlayServerbound::MovePlayerPos));
    assert_eq!(body, movement);
    let (id, _) = one(sess.translate_serverbound(Phase::Play, 0x0b, &[]).unwrap());
    assert_eq!(Some(id), maps().play_c2s(ProtocolVersion::V26_4, PlayServerbound::ClientTickEnd));
}

#[test]
fn only_an_immediate_exact_echo_of_a_known_teleport_is_folded() {
    let mut sess = session();
    let forward = |sess: &mut ViaSession, body: &[u8]| {
        let (id, sent) = one(sess.translate_serverbound(Phase::Play, 0x1d, body).unwrap());
        assert_eq!(Some(id), maps().play_c2s(ProtocolVersion::V26_4, PlayServerbound::MovePlayerPosRot));
        assert_eq!(sent, body);
    };
    for (tid, offset) in [(1, 7), (2, 27), (3, 32)] {
        let echo = confirm_teleport(&mut sess, tid, 1.0);
        let mut changed = echo.clone();
        changed[offset] ^= 1;
        forward(&mut sess, &changed);
        forward(&mut sess, &echo);
    }
    let echo = confirm_teleport(&mut sess, 4, 1.0);
    one(sess.translate_serverbound(Phase::Play, 0x0b, &[]).unwrap());
    forward(&mut sess, &echo);
    one(sess.translate_serverbound(Phase::Play, 0x00, &[5]).unwrap());
    forward(&mut sess, &echo);
    let echo = confirm_teleport(&mut sess, 6, 1.0);
    assert!(sess.translate_serverbound(Phase::Play, 0x1d, &echo).unwrap().is_empty());
    forward(&mut sess, &echo);
}

/// A vanilla 769 dig sequence (START -> STOP, and a separate ABORT) must
/// reach the 778 backend as START=0 / STOP=3 / ABORT=2 (26.4 ordinals:
/// 0 START, 1 CHANGE_DIRECTION, 2 ABORT, 3 STOP) with pos/face/sequence
/// intact and decodable by the backend's own PlayerAction decoder.
#[test]
fn dig_status_ordinals_survive_769_to_778() {
    let mut sess = session();
    let pos = BlockPos::new(3, 64, -7);
    for (status_769, want_778) in [(0i32, 0i32), (2, 3), (1, 2)] {
        let mut body = Vec::new();
        write_varint(&mut body, status_769);
        pos.encode(&mut body);
        body.push(1); // face: up (i8 on the 769 wire)
        write_varint(&mut body, 7); // sequence
        let out = sess
            .translate_serverbound(Phase::Play, ID_BLOCK_DIG_769, &body)
            .expect("dig translation must not error");
        let (id, body) = one(out);
        assert_eq!(id, maps().play_c2s(ProtocolVersion::V26_4, PlayServerbound::PlayerAction).unwrap());
        let mut r = body.as_slice();
        let decoded = NativePlayerAction::decode(&mut r).expect("backend must decode the dig");
        assert_eq!(decoded.action, want_778, "769 status {status_769}");
        assert_eq!(decoded.pos, pos);
        assert_eq!(decoded.direction, 1);
        assert_eq!(decoded.sequence, 7);
        assert!(r.is_empty(), "no trailing bytes for the backend decoder");
    }
}

/// While mining, the 769 client's periodic arm swings must not become
/// backend Punch packets (they would reset attack strength); a lone
/// swing outside mining still forwards as Punch (axe/attack animation).
#[test]
fn mining_swings_are_suppressed_but_plain_swing_forwards() {
    let mut sess = session();
    let pos = BlockPos::new(0, 64, 0);
    let dig = |sess: &mut ViaSession, status: i32| {
        let mut body = Vec::new();
        write_varint(&mut body, status);
        pos.encode(&mut body);
        body.push(1);
        write_varint(&mut body, 1);
        sess.translate_serverbound(Phase::Play, ID_BLOCK_DIG_769, &body)
            .unwrap()
    };
    let swing = |sess: &mut ViaSession| {
        let mut body = Vec::new();
        write_varint(&mut body, 0); // main hand
        sess.translate_serverbound(Phase::Play, ID_ARM_ANIMATION_769, &body)
            .unwrap()
    };

    dig(&mut sess, 0); // START
    assert!(swing(&mut sess).is_empty(), "companion swing after START is suppressed");
    assert!(swing(&mut sess).is_empty(), "periodic mining swing is suppressed");
    dig(&mut sess, 2); // STOP (769 ordinal)
    assert!(swing(&mut sess).is_empty(), "companion swing after STOP is suppressed");

    let mut control = session();
    let forwarded = swing(&mut control);
    let (id, body) = one(forwarded);
    assert_eq!(id, maps().play_c2s(ProtocolVersion::V26_4, PlayServerbound::Punch).unwrap());
    assert!(body.is_empty(), "Punch carries no body");
}

/// The dig-progress world events (2019 particles, 2020 particles+sound)
/// the backend broadcasts every tick while a block is mined, plus the
/// 2001 break event with its block-state data, must decode field-exact
/// on a 769 client.
#[test]
fn dig_level_events_decode_on_769() {
    let mut sess = session();
    for (event, data) in [(2019i32, 1i32), (2020, 1)] {
        let mut body = Vec::new();
        event.encode(&mut body);
        0i64.encode(&mut body); // packed BlockPos(0,64,0) is irrelevant; bytes pass through
        data.encode(&mut body);
        body.push(0); // global
        let (id, body) = one(to_client(&mut sess, PlayClientbound::LevelEvent, &body));
        assert_eq!(id, ID_LEVEL_EVENT_769);
        let mut r = body.as_slice();
        assert_eq!(read_i32(&mut r).unwrap(), event);
        assert_eq!(read_i64(&mut r).unwrap(), 0);
        assert_eq!(read_i32(&mut r).unwrap(), data, "face ordinal survives");
        assert_eq!(read_u8(&mut r).unwrap(), 0);
        assert!(r.is_empty());
    }

    // Mining result: 2001 carries the broken block's state id; it must be
    // remapped into the 769 block-state space, not echoed from 778.
    let state_778 = 1i32; // stone default state in both registries' early entries
    let mut body = Vec::new();
    2001i32.encode(&mut body);
    0i64.encode(&mut body);
    state_778.encode(&mut body);
    body.push(0);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::LevelEvent, &body));
    assert_eq!(id, ID_LEVEL_EVENT_769);
    let mut r = body.as_slice();
    assert_eq!(read_i32(&mut r).unwrap(), 2001);
    let _ = read_i64(&mut r).unwrap();
    let mapped = read_i32(&mut r).unwrap();
    assert_eq!(
        mapped,
        maps().map_block_state(ProtocolVersion::V26_4, ProtocolVersion::V1_21_4, state_778)
    );
    assert!(r.len() == 1 && r[0] == 0, "global byte only remains");
}

/// Block destruction stages (including the -1 clear sentinel as 0xFF),
/// block updates, block events and the digging ack must all decode on 769.
#[test]
fn dig_block_packets_decode_on_769() {
    let mut sess = session();

    for progress in [0u8, 3, 255] {
        let mut body = Vec::new();
        write_varint(&mut body, 42);
        0i64.encode(&mut body);
        body.push(progress);
        let (id, body) = one(to_client(&mut sess, PlayClientbound::BlockDestruction, &body));
        assert_eq!(id, ID_BLOCK_DESTRUCTION_769);
        let mut r = body.as_slice();
        assert_eq!(read_varint(&mut r).unwrap(), 42);
        assert_eq!(read_i64(&mut r).unwrap(), 0);
        assert_eq!(read_u8(&mut r).unwrap(), progress);
        assert!(r.is_empty());
    }

    // Block update to air after the break.
    let mut body = Vec::new();
    0i64.encode(&mut body);
    write_varint(&mut body, 0);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::BlockUpdate, &body));
    assert_eq!(id, ID_BLOCK_UPDATE_769);
    let mut r = body.as_slice();
    assert_eq!(read_i64(&mut r).unwrap(), 0);
    assert_eq!(read_varint(&mut r).unwrap(), 0);
    assert!(r.is_empty());

    // Block ack for the dig sequence.
    let mut body = Vec::new();
    write_varint(&mut body, 7);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::BlockChangedAck, &body));
    assert_eq!(id, ID_BLOCK_CHANGED_ACK_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 7);
    assert!(r.is_empty());

    // Block event carrying a (remapped) block registry id.
    let stone_778 = maps()
        .registry_id_by_name(RegistryKind::Block, ProtocolVersion::V26_4, "minecraft:stone")
        .unwrap();
    let mut body = Vec::new();
    0i64.encode(&mut body);
    body.push(1);
    body.push(2);
    write_varint(&mut body, stone_778);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::BlockEvent, &body));
    assert_eq!(id, ID_BLOCK_EVENT_769);
    let mut r = body.as_slice();
    assert_eq!(read_i64(&mut r).unwrap(), 0);
    assert_eq!(read_u8(&mut r).unwrap(), 1);
    assert_eq!(read_u8(&mut r).unwrap(), 2);
    let out_block = read_varint(&mut r).unwrap();
    assert_eq!(
        maps().registry_name(RegistryKind::Block, ProtocolVersion::V1_21_4, out_block),
        Some("minecraft:stone")
    );
    assert!(r.is_empty());
}

fn sound_body_778() -> Vec<u8> {
    let m = maps();
    let sound_778 = m
        .registry_id_by_name(RegistryKind::SoundEvent, ProtocolVersion::V26_4, "minecraft:block.stone.break")
        .unwrap();
    let mut body = Vec::new();
    write_varint(&mut body, sound_778 + 1); // holder: id + 1
    body
}

#[test]
fn dig_sounds_decode_on_769() {
    let mut sess = session();
    let m = maps();

    // Positional sound (block break heard by nearby players).
    let mut body = sound_body_778();
    write_varint(&mut body, 4); // category: blocks
    8i32.encode(&mut body);
    512i32.encode(&mut body);
    8i32.encode(&mut body);
    1.0f32.encode(&mut body);
    1.25f32.encode(&mut body);
    99i64.encode(&mut body); // seed
    let (id, body) = one(to_client(&mut sess, PlayClientbound::Sound, &body));
    assert_eq!(id, ID_SOUND_769);
    let mut r = body.as_slice();
    let holder = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::SoundEvent, ProtocolVersion::V1_21_4, holder - 1),
        Some("minecraft:block.stone.break")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 4);
    assert_eq!(read_i32(&mut r).unwrap(), 8);
    assert_eq!(read_i32(&mut r).unwrap(), 512);
    assert_eq!(read_i32(&mut r).unwrap(), 8);
    assert_eq!(read_f32(&mut r).unwrap(), 1.0);
    assert_eq!(read_f32(&mut r).unwrap(), 1.25);
    assert_eq!(read_i64(&mut r).unwrap(), 99);
    assert!(r.is_empty());

    // Entity sound (item pickup / tool break heard on the entity).
    let mut body = sound_body_778();
    write_varint(&mut body, 5); // category: hostile
    write_varint(&mut body, 42); // entity
    0.5f32.encode(&mut body);
    2.0f32.encode(&mut body);
    (-7i64).encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SoundEntity, &body));
    assert_eq!(id, ID_SOUND_ENTITY_769);
    let mut r = body.as_slice();
    let holder = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::SoundEvent, ProtocolVersion::V1_21_4, holder - 1),
        Some("minecraft:block.stone.break")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 5);
    assert_eq!(read_varint(&mut r).unwrap(), 42);
    assert_eq!(read_f32(&mut r).unwrap(), 0.5);
    assert_eq!(read_f32(&mut r).unwrap(), 2.0);
    assert_eq!(read_i64(&mut r).unwrap(), -7);
    assert!(r.is_empty());
}

/// The 26.3-fronted particle layout (particle first, split speeds,
/// VarInt count, randomization) must come out in the 769 layout
/// (particle last, single speed float, i32 count) with a remapped
/// block-state extra — this is the block-break particle a 769 client
/// spawns for every mined block.
#[test]
fn dig_particles_decode_on_769() {
    let mut sess = session();
    let m = maps();
    let block_particle_778 = m
        .registry_id_by_name(RegistryKind::ParticleType, ProtocolVersion::V26_4, "minecraft:block")
        .unwrap();
    let mut body = Vec::new();
    write_varint(&mut body, block_particle_778);
    write_varint(&mut body, 1); // block-state extra (stone)
    write_bool(&mut body, false);
    write_bool(&mut body, true);
    1.5f64.encode(&mut body);
    64.5f64.encode(&mut body);
    (-2.5f64).encode(&mut body);
    0.25f32.encode(&mut body);
    0.5f32.encode(&mut body);
    0.75f32.encode(&mut body);
    0.1f32.encode(&mut body);
    0.2f32.encode(&mut body);
    0.3f32.encode(&mut body);
    write_varint(&mut body, 20); // count (VarInt in 26.3+)
    write_varint(&mut body, 0); // randomization

    let (id, body) = one(to_client(&mut sess, PlayClientbound::LevelParticles, &body));
    assert_eq!(id, ID_LEVEL_PARTICLES_769);
    let mut r = body.as_slice();
    assert!(!read_bool(&mut r).unwrap());
    assert!(read_bool(&mut r).unwrap(), "always-show survives");
    assert_eq!(read_f64(&mut r).unwrap(), 1.5);
    assert_eq!(read_f64(&mut r).unwrap(), 64.5);
    assert_eq!(read_f64(&mut r).unwrap(), -2.5);
    assert_eq!(read_f32(&mut r).unwrap(), 0.25);
    assert_eq!(read_f32(&mut r).unwrap(), 0.5);
    assert_eq!(read_f32(&mut r).unwrap(), 0.75);
    assert!((read_f32(&mut r).unwrap() - 0.3).abs() < 1e-6, "speed collapses to max axis");
    assert_eq!(read_i32(&mut r).unwrap(), 20, "769 count is a plain i32");
    let particle = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::ParticleType, ProtocolVersion::V1_21_4, particle),
        Some("minecraft:block")
    );
    let state = read_varint(&mut r).unwrap();
    assert_eq!(state, m.map_block_state(ProtocolVersion::V26_4, ProtocolVersion::V1_21_4, 1));
    assert!(r.is_empty(), "no 26.3 randomization tail may leak into 769");
}

/// Tool durability: the damaged-pickaxe slot update after each mined
/// block, the empty-slot sync when a tool breaks, held-slot and
/// player-inventory syncs, and stats — all must decode on 769.
#[test]
fn dig_item_changes_decode_on_769() {
    let mut sess = session();
    let m = maps();
    let pickaxe_778 = m
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_4, "minecraft:stone_pickaxe")
        .unwrap();
    let damage_778 = m
        .registry_id_by_name(RegistryKind::DataComponentType, ProtocolVersion::V26_4, "minecraft:damage")
        .unwrap();

    // Damaged pickaxe in the hotbar (container 0, slot 36).
    let mut body = Vec::new();
    write_varint(&mut body, 0); // container id (VarInt since 1.21.2)
    write_varint(&mut body, 3); // state id
    36i16.encode(&mut body);
    write_varint(&mut body, 1); // count
    write_varint(&mut body, pickaxe_778);
    write_varint(&mut body, 1); // added components
    write_varint(&mut body, 0); // removed components
    write_varint(&mut body, damage_778);
    write_varint(&mut body, 7); // damage value
    let (id, body) = one(to_client(&mut sess, PlayClientbound::ContainerSetSlot, &body));
    assert_eq!(id, ID_CONTAINER_SET_SLOT_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 0);
    assert_eq!(read_varint(&mut r).unwrap(), 3);
    assert_eq!(read_i16(&mut r).unwrap(), 36);
    assert_eq!(read_varint(&mut r).unwrap(), 1);
    let item = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, item),
        Some("minecraft:stone_pickaxe")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 1, "one added component");
    assert_eq!(read_varint(&mut r).unwrap(), 0, "none removed");
    let comp = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::DataComponentType, ProtocolVersion::V1_21_4, comp),
        Some("minecraft:damage")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 7);
    assert!(r.is_empty());

    // Empty slot sync (tool broke / empty hand).
    let mut body = Vec::new();
    write_varint(&mut body, 0);
    write_varint(&mut body, 4);
    36i16.encode(&mut body);
    write_varint(&mut body, 0); // empty stack: lone count 0
    let (id, body) = one(to_client(&mut sess, PlayClientbound::ContainerSetSlot, &body));
    assert_eq!(id, ID_CONTAINER_SET_SLOT_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 0);
    assert_eq!(read_varint(&mut r).unwrap(), 4);
    assert_eq!(read_i16(&mut r).unwrap(), 36);
    assert_eq!(read_varint(&mut r).unwrap(), 0);
    assert!(r.is_empty());

    // Held-slot sync (VarInt on 769).
    let mut body = Vec::new();
    write_varint(&mut body, 3);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SetHeldSlot, &body));
    assert_eq!(id, ID_SET_HELD_SLOT_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 3);
    assert!(r.is_empty());

    // Player-inventory sync (the dropped block landing in slot 36).
    let cobble_778 = m
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_4, "minecraft:cobblestone")
        .unwrap();
    let mut body = Vec::new();
    write_varint(&mut body, 36); // inventory slot
    write_varint(&mut body, 1);
    write_varint(&mut body, cobble_778);
    write_varint(&mut body, 0);
    write_varint(&mut body, 0);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SetPlayerInventory, &body));
    assert_eq!(id, ID_SET_PLAYER_INVENTORY_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 36);
    assert_eq!(read_varint(&mut r).unwrap(), 1);
    let item = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, item),
        Some("minecraft:cobblestone")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 0, "no added components");
    assert_eq!(read_varint(&mut r).unwrap(), 0, "no removed components");
    assert!(r.is_empty());
}

/// Swing animation broadcast, tool-break entity event, pickup, stats
/// and system chat on the dig path must decode on 769.
#[test]
fn dig_animation_and_misc_packets_decode_on_769() {
    let mut sess = session();
    let m = maps();

    // 26.3 SwingAnimation (backend swing broadcast) -> 769 Animate act 0.
    let mut body = Vec::new();
    write_varint(&mut body, 42);
    write_varint(&mut body, 0); // main hand
    write_varint(&mut body, 1); // animation
    write_varint(&mut body, 6); // duration
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SwingAnimation, &body));
    assert_eq!(id, ID_ANIMATION_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 42);
    assert_eq!(read_u8(&mut r).unwrap(), 0, "SWING_MAIN_HAND");
    assert!(r.is_empty());

    // Equipment-break entity event (47 = MAINHAND_BREAK) -> 769 entity
    // status. It must arrive (or be dropped), never as a foreign packet.
    let mut body = Vec::new();
    42i32.encode(&mut body);
    body.push(47);
    let out = to_client(&mut sess, PlayClientbound::EntityEvent, &body);
    assert_eq!(out.len(), 1, "tool-break event must be delivered as entity status: {out:?}");
    let (id, body) = one(out);
    assert_eq!(id, ID_ENTITY_STATUS_769);
    let mut r = body.as_slice();
    assert_eq!(read_i32(&mut r).unwrap(), 42);
    assert_eq!(read_u8(&mut r).unwrap(), 47);
    assert!(r.is_empty());

    // Take-item-entity (drop pickup).
    let mut body = Vec::new();
    write_varint(&mut body, 99);
    write_varint(&mut body, 42);
    write_varint(&mut body, 1);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::TakeItemEntity, &body));
    assert_eq!(id, ID_TAKE_ITEM_ENTITY_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 99);
    assert_eq!(read_varint(&mut r).unwrap(), 42);
    assert_eq!(read_varint(&mut r).unwrap(), 1);
    assert!(r.is_empty());

    // Award stats for the mined block + broken tool.
    let stone_block_778 = m
        .registry_id_by_name(RegistryKind::Block, ProtocolVersion::V26_4, "minecraft:stone")
        .unwrap();
    let pickaxe_778 = m
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_4, "minecraft:stone_pickaxe")
        .unwrap();
    let mut body = Vec::new();
    write_varint(&mut body, 2);
    write_varint(&mut body, 0); // category: mined
    write_varint(&mut body, stone_block_778);
    write_varint(&mut body, 1);
    write_varint(&mut body, 3); // category: broken (item)
    write_varint(&mut body, pickaxe_778);
    write_varint(&mut body, 1);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::AwardStats, &body));
    assert_eq!(id, ID_STATISTICS_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!(read_varint(&mut r).unwrap(), 0);
    let stat_block = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::Block, ProtocolVersion::V1_21_4, stat_block),
        Some("minecraft:stone")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 1);
    assert_eq!(read_varint(&mut r).unwrap(), 3);
    let stat_item = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, stat_item),
        Some("minecraft:stone_pickaxe")
    );
    assert_eq!(read_varint(&mut r).unwrap(), 1);
    assert!(r.is_empty());

    // System chat (plugin/debug line on the dig path).
    let mut root = Compound::new();
    root.put_str("text", "mined");
    let mut body = Vec::new();
    write_nbt(&mut body, &Tag::Compound(root));
    write_bool(&mut body, false);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SystemChat, &body));
    assert_eq!(id, ID_SYSTEM_CHAT_769);
    let mut r = body.as_slice();
    let tag = read_text_ver(&mut r, ProtocolVersion::V1_21_4).unwrap();
    let text = match &tag {
        Tag::Compound(c) => c.get_str("text").unwrap_or("").to_owned(),
        Tag::String(s) => s.clone(),
        other => panic!("unexpected chat tag {other:?}"),
    };
    assert_eq!(text, "mined");
    assert!(!read_bool(&mut r).unwrap());
    assert!(r.is_empty());
}

/// A plain 778 stack with an empty component patch, for the drop spawns
/// and the full-inventory resync below.
fn slot_778(m: &ViaMappings, item_name: &str, count: i32) -> Slot {
    let id = m
        .registry_id_by_name(RegistryKind::Item, ProtocolVersion::V26_4, item_name)
        .unwrap();
    Slot(Some(ItemStack {
        item: Item(id as u16),
        count,
        patch: DataComponentPatch::EMPTY,
    }))
}

/// Decode one 769 `Slot` by the Prismarine layout (VarInt count; when
/// non-zero: VarInt item id, VarInt added-component count, VarInt
/// removed-component count, then the component pairs and removed ids).
/// The inputs here carry empty patches, so both counts must come out 0.
/// Returns `(count, item_id)`.
fn read_slot_769(r: &mut &[u8]) -> Option<(i32, i32)> {
    let count = read_varint(r).unwrap();
    if count == 0 {
        return None;
    }
    let item = read_varint(r).unwrap();
    assert_eq!(read_varint(r).unwrap(), 0, "no added components in an empty patch");
    assert_eq!(read_varint(r).unwrap(), 0, "no removed components in an empty patch");
    Some((count, item))
}

/// Mining completion, first half: the broken block's item entity and XP
/// orb spawn on the 778 backend, and the item entity then receives its
/// stack as `SetEntityData` index 8. On 769 the item spawn is a plain
/// `spawn_entity` (pitch/yaw/head i8s, object data, vec3i16 velocity)
/// and the orb is the dedicated `spawn_entity_experience_orb`
/// (entity id, xyz, i16 count) — never a generic `AddEntity`.
#[test]
fn mined_drops_spawn_and_item_metadata_decode_on_769() {
    let mut sess = session();
    let m = maps();
    let item_et_778 = m
        .registry_id_by_name(RegistryKind::EntityType, ProtocolVersion::V26_4, "minecraft:item")
        .unwrap();
    let orb_et_778 = m
        .registry_id_by_name(
            RegistryKind::EntityType,
            ProtocolVersion::V26_4,
            "minecraft:experience_orb",
        )
        .unwrap();

    // Dropped cobblestone: 778 AddEntity carries LpVec3 movement before
    // the packed rotations; 769 carries i8 pitch/yaw/headPitch, object
    // data, then vec3i16 velocity (1/8000 block per tick).
    let item_uuid = Uuid::from_u128(0x00112233445566778899aabbccddeeff);
    let mut body = Vec::new();
    NativeAddEntity {
        id: 101,
        uuid: item_uuid,
        entity_type: item_et_778,
        x: 1.5,
        y: 64.5,
        z: -2.5,
        movement: Vec3::new(0.25, 0.5, -0.125),
        x_rot: Angle(10),
        y_rot: Angle(20),
        y_head_rot: Angle(30),
        data: 0,
    }
    .encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::AddEntity, &body));
    assert_eq!(id, ID_ADD_ENTITY_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 101);
    assert_eq!(read_uuid(&mut r).unwrap(), item_uuid);
    let et = read_varint(&mut r).unwrap();
    assert_eq!(
        m.registry_name(RegistryKind::EntityType, ProtocolVersion::V1_21_4, et),
        Some("minecraft:item")
    );
    assert_eq!(read_f64(&mut r).unwrap(), 1.5);
    assert_eq!(read_f64(&mut r).unwrap(), 64.5);
    assert_eq!(read_f64(&mut r).unwrap(), -2.5);
    assert_eq!(read_i8(&mut r).unwrap(), 10, "pitch (x_rot)");
    assert_eq!(read_i8(&mut r).unwrap(), 20, "yaw (y_rot)");
    assert_eq!(read_i8(&mut r).unwrap(), 30, "headPitch (y_head_rot)");
    assert_eq!(read_varint(&mut r).unwrap(), 0, "object data is unused for items");
    for want in [0.25, 0.5, -0.125] {
        let v = read_i16(&mut r).unwrap() as f64 / 8000.0;
        assert!((v - want).abs() < 0.001, "LpVec3 velocity {v} vs {want}");
    }
    assert!(r.is_empty());

    // XP orb: 778 is AddEntity(experience_orb) with the orb value in the
    // data field; 769 must receive it as spawn_entity_experience_orb
    // with the value as a plain i16 count.
    let mut body = Vec::new();
    NativeAddEntity {
        id: 102,
        uuid: Uuid::from_u128(0xffeeddccbbaa99887766554433221100),
        entity_type: orb_et_778,
        x: 1.5,
        y: 64.5,
        z: -2.5,
        movement: Vec3::new(0.0, 0.0, 0.0),
        x_rot: Angle(0),
        y_rot: Angle(0),
        y_head_rot: Angle(0),
        data: 5,
    }
    .encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::AddEntity, &body));
    assert_eq!(id, ID_ADD_EXPERIENCE_ORB_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 102);
    assert_eq!(read_f64(&mut r).unwrap(), 1.5);
    assert_eq!(read_f64(&mut r).unwrap(), 64.5);
    assert_eq!(read_f64(&mut r).unwrap(), -2.5);
    assert_eq!(read_i16(&mut r).unwrap(), 5, "orb value is the i16 count on 769");
    assert!(r.is_empty());

    // The dropped stack itself: SetEntityData index 8 (the item slot) with
    // serializer 7 (item_stack in the 769 entityMetadataEntry mapper) and
    // a 769 Slot value, terminated by 0xFF.
    let mut body = Vec::new();
    NativeSetEntityData {
        id: 101,
        items: vec![EntityDataItem::new(
            8,
            EntityDataValue::ItemStack(slot_778(m, "minecraft:cobblestone", 1)),
        )],
    }
    .encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SetEntityData, &body));
    assert_eq!(id, ID_SET_ENTITY_DATA_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 101);
    assert_eq!(read_u8(&mut r).unwrap(), 8, "Item.DATA_ITEM slot index");
    assert_eq!(read_varint(&mut r).unwrap(), 7, "769 item_stack serializer id");
    let (count, item) = read_slot_769(&mut r).expect("non-empty dropped stack");
    assert_eq!(count, 1);
    assert_eq!(
        m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, item),
        Some("minecraft:cobblestone")
    );
    assert_eq!(read_u8(&mut r).unwrap(), 0xFF, "metadata terminator");
    assert!(r.is_empty());
}

/// Mining completion, second half: walking over the drop picks it up —
/// the item and orb entities are removed (`entity_destroy`: VarInt count
/// + VarInt ids) and the client gets a full `window_items` resync
/// (window 0, state id, all 46 player slots, carried item last).
#[test]
fn pickup_removal_and_full_container_decode_on_769() {
    let mut sess = session();
    let m = maps();

    let mut body = Vec::new();
    NativeRemoveEntities {
        entity_ids: vec![101, 102],
    }
    .encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::RemoveEntities, &body));
    assert_eq!(id, ID_REMOVE_ENTITIES_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 2);
    assert_eq!(read_varint(&mut r).unwrap(), 101);
    assert_eq!(read_varint(&mut r).unwrap(), 102);
    assert!(r.is_empty());

    // Full player-inventory resync after the pickup: slot 36 is hotbar
    // slot 0 (the cobblestone just picked up), slot 45 is the offhand.
    let mut items: Vec<Slot> = vec![Slot::default(); 46];
    items[36] = slot_778(m, "minecraft:cobblestone", 1);
    items[37] = slot_778(m, "minecraft:stone_pickaxe", 1);
    items[45] = slot_778(m, "minecraft:torch", 16);
    let mut body = Vec::new();
    NativeContainerSetContent {
        container_id: 0,
        state_id: 9,
        items,
        carried: Slot::default(),
    }
    .encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::ContainerSetContent, &body));
    assert_eq!(id, ID_CONTAINER_SET_CONTENT_769);
    let mut r = body.as_slice();
    assert_eq!(read_varint(&mut r).unwrap(), 0, "player inventory window");
    assert_eq!(read_varint(&mut r).unwrap(), 9, "state id survives");
    assert_eq!(read_varint(&mut r).unwrap(), 46, "all 46 player slots");
    for slot in 0..46i32 {
        let got = read_slot_769(&mut r);
        match slot {
            36 => {
                let (count, item) = got.expect("hotbar slot 0 holds the pickup");
                assert_eq!(count, 1);
                assert_eq!(
                    m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, item),
                    Some("minecraft:cobblestone")
                );
            }
            37 => {
                let (count, item) = got.expect("slot after the pickup stays aligned");
                assert_eq!(count, 1);
                assert_eq!(
                    m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, item),
                    Some("minecraft:stone_pickaxe")
                );
            }
            45 => {
                let (count, item) = got.expect("offhand slot 45");
                assert_eq!(count, 16);
                assert_eq!(
                    m.registry_name(RegistryKind::Item, ProtocolVersion::V1_21_4, item),
                    Some("minecraft:torch")
                );
            }
            other => assert!(got.is_none(), "slot {other} is empty"),
        }
    }
    assert!(read_slot_769(&mut r).is_none(), "carried item is empty");
    assert!(r.is_empty());
}

/// The mined cell becoming air, batched with its stone neighbour in one
/// section update: `multi_block_change` carries the section position as
/// a 22/22/20-bit packed long (x, z, y) and one VarLong record per cell
/// (`stateId << 12 | (localX << 8 | localZ << 4 | localY)`), with each
/// state remapped into the 769 block-state space.
#[test]
fn section_blocks_update_two_cells_decode_on_769() {
    let mut sess = session();
    let m = maps();

    // Mined cell (-13, 64, -7) -> air; neighbour (-12, 64, -7) stays
    // stone (default state 1, the early-registry entry both versions
    // use). Section (-1, 4, -1); in-section locals (3, 0, 9) and (4, 0, 9).
    let stone_state_778 = 1u16;
    let mut body = Vec::new();
    NativeSectionBlocksUpdate {
        section_x: -1,
        section_y: 4,
        section_z: -1,
        changes: vec![
            SectionBlockChange {
                packed_pos: (3 << 8) | (9 << 4),
                state: BlockState(0),
            },
            SectionBlockChange {
                packed_pos: (4 << 8) | (9 << 4),
                state: BlockState(stone_state_778),
            },
        ],
    }
    .encode(&mut body);
    let (id, body) = one(to_client(&mut sess, PlayClientbound::SectionBlocksUpdate, &body));
    assert_eq!(id, ID_SECTION_BLOCKS_UPDATE_769);

    let mut r = body.as_slice();
    let packed = read_i64(&mut r).unwrap();
    // Independent unpack of the 769 bitfield: x (22 bits) | z (22) | y (20).
    assert_eq!((packed >> 42) as i32, -1, "section x sign-extends from 22 bits");
    assert_eq!(((packed << 22) >> 42) as i32, -1, "section z sign-extends from 22 bits");
    assert_eq!(((packed << 44) >> 44) as i32, 4, "section y sign-extends from 20 bits");
    assert_eq!(read_varint(&mut r).unwrap(), 2, "both cells in one section packet");

    let rec = read_varlong(&mut r).unwrap();
    let local = rec & 0xFFF;
    assert_eq!((local >> 8) as i32, 3, "mined cell local x");
    assert_eq!(((local >> 4) & 0xF) as i32, 9, "mined cell local z");
    assert_eq!(local as i32 & 0xF, 0, "mined cell local y");
    assert_eq!((rec >> 12) as i32, 0, "mined cell is air");

    let rec = read_varlong(&mut r).unwrap();
    let local = rec & 0xFFF;
    assert_eq!((local >> 8) as i32, 4, "neighbour local x");
    assert_eq!(((local >> 4) & 0xF) as i32, 9, "neighbour local z");
    assert_eq!(local as i32 & 0xF, 0, "neighbour local y");
    assert_eq!(
        (rec >> 12) as i32,
        m.map_block_state(
            ProtocolVersion::V26_4,
            ProtocolVersion::V1_21_4,
            stone_state_778 as i32
        ),
        "neighbour stone state remapped per-cell, not echoed from 778"
    );
    assert!(r.is_empty());
}
