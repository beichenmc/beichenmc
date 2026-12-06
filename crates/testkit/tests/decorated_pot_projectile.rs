//! `DecoratedPotBlock.onProjectileHit` (`DecoratedPotBlock`): a projectile that may
//! interact with and break the pot cracks it (`setBlock` flags 260) and destroys it with its drops
//! (`destroyBlock(pos, true, projectile)`). `Projectile.mayBreak` (`Projectile`) gates
//! both: `#impact_projectiles`, `projectiles_can_break_blocks`, and the adventure owner table.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "PotBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// A decorated pot on stone at `(0, 201, 3)`, in the snowball's line.
fn pot_at(srv: &mut TestServer) -> BlockPos {
    let pos = BlockPos::new(0, 201, 3);
    srv.server.overworld_mut().world.set_block(BlockPos::new(0, 200, 3), named("minecraft:stone"));
    srv.server.overworld_mut().world.set_block(pos, named("minecraft:decorated_pot"));
    pos
}

/// A snowball flying from `from` towards `aim`, owned by `owner`.
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3, owner: Option<i32>) {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 1.5;
    let item = Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner,
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        owner,
    );
}

fn shoot_pot(srv: &mut TestServer, c: &mut FakeClient, owner: Option<i32>) {
    throw_snowball(srv, Vec3::new(0.5, 201.5, 1.6), Vec3::new(0.5, 201.58, 3.5), owner);
    c.sync(srv, 8);
}

#[test]
fn a_survival_players_projectile_destroys_the_pot() {
    let (mut srv, mut c) = boot();
    let pos = pot_at(&mut srv);
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    let owner = srv.eid(N);
    shoot_pot(&mut srv, &mut c, Some(owner));
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air", "the pot is destroyed by the hit");
}

#[test]
fn the_projectiles_can_break_blocks_gamerule_keeps_the_pot() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule projectiles_can_break_blocks false");
    let pos = pot_at(&mut srv);
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    let owner = srv.eid(N);
    shoot_pot(&mut srv, &mut c, Some(owner));
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:decorated_pot", "Projectile.mayBreak is false");
}
