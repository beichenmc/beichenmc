// generation_soak.js — keep N bots roaming a GENERATING world so chunks are
// continuously generated, loaded, unloaded and re-loaded, while sampling the
// server's memory and diagnostics so a leak of the "entity read wedged" kind
// shows up as a curve instead of a single log line (plan verification item 6:
// RSS growth < 50 MB, zero errors).
//
// Why roaming matters: an arena world parks every bot in a fixed bank of
// chunks, so after the first minute nothing generates and nothing evicts — the
// soak in `meetups_soak.js` never exercises the generation/eviction state
// machine. Here each bot walks a long straight line (a fresh heading every
// `ROAM_TURN_S`), which pulls new chunk columns into view and drops the old
// ones out, so every minute brings generations, loads, evictions and re-loads.
//
// The driver is one process: bots + a sampler, one log.
//
// Usage:
//   node tools/bots/generation_soak.js <host> <port> <rconPort> <rconPass> [n=6]
//                                      [--duration <minutes>] [--sample-s <s>]
//                                      [--pid <server-pid>] [--rss-csv <path>]
//
// Env: SOAK_STATUS_S (status period, default 60), SOAK_STAGGER_S (login gap,
// default 3, floor 3), SOAK_ACT_S (AFK nudge threshold, default 45, max 60).
//
// Sampler (every `--sample-s`, default 60 s, plus a final sample on exit):
//   * RSS from /proc/<pid>/status `VmRSS` (and `VmHWM`),
//   * RCON `/tps` (TPS + MSPT),
//   * the server log's warning/error counts plus the two deferred-unload
//     counters and every distinct warning line (from the log file),
//   * the decode tap's report (`packets`, `errors`) when reachable.
//
// Exit: 1 when the RSS bar fails (RSS growth after the first minute must stay under 50 MB) or when a bot recorded a
// client decode error (client_decode_errors); 0 otherwise.
//
// `--roam` semantics are this script's only mode: it is the sibling of
// `meetups_soak.js`, which keeps bots parked for autohost rounds.
const fs = require('fs');
const path = require('path');
const H = require('./lib/harness');
const { sleep } = H;

const args = process.argv.slice(2);
const flag = (name, dflt) => {
  const i = args.indexOf(name);
  if (i < 0) return dflt;
  const v = args[i + 1];
  args.splice(i, 2);
  return v;
};
const durationMin = Number(flag('--duration', 0));
const sampleS = Math.max(5, Number(flag('--sample-s', 60)));
const serverPid = Number(flag('--pid', 0));
const rssCsv = flag('--rss-csv', null);
const logPath = flag('--server-log', null);
const tapReport = flag('--tap-report', null);
const [host, port, rconPort, rconPass, countArg = '6'] = args;
if (!host || !port || !rconPort || !rconPass) {
  console.error(
    'usage: node tools/bots/generation_soak.js <host> <port> <rconPort> <rconPass> [n=6]\n' +
      '       [--duration <min>] [--sample-s <s>] [--pid <server-pid>]\n' +
      '       [--rss-csv <path>] [--server-log <path>] [--tap-report <path>]',
  );
  process.exit(2);
}
const count = Math.max(1, Number(countArg) || 6);
const STATUS_MS = Math.max(1000, Number(process.env.SOAK_STATUS_S || 60) * 1000);
const STAGGER_MS = Math.max(3000, Number(process.env.SOAK_STAGGER_S || 3) * 1000);
const ACT_MS = Math.min(60000, Math.max(5000, Number(process.env.SOAK_ACT_S || 45) * 1000));
// A long straight line pulls new columns in; the turn is what stops the bot
// from walking off one axis for ever. 3-5 min per heading.
const ROAM_TURN_MS = 180_000;
const BACKOFF_MIN_MS = 2000;
const BACKOFF_MAX_MS = 30000;
const MEMORY_BAR_MB = 50;

const stamp = () => new Date().toISOString();
const log = (msg) => console.log(`${stamp()} ${msg}`);

const runId = Math.random().toString(36).slice(2, 6).padEnd(4, '0');
const startedAt = Date.now();
let stopping = false;
const counters = { kicks: 0, rejoins: 0, attempts: 0, drops: 0, nudges: 0, turns: 0 };

const slots = [];
for (let i = 1; i <= count; i++) {
  slots.push({
    index: i,
    name: `Roam${runId}${i}`,
    bot: null,
    connected: false,
    spawned: false,
    everSpawned: false,
    backoff: BACKOFF_MIN_MS,
    anchor: null,
    lastPos: null,
    yaw: 0,
    turnAt: 0,
    // AFK bookkeeping (block-coordinate changes, the `AfkKicker` unit)
    lastBlock: null,
    lastBlockAt: 0,
    blockChanges: 0,
    nudges: 0,
    nudgeUntil: 0,
    lastKick: null,
    att: 0,
  });
}

function clearMoves(bot) {
  for (const k of ['forward', 'back', 'left', 'right', 'sprint', 'jump']) bot.setControlState(k, false);
}

// Straight-line roam: one heading held for ROAM_TURN_MS, sprinting, jumping
// when it cannot advance. A teleport re-anchors and re-rolls the heading.
function roamTick(st) {
  const bot = st.bot;
  if (!bot || !bot.entity || !st.spawned) return;
  const now = Date.now();
  const pos = bot.entity.position;
  if (!st.anchor || (st.lastPos && pos.distanceTo(st.lastPos) > 20)) {
    st.anchor = pos.clone();
    st.turnAt = now + ROAM_TURN_MS;
    st.yaw = Math.random() * Math.PI * 2;
  }
  st.lastPos = pos.clone();

  if (now >= st.turnAt) {
    st.turnAt = now + ROAM_TURN_MS;
    // A fresh heading, biased away from the current one so consecutive legs are
    // distinct columns rather than a U-turn back over the same chunks.
    st.yaw += (Math.PI / 2) * (1 + Math.floor(Math.random() * 3)) * (Math.random() < 0.5 ? -1 : 1);
    counters.turns += 1;
    log(`${st.name} roam turn -> yaw ${(st.yaw * 180 / Math.PI).toFixed(0)}°`);
  }
  bot.look(st.yaw, 0, true);
  clearMoves(bot);
  bot.setControlState('forward', true);
  bot.setControlState('sprint', true);
  // Stuck against terrain: hop, and re-roll early if the hop does not help.
  if (!bot.entity.onGround || Math.random() < 0.1) bot.setControlState('jump', true);
}

// AFK watchdog, same unit the server counts (`AfkKicker.onMove` compares
// BLOCK coordinates). Kept identical to `meetups_soak.js` so a drop here is a
// server fact, not a driver artefact.
const NUDGE_DIRS = [
  [0, -1],
  [1, 0],
  [0, 1],
  [-1, 0],
  [1, -1],
  [-1, 1],
  [-1, -1],
  [1, 1],
];

function activityTick(st) {
  const bot = st.bot;
  if (!bot || !bot.entity || !st.spawned) return;
  const pos = bot.entity.position;
  const block = `${Math.floor(pos.x)},${Math.floor(pos.y)},${Math.floor(pos.z)}`;
  const now = Date.now();
  if (block !== st.lastBlock) {
    st.lastBlock = block;
    st.lastBlockAt = now;
    st.blockChanges += 1;
  }
  if (now < st.nudgeUntil) {
    clearMoves(bot);
    bot.look(st.yaw, 0, true);
    bot.setControlState('forward', true);
    bot.setControlState('jump', true);
    return;
  }
  if (now - st.lastBlockAt >= ACT_MS) {
    st.nudges += 1;
    counters.nudges += 1;
    const [dx, dz] = NUDGE_DIRS[st.nudges % NUDGE_DIRS.length];
    st.yaw = Math.atan2(-dx, -dz);
    st.turnAt = now + ROAM_TURN_MS;
    st.nudgeUntil = now + 3000;
    return;
  }
  roamTick(st);
}

function connect(st) {
  if (stopping) return;
  counters.attempts += 1;
  st.spawned = false;
  st.lastBlock = null;
  st.lastBlockAt = Date.now();
  const bot = H.createBot({ host, port: Number(port), username: st.name, version: '26.1', auth: 'offline' });
  st.bot = bot;
  st.connected = false;
  bot.once('spawn', () => {
    st.spawned = true;
    st.connected = true;
    st.backoff = BACKOFF_MIN_MS;
    st.anchor = null;
    st.turnAt = 0;
    if (st.everSpawned) {
      counters.rejoins += 1;
      log(`${st.name} rejoined (rejoin #${counters.rejoins})`);
    } else {
      log(`${st.name} online`);
    }
    st.everSpawned = true;
  });
  bot.on('death', () => setTimeout(() => { try { bot.respawn(); } catch {} }, 1000));
  bot.on('kicked', (reason) => {
    counters.kicks += 1;
    st.lastKick = JSON.stringify(reason);
    log(`${st.name} kicked: ${st.lastKick}`);
  });
  bot.on('error', (e) => log(`${st.name} error: ${e.message}`));
  bot.on('end', (why) => {
    st.connected = false;
    st.spawned = false;
    if (stopping) return;
    counters.drops += 1;
    const delay = Math.min(st.backoff + (st.index - 1) * STAGGER_MS, BACKOFF_MAX_MS + (count - 1) * STAGGER_MS);
    st.backoff = Math.min(st.backoff * 2, BACKOFF_MAX_MS);
    log(`${st.name} dropped (${why})${st.lastKick ? ` last kick ${st.lastKick}` : ''}; back in ${(delay / 1000).toFixed(1)} s`);
    st.lastKick = null;
    setTimeout(() => connect(st), delay);
  });
}

// --- sampling --------------------------------------------------------------

// `lib/harness.js` owns the Source-RCON wire format (fixed int32 id/type
// fields, no VarInts) and its per-port oracle lock; reusing it keeps this
// sampler from growing a second convention.
let rcon = null;

// A cold generation world answers RCON late, so retry instead of giving up on
// the first refused connection: the TPS column is part of the report.
async function rconConnect() {
  for (let attempt = 1; attempt <= 10; attempt++) {
    const client = H.rconClient(host, Number(rconPort), rconPass);
    try {
      const out = await client.cmd('list');
      if (out != null) {
        rcon = client;
        return true;
      }
    } catch (e) {
      if (attempt === 10) log(`rcon unavailable: ${e.message}`);
    }
    await sleep(3000);
  }
  rcon = null;
  return false;
}

function rssMb(pid) {
  try {
    const s = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
    const m = /VmRSS:\s+(\d+) kB/.exec(s);
    const h = /VmHWM:\s+(\d+) kB/.exec(s);
    return {
      rss: m ? Number(m[1]) / 1024 : null,
      hwm: h ? Number(h[1]) / 1024 : null,
    };
  } catch (_) {
    return { rss: null, hwm: null };
  }
}

// Log-derived counters: the deferred-unload debug/warn lines are the signature
// of the state machine this soak exists to watch.
const logState = { offset: 0, deferred: 0, wedged: 0, warn: 0, error: 0, lines: new Map() };

function scanLog() {
  if (!logPath) return;
  let size;
  try {
    size = fs.statSync(logPath).size;
  } catch (_) {
    return;
  }
  if (size < logState.offset) logState.offset = 0; // rotated
  if (size === logState.offset) return;
  const fd = fs.openSync(logPath, 'r');
  const buf = Buffer.alloc(size - logState.offset);
  fs.readSync(fd, buf, 0, buf.length, logState.offset);
  fs.closeSync(fd);
  logState.offset = size;
  for (const raw of buf.toString('utf8').split('\n')) {
    if (!raw) continue;
    if (raw.includes('unload deferred')) logState.deferred += 1;
    if (raw.includes('still deferred after')) logState.wedged += 1;
    if (raw.includes(' ERROR ')) logState.error += 1;
    if (raw.includes(' WARN ')) {
      logState.warn += 1;
      // Collapse the variable parts (positions, UUIDs, counts) so one repeated
      // warning is one row with a count.
      const key = raw
        .replace(/^\S+\s+/, '')
        .replace(/ChunkPos \{[^}]*\}/g, 'ChunkPos {..}')
        .replace(/-?\d+(\.\d+)?/g, 'N')
        .replace(/[0-9a-f]{8}-[0-9a-f-]{27}/gi, '<uuid>')
        .slice(0, 150);
      logState.lines.set(key, (logState.lines.get(key) || 0) + 1);
    }
  }
}

function readTap() {
  if (!tapReport) return null;
  try {
    const d = JSON.parse(fs.readFileSync(tapReport, 'utf8'));
    return { packets: d.packets, errors: d.errors };
  } catch (_) {
    return null;
  }
}

const samples = [];

async function sample(tag) {
  scanLog();
  const mem = serverPid ? rssMb(serverPid) : { rss: null, hwm: null };
  let tps = null;
  if (rcon) {
    try {
      const out = await rcon.cmd('tps');
      const m = /TPS from last 1m, 5s, 1s: ([\d.]+) \(([\d.]+) MSPT\)/.exec(out || '');
      if (m) tps = { tps: Number(m[1]), mspt: Number(m[2]) };
    } catch (_) {}
  }
  const tap = readTap();
  const up = slots.filter((s) => s.connected).length;
  const s = {
    at: stamp(),
    minute: Number(((Date.now() - startedAt) / 60000).toFixed(2)),
    tag: tag || '',
    rss: mem.rss,
    hwm: mem.hwm,
    up,
    tps: tps && tps.tps,
    mspt: tps && tps.mspt,
    deferred: logState.deferred,
    wedged: logState.wedged,
    warn: logState.warn,
    error: logState.error,
    tapPackets: tap && tap.packets,
    tapErrors: tap && tap.errors,
    drops: counters.drops,
    kicks: counters.kicks,
  };
  samples.push(s);
  if (rssCsv) {
    try {
      if (!fs.existsSync(rssCsv)) {
        fs.writeFileSync(rssCsv, 'time,minute,up,rss_mb,hwm_mb,tps,mspt,deferred,wedged,warn,error,tap_packets,tap_errors,drops\n');
      }
      fs.appendFileSync(
        rssCsv,
        `${s.at},${s.minute},${s.up},${s.rss ?? ''},${s.hwm ?? ''},${s.tps ?? ''},${s.mspt ?? ''},` +
          `${s.deferred},${s.wedged},${s.warn},${s.error},${s.tapPackets ?? ''},${s.tapErrors ?? ''},${s.drops}\n`,
      );
    } catch (_) {}
  }
  log(
    `SAMPLE ${tag || 'periodic'} min=${s.minute} rss=${s.rss == null ? '-' : s.rss.toFixed(1)}MB ` +
      `hwm=${s.hwm == null ? '-' : s.hwm.toFixed(1)}MB tps=${s.tps ?? '-'} mspt=${s.mspt ?? '-'} ` +
      `up=${s.up}/${count} deferred=${s.deferred} wedged=${s.wedged} warn=${s.warn} error=${s.error} ` +
      `tap=${s.tapPackets ?? '-'}/${s.tapErrors ?? '-'} drops=${s.drops}`,
  );
}

// The item 6 memory bar: RSS growth from the first minute to the last sample must stay under MEMORY_BAR_MB. null when
// there is no RSS pair to compare (no --pid, or a run shorter than a minute).
function memoryVerdict() {
  const first = samples.find((s) => s.rss != null && s.minute >= 1);
  const last = [...samples].reverse().find((s) => s.rss != null);
  if (!first || !last) return null;
  const growth = last.rss - first.rss;
  return { first, last, growth, pass: growth < MEMORY_BAR_MB };
}

function report() {
  const lines = [];
  lines.push('RSS CURVE (minute: RSS MB, peak HWM MB, TPS, deferred, wedged)');
  for (const s of samples) {
    lines.push(
      `  ${String(s.minute).padStart(6)}  rss ${s.rss == null ? '   -  ' : `${s.rss.toFixed(1).padStart(6)} `}` +
        ` hwm ${s.hwm == null ? '   -  ' : `${s.hwm.toFixed(1).padStart(6)} `}` +
        ` tps ${String(s.tps ?? '-').padStart(5)} deferred ${String(s.deferred).padStart(5)}` +
        ` wedged ${s.wedged}${s.tag ? `  [${s.tag}]` : ''}`,
    );
  }
  const mem = memoryVerdict();
  if (mem) {
    lines.push(
      `RSS growth after the first minute: ${mem.growth >= 0 ? '+' : ''}${mem.growth.toFixed(1)} MB ` +
        `(${mem.first.rss.toFixed(1)} -> ${mem.last.rss.toFixed(1)} MB) — item 6 bar is < ${MEMORY_BAR_MB} MB: ${mem.pass ? 'PASS' : 'FAIL'}`,
    );
    lines.push(`RSS peak (VmHWM): ${mem.last.hwm == null ? '-' : mem.last.hwm.toFixed(1)} MB`);
  }
  const wedged = samples.length ? samples[samples.length - 1].wedged : 0;
  const errors = samples.length ? samples[samples.length - 1].error : 0;
  const tapErrors = samples.length ? samples[samples.length - 1].tapErrors : null;
  lines.push(
    `GENERATION-SOAK-SUMMARY bots=${count} minutes=${((Date.now() - startedAt) / 60000).toFixed(1)} ` +
      `drops=${counters.drops} kicks=${counters.kicks} turns=${counters.turns} nudges=${counters.nudges} ` +
      `wedged=${wedged} errors=${errors} tap_errors=${tapErrors ?? 'n/a'}`,
  );
  if (logState.lines.size) {
    lines.push('DISTINCT WARNINGS');
    for (const [line, n] of [...logState.lines.entries()].sort((a, b) => b[1] - a[1])) {
      lines.push(`  ${String(n).padStart(5)}x ${line}`);
    }
  }
  return lines.join('\n');
}

function status() {
  const up = slots.filter((s) => s.connected).length;
  log(
    `STATUS up=${up}/${count} attempts=${counters.attempts} drops=${counters.drops} kicks=${counters.kicks} ` +
      `rejoins=${counters.rejoins} turns=${counters.turns} nudges=${counters.nudges} blk=` +
      slots.map((s) => s.blockChanges).join('/'),
  );
}

function shutdown(sig) {
  if (stopping) return;
  stopping = true;
  log(`${sig} received — quitting ${slots.length} bots`);
  for (const st of slots) {
    try { st.bot && st.bot.quit('soak stop'); } catch {}
  }
  setTimeout(async () => {
    await sample('final');
    status();
    console.log(report());
    const mem = memoryVerdict();
    if (mem && !mem.pass) console.log(`GENERATION-SOAK FAIL: RSS grew ${mem.growth.toFixed(1)} MB after the first minute (bar < ${MEMORY_BAR_MB} MB)`);

    log('generation soak stopped');
    process.exit(H.decodeExitCode(mem && !mem.pass ? 1 : 0));
  }, 2000);
}

process.on('SIGINT', () => shutdown('SIGINT'));
process.on('SIGTERM', () => shutdown('SIGTERM'));
if (durationMin > 0) setTimeout(() => shutdown(`duration ${durationMin} min`), durationMin * 60000);

log(
  `generation_soak: ${count} bots -> ${host}:${port} (rcon ${rconPort}, run ${runId}, names ` +
    `${slots[0].name}..${slots[slots.length - 1].name}, sample every ${sampleS} s, stagger ${STAGGER_MS / 1000} s, ` +
    `roam turn ${ROAM_TURN_MS / 1000} s${serverPid ? `, rss of pid ${serverPid}` : ''}` +
    `${durationMin > 0 ? `, duration ${durationMin} min` : ''})`,
);

// The sampler takes the first sample immediately so the curve has a baseline
// (the server has been up a few seconds; the bots join right after).
(async () => {
  if (!(await rconConnect())) log('note: RCON unavailable — TPS column will be empty');
  await sample('baseline');
  setInterval(() => sample(), sampleS * 1000);
  setInterval(status, STATUS_MS);
  setInterval(() => slots.forEach(activityTick), 500);
  for (const st of slots) {
    connect(st);
    await sleep(STAGGER_MS);
  }
})();
