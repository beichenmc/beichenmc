# Bench harness (`tools/bench`)

Compares `beichenmc` against the vanilla/Purpur oracle on RAM, tick time,
chunk-load latency, and CPU — all driven by real mineflayer clients + RCON.

Deps: reuses `../bots/node_modules` (mineflayer 4.39 / protocol 775, offline
auth). If `require` fails, run `npm ci` in `../bots` first.

## Usage

```sh
cd tools/bench
node bench.js \
  --host 127.0.0.1 --port 25590 \
  --rcon-port 25591 --rcon-pass oracle \
  --pid <server-pid> \
  --bots 10 --duration 60 \
  --scenario walk \
  [--label my-run] [--chunk-radius 3] [--far-y 120] [--mspt-cmd "tick query"] [--pid-expect S]
```

`--pid-expect S` (Linux) refuses to run unless `/proc/<pid>/cmdline` contains `S`,
so a wrapper (cargo, bash, a front) is never the sampled process.

Scenarios: `idle` | `walk` | `pvp-swarm` | `teleport-far`.
Joins are staggered 200 ms/bot (`--join-stagger`). Bots are named
`BenchBot0..N` (`--name-prefix`) and kicked (or `bot.quit()` — our server has
no `kick` yet) at the end.

## Metrics

| metric | source | cadence |
|---|---|---|
| `rss_mb`, `priv_mb` | Windows: persistent `powershell Get-Process -Id` loop (WorkingSet64 / PrivateMemorySize64). Linux: `/proc/<pid>/status` VmRSS/VmData | 1 Hz (`--sample-interval`) |
| `cpu_pct` | ΔTotalCpuSeconds/Δwall from the same samples. **% of one core** (100 = one core saturated); matches `top` convention | 1 Hz |
| `mspt`, `p50/p95/p99`, `tps` | RCON every 5 s. Auto-probes `tick query` (vanilla `Average time per tick: X ms`, `Percentiles: P50..P99`); falls back to `tps` (ours, `TickStats::tps_string`: `TPS from last 1m, 5s, 1s: 19.9 (3.2 MSPT)`). Override with `--mspt-cmd` | 0.2 Hz |
| `spawn_ms`, `spawn_chunk_ms` | per bot: connect→`spawn`, and spawn→all `(2r+1)²` columns (`--chunk-radius`, default r=3 → 49) loaded client-side via `bot.world.getColumns()` | once per join |
| `far_chunk_ms` | teleport-far only: per leg per bot, tp→region loaded (counts toward (0,0),(200,0),(400,0),(600,0) sequentially, cycling until `--duration`) | per cell leg |

`cpu_pct` >100 means multi-core use (e.g. 350 = 3.5 cores).

## Output

`$BENCH_RESULTS_DIR/<label>.json` (default `tools/bench/results/`) — `{bots, proc_samples[1Hz], mspt_samples[0.2Hz],
teleport_legs, rcon_errors, pid_cmdline, summary{min/mean/max/p95, sample_errors}}`
plus a printed table. `pid_cmdline` is the Linux command line of `--pid`;
`sample_errors` counts failed `/proc` reads (0 means the pid lived the whole run).

## v0.2.0 Benchmark Drivers

For reproducible v0.2.0 benchmarks against Purpur 26.3, Tier-2 entity scaling,
and batched WASM tick dispatch, see [`docs/perf/v0.2.0-benchmarks.md`](../../docs/perf/v0.2.0-benchmarks.md)
and the harnesses in this directory:

- `purpur_v020_shootout.js` — matched survival/Purpur shootout (`tools/bench/purpur-config/`).
- `uhc_night50_bench.js` — 50-bot 5000x5000 night world benchmark with vanilla mobcap.
- `tick_batch_live80.js` — 80-bot WASM tick-batch boundary benchmark.

## Scenario details / caveats

- **walk**: each bot walks to random points in a ±30-block box anchored at its
  spawn (move-and-rotate, no pathfinder — load stays on the server).
- **pvp-swarm**: every 600 ms each bot attacks its nearest sibling and walks
  toward it when out of reach (~3.2 m). Expect real damage; oracle is peaceful.
- **teleport-far**: bots are set `gamemode creative` first (survives the drop
  from `--far-y`, default 120). `tp` is RCON sequential per bot; the leg logs
  per-bot `arrive_ms` and `chunk_ms`. **On the vanilla oracle the far cells are
  ungenerated — `far_chunk_ms` measures chunk *generation*+load there**, not
  just I/O of a pregenerated world.
- **beichenmc gaps** (as of this writing): RCON has no
  `tp <name> <x> <y> <z>` (only player-`tp` and `tp <a> <b>`), so teleport-far
  legs record `rcon` errors instead of teleports — wire up `tp` coords in
  `crates/server/src/command/mod.rs` to fix. No `kick` either; bots fall back
  to `bot.quit()`.
- MSPT sampling adds one RCON command per 5 s onto the tick thread — negligible,
  but visible on an idle sub-ms server.
