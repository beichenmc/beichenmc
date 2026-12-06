//! Straw bed sleeping (26.3): `StrawBedBlock.getSleepHeight`
//! (`StrawBedBlock`, `BASE_SHAPE`), `AbstractBedBlock.getSleepHeight`
//! (`AbstractBedBlock`), `LivingEntity.setPosToBed`
//! (`LivingEntity`), and the leave-bed break of
//! `AbstractBedBlock.onStopSleeping` (`AbstractBedBlock`) →
//! `StrawBedBlock.destroyBed` (`StrawBedBlock`). The overworld's
//! `straw_bed_rule` sets `destroy_on_leave` (`dimension_type/overworld.json`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "Sleeper";
/// The bed is a foot at `FOOT` facing east, so its head is `HEAD`
/// (`BedBlock.useWithoutItem` resolves a foot click to `pos.relative(facing)`).
const FOOT: BlockPos = BlockPos::new(3, 201, 0);
const HEAD: BlockPos = BlockPos::new(4, 201, 0);
const BREAK_LEAVE: &str = "minecraft:block.straw_bed.break_leave";

fn boot(bed: &str) -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("setblock 3 201 0 minecraft:{bed}[part=foot,facing=east]"));
    srv.cmd(&format!("setblock 4 201 0 minecraft:{bed}[part=head,facing=east]"));
    (srv, c)
}

/// Night, then one tick so the cached sky brightness reflects it before the
/// bed click reads `isDarkOutside`.
fn night(srv: &mut TestServer) {
    srv.cmd("time set 13000");
    srv.tick_n(2);
}

fn sleep_in_bed(srv: &mut TestServer, c: &mut FakeClient) {
    night(srv);
    c.place(srv, FOOT, 1);
    c.sync(srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "fixture: the sleeper must be in the bed");
}

fn block_name(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

fn breaks(c: &FakeClient) -> usize {
    c.all::<wp::Sound>().into_iter().filter(|s| s.sound == SoundEvent::named(BREAK_LEAVE)).count()
}

#[test]
fn straw_bed_lays_the_sleeper_on_its_low_base() {
    let (mut srv, mut c) = boot("straw_bed");
    sleep_in_bed(&mut srv, &mut c);
    // `setPosToBed`: bed.y + getSleepHeight + 0.125, and the straw base
    // column(16, 0, 4) tops out at 0.25 (`StrawBedBlock`).
    let p = srv.player(N);
    assert!((p.pos.y - 201.375).abs() < 1e-6, "straw sleep height is 0.25 + 0.125, got {}", p.pos.y);
    assert!((p.pos.x - 4.5).abs() < 1e-9 && (p.pos.z - 0.5).abs() < 1e-9, "centred on the head, got {:?}", p.pos);
}

#[test]
fn leaving_a_straw_bed_breaks_it_with_its_sound() {
    let (mut srv, mut c) = boot("straw_bed");
    sleep_in_bed(&mut srv, &mut c);
    // ServerboundPlayerCommandPacket.Action.STOP_SLEEPING is ordinal 0.
    c.player_command(&mut srv, 0, 0);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None, "STOP_SLEEPING wakes the sleeper");
    assert_eq!(block_name(&srv, HEAD), "minecraft:air", "StrawBedBlock.destroyBed clears the clicked head");
    assert_eq!(block_name(&srv, FOOT), "minecraft:air", "the foot follows through the neighbour shape update");
    assert_eq!(breaks(&c), 1, "the straw break sound plays once");
}

#[test]
fn leaving_a_red_bed_keeps_it_and_plays_no_break_sound() {
    let (mut srv, mut c) = boot("red_bed");
    sleep_in_bed(&mut srv, &mut c);
    // A regular bed lays the sleeper on 9/16 + 0.125 = 0.6875.
    let p = srv.player(N);
    assert!((p.pos.y - 201.6875).abs() < 1e-6, "red bed sleep height is 9/16 + 0.125, got {}", p.pos.y);
    c.player_command(&mut srv, 0, 0);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None);
    assert_eq!(block_name(&srv, HEAD), "minecraft:red_bed", "a regular bed stays after the sleeper leaves");
    assert_eq!(block_name(&srv, FOOT), "minecraft:red_bed");
    assert_eq!(breaks(&c), 0, "no straw break sound for a regular bed");
}
