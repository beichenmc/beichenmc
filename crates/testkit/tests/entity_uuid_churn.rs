//! Duplicate-UUID churn and lost entities across a chunk eviction.
//!
//! A player walks back over a chunk edge while the chunk beyond it is being
//! evicted. The staging soak of 2026-10-21 (and again 2026-10-22, 32
//! warnings in 15 minutes) logged `entity chunk … dropping duplicate UUID`
//! (`PersistentEntitySectionManager.addEntityUuid`,
//! `PersistentEntitySectionManager`): a load instantiated an
//! entity whose UUID a live entity already held. The same walk also lost the
//! chunk's entities: after the eviction stored them, the next load read no
//! file and came back empty.
//!
//! Vanilla keeps the chunk's load status LOADED while `processChunkUnload`
//! stores its live entities through `unloadEntity`, and removes
//! the status only after that store, so the next load reads the file
//! back. A visible chunk leaves the unload queue (`updateChunkStatus`,
//! ).
//!
//! The entities are armor stands: they neither move nor despawn, so every
//! change in their count is the persistence path's doing. The warning count
//! comes from a tracing layer installed for this thread; the server ticks on
//! the test thread.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_protocol::Text;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

const WALKER: &str = "Walker";
const STAND: &str = "minecraft:armor_stand";

/// Chunk (4,0) holds the walker's near position; the stands sit in chunk
/// (5,0), two chunks beyond the far position's view.
const NEAR: (f64, f64) = (64.5, 0.5);
const FAR: (f64, f64) = (0.5, 0.5);
const STANDS: usize = 4;
const CHUNK: ChunkPos = ChunkPos::new(5, 0);

/// Counts `dropping duplicate UUID` warnings.
#[derive(Clone, Default)]
struct DupWarnings(Arc<AtomicUsize>);

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for DupWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut msg = Message(String::new());
        event.record(&mut msg);
        if msg.0.contains("dropping duplicate UUID") {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// Whether the live stand `eid` carries the custom name `name`.
fn named(srv: &TestServer, eid: i32, name: &str) -> bool {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .and_then(|e| e.custom_name.as_ref())
        .is_some_and(|t| format!("{t:?}").contains(name))
}

fn rename(srv: &mut TestServer, eid: i32, name: &str) {
    let store = &mut srv.server.level_mut(Default::default()).entities;
    store.get_mut(eid).expect("stand live").custom_name = Some(Box::new(Text::literal(name)));
}

/// One eviction of the stands' chunk, caught at the tick it leaves the
/// world, then the walker steps straight back before the eviction's entity
/// read can have landed. Returns true when the eviction happened in bound.
fn evict_then_return(srv: &mut TestServer) -> bool {
    srv.tp(WALKER, FAR.0, 201.0, FAR.1);
    let mut evicted = false;
    for _ in 0..600 {
        srv.tick();
        if srv.server.overworld().world.chunk(CHUNK).is_none() {
            evicted = true;
            break;
        }
    }
    srv.tp(WALKER, NEAR.0, 201.0, NEAR.1);
    srv.tick_n(30);
    evicted
}

#[test]
fn walking_back_over_a_chunk_edge_across_evictions_keeps_every_entity_once() {
    let warns = DupWarnings::default();
    let subscriber = tracing_subscriber::registry().with(warns.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _client = FakeClient::connect(&mut srv, WALKER);
    srv.tp(WALKER, NEAR.0, 201.0, NEAR.1);
    for i in 0..STANDS {
        srv.summon(STAND, 88.5 + i as f64, 201.0, 0.5, "{NoGravity:1b}");
    }
    srv.tick_n(40);
    let stands = srv.eids_of(STAND);
    assert_eq!(stands.len(), STANDS, "the stands are live");
    // A renamed stand: the record it is stored with must come back after the
    // round trip (a stale payload would restore an older one).
    rename(&mut srv, stands[0], "Kept");
    srv.tick_n(2);

    let mut evictions = 0;
    for _ in 0..3 {
        if evict_then_return(&mut srv) {
            evictions += 1;
        }
        srv.tick_n(300);
    }

    let stands = srv.eids_of(STAND);
    assert!(evictions > 0, "the chunk must have been evicted at least once");
    assert_eq!(stands.len(), STANDS, "every stand exists exactly once, after every eviction");
    assert_eq!(
        warns.0.load(Ordering::SeqCst),
        0,
        "no load instantiates a live entity again (dropping duplicate UUID)"
    );
    assert!(
        stands.iter().any(|&e| named(&srv, e, "Kept")),
        "the renamed stand keeps its stored name across the round trip"
    );
}
