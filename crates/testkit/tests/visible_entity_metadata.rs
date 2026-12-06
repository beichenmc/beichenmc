//! Client-visible state of the non-mob decorations and vehicles our server used to
//! leave at the serializer default: the armor stand's six `Rotations` poses
//! (`ArmorStand`), the TNT minecart's shared `AbstractMinecart`
//! slots (`VehicleEntity`, `AbstractMinecart`) and the area
//! effect cloud's `DATA_WAITING` (`AreaEffectCloud`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "EntityMeta";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .or_else(|| {
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| e.kind.type_name() == kind && !e.removed)
        })
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} (tag {tag:?}) missing"))
}

/// The values of metadata `index` in every `set_entity_data` this client got for `eid`, in order.
fn received(c: &FakeClient, eid: i32, index: u8) -> Vec<EntityDataValue> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .collect()
}

fn rotations(c: &FakeClient, eid: i32, index: u8) -> Option<(f32, f32, f32)> {
    received(c, eid, index).into_iter().rev().find_map(|value| match value {
        EntityDataValue::Rotations(x, y, z) => Some((x, y, z)),
        _ => None,
    })
}

/// `ArmorStand` syncs six `Rotations` slots — `DATA_HEAD_POSE` 16, `DATA_BODY_POSE` 17,
/// `DATA_LEFT_ARM_POSE` 18, `DATA_RIGHT_ARM_POSE` 19, `DATA_LEFT_LEG_POSE` 20,
/// `DATA_RIGHT_LEG_POSE` 21 (`ArmorStand`) — and `readAdditionalSaveData`
/// restores them from the NBT `Pose` compound (codec). A stand
/// summoned with poses used to draw `ArmorStandPose.DEFAULT` on every client.
#[test]
fn armor_stand_nbt_pose_reaches_the_client() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd(
        "summon minecraft:armor_stand 2.5 201.0 0.5 {Tags:[\"t\"],Pose:{Head:[10.0f,0.0f,0.0f],LeftArm:[-90.0f,0.0f,0.0f]}}",
    );
    assert!(out.contains("Summoned"), "stand summon: {out}");
    let stand = find(&srv, "minecraft:armor_stand", "t");
    c.sync(&mut srv, 4);

    // Pairing is `SynchedEntityData.getNonDefaultValues()` (`ServerEntity`):
    // only the two poses the NBT moved off `ArmorStandPose.DEFAULT`
    // (`ArmorStand`) leave the server. The four still at their
    // registered default are the client's own `DEFAULT_*_POSE` — vanilla sends
    // no slot for them.
    assert_eq!(rotations(&c, stand, 16), Some((10.0, 0.0, 0.0)), "Head from NBT `Pose`");
    assert_eq!(rotations(&c, stand, 18), Some((-90.0, 0.0, 0.0)), "LeftArm from NBT `Pose`");
    for index in [17u8, 19, 20, 21] {
        assert_eq!(rotations(&c, stand, index), None, "index {index} keeps its registered default");
    }
}

/// `/data merge entity` runs `Entity.load` on the live entity (`EntityDataAccessor.setData`,
/// `EntityDataAccessor`), and vanilla's setters dirty the slots they change
/// (`SynchedEntityData.assignValues`, `SynchedEntityData`). A merge on a stand's
/// `Pose` must therefore reach the client without a re-pair.
#[test]
fn data_merge_pushes_the_armor_stand_pose() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:armor_stand 2.5 201.0 0.5 {Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "stand summon: {out}");
    let stand = find(&srv, "minecraft:armor_stand", "t");
    c.sync(&mut srv, 4);
    assert_eq!(rotations(&c, stand, 16), None, "the default head pose is no pairing slot");

    let out = srv.cmd("data merge entity @e[tag=t,limit=1] {Pose:{Head:[-45.0f,0.0f,0.0f]}}");
    assert!(!out.contains("Entity is not"), "merge output: {out}");
    c.sync(&mut srv, 4);
    assert_eq!(
        rotations(&c, stand, 16),
        Some((-45.0, 0.0, 0.0)),
        "the merged `Pose` reaches the client"
    );
}

/// `MinecartTNT` is an `AbstractMinecart`, so a client reads its hurt/shake triple
/// (`VehicleEntity`) and its display block/offset
/// (`AbstractMinecart`) out of slots 8-12. The TNT cart used to emit
/// none of them.
#[test]
fn tnt_minecart_sends_its_shared_cart_state() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd(
        "summon minecraft:tnt_minecart 2.5 201.0 0.5 {Tags:[\"t\"],DisplayState:{Name:\"minecraft:stone\"}}",
    );
    assert!(out.contains("Summoned"), "cart summon: {out}");
    let cart = find(&srv, "minecraft:tnt_minecart", "t");
    c.sync(&mut srv, 4);

    let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
    // Pairing sends only what `defineSynchedData` did not register
    // (`ServerEntity`): the NBT `DisplayState` (11) is the cart's
    // one off-default slot. Hurt 0, hurt direction 1, damage 0.0
    // (`VehicleEntity`) and the TNT cart's display offset 6
    // (`AbstractMinecart`) are the client's own defaults.
    assert_eq!(
        received(&c, cart, 11).last(),
        Some(&EntityDataValue::OptionalBlockState(Some(stone))),
        "DisplayState from NBT (`AbstractMinecart`)"
    );
    for (index, what) in [(8u8, "DATA_ID_HURT 0"), (9, "DATA_ID_HURTDIR 1"), (10, "DATA_ID_DAMAGE 0.0"), (12, "display offset 6")] {
        assert!(received(&c, cart, index).is_empty(), "{what} is a registered default, no pairing slot");
    }

    // `VehicleEntity.hurtServer` (`VehicleEntity`): shake 10 ticks, flip the direction.
    beichen_server::gameplay::vehicle::minecart::hurt_minecart(&mut srv.server, cart, 5.0, false, None);
    c.sync(&mut srv, 4);
    assert_eq!(received(&c, cart, 8).last(), Some(&EntityDataValue::Int(10)), "the shake reaches the client");
    assert_eq!(received(&c, cart, 9).last(), Some(&EntityDataValue::Int(-1)), "the hurt direction flips");
}

/// `AreaEffectCloud.serverTick` stores `tickCount < waitTime` in `DATA_WAITING` (9) whenever it
/// differs (`AreaEffectCloud`), and the client renders a waiting cloud's particles
/// without velocity. The slot was emitted as a constant `false`.
#[test]
fn area_effect_cloud_waiting_flag_reaches_the_client() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:area_effect_cloud 2.5 201.0 0.5 {Tags:[\"t\"],WaitTime:40,Duration:-1}");
    assert!(out.contains("Summoned"), "cloud summon: {out}");
    let cloud = find(&srv, "minecraft:area_effect_cloud", "t");
    srv.tick_n(3);
    c.sync(&mut srv, 4);
    assert_eq!(
        received(&c, cloud, 9).last(),
        Some(&EntityDataValue::Boolean(true)),
        "the cloud waits while `tickCount < waitTime`"
    );

    srv.tick_n(45);
    c.sync(&mut srv, 4);
    assert_eq!(
        received(&c, cloud, 9).last(),
        Some(&EntityDataValue::Boolean(false)),
        "past `waitTime` the flag clears (`AreaEffectCloud`)"
    );
}
