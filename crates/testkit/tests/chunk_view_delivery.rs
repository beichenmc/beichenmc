//! Chunk delivery across teleports (playtest 2026-11-14 row 29: a whole chunk never loaded for a
//! player who stood in it after another player teleported to them).
//!
//! Oracle (vanilla `ChunkMap.applyChunkTrackingView` + `PlayerChunkSender`): a client's view is
//! `ChunkTrackingView.Positioned(center, viewDistance)`. A chunk is marked pending to send when it
//! enters the view and is ready (`ChunkMap.markChunkPendingToSend`, ChunkMap; a chunk
//! that becomes ready later is marked by `ChunkMap.onChunkReadyToSend`, ChunkMap). A
//! pending chunk is written exactly once (`LevelChunkWithLight`) and stays until it leaves the view
//! (`ForgetLevelChunk`). So, replaying one client's packets:
//!
//! 1. no chunk is written while the client still holds it (duplicate);
//! 2. every chunk of the view is held once the view has had time to load (missing);
//! 3. a view chunk that is ready is held within [`READY_BOUND`] ticks of becoming ready.
//!
//! The scenarios move one client ("Mover") between far-apart points while another ("Watcher")
//! stands still, and check the oracle on every tick.

use std::collections::{HashMap, HashSet};

use beichen_player::chunk_stream::TrackingView;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_protocol::packets::configuration as cfg;
use mc_protocol::packets::play_clientbound_world as wp;

/// Server ticks a view may take to reach the client after a teleport (the bound this probe has always used).
const SETTLE_TICKS: u64 = 240;
/// Wall-clock length of one probe tick: vanilla's 50 ms.
const TICK: std::time::Duration = std::time::Duration::from_millis(50);
/// Server ticks from a view chunk becoming ready to the client holding it.
const READY_BOUND: u64 = 40;

/// Teleport destinations for the mover (block coordinates): each hop leaves the previous view.
const HOPS: [(f64, f64); 10] = [
    (640.5, 640.5),
    (-320.5, 96.5),
    (48.5, -400.5),
    (800.5, -800.5),
    (0.5, 0.5),
    (-960.5, 320.5),
    (1280.5, -64.5),
    (-1600.5, -1600.5),
    (320.5, 1280.5),
    (0.5, 0.5),
];
/// The chunk a block-coordinate position lies in (`Entity.chunkPosition`: block x >> 4).
fn chunk_of(x: f64, z: f64) -> ChunkPos {
    ChunkPos::new((x.floor() as i32) >> 4, (z.floor() as i32) >> 4)
}

/// The chunks one client holds, replayed from its packets: `LevelChunkWithLight` adds, `ForgetLevelChunk` removes.
#[derive(Default)]
struct Held {
    chunks: HashSet<ChunkPos>,
    duplicates: Vec<ChunkPos>,
}

impl Held {
    /// Applies the packets received since the last call, then clears the client's journal.
    fn apply(&mut self, c: &mut FakeClient) {
        for (id, body) in c.packets() {
            // Wire layout (`ClientboundLevelChunkWithLightPacket` writes `x`, `z` as ints;
            // `ClientboundForgetLevelChunkPacket` writes `ChunkPos.pack`). Neither type decodes.
            if id == wp::LevelChunkWithLight::ID {
                let x = i32::from_be_bytes(body[0..4].try_into().expect("chunk x"));
                let z = i32::from_be_bytes(body[4..8].try_into().expect("chunk z"));
                let pos = ChunkPos::new(x, z);
                if !self.chunks.insert(pos) {
                    self.duplicates.push(pos);
                }
            } else if id == wp::ForgetLevelChunk::ID {
                let packed = i64::from_be_bytes(body[0..8].try_into().expect("forget pos"));
                self.chunks.remove(&ChunkPos::new((packed & 0xffff_ffff) as i32, (packed >> 32) as i32));
            }
        }
        c.clear_journal();
    }
}

/// One client's oracle state across ticks.
struct Viewer {
    name: &'static str,
    held: Held,
    /// View chunks that are ready and not yet held, with the tick they were first seen ready.
    ready_since: HashMap<ChunkPos, u64>,
}

impl Viewer {
    fn new(name: &'static str) -> Self {
        Self { name, held: Held::default(), ready_since: HashMap::new() }
    }

    /// The view the server holds for this client.
    fn view(&self, srv: &TestServer) -> TrackingView {
        srv.player(self.name).view
    }

    /// Chunks of the view the client does not hold.
    fn missing(&self, srv: &TestServer) -> Vec<ChunkPos> {
        let mut out = Vec::new();
        self.view(srv).for_each(|p| {
            if !self.held.chunks.contains(&p) {
                out.push(p);
            }
        });
        out
    }

    /// One tick of the oracle: applies the client's new packets, then checks [`READY_BOUND`] for every view
    /// chunk that is ready (sendable: `World::is_ticking`) and not held.
    fn observe(&mut self, srv: &TestServer, c: &mut FakeClient, tick: u64) {
        self.held.apply(c);
        let mut in_view = HashSet::new();
        self.view(srv).for_each(|p| {
            in_view.insert(p);
        });
        self.ready_since
            .retain(|p, _| in_view.contains(p) && !self.held.chunks.contains(p));
        for p in in_view {
            if !self.held.chunks.contains(&p) && srv.server.overworld().world.is_ticking(p) {
                self.ready_since.entry(p).or_insert(tick);
            }
        }
        for (p, since) in &self.ready_since {
            assert!(
                tick - since <= READY_BOUND,
                "{}: {p:?} was ready at tick {since} and is still not held at tick {tick} (bound {READY_BOUND})",
                self.name
            );
        }
    }
}

/// Both clients, the server, and each client's oracle state.
struct Session {
    srv: TestServer,
    watcher: FakeClient,
    mover: FakeClient,
    watch_view: Viewer,
    move_view: Viewer,
    tick: u64,
}

impl Session {
    fn new() -> Self {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let watcher = FakeClient::connect(&mut srv, "Watcher");
        srv.tp("Watcher", 0.5, 201.0, 0.5);
        let mover = FakeClient::connect(&mut srv, "Mover");
        srv.tp("Mover", 0.5, 201.0, 0.5);
        Self {
            srv,
            watcher,
            mover,
            watch_view: Viewer::new("Watcher"),
            move_view: Viewer::new("Mover"),
            tick: 0,
        }
    }

    /// One server tick at vanilla's 50 ms cadence, then both clients pump. Region reads and the poi prefetch run on
    /// their own threads, so a tick bound measured in unpaced ticks is a bound on a few hundred microseconds of
    /// wall time, which says nothing about them; at 50 ms a tick bound is the real-time bound the server has.
    fn step(&mut self) {
        self.srv.tick();
        std::thread::sleep(TICK);
        self.watcher.pump(&mut self.srv);
        self.mover.pump(&mut self.srv);
        self.tick += 1;
        self.watch_view.observe(&self.srv, &mut self.watcher, self.tick);
        self.move_view.observe(&self.srv, &mut self.mover, self.tick);
    }

    fn complete(&self) -> bool {
        self.watch_view.missing(&self.srv).is_empty() && self.move_view.missing(&self.srv).is_empty()
    }

    /// Ticks until the mover's view has moved to `center` and both views are complete, at most [`SETTLE_TICKS`].
    /// The server applies a teleport on a later tick, so straight after `tp` the view still holds the old centre and
    /// is complete: a settle that tested completeness alone returned at once, and the check then looked at the old view.
    fn settle_at(&mut self, center: ChunkPos) -> u64 {
        let start = self.tick;
        while (self.move_view.view(&self.srv).center != center || !self.complete()) && self.tick - start < SETTLE_TICKS {
            self.step();
        }
        self.tick - start
    }

    /// Asserts the oracle at a checkpoint: no duplicate writes, and every view chunk held.
    fn check(&self, step: usize) {
        for v in [&self.watch_view, &self.move_view] {
            assert!(
                v.held.duplicates.is_empty(),
                "step {step}: {} was sent chunks it already held (no forget in between): {:?}",
                v.name,
                v.held.duplicates
            );
            let missing = v.missing(&self.srv);
            assert!(
                missing.is_empty(),
                "step {step}: {} never received {} chunk(s) of its view at {:?}: {:?}",
                v.name,
                missing.len(),
                self.srv.player(v.name).view.center,
                &missing[..missing.len().min(16)]
            );
        }
    }
}

#[test]
fn every_chunk_in_view_reaches_both_clients_across_teleports() {
    let mut s = Session::new();
    let spawn = s.settle_at(ChunkPos::new(0, 0));
    assert!(spawn <= SETTLE_TICKS, "the spawn view loaded within {SETTLE_TICKS} ticks");
    s.check(0);
    for (i, (x, z)) in HOPS.iter().copied().enumerate() {
        s.srv.tp("Mover", x, 201.0, z);
        let used = s.settle_at(chunk_of(x, z));
        assert!(used <= SETTLE_TICKS, "step {}: the view settled in {used} ticks", i + 1);
        s.check(i + 1);
    }
}

/// Soak: the same route, every hop settles (early exit at completeness, bounded by [`SETTLE_TICKS`]), then keeps
/// observing for twice [`READY_BOUND`] more ticks, so a chunk sent late or sent twice is caught by the exactly-once
/// replay and the ready bound. Exactly-once is checked at every checkpoint.
#[test]
fn teleport_soak_every_ready_view_chunk_arrives_once_within_bound() {
    let mut s = Session::new();
    s.settle_at(ChunkPos::new(0, 0));
    for _ in 0..2 * READY_BOUND {
        s.step();
    }
    s.check(0);
    for (i, (x, z)) in HOPS.iter().copied().enumerate() {
        s.srv.tp("Mover", x, 201.0, z);
        let used = s.settle_at(chunk_of(x, z));
        assert!(used < SETTLE_TICKS, "step {}: the view settled in {used} ticks", i + 1);
        for _ in 0..2 * READY_BOUND {
            s.step();
        }
        s.check(i + 1);
    }
}

/// Forget packets the client has received since its journal was last cleared.
fn forgets(c: &FakeClient) -> usize {
    c.packets().iter().filter(|(id, _)| *id == wp::ForgetLevelChunk::ID).count()
}

/// A client that narrows its view distance gets neither `SetChunkCacheRadius` nor `SetChunkCacheCenter`.
///
/// Vanilla keeps a client's requested distance in `ServerPlayer.updateOptions` (ServerPlayer) and sends
/// no packet for it: the radius is broadcast only when the server's own distance changes
/// (`PlayerList.setViewDistance`, PlayerList), and `ChunkMap.applyChunkTrackingView` sends a center only
/// when the center moved (ChunkMap). The chunks beyond the narrowed view leave through the view diff alone.
#[test]
fn client_view_distance_change_sends_no_chunk_cache_radius_or_center() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The harness pins the server view distance to 2 (harness.rs:302). At 4, a client asking for 8 is clamped to 4
    // (`ChunkMap.getPlayerViewDistance`, ChunkMap), and asking for 3 then narrows it.
    srv.server.core.config.view_distance = 4;
    let mut c = FakeClient::connect(&mut srv, "Narrow");
    srv.tp("Narrow", 0.5, 201.0, 0.5);
    assert_eq!(srv.player("Narrow").view.view_distance, 4, "the join's request of 8 is clamped to the server's 4");
    // The teleport moves the view's center from the spawn chunk to the origin on a later server tick, and its
    // `SetChunkCacheCenter` must land before the journal is cleared, or the check below reads the teleport's packet.
    c.sync(&mut srv, 20);
    c.until(&mut srv, "the first view chunks received", 2000, |c| c.chunk_packets > 0);
    c.clear_journal();

    let information = cfg::ClientInformation {
        language: "en_us".into(),
        view_distance: 3,
        chat_visibility: 0,
        chat_colors: true,
        model_customisation: 0x7f,
        main_hand: 1,
        text_filtering_enabled: false,
        allows_listing: true,
        particle_status: 0,
    };
    c.send_client_options(&mut srv, information);
    c.sync(&mut srv, 3);
    assert_eq!(srv.player("Narrow").view.view_distance, 3, "the server applied the narrowed view distance");
    let stray: Vec<i32> = c
        .packets()
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| *id == wp::SetChunkCacheRadius::ID || *id == wp::SetChunkCacheCenter::ID)
        .collect();
    assert!(
        stray.is_empty(),
        "a view distance change sent {stray:?}; vanilla sends neither (ServerPlayer.updateOptions, ChunkMap.applyChunkTrackingView)"
    );
}

/// A dead player's view change sends no `ForgetLevelChunk`; a living player's does.
///
/// `PlayerChunkSender.dropChunk` forgets a chunk that was sent only while `player.isAlive()` (PlayerChunkSender),
/// and `LivingEntity.isAlive` is false at zero health (LivingEntity). A player on the death screen keeps
/// its connection, so moving it out of its view must drop the chunks without telling the client. The first phase is the
/// control: the same move by a living player does forget.
#[test]
fn dead_player_leaving_its_view_sends_no_forget() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "Fallen");
    srv.tp("Fallen", 0.5, 201.0, 0.5);
    c.until(&mut srv, "the first view chunks received", 2000, |c| c.chunk_packets > 0);

    // Phase 1, control: a living player leaving the view forgets the chunks it was sent.
    c.clear_journal();
    srv.tp("Fallen", 800.5, 201.0, 800.5);
    c.sync(&mut srv, 20);
    let living = forgets(&c);
    assert!(living > 0, "a living player leaving its view must forget the chunks it was sent");

    // Phase 2: back at the origin, with chunks sent again, then dead.
    c.clear_journal();
    srv.tp("Fallen", 0.5, 201.0, 0.5);
    c.until(&mut srv, "the origin view received again", 2000, |c| c.chunk_packets > 0);
    srv.cmd("kill Fallen");
    for _ in 0..40 {
        if srv.player("Fallen").dead {
            break;
        }
        c.sync(&mut srv, 1);
    }
    assert!(srv.player("Fallen").dead, "the kill command left the player alive");

    // Phase 3: the dead player moves out of the view it holds.
    c.clear_journal();
    srv.tp("Fallen", 800.5, 201.0, 800.5);
    c.sync(&mut srv, 20);
    assert_eq!(srv.player("Fallen").view.center, ChunkPos::new(50, 50), "the dead player's view moved");
    assert_eq!(forgets(&c), 0, "a dead player's view drop sent ForgetLevelChunk (vanilla dropChunk checks isAlive)");
}

/// A nearer pending chunk whose frame is still in flight is not passed by a
/// farther ready one — the wire order vanilla's `collectChunksToSend`
/// guarantees (`PlayerChunkSender`): its `pendingChunks` only
/// ever holds already-sendable chunks, so the client receives the
/// nearest-first prefix of them.
///
/// Setup: with the join view settled and held, a block edit invalidates the
/// centre chunk's pre-framed packet, and the centre plus a farther view
/// chunk are marked pending again (what `applyChunkTrackingView` would do).
/// The centre's frame job runs on the IO pool, so on the first tick after
/// marking it is in flight while the farther chunk's frame is cached. The
/// client must not receive the farther chunk while the nearer one is still
/// waiting — before the ordering fix (`Probe::Wait` ends the batch's
/// candidate walk) the farther chunk went out in that first batch.
#[test]
fn a_nearer_in_flight_chunk_is_not_passed_by_a_farther_ready_one() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule random_tick_speed 0");
    let mut c = FakeClient::connect(&mut srv, "Order");
    srv.tp("Order", 0.5, 201.0, 0.5);
    let want = (2 * srv.server.core.config.view_distance + 1).pow(2) as usize;
    c.until(&mut srv, "the whole view received", 2000, |c| c.chunk_packets as usize >= want);
    // `tp` consumes no ticks. The view re-centres on the player's chunk in the next server tick
    // (`ServerPlayer.checkMovement`, server.rs chunk-crossing block), and the sender orders by distance to that
    // chunk (`collectChunksToSend` uses `player.chunkPosition()`). So `near` is the player's chunk, and the test
    // waits until the whole view around it is held, instead of reading a centre the previous position left behind.
    let player_chunk = srv.player("Order").chunk_pos();
    let mut held = Held::default();
    for _ in 0..2000 {
        c.sync(&mut srv, 1);
        held.apply(&mut c);
        let view = srv.player("Order").view;
        let mut missing = 0;
        view.for_each(|p| {
            if !held.chunks.contains(&p) {
                missing += 1;
            }
        });
        if view.center == player_chunk && missing == 0 {
            break;
        }
    }
    let view = srv.player("Order").view;
    assert_eq!(view.center, player_chunk, "the view re-centred on the player's chunk");
    let near = view.center;
    let far = ChunkPos::new(view.center.x + view.view_distance - 1, view.center.z);

    // Invalidate the near chunk's pre-framed packet (any block edit does it:
    // `Chunk::set_block` → `invalidate_cache`). The next `framed_chunk` miss
    // queues a new frame job on the IO pool — in flight until a later tick.
    let block = mc_data::math::BlockPos::new(near.x * 16 + 8, 210, near.z * 16 + 8);
    let world = &mut srv.server.overworld_mut().world;
    assert!(
        world.set_block(block, mc_data::block::Block::from_name("minecraft:gold_block").unwrap().default_state()),
        "the marker write landed in the near chunk"
    );

    // Re-pend the two chunks (server-side `markChunkPendingToSend`), then run
    // exactly one send tick: with the near chunk's frame in flight, the far
    // chunk's cached frame must NOT be written ahead of it.
    {
        let sender = &mut srv.player_mut("Order").chunk_sender;
        sender.mark_pending(near);
        sender.mark_pending(far);
    }
    c.clear_journal();
    c.sync(&mut srv, 1);
    for (id, body) in c.packets() {
        if id == wp::LevelChunkWithLight::ID {
            let x = i32::from_be_bytes(body[0..4].try_into().expect("chunk x"));
            let z = i32::from_be_bytes(body[4..8].try_into().expect("chunk z"));
            assert_ne!(
                (x, z),
                (far.x, far.z),
                "the farther chunk was sent while a nearer pending chunk's frame was in flight"
            );
        }
    }

    // Once the near frame lands the near chunk goes first; the far one
    // follows (its own batch or a later one) — never before.
    c.until(&mut srv, "the near chunk resent", 200, |c| {
        c.packets().iter().any(|(id, body)| {
            *id == wp::LevelChunkWithLight::ID
                && i32::from_be_bytes(body[0..4].try_into().unwrap()) == near.x
                && i32::from_be_bytes(body[4..8].try_into().unwrap()) == near.z
        })
    });
    c.until(&mut srv, "the far chunk sent after the near one", 200, |c| {
        c.packets().iter().any(|(id, body)| {
            *id == wp::LevelChunkWithLight::ID
                && i32::from_be_bytes(body[0..4].try_into().unwrap()) == far.x
                && i32::from_be_bytes(body[4..8].try_into().unwrap()) == far.z
        })
    });
}

/// Regression guard for chunk-sent pairing: an entity summoned into a chunk the viewer does not hold yet is paired
/// once its chunk packet goes out, and never before it. Vanilla gates `ChunkMap.TrackedEntity.updatePlayer` on
/// `ChunkMap.isChunkTracked` (ChunkMap: in the view AND not pending in `PlayerChunkSender`), and
/// `ChunkMap.addEntity` pairs at spawn (ChunkMap). The port re-pairs the viewer on the tick its chunks are
/// written (`Server::player_tick_with`: `chunks_sent > 0` → `mark_viewer_dirty`, server.rs), the same tick
/// `PlayerChunkSender.sendNextChunks` removes them from pending (PlayerChunkSender).
/// This test passes on the existing mechanism; it was written to fail without it, and the summon-tick pairing
/// alone (no chunk-send trigger) would leave the zombie unpaired.
#[test]
fn summoned_entity_pairs_once_its_chunk_is_sent() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "Pairer");
    c.until(&mut srv, "spawn view complete", 300, |c| c.chunk_packets > 0);
    std::thread::sleep(TICK);
    let (tx, ty, tz) = (768.5, 100.0, 0.5);
    srv.tp("Pairer", tx, ty, tz);
    let zombie = srv.summon_plain("minecraft:zombie", tx + 1.0, ty, tz + 1.0);
    let col = chunk_of(tx + 1.0, tz + 1.0);
    assert!(
        !srv.player("Pairer").is_chunk_tracked(col),
        "the test needs the zombie's chunk untracked at the summon"
    );
    c.clear_journal();
    let mut chunk_tick = None;
    let mut spawn_tick = None;
    let max_ticks = 300u32;
    let deadline = std::time::Instant::now() + beichen_testkit::HANG_GUARD;
    for tick in 0..max_ticks {
        c.sync(&mut srv, 1);
        for (id, body) in c.packets() {
            if id == wp::LevelChunkWithLight::ID && chunk_tick.is_none() {
                let x = i32::from_be_bytes(body[0..4].try_into().expect("chunk x"));
                let z = i32::from_be_bytes(body[4..8].try_into().expect("chunk z"));
                if ChunkPos::new(x, z) == col {
                    chunk_tick = Some(tick);
                }
            }
        }
        if spawn_tick.is_none() && c.all::<wp::AddEntity>().iter().any(|p| p.id == zombie) {
            spawn_tick = Some(tick);
        }
        c.clear_journal();
        if chunk_tick.is_some() && spawn_tick.is_some() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "pairing probe hung");
    }
    assert!(chunk_tick.is_some(), "the zombie's chunk never reached the client in {max_ticks} ticks");
    assert!(
        spawn_tick.is_some(),
        "no AddEntity for the summoned zombie in {max_ticks} ticks — the chunk-sent pairing pass is missing"
    );
    assert!(
        spawn_tick >= chunk_tick,
        "the zombie was paired before its chunk went out (spawn at tick {spawn_tick:?}, chunk at {chunk_tick:?})"
    );
}

fn client_options_vd(view_distance: i8) -> cfg::ClientInformation {
    cfg::ClientInformation {
        language: "en_us".into(),
        view_distance,
        chat_visibility: 0,
        chat_colors: true,
        model_customisation: 0x7f,
        main_hand: 1,
        text_filtering_enabled: false,
        allows_listing: true,
        particle_status: 0,
    }
}

fn decode_cache_radius(body: &[u8]) -> i32 {
    use mc_protocol::Decode;
    let mut slice = body;
    mc_protocol::VarInt::decode(&mut slice).expect("SetChunkCacheRadius VarInt").0
}

#[test]
fn viewdistance_command_enforces_op_level_and_configured_max() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    assert_eq!(srv.server.core.knobs.beichen.view_distance.max, 12, "default max is 12");

    let initial = srv.server.core.config.view_distance;
    let query = srv.cmd("viewdistance");
    assert!(
        query.contains(&format!("{initial} chunks")) && query.contains("max: 12"),
        "query should report current and configured max, got: {query}"
    );

    // Above default max (12) returns an explicit error and does not silently clamp.
    let too_high = srv.cmd("viewdistance 13");
    assert!(
        too_high.contains("exceeds") && too_high.contains("12"),
        "setting above max must error clearly, got: {too_high}"
    );
    assert_eq!(srv.server.core.config.view_distance, initial);

    // Below minimum (2) fails without changing view distance.
    let too_low = srv.cmd("viewdistance 1");
    assert!(!too_low.is_empty());
    assert_eq!(srv.server.core.config.view_distance, initial);

    // Non-op and op level 1 players are refused; op level 2 succeeds.
    let mut c = FakeClient::connect(&mut srv, "OpCheck");
    c.sync(&mut srv, 4);
    let eid = srv.eid("OpCheck");
    for level in [0u8, 1u8] {
        let out = srv.server.run_command(Some(eid), "OpCheck", "viewdistance 6", level);
        assert!(
            out.contains("Unknown or incomplete command"),
            "op level {level} must not run /viewdistance: {out}"
        );
        assert_eq!(srv.server.core.config.view_distance, initial);
    }

    let ok = srv.server.run_command(Some(eid), "OpCheck", "viewdistance 6", 2);
    assert!(
        !ok.contains("Unknown") && !ok.contains("exceeds"),
        "op level 2 should succeed: {ok}"
    );
    assert_eq!(srv.server.core.config.view_distance, 6);
    assert_eq!(srv.server.core.knobs.server.view_distance, 6);

    // Raising the configured ceiling allows higher values up to the new cap.
    srv.server.core.knobs.beichen.view_distance.max = 16;
    let raised = srv.cmd("viewdistance 14");
    assert!(
        raised.contains("from 6 to 14"),
        "raising max to 16 should permit 14: {raised}"
    );
    assert_eq!(srv.server.core.config.view_distance, 14);

    let over_raised = srv.cmd("viewdistance 17");
    assert!(
        over_raised.contains("exceeds") && over_raised.contains("16"),
        "values over raised max 16 must still fail: {over_raised}"
    );
    assert_eq!(srv.server.core.config.view_distance, 14);
}

#[test]
fn viewdistance_command_expands_and_shrinks_live_views_respecting_client_slider() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.server.core.config.view_distance = 4;
    srv.server.core.knobs.server.view_distance = 4;

    let mut wide = FakeClient::connect(&mut srv, "Wide");
    let mut tight = FakeClient::connect(&mut srv, "Tight");
    srv.tp("Wide", 0.5, 201.0, 0.5);
    srv.tp("Tight", 0.5, 201.0, 0.5);
    wide.send_client_options(&mut srv, client_options_vd(10));
    tight.send_client_options(&mut srv, client_options_vd(3));
    wide.sync(&mut srv, 4);
    tight.sync(&mut srv, 4);

    assert_eq!(srv.player("Wide").view.view_distance, 4);
    assert_eq!(srv.player("Tight").view.view_distance, 3);

    let center = srv.player("Wide").view.center;
    let expected_at = |vd: i32| -> HashSet<ChunkPos> {
        let mut set = HashSet::new();
        TrackingView { center, view_distance: vd }.for_each(|c| {
            set.insert(c);
        });
        set
    };
    let view4 = expected_at(4);
    let view6 = expected_at(6);
    let view3 = expected_at(3);

    // Wait for Wide's initial vd=4 view to settle completely.
    let deadline = std::time::Instant::now() + beichen_testkit::HANG_GUARD;
    for _ in 0..SETTLE_TICKS {
        wide.sync(&mut srv, 1);
        tight.sync(&mut srv, 1);
        if view4.iter().all(|c| srv.player("Wide").chunk_sender.seen.contains(c)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(std::time::Instant::now() < deadline, "initial vd=4 settle hung");
    }
    assert!(
        view4.iter().all(|c| srv.player("Wide").chunk_sender.seen.contains(c)),
        "initial vd=4 view did not settle"
    );
    wide.clear_journal();
    tight.clear_journal();

    // --- Expand 4 -> 6 ---
    let out = srv.cmd("viewdistance 6");
    assert!(
        out.contains("from 4 to 6") && out.contains("1 player resized"),
        "expected only Wide to resize (Tight slider is 3), got: {out}"
    );
    assert_eq!(srv.server.core.config.view_distance, 6);
    assert_eq!(srv.server.core.knobs.server.view_distance, 6);
    assert_eq!(srv.player("Wide").view.view_distance, 6);
    assert_eq!(srv.player("Tight").view.view_distance, 3, "client slider must remain the cap");

    let mut wide_first_radius_idx: Option<usize> = None;
    let mut wide_first_chunk_idx: Option<usize> = None;
    let mut wide_seen_packets = 0usize;
    let mut tight_got_radius = false;
    let mut tight_extra_chunks = 0usize;

    let deadline = std::time::Instant::now() + beichen_testkit::HANG_GUARD;
    for _ in 0..SETTLE_TICKS {
        wide.sync(&mut srv, 1);
        tight.sync(&mut srv, 1);
        for (id, body) in wide.packets() {
            if id == wp::SetChunkCacheRadius::ID && decode_cache_radius(&body) == 6 {
                wide_first_radius_idx.get_or_insert(wide_seen_packets);
            } else if id == wp::LevelChunkWithLight::ID {
                wide_first_chunk_idx.get_or_insert(wide_seen_packets);
            }
            wide_seen_packets += 1;
        }
        for (id, body) in tight.packets() {
            if id == wp::SetChunkCacheRadius::ID && decode_cache_radius(&body) == 6 {
                tight_got_radius = true;
            } else if id == wp::LevelChunkWithLight::ID {
                tight_extra_chunks += 1;
            }
        }
        wide.clear_journal();
        tight.clear_journal();
        if view6.iter().all(|c| srv.player("Wide").chunk_sender.seen.contains(c)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(std::time::Instant::now() < deadline, "expanded vd=6 settle hung");
    }

    assert!(
        view6.iter().all(|c| srv.player("Wide").chunk_sender.seen.contains(c)),
        "Wide did not receive full expanded vd=6 view"
    );
    let r_idx = wide_first_radius_idx.expect("Wide must receive SetChunkCacheRadius(6)");
    let c_idx = wide_first_chunk_idx.expect("Wide must receive entering chunks after expand");
    assert!(
        r_idx < c_idx,
        "SetChunkCacheRadius(6) (pkt #{r_idx}) must precede first entering LevelChunkWithLight (pkt #{c_idx})"
    );
    assert!(tight_got_radius, "Tight must still receive server-wide SetChunkCacheRadius(6)");
    assert_eq!(tight_extra_chunks, 0, "Tight (slider 3) must not receive extra chunks when server expands 4->6");

    // --- Shrink 6 -> 3 ---
    wide.clear_journal();
    tight.clear_journal();
    let out = srv.cmd("viewdistance 3");
    assert!(
        out.contains("from 6 to 3") && out.contains("1 player resized"),
        "expected only Wide to shrink 6->3, got: {out}"
    );
    assert_eq!(srv.player("Wide").view.view_distance, 3);
    assert_eq!(srv.player("Tight").view.view_distance, 3);

    wide.sync(&mut srv, 4);
    tight.sync(&mut srv, 4);
    let mut forgot = 0usize;
    let mut last_forget_idx: Option<usize> = None;
    let mut shrink_radius_idx: Option<usize> = None;
    for (idx, (id, body)) in wide.packets().into_iter().enumerate() {
        if id == wp::ForgetLevelChunk::ID {
            forgot += 1;
            last_forget_idx = Some(idx);
        } else if id == wp::SetChunkCacheRadius::ID && decode_cache_radius(&body) == 3 {
            shrink_radius_idx = Some(idx);
        }
    }
    let expected_leaves = view6.difference(&view3).count();
    assert_eq!(forgot, expected_leaves, "Wide must forget every chunk leaving view(6) \\ view(3)");
    let sr_idx = shrink_radius_idx.expect("Wide must receive SetChunkCacheRadius(3)");
    let lf_idx = last_forget_idx.expect("Wide must receive ForgetLevelChunk on shrink");
    assert!(
        lf_idx < sr_idx,
        "ForgetLevelChunk (pkt #{lf_idx}) must precede SetChunkCacheRadius(3) (pkt #{sr_idx})"
    );
    let seen_set: HashSet<ChunkPos> = srv.player("Wide").chunk_sender.seen.iter().copied().collect();
    assert_eq!(
        seen_set,
        view3,
        "Wide seen set must converge exactly to view(3)"
    );
}

#[test]
fn mobcap_command_enforces_op_level_ceiling_and_updates_live_spawn_knobs() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "CapOp");
    c.sync(&mut srv, 4);
    let eid = srv.eid("CapOp");

    let query = srv.cmd("mobcap");
    assert!(query.contains("monsters=70"), "default monsters cap missing: {query}");
    assert!(query.contains("max: 128"), "default max cap missing: {query}");

    // OP levels 0 and 1 must be refused.
    for level in [0u8, 1] {
        let out = srv.server.run_command(Some(eid), "CapOp", "mobcap monsters 15", level);
        assert!(
            out.contains("Unknown or incomplete command"),
            "op level {level} must not run /mobcap: {out}"
        );
    }

    // OP level 2 updates live cap immediately (including when paper-world overrode it).
    if let Some(lk) = srv.server.core.level_knobs.get_mut(0).and_then(|o| o.as_mut()) {
        lk.paper_world.spawn_limits.monster = 25;
    }
    let ok = srv.server.run_command(Some(eid), "CapOp", "mobcap monsters 12", 2);
    assert!(
        !ok.contains("Unknown") && !ok.contains("exceeds"),
        "op level 2 should succeed, got: {ok}"
    );
    assert_eq!(srv.server.mob_cap("monsters"), Some(12));
    assert_eq!(srv.server.core.knobs.bukkit.spawn_limits.monsters, 12);
    if let Some(lk) = srv.server.core.level_knobs.first().and_then(|o| o.as_ref()) {
        assert_eq!(lk.paper_world.spawn_limits.monster, 12);
    }

    // Above configured max (128) errors rather than silently clamping.
    let over = srv.cmd("mobcap monsters 200");
    assert!(over.contains("exceeds the configured maximum of 128"), "expected max error: {over}");
    assert_eq!(srv.server.mob_cap("monsters"), Some(12));

    // Raising beichen.mob-cap.max allows higher values.
    srv.server.core.knobs.beichen.mob_cap.max = 250;
    let raised = srv.cmd("mobcap monsters 180");
    assert!(raised.contains("from 12 to 180"), "expected raised cap to apply: {raised}");
    assert_eq!(srv.server.mob_cap("monsters"), Some(180));
}
