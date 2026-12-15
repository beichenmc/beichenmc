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
// player joins. A keep-alive client (native protocol 778 by default) is joined
// to each server for the duration of the run.
//
// The printed value is compared after the entity-name prefix
// ("<Name> has the following entity data: "). The name is a separate
// translation (e.g. vanilla's falling block says "Falling Sand") and is
// reported, not compared.

const nativeClient = (process.env.BEICHEN_BOT_PROTOCOL || '26.4') === '26.4';
const rcon = require('../bench/rcon.js');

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
      // Runner seeds can exceed Number's 53-bit precision. Preserve the
      // exact decimal in commands, JSON traces and reproduction arguments.
      if (Number.isSafeInteger(Number(opts.seed))) opts.seed = Number(opts.seed);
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
  const commands = (arr) => Array.isArray(arr) && arr.every(c => typeof c === 'string' && c.trim());
  const validTick = t => Number.isInteger(t) && t >= 1 && t <= s.ticks;
  s.actions ??= [];
  s.checks ??= [];
  s.cleanup ??= [];
  if (s.ticks < 1 || !commands(s.setup) || !commands(s.cleanup) || !commands(s.fields)
      || !Array.isArray(s.actions) || !Array.isArray(s.checks)
      || s.actions.some(a => !validTick(a.tick) || !commands(a.commands) || !a.commands.length)
      || s.checks.some(c => !validTick(c.tick) || !commands([c.command, c.expect]) || new RegExp(c.expect, 'i').test(''))
      || (!s.fields.length && !s.checks.some(c => c.tick === s.ticks))) {
    throw new Error(`${name}: invalid schedule or missing final observation`);
  }
  const effectiveSeed = seed !== null && seed !== undefined ? seed
    : (Number.isInteger(s.seed) ? s.seed : null);
  s.seed = effectiveSeed;
  s.setup = applySeed(s.setup, effectiveSeed);
  for (const action of s.actions) action.commands = applySeed(action.commands, effectiveSeed);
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

// Step over unobserved intervals only. Neither endpoint may cross an
// action/check boundary; legacy entity traces still sample every tick.
async function stepAndWait(ep, count = 1) {
  const before = await gameTime(ep);
  const reply = await ep.rc.cmd(`tick step ${count}`);
  if (!reply.includes(`Stepping ${count} tick`)) throw new Error(`${ep.label}: step ${count}: ${reply}`);
  const deadline = Date.now() + STEP_TIMEOUT_MS + count * 150;
  for (;;) {
    const delta = (await gameTime(ep)) - before;
    if (delta === count) return;
    if (delta > count || delta < 0 || Date.now() > deadline) {
      throw new Error(`${ep.label}: advanced ${delta} ticks, expected ${count}`);
    }
    await sleep(Math.min(250, POLL_MS * (count - delta)));
  }
}

async function join(ep) {
  const opts = { host: ep.host, port: ep.gamePort, username: ep.botName };
  if (!nativeClient) return harness().spawnBot(opts);
  const { connectJava263Bot } = await import('../bedrock-bots/java263_client.mjs');
  return connectJava263Bot({ ...opts, timeoutMs: 60000 });
}

async function connectEndpoint(ep, keepalive) {
  const password = ep.pass === 'env' ? process.env.SMP_RCON_PASSWORD : ep.pass;
  if (!password) throw new Error(`${ep.label}: missing RCON password`);
  const client = rcon.client(ep.host, ep.rconPort, password);
  await client.ready;
  ep.rc = {
    close: client.close,
    async cmd(command) {
      const { ok, text } = await client.cmd(command);
      if (!ok) throw new Error(`${ep.label}: ${text}`);
      return text.trim();
    },
  };
  const q = await ep.rc.cmd('tick query');
  if (!/The game is/.test(q)) throw new Error(`${ep.label}: 'tick query' gave ${JSON.stringify(q)}`);
  if (keepalive) {
    // A player keeps the oracle from pausing. Spectator mode: no collisions.
    ep.botName = 'LsKeepSmp';
    ep.bot = await join(ep);
    await ep.rc.cmd(`gamemode spectator ${ep.botName}`);
    await ep.rc.cmd(`tp ${ep.botName} 0.5 230 0.5`);
  }
}

// Between scenarios: unfreeze and remove the scenario's entities. The
// keep-alive client stays connected (see disconnectClients).
async function resetScenario(ep, tag) {
  for (const command of ep.cleanup || []) await ep.rc.cmd(command);
  ep.cleanup = [];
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
      if (ep.bot) nativeClient ? ep.bot.close() : ep.bot.end();
      ep.rc?.close();
    } catch (_) { /* best effort */ }
  }
}

// Vanilla acknowledges tickets before the requested chunks are entity-ticking.
// A successful teleport or summon alone does not make the intervening fills
// valid. Wait on both endpoints before freezing, not for a wall-clock delay.
async function waitForChunks(ep, prefix, x1, z1, x2 = x1, z2 = z1) {
  const deadline = Date.now() + 60000;
  for (let x = Math.min(x1, x2) >> 4; x <= (Math.max(x1, x2) >> 4); x++) {
    for (let z = Math.min(z1, z2) >> 4; z <= (Math.max(z1, z2) >> 4); z++) {
      const probe = `${prefix ? prefix.slice(0, -4) : 'execute '}if loaded ${x * 16} 64 ${z * 16}`;
      for (;;) {
        const text = await ep.rc.cmd(probe);
        if (text.startsWith('Test passed')) break;
        if (!text.startsWith('Test failed') || Date.now() >= deadline) {
          throw new Error(`${ep.label}: ${probe}: ${text}`);
        }
        await sleep(100);
      }
    }
  }
}

// Apply the scenario on one endpoint: freeze, then the setup commands.
async function prepare(ep, scn) {
  ep.tag = scn.tag;
  await ep.rc.cmd('tick unfreeze');
  if (ep.bot) await waitForChunks(ep, '', -15, -15, 15, 15);
  const tickets = new Map();
  for (const command of scn.setup) {
    const m = /^((?:execute in [\w:]+ run )?)forceload add (-?\d+) (-?\d+)(?: (-?\d+) (-?\d+))?$/.exec(command);
    if (!m) continue;
    const reply = await ep.rc.cmd(command);
    tickets.set(command, reply);
    if (rejected(reply)) throw new Error(`${ep.label}: ${command}: ${reply}`);
    await waitForChunks(ep, m[1], ...m.slice(2).map(n => n === undefined ? undefined : Number(n)));
  }
  const reply = await ep.rc.cmd('tick freeze');
  if (!/game is frozen/i.test(reply)) throw new Error(`${ep.label}: freeze: ${reply}`);
  if (!scn.fields.length && process.env.SMP_PAIR_RATE) {
    const rate = await ep.rc.cmd(`tick rate ${process.env.SMP_PAIR_RATE}`);
    if (rejected(rate)) throw new Error(`${ep.label}: tick rate: ${rate}`);
  }
  ep.cleanup = scn.cleanup;
  const replies = [];
  for (const c of scn.setup) replies.push(tickets.get(c) ?? await ep.rc.cmd(c));
  return replies;
}

async function readField(ep, tag, field) {
  const text = await ep.rc.cmd(`data get entity @e[tag=${tag},limit=1] ${field}`);
  return { text, ...splitReply(text) };
}

function rejected(text) {
  return rcon.refused(text) || /<--\[HERE\]|not loaded|invalid (?:argument|block|entity)|unable to summon|failed to summon/i.test(text);
}

// Only a real use-on-block packet calls the dragon fight's respawn hook.
// Wait for the teleport packet before sending the click, not a game tick:
// both endpoints are frozen. Never retry a click and risk a duplicate.
async function placeCrystal(ep, x, y, z) {
  if (!nativeClient || !ep.bot) throw new Error('crystal placement requires the 26.4 client');
  const end = 'execute in minecraft:the_end';
  const probe = `${end} positioned ${x + 0.5} ${y + 1} ${z + 0.5} if entity @e[type=minecraft:end_crystal,distance=..0.2]`;
  const prior = await ep.rc.cmd(probe);
  if (!prior.startsWith('Test failed')) throw new Error(`${ep.label}: occupied or invalid crystal site: ${prior}`);
  // Vanilla EndCrystalItem rejects placement when any entity intersects the
  // 1x2x1 box above the clicked block (podium creation drops item entities
  // and dragon death leaves xp orbs around the portal). Clear stray physics
  // entities from that exact box on both endpoints; the crystal itself is
  // still placed by the real use-on click below.
  for (const type of ['minecraft:item', 'minecraft:experience_orb', 'minecraft:falling_block']) {
    await ep.rc.cmd(`${end} run kill @e[type=${type},x=${x},y=${y + 1},z=${z},dx=0,dy=1,dz=0]`);
  }
  const held = await ep.rc.cmd(`execute if items entity ${ep.botName} weapon.mainhand minecraft:end_crystal`);
  if (!held.startsWith('Test passed')) return `error: end crystal not equipped: ${held}`;
  // Stand one block from the site, on the filled platform (inside the
  // scenario's cleared/filled area, so the bot rests on bedrock between
  // actions instead of hovering over the island edge), clear of the
  // crystal box: the bot's 0.6-wide AABB starts 0.2 past the box edge.
  const px = x + 0.5 + Math.sign(x);
  const pz = z + 0.5 + Math.sign(z);
  const py = y + 1;
  const deadline = Date.now() + 10000;
  let acked = false;
  for (let attempt = 0; attempt < 3 && !acked; attempt++) {
    const tp = await ep.rc.cmd(`${end} run tp ${ep.botName} ${px} ${py} ${pz} facing ${x + 0.5} ${py} ${z + 0.5}`);
    if (!/teleported/i.test(tp)) return `error: positioning bot: ${tp}`;
    while (Math.hypot(ep.bot.pos.x - px, ep.bot.pos.y - py, ep.bot.pos.z - pz) > 0.01) {
      if (Date.now() >= deadline || ep.bot.closed) return 'error: bot missed placement teleport';
      await sleep(20);
    }
    // Client-side position alone does not prove the server processed the
    // AcceptTeleportation ack, and vanilla silently drops use-on clicks
    // while a teleport is unacknowledged. Prove it with a real movement
    // packet: the +0.5y move only lands server-side if the ack (sent
    // first on the same socket, processed FIFO) was handled. Re-teleport
    // and retry the move if the server position never changes.
    ep.bot.move(0, 0.5, 0, false);
    const moveDeadline = Math.min(deadline, Date.now() + 2000);
    while (Date.now() < moveDeadline) {
      const pos = await ep.rc.cmd(`${end} run data get entity @a[limit=1] Pos`);
      const m = /\[([-\d.eE+]+)d?,\s*([-\d.eE+]+)d?,\s*([-\d.eE+]+)d?\]/i.exec(pos);
      if (m && Math.abs(Number(m[1]) - px) < 0.01 && Math.abs(Number(m[2]) - py - 0.5) < 0.01
        && Math.abs(Number(m[3]) - pz) < 0.01) { acked = true; break; }
      await sleep(50);
    }
  }
  if (!acked) return 'error: bot teleport never acknowledged by server';
  // Aim from the eye at the clicked top face with a real rotation packet
  // (serverbound id 32, the same packet the soak client aims with): after
  // the proof move above, teleport facing alone no longer describes the
  // bot's eye-to-target line.
  const eyeY = ep.bot.pos.y + 1.62;
  const dx = x + 0.5 - ep.bot.pos.x, dy = y + 1 - eyeY, dz = z + 0.5 - ep.bot.pos.z;
  const yaw = Math.atan2(-dx, dz) * 180 / Math.PI;
  const pitch = -Math.atan2(dy, Math.hypot(dx, dz)) * 180 / Math.PI;
  ep.bot.rotate(yaw, pitch, false);
  ep.bot.placeBlock(x, y, z);
  for (;;) {
    const result = await ep.rc.cmd(probe);
    if (result === 'Test passed. Count: 1') return result;
    if (Date.now() >= deadline || !result.startsWith('Test failed')) return `error: crystal placement: ${result}`;
    await sleep(25);
  }
}

// Fence a single main-hand use by sequence, never by retrying the click.
// Scenarios must assert its outcome independently of the acknowledgement.
async function useMainHand(ep, target) {
  const bot = ep.bot;
  if (!nativeClient || !bot) throw new Error('item use requires a connected 26.4 client');
  const reply = await ep.rc.cmd(`data get entity ${ep.botName} Pos`);
  const pos = /\[([-\d.eE+]+)d?,\s*([-\d.eE+]+)d?,\s*([-\d.eE+]+)d?\]/i.exec(reply);
  if (!pos) throw new Error(`${ep.label}: missing bot position: ${reply}`);
  const deadline = Date.now() + 5000;
  while (Math.hypot(bot.pos.x - pos[1], bot.pos.y - pos[2], bot.pos.z - pos[3]) > 0.01) {
    if (bot.closed || Date.now() >= deadline) throw new Error(`${ep.label}: bot missed teleport`);
    await sleep(10);
  }
  const seq = bot.actionSeq;
  if (target) {
    const [x, y, z] = target;
    const dx = x + 0.5 - bot.pos.x, dy = y + 1 - bot.pos.y - 1.62, dz = z + 0.5 - bot.pos.z;
    bot.rotate(Math.atan2(-dx, dz) * 180 / Math.PI, -Math.atan2(dy, Math.hypot(dx, dz)) * 180 / Math.PI);
    bot.placeBlock(x, y, z);
  } else {
    bot.useItem();
  }
  while (bot.ackedActionSeq < seq) {
    if (bot.closed || Date.now() >= deadline) throw new Error(`${ep.label}: no ack for item sequence ${seq}`);
    await sleep(10);
  }
  return 'acknowledged';
}

async function act(ep, command) {
  const top = /^@use_top (-?\d+) (-?\d+) (-?\d+)$/.exec(command);
  if (top) return useMainHand(ep, top.slice(1).map(Number));
  if (command === '@use_item') return useMainHand(ep);
  const crystal = /^@place_end_crystal (-?\d+) (-?\d+) (-?\d+)$/.exec(command);
  if (crystal) return placeCrystal(ep, ...crystal.slice(1).map(Number));
  if (command === '@rejoin') {
    if (ep.bot || !ep.botName) throw new Error('rejoin requires a logged-out client');
    ep.bot = await join(ep);
    return 'rejoined';
  }
  if (command !== '@relog' && command !== '@logout') return ep.rc.cmd(command);
  if (!ep.bot) throw new Error(`${command} requires a connected client`);
  nativeClient ? ep.bot.close() : ep.bot.end();
  const deadline = Date.now() + 10000;
  while ((await ep.rc.cmd('list')).includes(ep.botName)) {
    if (Date.now() > deadline) throw new Error(`${ep.label}: player never logged out`);
    await sleep(50);
  }
  ep.bot = null;
  if (command === '@logout') return 'logged out';
  return act(ep, '@rejoin');
}

// Compound keys have no order. Keep quoted text, numeric types and list
// order intact; commas and braces embedded in strings are not delimiters.
function canonicalData(reply) {
  const match = / has the following (?:entity|block) data: (.*)$/s.exec(reply);
  if (!match) return reply;
  const text = match[1];
  let at = 0;
  function value(close = '') {
    const parts = [];
    let item = '';
    while (at < text.length) {
      const c = text[at++];
      if (c === close) {
        if (item) parts.push(item);
        if (close === '}') parts.sort();
        return parts.join(',') + close;
      }
      if (c === ']' || c === '}') throw new Error(`unbalanced SNBT in ${text}`);
      if (c === '"' || c === "'") {
        const start = at - 1;
        while (at < text.length && text[at] !== c) {
          if (text[at] === '\\') at++;
          at++;
        }
        if (at >= text.length) throw new Error(`unterminated SNBT string in ${text}`);
        item += text.slice(start, ++at);
      } else if (c === '[' || c === '{') {
        item += c + value(c === '[' ? ']' : '}');
      } else if (c === ',') {
        parts.push(item);
        item = '';
      } else if (!/\s/.test(c)) {
        item += c;
      }
    }
    if (close) throw new Error(`truncated SNBT in ${text}`);
    return item;
  }
  return value();
}

function observation(row, expect) {
  if (rejected(row.oracle) || !new RegExp(expect, 'i').test(row.oracle)) {
    throw new Error(`invalid reference at tick ${row.tick}: ${row.field} => ${row.oracle}, expected /${expect}/i`);
  }
  return row.ours === row.oracle || (row.field.includes('data get ') &&
    canonicalData(row.ours) === canonicalData(row.oracle));
}

async function runCheckpoints(scn, endpoints, result) {
  const schedule = new Set([scn.ticks]);
  for (const a of scn.actions) if (a.tick <= scn.ticks) schedule.add(a.tick - 1);
  for (const c of scn.checks) if (c.tick <= scn.ticks) schedule.add(c.tick);
  for (const tick of [...schedule].sort((a, b) => a - b)) {
    const delta = tick - result.ticksCompared;
    if (delta) await Promise.all(endpoints.map(ep => stepAndWait(ep, delta)));
    result.ticksCompared = tick;
    for (const ep of endpoints) {
      if (ep.bot?.closed || ep.bot?.errors?.length) throw new Error(`${ep.label}: bot lost or decode error: ${ep.bot.errors}`);
    }
    for (const check of scn.checks) {
      if (check.tick !== tick) continue;
      const [ours, oracle] = await Promise.all(endpoints.map(ep => ep.rc.cmd(check.command)));
      const row = { tick, field: check.command, ours, oracle };
      result.trace.push(row);
      if (!observation(row, check.expect)) {
        result.divergence = row;
        return;
      }
    }
    for (const action of scn.actions) {
      if (action.tick !== tick + 1 || tick === scn.ticks) continue;
      for (const command of action.commands) {
        const [ours, oracle] = await Promise.all(endpoints.map(ep => act(ep, command)));
        const row = { tick: tick + 1, field: command, ours, oracle };
        result.trace.push(row);
        if (rejected(oracle)) throw new Error(`invalid reference action: ${command}: ${oracle}`);
        if (rejected(ours)) {
          result.divergence = row;
          return;
        }
      }
    }
  }
  if (!result.trace.length) throw new Error('no observations in requested interval');
}

// Run one scenario. Returns the result object (also written to OUT_DIR).
async function runScenario(name, ours, oracle, opts = {}) {
  const scn = loadScenario(name, opts.scenarioDir || SCENARIO_DIR, opts.seed, opts.ticks);
  const endpoint = (ep) => `${ep.host}:${ep.rconPort}:env@${ep.gamePort}`;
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
  const endpoints = [ours, oracle];
  const [oursSetup, oracleSetup] = await Promise.all(endpoints.map(ep => prepare(ep, scn)));
  const setupReplies = { ours: oursSetup, oracle: oracleSetup };
  if (!scn.fields.length) {
    result.setupReplies = setupReplies;
    try {
      for (let i = 0; i < scn.setup.length; i++) {
        const field = scn.setup[i], ours = oursSetup[i], oracle = oracleSetup[i];
        if (rejected(oracle)) throw new Error(`invalid reference setup: ${field}: ${oracle}`);
        if (rejected(ours)) {
          result.divergence = { tick: 0, field, ours, oracle };
          return finish(result);
        }
      }
      await runCheckpoints(scn, endpoints, result);
    } catch (e) {
      // Return the intact failed trace. Throwing here made the outer
      // handler overwrite both endpoints' evidence with just the message.
      result.error = e.message;
      return finish(result);
    }
    return finish(result);
  }
  for (const ep of endpoints) {
    const bad = setupReplies[ep.label].findIndex(rejected);
    if (bad >= 0) throw new Error(`${ep.label}: ${scn.setup[bad]}: ${setupReplies[ep.label][bad]}`);
  }
  for (const ep of [ours, oracle]) {
    const probe = await readField(ep, scn.tag, scn.fields[0]);
    if (/No entity was found/.test(probe.text)) {
      throw new Error(`${ep.label}: setup did not create an entity tagged ${scn.tag}`);
    }
  }
  result.setupReplies = setupReplies;

  for (let tick = 1; tick <= scn.ticks; tick++) {
    await Promise.all(endpoints.map(ep => stepAndWait(ep)));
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
  result.status = result.error ? 'error' : result.divergence ? 'diverged' : 'identical';
  fs.mkdirSync(OUT_DIR, { recursive: true });
  const file = path.join(OUT_DIR, `${result.scenario}.json`);
  fs.writeFileSync(file, JSON.stringify(result, null, 2) + '\n');
  if (result.error) return result;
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
  const data = s => canonicalData('Farmer has the following entity data: ' + s);
  assert.strictEqual(data('{a:[{x:1, z:"a, b"}], b:2}'), data('{b:2,a:[{z:"a, b",x:1}]}'));
  assert.notStrictEqual(data('{a:[1, 2]}'), data('{a:[2, 1]}'));
  assert.notStrictEqual(data('{a:1b}'), data('{a:1}'));
  assert.throws(() => data('{a:[1,2]'), /truncated/);
  // Seed substitution + ticks override on a scratch scenario.
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lockstep-selftest-'));
  try {
    fs.writeFileSync(path.join(dir, 'seeded.json'), JSON.stringify({
      setup: ['summon minecraft:tnt 0 200 0 {Tags:["ls"],CustomSeed:{seed}}', 'say {SEED}'],
      tag: 'ls', ticks: 40, fields: ['Pos'],
    }));
    const large = '2522576629182123256';
    const opts = parseArgs(['--ours', 'a', '--oracle', 'b', '--seed', large, 'seeded']);
    const replay = loadScenario('seeded', dir, opts.seed);
    assert.strictEqual(replay.setup[1], `say ${large}`);
    assert.strictEqual(JSON.parse(JSON.stringify(replay)).seed, large);
    const seeded = loadScenario('seeded', dir, 424242, 7);
    assert.strictEqual(seeded.seed, 424242);
    assert.strictEqual(seeded.ticks, 7);
    assert.ok(seeded.setup[0].includes('CustomSeed:424242'), seeded.setup[0]);
    assert.ok(seeded.setup[1] === 'say 424242', seeded.setup[1]);
    assert.throws(() => loadScenario('seeded', dir, null, null), /\{seed\}/);
    assert.throws(() => loadScenario('seeded', dir, 1, 0), /--ticks/);
    const unseeded = loadScenario('seeded', dir, 5, null);
    assert.strictEqual(unseeded.ticks, 40);
    const row = { tick: 500, field: 'execute if block 1 2 3 air', ours: 'Test failed', oracle: 'Test passed' };
    assert.strictEqual(observation(row, '^Test passed'), false);
    assert.throws(() => observation({ ...row, oracle: 'Test failed' }, '^Test passed'), /invalid reference/);
    const smp = listScenarios().filter(name => name.startsWith('smp_'));
    for (const name of smp) {
      const scenario = loadScenario(name, SCENARIO_DIR, 1);
      // Targeted reproductions end at the last relevant checkpoint.
      // Keep the 500-tick minimum for the long contraption fixtures.
      assert.ok(scenario.ticks >= (name.startsWith('smp_probe_') ? 1 : 500) && scenario.ticks <= 2000, name);
      assert.ok(scenario.setup.length && !scenario.fields.length && scenario.checks.length, name);
    }
    const sustained = smp.filter(name => !name.startsWith('smp_probe_'));
    assert.ok(sustained.length >= 15 && sustained.length <= 20, `expected 15-20 sustained SMP scenarios; found ${sustained.length}`);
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
  let diverged = 0;
  let errored = 0;
  try {
    await connectEndpoint(ours, opts.keepalive);
    await connectEndpoint(oracle, opts.keepalive);
    for (const name of names) {
      let r;
      try {
        r = await runScenario(name, ours, oracle, opts);
      } catch (e) {
        r = finish({ scenario: name, error: e.message });
      }
      if (r.error) {
        errored++;
        console.log(`ERROR   ${name}: ${r.error}`);
      } else if (r.divergence) {
        diverged++;
      }
      await Promise.all([ours, oracle].map(ep => resetScenario(ep, ep.tag || 'ls')));
    }
  } finally {
    for (const ep of [ours, oracle]) {
      try { if (ep.rc) await ep.rc.cmd('tick unfreeze'); } catch (_) { /* best effort */ }
    }
    disconnectClients([ours, oracle]);
  }
  console.log(`lockstep: ${names.length - diverged - errored} identical, ${diverged} diverged, ${errored} errored`);
  process.exit(errored ? 2 : diverged ? 1 : 0);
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
