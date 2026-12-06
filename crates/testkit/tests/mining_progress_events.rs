//! Mining progress is broadcast as level events, to the digger too.
//!
//! Vanilla: `ServerPlayerGameMode.tick` (`ServerPlayerGameMode`), while a block is being
//! mined and is not air, runs `incrementDestroyProgress` and then
//! `level.levelEvent(null, event, destroyPos, destroyDirection.ordinal())` with
//! `event = ticksSpentDestroying % 4 == 0 ? 2020 : 2019` (`PARTICLES_AND_SOUND_DESTROY_PROGRESS`
//! / `PARTICLES_DESTROY_PROGRESS`, `LevelEvent`). The source is `null`, so
//! `ServerLevel.levelEvent` → `PlayerList.broadcast(null, …)` leaves nobody out (`PlayerList`),
//! the digger included. The event is sent every tick the dig continues, not only on crack stages.
//!
//! The test digs a stone by hand for a fixed number of ticks (it does not finish within them), and
//! checks that the digger and an observer each receive one progress event per tick, in the cadence
//! 2019,2019,2019,2020,… with the destroy direction as the data value.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const DIGGER: &str = "ProgDig";
const WATCHER: &str = "ProgWatch";
const DIG_FACE: u8 = 1; // up
const HOLD_TICKS: u32 = 24;

#[test]
fn digger_and_observer_get_progress_events_every_tick_in_vanilla_cadence() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut d = FakeClient::connect(&mut srv, DIGGER);
    srv.tp(DIGGER, 0.5, 201.0, 0.5);
    srv.player_mut(DIGGER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let mut w = FakeClient::connect(&mut srv, WATCHER);
    srv.tp(WATCHER, 4.5, 201.0, 0.5);
    d.sync(&mut srv, 8);
    w.sync(&mut srv, 8);

    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
    d.sync(&mut srv, 4);
    w.sync(&mut srv, 4);
    d.clear_journal();
    w.clear_journal();

    d.dig_ticks(&mut srv, pos, DIG_FACE, HOLD_TICKS);
    d.sync(&mut srv, 2);
    w.sync(&mut srv, 2);
    assert!(
        !srv.server.overworld().world.block_state(pos).is_air(),
        "the stone must still be there: the dig is held for {HOLD_TICKS} ticks, not finished"
    );

    let cadence = |c: &FakeClient| -> Vec<(i32, i32)> {
        c.all::<wp::LevelEvent>()
            .iter()
            .filter(|e| e.pos == pos && (e.event_type == 2019 || e.event_type == 2020))
            .map(|e| (e.event_type, e.data))
            .collect()
    };
    for (who, c) in [("digger", &d), ("observer", &w)] {
        let events = cadence(c);
        assert!(
            events.len() >= HOLD_TICKS as usize - 2,
            "{who}: one progress event per tick while mining, got {} for {HOLD_TICKS} ticks: {events:?}",
            events.len()
        );
        for (k, (event, data)) in events.iter().enumerate() {
            let k = k + 1; // the k-th tick of the dig
            let want = if k % 4 == 0 { 2020 } else { 2019 };
            assert_eq!(*event, want, "{who}: event {k} must be {want} (ticksSpentDestroying % 4 == 0 → 2020)");
            assert_eq!(*data, DIG_FACE as i32, "{who}: the data value is the destroy direction");
        }
    }
}

#[test]
fn vanished_mining_progress_and_cracks_are_not_sent_to_hiding_viewers() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut d = FakeClient::connect(&mut srv, DIGGER);
    let mut w = FakeClient::connect(&mut srv, WATCHER);
    let pos = BlockPos::new(2, 201, 0);
    srv.tp(DIGGER, 0.5, 201.0, 0.5);
    srv.tp(WATCHER, 4.5, 201.0, 0.5);
    srv.player_mut(DIGGER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(DIGGER);
    let uuid = srv.player(DIGGER).identity.uuid;
    srv.cmd("setblock 2 201 0 minecraft:stone");
    srv.server.set_hidden_by_default(uuid, true);
    srv.player_mut(WATCHER).hidden_entities.insert(eid);
    let progress = |c: &FakeClient| {
        c.all::<wp::LevelEvent>().iter().any(|e| e.pos == pos && matches!(e.event_type, 2019 | 2020))
    };
    // `BlockDestruction` is not decodable in the journal, so the crack check reads the packet id. The only digger is
    // this test's, so any such packet is its crack.
    let cracks = |c: &FakeClient| c.packets().iter().any(|(id, _)| *id == wp::BlockDestruction::ID);

    d.start_dig(&mut srv, pos, DIG_FACE);
    d.until(&mut srv, "digger gets vanilla progress events", 40, progress);
    w.barrier(&mut srv);
    assert!(!progress(&w) && !cracks(&w), "vanished digging is invisible");
    assert!(!cracks(&d), "vanilla excludes the digger from the crack packet");
    d.abort_dig_from_here(&mut srv, pos, DIG_FACE);

    srv.server.set_hidden_by_default(uuid, false);
    srv.player_mut(WATCHER).hidden_entities.remove(&eid);
    d.start_dig(&mut srv, pos, DIG_FACE);
    w.until(&mut srv, "observer sees normal digging after unvanish", 40, |c| progress(c) && cracks(c));
}
