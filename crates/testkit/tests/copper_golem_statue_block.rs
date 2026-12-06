//! Copper golem statues (`CopperGolemStatueBlock`,
//! `WeatheringCopperGolemStatueBlock`, `CopperGolemStatueBlockEntity`):
//! - placement: a statue faces the placer (`FacingOpposite`) and carries a block
//!   entity from the moment it exists (`LevelChunk.setBlockState` creates it);
//! - `useItemOn` (`CopperGolemStatueBlock`): an empty-hand click
//!   cycles the pose STANDING -> SITTING -> RUNNING -> STAR -> STANDING;
//! - an axe on an unaffected statue removes it and brings back a golem that keeps
//!   the statue's custom name (`removeStatue`); waxed statues and weathered ones
//!   do not come back;
//! - oxidation and waxing keep the block entity (`shouldChangedStateKeepBlockEntity`,
//!   `CopperGolemStatueBlock`), and so keep the custom name, the
//!   pose and the facing;
//! - `CopperGolem.turnToStatue` (`CopperGolem`): a fully oxidized
//!   golem on air turns into a statue that keeps its name.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::Kind;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_protocol::Text;

const N: &str = "StatueBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn statue(name: &str, facing: &str, pose: &str) -> BlockState {
    Block::from_name(name)
        .expect(name)
        .default_state()
        .with_property("facing", facing)
        .unwrap()
        .with_property("copper_golem_pose", pose)
        .unwrap()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    state_at(srv, pos).block().name().to_string()
}

fn pose_at(srv: &TestServer, pos: BlockPos) -> Option<&'static str> {
    state_at(srv, pos).property("copper_golem_pose").map(|p| match p {
        "standing" => "standing",
        "sitting" => "sitting",
        "running" => "running",
        _ => "star",
    })
}

fn block_entity_name(srv: &TestServer, pos: BlockPos) -> Option<Text> {
    let be = srv.server.overworld().world.block_entity(pos)?;
    Text::from_nbt(be.get("CustomName")?).ok()
}

fn set_block_entity_name(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let mut be = srv.server.overworld().world.block_entity(pos).cloned().expect("statue block entity");
    be.insert("CustomName", Text::literal(name).to_nbt());
    srv.server.overworld_mut().world.set_block_entity(pos, be);
}

/// Live copper golems: `(feet-x, feet-z, custom name)`.
fn golems(srv: &TestServer) -> Vec<(f64, f64, Option<Text>)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:copper_golem" && !e.removed)
        .map(|e| (e.pos.x, e.pos.z, e.custom_name.as_deref().cloned()))
        .collect()
}

#[test]
fn placed_statues_face_the_placer_and_carry_a_block_entity() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, statue("minecraft:copper_golem_statue", "north", "standing"));
    let be = srv.server.overworld().world.block_entity(pos).expect("a statue has its block entity");
    assert_eq!(be.get_str("id"), Some("minecraft:copper_golem_statue"));

    let block = Block::from_name("minecraft:copper_golem_statue").unwrap();
    assert_eq!(srv.server.core.behaviors.kind(block), Kind::FacingOpposite, "a statue is a FacingOpposite block");
}

#[test]
fn an_empty_hand_click_cycles_the_pose() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, statue("minecraft:copper_golem_statue", "north", "standing"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    c.set_held(&mut srv, 8);
    for want in ["sitting", "running", "star", "standing"] {
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        assert_eq!(pose_at(&srv, pos), Some(want), "the click steps the pose to {want}");
        assert_eq!(name_at(&srv, pos), "minecraft:copper_golem_statue", "the pose change keeps the statue");
    }
}

#[test]
fn an_axe_on_an_unaffected_statue_brings_back_the_named_golem() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(4, 201, 0);
    set(&mut srv, pos, statue("minecraft:copper_golem_statue", "east", "running"));
    set_block_entity_name(&mut srv, pos, "Gus");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "iron_axe", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "iron_axe");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);

    assert_eq!(name_at(&srv, pos), "minecraft:air", "the statue is removed");
    let found = golems(&srv);
    assert_eq!(found.len(), 1, "one golem comes back: {found:?}");
    let (x, z, name) = &found[0];
    assert_eq!((*x, *z), (4.5, 0.5), "the golem stands where the statue stood");
    assert_eq!(name, &Some(Text::literal("Gus")), "the golem keeps the statue's name");
}

#[test]
fn waxed_statues_do_not_come_back_to_an_axe() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(6, 201, 0);
    set(&mut srv, pos, statue("minecraft:waxed_copper_golem_statue", "north", "standing"));
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "iron_axe", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "iron_axe");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(golems(&srv).is_empty(), "the waxed statue releases no golem");
    assert!(name_at(&srv, pos).contains("copper_golem_statue"), "the statue is still there");
}

#[test]
fn oxidation_keeps_the_name_the_pose_and_the_facing() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let pos = BlockPos::new(10, 201, 0);
    set(&mut srv, pos, statue("minecraft:copper_golem_statue", "east", "running"));
    set_block_entity_name(&mut srv, pos, "Gus");
    assert!(state_at(&srv, pos).physics().randomly_ticking, "an unwaxed statue randomTicks");

    for _ in 0..20_000 {
        let state = state_at(&srv, pos);
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
        if name_at(&srv, pos) != "minecraft:copper_golem_statue" {
            break;
        }
    }
    assert_eq!(name_at(&srv, pos), "minecraft:exposed_copper_golem_statue", "the statue oxidized one stage");
    assert_eq!(block_entity_name(&srv, pos).as_ref(), Some(&Text::literal("Gus")), "the name survives");
    assert_eq!(pose_at(&srv, pos), Some("running"));
    assert_eq!(state_at(&srv, pos).property("facing"), Some("east"));
}

#[test]
fn honeycomb_waxes_an_unwaxed_statue_and_keeps_its_name() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(12, 201, 0);
    set(&mut srv, pos, statue("minecraft:copper_golem_statue", "south", "sitting"));
    set_block_entity_name(&mut srv, pos, "Gus");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "honeycomb", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "honeycomb");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, pos), "minecraft:waxed_copper_golem_statue", "honeycomb waxes the statue");
    assert_eq!(block_entity_name(&srv, pos).as_ref(), Some(&Text::literal("Gus")));
    assert_eq!(pose_at(&srv, pos), Some("sitting"), "the pose survives the wax");
}

#[test]
fn a_fully_oxidized_golem_turns_into_a_named_statue() {
    let (mut srv, _c) = boot();
    let level = srv.server.overworld().id;
    let feet = BlockPos::new(3, 201, 0);
    let eid = beichen_server::gameplay::mobs::spawn_mob_with_reason(
        &mut srv.server,
        level,
        "minecraft:copper_golem",
        mc_data::math::Vec3::new(3.5, 201.0, 0.5),
        "triggered",
    )
    .expect("copper golem");
    {
        let e = srv.server.entity_of_mut(eid).expect("golem");
        e.custom_name = Some(Box::new(Text::literal("Gus")));
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } = &mut m.variant {
                *weather_state = 3;
                *next_weathering_tick = 0;
            }
        }
    }
    srv.tick_until("the oxidized golem turns into a statue", 6_000, |s| {
        s.overworld().world.block_state(feet).block().name().ends_with("copper_golem_statue")
    });
    assert_eq!(name_at(&srv, feet), "minecraft:oxidized_copper_golem_statue", "the statue is fully oxidized");
    assert!(golems(&srv).is_empty(), "the golem is gone");
    assert_eq!(block_entity_name(&srv, feet).as_ref(), Some(&Text::literal("Gus")));
}
