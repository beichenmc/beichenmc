//! Falling-block landing → `ClientboundAddTransientBlockPacket`
//! (`FallingBlockEntity`): when sand lands, the trackers get the
//! `BlockUpdate` from `setBlockAndUpdate` and then the transient-block packet
//! carrying the landed state at the landed cell.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world::AddTransientBlock;
use mc_protocol::Decode;
use beichen_player::entity::store::EntData;

const N: &str = "FallLand";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

#[test]
fn a_landing_sand_block_sends_the_transient_block_with_the_landed_state() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd("summon minecraft:falling_block 0.5 204.0 0.5 {BlockState:{Name:\"minecraft:sand\"}}");
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let landed = BlockPos { x: 0, y: 201, z: 0 };
    srv.tick_until("sand lands", 200, |s| s.overworld().world.block_state(landed).block().name() == "minecraft:sand");
    c.sync(&mut srv, 2);
    let transient: Vec<AddTransientBlock> = c
        .packets()
        .iter()
        .filter(|(id, _)| *id == AddTransientBlock::ID)
        .map(|(_, body)| {
            let mut r: &[u8] = body;
            AddTransientBlock::decode(&mut r).expect("decode")
        })
        .collect();
    assert_eq!(transient.len(), 1, "one landing sends one transient block");
    assert_eq!(transient[0].pos, landed);
    assert_eq!(transient[0].state.block().name(), "minecraft:sand");
}

/// `FallingBlockEntity.fall` (`FallingBlockEntity`) builds the entity at the cell's bottom centre, so the feet
/// are the cell's bottom (y 204.0 for a sand block set at 204). The drain used to store that y as the entity CENTRE, which put
/// the feet 0.49 low, inside the air cell below. The first tick of the fall moves it by one gravity step only.
#[test]
fn a_falling_block_set_by_a_block_update_spawns_with_its_feet_at_the_cell_bottom() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 204 0 minecraft:sand");
    srv.tick_until("the sand starts falling", 10, |s| {
        s.overworld().entities.iter().any(|e| matches!(e.data, EntData::FallingBlock { .. }))
    });
    let feet = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::FallingBlock { .. }))
        .map(|e| e.feet_pos().y)
        .expect("a falling sand entity");
    assert!((203.9..=204.0).contains(&feet), "feet {feet} after its first tick (cell bottom 204.0)");
}

/// `FallingBlockEntity.tick` (`FallingBlockEntity`): a landing
/// cell is replaced only when `canBeReplaced(DirectionalPlaceContext)` says so.
/// A waterlogged bottom slab is not replaceable, so a sand column that stops
/// on its top face must pop as an item and leave the slab intact.
#[test]
fn a_falling_block_cannot_replace_a_waterlogged_slab_it_lands_on() {
    let (mut srv, _c) = boot();
    let slab = BlockPos::new(0, 201, 0);
    srv.cmd("setblock 0 201 0 minecraft:stone_slab[type=bottom,waterlogged=true]");
    srv.summon("minecraft:falling_block", 0.5, 204.0, 0.5, "{BlockState:{Name:\"minecraft:sand\"}}");
    srv.tick_until("the sand is gone", 240, |s| {
        s.overworld()
            .entities
            .iter()
            .all(|e| !matches!(e.data, EntData::FallingBlock { .. }))
    });
    let state = srv.server.overworld().world.block_state(slab);
    assert_eq!(state.block().name(), "minecraft:stone_slab", "the landing sand replaced the slab");
    assert_eq!(state.property("waterlogged"), Some("true"), "the slab lost its waterlogging");
    let dropped = srv
        .server
        .overworld()
        .entities
        .iter()
        .any(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:sand"));
    assert!(dropped, "the refused falling block did not pop as a sand item");
}

/// C1 regression: falling sand, red sand, gravel, concrete powder, dragon egg,
/// and suspicious sand/gravel must NOT deal anvil crush damage when falling onto
/// a survival player, whereas anvils (`anvil`, `chipped_anvil`, `damaged_anvil`)
/// MUST deal crush damage.
#[test]
fn non_anvil_falling_blocks_deal_zero_crush_damage_while_anvils_hurt() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);

    for block in [
        "minecraft:sand",
        "minecraft:red_sand",
        "minecraft:gravel",
        "minecraft:white_concrete_powder",
        "minecraft:dragon_egg",
        "minecraft:suspicious_sand",
        "minecraft:suspicious_gravel",
    ] {
        // Place player at (2.5, 201, 0.5) and clear landing cell before each drop.
        srv.cmd("setblock 2 201 0 minecraft:air");
        srv.cmd("setblock 2 202 0 minecraft:air");
        srv.tp(N, 2.5, 201.0, 0.5);
        srv.player_mut(N).health = 20.0;
        srv.player_mut(N).damage_cooldown_time = 0;
        c.sync(&mut srv, 2);

        // Drop from 10 blocks above — would deal 18 HP if misclassified as anvil!
        srv.cmd(&format!("setblock 2 211 0 {block}"));
        srv.tick_until("block starts falling", 20, |s| {
            s.overworld()
                .entities
                .iter()
                .any(|e| matches!(e.data, EntData::FallingBlock { .. }))
        });
        // Verify the spawned FallingBlockEntity itself has hurt_entities == false.
        let hurt_flag = srv
            .server
            .overworld()
            .entities
            .iter()
            .find_map(|e| match e.data {
                EntData::FallingBlock { hurt_entities, .. } => Some(hurt_entities),
                _ => None,
            })
            .expect("falling block entity");
        assert!(!hurt_flag, "{block} must spawn with hurt_entities=false");

        srv.tick_until("falling block finishes", 120, |s| {
            s.overworld()
                .entities
                .iter()
                .all(|e| !matches!(e.data, EntData::FallingBlock { .. }))
        });
        assert_eq!(
            srv.health(N),
            20.0,
            "falling {block} must deal 0 crush damage, got health {}",
            srv.health(N)
        );
    }

    // Anvil variants MUST still spawn with hurt_entities=true and deal crush damage.
    for anvil in [
        "minecraft:anvil",
        "minecraft:chipped_anvil",
        "minecraft:damaged_anvil",
    ] {
        srv.cmd("setblock 2 201 0 minecraft:air");
        srv.cmd("setblock 2 202 0 minecraft:air");
        srv.tp(N, 2.5, 201.0, 0.5);
        srv.player_mut(N).health = 20.0;
        srv.player_mut(N).damage_cooldown_time = 0;
        c.sync(&mut srv, 2);

        srv.cmd(&format!("setblock 2 211 0 {anvil}"));
        srv.tick_until("anvil starts falling", 20, |s| {
            s.overworld()
                .entities
                .iter()
                .any(|e| matches!(e.data, EntData::FallingBlock { .. }))
        });
        let hurt_flag = srv
            .server
            .overworld()
            .entities
            .iter()
            .find_map(|e| match e.data {
                EntData::FallingBlock { hurt_entities, .. } => Some(hurt_entities),
                _ => None,
            })
            .expect("falling anvil entity");
        assert!(hurt_flag, "{anvil} must spawn with hurt_entities=true");

        srv.tick_until("anvil lands", 120, |s| {
            s.overworld()
                .entities
                .iter()
                .all(|e| !matches!(e.data, EntData::FallingBlock { .. }))
        });
        assert!(
            srv.health(N) < 20.0,
            "falling {anvil} must deal crush damage, got health {}",
            srv.health(N)
        );
    }
}
