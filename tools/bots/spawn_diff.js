// spawn_diff.js — natural-spawning diff: beichenmc vs the vanilla oracle.
//
// Same world copy, same time of day, same platform, one observation bot:
//  1. `gamerule advance_time false` + `time set 18000` (midnight) so the
//     sky light level (and therefore the monster light checks) is frozen at
//     the same value on both servers.
//  2. a 31x31 bedrock/stone platform at y 199/200 with clear air above
//     (`lib/harness.js` `setupPlatform` shape), the bot teleported to its
//     centre.
//  3. count the entities the client is told about (`bot.entities`, i.e. what
//     the server tracks around the bot — vanilla's 8-chunk monster tracking
//     range) once per second for `--seconds`, per entity type.
//
// The oracle's row is the expected value. Acceptance: the per-type counts of
// the ported types stay within ±30% across `--trials` trials. Types the M0
// living model cannot create yet (no `MobData` — skeleton until MobsUndead
// lands, spider, enderman, …) are reported as `not ported` and are the known
// source of any remaining spread: they consume the oracle's category cap and
// the shared spawn RNG.
//
// Run with both servers up:
//   node spawn_diff.js --oracle host:port:rconPort:rconPass
//                      --ours   host:port:rconPort:rconPass
//                      [--trials 3] [--seconds 60] [--name SpawnDiff]
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25650:25750:smoke
// Exit 0 = every judged type inside ±30%, 1 = a type outside, 2 = setup error.

'use strict';
const H = require('./lib/harness');

const PORTED = new Set(['zombie', 'skeleton', 'creeper', 'cow', 'pig', 'sheep', 'slime']);

function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}

const argv = process.argv.slice(2);
function opt(name, def) {
  const i = argv.indexOf('--' + name);
  return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : def;
}

// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25650, rconPort: 25750, rconPass: 'smoke' };
let BOTNAME = 'SpawnDiff';
let TRIALS = 3;
let SECONDS = 60;

function usage(msg) {
  if (msg) console.error('error: ' + msg);
  console.error(`usage: node spawn_diff.js --oracle host:port:rconPort:pass --ours host:port:rconPort:pass
          [--trials N] [--seconds S] [--name Bot]`);
  process.exit(msg ? 2 : 0);
}

if (argv.includes('--help')) usage();
ORACLE = parseEndpoint(opt('oracle'), ORACLE);
OURS = parseEndpoint(opt('ours'), OURS);
BOTNAME = opt('name', BOTNAME);
TRIALS = +opt('trials', TRIALS);
SECONDS = +opt('seconds', SECONDS);
if (!Number.isFinite(TRIALS) || TRIALS < 1) usage('bad --trials');
if (!Number.isFinite(SECONDS) || SECONDS < 5) usage('bad --seconds');

// --------------------------------------------------------------- one trial --
// Boot a bot, freeze midnight, sample the client's entity table per second.
// Returns { counts: {type: n}, samples: N }.
async function trial(ep, label) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  // 26.1 gamerule names (`GameRules` `advance_time` — the old
  // `doDaylightCycle` key no longer exists).
  await rc.cmd('gamerule advance_time false');
  await rc.cmd('gamerule spawn_mobs true');
  await rc.cmd('time set 18000');
  await rc.cmd('difficulty normal');
  await rc.cmd('weather clear');

  // Join first (the platform commands target the bot), then build the
  // standard suite platform and teleport onto it.
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: BOTNAME });
  try {
    await H.waitFor(() => bot.entity, { label: 'bot entity', timeout: 20000 });
    // Natural spawning needs the player near the terrain: a y=201 sky
    // platform puts every candidate surface position > 128 blocks away
    // (`NaturalSpawner.isRightDistanceToPlayerAndSpawnPoint` / instant
    // despawn), so both servers spawn nothing. Drop the bot (creative, no
    // fall damage) onto the real terrain at the world origin instead.
    await rc.cmd(`gamemode creative ${BOTNAME}`);
    await rc.cmd('gamerule advance_time false');
    await rc.cmd('time set 18000');
    await rc.cmd(`tp ${BOTNAME} 0.5 140 0.5`);
    await H.waitFor(() => bot.entity && bot.entity.onGround, { label: 'bot on terrain', timeout: 20000 });
    await H.sleep(1500);

    const max = {};
    for (let s = 0; s < SECONDS; s++) {
      await H.sleep(1000);
      const here = {};
      for (const e of Object.values(bot.entities)) {
        if (!e || !e.position || e === bot.entity) continue;
        const d = bot.entity.position.distanceTo(e.position);
        if (!(d <= 128)) continue;
        const name = e.name || e.displayName || 'unknown';
        here[name] = (here[name] || 0) + 1;
      }
      for (const [k, v] of Object.entries(here)) {
        max[k] = Math.max(max[k] || 0, v);
      }
    }
    console.log(
      `   ${label}: ${Object.keys(max).length} types tracked; ` +
        Object.entries(max)
          .sort((a, b) => b[1] - a[1])
          .map(([k, v]) => `${k}=${v}`)
          .join(' ')
    );
    return max;
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

function ratio(ours, oracle) {
  if (!oracle) return ours ? Infinity : 1;
  return ours / oracle;
}

async function main() {
  const rows = [];
  for (let t = 1; t <= TRIALS; t++) {
    console.log(`trial ${t}/${TRIALS}`);
    let oracle, ours;
    try {
      oracle = await trial(ORACLE, 'oracle');
      ours = await trial(OURS, 'ours  ');
    } catch (e) {
      console.error(`trial ${t} failed: ${e.message}`);
      process.exit(2);
    }
    rows.push({ oracle, ours });
  }

  const types = new Set();
  for (const r of rows) {
    for (const k of Object.keys(r.oracle)) types.add(k);
    for (const k of Object.keys(r.ours)) types.add(k);
  }

  console.log('\ntype                 ported  oracle(mean)  ours(mean)  ratio');
  let bad = 0;
  for (const type of [...types].sort()) {
    const o = rows.reduce((a, r) => a + (r.oracle[type] || 0), 0) / rows.length;
    const u = rows.reduce((a, r) => a + (r.ours[type] || 0), 0) / rows.length;
    const ported = PORTED.has(type);
    const r = ratio(u, o);
    const judged = ported && o >= 3;
    const ok = !judged || (r >= 0.7 && r <= 1.3);
    if (judged && !ok) bad++;
    console.log(
      `${type.padEnd(20)} ${(ported ? 'yes' : 'no ').padEnd(7)} ${o.toFixed(1).padStart(12)} ` +
        `${u.toFixed(1).padStart(11)}  ${Number.isFinite(r) ? r.toFixed(2) : 'inf'}${judged ? (ok ? '' : '  OUT') : '  (not judged)'}`
    );
  }

  // Category rollups for the ported subset (the meaningful aggregate: the
  // unported types cannot spawn on our side at all).
  const catOf = {
    zombie: 'monster', skeleton: 'monster', creeper: 'monster', slime: 'monster',
    spider: 'monster', enderman: 'monster', witch: 'monster', drowned: 'monster',
    zombie_villager: 'monster', zombie_horse: 'monster', husk: 'monster',
    stray: 'monster', bogged: 'monster', parched: 'monster', cave_spider: 'monster',
    cow: 'creature', pig: 'creature', sheep: 'creature', chicken: 'creature',
    horse: 'creature', donkey: 'creature', rabbit: 'creature', wolf: 'creature',
    fox: 'creature', bat: 'ambient', glow_squid: 'underground_water_creature',
  };
  for (const cat of ['monster', 'creature', 'ambient']) {
    let o = 0, u = 0, oP = 0, uP = 0;
    for (const [type, c] of Object.entries(catOf)) {
      if (c !== cat) continue;
      const om = rows.reduce((a, r) => a + (r.oracle[type] || 0), 0) / rows.length;
      const um = rows.reduce((a, r) => a + (r.ours[type] || 0), 0) / rows.length;
      o += om; u += um;
      if (PORTED.has(type)) { oP += om; uP += um; }
    }
    console.log(
      `${cat.padEnd(20)} all: oracle ${o.toFixed(1)} ours ${u.toFixed(1)} (${Number.isFinite(ratio(u, o)) ? ratio(u, o).toFixed(2) : 'inf'}) | ` +
        `ported-only: oracle ${oP.toFixed(1)} ours ${uP.toFixed(1)} (${oP ? ratio(uP, oP).toFixed(2) : '-'})`
    );
  }

  console.log(`\n${bad === 0 ? 'PASS' : 'FAIL'}: ${bad} type(s) outside ±30% of the oracle`);
  process.exit(bad === 0 ? 0 : 1);
}

main().catch((e) => {
  console.error(e);
  process.exit(2);
});
