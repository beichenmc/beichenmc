//! `AmethystBlock` (`AmethystBlock`) — `onProjectileHit` chimes
//! for every projectile block hit (`Projectile.onHitBlock`,
//! `Projectile`): `playSound(null, hitPos,
//! AMETHYST_BLOCK_CHIME, SoundSource.BLOCKS, 1.0F,
//! 0.5F + level.getRandom().nextFloat() * 1.2F)` at the hit cell. Any other
//! block's no-op `BlockBehaviour.onProjectileHit` stays silent.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "AmyBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// A snowball spawned clear of the player, flying at `aim` (feet space).
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3) -> i32 {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 1.5;
    let item = mc_data::item::Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner: None,
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        None,
    )
}

fn chimes(c: &FakeClient) -> Vec<wp::Sound> {
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:block.amethyst_block.chime"))
        .collect()
}

#[test]
fn projectile_hit_amethyst_block_chimes() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 0 201 3 minecraft:amethyst_block");
    srv.cmd("setblock 0 201 -3 minecraft:stone");
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // Snowball into the amethyst's face → one chime, `SoundSource.BLOCKS` = 4
    // (`SoundSource`: MASTER 0, MUSIC 1, RECORDS 2, WEATHER 3,
    // BLOCKS 4), volume 1.0, pitch in [0.5, 1.7).
    throw_snowball(&mut srv, Vec3::new(0.5, 201.5, 1.6), Vec3::new(0.5, 201.58, 3.5));
    c.sync(&mut srv, 8);
    let hits = chimes(&c);
    assert_eq!(hits.len(), 1, "one chime per projectile hit: {:?}", hits);
    let s = &hits[0];
    assert_eq!(s.source, 4, "SoundSource.BLOCKS");
    assert_eq!(s.volume, 1.0);
    assert!((0.5..1.7).contains(&s.pitch), "pitch {} outside [0.5, 1.7)", s.pitch);

    // The same hit on plain stone stays silent (the default
    // `BlockBehaviour.onProjectileHit` is a no-op).
    throw_snowball(&mut srv, Vec3::new(0.5, 201.5, -1.6), Vec3::new(0.5, 201.58, -3.5));
    c.sync(&mut srv, 8);
    assert_eq!(chimes(&c).len(), 1, "non-amethyst blocks do not chime");
}
