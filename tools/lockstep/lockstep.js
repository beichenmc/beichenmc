#!/usr/bin/env node
// L1 lockstep: drive our server and the vanilla oracle through the same frozen
// tick sequence and compare the entity state after every tick.
//
//   LOCKSTEP_ORACLE=127.0.0.1:25561:oracle@25560 \
//     node tools/lockstep/lockstep.js --ours 127.0.0.1:257k0:smoke <scenario>|all
//
// `--ours` / `--oracle` take `host:rconPort:rconPassword`. The game port is
// derived from the RCON port (slot 257k0 -> 256k0), or given explicitly as
// `host:rconPort:rconPassword@gamePort`. `--oracle` defaults to $LOCKSTEP_ORACLE.
// Use a dedicated oracle (tools/lockstep/oracle-dedicated.sh start: game 25560,
// RCON 25561). The shared oracle (25590/25591) is refused unless
// LOCKSTEP_ALLOW_SHARED_ORACLE=1: every worker's bots and the wave gate use it,
// and each scenario's setup fills and kills the same area and tag.
//
// Per scenario (tools/lockstep/scenarios/<name>.json):
//   { setup: [commands], tag: "ls", ticks: 40, fields: ["Pos", "Motion"] }
// The runner:
//   1. freezes both servers, then runs the setup on both (the setup builds its
//      own platform at y=200 with `fill`, so terrain never differs);
//   2. per tick: `tick step 1` on both, waits until each server's game clock
//      advanced by one (see `stepAndWait`), then reads
//      `data get entity @e[tag=<tag>,limit=1] <field>` on both and compares
//      the printed values exactly;
//   3. stops at the first divergence, writes run/lockstep/<scenario>.json with
//      the first divergent tick and both values, and exits 1.
//
// Why the freeze comes before the setup: a summoned entity ticks as soon as
// the server runs a game-element tick, so summoning while running would make
// the two servers start from different ticks. Freezing first keeps both at the
// same state.
//
// Why `time query gametime` and not `tick query`: vanilla's `tick query` only
// reports frozen/running/lagging/sprinting and the rate; it says nothing about
// a pending `tick step`. The game clock (`LevelData.getGameTime`) is advanced
// by `ServerLevel.tickTime`, which runs only on game-element ticks, so it moves
// by exactly N after `tick step N` on the vanilla oracle (verified), and it is
// the observable that tells us a stepped tick has completed.
//
// Why a player is connected to each server: the oracle sets
// `pause-when-empty-seconds=60`. Once empty for a minute it stops calling
// `TickRateManager.tick()` altogether, so `tick step` does nothing until a
// player joins. A keep-alive client (26.2 stack, tools/bots/node262) is joined
// to each server for the duration of the run.
//
// The printed value is compared after the entity-name prefix
// ("<Name> has the following entity data: "). The name is a separate
// translation (e.g. vanilla's falling block says "Falling Sand") and is
// reported, not compared.

process.env.BEICHEN_BOT_PROTOCOL = process.env.BEICHEN_BOT_PROTOCOL || '26.2';

const fs = require('fs');
const path = require('path');
const { spawnSync } = require('child_process');
// Loaded lazily: harness.js pulls in the mineflayer stack, which `--selftest`
// (and `--help`-style misuse) must not need. Live runs load it on first use.
let _harness = null;
function harness() {
  if (!_harness) _harness = require('../bots/lib/harness.js');
  return _harness;
}

const ROOT = path.join(__dirname, '..', '..');
const SCENARIO_DIR = path.join(__dirname, 'scenarios');
let OUT_DIR = path.join(ROOT, 'run', 'lockstep');
const STEP_TIMEOUT_MS = 5000;
const POLL_MS = 10;
const DATA_PREFIX = ' has the following entity data: ';
const FULL = process.env.LOCKSTEP_FULL === '1';

function usage(msg) {
  if (msg) console.error(msg);
  console.error('usage: node tools/lockstep/lockstep.js --ours host:rconPort:pass --oracle host:rconPort:pass [--seed N] [--ticks N] [--out-dir DIR] [--scenario-dir DIR] <scenario>|all');
  console.error('       node tools/lockstep/lockstep.js --selftest   (offline: endpoint/seed/ticks logic, no servers)');
  process.exit(2);
}

// `host:rconPort:pass` (optionally `@gamePort`). Without `@gamePort` the game
// port is rconPort-1 for the oracle (25591 -> 25590) and rconPort-100 for slots
// (257k0 -> 256k0).
function parseEndpoint(spec, label) {
  const m = /^([^:]+):(\d+):(.*?)(?:@(\d+))?$/.exec(spec || '');
  if (!m) usage(`bad --${label} '${spec}' (want host:rconPort:pass)`);
  const host = m[1];
  const rconPort = Number(m[2]);
  const pass = m[3];
  let gamePort = m[4] ? Number(m[4]) : null;
  if (gamePort === null) {
    gamePort = rconPort === 25591 ? 25590 : rconPort - 100;
  }
  if (label === 'oracle' && (rconPort === 25591 || gamePort === 25590) && process.env.LOCKSTEP_ALLOW_SHARED_ORACLE !== '1') {
    usage(`--oracle ${rconPort}/${gamePort} is the shared oracle; start tools/lockstep/oracle-dedicated.sh (or LOCKSTEP_ALLOW_SHARED_ORACLE=1)`);
  }
  return { label, host, rconPort, gamePort, pass };
}

function parseArgs(argv) {
  const opts = {
    ours: null, oracle: process.env.LOCKSTEP_ORACLE || null, scenarios: [], keepalive: true,
    seed: null, ticks: null, outDir: null, scenarioDir: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--ours') opts.ours = argv[++i];
    else if (a === '--oracle') opts.oracle = argv[++i];
    else if (a === '--no-keepalive') opts.keepalive = false;
    else if (a === '--seed') {
      opts.seed = argv[++i];
      if (!/^\d+$/.test(opts.seed || '')) usage(`--seed needs a non-negative integer, got '${opts.seed}'`);
      opts.seed = Number(opts.seed);
    } else if (a === '--ticks') {
      opts.ticks = argv[++i];
      if (!/^\d+$/.test(opts.ticks || '') || Number(opts.ticks) < 1) usage(`--ticks needs a positive integer, got '${opts.ticks}'`);
      opts.ticks = Number(opts.ticks);
    } else if (a === '--out-dir') opts.outDir = argv[++i];
    else if (a === '--scenario-dir') opts.scenarioDir = argv[++i];
    else if (a.startsWith('--')) usage(`unknown flag ${a}`);
    else opts.scenarios.push(a);
  }
  if (!opts.ours || !opts.oracle) usage('--ours and --oracle (or LOCKSTEP_ORACLE) are required');
  if (opts.scenarios.length === 0) usage('name a scenario or `all`');
  return opts;
}

function listScenarios() {
  return fs.readdirSync(SCENARIO_DIR).filter((f) => f.endsWith('.json')).map((f) => f.slice(0, -5)).sort();
}

// Substitute the run seed into setup commands (`{seed}` / `{SEED}`), so a
// scenario can draw its world/entity seed from `--seed` (the unified
// runner's per-job derived seed) instead of a baked-in constant. A scenario
// may also carry its own numeric `seed`, used when no `--seed` is given.
function applySeed(setup, seed) {
  if (seed === null || seed === undefined) {
    if (setup.some((c) => /\{(seed|SEED)\}/.test(c))) {
      throw new Error('setup uses {seed} but no --seed was given (and the scenario carries no numeric seed)');
    }
    return setup;
  }
  return setup.map((c) => c.replace(/\{(seed|SEED)\}/g, String(seed)));
}

// Known gaps live in `known_gaps/`: `all` skips them (listScenarios reads only the top level), but a named run finds them.
function loadScenario(name, scenarioDir = SCENARIO_DIR, seed = null, ticksOverride = null) {
  const top = path.join(scenarioDir, `${name}.json`);
  const file = fs.existsSync(top) ? top : path.join(scenarioDir, 'known_gaps', `${name}.json`);
  if (!fs.existsSync(file)) throw new Error(`no scenario ${name} (${file})`);
  const s = JSON.parse(fs.readFileSync(file, 'utf8'));
  if (!Array.isArray(s.setup) || typeof s.tag !== 'string' || !Number.isInteger(s.ticks) || !Array.isArray(s.fields)) {
    throw new Error(`${name}.json needs {setup[], tag, ticks, fields[]}`);
  }
  const effectiveSeed = seed !== null && seed !== undefined ? seed
    : (Number.isInteger(s.seed) ? s.seed : null);
  s.seed = effectiveSeed;
  s.setup = applySeed(s.setup, effectiveSeed);
  // `--ticks` is the minimizer's knob: rerun exactly to the first divergent
  // tick instead of the scenario's full length.
  if (ticksOverride !== null && ticksOverride !== undefined) {
    if (!Number.isInteger(ticksOverride) || ticksOverride < 1) throw new Error(`--ticks needs a positive integer, got ${ticksOverride}`);
    s.ticks = ticksOverride;
  }
  return s;
}

// The printed value of `data get entity`: everything after the name prefix.
// Returns { value, name } or { missing: text } when the selector matched nothing.
function splitReply(text) {
  const at = text.indexOf(DATA_PREFIX);
  if (at < 0) return { value: text, name: null };
  return { value: text.slice(at + DATA_PREFIX.length), name: text.slice(0, at) };
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// `time query gametime` → the number of ticks the level has run.
async function gameTime(ep) {
  const out = await ep.rc.cmd('time query gametime');
  const m = /The game time is (-?\d+) tick/.exec(out);
  if (!m) throw new Error(`${ep.label}: unexpected 'time query gametime' reply: ${out}`);
  return Number(m[1]);
}

// Run exactly one game-element tick on `ep`: issue `tick step 1` and wait
// until the game clock has moved by one. Throws if it does not move in time.
async function stepAndWait(ep) {
  const before = await gameTime(ep);
  const reply = await ep.rc.cmd('tick step 1');
  if (!/Stepping 1 tick/.test(reply)) throw new Error(`${ep.label}: 'tick step 1' replied ${JSON.stringify(reply)}`);
  const t0 = Date.now();
  for (;;) {
    const now = await gameTime(ep);
    if (now === before + 1) return;
    if (now > before + 1) throw new Error(`${ep.label}: step ran ${now - before} ticks, expected 1`);
    if (Date.now() - t0 > STEP_TIMEOUT_MS) {
      throw new Error(`${ep.label}: game clock stuck at ${now} after 'tick step 1' (is a player connected?)`);
    }
    await sleep(POLL_MS);
  }
}

async function connectEndpoint(ep, keepalive) {
  ep.rc = harness().rconClient(ep.host, ep.rconPort, ep.pass);
  const q = await ep.rc.cmd('tick query');
  if (!/The game is/.test(q)) throw new Error(`${ep.label}: 'tick query' gave ${JSON.stringify(q)}`);
  if (keepalive) {
    // A player keeps the oracle from pausing. Spectator mode: no collisions.
    const name = `LsKeep${ep.label.replace(/\W/g, '').slice(0, 6)}`;
    ep.bot = await harness().spawnBot({ host: ep.host, port: ep.gamePort, username: name });
    await ep.rc.cmd(`gamemode spectator ${name}`);
    await ep.rc.cmd(`tp ${name} 0.5 230 0.5`);
    ep.botName = name;
  }
}

// Between scenarios: unfreeze and remove the scenario's entities. The
// keep-alive client stays connected (see disconnectClients).
async function resetScenario(ep, tag) {
  try {
    if (ep.rc) await ep.rc.cmd('tick unfreeze');
  } catch (_) { /* best effort */ }
  try {
    if (ep.rc) await ep.rc.cmd(`kill @e[tag=${tag}]`);
  } catch (_) { /* best effort */ }
}

// End of run only. Ending the keep-alive client between scenarios empties the
// oracle, which then stops moving entities (its chunks lose their player).
function disconnectClients(eps) {
  for (const ep of eps) {
    try {
      if (ep.bot && ep.bot.end) ep.bot.end();
    } catch (_) { /* best effort */ }
  }
}

// Apply the scenario on one endpoint: freeze, then the setup commands.
async function prepare(ep, scn) {
  ep.tag = scn.tag;
  await ep.rc.cmd('tick unfreeze');
  await ep.rc.cmd('tick freeze');
  const replies = [];
  for (const c of scn.setup) replies.push(await ep.rc.cmd(c));
  return replies;
}

async function readField(ep, tag, field) {
  const text = await ep.rc.cmd(`data get entity @e[tag=${tag},limit=1] ${field}`);
  return { text, ...splitReply(text) };
}

// Run one scenario. Returns the result object (also written to OUT_DIR).
async function runScenario(name, ours, oracle, opts = {}) {
  const scn = loadScenario(name, opts.scenarioDir || SCENARIO_DIR, opts.seed, opts.ticks);
  const endpoint = (ep) => `${ep.host}:${ep.rconPort}:${ep.pass}@${ep.gamePort}`;
  const result = {
    scenario: name,
    ticks: scn.ticks,
    ticksConfigured: opts.ticks || null,
    seed: scn.seed,
    fields: scn.fields,
    started: new Date().toISOString(),
    ours: `${ours.host}:${ours.gamePort}`,
    oracle: `${oracle.host}:${oracle.gamePort}`,
    frozenTicks: true,
    reproduce: ['node', 'tools/lockstep/lockstep.js', '--ours', endpoint(ours), '--oracle', endpoint(oracle),
      ...(scn.seed !== null && scn.seed !== undefined ? ['--seed', String(scn.seed)] : []),
      ...(opts.ticks ? ['--ticks', String(opts.ticks)] : []),
      ...(opts.outDir ? ['--out-dir', opts.outDir] : []),
      ...(opts.scenarioDir ? ['--scenario-dir', opts.scenarioDir] : []), name].join(' '),
    divergence: null,
    ticksCompared: 0,
    nameNotes: [],
    trace: [],
  };
  const setupReplies = {};
  for (const ep of [ours, oracle]) {
    setupReplies[ep.label] = await prepare(ep, scn);
  }
  // A setup command that errors on one side but not the other is a divergence
  // before any tick runs; the summon/fill replies are compared by eye in the
  // trace, so only the entity's existence is checked here.
  for (const ep of [ours, oracle]) {
    const probe = await readField(ep, scn.tag, scn.fields[0]);
    if (/No entity was found/.test(probe.text)) {
      throw new Error(`${ep.label}: setup did not create an entity tagged ${scn.tag}`);
    }
  }
  result.setupReplies = setupReplies;

  for (let tick = 1; tick <= scn.ticks; tick++) {
    await stepAndWait(ours);
    await stepAndWait(oracle);
    for (const field of scn.fields) {
      const a = await readField(ours, scn.tag, field);
      const b = await readField(oracle, scn.tag, field);
      if (a.name !== null && b.name !== null && a.name !== b.name) {
        result.nameNotes.push({ tick, field, ours: a.name, oracle: b.name });
      }
      result.trace.push({ tick, field, ours: a.text, oracle: b.text });
      const same = a.value === b.value;
      if (!same) {
        // First divergence is the report; LOCKSTEP_FULL=1 keeps going and lists all.
        const d = { tick, field, ours: a.text, oracle: b.text };
        result.divergences = result.divergences || [];
        result.divergences.push(d);
        if (!result.divergence) result.divergence = d;
        if (!FULL) return finish(result);
      }
    }
    result.ticksCompared = tick;
  }
  return finish(result);
}

function finish(result) {
  result.finished = new Date().toISOString();
  result.status = result.divergence ? 'diverged' : 'identical';
  fs.mkdirSync(OUT_DIR, { recursive: true });
  const file = path.join(OUT_DIR, `${result.scenario}.json`);
  fs.writeFileSync(file, JSON.stringify(result, null, 2) + '\n');
  if (result.divergence) {
    const d = result.divergence;
    console.log(`DIVERGE ${result.scenario} tick=${d.tick} ${d.field}`);
    console.log(`  ours:   ${d.ours}`);
    console.log(`  oracle: ${d.oracle}`);
  } else {
    console.log(`SAME    ${result.scenario} ${result.ticksCompared}/${result.ticks} ticks, fields ${result.fields.join(',')}`);
  }
  console.log(`  -> ${path.relative(ROOT, file)}`);
  return result;
}

// The vanilla oracle is one shared server (25590/25591). Every scenario's setup fills and kills the
// same area and tag (`kill @e[tag=ls]`, `fill -15 201 -15 15 215 15 air`), so two runners at once
// wipe each other's pool and entities and produce false divergences. Re-exec under one flock for
// the whole run; LOCKSTEP_LOCKED marks the child.
const ORACLE_LOCK = '/tmp/beichen-lockstep-oracle.lock';

function serializeOnOracleLock() {
  if (process.env.LOCKSTEP_LOCKED === '1') return false;
  const flockProbe = spawnSync('flock', ['--version'], { encoding: 'utf8' });
  if (!flockProbe.error) {
    const r = spawnSync('flock', [ORACLE_LOCK, process.execPath, __filename, ...process.argv.slice(2)], {
      stdio: 'inherit',
      env: { ...process.env, LOCKSTEP_LOCKED: '1' },
    });
    process.exit(r.status === null ? 1 : r.status);
  }
  // Windows / no-flock fallback: an atomic mkdir lock dir (mkdir is atomic on
  // every supported filesystem), spun on with a stale-steal timeout so a
  // crashed holder cannot wedge the suite. The child re-exec keeps argv.
  const os = require('os');
  const lockDir = path.join(os.tmpdir(), 'beichen-lockstep-oracle.lockd');
  const timeoutMs = Number(process.env.LOCKSTEP_LOCK_TIMEOUT_MS || 600000);
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      fs.mkdirSync(lockDir);
      break;
    } catch (e) {
      if (e.code !== 'EEXIST') {
        console.error(`lockstep: cannot take ${lockDir} (mkdir): ${e.message}`);
        process.exit(1);
      }
      let stale = false;
      try { stale = Date.now() - fs.statSync(lockDir).mtimeMs > timeoutMs; } catch (_) { stale = true; }
      if (stale) {
        try { fs.rmdirSync(lockDir); } catch (_) { /* another waiter stole it first */ }
        continue;
      }
      if (Date.now() > deadline) {
        console.error(`lockstep: timed out after ${timeoutMs}ms waiting for the oracle lock ${lockDir}`);
        process.exit(1);
      }
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 100);
    }
  }
  process.on('exit', () => { try { fs.rmdirSync(lockDir); } catch (_) { /* best effort */ } });
  const r = spawnSync(process.execPath, [__filename, ...process.argv.slice(2)], {
    stdio: 'inherit',
    env: { ...process.env, LOCKSTEP_LOCKED: '1' },
  });
  try { fs.rmdirSync(lockDir); } catch (_) { /* best effort */ }
  process.exit(r.error ? 1 : (r.status === null ? 1 : r.status));
}

// Offline checks for the runner-facing logic: endpoint derivation, `{seed}`
// substitution, `--ticks` override validation. No server is contacted.
function selftest() {
  const assert = require('assert');
  const os = require('os');
  // Endpoint derivation (the game port is never probed here).
  process.env.LOCKSTEP_ALLOW_SHARED_ORACLE = '1';
  const oracle = parseEndpoint('127.0.0.1:25591:oracle', 'oracle');
  assert.strictEqual(oracle.gamePort, 25590);
  const slot = parseEndpoint('127.0.0.1:25760:smoke', 'ours');
  assert.strictEqual(slot.gamePort, 25660);
  assert.deepStrictEqual(splitReply('Zombie has the following entity data: [0.5, 1.0, 0.5]'),
    { value: '[0.5, 1.0, 0.5]', name: 'Zombie' });
  // Seed substitution + ticks override on a scratch scenario.
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lockstep-selftest-'));
  try {
    fs.writeFileSync(path.join(dir, 'seeded.json'), JSON.stringify({
      setup: ['summon minecraft:tnt 0 200 0 {Tags:["ls"],CustomSeed:{seed}}', 'say {SEED}'],
      tag: 'ls', ticks: 40, fields: ['Pos'],
    }));
    const seeded = loadScenario('seeded', dir, 424242, 7);
    assert.strictEqual(seeded.seed, 424242);
    assert.strictEqual(seeded.ticks, 7);
    assert.ok(seeded.setup[0].includes('CustomSeed:424242'), seeded.setup[0]);
    assert.ok(seeded.setup[1] === 'say 424242', seeded.setup[1]);
    assert.throws(() => loadScenario('seeded', dir, null, null), /\{seed\}/);
    assert.throws(() => loadScenario('seeded', dir, 1, 0), /--ticks/);
    const unseeded = loadScenario('seeded', dir, 5, null);
    assert.strictEqual(unseeded.ticks, 40);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
  console.log('PASS lockstep selftest (endpoints, seed substitution, ticks override)');
}

async function main() {
  serializeOnOracleLock();
  const opts = parseArgs(process.argv.slice(2));
  if (opts.outDir) OUT_DIR = path.isAbsolute(opts.outDir) ? opts.outDir : path.join(ROOT, opts.outDir);
  const names = opts.scenarios.includes('all') ? listScenarios() : opts.scenarios;
  const ours = parseEndpoint(opts.ours, 'ours');
  const oracle = parseEndpoint(opts.oracle, 'oracle');
  ours.label = 'ours';
  oracle.label = 'oracle';
  await connectEndpoint(ours, opts.keepalive);
  await connectEndpoint(oracle, opts.keepalive);
  let diverged = 0;
  let errored = 0;
  try {
    for (const name of names) {
      try {
        const r = await runScenario(name, ours, oracle, opts);
        if (r.divergence) diverged++;
      } catch (e) {
        errored++;
        console.log(`ERROR   ${name}: ${e.message}`);
      }
      await resetScenario(ours, 'ls');
      await resetScenario(oracle, 'ls');
    }
  } finally {
    for (const ep of [ours, oracle]) {
      try { if (ep.rc) await ep.rc.cmd('tick unfreeze'); } catch (_) { /* best effort */ }
    }
    disconnectClients([ours, oracle]);
  }
  console.log(`lockstep: ${names.length - diverged - errored} identical, ${diverged} diverged, ${errored} errored`);
  process.exit(diverged || errored ? 1 : 0);
}

if (process.argv.includes('--selftest')) {
  try {
    selftest();
  } catch (e) {
    console.error(`lockstep selftest: ${e.stack || e.message}`);
    process.exit(1);
  }
} else {
  main().catch((e) => {
    console.error(`lockstep: ${e.stack || e.message}`);
    process.exit(1);
  });
}
module.exports = { parseEndpoint, parseArgs, splitReply, applySeed, loadScenario, listScenarios, selftest };
