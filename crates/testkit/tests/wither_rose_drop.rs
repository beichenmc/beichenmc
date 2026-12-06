//! `LivingEntity.createWitherRose(killer)` (`LivingEntity`): `killer` is
//! `getKillCredit()`, the last mob that hurt the victim when no player did. A wither
//! kill with MOB_GRIEFING places the rose in the dead mob's block when that cell is air and the cell
//! below is `#minecraft:supports_wither_rose` (`WitherRoseBlock.mayPlaceOn`). Otherwise the rose
//! drops as an `ItemEntity` at the feet: a bare constructor, pickup delay 0.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::{coord, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn cow_at(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    let (tx, tz) = (coord(x), coord(z));
    srv.cmd(&format!("summon minecraft:cow {tx} 201 {tz} {{NoAI:1b}}"));
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:cow")
        .min_by(|a, b| {
            let da = (a.pos.x - x).powi(2) + (a.pos.z - z).powi(2);
            let db = (b.pos.x - x).powi(2) + (b.pos.z - z).powi(2);
            da.total_cmp(&db)
        })
        .map(|e| e.eid)
        .expect("the cow spawned")
}

/// Kill `cow` as `wither` does: a mob attacker (`LivingEntity.hurt` → `setLastHurtByMob`), no player.
fn wither_kills(srv: &mut TestServer, cow: i32, wither: i32) {
    hurt_mob(&mut srv.server, cow, &mk_simple_source("minecraft:mob_attack"), 1000.0, Some(wither));
}

#[test]
fn a_wither_kill_places_its_rose_on_a_supporting_block_or_drops_it_at_the_feet() {
    let mut srv = boot();
    // A netherrack floor at x 0 (supports the rose) and a stone floor at x 4 (does not).
    set(&mut srv, BlockPos::new(0, 200, 0), named("minecraft:netherrack"));
    set(&mut srv, BlockPos::new(4, 200, 0), named("minecraft:stone"));
    assert!(
        srv.server.overworld().world.block_state(BlockPos::new(0, 200, 0)).is_in_tag("minecraft:supports_wither_rose"),
        "netherrack supports the wither rose"
    );
    assert!(
        !srv.server.overworld().world.block_state(BlockPos::new(4, 200, 0)).is_in_tag("minecraft:supports_wither_rose"),
        "stone does not"
    );

    srv.cmd("summon minecraft:wither 12.5 201 12.5 {NoAI:1b}");
    srv.tick_n(2);
    let wither = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:wither")
        .map(|e| e.eid)
        .expect("a wither");

    let cow_placed = cow_at(&mut srv, 0.5, 0.5);
    wither_kills(&mut srv, cow_placed, wither);
    assert_eq!(
        srv.block_name(BlockPos::new(0, 201, 0)),
        "minecraft:wither_rose",
        "the rose is placed in the dead cow's block (the cell is air above netherrack)"
    );

    let cow_dropped = cow_at(&mut srv, 4.5, 0.5);
    wither_kills(&mut srv, cow_dropped, wither);
    assert_eq!(srv.block_name(BlockPos::new(4, 201, 0)), "minecraft:air", "no rose is placed on stone");
    let roses: Vec<(i32, f64, f64, i32)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, pickup_delay, .. } if stack.item.name() == "minecraft:wither_rose" => {
                let p = srv.server.entity_of(eid)?.pos;
                Some((eid, p.x, p.z, *pickup_delay))
            }
            _ => None,
        })
        .collect();
    assert_eq!(roses.len(), 1, "one rose item, from the stone-floor kill: {roses:?}");
    let (_, x, z, pickup) = roses[0];
    assert!((x - 4.5).abs() < 1e-6 && (z - 0.5).abs() < 1e-6, "the rose drops at the dead cow, exactly: {x}, {z}");
    assert_eq!(pickup, 0, "createWitherRose's ItemEntity is a bare constructor (pickup delay 0)");
}
