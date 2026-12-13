# BeichenMC Zero-Drop Live Hot-Restart Architecture

> **Status:** Implemented (Phases 1–4: PID 1 supervisor + `SCM_RIGHTS`/`memfd` Tier 2 live chunk/tick/entity transfer + `beichenmc:hot-restart@0.1.0` WIT hooks + Bedrock `TransferPacket` fallback + Prometheus metrics + `beichenmc-launch.sh`)  
> **Crates:** `beichen-online-auth`, `beichen-hot-restart`, `beichen-net`, `beichen-world`, `beichen-player`, `beichen-state`, `beichen-telemetry`, `beichen-plugin-host`, `beichen-plugin-bindings`, `beichen-plugin-bridge`, `beichen-server`  
> **Goal:** Restart or upgrade `beichenmc` in place while keeping every connected Java client (and every `beichenmc-proxy`-fronted Java/Bedrock client) live in **Play state** — zero disconnects, zero loading screens, zero non-player entity blink under Tier 2, and a sub-100–250 ms freeze window.

---

## 1. Locked Design Decisions

| Decision | Chosen Scope |
|---|---|
| **World / Entity Handoff** | **Tier 1 first** (exclusive disk flush + `RemoveEntities` non-player reconcile, ~150–400 ms freeze), then **Tier 2** (`memfd` live chunks + live `EntityStore`, < 100 ms, zero mob blink) inside the same snapshot envelope. |
| **Process Supervision** | **Built-in opt-in thin supervisor** (`--supervise` / `BEICHEN_SUPERVISE=1`) keeping single-process default intact for `testkit` and standalone runs. |
| **WASM Plugin Lifecycle** | **v1:** Close plugin GUIs + run `on-disable` flush before quiesce + fresh `on-enable` (from prewarmed `.cwasm`) on Worker B; defer opt-in stateful WIT hot-restart hooks to Phase 4. |

---

## 2. Design Goals & Non-Negotiable Invariants

1. **Zero client disconnects or loading screens:** Clients stay continuously in Play state; no `Login`, `Respawn`, or `Transfer` packets are emitted. Players see at most a brief action-bar pause (`Restarting... back in a moment` -> `Back! (restart took X ms)`).
2. **Works standalone and behind `beichenmc-proxy`:**
   - **Standalone `online-mode=true`:** Preserves live AES-128/CFB8 stream cipher state, zlib compression threshold, and unread socket bytes across processes.
   - **Behind `beichenmc-proxy` (`online-mode=false` + Velocity modern forwarding):** Hands off the proxy-to-backend TCP sockets directly. Because `beichenmc-proxy`'s read timeout is `>= 5 s`, the proxy never triggers Restart Limbo — keeping Java 1.20–26.4 (`beichen-via`) and proxy-bridged Bedrock (`beichen-geyser`) in-world transparently.
3. **Container & supervisor safe:** Preserves **PID 1** stability for Pterodactyl, Docker, and systemd (`deploy/release/beichenmc-launch.sh`).
4. **Fail-closed rollback before Commit:** If the replacement worker fails EULA checks, config/profile validation, `vanilla-data` loading, DB pool startup, or plugin prewarm, the handoff aborts and the active worker continues ticking with **0 ms player freeze**.
5. **Zero Windows/C-toolchain regression:** Linux `SCM_RIGHTS` / `memfd_create` code is gated under `#[cfg(unix)]` so Windows `cargo build` / `cargo test` remains pure Rust with zero new C dependencies.

### Explicit Non-Goals (v1)
- **Live handoff of standalone native Bedrock (`[bedrock].enabled = true`):** Standalone Bedrock multiplexes RakNet UDP and `str0m` WebRTC/DTLS/SCTP state on a shared UDP socket; serializing live DTLS/SCTP state across processes is impractical. Standalone Bedrock falls back to a fast `TransferPacket` reconnect (proxy-fronted Bedrock stays connected seamlessly).
- **Live handoff of mid-Handshake/Login/Configuration sockets:** Pre-Play sockets aren't in-world yet. During quiesce they either finish within a short grace window or receive a clean reconnect disconnect, while new incoming SYNs queue safely in the kernel TCP listen backlog.
- **Native Windows FD handoff (`WSADuplicateSocketW`):** Deferred to a later phase; Linux is the production server target.

---

## 3. Process Topology & Handoff Lifecycle

```
PID 1: beichenmc --supervise (~2-4 MB RSS, stdin/signals/child lifecycle)
  ├── Worker A (Active: 20 TPS tick thread + Tokio sockets)
  └── Worker B (Standby -> Active via --worker --control-fd N --takeover-fd M)
         ▲
         └── Direct UDS pair: SCM_RIGHTS (listener FDs + client TCP FDs <= 200/batch + memfd snapshot)
```

### Overlapped Standby Boot + Short Freeze Window
1. **Trigger:** Operator runs plain `/hotrestart` (op level 4 / in-game console / RCON) or sends `SIGUSR2` to PID 1. None of these paths carries — or may select — a binary path; binary selection exists only on the OS-trusted supervisor side (see **Trusted upgrade binary** below).
2. **Standby Pre-Boot (0 ms player freeze):**
   - Supervisor creates a Unix socketpair and spawns Worker B (`--worker --control-fd <N> --takeover-fd <M>`).
   - Worker B runs **world-independent boot only**: EULA gate, `mc_data`, `mc_worldgen`, `mc_advancements`, `mc_loot`, `beichen_menu::prewarm`, `Config`/`ServerProfile`/`AccessControl`, DB pools, `.cwasm`/`.wasm` module prewarm, and online-mode crypto keys.
   - **Exclusive World Ownership Rule:** Worker B **never** opens any world directory, region file, `playerdata/`, or `data/*.dat` before Worker A finishes draining `ChunkIo` and `fswriter`.
   - Worker B sends `StandbyReady { protocol_version: mc_data::PROTOCOL_VERSION, schema_version }`. Any failure before this point aborts Worker B with 0 ms player impact.
3. **Freeze Window (`T0` -> `T1`):**
   - Worker A sends action bar `Restarting... back in a moment` and closes open non-player containers/plugin GUIs (`ContainerClose`) so cursor/crafting items return safely without dupes.
   - Worker A pauses `serve()` accept loop (keeping the `TcpListener` FD open so kernel SYN backlog queues new connections), completes the current tick, pauses the tick thread, and runs plugin `on-disable`.
   - Worker A quiesces every Play connection: cancels `Io::next()`, sends `OutMsg::Quiesce` to `writer_task` (draining queued frames and exiting **before** `wr.shutdown()` so no TCP FIN is sent), calls `rd.reunite(wr)` -> `OwnedFd`, and captures `(Cfb8HalfState enc/dec, compression_threshold, unread_decrypted_buf, pending_frames)`.
   - Worker A flushes world/player/savedata state (`ChunkIo::shutdown()` + `fswriter::drain()`).
   - **Commit Point:** Worker A transfers over UDS: `Hello` -> `ListenerFds` (`SCM_RIGHTS`) -> `SnapshotBlob` (`memfd` FD, `lz4_flex` + CRC32) -> `ClientFdBatch` (`<= 200` FDs per `sendmsg`, under Linux `SCM_MAX_FD = 253`) -> `EndOfTransfer`.
   - Worker B opens worlds exclusively, restores `ServerCore` + `PlayerSet` + `ChunkSender` + `CustomBossEvents` UUIDs + player-pair `EntityTracker` seen-sets, warms `ChunkSender.seen` chunks from OS page cache, reconciles non-player entities (`RemoveEntities`) and client scoreboards/teams/bossbars/commands, resumes `serve()` + tick loop, sends `TakeoverAck`, and broadcasts `Back! (restart took X ms)`.
   - Worker A exits `0` (closing its duplicate FDs while Worker B retains open kernel file descriptions).

### Trusted Upgrade Binary (supervisor-only)

Which executable the standby runs is decided **only** by the supervisor (PID 1), from trusted configuration. `/hotrestart` takes no argument (`/hotrestart <path>` does not parse), and the worker→supervisor `RequestHotRestart` message carries no path at all — a legacy frame still bearing a `binary_override` field decodes with the field ignored and the supplied path is never spawned. In-game commands, command blocks, RCON, and worker-console lines forwarded by the supervisor therefore have **no binary authority whatsoever**: they can only trigger a restart onto the binary the supervisor already trusts. The two OS-trusted ways to stage an upgrade are:

- **Launch:** `beichenmc --supervise --upgrade-binary /path/to/beichenmc-v2 …` (the flag is supervisor configuration; it is stripped from the worker arguments and refused without `--supervise`).
- **Runtime:** `supervisor upgrade /path/to/beichenmc-v2` typed directly on PID 1 stdin (existing absolute file only), or `supervisor upgrade off` to clear it and fall back to the supervisor's own binary path. This is the host operator's own OS console: the supervisor intercepts it before forwarding and it never reaches the worker — unlike ordinary PID 1 stdin lines, which are forwarded to the worker console and cannot select a binary.

With neither set, hot restarts reuse the supervisor's own binary path (replace the file in place). If a staged upgrade completes takeover but dies before earning stability, the supervisor rolls back by cold-respawning the last known-good binary and clears the failed upgrade selection. Once transfer starts the old worker cannot resume; a failed takeover stops both workers and exits nonzero.

### Stability Promotion & Watchdog

Known-good promotion and crash-budget resets are earned by **sustained tick progress**, never by uptime: a worker is promoted only when its heartbeat tick counter has kept advancing, with no gap past `heartbeat_timeout`, for at least `stable_after`. A worker that ticks once and then wedges past `stable_after` is not promoted, its watchdog kill does not promote it or reset the budget, and the kill counts as a crash (rolling an upgraded binary back to known-good). SIGTERM/worker-death handling during `StandbyBooting`/`TakingOver` reaps both workers with bounded waits and bounded kills, so a hung child cannot wedge PID 1's signal handling.

---

## 4. Wire & State Snapshot Invariants

### Crypto & Framing (`beichen-online-auth` + `beichen-net`)
- `Aes128Cfb8Enc` and `Aes128Cfb8Dec` expose `Cfb8HalfState { key: [u8; 16], iv: [u8; 16] }` (`snapshot_state()` / `from_state()`).
- Because `Io::read_buf_progress` decrypts bytes immediately into `Io::buf`, cancelling reads at `.await` yields already-decrypted `buf` + already-decoded `pending` frames + `decryptor.iv` aligned to the exact next unread ciphertext byte in the kernel TCP recv buffer.
- `FrameDecoder` zlib compression is stateless per frame; only `compression_threshold` is transferred.

### Client-Synchronized Play State (`beichen-player` + `beichen-state` + `beichen-server`)
`Server::adopt_hot_players()` restores online players directly into Play state **without** sending `Login`, `GameEvent 13`, initial `PlayerPosition` teleport, `UpdateRecipes`, `PlayerInfoUpdate` add-self, or `send_initial_recipe_book`:

- **Preserved verbatim:** `eid`, `ServerCore.next_eid`, `tick_count`, `rng_base`/`rng_counter`, `Profile`, `ClientOptions`, `brand`, `handshake`, `plugin_channels`, `level`, `pos`/`rot`/`delta`/`expected_dist`/`first_good`/`last_good`, `gamemode`/`previous_gamemode`, flight abilities, `view`/`ChunkSender` (`seen`, `pending`, `desired_chunks_per_tick`, `unacknowledged_batches`), `KeepAliveState`, `awaiting_teleport`/`awaiting_pos`, `block_changed_ack_pending`, active block-destroy progress (`destroying`, `destroy_start_tick`, `delayed_destroy`, `last_sent_destroy_state`, `destroy_direction`), `next_chat_index`, `container_counter`, `MetaShadow`/`effect_particles_shadow`, `hidden_entities`/`hidden_tab_entries`/`hidden_by_default`, and `ac_ping_seq`/`ac_pending_pings`. Persisted survival fields (inventory, ender chest, health, food, XP, effects, attributes, stats, advancements) are flushed before Commit, loaded from `playerdata/` on Worker B, and inventory is cleanly re-synced after closing open containers.
- **`CustomBossEvents` UUID preservation:** `CustomBossEvents::from_nbt()` allocates fresh random UUIDs on load; the snapshot records `(bossbar_id -> uuid)` and client-visible bossbar UUIDs so custom/wither/plugin bossbars are preserved or explicitly removed via `BossEvent::Remove` before re-adding (zero duplicate bars).
- **`EntityTracker` player-pair pre-seeding:** Mutual viewer/subject pairs among adopted players are pre-inserted into `TrackedEntity.seen` with `init_from_entity(...)` so Tick 1 never emits duplicate `AddEntity` packets for online players.
- **Non-player entity reconciliation (Tier 1):** Emit one `RemoveEntities` packet per adopted player for `old_tracked_non_player_eids`; `EntityTracker` immediately spawns freshly loaded entities in range on Tick 1. (Phase 3 Tier 2 preserves live `EntityStore` + exact EIDs over `memfd` for zero entity blink.)
- **Scoreboard / team / command reconciliation:** Snapshot carries client-visible `(objective_names, team_names, bossbar_uuids)`; on attach, Worker B computes exact diffs (`Remove` / `Update` / `Add`) and sends a fresh `ClientboundCommands` packet if the command tree changed.

---

## 5. Phased Implementation Status

1. **Phase 1 — Supervisor & Transport Spine (Implemented):** `beichen-online-auth` CFB8 snapshot API + `crates/beichen-hot-restart` (`SCM_RIGHTS` batched FD passing, `memfd_create`, PID 1 supervisor, rollback) + `beichen-net` quiesce/adopt seam.
2. **Phase 2 — Standby Boot & Tier 1 Play-State Handoff (Implemented):** Split `Server::new` into `StandbyBoot` + exclusive world attach, versioned LZ4/CRC32 `HandoffSnapshotV1`, `adopt_hot_players()` + UI/entity reconciliation, `--supervise`/`--worker`/`--takeover-fd` and `/hotrestart` (standby binary from supervisor-trusted `--upgrade-binary` / `supervisor upgrade`, never from the request).
3. **Phase 3 — Tier 2 `memfd` Live Chunk, Scheduled-Tick & Entity Transfer (Implemented):** Zero-DOM streaming chunk NBT (`write_chunk_nbt_bytes_with_ticks`), `WorldTicks` scalar clocks & scheduled block/fluid ticks, live `EntityStore` trees with exact original EIDs + `EntityTracker.seen_by` pre-seeding (zero `RemoveEntities` / zero mob blink), vehicle mount preservation, live `PlayerData` NBT transfer, and non-blocking post-resume Anvil/entity/player autosave on Worker B.
4. **Phase 4 — WASM Plugin Hot-Restart & Production Hardening (Implemented):** Additive optional WIT package `beichenmc:hot-restart@0.1.0` (`on-hot-save`/`on-hot-restore`, 4 MiB per-plugin cap, leaving frozen `0.14.0` untouched), standalone Bedrock `TransferPacket` (`0x55`) fallback on quiesce, Prometheus `beichen_hot_restart_*` metrics, and `BEICHEN_SUPERVISE=1` integration in `deploy/release/beichenmc-launch.sh`.

---

## 6. Optional Standalone Edge Gate (`BEICHEN_EDGE_GATE=1`)

For single-server standalone deployments that still want the proxy's Restart-Limbo as a crash/restart cushion, `deploy/release/beichenmc-launch.sh` can run an **opt-in** edge gate: the launcher stays PID 1 and supervises two children — the backend (`beichenmc --supervise`, loopback-only) and `beichenmc-proxy` (public listener). The proxy holds the public port for the whole backend lifecycle; its in-process Restart-Limbo plus the shared per-backend readiness probe (`state.reconnect_probes`, one Status-ping poller per restarting backend) park and reconnect players. **Unset (default), nothing changes:** the launcher still `exec`s the server directly with no proxy hop. Existing multi-backend proxy deployments (`deploy/proxy/*.toml`) are untouched — the gate is a single-backend profile of the same proxy binary, and its config validation deliberately rejects public/LAN restart backends.

### Activation

```sh
# 1. Build/place the proxy next to the server tier binaries (or set BEICHEN_PROXY_BIN):
cargo build --release -p beichen-proxy
cp target/release/beichenmc-proxy /opt/beichenmc/   # same dir as beichenmc-launch.sh

# 2. Set these three values in server.properties (not server.toml):
#      server-ip=127.0.0.1
#      server-port=25566
#      online-mode=false
# In server.toml at the top level, before any tables:
#      forwarding = { velocity_secret_file = "./gate/forwarding.secret", trusted_proxies = ["127.0.0.1"] }

# 3. Run (first boot generates ./gate/forwarding.secret mode 600 and ./gate/proxy.toml):
BEICHEN_EDGE_GATE=1 ./beichenmc-launch.sh server.toml
# Optional tuning: BEICHEN_GATE_BIND (0.0.0.0:25565), BEICHEN_GATE_BACKEND_ADDR
# (127.0.0.1:25566), BEICHEN_GATE_DIR, BEICHEN_PROXY_CONFIG, BEICHEN_GATE_SECRET_FILE,
# BEICHEN_GATE_BACKEND_NAME, BEICHEN_GATE_BACKEND_RESPAWN=0, BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS=5,
# BEICHEN_GATE_BACKEND_STABLE_SECS=30. Dry-run prints both commands without touching files:
./beichenmc-launch.sh --dry-run   # with BEICHEN_EDGE_GATE=1
beichenmc-proxy --config gate/proxy.toml --check-config   # fail-closed validation only
```

On first boot the launcher generates the forwarding secret once (`openssl`-equivalent randomness, mode `600`, never printed, never passed via argv/environment) and generates the gate proxy config via `beichenmc-proxy --generate-gate-config` (honoring the `BEICHEN_GATE_*` env above), then runs the proxy's own `--check-config`. Existing files are never overwritten.

### Security invariants (fail-closed, no silent downgrades)

- **Backend is loopback-only, enforced twice:** the launcher rejects a non-loopback `BEICHEN_GATE_BACKEND_ADDR` and a backend config whose `bind`/`server-ip` is not loopback on the gate port; the proxy (`limbo.standalone-gate = true`) re-validates every `restart-servers` address as loopback, distinct from its own `bind`, present in `[servers]`, and listed as a restart server.
- **Modern forwarding only:** gate mode requires `player-info-forwarding-mode = "modern"` (HMAC-SHA256-signed `velocity:player_info` carrying UUID, properties and the **client IP**) with a non-empty, non-placeholder secret of at least 16 bytes from a file. Legacy/none forwarding, a missing/short secret, disabled limbo, or disabled drop/initial-offline reconnect all refuse to start. The same secret file must be referenced by the backend's `forwarding.velocity_secret_file` (the launcher canonicalizes and compares paths; mismatch refuses to start). Keep the secret `0600`, out of version control, and never commit `gate/`.
- **Auth is preserved, not duplicated:** with the generated `online-mode = true` proxy, Mojang authentication happens once at the edge and the signed forwarding payload carries the verified identity/IP to the `online-mode = false` backend (the backend itself refuses the online-mode + Velocity combination). Set `BEICHEN_GATE_ONLINE_MODE=false` at generation time only if you intentionally run the proxy's built-in auth instead.
- **No secret leakage:** the secret appears in no command line, log line, `--dry-run` output, or generated proxy config (file reference only). Backend `trusted_proxies = ["127.0.0.1"]` is recommended in depth; the launcher warns when absent.

### Lifecycle: clean and failure behavior

| Event | Behavior |
| --- | --- |
| Planned hot-restart (`/hotrestart`, `SIGUSR2` to the launcher PID 1) | Launcher forwards `SIGUSR2` to the backend supervisor only. Tier 1/2 FD transfer keeps the proxy↔backend sockets and every player seamless; the limbo never engages. |
| Backend worker crash under `--supervise` | Supervisor respawns the worker under its own crash budget. Proxy connections drop → Restart-Limbo parks players (loading screen, no kick) → shared readiness probe → staggered reconnect. |
| Backend supervisor process exits nonzero/signal | Launcher respawns it after exponential backoff (1s doubling to 30s), mirroring the supervisor budget: a backend alive ≥ `BEICHEN_GATE_BACKEND_STABLE_SECS` (30s) resets the counter; more than `BEICHEN_GATE_BACKEND_MAX_QUICK_EXITS` (5) consecutive quick exits give up, stop the proxy, and propagate the backend status. The proxy listener stays up and players stay parked throughout. `BEICHEN_GATE_BACKEND_RESPAWN=0` disables respawn (teardown on first backend exit). |
| Backend clean stop (exit 0, e.g. console `stop`) | Launcher stops the proxy and exits `0`. No respawn. |
| Proxy exits (any status) | Launcher stops the backend and exits with the proxy's status — a gate with no edge listener is not left half-running. |
| `SIGTERM`/`SIGINT` to launcher | Forwarded as `SIGTERM` to both children; launcher reaps them and exits `0`. A second signal force-kills (`SIGKILL`) both children. `SIGHUP` forwards to the proxy only (its config-reload signal). |
| Preflight failure (bad configs, missing proxy binary, short/placeholder secret, public backend bind) | Nothing is spawned; launcher exits `2` (config) or `127` (missing binary) with the specific reason on stderr. |

### Native limits

- The gate covers the **Java edge listener**. Standalone native Bedrock in the backend process (`[bedrock]`, §2 non-goal) is not proxied: it keeps the `TransferPacket` fallback and its UDP/DTLS state never enters the limbo. For gated Bedrock, run the proxy's embedded Geyser in a normal multi-backend deployment instead — the generated gate config sets `[geyser] enabled = false`.
- Planned seamless hot-restart still requires the Linux `SCM_RIGHTS`/`memfd` path (§2); on Windows the gate degrades to limbo-park + respawn absorbs crashes but `/hotrestart` has no FD handoff to be seamless with.
- The launcher is PID 1 `sh` in gate mode (no `exec`), so container `SIGTERM` handling goes through its forwarding trap — allow the children their graceful shutdown window before the orchestrator escalates to `SIGKILL` (a second signal to the launcher escalates immediately).
- One gate backend per launcher: multi-mode networks keep using a standalone multi-backend proxy deployment, not `BEICHEN_EDGE_GATE`.
