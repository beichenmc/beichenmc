// deadtint_check.js — P10 verification: death→respawn packet shape for a
// viewer + no stuck health-0 metadata after respawn. Reuses the
// graves_check.js idea (entitySpawn/entityGone resync + health-meta probe)
// in a plain vanilla-mode kill/respawn (no Meetups round needed).
const H = require('./lib/harness');
const args = H.parseArgs();
const { rows, check: _check } = H.checks();
const SCENARIO = 'deadtint_check';
function check(name, ok, actual, expected) {
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name} | actual=${actual} | expected=${expected}`);
  _check(name, ok, actual, expected);
}
const sleep = H.sleep;

(async () => {
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bots = [];
  const dead = new Set();
  const spawned = [];
  const removed = [];
  const metrics = {};
  for (const name of ['DeadA', 'DeadB']) {
    const b = await H.spawnBot({ host: args.host, port: args.port, username: name });
    b.on('death', () => { dead.add(name); console.log('[deadtint] death', name); });
    b.on('entitySpawn', (e) => { if (e.username === 'DeadA' || e.username === 'DeadB') spawned.push({ viewer: name, who: e.username, t: Date.now() }); });
    b.on('entityGone', (e) => { removed.push({ viewer: name, who: e.username || e.name, t: Date.now() }); });
    bots.push(b);
    await sleep(600);
  }
  const byName = (n) => bots.find((b) => b.username === n);
  const A = byName('DeadA');
  const B = byName('DeadB');
  await sleep(2000);
  // Park both together so A tracks B.
  try { await rc.cmd(`tp DeadA DeadB`); } catch {}
  await sleep(1500);

  // Kill B, then click respawn (client_command 0) like the death screen.
  const tEnd = Date.now() + 30000;
  while (!dead.has('DeadB') && Date.now() < tEnd) {
    await rc.cmd('kill DeadB').catch(() => {});
    for (let i = 0; i < 4 && !dead.has('DeadB'); i++) await sleep(500);
  }
  await H.waitFor(() => dead.has('DeadB'), { timeout: 15000, label: 'DeadB death' });
  const tDeath = Date.now();
  try { B._client.write('client_command', { action: 0 }); } catch {}
  await sleep(3000);
  const tResp = Date.now();

  // Viewer-side remove+re-add of B on A's view (vanilla PlayerList.respawn
  // shape: remove_entities then fresh add_entity).
  const bRemoves = removed.filter((r) => r.who === 'DeadB');
  const bReadds = spawned.filter((s) => s.who === 'DeadB' && s.viewer === 'DeadA' && s.t >= tDeath);
  metrics.sync = { removes: bRemoves.length, readdsAfterDeath: bReadds.length };
  check('dead.entity_resync', bRemoves.length >= 1 && bReadds.length >= 1,
    JSON.stringify(metrics.sync), 'remove+add on respawn');
  // Respawned entity health metadata > 0 (no stuck red overlay).
  await sleep(1000);
  const ent = Object.values(A.entities).find((e) => e.username === 'DeadB');
  if (ent) {
    const md = ent.metadata || {};
    const hp = md[9] !== undefined ? md[9] : (md[8] !== undefined ? md[8] : null);
    metrics.bHealth = hp;
    check('dead.health_meta', hp === null || Number(hp) > 0, `meta[9]=${hp}`, 'health>0 (no red overlay)');
  } else {
    check('dead.health_meta', false, 'DeadB entity absent from viewer', 'entity present');
  }
  void tResp;

  H.finish(SCENARIO, args, rows, metrics);
  for (const b of bots) b.quit();
  process.exit(0);
})().catch((e) => { console.error('[deadtint] FATAL', e); process.exit(1); });
