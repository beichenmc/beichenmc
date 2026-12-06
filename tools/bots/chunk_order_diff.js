// chunk_order_diff.js — the clientbound chunk stream against vanilla: order, batches, forgets, cache center/radius.
//
// One 26.3 client (BEICHEN_BOT_PROTOCOL=26.3) joins each server and runs the same steps: the join, a 2000-block
// teleport out and back, a Nether round trip, and a walk across chunk borders. Every step records the clientbound
// chunk stream in arrival order (map_chunk, chunk_batch_start / chunk_batch_finished, set_chunk_cache_center,
// set_chunk_cache_radius, forget, login/respawn). Positions are made relative to the join's center, so two servers
// with different worlds compare on the same footing.
//
// Checks per step, oracle against ours:
//   meta    the center and radius packets and the login/respawn count are identical, in order;
//   forget  the set of forgotten chunks is identical;
//   chunks  the set of chunks written is identical, and none was written twice;
//   order   every batch is nearest-first from the center in force when it was written (PlayerChunkSender).
// Batch sizes are printed for both sides but not compared: a batch's size depends on when the client's acks land
// against the tick loop, which differs run to run even oracle against oracle.
//
// Usage: BEICHEN_BOT_PROTOCOL=26.3 node chunk_order_diff.js [--oracle h:p:rcon:pass] [--ours h:p:rcon:pass]
//        [--oracle-vs-oracle]   (runs the oracle twice: the control, which must PASS on every step)
// Exit 1 when any step's meta, forget, chunks or order check fails.
'use strict';

const H = require('./lib/harness');

const CHUNK_PACKETS = new Set([
  'map_chunk', 'chunk_batch_start', 'chunk_batch_finished', 'update_view_position',
  'update_view_distance', 'unload_chunk', 'forget_level_chunk', 'login', 'respawn',
]);

function endpoint(spec) {
  const [host, port, rcon, pass] = String(spec).split(':');
  return { host, port: +port, rcon: +rcon, pass: pass || 'smoke' };
}

const argv = process.argv.slice(2);
function flag(name) {
  const i = argv.indexOf(name);
  return i < 0 ? null : argv[i + 1];
}
const ORACLE = endpoint(flag('--oracle') || process.env.BEICHEN_ORACLE || '127.0.0.1:25590:25591:oracle');
const OURS = endpoint(flag('--ours') || '127.0.0.1:25660:25760:smoke');
const SELF_CHECK = argv.includes('--oracle-vs-oracle');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// The chunk coordinates a packet carries: `x`/`z`, `chunkX`/`chunkZ`, or a `pos` object.
function xzOf(d) {
  if (d.chunkX !== undefined) return [d.chunkX, d.chunkZ];
  if (d.x !== undefined) return [d.x, d.z];
  if (d.pos) return [d.pos.x, d.pos.z];
  return [NaN, NaN];
}

// Connects one client and records its chunk packets from the first packet of the login, so the join is captured.
async function connect(ep, name) {
  const bot = H.createBot({ host: ep.host, port: ep.port, username: name, version: H.VERSION, auth: 'offline' });
  const client = bot._client;
  const session = { events: [], names: new Set() };
  client.on('packet', (data, meta) => {
    const n = meta.name;
    // A vanilla client acknowledges every batch, or the server sends nothing more (PlayerChunkSender).
    if (n === 'chunk_batch_finished') {
      try { client.write('chunk_batch_received', { chunksPerTick: 64 }); } catch (_) { /* socket closed */ }
    }
    if (!CHUNK_PACKETS.has(n)) return;
    session.names.add(n);
    if (n === 'map_chunk') {
      const [x, z] = xzOf(data);
      session.events.push({ k: 'L', x, z });
    } else if (n === 'chunk_batch_start') {
      session.events.push({ k: 'S' });
    } else if (n === 'chunk_batch_finished') {
      session.events.push({ k: 'F', n: data.batchSize });
    } else if (n === 'update_view_position') {
      const [x, z] = xzOf(data);
      session.events.push({ k: 'C', x, z });
    } else if (n === 'update_view_distance') {
      session.events.push({ k: 'R', v: data.viewDistance ?? data.radius });
    } else if (n === 'unload_chunk') {
      const [x, z] = xzOf(data);
      session.events.push({ k: 'G', x, z });
    } else {
      session.events.push({ k: 'N', n });
    }
  });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${name}: no spawn within 60 s`)), 60000);
    bot.once('spawn', () => { clearTimeout(timer); resolve(); });
    bot.once('kicked', (reason) => { clearTimeout(timer); reject(new Error(`${name}: kicked: ${JSON.stringify(reason)}`)); });
  });
  return { bot, session, rc: H.rconClient(ep.host, ep.rcon, ep.pass) };
}

// Reduces one step's events to what the checks compare. `start` is the center in force when the step began.
function summarize(events, ref, start) {
  const rel = (x, z) => [x - ref.x, z - ref.z];
  let center = start;
  const centers = [];
  const radii = [];
  const logins = [];
  const forgets = new Set();
  const written = new Map();
  const batches = [];
  let cur = null;
  for (const e of events) {
    if (e.k === 'C') {
      center = rel(e.x, e.z);
      centers.push(center.join(','));
    } else if (e.k === 'R') {
      radii.push(e.v);
    } else if (e.k === 'N') {
      logins.push(e.n);
    } else if (e.k === 'G') {
      forgets.add(rel(e.x, e.z).join(','));
    } else if (e.k === 'S') {
      cur = { at: center, chunks: [], size: null };
      batches.push(cur);
    } else if (e.k === 'L') {
      const [x, z] = rel(e.x, e.z);
      written.set(`${x},${z}`, (written.get(`${x},${z}`) || 0) + 1);
      if (!cur) {
        cur = { at: center, chunks: [], size: null };
        batches.push(cur);
      }
      cur.chunks.push([x, z]);
    } else if (e.k === 'F') {
      if (cur) cur.size = e.n;
      cur = null;
    }
  }
  // Nearest-first (PlayerChunkSender): the squared distance from the batch's center never decreases.
  let orderViolations = 0;
  for (const b of batches) {
    const [cx, cz] = b.at || [0, 0];
    let prev = -1;
    for (const [x, z] of b.chunks) {
      const d = (x - cx) * (x - cx) + (z - cz) * (z - cz);
      if (d < prev) orderViolations++;
      prev = d;
    }
  }
  // Informational: a chunk that arrives nearer the center than a farther chunk already written in the same center epoch.
  let inversions = 0;
  let epochMax = -1;
  let epochCenter = start;
  for (const e of events) {
    if (e.k === 'C') {
      epochCenter = rel(e.x, e.z);
      epochMax = -1;
    } else if (e.k === 'L') {
      const [x, z] = rel(e.x, e.z);
      const d = (x - epochCenter[0]) * (x - epochCenter[0]) + (z - epochCenter[1]) * (z - epochCenter[1]);
      if (d < epochMax) inversions++;
      if (d > epochMax) epochMax = d;
    }
  }
  return {
    center,
    centers,
    radii,
    logins,
    forgets: [...forgets].sort(),
    chunks: [...written.keys()].sort(),
    duplicates: [...written.entries()].filter(([, n]) => n > 1).map(([k]) => k),
    batchSizes: batches.map((b) => `${b.size ?? '?'}/${b.chunks.length}`),
    orderViolations,
    inversions,
    chunkCount: [...written.values()].reduce((a, b) => a + b, 0),
    forgetCount: forgets.size,
  };
}

function same(a, b) { return JSON.stringify(a) === JSON.stringify(b); }

function onlyIn(a, b) {
  const sb = new Set(b);
  return a.filter((x) => !sb.has(x)).slice(0, 8);
}

// Joins one server and runs the steps against it. Returns one summary per step.
async function run(ep, label) {
  const name = `CO${Math.floor(Math.random() * 1e6)}`;
  const { bot, session, rc } = await connect(ep, name);
  const steps = [];
  let ref = null;
  let start = [0, 0];
  let lastMs = 0;
  const record = (stepName, events) => {
    if (!ref) {
      const first = events.find((e) => e.k === 'C');
      if (!first) throw new Error(`${label}: no set_chunk_cache_center in the join`);
      ref = { x: first.x, z: first.z };
    }
    const s = summarize(events, ref, start);
    start = s.center;
    steps.push({ name: stepName, s, ms: lastMs });
  };
  // Waits until the chunk stream has been quiet for four seconds (two minutes at most), so a step's view is complete.
  const settle = async () => {
    const quietMs = 4000;
    const maxMs = 120000;
    const t0 = Date.now();
    let seen = session.events.length;
    let last = t0;
    while (Date.now() - t0 < maxMs) {
      await sleep(250);
      if (session.events.length !== seen) {
        seen = session.events.length;
        last = Date.now();
      }
      if (Date.now() - last >= quietMs) break;
    }
    lastMs = Date.now() - t0;
  };
  // A step: clear, act, wait until the chunk stream is quiet, take what arrived.
  const step = async (stepName, action) => {
    session.events = [];
    if (action) await action();
    await settle();
    record(stepName, session.events);
    session.events = [];
  };
  // Block coordinates of the join's center chunk, in this server's own world.
  const at = (dx, y, dz) => `${ref.x * 16 + 8 + dx} ${y} ${ref.z * 16 + 8 + dz}`;
  try {
    // The join: everything since the login. Let the view arrive, then take it.
    await rc.cmd(`gamemode spectator ${name}`);
    await sleep(1500);
    await settle();
    record('join', session.events);
    session.events = [];
    await step('far-2000', async () => { await rc.cmd(`tp ${name} ${at(2000, 200, 0)}`); });
    await step('back', async () => { await rc.cmd(`tp ${name} ${at(0, 200, 0)}`); });
    await step('nether-in', async () => { await rc.cmd(`execute in minecraft:the_nether run tp ${name} ${at(0, 100, 0)}`); });
    await step('nether-out', async () => { await rc.cmd(`execute in minecraft:overworld run tp ${name} ${at(0, 200, 0)}`); });
    await step('walk-16', async () => {
      for (let i = 1; i <= 8; i++) {
        await rc.cmd(`tp ${name} ${at(16 * i, 200, 0)}`);
        await sleep(700);
      }
    });
  } finally {
    try { bot.quit(); } catch (_) { /* already gone */ }
  }
  return steps;
}

function printSteps(label, steps) {
  console.log(`\n== ${label} ==`);
  for (const { name, s, ms } of steps) {
    console.log(`${name.padEnd(10)} centers=[${s.centers.join(' ')}] radii=[${s.radii.join(',')}] logins=${s.logins.length} ` +
      `chunks=${s.chunkCount} forgets=${s.forgetCount} batches=${s.batchSizes.length} sizes=[${s.batchSizes.join(' ')}] ` +
      `orderViolations=${s.orderViolations} inversions=${s.inversions} duplicates=${s.duplicates.length} settled=${(ms / 1000).toFixed(1)}s`);
  }
}

(async () => {
  const oracle = await run(ORACLE, 'oracle');
  printSteps('oracle', oracle);
  const ours = SELF_CHECK ? await run(ORACLE, 'oracle-2') : await run(OURS, 'ours');
  printSteps(SELF_CHECK ? 'oracle (second run)' : 'ours', ours);
  let failures = 0;
  console.log('\n== verdicts ==');
  for (let i = 0; i < oracle.length; i++) {
    const name = oracle[i].name;
    const a = oracle[i].s;
    const b = ours[i].s;
    const meta = same(a.centers, b.centers) && same(a.radii, b.radii) && a.logins.length === b.logins.length;
    const forget = same(a.forgets, b.forgets);
    const chunks = same(a.chunks, b.chunks) && a.duplicates.length === 0 && b.duplicates.length === 0;
    const order = a.orderViolations === 0 && b.orderViolations === 0;
    const pass = meta && forget && chunks && order;
    if (!pass) failures++;
    console.log(`${name.padEnd(10)} ${pass ? 'PASS' : 'DIFF'}  meta=${meta} forget=${forget} chunks=${chunks} order=${order} ` +
      `sizesEqual=${same(a.batchSizes, b.batchSizes)}`);
    if (!meta) console.log(`           centers oracle [${a.centers}] ours [${b.centers}]; radii oracle [${a.radii}] ours [${b.radii}]; logins ${a.logins.length}/${b.logins.length}`);
    if (!forget) console.log(`           forgets oracle-only ${JSON.stringify(onlyIn(a.forgets, b.forgets))} ours-only ${JSON.stringify(onlyIn(b.forgets, a.forgets))}`);
    if (!chunks) console.log(`           chunks oracle-only ${JSON.stringify(onlyIn(a.chunks, b.chunks))} ours-only ${JSON.stringify(onlyIn(b.chunks, a.chunks))} duplicates ${a.duplicates.length}/${b.duplicates.length}`);
    if (!order) console.log(`           orderViolations oracle ${a.orderViolations} ours ${b.orderViolations}`);
  }
  console.log(`\n${failures === 0 ? 'ALL PASS' : failures + ' step(s) DIFF'}`);
  process.exit(failures === 0 ? 0 : 1);
})().catch((e) => {
  console.error(e && e.stack ? e.stack : e);
  process.exit(2);
});
