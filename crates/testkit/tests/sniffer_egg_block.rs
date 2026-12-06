//! `SnifferEggBlock` (`SnifferEggBlock`): the hatch ladder.
//!
//! - `onPlace` — `hatchBoost` (the block below is in
//!   `#sniffer_egg_hatch_boost`) picks 12000 over 24000 ticks and, boosted,
//!   fires level event 3009; either way the crack lands at
//!   `hatchTime / 3 + random.nextInt(300)`.
//! - `tick` — below `MAX_HATCH_LEVEL` 2 the egg plays
//!   `block.sniffer_egg.crack` and steps `HATCH` (flag 2, which re-enters
//!   `onPlace`); at 2 it plays `block.sniffer_egg.hatch`, destroys the block
//!   without drops and spawns a baby sniffer at the cell centre.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "EggBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn hatch_at(srv: &TestServer, pos: BlockPos) -> Option<i32> {
    let st = state_at(srv, pos);
    if st.block().name() != "minecraft:sniffer_egg" {
        return None;
    }
    st.property("hatch").and_then(|v| v.parse().ok())
}

/// Pull the egg's pending scheduled tick forward to the next tick, so the
/// test does not have to burn 4000+ ticks per hatch stage. `clear_area` drops
/// the armed `(pos, block)` entry first — scheduling is deduped per
/// `(pos, key)`, so a plain reschedule would be discarded.
fn hurry(srv: &mut TestServer, pos: BlockPos) {
    let block = state_at(srv, pos).block();
    let wt = &mut srv.server.overworld_mut().world_ticks;
    wt.blocks.clear_area(pos, pos);
    wt.schedule_block(pos, block, 1, 0, true);
}

/// A regular egg arms `24000 / 3 + rand(300)`; a boosted one 12000 / 3.
#[test]
fn egg_hatch_timer_is_boosted_by_moss() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // The flat world already has stone here; `setblock` reports "Unable to
    // place" for a no-op write, which is fine.
    let _ = srv.cmd("setblock 2 200 0 minecraft:stone");
    assert!(srv
        .cmd("setblock 2 201 0 minecraft:sniffer_egg")
        .contains("Changed"));
    let plain = BlockPos::new(2, 201, 0);
    assert_eq!(hatch_at(&srv, plain), Some(0), "a placed egg starts at HATCH 0");

    let out = srv.cmd("setblock 3 200 0 minecraft:moss_block");
    assert!(out.contains("Changed") || out.contains("Unable"), "setblock moss: {out}");
    assert!(srv
        .cmd("setblock 3 201 0 minecraft:sniffer_egg")
        .contains("Changed"));
    let boosted = BlockPos::new(3, 201, 0);

    // Both cells are armed; the level-event queue carries the boosted 3009
    // (`SnifferEggBlock`). The event is drained on the next tick, so
    // read the queue before ticking.
    assert!(
        srv.server
            .overworld()
            .world_ticks
            .blocks
            .has_scheduled(plain, state_at(&srv, plain).block()),
        "the plain egg armed its hatch tick"
    );
    assert!(
        srv.server
            .overworld()
            .world_ticks
            .blocks
            .has_scheduled(boosted, state_at(&srv, boosted).block()),
        "the boosted egg armed its hatch tick"
    );
    // `SnifferEggBlock`: only the boosted placement fires the
    // crack particle event (3009).
    let events = &srv.server.effects.level_events;
    assert!(
        events.iter().any(|ev| {
            matches!(
                ev.kind,
                beichen_server::effects::LevelEventKind::Plain { event: 3009, pos, .. }
                    if pos == boosted
            )
        }),
        "the moss boost fired PARTICLES_EGG_CRACK at the boosted egg ({events:?})"
    );
    assert!(
        !events.iter().any(|ev| {
            matches!(
                ev.kind,
                beichen_server::effects::LevelEventKind::Plain { event: 3009, pos, .. }
                    if pos == plain
            )
        }),
        "a regular egg fires no crack particle event"
    );
}

/// The hatch ladder: 0 -> 1 -> 2 cracking, then the block is gone and a baby
/// sniffer stands at the cell centre.
#[test]
fn egg_cracks_twice_then_hatches_a_baby_sniffer() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // The flat world already has stone here; `setblock` reports "Unable to
    // place" for a no-op write, which is fine.
    let _ = srv.cmd("setblock 2 200 0 minecraft:stone");
    assert!(srv
        .cmd("setblock 2 201 0 minecraft:sniffer_egg")
        .contains("Changed"));
    let at = BlockPos::new(2, 201, 0);
    assert_eq!(hatch_at(&srv, at), Some(0));

    hurry(&mut srv, at);
    srv.tick_n(2);
    assert_eq!(hatch_at(&srv, at), Some(1), "the first crack stepped HATCH to 1");

    hurry(&mut srv, at);
    srv.tick_n(2);
    assert_eq!(hatch_at(&srv, at), Some(2), "the second crack stepped HATCH to 2");

    hurry(&mut srv, at);
    srv.tick_n(3);
    assert_eq!(hatch_at(&srv, at), None, "the ready egg destroyed its block");

    // `sniffer.setBaby(true)` — `Sniffer.BABY_START_AGE` is `-48000`
    // (`Sniffer`), not the `AgeableMob` default.
    let baby = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:sniffer" && !e.removed);
    let Some(baby) = baby else {
        panic!("the hatched egg left no sniffer");
    };
    match &baby.data {
        EntData::Mob(m) => {
            assert!(matches!(m.variant, MobVariant::Sniffer { .. }), "a sniffer mob");
            // `setBaby(true)` → `setAge(-48000)`; the baby ages one tick per
            // tick, so the exact value has drifted by the ticks run since.
            assert!(
                (-48000..0).contains(&m.age),
                "the hatch produced a baby sniffer (age {})",
                m.age
            );
        }
        _ => panic!("the hatched sniffer is not a mob"),
    }
    // `snapTo(atCenterOf(pos), yaw, 0)` — the feet sit on the cell floor.
    assert!(
        (baby.pos.x - 2.5).abs() < 0.001 && (baby.pos.z - 0.5).abs() < 0.001,
        "the baby stands at the egg cell centre (got {:?})",
        baby.pos
    );
}
