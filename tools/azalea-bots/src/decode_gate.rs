//! The decode gate: a run fails when Azalea drops a packet it could not decode.
//!
//! Azalea never hands a decode failure to the caller. `read_packets` in
//! `azalea-client` logs it as an ERROR event (`Error reading packet: ...`) and
//! moves on to the next frame, so a bot can report PASS while the wire carries
//! packets this client does not understand. The Node harness gets the same
//! signal by wrapping `deserializer.parsePacketBuffer`; here a tracing layer
//! (installed through `LogPlugin::custom_layer`) collects those ERROR events,
//! and `Result::finish` turns any of them into a `client_decode_errors` FAIL.
//!
//! Attribution: the event is emitted while `read_packets` works through one
//! bot's connection, but it carries no entity, so the layer cannot tell which
//! bot produced it. [`attribute`] runs right after `read_packets` each frame and
//! names every bot whose connection is alive at that point. With one bot in the
//! run that is exact; with several, the record lists the candidates. An error
//! still unflushed when the run ends is recorded as `unattributed`.

use std::fmt::Debug;

use azalea_client::account::Account;
use azalea_client::connection::RawConnection;
use azalea_entity::LocalEntity;
use bevy_app::App;
use bevy_ecs::prelude::{Query, With};
use bevy_log::BoxedLayer;
use bevy_log::tracing::Event;
use bevy_log::tracing::Level;
use bevy_log::tracing::Subscriber;
use bevy_log::tracing::field::{Field, Visit};
use bevy_log::tracing_subscriber::Layer;
use bevy_log::tracing_subscriber::layer::Context;
use parking_lot::Mutex;

use crate::result::DecodeError;

/// Most raw messages waiting for a flush, and most errors kept for one run.
/// Past the cap the run has already failed on the first error, so the rest
/// only lose their count.
const CAP: usize = 1024;

#[derive(Default)]
struct Gate {
    /// Raw Azalea ERROR messages not yet attributed to a bot.
    pending: Vec<String>,
    /// Attributed decode errors, drained by [`take_errors`].
    errors: Vec<DecodeError>,
}

static GATE: Mutex<Gate> = Mutex::new(Gate {
    pending: Vec::new(),
    errors: Vec::new(),
});

/// `LogPlugin::custom_layer`: the layer that watches Azalea's read errors.
pub fn layer(_app: &mut App) -> Option<BoxedLayer> {
    Some(Box::new(DecodeLayer))
}

struct DecodeLayer;

impl<S: Subscriber> Layer<S> for DecodeLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let azalea = meta.target().starts_with("azalea_client")
            || meta.target().starts_with("azalea_protocol");
        if *meta.level() != Level::ERROR || !azalea {
            return;
        }
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let Some(message) = visitor.message else {
            return;
        };
        if is_packet_read_error(&message) {
            let mut gate = GATE.lock();
            if gate.pending.len() < CAP {
                gate.pending.push(message);
            }
        }
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: Option<String>,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        }
    }
}

/// Packet decode failures, but not stream-level failures. A socket error or a
/// closed connection is a disconnect (Azalea drops the connection and reports
/// it through `Event::Disconnect`), not a packet the client failed to understand.
fn is_packet_read_error(message: &str) -> bool {
    let read_error = message.contains("Error reading packet")
        || message.contains("Error reading injected packet");
    const STREAM_LEVEL: [&str; 4] = [
        "IoError",
        "ConnectionClosed",
        "ConnectionReset",
        "FrameSplitter { source: Io",
    ];
    read_error && !STREAM_LEVEL.iter().any(|needle| message.contains(needle))
}

/// The packet name in an Azalea read error. Decode failures print
/// `Error reading packet <name> (id <n>): ...` and leftover bytes print
/// `Leftover data after reading packet <name>: ...`; anything else (an unknown
/// id, a decompression failure) names no packet.
fn packet_name(message: &str) -> &str {
    const PARSE: &str = "Error reading packet ";
    const LEFTOVER: &str = "Leftover data after reading packet ";
    if let Some(i) = message.find(PARSE) {
        let rest = &message[i + PARSE.len()..];
        if let Some(end) = rest.find(" (id ") {
            return &rest[..end];
        }
    }
    if let Some(i) = message.find(LEFTOVER) {
        let rest = &message[i + LEFTOVER.len()..];
        return rest.split(':').next().unwrap_or("unknown").trim();
    }
    "unknown"
}

fn push_error(errors: &mut Vec<DecodeError>, error: DecodeError) {
    if errors.len() < CAP {
        errors.push(error);
    }
}

/// Runs in `PreUpdate` after `read_packets`: attributes the errors that frame
/// produced to the bots whose connections are alive, and keeps them for the run.
pub fn attribute(connections: Query<(&Account, &RawConnection), With<LocalEntity>>) {
    let mut gate = GATE.lock();
    if gate.pending.is_empty() {
        return;
    }
    let mut bots = Vec::new();
    let mut states: Vec<String> = Vec::new();
    for (account, conn) in &connections {
        if conn.is_alive() {
            bots.push(account.username().to_owned());
            let state = format!("{:?}", conn.state).to_lowercase();
            if !states.contains(&state) {
                states.push(state);
            }
        }
    }
    let bot = if bots.is_empty() {
        "unattributed".to_owned()
    } else {
        bots.join(",")
    };
    let state = if states.is_empty() {
        "unknown".to_owned()
    } else {
        states.join(",")
    };
    let pending = std::mem::take(&mut gate.pending);
    for message in pending {
        let packet = packet_name(&message).to_owned();
        push_error(
            &mut gate.errors,
            DecodeError {
                bot: bot.clone(),
                state: state.clone(),
                packet,
                error: message,
            },
        );
    }
}

/// Every decode error of the run. Errors still waiting for a flush are
/// recorded as unattributed, so nothing read before `finish` is lost.
pub fn take_errors() -> Vec<DecodeError> {
    let mut gate = GATE.lock();
    let pending = std::mem::take(&mut gate.pending);
    for message in pending {
        let packet = packet_name(&message).to_owned();
        push_error(
            &mut gate.errors,
            DecodeError {
                bot: "unattributed".to_owned(),
                state: "unknown".to_owned(),
                packet,
                error: message,
            },
        );
    }
    std::mem::take(&mut gate.errors)
}
