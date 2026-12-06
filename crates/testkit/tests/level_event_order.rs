//! A block break's level event reaches the client before the block update and the block-change ack that the same action
//! queued, and a piston's block event still follows the block update of the change that powered it.
//!
//! Vanilla: `ServerLevel.levelEvent` sends its packet at call time (`ServerLevel`), while the changed
//! blocks go out in `ServerChunkCache.broadcastChangedChunks` (`ServerChunkCache`), and the block-change ack
//! follows the block updates in `ServerGamePacketListenerImpl.tick`. `runBlockEvents` sends a block event
//! only after the block change it runs (`ServerLevel`).
//!
//! The server drains the level events queued before `BLOCK_UPDATES` at that phase
//! (`flush_level_events_before_block_updates`); block events stay for `LEVEL_EVENT_FLUSH`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode;

const BREAKER: &str = "OrderBreak";
const WATCHER: &str = "OrderWatch";
const PISTON_WATCHER: &str = "OrderPiston";
/// `LevelEvent.PARTICLES_DESTROY_BLOCK`: the break effect, which the client also plays as the break sound.
const DESTROY_BLOCK: i32 = 2001;

/// One packet the client received that concerns the cells it was asked about, in arrival order.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    LevelEvent(BlockPos, i32),
    Update(BlockPos),
    BlockEvent(BlockPos, u8),
    Ack,
}

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, BREAKER);
    srv.tp(BREAKER, 0.5, 201.0, 0.5);
    srv.player_mut(BREAKER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(BREAKER, "iron_pickaxe", 1);
    c.hold(&mut srv, "iron_pickaxe");
    let mut o = FakeClient::connect(&mut srv, WATCHER);
    srv.tp(WATCHER, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    o.sync(&mut srv, 8);
    (srv, c, o)
}

/// The client's arrival order of the level events, block updates, block events at `cells`, and acks.
fn seen(c: &FakeClient, cells: &[BlockPos]) -> Vec<Seen> {
    let mut out = Vec::new();
    for (id, body) in c.packets() {
        let mut r: &[u8] = &body[..];
        if id == wp::LevelEvent::ID {
            let e = wp::LevelEvent::decode(&mut r).expect("level event");
            if cells.contains(&e.pos) {
                out.push(Seen::LevelEvent(e.pos, e.event_type));
            }
        } else if id == wp::BlockUpdate::ID {
            let u = wp::BlockUpdate::decode(&mut r).expect("block update");
            if cells.contains(&u.pos) {
                out.push(Seen::Update(u.pos));
            }
        } else if id == wp::BlockEvent::ID {
            let e = wp::BlockEvent::decode(&mut r).expect("block event");
            if cells.contains(&e.pos) {
                out.push(Seen::BlockEvent(e.pos, e.b0));
            }
        } else if id == wp::BlockChangedAck::ID {
            out.push(Seen::Ack);
        }
    }
    out
}

/// Index of `want` in `seen`, panicking with the whole sequence when it is absent.
fn at(seen: &[Seen], want: &Seen) -> usize {
    seen.iter().position(|s| s == want).unwrap_or_else(|| panic!("{want:?} missing from {seen:?}"))
}

#[test]
fn a_break_sends_its_event_before_the_block_update_and_ack() {
    let (mut srv, mut c, mut o) = boot();
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", pos.x, pos.y, pos.z));
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    c.clear_journal();
    o.clear_journal();

    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    assert!(
        srv.server.overworld().world.block_state(pos).is_air(),
        "the stone must be broken for the test to mean anything",
    );

    // A nearby player gets the break effect (2001, which the client also plays as the break sound) before the block
    // change, as vanilla sends it at call time. The breaker predicts its own break and gets no 2001 (`break_sound_once`).
    let watched = seen(&o, &[pos]);
    let event = at(&watched, &Seen::LevelEvent(pos, DESTROY_BLOCK));
    let update = at(&watched, &Seen::Update(pos));
    assert!(
        event < update,
        "the watcher must get the 2001 break event before the block update: {watched:?}",
    );

    // The breaker's block change goes out before the ack of the break itself: the last ack in its journal. The first
    // ack is the dig's start, sent before the break finishes (`ServerGamePacketListenerImpl.tick`'s ack flush).
    let breaker = seen(&c, &[pos]);
    let update = breaker.iter().rposition(|s| *s == Seen::Update(pos)).expect("the breaker gets the block update");
    let ack = breaker.iter().rposition(|s| *s == Seen::Ack).expect("the breaker gets its ack");
    assert!(update < ack, "the breaker's block update must precede its block-change ack: {breaker:?}");
}

#[test]
fn a_piston_block_event_follows_the_block_update_that_powered_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut o = FakeClient::connect(&mut srv, PISTON_WATCHER);
    srv.tp(PISTON_WATCHER, 5.5, 201.0, 8.5);
    o.sync(&mut srv, 8);
    srv.cmd("setblock 8 201 8 minecraft:piston[facing=up]");
    o.sync(&mut srv, 4);
    o.clear_journal();

    let piston = BlockPos::new(8, 201, 8);
    let power = BlockPos::new(9, 201, 8);
    srv.cmd("setblock 9 201 8 minecraft:redstone_block");
    o.sync(&mut srv, 4);

    let w = seen(&o, &[piston, power]);
    let event = w
        .iter()
        .position(|s| matches!(s, Seen::BlockEvent(p, _) if *p == piston))
        .unwrap_or_else(|| panic!("the powered piston must send its block event: {w:?}"));
    let update = at(&w, &Seen::Update(power));
    assert!(update < event, "the piston's block event must follow the block update that powered it: {w:?}");
}

/// `HoneycombItem.useOn` queues `level.levelEvent(player, 3003, pos, 0)` (`HoneycombItem`), and
/// `ServerLevel.levelEvent` passes that player to `PlayerList.broadcast`, which leaves it out (`PlayerList`):
/// the waxing player's client predicted the wax. A watcher gets the event exactly once.
#[test]
fn a_player_sourced_level_event_leaves_its_player_out() {
    let (mut srv, mut c, mut o) = boot();
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:copper_block", pos.x, pos.y, pos.z));
    srv.give(BREAKER, "honeycomb", 1);
    c.hold(&mut srv, "honeycomb");
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    c.clear_journal();
    o.clear_journal();

    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    assert_eq!(
        srv.server.overworld().world.block_state(pos).block().name(),
        "minecraft:waxed_copper_block",
        "honeycomb must wax the copper block for the test to mean anything",
    );
    let wax_on = |cl: &FakeClient| cl.all::<wp::LevelEvent>().iter().filter(|e| e.pos == pos && e.event_type == 3003).count();
    assert_eq!(wax_on(&c), 0, "the waxing player must not get its own wax-on level event");
    assert_eq!(wax_on(&o), 1, "a watcher gets the wax-on level event exactly once");
}

/// A redstone-driven event has no source (`levelEvent(null, …)`): the empty dispenser a powered redstone block
/// triggers sends `levelEvent(1001, pos, 0)` (`DispenserBlock`), and both the player next to it and a watcher
/// get it exactly once.
#[test]
fn a_redstone_driven_level_event_reaches_the_player_and_the_watcher() {
    let (mut srv, mut c, mut o) = boot();
    let dispenser = BlockPos::new(6, 201, 0);
    let power = BlockPos::new(7, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:dispenser[triggered=false]", dispenser.x, dispenser.y, dispenser.z));
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    c.clear_journal();
    o.clear_journal();

    srv.cmd(&format!("setblock {} {} {} minecraft:redstone_block", power.x, power.y, power.z));
    srv.tick_n(10);
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    let click_fail = |cl: &FakeClient| cl.all::<wp::LevelEvent>().iter().filter(|e| e.pos == dispenser && e.event_type == 1001).count();
    assert_eq!(click_fail(&c), 1, "the player next to the dispenser gets the redstone-driven event");
    assert_eq!(click_fail(&o), 1, "a watcher gets the redstone-driven event");
}
