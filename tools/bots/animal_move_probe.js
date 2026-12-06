// animal_move_probe.js — minimal animals.moved reproduction for meetups.
// Joins one bot, waits for the lobby, finds the nearest passive animal,
// teleports next to it, samples its tracked position over 4s, kills it and
// checks for a drop — the exact e2e `animals.*` slice without the round dance.
//
// Usage: node animal_move_probe.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const KINDS = new Set(['cow', 'sheep', 'mooshroom', 'pig', 'chicken']);

function findAnimal(bot, maxDist = 64) {
  let best = null, bestD = 1e9;
  for (const e of Object.values(bot.entities || {})) {
    if (!e || e === bot.entity || !e.position) continue;
    const n = String(e.name || e.type || '');
    if (!KINDS.has(n)) continue;
    const d = e.position.distanceTo(bot.entity.position);
    if (d < bestD) { bestD = d; best = e; }
  }
  return best ? { ent: best, dist: bestD } : null;
}
function itemEntityIds(bot) {
  const ids = [];
  for (const e of Object.values(bot.entities || {})) {
    if (e && String(e.name || e.type || '') === 'item') ids.push(e.id);
  }
  return ids;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: 'MoveProbe' });
  try {
    // Wait for lobby placement + entity pairing to settle.
    await H.sleep(6000);
    const pos = bot.entity.position;
    console.log(`bot at ${pos.x.toFixed(1)},${pos.y.toFixed(1)},${pos.z.toFixed(1)} — tracked: ${Object.keys(bot.entities || {}).length}`);

    let animal = null;
    for (let i = 0; i < 20 && !animal; i++) {
      animal = findAnimal(bot, 64);
      if (!animal) await H.sleep(500);
    }
    if (!animal) {
      console.log('no passive animal loaded nearby — SKIPPED (e2e treats this as pass)');
      process.exit(0);
    }
    const ap = animal.ent.position;
    console.log(`found ${animal.ent.name} id=${animal.ent.id} dist=${animal.dist.toFixed(1)} at ${ap.x.toFixed(1)},${ap.y.toFixed(1)},${ap.z.toFixed(1)}`);

    await rc.cmd(`tp ${bot.username} ${Math.floor(ap.x) + 4} ${Math.floor(ap.y)} ${Math.floor(ap.z)}`).catch(() => {});
    await H.sleep(1500);
    const entId = animal.ent.id;
    const start = animal.ent.position.clone();
    // Sample the tracked position every second for the e2e's 4s window.
    for (let i = 1; i <= 4; i++) {
      await H.sleep(1000);
      const cur = bot.entities[entId];
      const m = cur ? cur.position.distanceTo(start) : -1;
      console.log(`t+${i}s client pos ${cur ? `${cur.position.x.toFixed(2)},${cur.position.y.toFixed(2)},${cur.position.z.toFixed(2)}` : 'GONE'} moved=${m.toFixed(2)}`);
    }
    const cur = bot.entities[entId];
    const moved = cur ? cur.position.distanceTo(start) : 0;
    console.log(`RESULT animals.moved server-observed ${moved.toFixed(2)} (>0.5 = ${moved > 0.5})`);

    const p = (cur || animal.ent).position;
    const before = itemEntityIds(bot);
    await rc.cmd(`damage @e[type=${animal.ent.name},x=${p.x.toFixed(1)},y=${p.y.toFixed(1)},z=${p.z.toFixed(1)},distance=..8,limit=1] 40 generic`).catch(() => {});
    let drops = 0;
    for (let i = 0; i < 20 && drops === 0; i++) {
      await H.sleep(300);
      drops = itemEntityIds(bot).filter((id) => !before.includes(id)).length;
    }
    console.log(`RESULT animals.dropped_loot ${drops} (>0 = ${drops > 0})`);
  } finally {
    try { bot.quit(); } catch {}
    try { rc.end(); } catch {}
  }
  process.exit(0);
})().catch((e) => { console.log('probe error:', e); process.exit(1); });
