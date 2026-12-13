//! Source RCON (Valve) listener — runs commands through the same dispatcher
//! as in-game `chat_command` with op level 4, used by test harnesses.
//!
//! Protocol: `i32 length | i32 requestId | i32 type | u8[] payload |
//! 0x00 0x00`. Types: 3 = `SERVERDATA_AUTH`, 2 = `SERVERDATA_EXECCOMMAND`,
//! 0 = `SERVERDATA_RESPONSE_VALUE`, auth response type 2. Failed auth returns
//! requestId -1.

use std::sync::Arc;
use std::time::Duration;

use bytes::{Buf, BufMut, BytesMut};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};

use crate::config::RconConfig;

use super::NetShared;

const TYPE_AUTH: i32 = 3;
const TYPE_COMMAND: i32 = 2;
const TYPE_RESPONSE: i32 = 0;
const TYPE_AUTH_RESPONSE: i32 = 2;
const MAX_PACKET: usize = 4096;
/// Replies are cut into response frames of at most this many UTF-16 units (`RconClient.sendCmdResponse`,
/// `RconClient`).
const RESPONSE_PART_UNITS: usize = 4096;
/// Most RCON clients connected at once. Vanilla starts a thread per client with no cap (`RconThread`); a test harness
/// needs a handful, so the cap sits far above that.
const MAX_CLIENTS: usize = 32;
/// A client silent this long is dropped. Vanilla waits forever (`RconClient`, `setSoTimeout(0)`); the bound
/// keeps a stalled client from holding one of the `MAX_CLIENTS` slots indefinitely.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Run the RCON listener until shutdown or hot-restart quiesce.
pub async fn listen(cfg: RconConfig, shared: Arc<NetShared>) -> anyhow::Result<()> {
    let listener = TcpListener::bind(format!("{}:{}", cfg.bind, cfg.port)).await?;
    serve(listener, cfg, shared).await
}

/// Run the RCON listener on a pre-bound (or hot-restart adopted) `TcpListener`.
pub async fn serve(
    listener: TcpListener,
    cfg: RconConfig,
    shared: Arc<NetShared>,
) -> anyhow::Result<()> {
    let local = listener.local_addr().ok();
    tracing::info!("rcon listening on {:?}", local);
    let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
    loop {
        tokio::select! {
            biased;
            _ = shared.handoff_quiesce.cancelled() => {
                if let Ok(std_listener) = listener.into_std() {
                    *shared.quiesced_rcon_listener.lock() = Some(std_listener);
                }
                return Ok(());
            }
            _ = shared.cancel.cancelled() => return Ok(()),
            accept = listener.accept() => {
                match accept {
                    Ok((socket, _addr)) => {
                        let Ok(permit) = slots.clone().try_acquire_owned() else {
                            tracing::warn!("rcon: refusing a client, {MAX_CLIENTS} are already connected");
                            continue;
                        };
                        let _ = socket.set_nodelay(true);
                        let shared = shared.clone();
                        let password = cfg.password.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(e) = run_conn(socket, shared, password).await {
                                tracing::debug!("rcon client ended: {e:#}");
                            }
                        });
                    }
                    Err(e) => tracing::warn!("rcon accept: {e}"),
                }
            }
        }
    }
}

async fn run_conn(mut socket: TcpStream, shared: Arc<NetShared>, password: String) -> anyhow::Result<()> {
    let mut buf = BytesMut::with_capacity(1024);
    let mut authed = false;
    loop {
        let frame = match read_frame(&mut socket, &mut buf).await? {
            Some(f) => f,
            None => return Ok(()),
        };
        let (id, ty, payload) = frame;
        match ty {
            TYPE_AUTH => {
                if !password.is_empty() && password_matches(payload.as_bytes(), password.as_bytes()) {
                    authed = true;
                    // Vanilla `RconClient` answers auth with a single
                    // AUTH_RESPONSE frame (no Source-engine empty RESPONSE
                    // first) — clients pairing replies by order rely on it.
                    write_frame(&mut socket, id, TYPE_AUTH_RESPONSE, "").await?;
                } else {
                    // A failed login ends the connection. Vanilla keeps reading (`RconClient`); here a
                    // guess costs a new connection, so the password cannot be tried as a stream.
                    write_frame(&mut socket, -1, TYPE_AUTH_RESPONSE, "").await?;
                    return Ok(());
                }
            }
            TYPE_COMMAND if authed => {
                let (tx, rx) = oneshot::channel();
                if shared
                    .send_command("rcon".into(), payload.clone(), tx)
                    .is_err()
                {
                    return Ok(());
                }
                let out = rx.await.unwrap_or_else(|_| "server shutting down".into());
                write_response(&mut socket, id, &out).await?;
            }
            _ => {}
        }
    }
}

/// `None` on clean eof before a complete frame.
async fn read_frame(
    socket: &mut TcpStream,
    buf: &mut BytesMut,
) -> anyhow::Result<Option<(i32, i32, String)>> {
    loop {
        if let Some(frame) = take_frame(buf)? {
            return Ok(Some(frame));
        }
        // Bounded idle wait (see `IDLE_TIMEOUT`).
        let n = tokio::time::timeout(IDLE_TIMEOUT, socket.read_buf(buf))
            .await
            .map_err(|_| anyhow::anyhow!("rcon client idle for {IDLE_TIMEOUT:?}"))??;
        if n == 0 {
            return Ok(None);
        }
    }
}

/// Split one complete frame off `buf`. A body shorter than id + type +
/// terminator (10 bytes) closes the connection like vanilla `RconClient.run`.
pub fn take_frame(buf: &mut BytesMut) -> anyhow::Result<Option<(i32, i32, String)>> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = i32::from_le_bytes(buf[..4].try_into().unwrap());
    if !(10..=MAX_PACKET as i32).contains(&len) {
        anyhow::bail!("bad rcon frame length: {len}");
    }
    let len = len as usize;
    if buf.len() < 4 + len {
        return Ok(None);
    }
    buf.advance(4);
    let mut f = buf.split_to(len);
    let id = f.get_i32_le();
    let ty = f.get_i32_le();
    // payload = remaining minus the 2-byte terminator
    let payload = &f[..f.len() - 2];
    Ok(Some((id, ty, String::from_utf8_lossy(payload).into_owned())))
}

async fn write_frame(socket: &mut TcpStream, id: i32, ty: i32, payload: &str) -> anyhow::Result<()> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.put_i32_le((payload.len() + 10) as i32);
    out.put_i32_le(id);
    out.put_i32_le(ty);
    out.extend_from_slice(payload.as_bytes());
    out.extend_from_slice(&[0, 0]);
    socket.write_all(&out).await?;
    Ok(())
}

/// `RconClient.sendCmdResponse` (`RconClient`): a reply goes out as response frames of at most
/// `RESPONSE_PART_UNITS` UTF-16 units each; an empty reply is one empty frame.
async fn write_response(socket: &mut TcpStream, id: i32, text: &str) -> anyhow::Result<()> {
    for part in response_parts(text) {
        write_frame(socket, id, TYPE_RESPONSE, part).await?;
    }
    Ok(())
}

fn response_parts(mut rest: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    loop {
        let cut = utf16_prefix_end(rest, RESPONSE_PART_UNITS);
        parts.push(&rest[..cut]);
        rest = &rest[cut..];
        if rest.is_empty() {
            return parts;
        }
    }
}

/// The byte offset of the longest prefix of `s` that is at most `units` UTF-16 code units, cut on a character
/// boundary. Java's `substring` (vanilla) can split a surrogate pair; a Rust `&str` cannot, so a pair moves whole to
/// the next frame.
fn utf16_prefix_end(s: &str, units: usize) -> usize {
    let mut used = 0;
    for (at, c) in s.char_indices() {
        used += c.len_utf16();
        if used > units {
            return at;
        }
    }
    s.len()
}

/// Constant-time equality for the RCON password: every byte of both sides is read, so the time taken does not reveal
/// how long the matching prefix is.
fn password_matches(given: &[u8], expected: &[u8]) -> bool {
    let mut diff = given.len() ^ expected.len();
    for i in 0..given.len().max(expected.len()) {
        diff |= (given.get(i).copied().unwrap_or(0) ^ expected.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(len: i32, body: &[u8]) -> BytesMut {
        let mut b = BytesMut::new();
        b.put_i32_le(len);
        b.extend_from_slice(body);
        b
    }

    #[test]
    fn short_or_negative_length_is_an_error_not_a_panic() {
        for len in [0, 4, 9, -1, i32::MIN] {
            assert!(take_frame(&mut frame(len, &[0; 16])).is_err(), "len {len}");
        }
    }

    #[test]
    fn complete_frame_parses_and_partial_waits() {
        let mut body = Vec::new();
        body.extend_from_slice(&7i32.to_le_bytes());
        body.extend_from_slice(&TYPE_COMMAND.to_le_bytes());
        body.extend_from_slice(b"list\0\0");
        let mut b = frame(body.len() as i32, &body[..5]);
        assert!(take_frame(&mut b).unwrap().is_none());
        b.extend_from_slice(&body[5..]);
        assert_eq!(take_frame(&mut b).unwrap(), Some((7, TYPE_COMMAND, "list".to_string())));
        assert!(b.is_empty());
    }

    #[test]
    fn replies_are_cut_into_vanilla_sized_frames() {
        assert_eq!(response_parts(""), vec![""], "an empty reply is still one frame");
        let long = "a".repeat(10_000);
        let lens: Vec<usize> = response_parts(&long).iter().map(|p| p.len()).collect();
        assert_eq!(lens, vec![4096, 4096, 1808]);
    }

    #[test]
    fn reply_cut_counts_utf16_units_and_never_splits_a_character() {
        // Each emoji is two UTF-16 units and four UTF-8 bytes.
        let s = "\u{1F600}".repeat(3000);
        assert_eq!(utf16_prefix_end(&s, 4096), 2048 * 4);
        assert_eq!(utf16_prefix_end(&s, 4095), 2047 * 4, "a pair that does not fit moves whole");
    }

    #[test]
    fn password_comparison_is_exact() {
        assert!(password_matches(b"smoke", b"smoke"));
        assert!(!password_matches(b"smok", b"smoke"));
        assert!(!password_matches(b"smoke!", b"smoke"));
        assert!(!password_matches(b"", b"smoke"));
        assert!(!password_matches(b"Smoke", b"smoke"));
    }

    #[test]
    fn take_frame_survives_adversarial_corpus() {
        let mut state: u64 = 0x5243_4F4E_F022_0001;
        let mut next_u8 = || -> u8 {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        };
        for len in 0..=128 {
            let mut raw = vec![0u8; len];
            for b in &mut raw {
                *b = next_u8();
            }
            let mut buf = BytesMut::from(&raw[..]);
            while let Ok(Some(_)) = take_frame(&mut buf) {}
        }
    }
}
