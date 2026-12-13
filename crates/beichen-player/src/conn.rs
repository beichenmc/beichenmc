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

/// Keepalive bookkeeping (`ServerCommonPacketListenerImpl.keepAlive*` + Paper
/// multi-pending queue): every 15 s (`INTERVAL_MS`) we send a fresh challenge id;
/// up to 4 outstanding challenges are tracked in FIFO order so a delayed reply
/// arriving just after the next challenge does not trigger a false mismatch kick;
/// an unanswered challenge older than 30 s (`TIMEOUT_MS`) disconnects.
#[derive(Default)]
pub struct KeepAliveState {
    /// Most recently sent outstanding keepalive id (0 = none).
    pub pending_id: i64,
    /// ms timestamp (`millis()`) when `pending_id` was sent.
    pub sent_ms: i64,
    /// Whether at least one response is outstanding.
    pub pending: bool,
    /// Round-trip latency estimate in ms (shown in the tab list).
    pub latency: i32,
    /// Ticks since the last packet from this client (kept for parity with
    /// the vanilla `lastSeen` guard — never used to gate keepalives).
    pub idle_ticks: u32,
    /// ms timestamp when the last keepalive challenge was sent (0 = arm on first tick).
    pub last_sent_ms: i64,
    /// Bounded FIFO queue of outstanding `(challenge_id, sent_ms)` pairs.
    pending_ids: [(i64, i64); 4],
    pending_len: u8,
}

impl KeepAliveState {
    /// Interval between outbound keepalive challenges (15 s).
    pub const INTERVAL_MS: i64 = 15_000;
    /// Maximum time a keepalive challenge may remain unanswered before disconnect (30 s).
    pub const TIMEOUT_MS: i64 = 30_000;

    /// FIFO order matters: a reply to the oldest challenge can already be
    /// in flight when the new worker adopts the connection.
    pub fn pending_challenges(&self) -> [Option<(i64, i64)>; 4] {
        let mut entries = [None; 4];
        if self.pending_len == 0 && self.pending {
            entries[0] = Some((self.pending_id, self.sent_ms));
        } else {
            for (dst, &pair) in entries.iter_mut().zip(&self.pending_ids[..self.pending_len as usize]) {
                *dst = Some(pair);
            }
        }
        entries
    }

    /// Record a newly sent keepalive challenge `(id, now_ms)`.
    pub fn record_sent(&mut self, id: i64, now_ms: i64) {
        let len = self.pending_len as usize;
        if len < self.pending_ids.len() {
            self.pending_ids[len] = (id, now_ms);
            self.pending_len = (len + 1) as u8;
        } else {
            self.pending_ids.copy_within(1.., 0);
            self.pending_ids[self.pending_ids.len() - 1] = (id, now_ms);
        }
        self.pending = true;
        self.pending_id = id;
        self.sent_ms = now_ms;
        self.last_sent_ms = now_ms;
    }

    /// Timestamp (`millis()`) of the oldest unanswered keepalive challenge, if any.
    pub fn oldest_pending_ms(&self) -> Option<i64> {
        if self.pending_len > 0 {
            Some(self.pending_ids[0].1)
        } else {
            self.pending.then_some(self.sent_ms)
        }
    }

    /// True if the oldest unanswered keepalive has exceeded [`Self::TIMEOUT_MS`] (30 s).
    pub fn is_timed_out(&self, now_ms: i64) -> bool {
        self.oldest_pending_ms()
            .is_some_and(|sent| now_ms.saturating_sub(sent) >= Self::TIMEOUT_MS)
    }

    /// True when it is time to send the next keepalive challenge.
    /// On the first call after join (`last_sent_ms == 0`), arms the timer to `now_ms`
    /// so freshly joined players are not challenged immediately during join chunk bursts.
    pub fn should_send(&mut self, now_ms: i64) -> bool {
        if self.last_sent_ms == 0 {
            self.last_sent_ms = now_ms;
            return false;
        }
        now_ms.saturating_sub(self.last_sent_ms) >= Self::INTERVAL_MS
    }

    /// Match an inbound `ServerboundPlay::KeepAlive(id)` against any outstanding
    /// challenge, returning the `sent_ms` of the matched challenge on success.
    /// Older challenges preceding the matched one in FIFO order are cleared too.
    pub fn answer_with_sent_ms(&mut self, id: i64) -> Option<i64> {
        let len = self.pending_len as usize;
        if len > 0 {
            if let Some(pos) = self.pending_ids[..len].iter().position(|&(cid, _)| cid == id) {
                let matched_sent = self.pending_ids[pos].1;
                let remaining = len - (pos + 1);
                if remaining > 0 {
                    self.pending_ids.copy_within((pos + 1)..len, 0);
                }
                self.pending_len = remaining as u8;
                if remaining > 0 {
                    let (last_id, last_ms) = self.pending_ids[remaining - 1];
                    self.pending = true;
                    self.pending_id = last_id;
                    self.sent_ms = last_ms;
                } else {
                    self.pending = false;
                }
                return Some(matched_sent);
            }
            return None;
        }
        // Compatibility fallback for callers/tests setting `pending`/`pending_id` directly.
        if self.pending && id == self.pending_id {
            self.pending = false;
            return Some(self.sent_ms);
        }
        None
    }

    /// `handleKeepAlive` (`ServerCommonPacketListenerImpl`): a response echoing an outstanding id clears it.
    /// Anything else, including a response with nothing pending, is refused; vanilla answers that with a timeout
    /// disconnect.
    pub fn answer(&mut self, id: i64) -> bool {
        self.answer_with_sent_ms(id).is_some()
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

    #[test]
    fn keepalive_multi_pending_queue_and_30s_timeout() {
        let mut ka = KeepAliveState::default();
        // First tick arms the timer without challenging immediately during join chunk bursts.
        assert!(!ka.should_send(1_000));
        assert!(!ka.should_send(15_999));
        assert!(ka.should_send(16_000));
        ka.record_sent(101, 16_000);
        assert!(ka.pending);
        assert!(!ka.is_timed_out(31_000), "15s elapsed must not time out before 30s");

        // Second challenge goes out at +15s while first is still in flight.
        assert!(ka.should_send(31_000));
        ka.record_sent(202, 31_000);
        assert!(!ka.is_timed_out(45_999));
        assert!(ka.is_timed_out(46_000), "30s since oldest unanswered challenge times out");

        // Delayed reply to the first challenge still matches and leaves the second pending.
        assert_eq!(ka.answer_with_sent_ms(101), Some(16_000));
        assert!(ka.pending);
        assert!(!ka.is_timed_out(46_000), "remaining challenge is only 15s old");

        // Replying to the second challenge clears pending cleanly.
        assert_eq!(ka.answer_with_sent_ms(202), Some(31_000));
        assert!(!ka.pending);
        assert!(!ka.is_timed_out(100_000));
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
