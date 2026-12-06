//! Player-facing extension methods on `net::ConnHandle` + keepalive state.
//!
//! Two send paths (ARCHITECTURE.md §Runtime model):
//! - `send`/`send_shared` push `OutMsg::Frame` — the packet is fully framed
//!   (length + compression) by the tick thread using the connection's own
//!   compression threshold, then the writer task just writes bytes.
//! - `disconnect` queues a play-state `disconnect` packet then a `Close`.

use bytes::Bytes;

use mc_protocol::text::Text;
use mc_protocol::{Encode, PacketId};

use beichen_net::ConnHandle;

/// Convenience methods tick code uses on `Arc<ConnHandle>`/`&ConnHandle`.
pub trait ConnExt {
    /// Encode `pkt` and queue a fully-framed packet for this connection.
    fn send(&self, id: PacketId, pkt: &impl Encode);
    /// Queue a shared, already-encoded packet body (`body` = payload only,
    /// no leading VarInt — `codec::encode_frame` prepends the id).
    fn send_shared(&self, id: PacketId, body: Bytes);
    /// Queue bytes already framed by `net::frame_one`/`frame_fill` (shared
    /// fan-out — no re-encode or re-framing per viewer).
    fn send_frame(&self, frame: &Bytes);
    /// Play-state disconnect (`ClientboundDisconnectPacket` = NBT text).
    fn disconnect(&self, reason: &str);
    /// Play-state disconnect with a chat component reason
    /// (`ServerGamePacketListenerImpl.disconnect(Component)` — kick messages
    /// vanilla sends as `Component.translatable` keys).
    fn disconnect_text(&self, reason: Text);
}

impl ConnExt for ConnHandle {
    fn send(&self, id: PacketId, pkt: &impl Encode) {
        // TickPerf: the per-packet `body` + `out` Vecs were the dominant
        // tick-thread allocation (hundreds of move/entity packets per tick).
        // Reuse the tick thread's scratch buffers; `encode_frame` already
        // reuses its inner/compressor scratch the same way.
        beichen_net::send_framed(self, id, |body| pkt.encode(body));
    }

    fn send_shared(&self, id: PacketId, body: Bytes) {
        beichen_net::send_shared(self, id, body);
    }

    fn send_frame(&self, frame: &Bytes) {
        beichen_net::send_frame(self, frame);
    }

    fn disconnect(&self, reason: &str) {
        self.disconnect_text(Text::literal(reason));
    }

    fn disconnect_text(&self, reason: Text) {
        // Queue the reason then cancel the writer, so a peer that stopped
        // reading cannot park `write_all` forever and pin the connection.
        self.queue_disconnect(mc_data::packets::play::clientbound::DISCONNECT, reason);
    }
}

/// Keepalive bookkeeping (`ServerCommonPacketListenerImpl.keepAlive*`):
/// every 15 s (`KEEPALIVE_INTERVAL` = 300 ticks) we send a random id; the
/// round trip measures `latency`; a pending keepalive older than 30 s
/// (`keepAlivePending`) disconnects.
#[derive(Default)]
pub struct KeepAliveState {
    /// Outstanding keepalive id (0 = none).
    pub pending_id: i64,
    /// ms timestamp (`millis()`) when the pending keepalive was sent.
    pub sent_ms: i64,
    /// Whether a response is outstanding.
    pub pending: bool,
    /// Round-trip latency estimate in ms (shown in the tab list).
    pub latency: i32,
    /// Ticks since the last packet from this client (kept for parity with
    /// the vanilla `lastSeen` guard — never used to gate keepalives).
    pub idle_ticks: u32,
}

impl KeepAliveState {
    /// `handleKeepAlive` (`ServerCommonPacketListenerImpl`): a response echoing the pending id clears it.
    /// Anything else, including a response with nothing pending, is refused; vanilla answers that with a timeout
    /// disconnect.
    pub fn answer(&mut self, id: i64) -> bool {
        if self.pending && id == self.pending_id {
            self.pending = false;
            return true;
        }
        false
    }
}

/// `net.minecraft.util.TickThrottler`: a count that a flood raises by `step` and each tick lowers by one. The action
/// is allowed while the count is below `threshold`.
pub struct TickThrottler {
    step: i32,
    threshold: i32,
    count: i32,
}

impl TickThrottler {
    pub const fn new(step: i32, threshold: i32) -> Self {
        Self { step, threshold, count: 0 }
    }

    pub fn increment(&mut self) {
        self.count = self.count.saturating_add(self.step);
    }

    pub fn tick(&mut self) {
        if self.count > 0 {
            self.count -= 1;
        }
    }

    pub fn is_under_threshold(&self) -> bool {
        self.threshold <= 0 || self.count < self.threshold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keepalive_answer_must_echo_the_pending_id() {
        let mut ka = KeepAliveState { pending: true, pending_id: 9, ..Default::default() };
        assert!(!ka.answer(8), "a mismatched id is refused");
        assert!(ka.pending, "a refused id does not clear the pending keepalive");
        assert!(ka.answer(9));
        assert!(!ka.pending);
        assert!(!KeepAliveState::default().answer(0), "an unsolicited response is refused");
    }

    /// `ServerGamePacketListenerImpl.dropSpamThrottler = TickThrottler(20, 1480)`: 74 creative drops are
    /// admitted in one tick, the 75th is refused, and one tick of decay admits another.
    #[test]
    fn creative_drop_throttle_admits_74_drops_per_burst() {
        let mut t = TickThrottler::new(20, 1480);
        let mut admitted = 0;
        for _ in 0..100 {
            if t.is_under_threshold() {
                t.increment();
                admitted += 1;
            }
        }
        assert_eq!(admitted, 74);
        t.tick();
        assert!(t.is_under_threshold());
    }
}
