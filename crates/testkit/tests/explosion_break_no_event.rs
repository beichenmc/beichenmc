//! A blast removes the blocks it hits without a break event. `BlockBehaviour.onExplosionHit` (`BlockBehaviour`)
//! removes each block with `level.setBlockAndUpdate(pos, Blocks.AIR.defaultBlockState())`, not with
//! `Level.destroyBlock`, so the 2001 break level event (`Block.spawnDestroyParticles`, `Block`) is never sent
//! for an exploded block. The blast's `explode` packet already carries the block particles. Ours sent one 2001 per block.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "BlastNoEvent";

fn break_events(c: &FakeClient) -> usize {
    c.all::<wp::LevelEvent>().iter().filter(|e| e.event_type == 2001).count()
}

#[test]
fn tnt_blast_removes_blocks_without_break_events() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // Far enough from the fuse that the blast cannot reach the player.
    srv.tp(N, -12.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let events_before = break_events(&c);
    let stone = |srv: &TestServer| {
        let mut n = 0;
        for x in -3..=3 {
            for z in -3..=3 {
                if srv.block_name(BlockPos::new(x, 200, z)) != "minecraft:stone" {
                    n += 1;
                }
            }
        }
        n
    };
    assert_eq!(stone(&srv), 0, "the platform is intact before the blast");
    srv.summon_plain("tnt", 0.5, 201.5, 0.5);
    srv.tick_n(120);
    c.sync(&mut srv, 4);
    let broken = stone(&srv);
    assert!(broken > 0, "the blast removed no stone (the test would prove nothing)");
    assert_eq!(
        break_events(&c) - events_before,
        0,
        "the blast removed {broken} blocks and sent a 2001 break event for them"
    );
}
