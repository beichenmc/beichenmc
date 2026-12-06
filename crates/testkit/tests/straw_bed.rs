//! Straw beds: `StrawBedBlock` (`getSleepHeight`, `destroyOnLeave`
//! `destroyOnUse`, `destroyBed`) and the straw
//! `BedRule` (`DimensionTypes`, `BedRule` `DESTROY_ON_LEAVE`).
//! The nether `destroy_on_use` path lives in `respawn_blocks.rs`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::TextContent;

const N: &str = "Sleeper";
const FOOT: BlockPos = BlockPos::new(3, 201, 0);
const HEAD: BlockPos = BlockPos::new(4, 201, 0);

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

fn night(srv: &mut TestServer) {
    srv.cmd("time set 13000");
    srv.tick_n(2);
}

fn block_name(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

/// Translation keys of every action-bar overlay the client received.
fn overlay_keys(c: &FakeClient) -> Vec<String> {
    c.all::<up::SetActionBarText>()
        .into_iter()
        .filter_map(|p| match p.text.content {
            TextContent::Translatable { key, .. } => Some(key),
            _ => None,
        })
        .collect()
}

/// `StrawBedBlock.getSleepHeight` is the foot's collision top; the body
/// then sits at `y + top + 0.125` (`LivingEntity.setPosToBed`, `LivingEntity`).
#[test]
fn straw_sleep_uses_the_straw_height_and_never_sets_spawn() {
    let (mut srv, mut c) = boot("straw_bed");
    night(&mut srv);
    let spawn_before = srv.player(N).respawn_point.as_ref().map(|s| s.pos);
    let top = srv
        .server
        .overworld()
        .world
        .block_state(FOOT)
        .collision_shape()
        .iter()
        .map(|b| b.max_y)
        .fold(f64::MIN, f64::max);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    let p = srv.player(N);
    assert_eq!(p.sleeping_pos, Some(HEAD), "a foot click sleeps in the head half");
    assert!(
        (p.pos.y - (201.0 + top + 0.125)).abs() < 1e-9,
        "setPosToBed uses the straw sleep height {top}, got y {}",
        p.pos.y
    );
    assert_ne!(top, 0.5625, "straw is shorter than a bed");
    assert_eq!(
        p.respawn_point.as_ref().map(|s| s.pos),
        spawn_before,
        "StrawBedBlock's canSetSpawn is NEVER, so no respawn point is set"
    );
}

/// `StrawBedBlock.destroyOnLeave` → `destroyBed(level, pos)` on the
/// sleeping head; the foot follows through `updateShape` (`AbstractBedBlock`).
#[test]
fn leaving_the_straw_bed_destroys_the_head_and_its_foot() {
    let (mut srv, mut c) = boot("straw_bed");
    night(&mut srv);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    // ServerboundPlayerCommandPacket.Action.STOP_SLEEPING is ordinal 0.
    c.player_command(&mut srv, 0, 0);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None, "STOP_SLEEPING wakes the sleeper");
    assert_eq!(block_name(&srv, HEAD), "minecraft:air", "the head is destroyed on leave");
    assert_eq!(block_name(&srv, FOOT), "minecraft:air", "the foot follows through the neighbour shape update");
}

/// A red bed's `BED_RULE` has no `destroy_on_leave`, so leaving keeps both halves.
#[test]
fn leaving_a_red_bed_keeps_it() {
    let (mut srv, mut c) = boot("red_bed");
    night(&mut srv);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    c.player_command(&mut srv, 0, 0);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None);
    assert_eq!(block_name(&srv, HEAD), "minecraft:red_bed");
    assert_eq!(block_name(&srv, FOOT), "minecraft:red_bed");
}

/// `BedRule.DESTROY_ON_LEAVE` carries `error_message` `block.minecraft.bed.no_sleep`
/// and `can_sleep` WHEN_DARK (`BedRule`), so a daytime straw click overlays it
/// and leaves the straw in place (`destroyOnUse` is NEVER for the overworld).
#[test]
fn daytime_straw_bed_overlays_no_sleep_and_stays() {
    let (mut srv, mut c) = boot("straw_bed");
    srv.cmd("time set 6000");
    srv.tick_n(2);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None, "WHEN_DARK refuses daytime sleep");
    assert_eq!(overlay_keys(&c), ["block.minecraft.bed.no_sleep"]);
    assert_eq!(block_name(&srv, HEAD), "minecraft:straw_bed", "the straw is not destroyed");
}
