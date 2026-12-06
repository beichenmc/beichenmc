#!/usr/bin/env node
// bench.js — load/latency benchmark harness for beichenmc vs vanilla/Purpur.
//
// Spawns N mineflayer bots (protocol 775, offline mode, staggered joins),
// optionally summons --mobs N zombies around the joined bot cluster (extra
// mob-AI/pathfinding load for the scenario), runs a scenario, and samples:
//   - RAM every second: Linux VmRSS / VmData of --pid (/proc/<pid>/status);
//     Windows WorkingSet64 / PrivateMemorySize64 (Get-Process)
//   - CPU: % of one core from utime+stime deltas (/proc/<pid>/stat); Get-Process CPU on Windows
//   - MSPT/TPS every 5 s via RCON (`tick query` on vanilla 26.1, `tps` on ours)
//   - chunk-load latency: ms from spawn / far-teleport until --chunk-radius
//     columns around the position are loaded client-side
//
// Deps: resolves mineflayer from ../bots/node_modules (run `npm ci` there first).
//
// Known target gaps (as of writing):
//   * Our server has no RCON-usable `tp <name> <x> <y> <z>` (crates/server
//     command/mod.rs only registers `tp <self> <x> <y> <z>` for players and
//     `tp <a> <b>`), so teleport-far logs rcon errors on beichenmc.
//   * Our server has no `kick` command — teardown falls back to bot.quit().

'use strict';
const path = require('path');
const fs = require('fs');
const { spawn } = require('child_process');
const os = require('os');
const hostload = require('./hostload');

const BOTS_DIR = path.join(__dirname, '..', 'bots');
// Bot stack: the 26.3 stack in tools/bots/node263 by default (as tools/bots/lib/harness.js with BEICHEN_BOT_PROTOCOL=26.3).
// Its mineflayer ends every client tick with `tick_end`; the older 26.1 stack in tools/bots does not, and since the server
// enforces vanilla's one position packet per client tick (`ServerGamePacketListenerImpl.handleMovePlayer`, cleared only by
// `handleClientTickEnd`) its bots are kicked with `invalid_player_movement` (nextwave22's perf step, 2026-11-24).
// BEICHEN_BOT_PROTOCOL=26.1 still selects the old stack.
const VERSION = process.env.BEICHEN_BOT_PROTOCOL || '26.3';
const BOT_STACK = VERSION === '26.3' || VERSION === '1.21.11' ? path.join(BOTS_DIR, 'node263') : BOTS_DIR;
const mineflayer = require(require.resolve('mineflayer', { paths: [BOT_STACK] }));
const FAR_CELLS = [[0, 0], [200, 0], [400, 0], [600, 0], [800, 0], [1000, 0], [1200, 0], [1400, 0], [1600, 0], [1800, 0], [2000, 0], [2200, 0]]; // all 12 uhcmundo12 banked cells

// ---------------------------------------------------------------- args ------
function usage(msg) {
  if (msg) console.error('error: ' + msg);
  console.error(`usage: node bench.js --host H --port P --rcon-port RP --rcon-pass PW --pid N
          --bots N --duration S --scenario idle|walk|pvp-swarm|teleport-far
          [--mobs N] [--label L] [--name-prefix P] [--join-stagger MS]
          [--chunk-radius R] [--far-y Y] [--mspt-cmd C] [--sample-interval MS] [--pid-expect S]
          [--host-json FILE] [--capture-cmd CMD] [--pre-cmd "C1;;C2"] [--pre-wait "CMD=TEXT"]
          --mobs N summons N zombies around the bot cluster before the scenario (default 0).
          --pre-cmd runs RCON commands (";;"-separated) once every bot has joined, before the window.
          --pre-wait then polls CMD over RCON until its reply contains TEXT (120 s limit; a miss fails the run).`);
  process.exit(msg ? 2 : 0);
}
function parseArgs(argv) {
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--help' || argv[i] === '-h') usage();
    if (!argv[i].startsWith('--')) usage('unexpected arg ' + argv[i]);
    const k = argv[i].slice(2);
    if (i + 1 >= argv.length) usage('missing value for --' + k);
    a[k] = argv[++i];
  }
  const req = ['host', 'port', 'rcon-port', 'rcon-pass', 'pid', 'bots', 'duration', 'scenario'];
  for (const k of req) if (a[k] === undefined) usage('missing --' + k);
  const scenario = a['scenario'];
  if (!['idle', 'walk', 'pvp-swarm', 'teleport-far'].includes(scenario))
    usage('bad --scenario ' + scenario);
  return {
    host: a['host'],
    port: +a['port'],
    rconPort: +a['rcon-port'],
    rconPass: a['rcon-pass'],
    pid: +a['pid'],
    bots: +a['bots'],
    durationSec: +a['duration'],
    scenario,
    mobs: Math.max(0, Math.floor(+(a['mobs'] ?? 0)) || 0),
    label: a['label'] || `bench-${scenario}-p${+a['port']}-${new Date().toISOString().replace(/[:.]/g, '').slice(0, 15)}`,
    namePrefix: a['name-prefix'] || 'BenchBot',
    joinStaggerMs: +(a['join-stagger'] ?? 200),
    chunkRadius: +(a['chunk-radius'] ?? 3),
    farY: +(a['far-y'] ?? 120),
    msptCmd: a['mspt-cmd'] || null,          // default: probe tick query, fall back to tps
    sampleIntervalMs: +(a['sample-interval'] ?? 1000),
    pidExpect: a['pid-expect'] || null,
    hostJson: a['host-json'] || null,       // run_v1.sh --quiet-check sample taken before boot
    captureCmd: a['capture-cmd'] || null,   // RCON command run once at the end of the scenario (e.g. "tps phases")
    // RCON commands run after the joins and before the measured window (a UHC match start), and the reply to
    // wait for before the window opens (`uhc status=state=PLAYING`).
    preCmds: (a['pre-cmd'] || '').split(';;').map((s) => s.trim()).filter(Boolean),
    preWait: a['pre-wait'] || null,
  };
}

// ---------------------------------------------------------------- rcon ------
// The Source-RCON client lives in ./rcon.js, shared with run_v1.sh's post-boot steps (the gamerule set that
// keeps Purpur's arena mob-free). Kept as a thin alias so the call sites below read unchanged.
const rcon = require('./rcon');
const rconClient = rcon.client;

// ------------------------------------------------------- process sampler ----
// Windows: one persistent powershell loop printing CSV lines every second:
//   ms_since_epoch,WorkingSet64,PrivateMemorySize64,TotalCpuSeconds
// Linux: reads /proc/<pid>/{status,stat} directly.
// CPU% is computed here from consecutive TotalCpuSeconds deltas:
//   cpuPct = dCpuSec / dWallSec * 100   (100 = one fully busy core)
// Linux identity of --pid (command line and comm), recorded in the output so the sampled
// process is auditable. Null when /proc/<pid> is unreadable, and on Windows.
function procIdentity(pid) {
  if (process.platform === 'win32') return null;
  try {
    const cmdline = fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0').filter(Boolean).join(' ');
    const comm = fs.readFileSync(`/proc/${pid}/comm`, 'utf8').trim();
    return { cmdline, comm };
  } catch { return null; }
}
// onError runs once per failed sample (process gone or /proc unreadable).
function startProcSampler(pid, intervalMs, onSample, onError = () => {}) {
  if (process.platform !== 'win32') {
    const clkTck = 100; // USER_HZ is 100 on every mainstream linux config
    let alive = true;
    const timer = setInterval(() => {
      try {
        const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
        const stat = fs.readFileSync(`/proc/${pid}/stat`, 'utf8');
        const rssKb = +/VmRSS:\s+(\d+)/.exec(status)[1] * 1024;
        const privKb = +/VmData:\s+(\d+)/.exec(status)[1] * 1024;
        const f = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
        const cpuSec = (+f[11] + +f[12]) / clkTck; // utime + stime
        onSample({ t: Date.now(), rssBytes: rssKb, privBytes: privKb, cpuSec });
      } catch { onError(); /* process gone or /proc unreadable */ }
    }, intervalMs);
    return () => { alive = false; clearInterval(timer); };
  }
  // win32
  const ps = spawn('powershell', ['-NoProfile', '-NonInteractive', '-Command',
    `$tp=${pid}; ` +
    `while ($true) { ` +
    `  $p = Get-Process -Id $tp -ErrorAction SilentlyContinue; ` +
    `  if ($p -eq $null) { Write-Output "$([DateTimeOffset]::Now.ToUnixTimeMilliseconds()),-1,-1,-1"; break } ` +
    `  Write-Output ("{0},{1},{2},{3}" -f [DateTimeOffset]::Now.ToUnixTimeMilliseconds(), $p.WorkingSet64, $p.PrivateMemorySize64, $p.CPU); ` +
    `  Start-Sleep -Milliseconds ${intervalMs} ` +
    `}`], { stdio: ['ignore', 'pipe', 'ignore'] });
  let buf = '';
  ps.stdout.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i).trim(); buf = buf.slice(i + 1);
      if (!line) continue;
      const [t, rss, priv, cpu] = line.split(',').map(Number);
      if (rss >= 0) onSample({ t, rssBytes: rss, privBytes: priv, cpuSec: cpu });
    }
  });
  return () => { try { ps.kill(); } catch {} };
}

// ------------------------------------------------------------ mspt parse ----
// Vanilla `tick query`:
//   "Target tick rate: 20.0 per second.\nAverage time per tick: 0.1ms (Target: 50.0ms)"
//   "Percentiles: P50: 0.1ms P95: 0.1ms P99: 0.1ms. Sample: 100"
// Ours `/tps` (crates/server/src/server.rs TickStats::tps_string):
//   "TPS from last 1m, 5s, 1s: 19.9 (3.2 MSPT)"
function parseMspt(text) {
  const m = /Average time per tick:\s*([\d.]+)ms/.exec(text);
  if (m) {
    const p = /P50:\s*([\d.]+)ms\s*P95:\s*([\d.]+)ms\s*P99:\s*([\d.]+)ms/.exec(text);
    const r = /Target tick rate:\s*([\d.]+)/.exec(text);
    return {
      mspt: +m[1],
      p50: p ? +p[1] : null, p95: p ? +p[2] : null, p99: p ? +p[3] : null,
      tps: r ? +r[1] : null,
    };
  }
  const t = /\(([\d.]+)\s*MSPT\)/.exec(text);
  if (t) {
    const tp = /:\s*([\d.]+)\s*\(/.exec(text);
    const w = /worst 5s\/1m:\s*([\d.]+)\/([\d.]+)ms/.exec(text);
    return { mspt: +t[1], p50: null, p95: null, p99: null, tps: tp ? +tp[1] : null, worst5s: w ? +w[1] : null, worst1m: w ? +w[2] : null };
  }
  return null;
}

// -------------------------------------------------------------- chunks ------
function loadedColumnSet(bot) {
  const s = new Set();
  let cols;
  try { cols = bot.world.getColumns(); } catch { return s; }
  for (const c of cols || []) {
    const x = c.chunkX !== undefined ? +c.chunkX : +c.x;
    const z = c.chunkZ !== undefined ? +c.chunkZ : +c.z;
    s.add(x + ',' + z);
  }
  return s;
}
// Count columns of `bot` inside the r-radius square centered on chunk (cx,cz).
function countAround(set, cx, cz, r) {
  let n = 0;
  for (let dx = -r; dx <= r; dx++) for (let dz = -r; dz <= r; dz++)
    if (set.has((cx + dx) + ',' + (cz + dz))) n++;
  return n;
}
// ms until the r-radius square around block pos (x,z) is fully loaded for `bot`.
// Also returns columns seen and whether it timed out.
async function waitRegionLoaded(bot, x, z, r, timeoutMs) {
  const need = (2 * r + 1) ** 2;
  const cx = Math.floor(x / 16), cz = Math.floor(z / 16);
  const t0 = Date.now();
  let last = 0;
  while (Date.now() - t0 < timeoutMs) {
    last = countAround(loadedColumnSet(bot), cx, cz, r);
    if (last >= need) break;
    await sleep(50);
  }
  return { ms: Date.now() - t0, columns: last, needed: need, complete: last >= need };
}
// ms until bot's entity position is within `dist` of (x,z) horizontally.
async function waitArrived(bot, x, z, dist, timeoutMs) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeoutMs) {
    const p = bot.entity && bot.entity.position;
    if (p && Math.abs(p.x - x) <= dist && Math.abs(p.z - z) <= dist)
      return { ms: Date.now() - t0, arrived: true };
    await sleep(25);
  }
  return { ms: Date.now() - t0, arrived: false };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const stats = (arr) => {
  if (!arr.length) return null;
  const s = [...arr].sort((a, b) => a - b);
  const mean = s.reduce((a, b) => a + b, 0) / s.length;
  return {
    min: +s[0].toFixed(2), mean: +mean.toFixed(2), max: +s[s.length - 1].toFixed(2),
    p95: +s[Math.min(s.length - 1, Math.floor(0.95 * (s.length - 1)))].toFixed(2),
    n: s.length,
  };
};

// ------------------------------------------------------------- bots ---------
// A kick reason is a chat component object on 26.x stacks; String() would print "[object Object]".
function reasonText(r) {
  return typeof r === 'string' ? r : JSON.stringify(r);
}

function spawnOne(a, i) {
  const username = `${a.namePrefix}${i}`;
  return new Promise((resolve) => {
    const t0 = Date.now();
    const bot = mineflayer.createBot({ host: a.host, port: a.port, username, version: VERSION, auth: 'offline' });
    const rec = { name: username, spawn_ms: null, chunk_ms: null, columns: null, error: null };
    const to = setTimeout(() => { rec.error = 'spawn timeout'; resolve({ bot: null, rec }); }, 30000);
    bot.once('spawn', async () => {
      rec.spawn_ms = Date.now() - t0;
      clearTimeout(to);
      bot.on('kicked', (r) => { rec.kicked = reasonText(r).slice(0, 200); });
      bot.on('error', (e) => { rec.err_late = String(e).slice(0, 200); });
      // spawn chunk-load latency: columns around actual spawn position
      const p = bot.entity.position;
      const wr = await waitRegionLoaded(bot, p.x, p.z, a.chunkRadius, 30000);
      rec.chunk_ms = wr.ms; rec.columns = wr.columns; rec.needed = wr.needed;
      rec.chunk_complete = wr.complete;
      resolve({ bot, rec });
    });
    bot.once('kicked', (r) => { clearTimeout(to); rec.error = 'kicked ' + reasonText(r).slice(0, 150); resolve({ bot: null, rec }); });
    bot.once('error', (e) => { clearTimeout(to); rec.error = String(e).slice(0, 200); resolve({ bot: null, rec }); });
  });
}

function faceTowards(bot, tx, ty, tz) {
  const p = bot.entity.position;
  const dx = tx - p.x, dz = tz - p.z;
  const yaw = Math.atan2(-dx, -dz);           // mineflayer yaw convention
  const dist = Math.hypot(dx, dz);
  const pitch = Math.atan2(-(ty - (p.y + 1.62)), dist);
  bot.look(yaw, pitch);
}

// ------------------------------------------------------- mob load (--mobs) --
// RCON-summon N zombies in a ring of random offsets within ~24 blocks of the
// joined bots' spawn centroid: extra mob-AI/pathfinding load for the measured
// window (mostly meaningful with --scenario walk, but valid for any).
// Summon failures are recorded, never fatal.
async function summonMobs(rc, bots, n) {
  const out = { requested: n, summoned: 0, entities: [], errors: [] };
  if (!bots.length) { out.errors.push('no bots joined — no cluster anchor'); return out; }
  const c = bots.reduce((acc, b) => {
    const p = b.entity.position;
    return { x: acc.x + p.x / bots.length, y: acc.y + p.y / bots.length, z: acc.z + p.z / bots.length };
  }, { x: 0, y: 0, z: 0 });
  for (let i = 0; i < n; i++) {
    const ang = (2 * Math.PI * i) / n + Math.random() * 0.5; // ring + jitter
    const r = 6 + Math.random() * 18;                        // 6..24 blocks
    const x = +(c.x + Math.cos(ang) * r).toFixed(2);
    const y = +c.y.toFixed(2);
    const z = +(c.z + Math.sin(ang) * r).toFixed(2);
    const reply = await rc.cmd(`summon minecraft:zombie ${x} ${y} ${z}`);
    const ok = reply.ok && !/unknown|error|failed|unable|invalid|incorrect|no player|exception/i.test(reply.text);
    out.entities.push({ i, x, y, z, ok, reply: reply.text.slice(0, 120) });
    if (ok) out.summoned++;
    else out.errors.push({ i, err: reply.text.slice(0, 120) });
  }
  return out;
}

// ---------------------------------------------------------- scenarios -------
async function scenarioIdle(ctx) { /* bots stand still for the whole window */ }

async function scenarioWalk(ctx, abort) {
  // Random walking inside a 60x60 area centered on each bot's spawn point.
  // Move-and-rotate without pathfinder (keeps load on the server, not the bot).
  const BOX = 30; // ±30 blocks → 60-block area
  const anchors = new Map(ctx.bots.map((b) => [b.username, b.entity.position.clone()]));
  const perBot = ctx.bots.map((bot) => (async () => {
    const anchor = anchors.get(bot.username);
    while (!abort()) {
      const tx = anchor.x + (Math.random() * 2 - 1) * BOX;
      const tz = anchor.z + (Math.random() * 2 - 1) * BOX;
      faceTowards(bot, tx, bot.entity.position.y, tz);
      bot.setControlState('forward', true);
      const t0 = Date.now();
      while (Date.now() - t0 < 4000 && !abort()) {
        const p = bot.entity.position;
        if (Math.hypot(p.x - tx, p.z - tz) < 2) break;
        if (Math.random() < 0.10) bot.setControlState('jump', true);
        else bot.setControlState('jump', false);
        await sleep(150);
      }
      bot.setControlState('forward', false);
      bot.setControlState('jump', false);
      await sleep(200 + Math.random() * 400);
    }
  })());
  await Promise.all(perBot);
}

async function scenarioPvpSwarm(ctx, abort) {
  // Every 600 ms each bot attacks its nearest sibling; walks toward it when out
  // of melee reach so the swarm actually converges.
  const perBot = ctx.bots.map((bot) => (async () => {
    while (!abort()) {
      const me = bot.entity && bot.entity.position;
      if (me) {
        let best = null, bestD = Infinity;
        for (const e of Object.values(bot.entities)) {
          if (!e || e === bot.entity || e.type !== 'player') continue;
          const d = me.distanceTo(e.position);
          if (d < bestD) { bestD = d; best = e; }
        }
        if (best) {
          faceTowards(bot, best.position.x, best.position.y, best.position.z);
          if (bestD > 3.2) bot.setControlState('forward', true);
          else bot.setControlState('forward', false);
          try { bot.attack(best); } catch {}
        }
      }
      await sleep(600);
    }
    bot.setControlState('forward', false);
  })());
  await Promise.all(perBot);
}

async function scenarioTeleportFar(ctx, abort, deadline) {
  // Cycle the arena grid (0,0),(200,0),(400,0),(600,0): tp every bot to the
  // cell, then record per-bot time until its chunkRadius region is loaded.
  // On vanilla these cells are ungenerated → measures generation+load.
  let cellIdx = 0;
  while (!abort() && Date.now() < deadline) {
    const [x, z] = FAR_CELLS[cellIdx % FAR_CELLS.length];
    cellIdx++;
    const leg = { cell: [x, z], t: Date.now() - ctx.t0, bots: [] };
    for (const bot of ctx.bots) {
      const dx = (Math.random() * 16 - 8), dz = (Math.random() * 16 - 8);
      const r = await ctx.rc.cmd(`tp ${bot.username} ${x + dx} ${ctx.a.farY} ${z + dz}`);
      leg.bots.push({ name: bot.username, rcon: r.text.slice(0, 120), rcon_ok: r.ok });
    }
    // measure arrival + region load for every bot concurrently
    const waits = ctx.bots.map((bot, i) => (async () => {
      const tStart = Date.now();
      const arr = await waitArrived(bot, x, z, 24, 15000);
      const wr = await waitRegionLoaded(bot, x, z, ctx.a.chunkRadius, 30000);
      Object.assign(leg.bots[i], {
        arrive_ms: arr.ms, arrived: arr.arrived,
        chunk_ms: Date.now() - tStart, columns: wr.columns,
        needed: wr.needed, complete: wr.complete,
      });
    })());
    await Promise.all(waits);
    ctx.teleportLegs.push(leg);
    console.log(`  [teleport-far] cell (${x},${z}): ` +
      leg.bots.map((b) => `${b.name.replace(ctx.a.namePrefix, '')}:${b.complete ? b.chunk_ms + 'ms' : 'TIMEOUT(' + b.columns + '/' + b.needed + ')'}`).join(' '));
    await sleep(2000); // settle between legs
  }
}

// ---------------------------------------------------------------- main ------
async function main() {
  const a = parseArgs(process.argv.slice(2));
  // The sampled pid must be the server itself. On Linux its cmdline goes into the output,
  // and --pid-expect (when given) must appear in it, so no wrapper (cargo, bash, front) is measured.
  const ident = procIdentity(a.pid);
  if (process.platform !== 'win32') {
    if (!ident) usage(`pid ${a.pid} has no readable /proc entry`);
    if (a.pidExpect && !ident.cmdline.includes(a.pidExpect))
      usage(`pid ${a.pid} cmdline lacks '${a.pidExpect}': ${ident.cmdline.slice(0, 160)}`);
  }
  let sampleErrors = 0;
  const t0 = Date.now();
  const procSamples = [];
  const msptSamples = [];
  const rconErrors = [];
  const teleportLegs = [];
  let aborted = false;

  // ---- proc sampler (starts immediately: covers join-phase memory growth)
  let prev = null;
  const stopSampler = startProcSampler(a.pid, a.sampleIntervalMs, (s) => {
    const cpuPct = prev ? ((s.cpuSec - prev.cpuSec) / ((s.t - prev.t) / 1000)) * 100 : null;
    prev = s;
    procSamples.push({ t: s.t, rss_mb: +(s.rssBytes / 1048576).toFixed(1), priv_mb: +(s.privBytes / 1048576).toFixed(1), cpu_pct: cpuPct === null ? null : +cpuPct.toFixed(1) });
  }, () => { sampleErrors++; });

  // ---- rcon + mspt probe
  const rc = rconClient(a.host, a.rconPort, a.rconPass);
  await rc.ready;
  let msptCmd = a.msptCmd;
  if (!msptCmd) {
    const probe = await rc.cmd('tick query');
    msptCmd = parseMspt(probe.text) ? 'tick query' : 'tps';
    console.log(`mspt probe: 'tick query' -> ${JSON.stringify(probe.text.slice(0, 110))}… using '${msptCmd}'`);
  }
  const msptTimer = setInterval(async () => {
    const r = await rc.cmd(msptCmd);
    const parsed = r.ok ? parseMspt(r.text) : null;
    if (!r.ok) rconErrors.push({ t: Date.now() - t0, cmd: msptCmd, err: r.text.slice(0, 120) });
    msptSamples.push({ t: Date.now() - t0, cmd: msptCmd, ...(parsed || {}), raw: parsed ? undefined : r.text.slice(0, 160) });
  }, 5000);
  // first sample right away
  rc.cmd(msptCmd).then((r) => {
    const parsed = r.ok ? parseMspt(r.text) : null;
    msptSamples.push({ t: Date.now() - t0, cmd: msptCmd, ...(parsed || {}), raw: parsed ? undefined : r.text.slice(0, 160) });
  });

  // ---- bots: staggered joins, 200 ms apart
  console.log(`spawning ${a.bots} bots @ ${a.host}:${a.port} (stagger ${a.joinStaggerMs}ms, scenario=${a.scenario})`);
  const joins = [];
  for (let i = 0; i < a.bots; i++) {
    joins.push(sleep(i * a.joinStaggerMs).then(() => spawnOne(a, i)));
  }
  const results = await Promise.all(joins);
  const bots = results.map((r) => r.bot).filter(Boolean);
  const botRecords = results.map((r) => r.rec);
  const okN = bots.length, failN = a.bots - okN;
  console.log(`joined ${okN}/${a.bots} bots` +
    (failN ? ' | failures: ' + botRecords.filter((r) => r.error).map((r) => `${r.name}:${r.error}`).join('; ') : ''));

  // ---- optional mob load: N zombies around the bot cluster (--mobs N),
  // placed before the measured window starts.
  const mobLoad = await summonMobs(rc, bots, a.mobs);
  if (a.mobs > 0) {
    console.log(`mobs: summoned ${mobLoad.summoned}/${a.mobs} zombies around the cluster` +
      (mobLoad.errors.length ? ` | errors: ${JSON.stringify(mobLoad.errors.slice(0, 3))}` : ''));
  }

  // ---- optional state setup: the measured window starts in the state these commands reach.
  const preRun = [];
  for (const cmd of a.preCmds) {
    const r = await rc.cmd(cmd);
    preRun.push({ cmd, ok: r.ok, text: (r.text || '').slice(0, 200) });
    console.log(`pre-cmd '${cmd}': ${(r.text || '').slice(0, 120)}`);
  }
  if (a.preWait) {
    const eq = a.preWait.indexOf('=');
    const [waitCmd, waitText] = [a.preWait.slice(0, eq), a.preWait.slice(eq + 1)];
    const until = Date.now() + 120000;
    let reached = false;
    while (Date.now() < until && !reached) {
      const r = await rc.cmd(waitCmd);
      reached = r.ok && r.text.includes(waitText);
      if (!reached) await sleep(1000);
    }
    if (!reached) {
      console.error(`pre-wait: '${waitCmd}' never answered '${waitText}' within 120 s`);
      process.exit(5);
    }
    console.log(`pre-wait: '${waitCmd}' answers '${waitText}'`);
  }

  const scenarioDeadline = Date.now() + a.durationSec * 1000;
  const loadStart = process.platform === 'linux' ? hostload.snapshot() : null;
  console.log(`scenario '${a.scenario}' for ${a.durationSec}s…`);
  const ctx = { a, rc, bots, t0, teleportLegs };
  const scnAbort = () => aborted || Date.now() >= scenarioDeadline;

  // SIGINT → teardown path still runs (kick bots, write results)
  process.on('SIGINT', () => { aborted = true; console.log('\nSIGINT — aborting, cleaning up…'); });

  const scenarioFn = { idle: scenarioIdle, walk: scenarioWalk, 'pvp-swarm': scenarioPvpSwarm, 'teleport-far': scenarioTeleportFar }[a.scenario];
  if (a.scenario === 'teleport-far') {
    // creative so far-cell falls don't kill the bots mid-measurement
    for (const b of bots) await rc.cmd(`gamemode creative ${b.username}`);
    await scenarioTeleportFar(ctx, scnAbort, scenarioDeadline);
  } else {
    const runner = scenarioFn(ctx, scnAbort);
    while (Date.now() < scenarioDeadline && !aborted) await sleep(250);
    aborted = true;              // signal scenario loops to unwind
    await runner.catch(() => {});
  }
  const loadEnd = loadStart ? hostload.snapshot() : null;
  let captured = null;
  if (a.captureCmd) {
    const r = await rc.cmd(a.captureCmd);
    captured = { cmd: a.captureCmd, ok: r.ok, text: r.text };
    console.log(`captured '${a.captureCmd}':\n${r.text}`);
  }

  // ---- teardown: kick bots via rcon (vanilla), fall back to bot.quit() (ours
  //      has no `kick` yet); then end() anything still connected.
  for (const b of bots) {
    const r = await rc.cmd(`kick ${b.username} bench done`);
    if (!r.ok || /unknown|incomplete|no player|error/i.test(r.text)) {
      try { b.quit('bench done'); } catch {}
      rconErrors.push({ t: Date.now() - t0, cmd: 'kick', err: r.text.slice(0, 120) });
    }
  }
  await sleep(500);
  for (const b of bots) { try { b.end(); } catch {} }

  clearInterval(msptTimer);
  stopSampler();
  rc.close();

  // ---- results
  const cpuArr = procSamples.map((s) => s.cpu_pct).filter((v) => v !== null);
  const rssArr = procSamples.map((s) => s.rss_mb);
  const privArr = procSamples.map((s) => s.priv_mb);
  const msptArr = msptSamples.map((s) => s.mspt).filter((v) => v != null);
  const msptP95Arr = msptSamples.map((s) => s.p95).filter((v) => v != null);
  const worst5sArr = msptSamples.map((s) => s.worst5s).filter((v) => v != null);
  const spawnChunk = botRecords.map((r) => r.chunk_ms).filter((v) => v != null);
  const spawnMs = botRecords.map((r) => r.spawn_ms).filter((v) => v != null);
  const farChunk = teleportLegs.flatMap((l) => l.bots.map((b) => (b.complete ? b.chunk_ms : null))).filter((v) => v != null);

  const out = {
    label: a.label,
    started_at: new Date(t0).toISOString(),
    args: { host: a.host, port: a.port, pid: a.pid, bots: a.bots, duration_s: a.durationSec, scenario: a.scenario, mobs: a.mobs, chunk_radius: a.chunkRadius, far_y: a.farY, mspt_cmd: msptCmd, platform: `${os.type()} ${os.release()}`, harness_nice: Number(process.env.BENCH_HARNESS_NICE || 0) },
    pid_cmdline: ident ? ident.cmdline : null,  // Linux: what --pid actually is
    host: loadStart ? {
      // Foreign-load evidence (tools/bench/hostload.js): busy % of the bench CPUs and of every other CPU
      // over the scenario window, load average and PSI at its end, and the pre-boot --quiet-check sample.
      ...hostload.describe(loadStart, loadEnd, hostload.benchCpusFromEnv()),
      ...hostload.loadavg(), psi_cpu_some: hostload.psiCpu(), allowed_cpus: hostload.allowedCpus(),
      cpuset_active: process.env.BEICHEN_CPUSET_ACTIVE || null,
      pre_check: a.hostJson && fs.existsSync(a.hostJson) ? JSON.parse(fs.readFileSync(a.hostJson, 'utf8')) : null,
    } : null,
    captured,
    pre: preRun,                   // --pre-cmd: each command and its reply (the state the window was measured in)
    bots: botRecords,
    mobs: mobLoad,                 // --mobs N: per-zombie summon positions + replies
    proc_samples: procSamples,     // 1 Hz: t, rss_mb, priv_mb, cpu_pct
    mspt_samples: msptSamples,     // 0.2 Hz
    teleport_legs: teleportLegs,
    rcon_errors: rconErrors,
    summary: {
      bots_joined: okN, bots_failed: failN,
      mobs_summoned: mobLoad.summoned,
      spawn_ms: stats(spawnMs),
      spawn_chunk_ms: stats(spawnChunk),
      far_chunk_ms: stats(farChunk),
      rss_mb: stats(rssArr), priv_mb: stats(privArr), cpu_pct: stats(cpuArr),
      mspt: stats(msptArr),
      mspt_p95: stats(msptP95Arr),   // vanilla `tick query` P95 only; null on ours
      worst5s_ms: stats(worst5sArr), // ours `tps` trailing worst only; null on JVM
      sample_errors: sampleErrors,   // failed /proc reads (pid gone or unreadable)
    },
  };
  const dir = process.env.BENCH_RESULTS_DIR || path.join(__dirname, 'results');
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, a.label.replace(/[^\w.-]/g, '_') + '.json');
  fs.writeFileSync(file, JSON.stringify(out, null, 2));

  // ---- summary table
  const row = (name, st, unit) => st ? `  ${name.padEnd(16)} ${String(st.min).padStart(8)} ${String(st.mean).padStart(8)} ${String(st.max).padStart(8)} ${String(st.p95).padStart(8)}  n=${st.n} ${unit}` : `  ${name.padEnd(16)}   (no samples)`;
  console.log('\n=== bench summary: ' + a.label + ' ===');
  console.log('  metric                 min     mean      max      p95');
  console.log(row('rss_mb', out.summary.rss_mb, 'MB'));
  console.log(row('priv_mb', out.summary.priv_mb, 'MB'));
  console.log(row('cpu_pct', out.summary.cpu_pct, '% of 1 core'));
  console.log(row('mspt', out.summary.mspt, 'ms'));
  console.log(row('mspt_p95', out.summary.mspt_p95, 'ms (tick query P95)'));
  console.log(row('worst5s_ms', out.summary.worst5s_ms, 'ms (ours tps worst)'));
  console.log(row('spawn_ms', out.summary.spawn_ms, 'ms'));
  console.log(row('spawn_chunk_ms', out.summary.spawn_chunk_ms, `ms (${a.chunkRadius * 2 + 1}x${a.chunkRadius * 2 + 1} cols)`));
  console.log(row('far_chunk_ms', out.summary.far_chunk_ms, 'ms'));
  console.log(`  rcon_errors: ${rconErrors.length}` + (rconErrors.length ? ' (first: ' + JSON.stringify(rconErrors[0]) + ')' : ''));
  console.log(`  mobs: ${mobLoad.summoned}/${a.mobs} zombies summoned around the cluster`);
  console.log(`  sample_errors: ${sampleErrors} (failed /proc reads; 0 = the pid lived for the whole run)`);
  console.log('  wrote ' + file);
}

main().catch((e) => { console.error('FATAL', e); process.exit(1); });
