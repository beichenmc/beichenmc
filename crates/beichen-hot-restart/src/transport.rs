//! Unix `SCM_RIGHTS` batched file-descriptor passing and `memfd_create`
//! zero-copy snapshot blob transport.
//!
//! Compiles to a clean no-op error stub on non-Unix platforms (Windows) so the
//! workspace builds cleanly with zero C/Win32 dependencies.

#[cfg(unix)]
use crate::protocol::{MAX_CONTROL_FRAME_BYTES, MAX_FDS_PER_BATCH};

#[cfg(unix)]
mod unix_impl {
    use std::fs::File;
    use std::io::{IoSlice, IoSliceMut, Read, Seek, SeekFrom, Write};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;

    use anyhow::{Context, Result, bail};

    use super::{MAX_CONTROL_FRAME_BYTES, MAX_FDS_PER_BATCH};

    /// Create an anonymous, kernel-private `UnixStream` socketpair (with `FD_CLOEXEC`).
    pub fn socketpair() -> Result<(UnixStream, UnixStream)> {
        UnixStream::pair().context("create Unix socketpair")
    }

    /// Clear `FD_CLOEXEC` on `fd` (intended for `CommandExt::pre_exec` on explicit
    /// inherited worker FDs only). Async-signal-safe.
    ///
    /// # Safety
    /// Caller must pass a valid open file descriptor owned by this process.
    pub unsafe fn clear_cloexec(fd: RawFd) -> std::io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Set `FD_CLOEXEC` on `fd` (defensive hygiene immediately after inheriting an FD).
    ///
    /// # Safety
    /// Caller must pass a valid open file descriptor.
    pub unsafe fn set_cloexec(fd: RawFd) -> std::io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Reconstruct an owned `UnixStream` from an inherited raw FD (`--control-fd` / `--takeover-fd`)
    /// and immediately re-enable `FD_CLOEXEC` so it never leaks to grandchildren.
    ///
    /// # Safety
    /// Caller must guarantee `fd` is a valid, unowned Unix stream FD inherited from parent.
    pub unsafe fn adopt_inherited_unix_stream(fd: RawFd) -> Result<UnixStream> {
        if fd < 0 {
            bail!("invalid inherited Unix FD {fd}");
        }
        unsafe { set_cloexec(fd) }.with_context(|| format!("set FD_CLOEXEC on inherited fd {fd}"))?;
        Ok(unsafe { UnixStream::from_raw_fd(fd) })
    }

    /// Send a length-prefixed frame (`[u32 LE len][payload]`) along with `0..=MAX_FDS_PER_BATCH`
    /// file descriptors attached via `SCM_RIGHTS` on byte 0.
    pub fn send_frame_with_fds(sock: &UnixStream, payload: &[u8], fds: &[RawFd]) -> Result<()> {
        if payload.len() > MAX_CONTROL_FRAME_BYTES {
            bail!(
                "control frame payload {} exceeds {} byte cap",
                payload.len(),
                MAX_CONTROL_FRAME_BYTES
            );
        }
        if fds.len() > MAX_FDS_PER_BATCH {
            bail!(
                "SCM_RIGHTS batch has {} FDs (max {MAX_FDS_PER_BATCH})",
                fds.len()
            );
        }

        let mut framed = Vec::with_capacity(4 + payload.len());
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.extend_from_slice(payload);

        // First sendmsg attaches SCM_RIGHTS FDs to byte 0 of the framed message.
        let sent = sendmsg_once(sock.as_raw_fd(), &framed, fds)
            .context("sendmsg frame with SCM_RIGHTS")?;
        if sent == 0 {
            bail!("UnixStream closed while sending control frame");
        }
        if sent < framed.len() {
            let mut s = sock;
            s.write_all(&framed[sent..])
                .context("write remaining control frame bytes")?;
        }
        Ok(())
    }

    /// Receive one length-prefixed frame (`[u32 LE len][payload]`) and any attached
    /// `SCM_RIGHTS` FDs (returned as RAII [`OwnedFd`] with `FD_CLOEXEC` set).
    ///
    /// Reads the 4-byte length prefix via `recvmsg` first (never over-reading into the
    /// next frame), then `read_exact` for the body — eliminating `SOCK_STREAM` FD-boundary
    /// coalescing bugs across all Unix targets.
    ///
    /// Returns `Ok(None)` on clean EOF at a frame boundary.
    pub fn recv_frame_with_fds(
        sock: &UnixStream,
        max_fds: usize,
    ) -> Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
        let max_fds = max_fds.min(MAX_FDS_PER_BATCH);
        let mut hdr = [0u8; 4];
        let mut got = 0usize;
        let mut fds: Vec<OwnedFd> = Vec::new();

        while got < 4 {
            let (n, mut batch_fds) =
                recvmsg_once(sock.as_raw_fd(), &mut hdr[got..4], if fds.is_empty() { max_fds } else { 0 })
                    .context("recvmsg frame header")?;
            if n == 0 {
                if got == 0 {
                    return Ok(None);
                }
                bail!("unexpected EOF mid-header ({got}/4 bytes)");
            }
            if !batch_fds.is_empty() {
                fds.append(&mut batch_fds);
            }
            got += n;
        }

        let len = u32::from_le_bytes(hdr) as usize;
        if len > MAX_CONTROL_FRAME_BYTES {
            bail!(
                "incoming control frame length {len} exceeds {} byte cap",
                MAX_CONTROL_FRAME_BYTES
            );
        }

        let mut body = vec![0u8; len];
        if len > 0 {
            let mut s = sock;
            s.read_exact(&mut body)
                .with_context(|| format!("read {len}-byte control frame body"))?;
        }
        Ok(Some((body, fds)))
    }

    /// Send a JSON control message with optional `SCM_RIGHTS` FDs.
    pub fn send_msg<T: serde::Serialize>(sock: &UnixStream, msg: &T, fds: &[RawFd]) -> Result<()> {
        let body = serde_json::to_vec(msg).context("encode control message")?;
        send_frame_with_fds(sock, &body, fds)
    }

    /// Receive a JSON control message with optional `SCM_RIGHTS` FDs.
    /// Returns `Ok(None)` on clean EOF.
    pub fn recv_msg<T: for<'de> serde::Deserialize<'de>>(
        sock: &UnixStream,
        max_fds: usize,
    ) -> Result<Option<(T, Vec<OwnedFd>)>> {
        let Some((body, fds)) = recv_frame_with_fds(sock, max_fds)? else {
            return Ok(None);
        };
        let msg = serde_json::from_slice(&body).context("decode control message")?;
        Ok(Some((msg, fds)))
    }

    /// Create an anonymous in-memory file descriptor (`memfd_create` on Linux; unlinked
    /// temp file fallback on other Unixes), write `bytes`, rewind to offset 0, and return
    /// its [`OwnedFd`].
    pub fn write_snapshot_blob_fd(bytes: &[u8]) -> Result<OwnedFd> {
        let mut file = create_anon_file()?;
        file.write_all(bytes).context("write snapshot blob to memfd")?;
        file.seek(SeekFrom::Start(0))
            .context("seek snapshot memfd back to 0")?;
        Ok(OwnedFd::from(file))
    }

    /// Read an exact `expected_len` snapshot blob from a received `memfd` [`OwnedFd`].
    ///
    /// `expected_len` is peer-claimed, so it is capped at
    /// [`crate::snapshot::MAX_SNAPSHOT_COMPRESSED_BYTES`] *before* the
    /// buffer allocation it sizes: a hostile or corrupt sender cannot
    /// force a huge allocation (or OOM) with one length field.
    pub fn read_snapshot_blob_fd(fd: OwnedFd, expected_len: usize) -> Result<Vec<u8>> {
        if expected_len > crate::snapshot::MAX_SNAPSHOT_COMPRESSED_BYTES {
            bail!(
                "compressed snapshot length {expected_len} exceeds {} byte limit",
                crate::snapshot::MAX_SNAPSHOT_COMPRESSED_BYTES
            );
        }
        let mut file = File::from(fd);
        file.seek(SeekFrom::Start(0))
            .context("seek received snapshot memfd to 0")?;
        let mut buf = vec![0u8; expected_len];
        file.read_exact(&mut buf)
            .with_context(|| format!("read {expected_len} bytes from snapshot memfd"))?;
        Ok(buf)
    }

    #[cfg(target_os = "linux")]
    fn create_anon_file() -> Result<File> {
        let name = c"beichenmc-handoff";
        let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error()).context("memfd_create");
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    #[cfg(not(target_os = "linux"))]
    fn create_anon_file() -> Result<File> {
        create_fallback_anon_file()
    }

    /// Non-Linux fallback creator: a generated temp-dir path passed to
    /// [`create_unlinked_temp_file`]. Compiled under `cfg(test)` on Linux
    /// too so the permission/unlink behaviour is exercisable there; on
    /// Linux production builds `create_anon_file` uses `memfd_create`.
    #[cfg(any(not(target_os = "linux"), test))]
    fn create_fallback_anon_file() -> Result<File> {
        let path = std::env::temp_dir().join(format!(
            "beichenmc-handoff-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        create_unlinked_temp_file(&path)
    }

    /// Create `path` owner-only (`0600`, subject only to a *narrowing*
    /// umask), then unlink it while keeping the FD. The mode matters for
    /// the brief window before unlink: the file briefly has a predictable
    /// temp-dir name and holds snapshot bytes, so it must never be
    /// world/group-readable in that window. `create_new` also refuses a
    /// pre-planted symlink/file at the path. Unlink failure is fatal
    /// (fail closed): proceeding would expose a named snapshot file.
    #[cfg(any(not(target_os = "linux"), test))]
    fn create_unlinked_temp_file(path: &std::path::Path) -> Result<File> {
        use std::os::unix::fs::OpenOptionsExt;

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("create fallback handoff file {}", path.display()))?;
        std::fs::remove_file(path).with_context(|| {
            format!(
                "unlink fallback handoff file {} failed; refusing to use named snapshot file",
                path.display()
            )
        })?;
        Ok(file)
    }

    fn sendmsg_once(sock_fd: RawFd, data: &[u8], fds: &[RawFd]) -> std::io::Result<usize> {
        let iov = [IoSlice::new(data)];
        let fd_bytes_len = std::mem::size_of_val(fds);
        // 8-byte aligned storage for cmsghdr + FD array (portable across glibc & musl).
        let cmsg_space = if fds.is_empty() {
            0
        } else {
            unsafe { libc::CMSG_SPACE(fd_bytes_len as u32) as usize }
        };
        let mut cmsg_buf = vec![0u64; cmsg_space.div_ceil(8)];

        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = iov.as_ptr() as *mut libc::iovec;
        msg.msg_iovlen = iov.len() as _;

        if !fds.is_empty() {
            msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = cmsg_space as _;

            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                debug_assert!(!cmsg.is_null());
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(fd_bytes_len as u32) as _;
                let data_ptr = libc::CMSG_DATA(cmsg);
                std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, data_ptr, fd_bytes_len);
            }
        }

        #[cfg(target_os = "linux")]
        let flags = libc::MSG_NOSIGNAL;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;

        loop {
            let n = unsafe { libc::sendmsg(sock_fd, &msg, flags) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            return Ok(n as usize);
        }
    }

    fn recvmsg_once(
        sock_fd: RawFd,
        buf: &mut [u8],
        max_fds: usize,
    ) -> std::io::Result<(usize, Vec<OwnedFd>)> {
        let mut iov = [IoSliceMut::new(buf)];
        let cmsg_space = if max_fds == 0 {
            0
        } else {
            unsafe { libc::CMSG_SPACE((max_fds * std::mem::size_of::<RawFd>()) as u32) as usize }
        };
        let mut cmsg_buf = vec![0u64; cmsg_space.div_ceil(8)];

        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = iov.as_mut_ptr() as *mut libc::iovec;
        msg.msg_iovlen = iov.len() as _;
        if cmsg_space > 0 {
            msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = cmsg_space as _;
        }

        #[cfg(target_os = "linux")]
        let flags = libc::MSG_CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;

        let n = loop {
            let n = unsafe { libc::recvmsg(sock_fd, &mut msg, flags) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            break n as usize;
        };

        let mut out_fds = Vec::new();
        if cmsg_space > 0 && n > 0 {
            unsafe {
                let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
                while !cmsg.is_null() {
                    if (*cmsg).cmsg_level == libc::SOL_SOCKET
                        && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                    {
                        let header_len = libc::CMSG_LEN(0) as usize;
                        let total_len = (*cmsg).cmsg_len as usize;
                        if total_len >= header_len {
                            let data_len = total_len - header_len;
                            let count = data_len / std::mem::size_of::<RawFd>();
                            let data_ptr = libc::CMSG_DATA(cmsg);
                            for i in 0..count {
                                let mut raw_fd: RawFd = 0;
                                std::ptr::copy_nonoverlapping(
                                    data_ptr.add(i * std::mem::size_of::<RawFd>()),
                                    &mut raw_fd as *mut RawFd as *mut u8,
                                    std::mem::size_of::<RawFd>(),
                                );
                                #[cfg(not(target_os = "linux"))]
                                let _ = set_cloexec(raw_fd);
                                out_fds.push(OwnedFd::from_raw_fd(raw_fd));
                            }
                        }
                    }
                    cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
                }
            }
        }

        if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
            // `out_fds` drops cleanly on error so no received FDs leak.
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "SCM_RIGHTS ancillary buffer truncated (MSG_CTRUNC — check RLIMIT_NOFILE)",
            ));
        }

        Ok((n, out_fds))
    }

    /// Helper for converting an `OwnedFd` back into a `std::net::TcpStream` or `TcpListener`.
    pub fn owned_fd_to_tcp_stream(fd: OwnedFd) -> std::net::TcpStream {
        unsafe { std::net::TcpStream::from_raw_fd(fd.into_raw_fd()) }
    }

    pub fn owned_fd_to_tcp_listener(fd: OwnedFd) -> std::net::TcpListener {
        unsafe { std::net::TcpListener::from_raw_fd(fd.into_raw_fd()) }
    }

    /// Complete bundle received by Worker B over the direct handoff Unix socketpair.
    pub struct ReceivedHandoff {
        pub generation: u64,
        pub freeze_start_unix_ms: u64,
        pub snapshot: crate::HandoffSnapshotV1,
        pub game_listener: Option<std::net::TcpListener>,
        pub rcon_listener: Option<std::net::TcpListener>,
        pub clients: std::collections::HashMap<u64, std::net::TcpStream>,
    }

    /// Worker A side: send Hello -> ListenerFds -> SnapshotBlob(memfd) -> batched ClientFdBatch
    /// (`<= MAX_FDS_PER_BATCH` per `sendmsg`) -> EndOfTransfer, then wait for Worker B's
    /// `TakeoverAck` (or `Reject`).
    pub fn send_handoff_bundle(
        sock: &UnixStream,
        snapshot: &crate::HandoffSnapshotV1,
        game_listener: Option<OwnedFd>,
        rcon_listener: Option<OwnedFd>,
        clients: Vec<(u64, OwnedFd)>,
    ) -> Result<(u64, usize)> {
        use crate::protocol::{HANDOFF_MAGIC, WorkerHandoffMsg};

        send_msg(
            sock,
            &WorkerHandoffMsg::Hello {
                magic: HANDOFF_MAGIC,
                schema_version: snapshot.schema_version,
                protocol_version: snapshot.protocol_version,
                generation: snapshot.generation,
                freeze_start_unix_ms: snapshot.freeze_start_unix_ms,
            },
            &[],
        )
        .context("send handoff Hello")?;

        let mut listener_fds = Vec::with_capacity(2);
        let has_game = game_listener.is_some();
        let has_rcon = rcon_listener.is_some();
        if let Some(ref g) = game_listener {
            listener_fds.push(g.as_raw_fd());
        }
        if let Some(ref r) = rcon_listener {
            listener_fds.push(r.as_raw_fd());
        }
        send_msg(
            sock,
            &WorkerHandoffMsg::ListenerFds { has_game, has_rcon },
            &listener_fds,
        )
        .context("send handoff ListenerFds")?;
        drop(game_listener);
        drop(rcon_listener);

        let encoded = crate::encode_snapshot(snapshot)?;
        let memfd = write_snapshot_blob_fd(&encoded.bytes)?;
        send_msg(
            sock,
            &WorkerHandoffMsg::SnapshotBlob {
                uncompressed_len: encoded.uncompressed_len,
                compressed_len: encoded.bytes.len() as u64,
                crc32: encoded.crc32,
            },
            &[memfd.as_raw_fd()],
        )
        .context("send handoff SnapshotBlob")?;
        drop(memfd);

        let total_clients = clients.len();
        for chunk in clients.chunks(MAX_FDS_PER_BATCH) {
            let conn_ids: Vec<u64> = chunk.iter().map(|(id, _)| *id).collect();
            let raw_fds: Vec<RawFd> = chunk.iter().map(|(_, fd)| fd.as_raw_fd()).collect();
            send_msg(
                sock,
                &WorkerHandoffMsg::ClientFdBatch { conn_ids },
                &raw_fds,
            )
            .context("send handoff ClientFdBatch")?;
        }
        drop(clients);

        send_msg(sock, &WorkerHandoffMsg::EndOfTransfer { total_clients }, &[])
            .context("send handoff EndOfTransfer")?;

        match recv_msg::<WorkerHandoffMsg>(sock, 0).context("await TakeoverAck")? {
            Some((
                WorkerHandoffMsg::TakeoverAck {
                    elapsed_ms,
                    adopted_players,
                },
                _,
            )) => Ok((elapsed_ms, adopted_players)),
            Some((WorkerHandoffMsg::Reject { reason }, _)) => {
                bail!("replacement worker rejected handoff: {reason}")
            }
            other => bail!("unexpected response to handoff transfer: {other:?}"),
        }
    }

    /// Worker B side: receive Hello -> ListenerFds -> SnapshotBlob -> ClientFdBatches -> EndOfTransfer.
    /// Caller then opens worlds/adopts connections and calls [`send_takeover_ack`].
    pub fn recv_handoff_bundle(
        sock: &UnixStream,
        expected_protocol_version: i32,
    ) -> Result<ReceivedHandoff> {
        use crate::protocol::{HANDOFF_MAGIC, HANDOFF_SCHEMA_V1, WorkerHandoffMsg};

        let (generation, freeze_start_unix_ms) = match recv_msg::<WorkerHandoffMsg>(sock, 0)? {
            Some((
                WorkerHandoffMsg::Hello {
                    magic,
                    schema_version,
                    protocol_version,
                    generation,
                    freeze_start_unix_ms,
                },
                _,
            )) => {
                if magic != HANDOFF_MAGIC {
                    let _ = send_reject(sock, "invalid handoff magic");
                    bail!("invalid handoff magic");
                }
                if schema_version != HANDOFF_SCHEMA_V1 {
                    let msg = format!(
                        "schema mismatch: sender v{schema_version}, receiver v{HANDOFF_SCHEMA_V1}"
                    );
                    let _ = send_reject(sock, &msg);
                    bail!("{msg}");
                }
                if protocol_version != expected_protocol_version {
                    let msg = format!(
                        "protocol mismatch: sender {protocol_version}, receiver {expected_protocol_version}"
                    );
                    let _ = send_reject(sock, &msg);
                    bail!("{msg}");
                }
                (generation, freeze_start_unix_ms)
            }
            other => bail!("expected handoff Hello, got {other:?}"),
        };

        let (game_listener, rcon_listener) = match recv_msg::<WorkerHandoffMsg>(sock, 2)? {
            Some((WorkerHandoffMsg::ListenerFds { has_game, has_rcon }, fds)) => {
                let mut iter = fds.into_iter();
                let game = if has_game {
                    Some(owned_fd_to_tcp_listener(
                        iter.next().context("missing game listener FD")?,
                    ))
                } else {
                    None
                };
                let rcon = if has_rcon {
                    Some(owned_fd_to_tcp_listener(
                        iter.next().context("missing RCON listener FD")?,
                    ))
                } else {
                    None
                };
                (game, rcon)
            }
            other => bail!("expected ListenerFds, got {other:?}"),
        };

        let snapshot = match recv_msg::<WorkerHandoffMsg>(sock, 1)? {
            Some((
                WorkerHandoffMsg::SnapshotBlob {
                    uncompressed_len,
                    compressed_len,
                    crc32,
                },
                mut fds,
            )) => {
                // Both lengths are peer-claimed `u64`s; reject oversized
                // claims before any allocation sized by them.
                if compressed_len > crate::snapshot::MAX_SNAPSHOT_COMPRESSED_BYTES as u64 {
                    bail!(
                        "compressed snapshot length {compressed_len} exceeds {} byte limit",
                        crate::snapshot::MAX_SNAPSHOT_COMPRESSED_BYTES
                    );
                }
                if uncompressed_len > crate::snapshot::MAX_SNAPSHOT_UNCOMPRESSED_BYTES as u64 {
                    bail!(
                        "uncompressed snapshot length {uncompressed_len} exceeds {} byte limit",
                        crate::snapshot::MAX_SNAPSHOT_UNCOMPRESSED_BYTES
                    );
                }
                let fd = fds.pop().context("missing SnapshotBlob memfd")?;
                let bytes = read_snapshot_blob_fd(fd, compressed_len as usize)?;
                crate::decode_snapshot(&bytes, crc32, expected_protocol_version)?
            }
            other => bail!("expected SnapshotBlob, got {other:?}"),
        };

        let mut clients = std::collections::HashMap::new();
        loop {
            match recv_msg::<WorkerHandoffMsg>(sock, MAX_FDS_PER_BATCH)? {
                Some((WorkerHandoffMsg::ClientFdBatch { conn_ids }, fds)) => {
                    if conn_ids.len() != fds.len() {
                        bail!(
                            "ClientFdBatch mismatch: {} conn_ids vs {} FDs",
                            conn_ids.len(),
                            fds.len()
                        );
                    }
                    for (id, fd) in conn_ids.into_iter().zip(fds.into_iter()) {
                        clients.insert(id, owned_fd_to_tcp_stream(fd));
                    }
                }
                Some((WorkerHandoffMsg::EndOfTransfer { total_clients }, _)) => {
                    if clients.len() != total_clients {
                        bail!(
                            "EndOfTransfer expected {total_clients} clients, received {}",
                            clients.len()
                        );
                    }
                    break;
                }
                other => bail!("unexpected handoff message while receiving clients: {other:?}"),
            }
        }

        Ok(ReceivedHandoff {
            generation,
            freeze_start_unix_ms,
            snapshot,
            game_listener,
            rcon_listener,
            clients,
        })
    }

    pub fn send_takeover_ack(
        sock: &UnixStream,
        elapsed_ms: u64,
        adopted_players: usize,
    ) -> Result<()> {
        send_msg(
            sock,
            &crate::protocol::WorkerHandoffMsg::TakeoverAck {
                elapsed_ms,
                adopted_players,
            },
            &[],
        )
    }

    pub fn send_reject(sock: &UnixStream, reason: &str) -> Result<()> {
        send_msg(
            sock,
            &crate::protocol::WorkerHandoffMsg::Reject {
                reason: reason.to_owned(),
            },
            &[],
        )
    }

    #[cfg(test)]
    mod tests {
        use std::net::{TcpListener, TcpStream};

        use super::*;
        use crate::protocol::WorkerHandoffMsg;

        #[test]
        fn scm_rights_passes_live_tcp_stream_and_memfd_without_dropping_bytes() {
            let (sock_a, sock_b) = socketpair().expect("socketpair");

            // Create a real loopback TCP connection with live bytes in flight.
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = TcpStream::connect(addr).unwrap();
            let (server_side, _) = listener.accept().unwrap();

            client.write_all(b"before-handoff").unwrap();
            let mut first = [0u8; 14];
            let mut server_ref = &server_side;
            server_ref.read_exact(&mut first).unwrap();
            assert_eq!(&first, b"before-handoff");

            // Write memfd snapshot blob.
            let blob = b"beichenmc-hot-restart-memfd-test-payload";
            let memfd = write_snapshot_blob_fd(blob).unwrap();

            // Send two sequential SCM_RIGHTS messages back-to-back to verify zero boundary coalescing.
            send_msg(
                &sock_a,
                &WorkerHandoffMsg::SnapshotBlob {
                    uncompressed_len: blob.len() as u64,
                    compressed_len: blob.len() as u64,
                    crc32: 0,
                },
                &[memfd.as_raw_fd()],
            )
            .unwrap();
            send_msg(
                &sock_a,
                &WorkerHandoffMsg::ClientFdBatch { conn_ids: vec![77] },
                &[server_side.as_raw_fd()],
            )
            .unwrap();

            // Close Worker A's copies before Worker B even reads!
            drop(memfd);
            drop(server_side);

            let (msg1, mut fds1) = recv_msg::<WorkerHandoffMsg>(&sock_b, 1).unwrap().unwrap();
            assert!(matches!(msg1, WorkerHandoffMsg::SnapshotBlob { .. }));
            assert_eq!(fds1.len(), 1);
            let got_blob = read_snapshot_blob_fd(fds1.pop().unwrap(), blob.len()).unwrap();
            assert_eq!(got_blob, blob);

            let (msg2, mut fds2) = recv_msg::<WorkerHandoffMsg>(&sock_b, 1).unwrap().unwrap();
            assert_eq!(msg2, WorkerHandoffMsg::ClientFdBatch { conn_ids: vec![77] });
            assert_eq!(fds2.len(), 1);
            let mut adopted = owned_fd_to_tcp_stream(fds2.pop().unwrap());

            // Client continues writing seamlessly after Worker A dropped its FD!
            client.write_all(b"after-handoff!").unwrap();
            let mut second = [0u8; 14];
            adopted.read_exact(&mut second).unwrap();
            assert_eq!(&second, b"after-handoff!");

            adopted.write_all(b"ack-from-worker-b").unwrap();
            let mut reply = [0u8; 17];
            client.read_exact(&mut reply).unwrap();
            assert_eq!(&reply, b"ack-from-worker-b");
        }

        #[test]
        fn fallback_anon_file_is_owner_only_and_unlinked() {
            use std::os::unix::fs::MetadataExt;

            let path = std::env::temp_dir().join(format!(
                "beichenmc-handoff-test-{}-{}.bin",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = std::fs::remove_file(&path);
            let mut file = create_unlinked_temp_file(&path).expect("create fallback anon file");
            assert!(!path.exists(), "fallback handoff file must be unlinked at create");
            assert_eq!(
                file.metadata().expect("fallback file metadata").mode() & 0o777,
                0o600,
                "fallback handoff file must be owner-only from creation"
            );
            file.write_all(b"owner-only").unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
            let mut got = [0u8; 10];
            file.read_exact(&mut got).unwrap();
            assert_eq!(&got, b"owner-only");

            // The real fallback creator (path generation included; also
            // compiled under cfg(test) on Linux) must produce the same
            // owner-only, unlinked FD.
            let fallback = create_fallback_anon_file().expect("fallback anon creator");
            assert_eq!(
                fallback.metadata().expect("fallback metadata").mode() & 0o777,
                0o600,
                "fallback creator must produce an owner-only file"
            );
            #[cfg(target_os = "linux")]
            {
                // Linux-only proof of unlink: the FD link target loses
                // its path and gains a " (deleted)" suffix.
                let link = std::fs::read_link(format!("/proc/self/fd/{}", fallback.as_raw_fd()))
                    .expect("read /proc/self/fd link");
                assert!(
                    link.to_string_lossy().ends_with(" (deleted)"),
                    "fallback file must be unlinked, fd link is {link:?}"
                );
            }
        }

        #[test]
        fn read_snapshot_blob_rejects_oversized_claimed_len_before_allocation() {
            let fd = write_snapshot_blob_fd(b"tiny").unwrap();
            let err = read_snapshot_blob_fd(
                fd,
                crate::snapshot::MAX_SNAPSHOT_COMPRESSED_BYTES + 1,
            )
            .unwrap_err();
            assert!(err.to_string().contains("compressed snapshot length"), "{err:#}");
        }

        #[test]
        fn recv_handoff_rejects_huge_claimed_snapshot_lengths() {
            use crate::protocol::{HANDOFF_MAGIC, HANDOFF_SCHEMA_V1};

            // Compressed claim at u64::MAX: rejected before the claimed
            // length is ever used to size an allocation.
            let (sock_a, sock_b) = socketpair().expect("socketpair");
            let memfd = write_snapshot_blob_fd(b"tiny").unwrap();
            send_msg(
                &sock_a,
                &WorkerHandoffMsg::Hello {
                    magic: HANDOFF_MAGIC,
                    schema_version: HANDOFF_SCHEMA_V1,
                    protocol_version: 778,
                    generation: 2,
                    freeze_start_unix_ms: 0,
                },
                &[],
            )
            .unwrap();
            send_msg(
                &sock_a,
                &WorkerHandoffMsg::ListenerFds {
                    has_game: false,
                    has_rcon: false,
                },
                &[],
            )
            .unwrap();
            send_msg(
                &sock_a,
                &WorkerHandoffMsg::SnapshotBlob {
                    uncompressed_len: 0,
                    compressed_len: u64::MAX,
                    crc32: 0,
                },
                &[memfd.as_raw_fd()],
            )
            .unwrap();
            let err = recv_handoff_bundle(&sock_b, 778)
                .err()
                .expect("huge claimed compressed length must be rejected");
            assert!(err.to_string().contains("compressed snapshot length"), "{err:#}");
        }
    }
}

#[cfg(unix)]
pub use unix_impl::*;
