# Beta bug intake — activation & contract

Lightweight, opt-in `/bug <note>` for the SMP beta. Two halves:

- **Engine** (`crates/beichen-commands/src/registrars/player/bug_cmds.rs`): captures the
  report in memory. No file I/O, no persistence, nothing runs unless enabled.
- **Sidecar** (`tools/smp/bug_sidecar.py`, stdlib-only Python): polls the engine over
  Source RCON, attaches the last 200 ticks of server logs (bounded by the engine's
  tick-start ring, not a TPS estimate), optionally flushes saves and attaches the raw
  Anvil records for the reported 3×3 chunks, redacts secrets/IPs, and writes JSONL
  reports. All file I/O happens here, off the tick thread.

## Activation (beta server)

1. Set the env var in the server process environment (panel/startup env), then restart:

   ```text
   BEICHEN_BUG_REPORTS=1        # also accepts true/yes (case-insensitive)
   ```

   Registration happens at dispatcher construction, so a restart is required.
   With the variable unset, `/bug` is an unknown command — no surface at all.
2. Keep RCON enabled and bound to loopback only (`rcon.port`, `rcon.password` in
   `server.properties`), per `SECURITY.md`. The sidecar must run on the same host.
3. Verify (sidecar stopped is fine):

   ```bash
   BEICHEN_RCON_PASSWORD=... python3 tools/smp/bug_sidecar.py check --port 25575
   # -> bug_sidecar: bug intake ENABLED ... BUGREPORTS queued=0 dropped=0
   ```

4. Run the collector (long-lived; reconnects on RCON errors):

   ```bash
   BEICHEN_RCON_PASSWORD=... python3 tools/smp/bug_sidecar.py collect \
     --log logs/latest.log --out bug-reports.jsonl
   ```

## Player contract

- `/bug <note…>` — any player, note required, max 280 chars (control chars stripped,
  clamped), one accepted report per player per 60 s. At most 32 reports may wait for
  collection; beyond that the player is told the backlog is full. Reply quotes a
  report number (`#12`) staff can correlate with the JSONL output.
- The report is **not** shown to the filing player beyond that number.

## Engine → sidecar contract (RCON)

Commands (op level 4; RCON/console run at op 4):

| Command | Reply |
|---|---|
| `bugreports status` | `BUGREPORTS queued=<n> dropped=<n>` |
| `bugreports take` | one `BUGREPORT <json>` line per queued report (FIFO, drains the queue), or `BUGREPORTS queued=0` |

Report JSON (`schema: 1`): `id`, `tick`, `tick_window{ticks,from_tick,from_unix_ms,
to_unix_ms}`, `unix_ms`, `player{name,uuid}`,
`dimension`, `pos[x,y,z]`, `yaw`, `pitch`, `on_ground`,
`blocks{below,feet,head}` (block ids), `motion_blocking_height` (player column,
null if the centre chunk is unloaded), `note`, and `chunks`: the 3×3 neighbourhood
around the player, each `{cx,cz,loaded}` plus, when loaded, `non_empty_total`,
`fluid_total`, and per-section `{y,non_empty,fluid,uniform?}` read from the cached
section counters (O(sections) — no block iteration on the tick thread).
Admission (cooldown/backlog/cooldown-map cap) is checked before that build, and the
assigned `id` is stamped into the JSON the sidecar prints. `tick_window` comes from a
bounded ring (256 entries) of real tick-start instants the server records each tick
while intake is enabled — the exact start of tick (current − 200), no TPS guess.

The sidecar adds `received_unix_ms` and `logs{path, tick_window, window_start_unix_ms,
window_end_unix_ms, line_count, lines}` — the log lines timestamped between
`tick_window.from_unix_ms` and `to_unix_ms`. Run the collector on the server
host for local `[HH:MM:SS]` logs; the two boundary seconds are included.
Lines are redacted (secret-looking `key=value` values, IP addresses) and truncated
to 300 chars; at most 500 lines are kept. Player IPs are never captured by the
engine half. Bad/short/unexpected RCON replies fail the round-trip (non-zero /
reconnect), never a silent empty success.

With `--world-dir <server world dir>` the sidecar additionally runs `save-all flush`
once per drained batch (validating the "Saved the game" reply), then reads each
report's loaded 3×3 chunks from the correct dimension's region files
(`dimensions/<namespace>/<dimension>/region/`) and attaches
`chunk_snapshots[]`: the raw Anvil record bytes exactly as stored (4-byte length +
compression byte + payload), base64. Unloaded/absent chunks are marked
(`not-loaded`/`not-present`), never fabricated. All of this file I/O is sidecar-side.

## Verification (focused)

```bash
# Engine unit tests (note sanitize, cooldown/queue-cap logic, chunk summary):
cargo test --locked -p beichen-commands bug_cmds

# Sidecar syntax + log-window/redaction smoke (no server needed):
python3 -m py_compile tools/smp/bug_sidecar.py
python3 tools/smp/bug_sidecar.py --help
python3 tools/smp/bug_sidecar.py collect --help

# Same environment as the lockstep lab. Starts a private server with intake
# enabled, files a report from a bot, checks its ID, decodes all nine terrain
# records and verifies a 200-tick window after the ring wraps.
python3 tools/smp/lab.py report --out-dir run/bug-lab
```

Known limits: reports live only in memory — a server restart drops uncollected
reports (by design: no persistence files). Chunk snapshots need the sidecar on
the same host/filesystem as the world dir (loopback RCON by design).
