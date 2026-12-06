//! Hanging break paths: an explosion, a melee hit and a push break a frame
//! or painting and drop its item (`BlockAttachedEntity.hurtServer`
//! `BlockAttachedEntity`, `BlockAttachedEntity.push`,
//! `ItemFrame.hurtServer` `ItemFrame`, `Painting.dropItem`
//! `Painting`). A creative causer gets no item back.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{entities, hanging};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_rules::explosion::BlockInteraction;

const N: &str = "BreakBot";
/// Clicked face `Direction.SOUTH`: the hanging sits on the z=5 wall, facing +z.
const SOUTH: u8 = 3;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn frame_eids(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::ItemFrame { .. }))
        .map(|e| e.eid)
        .collect()
}

fn painting_eids(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Painting { .. }))
        .map(|e| e.eid)
        .collect()
}

/// Live item entities whose stack is `item`.
fn dropped(srv: &TestServer, item: &str) -> usize {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .count()
}

/// Hang an empty frame on the z=5 stone wall at block column `x`.
fn place_frame(srv: &mut TestServer, c: &mut FakeClient, x: i32) {
    srv.give(N, "item_frame", 1);
    c.hold(srv, "item_frame");
    c.sync(srv, 2);
    c.place(srv, BlockPos::new(x, 202, 5), SOUTH);
    c.sync(srv, 2);
}

/// Hang the largest painting on the z=5 wall; returns its eid.
fn place_painting(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    srv.cmd("fill 1 201 5 15 208 5 minecraft:stone");
    srv.tick_n(2);
    srv.give(N, "painting", 1);
    c.hold(srv, "painting");
    c.sync(srv, 2);
    c.place(srv, BlockPos::new(8, 204, 5), SOUTH);
    srv.tick_until("painting spawned", 40, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(e.data, EntData::Painting { .. }))
    });
    painting_eids(srv)[0]
}

/// An explosion skips the framed-item drop (`ItemFrame` via
/// `shouldDamageDropItem`) and falls through to
/// `BlockAttachedEntity.hurtServer`: the empty frame breaks and drops its item.
#[test]
fn explosion_breaks_empty_frame_and_drops_the_frame_item() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);
    place_frame(&mut srv, &mut c, 4);
    assert_eq!(frame_eids(&srv).len(), 1, "one frame placed");
    let before = dropped(&srv, "minecraft:item_frame");
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(4.5, 202.5, 9.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Destroy,
    );
    srv.tick_n(2);
    assert!(frame_eids(&srv).is_empty(), "the blast breaks the frame");
    assert_eq!(dropped(&srv, "minecraft:item_frame"), before + 1, "the frame item drops");
}

/// A melee hit (`hanging::frame_hurt` from the combat frame branch) breaks
/// an empty frame. A survival attacker gets the frame item back; a creative
/// attacker gets none (`drop_frame_contents`).
#[test]
fn melee_breaks_frames_and_creative_attacker_gets_no_frame_item() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 201 5 8 204 5 minecraft:stone");
    srv.tick_n(2);
    place_frame(&mut srv, &mut c, 4);
    place_frame(&mut srv, &mut c, 6);
    let frames = frame_eids(&srv);
    assert_eq!(frames.len(), 2, "two frames placed");
    let pid = srv.player(N).eid;
    let before = dropped(&srv, "minecraft:item_frame");

    hanging::frame_hurt(&mut srv.server, LevelId::OVERWORLD, frames[0], Some(pid), false);
    srv.tick_n(1);
    assert_eq!(frame_eids(&srv).len(), 1, "survival melee breaks one frame");
    assert_eq!(dropped(&srv, "minecraft:item_frame"), before + 1, "survival attacker gets the frame item");

    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    hanging::frame_hurt(&mut srv.server, LevelId::OVERWORLD, frames[1], Some(pid), false);
    srv.tick_n(1);
    assert!(frame_eids(&srv).is_empty(), "creative melee breaks the second frame");
    assert_eq!(dropped(&srv, "minecraft:item_frame"), before + 1, "creative attacker gets no frame item");
}

/// A blast breaks the painting and drops its item (`Painting.dropItem`,
/// `Painting`, unattributed cause).
#[test]
fn explosion_breaks_painting_and_drops_the_painting_item() {
    let (mut srv, mut c) = boot();
    place_painting(&mut srv, &mut c);
    let before = dropped(&srv, "minecraft:painting");
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(8.5, 204.5, 9.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Destroy,
    );
    srv.tick_n(2);
    assert!(painting_eids(&srv).is_empty(), "the blast breaks the painting");
    assert_eq!(dropped(&srv, "minecraft:painting"), before + 1, "the painting item drops");
}

/// A creative attacker breaks the painting but gets no painting item
/// (`Painting.dropItem` → `hasInfiniteMaterials`, `Painting`).
#[test]
fn creative_attacker_breaks_painting_without_dropping_it() {
    let (mut srv, mut c) = boot();
    let eid = place_painting(&mut srv, &mut c);
    let pid = srv.player(N).eid;
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let before = dropped(&srv, "minecraft:painting");
    hanging::painting_hurt(&mut srv.server, LevelId::OVERWORLD, eid, Some(pid));
    srv.tick_n(1);
    assert!(painting_eids(&srv).is_empty(), "the creative hit breaks the painting");
    assert_eq!(dropped(&srv, "minecraft:painting"), before, "creative attacker gets no painting item");
}

/// `BlockAttachedEntity.push` (`BlockAttachedEntity`): a
/// non-zero push breaks the painting with no cause and drops its item.
#[test]
fn push_breaks_painting_and_drops_the_painting_item() {
    let (mut srv, mut c) = boot();
    let eid = place_painting(&mut srv, &mut c);
    let before = dropped(&srv, "minecraft:painting");
    hanging::push_painting(&mut srv.server, LevelId::OVERWORLD, eid, Vec3::new(0.0, 0.05, 0.0));
    srv.tick_n(1);
    assert!(painting_eids(&srv).is_empty(), "a push breaks the painting");
    assert_eq!(dropped(&srv, "minecraft:painting"), before + 1, "the painting item drops");
}

fn painting_centre(srv: &TestServer, eid: i32) -> Vec3 {
    let e = srv.server.entity_of(eid).expect("painting");
    beichen_player::entity::hanging::center_of(&beichen_player::entity::hanging::box_of(&e.data))
}

/// `HangingEntity.spawnAtLocation` (`HangingEntity`): the painting
/// item spawns 0.15 out from the wall along its facing. This painting faces
/// `SOUTH` (+z), so the item sits 0.15 further along z and unmoved in x.
#[test]
fn painting_drop_is_pushed_0_15_out_along_its_facing() {
    let (mut srv, mut c) = boot();
    let eid = place_painting(&mut srv, &mut c);
    let centre = painting_centre(&srv, eid);
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(8.5, 204.5, 9.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Destroy,
    );
    let painting = mc_data::item::Item::from_name("minecraft:painting").expect("item");
    let pos = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item == painting))
        .map(|e| e.pos)
        .expect("the painting item dropped");
    assert!((pos.x - centre.x).abs() < 1e-9, "x unmoved: {pos:?} vs {centre:?}");
    assert!((pos.z - (centre.z + 0.15)).abs() < 1e-6, "pushed 0.15 along +z: {pos:?} vs {centre:?}");
}

/// An arrow hitting a painting breaks it (`BlockAttachedEntity.hurtServer`,
/// `BlockAttachedEntity`) and drops its item. A painting is
/// projectile-targetable (`BlockAttachedEntity.isPickable`).
#[test]
fn arrow_breaks_painting_and_drops_the_painting_item() {
    let (mut srv, mut c) = boot();
    let eid = place_painting(&mut srv, &mut c);
    let centre = painting_centre(&srv, eid);
    let owner = srv.player(N).eid;
    let before = dropped(&srv, "minecraft:painting");
    // Fired from the player's side (+z) straight at the painting's centre.
    let vel = Vec3::new(0.0, 0.0, -3.0);
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: Some(owner),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(centre.x, centre.y, centre.z + 3.0),
        vel,
        0.0,
        0.0,
        Some(owner),
    );
    srv.tick_n(6);
    assert!(painting_eids(&srv).is_empty(), "the arrow breaks the painting");
    assert_eq!(dropped(&srv, "minecraft:painting"), before + 1, "the painting item drops");
}

/// `Entity.isInvulnerableToBase` (`Entity`): an invulnerable
/// painting refuses a survival causer's hit and reports no hurt.
#[test]
fn invulnerable_painting_refuses_a_hit() {
    let (mut srv, mut c) = boot();
    let eid = place_painting(&mut srv, &mut c);
    srv.server.entity_of_mut(eid).expect("painting").permanently_invulnerable = true;
    let pid = srv.player(N).eid;
    let hit = hanging::painting_hurt(&mut srv.server, LevelId::OVERWORLD, eid, Some(pid));
    srv.tick_n(1);
    assert!(!hit, "an invulnerable painting reports no hurt");
    assert_eq!(painting_eids(&srv), vec![eid], "the painting survives");
}
