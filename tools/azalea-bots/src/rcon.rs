//! Minimal Source RCON client, the Rust twin of `H.rconClient()` in
//! `tools/bots/lib/harness.js`.
//!
//! The scenarios need RCON for exactly the things the JS ones use it for:
//! stage a platform, `/tp` the bot, `/give`, and read authoritative server
//! state (`data get entity … Pos`/`Health`, `execute if block …`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

struct RawPacket {
    id: i32,
    kind: i32,
    body: String,
}

pub struct Rcon {
    stream: TcpStream,
    next_id: i32,
}

#[derive(Debug, Clone)]
pub struct RconError(pub String);

impl std::fmt::Display for RconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for RconError {}
impl From<std::io::Error> for RconError {
    fn from(e: std::io::Error) -> Self {
        RconError(e.to_string())
    }
}

const SERVERDATA_AUTH: i32 = 3;
const SERVERDATA_AUTH_RESPONSE: i32 = 2;
const SERVERDATA_EXECCOMMAND: i32 = 2;

impl Rcon {
    pub fn connect(host: &str, port: u16, password: &str) -> Result<Self, RconError> {
        let stream = TcpStream::connect((host, port))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut rc = Rcon { stream, next_id: 1 };
        let auth_id = rc.send_raw(SERVERDATA_AUTH, password)?;
        // Vanilla (and Paper) send a SERVERDATA_RESPONSE_VALUE with an empty
        // body and id 1 before the SERVERDATA_AUTH_RESPONSE; only the latter
        // carries the id we asked with (-1 on a bad password).
        loop {
            let raw = rc.recv_raw()?;
            if raw.kind == SERVERDATA_AUTH_RESPONSE || raw.id == auth_id || raw.id == -1 {
                if raw.id == -1 {
                    return Err(RconError("RCON auth failed (bad password)".into()));
                }
                break;
            }
        }
        Ok(rc)
    }

    fn send(&mut self, kind: i32, body: &str) -> Result<i32, RconError> {
        self.send_raw(kind, body)
    }

    fn send_raw(&mut self, kind: i32, body: &str) -> Result<i32, RconError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut payload = Vec::new();
        payload.extend_from_slice(&id.to_le_bytes());
        payload.extend_from_slice(&kind.to_le_bytes());
        payload.extend_from_slice(body.as_bytes());
        payload.extend_from_slice(&[0, 0]);
        let mut framed = (payload.len() as i32).to_le_bytes().to_vec();
        framed.extend_from_slice(&payload);
        self.stream.write_all(&framed)?;
        Ok(id)
    }

    fn recv(&mut self) -> Result<(i32, String), RconError> {
        let raw = self.recv_raw()?;
        Ok((raw.id, raw.body))
    }

    fn recv_raw(&mut self) -> Result<RawPacket, RconError> {
        let mut len = [0u8; 4];
        self.stream.read_exact(&mut len)?;
        let n = i32::from_le_bytes(len);
        if !(10..=4 * 1024 * 1024).contains(&n) {
            return Err(RconError(format!("bad RCON frame length {n}")));
        }
        let mut data = vec![0u8; n as usize];
        self.stream.read_exact(&mut data)?;
        let id = i32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        let kind = i32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        let body = String::from_utf8_lossy(&data[8..n as usize - 2]).to_string();
        Ok(RawPacket { id, kind, body })
    }

    pub fn cmd(&mut self, command: &str) -> Result<String, RconError> {
        self.send(SERVERDATA_EXECCOMMAND, command)?;
        let (_, body) = self.recv()?;
        Ok(body)
    }

    pub fn cmds(&mut self, commands: &[&str]) -> Result<(), RconError> {
        for c in commands {
            self.cmd(c)?;
        }
        Ok(())
    }

    /// Wait until the server no longer has an entity for `name`.
    ///
    /// Repeating a scenario (or the whole suite) must not collide with the
    /// previous run: vanilla lets the new login in and kicks the *old* session
    /// ("You logged in from another location"), which leaves the fresh bot
    /// un-teleportable and the scenario failing at a random later step.
    pub fn wait_gone(&mut self, name: &str, timeout: std::time::Duration) -> Result<(), RconError> {
        let t0 = std::time::Instant::now();
        while t0.elapsed() < timeout {
            let r = self.cmd(&format!("data get entity {name} Pos"))?;
            if r.contains("No entity was found") {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Err(RconError(format!(
            "{name} still on the server after {timeout:?}"
        )))
    }

    /// `data get entity <name> Pos` → `[x, y, z]`, or None when the entity is
    /// absent / the reply is unparseable (same contract as `parsePos`).
    pub fn entity_pos(&mut self, name: &str) -> Option<[f64; 3]> {
        let s = self.cmd(&format!("data get entity {name} Pos")).ok()?;
        parse_pos_list(&s)
    }

    /// `data get entity <name> Health`.
    pub fn entity_health(&mut self, name: &str) -> Option<f64> {
        let s = self.cmd(&format!("data get entity {name} Health")).ok()?;
        parse_trailing_float(&s)
    }

    /// `execute if block x y z <block>` → "Test passed".
    ///
    /// Unused by the ported scenarios today (they read `data get`); kept
    /// because it is the cheapest authoritative block check for new ones.
    #[allow(dead_code)]
    pub fn if_block(&mut self, x: i32, y: i32, z: i32, block: &str) -> bool {
        self.cmd(&format!("execute if block {x} {y} {z} {block}"))
            .map(|r| r.contains("Test passed"))
            .unwrap_or(false)
    }
}

/// `[, 0.5d, 201.0d, 0.5d]` → `[0.5, 201.0, 0.5]`.
#[must_use]
pub fn parse_pos_list(s: &str) -> Option<[f64; 3]> {
    let start = s.find('[')?;
    let end = s[start..].find(']')? + start;
    let inner = &s[start + 1..end];
    let nums: Vec<f64> = inner
        .split(',')
        .filter_map(|p| {
            let p = p.trim().trim_end_matches(['d', 'f']).trim();
            if p.is_empty() { None } else { p.parse().ok() }
        })
        .collect();
    if nums.len() < 3 {
        return None;
    }
    Some([nums[0], nums[1], nums[2]])
}

/// `… Health: 13.5f` → `13.5`.
#[must_use]
pub fn parse_trailing_float(s: &str) -> Option<f64> {
    s.split_whitespace()
        .filter_map(|t| t.trim_end_matches(['f', 'd']).parse::<f64>().ok())
        .next_back()
}

/// `H.setupPlatform()`: bedrock at y=199, stone at y=200, air 201..215 over
/// x,z in [-15,15], then gamemode/clear/effect-clear and a settle tp.
///
/// Order matters for the same reason the JS comment gives: `fill` refuses
/// coordinates whose chunk is not resident, so the bot is teleported onto the
/// column first and the fill happens a beat later.
pub fn setup_platform(rc: &mut Rcon, names: &[&str]) -> Result<(), RconError> {
    for n in names {
        rc.cmd(&format!("tp {n} 0 201 0"))?;
    }
    std::thread::sleep(Duration::from_millis(500));
    rc.cmds(&[
        "fill -15 199 -15 15 199 15 minecraft:bedrock",
        "fill -15 200 -15 15 200 15 minecraft:stone",
        "fill -15 201 -15 15 215 15 minecraft:air",
        "difficulty normal",
        "weather clear",
        "time set 6000",
    ])?;
    for n in names {
        rc.cmds(&[
            &format!("gamemode survival {n}"),
            &format!("clear {n}"),
            &format!("effect clear {n}"),
        ])?;
    }
    std::thread::sleep(Duration::from_millis(500));
    for n in names {
        rc.cmd(&format!("tp {n} 0 201 0"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_java_double_list() {
        assert_eq!(
            parse_pos_list("Bot has the following entity data: [0.5d, 201.0d, -3.25d]"),
            Some([0.5, 201.0, -3.25])
        );
    }

    #[test]
    fn parses_float_suffix_variants() {
        assert_eq!(parse_trailing_float("… Health: 13.5f"), Some(13.5));
        assert_eq!(parse_trailing_float("… Health: 20.0"), Some(20.0));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_pos_list("No entity was found"), None);
    }
}
