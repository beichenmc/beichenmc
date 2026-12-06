//! The server's console formatter (plan item 7, `docs/plan/next-iterations.md`).
//!
//! stdout gets the short, readable layout:
//!
//! ```text
//! [14:23:05] INFO  [net] listening on 127.0.0.1:25600
//! [14:23:05] WARN  [server] tick running behind by 60 ms
//! [14:23:05] INFO  [chat] <Steve> hola
//! [14:23:05] INFO  [cmd] There are 3 of a max of 20 players online
//! ```
//!
//! * short **local** time `[HH:MM:SS]`;
//! * the level padded to five columns, coloured when colour is on;
//! * a short source tag instead of the module path ([`tag_for`]);
//! * chat and command lines tagged apart ([`Kind`]);
//! * ANSI only when stdout is a terminal, `BEICHEN_CONSOLE_COLOR=1|always`, or
//!   `beichen.console.color: always` in `beichenmc.yml` — Pterodactyl's console
//!   renders ANSI but never gives the container a tty, so its setting is the
//!   env var or the YAML key. `NO_COLOR` and `never` force plain output.
//!
//! `logs/latest.log` keeps the full detail: the default `tracing` layout (UTC
//! timestamp with microseconds, level, full module path) and no ANSI, which is
//! also what the perf tooling parses ([`crate::fswriter`]).
//!
//! RUST_LOG still wins: `main` builds the `EnvFilter` from the environment and
//! only falls back to `info`.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::{Event, Subscriber};
use tracing_subscriber::fmt::format::{FormatFields, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent};
use tracing_subscriber::registry::LookupSpan;

/// ANSI SGR codes used by the console layout.
mod ansi {
    pub const RESET: &str = "\x1b[0m";
    pub const DIM: &str = "\x1b[2m";
    pub const RED: &str = "\x1b[31m";
    pub const YELLOW: &str = "\x1b[33m";
    pub const GREEN: &str = "\x1b[32m";
    pub const CYAN: &str = "\x1b[36m";
    pub const MAGENTA: &str = "\x1b[35m";
}

/// How a line reads: chat and command lines are tagged apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An ordinary system line.
    System,
    /// Player chat (`<Steve> hola`, team chat).
    Chat,
    /// A dispatched command's output.
    Command,
}

impl Kind {
    /// The tag a line of this kind shows.
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Chat => "chat",
            Kind::Command => "cmd",
            Kind::System => "",
        }
    }
}

/// Tracing's module path for chat lines (`chat::team_message`, the vanilla `/teammsg` log).
const CHAT_TARGET: &str = "beichen_server::chat";
/// Tracing's module path for console/RCON command output (`console::read_lines`).
const COMMAND_TARGET: &str = "beichen_server::console";

/// The kind of a tracing event by its module path.
pub fn kind_of(target: &str) -> Kind {
    if target == CHAT_TARGET {
        Kind::Chat
    } else if target == COMMAND_TARGET {
        Kind::Command
    } else {
        Kind::System
    }
}

/// The short source tag of a module path:
///
/// | prefix | tag |
/// |---|---|
/// | `beichen_net` | `net` |
/// | `mc_worldgen`, `beichen_world` | `world` |
/// | `beichen_server::server`/`tick`/`profile` | `server` |
/// | `beichen_server::plugins` | `plugin` (the message carries `[uhc]`) |
/// | any other crate | that crate's own name |
///
/// A plugin's `logger.info/warn` lines already carry `[uhc]` in their message
/// (`crates/server/src/plugins/api/log.rs`), so the tag stays `plugin` and the
/// plugin name is not duplicated.
pub fn tag_for(target: &str) -> &str {
    let (crate_name, module) = match target.split_once("::") {
        Some((crate_name, module)) => (crate_name, Some(module)),
        None => (target, None),
    };
    match crate_name {
        "beichen_net" => "net",
        "beichen_world" | "mc_worldgen" => "world",
        "beichen_plugin_bridge" => "plugin",
        "beichen_server" => match module.and_then(|m| m.split("::").next()) {
            Some("plugins") => "plugin",
            Some("server" | "tick" | "profile") | None => "server",
            Some(other) => other,
        },
        other => other,
    }
}

/// The console colour setting (`beichen.console.color` in `beichenmc.yml`),
/// owned by `beichen-paper` so the knob and the renderer agree on one type.
pub use beichen_paper::ConsoleColor as ColorPreference;

/// The colour preference in force (set by `main` before logging starts).
static COLOR: std::sync::OnceLock<ColorPreference> = std::sync::OnceLock::new();

/// Set the process-wide colour preference. Called once, by `main`.
pub fn set_color_preference(pref: ColorPreference) {
    let _ = COLOR.set(pref);
}

/// Whether ANSI colours reach stdout now.
pub fn color_enabled() -> bool {
    COLOR.get().copied().unwrap_or_default().enabled()
}

/// The coloured, five-column level field.
fn level_field(level: &str, color: bool) -> String {
    let code = match level {
        "ERROR" => ansi::RED,
        "WARN" => ansi::YELLOW,
        "INFO" => ansi::GREEN,
        "DEBUG" => ansi::CYAN,
        "TRACE" => ansi::MAGENTA,
        _ => "",
    };
    let padded = format!("{level:<5}");
    if color && !code.is_empty() {
        format!("{code}{padded}{}", ansi::RESET)
    } else {
        padded
    }
}

/// `HH:MM:SS` of `t` in local time, the way vanilla's console prints it.
fn local_hms(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let tod = (secs + local_offset_secs(secs)).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", tod / 3600, (tod % 3600) / 60, tod % 60)
}

/// The local UTC offset (seconds east of UTC) of `epoch_secs`.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "android"
))]
fn local_offset_secs(epoch_secs: i64) -> i64 {
    let t: libc::time_t = match libc::time_t::try_from(epoch_secs) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    // SAFETY: `tm` is an all-zeroes C `libc::tm` matching the platform's exact
    // libc ABI, `&t` outlives the call, and `localtime_r` is thread-safe.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            0
        } else {
            i64::from(tm.tm_gmtoff)
        }
    }
}

/// Fallback for non-BSD/GNU targets (e.g. Windows): UTC, like the old default formatter.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    target_os = "android"
)))]
fn local_offset_secs(_epoch_secs: i64) -> i64 {
    0
}

/// The console's `FormatEvent`: `[HH:MM:SS] LEVEL [tag] message fields…`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConsoleFormat;

impl<S, N> FormatEvent<S, N> for ConsoleFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let meta = event.metadata();
        let color = color_enabled();
        let level = meta.level().as_str();
        let target = meta.target();
        let kind = kind_of(target);
        write!(writer, "[{}] {} ", local_hms(SystemTime::now()), level_field(level, color))?;
        let tag = if kind == Kind::System { tag_for(target) } else { kind.tag() };
        let code = match kind {
            Kind::Chat => ansi::CYAN,
            Kind::Command => ansi::MAGENTA,
            Kind::System => ansi::DIM,
        };
        if color {
            write!(writer, "{code}[{tag}]{} ", ansi::RESET)?;
        } else {
            write!(writer, "[{tag}] ")?;
        }
        // The message and every `key=value` field, exactly as `tracing`'s own
        // `DefaultFields` renders them (`plugin=meetups file="…"`), so log
        // scanners keep matching.
        ctx.format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_follow_the_plan_map() {
        assert_eq!(tag_for("beichen_net::rcon"), "net");
        assert_eq!(tag_for("beichen_net"), "net");
        assert_eq!(tag_for("mc_worldgen::chunkgen::cache"), "world");
        assert_eq!(tag_for("beichen_world::chunkio"), "world");
        assert_eq!(tag_for("beichen_server::server"), "server");
        assert_eq!(tag_for("beichen_server::tick::label"), "server");
        assert_eq!(tag_for("beichen_server::profile"), "server");
        assert_eq!(tag_for("beichen_server::plugins::api::log"), "plugin");
        assert_eq!(tag_for("beichen_plugin_bridge::api::log"), "plugin");
        assert_eq!(tag_for("beichen_server::chat"), "chat");
        assert_eq!(tag_for("beichen_server::console"), "console");
        assert_eq!(tag_for("mc_protocol::packets"), "mc_protocol");
        assert_eq!(tag_for("tracing"), "tracing");
    }

    #[test]
    fn chat_and_commands_are_tagged_apart() {
        assert_eq!(kind_of("beichen_server::chat"), Kind::Chat);
        assert_eq!(kind_of("beichen_server::console"), Kind::Command);
        assert_eq!(kind_of("beichen_server::server"), Kind::System);
        assert_eq!(Kind::Chat.tag(), "chat");
        assert_eq!(Kind::Command.tag(), "cmd");
    }

    #[test]
    fn the_colour_setting_parses_its_three_spellings() {
        assert_eq!(ColorPreference::parse("auto"), Ok(ColorPreference::Auto));
        assert_eq!(ColorPreference::parse("always"), Ok(ColorPreference::Always));
        assert_eq!(ColorPreference::parse("never"), Ok(ColorPreference::Never));
        assert!(ColorPreference::parse("sometimes").unwrap_err().contains("beichen.console.color"));
        assert_eq!(ColorPreference::default().as_str(), "auto");
    }

    /// The level field is five columns wide, coloured or not.
    #[test]
    fn the_level_field_pads_to_five_columns() {
        assert_eq!(level_field("INFO", false), "INFO ");
        assert_eq!(level_field("ERROR", false), "ERROR");
        assert_eq!(level_field("WARN", false), "WARN ");
        assert_eq!(level_field("INFO", true), "\x1b[32mINFO \x1b[0m");
        assert_eq!(level_field("WARN", true), "\x1b[33mWARN \x1b[0m");
    }
}
