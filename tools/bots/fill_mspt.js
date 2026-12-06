// fill_mspt.js — measure MSPT/TPS during the Meetups arena water fill.
//
// Joins N idle bots, ops FillProbe0, has it run `/meetups reset`
// (reset() → enter_lobby → start_fill_job — mode commands dispatch
// from players, so RCON cannot run them), tails the slot
// server.log for the fill markers, polls `tps` every second, and
// reports MSPT stats inside vs outside the fill window. After
// "water fill done", teleports the probe bot to the fill cell
// center and spot-checks the fill band (solid fill material
// inside, air above).
//
// Usage: node fill_mspt.js [host] [port] [rconPort] [rconPass] [logPath]
//   defaults: localhost 25630 25730 smoke run/t3/server.log
const fs = require('fs');
const H = require('./lib/harness');

const args = H.parseArgs();
const host = args.host || 'localhost';
const port = Number(args.port || 25630);
const rconPort = Number(args.rconPort || 25730);
const rconPass = args.rconPass || 'smoke';
const logPath = args.logPath || 'run/t3/server.log';
const BOTS = Number(process.env.BOTS || 4);

// Fill geometry from the Meetups defaults: water-fill-y 62,
// depth 6 → band y57..62, radius 100.
const BAND = { r: 100, top: 62, depth: 6 };
// Current fill cell center, parsed from the server log
// ("[Arena] water fill start at X,Z" — the bank steps 200 blocks).
const CELL = { x: 0, z: 0 };

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- server.log tail --------------------------------------------------------
let logBuf = '';
let logOffset = 0;
const markers = { start: null, done: null };
function pumpLog() {
  try {
    const st = fs.statSync(logPath);
    // Start tailing at the current end: the probe triggers its
    // own fill right after startup, so any marker already in the
    // file is stale (from an earlier fill) and must not arm
    // markers.
    if (logOffset === 0) {
      logOffset = st.size;
      return;
    }
    if (st.size > logOffset) {
      const fd = fs.openSync(logPath, 'r');
      const buf = Buffer.alloc(st.size - logOffset);
      fs.readSync(fd, buf, 0, buf.length, logOffset);
      fs.closeSync(fd);
      logOffset = st.size;
      logBuf += buf.toString('utf8');
      if (markers.start === null && /water fill start/.test(logBuf)) {
        markers.start = Date.now();
        const m = logBuf.match(/water fill start at (-?\d+),(-?\d+)/);
        if (m) { CELL.x = +m[1]; CELL.z = +m[2]; }
      }
      if (markers.done === null && /water fill done/.test(logBuf)) markers.done = Date.now();
    }
  } catch (_) { /* log not there yet */ }
}

// --- tps polling -------------------------------------------------------------
const samples = []; // {t, tps, mspt, inFill}
async function pollTps(rc) {
  for (;;) {
    try {
      const out = await rc.cmd('tps');
      const m = String(out).match(/([\d.]+)\s*\(([\d.]+)\s*MSPT\)/);
      if (m) {
        samples.push({ t: Date.now(), tps: +m[1], mspt: +m[2], inFill: markers.start !== null && markers.done === null });
      }
    } catch (_) { /* rcon hiccup — keep polling */ }
    pumpLog();
    await sleep(1000);
  }
}

function stats(rows) {
  if (!rows.length) return null;
  const mspts = rows.map((r) => r.mspt).sort((a, b) => a - b);
  const tps = rows.map((r) => r.tps);
  const pct = (p) => mspts[Math.min(mspts.length - 1, Math.floor(mspts.length * p))];
  return {
    n: rows.length,
    mspt_avg: +(mspts.reduce((a, b) => a + b, 0) / mspts.length).toFixed(1),
    mspt_p50: pct(0.5),
    mspt_p95: pct(0.95),
    mspt_max: mspts[mspts.length - 1],
    tps_min: Math.min(...tps),
    tps_avg: +(tps.reduce((a, b) => a + b, 0) / tps.length).toFixed(1),
  };
}

// --- block spot-check --------------------------------------------------------
// Deterministic pseudo-random sample of band positions.
function samplePositions(center, n) {
  const pos = [];
  let s = 20260930;
  const rnd = () => (s = (s * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff;
  for (let i = 0; i < n; i++) {
    pos.push({
      x: Math.round(center.x - BAND.r + rnd() * 2 * BAND.r),
      z: Math.round(center.z - BAND.r + rnd() * 2 * BAND.r),
      y: BAND.top - Math.floor(rnd() * BAND.depth), // y57..62
    });
  }
  return pos;
}

async function probeBand(bot, center) {
  const band = samplePositions(center, 400);
  const seen = {};
  let inBandNonFill = 0;
  for (const p of band) {
    const b = bot.blockAt(new H.Vec3(p.x, p.y, p.z));
    if (!b) continue; // chunk not loaded at client
    seen[b.name] = (seen[b.name] || 0) + 1;
    if (b.name === 'air' || b.name === 'water' || b.name === 'cave_air' || b.name === 'void_air') inBandNonFill++;
  }
  return { seen, inBandNonFill, sampled: Object.values(seen).reduce((a, c) => a + c, 0) };
}

async function main() {
  console.log(`connecting to ${host}:${port} rcon=${rconPort} log=${logPath}`);
  const rc = H.rconClient(host, rconPort, rconPass);
  pumpLog();
  pollTps(rc); // never resolves

  const bots = [];
  for (let i = 0; i < BOTS; i++) {
    const bot = await H.spawnBot({ host, port, username: `FillProbe${i}` });
    bots.push(bot);
    console.log(`bot FillProbe${i} joined`);
  }
  // Op the probe bot so `/meetups reset` passes the
  // `meetups.host` gate (plugin.yml default: op).
  try {
    await rc.cmd('op FillProbe0');
    console.log('op FillProbe0 granted');
  } catch (e) {
    console.log('op failed:', String(e).slice(0, 120));
  }

  // Trigger a fresh fill: the op'd host bot runs
  // `/meetups reset`, which cycles the grid cell
  // (reset() → enter_lobby → start_fill_job).
  try {
    await bots[0].chat('/meetups reset');
    console.log('bot sent /meetups reset to trigger a fresh fill');
  } catch (e) {
    console.log('reset chat failed:', String(e).slice(0, 120));
  }

  // Wait for fill start (up to 10 min).
  const tDeadline = Date.now() + 10 * 60 * 1000;
  while (markers.start === null && Date.now() < tDeadline) { pumpLog(); await sleep(500); }
  if (markers.start === null) {
    console.log('WARN: no "water fill start" within 10min — reporting ambient stats only');
  } else {
    console.log(`water fill start at ${CELL.x},${CELL.z}`);
  }
  // Wait for fill done (up to 15 min).
  const dDeadline = Date.now() + 15 * 60 * 1000;
  while (markers.done === null && Date.now() < dDeadline) { pumpLog(); await sleep(1000); }
  console.log(markers.done === null ? 'WARN: fill did not finish within 15min' : 'water fill done detected');
  // A few ambient post-fill samples.
  await sleep(5000);
  pumpLog();

  const inFill = samples.filter((s) => s.inFill);
  const ambient = samples.filter((s) => !s.inFill);
  console.log('--- MSPT report ---');
  console.log('in-fill samples:', JSON.stringify(stats(inFill)));
  console.log('ambient samples:', JSON.stringify(stats(ambient)));

  // Block spot-check: teleport probe bot over the fill cell center.
  try {
    const probe = bots[0];
    await rc.cmd(`teleport FillProbe0 ${CELL.x} 80 ${CELL.z}`);
    await sleep(4000);
    const band = await probeBand(probe, CELL);
    console.log('band sample (inside y57..62, r=100):', JSON.stringify(band));
    const b70 = probe.blockAt(new H.Vec3(CELL.x, 70, CELL.z));
    console.log(`probe (${CELL.x},70,${CELL.z}):`, b70 && b70.name);
  } catch (e) {
    console.log('probe failed:', String(e).slice(0, 200));
  }

  for (const b of bots) b.quit();
  process.exit(0);
}

main().catch((e) => { console.error('FATAL', e); process.exit(1); });
