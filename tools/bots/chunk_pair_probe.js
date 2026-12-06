// chunk_pair_probe.js — when does `spawn_entity` for an entity summoned into a not-yet-sent
// chunk reach the client, relative to the chunk packet itself?
//
// Vanilla's pairing rule (`ChunkMap.TrackedEntity.updatePlayer`, ChunkMap)
// includes `ChunkMap.isChunkTracked(player, x, z)` = "in the tracking view AND not still
// pending in PlayerChunkSender" (ChunkMap). `pending` holds only chunks that
// are READY to send (ChunkMap + onChunkReadyToSend, ChunkMap):
// a view chunk that is still generating is NOT pending, so `isChunkTracked` is already true
// for it, and vanilla pairs a freshly summoned entity even before its chunk has ever been
// sent — the client receives `spawn_entity` while the terrain is still streaming in.
//
// One probe round:
//   1. the spectator bot is teleported to a fresh far column (ungenerated terrain);
//   2. two ticks of RCON commands land in the same server tick window:
//      `tp` (the player's tracking view flips) + `summon zombie {NoAI,NoGravity}` (a
//      truly stationary mob) + `summon small_fireball {Motion}` (a moving projectile);
//   3. every clientbound packet is timestamped. The probe reports, per entity:
//      — whether spawn_entity arrived at all (within the wait window);
//      — the ms delta between the summon column's map_chunk packet and spawn_entity
//        (negative = spawn_entity BEFORE the chunk, the vanilla `!pending` case);
//      — the ms delta between the summon moment and spawn_entity (≈ pairing latency).
//
// Usage: BEICHEN_BOT_PROTOCOL=26.3 node chunk_pair_probe.js [--runs 5]
//        [--oracle h:p:rcon:pass] [--ours h:p:rcon:pass] [--json FILE]
// Exit 0 always — the probe measures; the interpretation is the diff of two endpoints.
'use strict';

const fs = require('fs');
const H = require('./lib/harness');

function endpoint(spec) {
  const [host, port, rcon, pass] = String(spec).split(':');
  return { host, port: +port, rcon: +rcon, pass: pass || 'smoke' };
}

const argv = process.argv.slice(2);
function flag(name, dflt) {
  const i = argv.indexOf(name);
  return i < 0 ? dflt : argv[i + 1];
}
const ORACLE = endpoint(flag('--oracle', process.env.BEICHEN_ORACLE || '127.0.0.1:25592:25593:oracle'));
const OURS = endpoint(flag('--ours', '127.0.0.1:25620:25720:smoke'));
const RUNS = parseInt(flag('--runs', '5'), 10);
const JSON_OUT = flag('--json', null);
const TARGET = argv.includes('--oracle-vs-oracle') ? 'oracle-twice' : (argv.includes('--target') ? argv[argv.indexOf('--target') + 1] : 'both');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// The tracked window: chunk stream + spawns + the position teleport.
const WANT = new Set([
  'map_chunk', 'chunk_batch_start', 'chunk_batch_finished', 'spawn_entity',
  'player_position', 'teleport_confirm', 'update_view_position',
]);

async function connect(ep, name) {
  const bot = H.createBot({ host: ep.host, port: ep.port, username: name, version: '26.3', auth: 'offline' });
  const client = bot._client;
  const rec = [];
  // Outgoing client packets: the movement ones are what re-evaluates tracked entities on the server (ChunkMap.move).
  const origWrite = client.write.bind(client);
  client.write = (name, data) => {
    if (/^(position|look|position_look|flying|teleport_confirm|player_loaded|set_creative|chunk_batch_received)$|move|player_loaded|teleport/.test(name)) {
      rec.push({ k: 'out', n: name, t: Date.now() });
    }
    return origWrite(name, data);
  };
  client.on('packet', (data, meta) => {
    const n = meta.name;
    // A vanilla client acknowledges every batch, or the server sends nothing more
    // (PlayerChunkSender).
    if (n === 'chunk_batch_finished') {
      try { client.write('chunk_batch_received', { chunksPerTick: 64 }); } catch (_) { /* closed */ }
    }
    if (!WANT.has(n)) return;
    const t = Date.now();
    if (n === 'map_chunk') rec.push({ k: 'chunk', x: data.x, z: data.z, t });
    else if (n === 'spawn_entity') rec.push({ k: 'spawn', type: data.type, x: data.x, y: data.y, z: data.z, t, entityId: data.entityId ?? data.entity_id });
    else if (n === 'player_position') rec.push({ k: 'pos', x: data.x, y: data.y, z: data.z, t });
    else if (n === 'update_view_position') rec.push({ k: 'center', x: data.chunkX ?? data.x, z: data.chunkZ ?? data.z, t });
  });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`${name}: no spawn within 60 s`)), 60000);
    bot.once('spawn', () => { clearTimeout(timer); resolve(); });
    bot.once('kicked', (reason) => { clearTimeout(timer); reject(new Error(`${name}: kicked: ${JSON.stringify(reason)}`)); });
  });
  return { bot, rec, rc: H.rconClient(ep.host, ep.rcon, ep.pass) };
}

// One probe round against one server. `dx` is the far-column offset for this run.
async function probe(ep, dx) {
  const name = `CP${Math.floor(Math.random() * 1e6)}`;
  const { bot, rec, rc } = await connect(ep, name);
  const marks = { rounds: [] };
  try {
    await rc.cmd(`gamemode spectator ${name}`);
    // Let the join view settle: quiet for 2s or 30s max.
    let last = rec.length;
    const t0 = Date.now();
    for (;;) {
      await sleep(250);
      if (rec.length !== last) { last = rec.length; marks.t = Date.now(); }
      if (Date.now() - (marks.t || t0) > 2000 || Date.now() - t0 > 30000) break;
    }
    // The summon column: the join position + dx on x. Ungenerated in a fresh world
    // beyond the streamed view.
    const jp = bot.entity.position;
    const tx = Math.floor(jp.x + dx);
    const tz = Math.floor(jp.z);
    const ty = 100;
    const colX = tx >> 4, colZ = tz >> 4;
    rec.length = 0;
    // tp + both summons as fast as the RCON round trips allow: the tp must land in
    // the same tick window as the summons for the race (see header).
    const issued = Date.now();
    await rc.cmd(`tp ${name} ${tx} ${ty} ${tz}`);
    await Promise.all([
      rc.cmd(`summon minecraft:zombie ${tx + 2}.5 ${ty} ${tz + 0.5} {NoAI:1b,NoGravity:1b,PersistenceRequired:1b}`),
      rc.cmd(`summon minecraft:small_fireball ${tx + 5.5} ${ty} ${tz + 0.5} {Motion:[1.0,0.0,0.0]}`),
    ]);
    const commandsDone = Date.now();
    // Watch: spawn for the zombie / fireball (positions give the type away), and
    // the first map_chunk of the summon column.
    const want = {
      zombie: { x: tx + 2.5, z: tz + 0.5, kind: 'mob' },
      fireball: { x: tx + 5.5, z: tz + 0.5, kind: 'proj' },
    };
    const found = {};
    const deadline = Date.now() + 20000;
    while (Date.now() < deadline && !(found.zombie && found.fireball && found.chunk)) {
      await sleep(50);
      for (const e of rec) {
        if (e.k === 'chunk' && !found.chunk && e.x === colX && e.z === colZ) {
          found.chunk = { t: e.t, idx: rec.indexOf(e) };
        } else if (e.k === 'spawn') {
          for (const [k, w] of Object.entries(want)) {
            if (found[k]) continue;
            if (Math.abs(e.x - w.x) < 1.5 && Math.abs(e.z - w.z) < 1.5) {
              found[k] = { t: e.t, type: e.type, entityId: e.entityId };
            }
          }
        }
      }
    }
    const res = {
      dx, tx, ty, tz, issued, commandsDone,
      chunk: found.chunk ? +((found.chunk.t - issued) / 1000).toFixed(3) : null,
      zombie: found.zombie ? {
        sinceSummon: +((found.zombie.t - issued) / 1000).toFixed(3),
        afterChunk: found.chunk ? +((found.zombie.t - found.chunk.t) / 1000).toFixed(3) : null,
        type: found.zombie.type,
      } : null,
      fireball: found.fireball ? {
        sinceSummon: +((found.fireball.t - issued) / 1000).toFixed(3),
        afterChunk: found.chunk ? +((found.fireball.t - found.chunk.t) / 1000).toFixed(3) : null,
        type: found.fireball.type,
      } : null,
    };
    marks.rounds.push(res);
    if (process.env.CP_TIMELINE) {
      const t0 = issued;
      for (const e of rec) {
        if (e.k === 'out' || e.k === 'chunk' || e.k === 'spawn' || e.k === 'pos') {
          const what = e.k === 'chunk' ? `map_chunk ${e.x},${e.z}` : e.k === 'spawn' ? `spawn ${e.type} at ${e.x},${e.z}` : e.k === 'pos' ? `player_position ${e.x},${e.y},${e.z}` : `OUT ${e.n}`;
          console.log(`   t+${((e.t - t0) / 1000).toFixed(3)}s ${what}`);
        }
      }
    }
    return res;
  } finally {
    try { bot.quit(); } catch (_) { /* gone */ }
  }
}

async function runSet(ep, label) {
  console.log(`\n== ${label} (game ${ep.port}) ==`);
  const rows = [];
  for (let i = 0; i < RUNS; i++) {
    // 2000 + 64·run blocks east of the join: fresh terrain every round (and every run).
    const r = await probe(ep, 2000 + 64 * (i + 1));
    rows.push(r);
    const fmt = (e) => e == null ? 'NEVER' : `t+${e.sinceSummon}s (chunkΔ${e.afterChunk == null ? '?' : (e.afterChunk >= 0 ? '+' : '') + e.afterChunk + 's'})`;
    console.log(`run ${i + 1}: chunk t+${r.chunk ?? '?'}s zombie=${fmt(r.zombie)} fireball=${fmt(r.fireball)}`);
  }
  return rows;
}

function tally(rows) {
  const stat = (key) => {
    const vals = rows.map((r) => r[key]).filter(Boolean);
    const never = rows.length - vals.length;
    const beforeChunk = vals.filter((v) => v.afterChunk != null && v.afterChunk < -0.02).length;
    const afterChunk = vals.filter((v) => v.afterChunk != null && v.afterChunk >= -0.02).length;
    const lat = vals.map((v) => v.sinceSummon);
    return {
      never,
      paired: vals.length,
      beforeChunk,
      afterChunk,
      minLatency: lat.length ? Math.min(...lat) : null,
      maxLatency: lat.length ? Math.max(...lat) : null,
    };
  };
  return { zombie: stat('zombie'), fireball: stat('fireball') };
}

(async () => {
  const out = {};
  const sets = [];
  if (TARGET === 'both' || TARGET === 'oracle' || TARGET === 'oracle-twice') {
    const oracle = await runSet(ORACLE, 'oracle');
    out.oracle = { rows: oracle, tally: tally(oracle) };
    sets.push(['oracle', out.oracle.tally]);
    if (TARGET === 'oracle-twice') {
      const oracle2 = await runSet(ORACLE, 'oracle-2');
      out.oracle2 = { rows: oracle2, tally: tally(oracle2) };
      sets.push(['oracle2', out.oracle2.tally]);
    }
  }
  if (TARGET === 'both' || TARGET === 'ours') {
    const ours = await runSet(OURS, 'ours');
    out.ours = { rows: ours, tally: tally(ours) };
    sets.push(['ours', out.ours.tally]);
  }
  console.log('\n== tally ==');
  for (const [label, t] of sets) {
    for (const k of ['zombie', 'fireball']) {
      const s = t[k];
      console.log(`${label} ${k}: paired ${s.paired}/${RUNS} (never ${s.never}) beforeChunk=${s.beforeChunk} afterChunk=${s.afterChunk} latency ${s.minLatency}..${s.maxLatency}s`);
    }
  }
  if (JSON_OUT) fs.writeFileSync(JSON_OUT, JSON.stringify(out, null, 2));
  process.exit(0);
})().catch((e) => {
  console.error(e && e.stack ? e.stack : e);
  process.exit(2);
});
