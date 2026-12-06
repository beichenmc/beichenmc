// mob_ai_diff.js — mob AI reach/first-hit diff: beichenmc vs the vanilla
// oracle.
//
// The acceptance instrument for the ported mob AI. Per trial, on ONE server:
// a stationary bot stands at the centre of the standard test platform facing
// +X; a mob is summoned 8 blocks east (same y/z) and the script measures what
// the CLIENT observes (1 tick = 50 ms, `--trials` trials per server):
//
//   zombie — `summon minecraft:zombie 8.5 201 0.5`:
//     (a) ticks from the summon until the zombie's horizontal distance to the
//         bot first drops below 1.6 blocks (poll `bot.entities` every 50 ms).
//         Vanilla MeleeAttackGoal stops navigating once
//         `Mob.isWithinMeleeAttackRange` (Mob; `DEFAULT_ATTACK_REACH`
//         at Mob = sqrt(2.04) - 0.6, so the boxes meet at ≈ 1.43
//         blocks between centres) — the 1.6 threshold is crossed on the
//         approach, so a port whose zombie stops short or never closes is
//         caught.
//     (b) the bot's first health drop: amount + tick. Primary source is the
//         client's `update_health` (`bot.health`, tick-accurate); the
//         harness's authoritative `serverHealth` (RCON `data get entity
//         <name> Health`) is used as a slow poll fallback and as the
//         authoritative amount cross-check.
//     The zombie is then removed — RCON `damage @e[type=...,limit=1] 1000`
//     on servers with vanilla entity selectors, else the bot's diamond-sword
//     melee, else a stone bury — and the trial waits for the client to see
//     the removal (`entity_destroy`), so no mob leaks into the next phase.
//
// Tick clock: events are timed on the client's `update_time` game age
// (`bot.time.age`; `ServerLevel.tickTime` -> `setGameTime`, ServerLevel:
// 462 — `advance_time false` freezes the daylight clock, NOT the game age), so
// a trial counts GAME ticks and is immune to TPS dips on a shared host (a raw
// wall-clock 50 ms loop inflated a trial to 118 "ticks" under load where game
// ticks stayed comparable). Wall-derived counts are kept per row as `*_wall`
// diagnostics plus the phase's `tps_est`; they are the fallback when the
// server never sends `update_time`.
//
//   skeleton — `summon minecraft:skeleton 8.5 201 0.5`:
//     (a) tick of the first arrow the client sees (`entitySpawn`, name
//         'arrow' — the same signal projectiles.js uses)
//     (b) the first health drop (the arrow hit), same source rules.
//
// World prep per trial: night is frozen (`gamerule advance_time false` +
// `time set 18000`; the brief's `do_daylight_cycle` no longer exists in 26.1 —
// `GameRules` registers ADVANCE_TIME as `advance_time`, the rename
// spawn_diff.js documents) so no sun burn can interfere on the sky-exposed
// platform, `difficulty normal`, and `gamerule mob_drops false`
// (`GameRules`) so loot entities cannot clutter the arena.
// `gamerule spawn_mobs false` (`GameRules`) keeps ambient hostiles
// out; leftovers of the measured kinds within 23 blocks of the platform are
// swept before each summon (oracle `/kill` selectors; silently skipped where
// selectors are unsupported — beichenmc's RCON targets players only).
//
// Platform geometry: `lib/harness.js` `setupPlatform` fills the stone walking
// layer at block y=200, so entities stand at feet y=201 (same as mob_diff.js's
// ZOMBIE_POS). The brief's "200" is that block layer; a feet-y=200 summon
// would embed the mob inside the stone.
//
// Output: per-trial rows + per-server means, printed as JSON (and per-server
// result files, `results/mob_ai_diff-<role>-<host>-<port>.json`), then —
// when `--ours` is also measured — the oracle-vs-ours comparison:
//   zombie reach ticks      ours mean within ±20% of the oracle mean
//   zombie first-hit damage exact float match within 0.001
//   skeleton first-shot tick ours mean within ±20% of the oracle mean
//
// Usage:
//   node tools/bots/mob_ai_diff.js
//     --oracle host:port:rconPort:rconPass   (default 127.0.0.1:25590:25591:oracle)
//     --ours   host:port:rconPort:rconPass   (default 127.0.0.1:25630:25730:smoke)
//     [--trials N] [--name Bot]
//
// `--ours` is measured when given explicitly, or when the default endpoint is
// already listening (probed first — a down server is never contacted).
// Exit 0 = every check passed (oracle-only: every trial measured), 1 = a diff
// or an unmeasured trial, 2 = setup error (bad args, unreachable server,
// summon/spawn failure, …).

'use strict';
const fs = require('fs');
const path = require('path');
const net = require('net');
const H = require('./lib/harness');

// ---- CLI --------------------------------------------------------------------
const argv = process.argv.slice(2);

function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}

// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25630, rconPort: 25730, rconPass: 'smoke' };
let BOTNAME = 'BotMobAi';
let TRIALS = 5;
let OURS_GIVEN = false;

function usageText() {
  return `mob_ai_diff.js — mob AI reach/first-hit diff: beichenmc vs the vanilla oracle.

Per trial: a stationary bot on the standard platform, a mob summoned 8 blocks
east, and the client-side measurement of
  zombie   reach tick (first horizontal distance < 1.6) + first health drop,
  skeleton first arrow seen + first health drop,
then the mob is removed and the trial waits for despawn.

Usage:
  node tools/bots/mob_ai_diff.js
    --oracle host:port:rconPort:rconPass
    --ours   host:port:rconPort:rconPass
    [--trials N] [--name Bot]
Defaults: --oracle 127.0.0.1:25590:25591:oracle
          --ours   127.0.0.1:25630:25730:smoke  (measured only when listening)
Exit 0 = all checks passed, 1 = a diff/unmeasured trial, 2 = setup error.
JSON: per-trial rows + per-server means on stdout, and
      results/mob_ai_diff-<role>-<host>-<port>.json per measured server.`;
}

// Both usage paths exit immediately, so write synchronously: process.exit()
// can drop stdout that is still queued on a pipe.
function usage() {
  fs.writeSync(1, usageText() + '\n');
}

// A setup failure (bad args / unreachable server / spawn or summon failure)
// means the run never reached a comparable state: print the usage block and
// exit 2.
class SetupError extends Error {}
function failSetup(msg) {
  fs.writeSync(2, `SETUP-FAIL  ${msg}\n`);
  usage();
  process.exit(2);
}

// Leave a beat for stdout to flush on a piped run before the hard exit (the
// harness's pending RCON timers mean the process cannot drain on its own).
function exitSoon(code) {
  process.exitCode = code;
  setTimeout(() => process.exit(code), 250);
}

const unknown = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') { OURS = parseEndpoint(argv[++i], OURS); OURS_GIVEN = true; }
  else if (argv[i] === '--trials') TRIALS = +argv[++i];
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else if (argv[i] === '--help' || argv[i] === '-h') { usage(); process.exit(0); }
  else unknown.push(argv[i]);
}
if (unknown.length) failSetup(`unknown argument(s): ${unknown.join(' ')}`);
for (const [label, ep] of [['oracle', ORACLE], ['ours', OURS]]) {
  if (!ep.host || !Number.isFinite(ep.port) || !Number.isFinite(ep.rconPort) || !ep.rconPass) {
    failSetup(`bad --${label} endpoint (want host:port:rconPort:rconPass)`);
  }
}
if (!Number.isFinite(TRIALS) || TRIALS < 1) failSetup('bad --trials');
if (!BOTNAME) failSetup('bad --name');

// ---- scenario constants ------------------------------------------------------
const TICK_MS = 50;                    // 20 TPS
const PLATFORM_Y = 201;                // setupPlatform walking surface (stone layer at block y=200)
const BOT_POS = new H.Vec3(0.5, PLATFORM_Y, 0.5); // platform centre (block 0,0)
const MOB_POS = new H.Vec3(BOT_POS.x + 8.0, PLATFORM_Y, BOT_POS.z); // 8 blocks east of the bot
const REACH = 1.6;                     // blocks; vanilla melee stop is ≈ 1.43 (Mob/1317)
const EAST_YAW = -Math.PI / 2;         // mineflayer yaw facing +X (bench.js `faceTowards` convention)
const POLL_MS = 50;
const HEALTH_POLL_EVERY = 5;           // RCON health fallback: one poll per ~250 ms
const MOB_APPEAR_MS = 8000;
const ZOMBIE_WAIT_MS = 20000;          // reach (~2 s) + first hit (~1 s) with margin
const SKELETON_WAIT_MS = 30000;        // draw (20 t) + flight + eventual miss recovery
const DESPAWN_WAIT_MS = 5000;
const BURY_WAIT_MS = 6000;
const SWEEP_RADIUS = 23;               // covers the 31x31 platform from its centre
// Command-reply failure detector (vanilla + beichenmc error strings).
const ERR_RE = /unknown|error|failed|unable|invalid|incorrect|no entity|no player|not found|exception|can't|cannot/i;

const okReply = (r) => !ERR_RE.test(String(r));
const tickOf = (at, anchor) => Math.max(0, Math.round((at - anchor) / TICK_MS));

// ---- game-tick clock ----------------------------------------------------------
// Wall timestamps are converted to server game ticks with the client's
// `update_time` age samples (`bot.time.age`, one packet per ~20 ticks). The
// latest observed tick rate (clamped to a plausible [5, 20] TPS) scales the
// wall interval since the last packet, so a TPS dip cannot inflate the count
// while the server still ticks at a steady rate between packets. Returns null
// (-> wall fallback) when no time packet was seen.
function startClock(bot) {
  const samples = []; // { wall, age }
  const record = () => {
    const age = bot.time && bot.time.age;
    if (typeof age !== 'number') return;
    const wall = Date.now();
    const last = samples[samples.length - 1];
    if (last && last.wall === wall && last.age === age) return;
    samples.push({ wall, age });
  };
  bot.on('time', record);
  record();
  const rateNow = () => {
    for (let i = samples.length - 1; i > 0; i--) {
      const dt = (samples[i].wall - samples[i - 1].wall) / 1000;
      if (dt > 0.05) {
        const r = (samples[i].age - samples[i - 1].age) / dt;
        if (Number.isFinite(r)) return Math.min(20, Math.max(5, r));
      }
    }
    return 20;
  };
  return {
    // game ticks between two wall timestamps, or null without any samples
    ticksBetween: (t0, t1) => {
      if (!samples.length) return null;
      return Math.max(0, Math.round(rateNow() * ((t1 - t0) / 1000)));
    },
    tpsEst: () => (samples.length < 2 ? null
      : +((samples[samples.length - 1].age - samples[0].age)
        / ((samples[samples.length - 1].wall - samples[0].wall) / 1000)).toFixed(2)),
    samples: () => samples.length,
    stop: () => { bot.off('time', record); },
  };
}

// ---- RCON helpers -------------------------------------------------------------
// A diff needs both servers answering: a missing RCON port is a setup error —
// probe it up front so "no servers up" fails in ms, not on the first 15 s
// RCON timeout. Returns null when reachable, else the reason.
function preflight(ep) {
  return new Promise((resolve) => {
    const sock = net.connect(ep.rconPort, ep.host);
    const done = (ok, why) => { try { sock.destroy(); } catch (_) {} resolve(ok ? null : `${ep.host}:${ep.rconPort} (${why})`); };
    sock.setTimeout(2500);
    sock.once('connect', () => done(true));
    sock.once('timeout', () => done(false, 'timeout'));
    sock.once('error', (e) => done(false, (e && e.code) || (e && e.message) || 'error'));
  });
}

// Gamerule snapshot (shared-oracle etiquette): set during the run, put back at
// the end. Unparseable/unsupported rules are simply not restored.
async function captureRules(rc) {
  const out = {};
  for (const rule of ['advance_time', 'mob_drops', 'spawn_mobs']) {
    try {
      const m = /:\s*(true|false)\s*$/.exec(String(await rc.cmd(`gamerule ${rule}`)));
      if (m) out[rule] = m[1];
    } catch (_) { /* best-effort */ }
  }
  return out;
}
async function restoreRules(rc, rules) {
  for (const [rule, value] of Object.entries(rules || {})) {
    try { await rc.cmd(`gamerule ${rule} ${value}`); } catch (_) { /* best-effort */ }
  }
}

// Sweep leftovers of the kind about to be summoned within SWEEP_RADIUS of the
// platform centre (a previous phase may have failed to remove one, or another
// scenario left mobs on the shared arena). Returns the kill count, or null
// where entity selectors are unsupported (`/kill @e[..]` errors — beichenmc's
// RCON targets players only, so this is silently skipped there).
async function sweepKind(rc, kind) {
  let reply;
  try {
    reply = String(await rc.cmd(
      `kill @e[type=minecraft:${kind},x=${BOT_POS.x},y=${BOT_POS.y},z=${BOT_POS.z},distance=..${SWEEP_RADIUS}]`));
  } catch (_) { return null; }
  const n = /killed\s+(\d+)/i.exec(reply);
  if (n) return +n[1];
  if (/killed/i.test(reply)) return 1;            // "Killed Zombie" (single)
  if (/no entity was found/i.test(reply)) return 0;
  return null;                                     // selector unsupported / other error
}

// Authoritative heal before each phase. `effect give` reads the player by
// name; a fresh join is already at 20, so this only fires after a previous
// phase's damage. natural_health_regeneration is left alone: at full health
// regen cannot mask a drop, and the shared oracle is not mutated for it.
async function healToFull(bot, rc, name) {
  if (typeof bot.health === 'number' && bot.health >= 19.999) return true;
  const r = await rc.cmd(`effect give ${name} minecraft:instant_health 1 10`);
  if (!okReply(r)) return false;
  try {
    await H.waitFor(() => bot.health >= 19.999, { timeout: 5000, interval: 50, label: 'heal to full' });
    return true;
  } catch (_) { return false; }
}

async function waitGone(bot, mob, timeoutMs) {
  try {
    await H.waitFor(() => !bot.entities[mob.id], { timeout: timeoutMs, interval: 100, label: 'mob removal' });
    return true;
  } catch (_) { return false; }
}

// Remove one measured mob and wait for the client to see it gone.
// Order: vanilla RCON `damage` (oracle), then bot melee (beichenmc, where
// `/damage` cannot target mobs), then a stone bury as the last resort (traps
// the mob even if the port has no suffocation damage yet).
async function despawnMob(bot, rc, name, kind, mob) {
  if (!bot.entities[mob.id]) return { via: 'already-gone', gone: true };

  // Scoped to the mob's own last-known position: an unscoped `@e[type=..]`
  // has arbitrary iteration order (`limit=1`), so a stray mob elsewhere in a
  // loaded chunk could absorb the damage while ours survives.
  const p = (bot.entities[mob.id] || mob).position;
  const dmg = await rc.cmd(
    `damage @e[type=minecraft:${kind},x=${p.x.toFixed(2)},y=${p.y.toFixed(2)},z=${p.z.toFixed(2)},distance=..6,limit=1] 1000`);
  if (okReply(dmg) && await waitGone(bot, mob, DESPAWN_WAIT_MS)) {
    return { via: 'rcon-damage', gone: true, reply: String(dmg).slice(0, 120) };
  }

  // Bot melee: full-cooldown spacing (mob_diff.js HIT_GAP_MS) with a diamond
  // sword; only lands when the port's reach check accepts the swing.
  const haveSword = () => bot.inventory.items().find((i) => i.name === 'diamond_sword');
  if (!haveSword()) {
    await rc.cmd(`give ${name} minecraft:diamond_sword 1`);
    try { await H.waitFor(haveSword, { timeout: 5000, interval: 100, label: 'diamond_sword' }); } catch (_) {}
  }
  const sword = haveSword();
  if (sword) {
    try {
      bot.setQuickBarSlot(0);
      await bot.equip(sword, 'hand');
    } catch (_) { /* swinging without the sword still damages */ }
    for (let i = 0; i < 6 && bot.entities[mob.id]; i++) {
      const m = bot.entities[mob.id];
      if (!m) break;
      try { await bot.lookAt(m.position.offset(0, 1.0, 0), true); } catch (_) {}
      try { bot.attack(m); } catch (_) {}
      await H.sleep(700);
    }
    if (await waitGone(bot, mob, DESPAWN_WAIT_MS)) return { via: 'melee', gone: true };
  }

  // Bury: fill the mob's own blocks (feet .. head) with stone. If it dies the
  // box is cleared again so the arena keeps its shape for the next trial.
  const bp = (bot.entities[mob.id] || mob).position;
  const bx = Math.floor(bp.x), by = Math.floor(bp.y), bz = Math.floor(bp.z);
  const box = `${bx - 1} ${by} ${bz - 1} ${bx + 1} ${by + 2} ${bz + 1}`;
  const fill = await rc.cmd(`fill ${box} minecraft:stone`);
  if (!okReply(fill)) return { via: null, gone: !bot.entities[mob.id] };
  if (await waitGone(bot, mob, BURY_WAIT_MS)) {
    await rc.cmd(`fill ${box} minecraft:air`);
    return { via: 'stone-bury', gone: true };
  }
  return { via: 'stone-bury', gone: false };
}

// ---- one summon-measure-dispose phase ----------------------------------------
// Returns the row fragment for one mob kind. Throws only when the trial never
// reached a comparable state (summon failed / mob never appeared).
async function runPhase(bot, rc, name, kind) {
  const row = {
    kind,
    summon: [MOB_POS.x, MOB_POS.y, MOB_POS.z],
    healed: await healToFull(bot, rc, name),
    swept: await sweepKind(rc, kind),
    // Stale arrows from the previous phase would otherwise count as "the
    // first arrow of this phase" (a joining bot re-tracks them) and can land
    // extra health drops during the zombie phase — sweep them too.
    swept_arrows: await sweepKind(rc, 'arrow'),
    reach_ticks: null,
    reach_ticks_wall: null,
    first_arrow_ticks: null,
    first_arrow_ticks_wall: null,
    first_hit: null,
    despawn: null,
  };
  const clock = startClock(bot); // game ticks between wall timestamps (TPS-dip proof)
  const toTicks = (at, ref) => {
    const g = clock.ticksBetween(ref, at);
    return g === null ? tickOf(at, ref) : g;
  };
  const baselineClient = typeof bot.health === 'number' ? bot.health : null;
  const baselineServer = await H.serverHealth(rc, name); // authoritative baseline (harness helper)

  // Packet-accurate capture: health changes and arrow spawns arrive as
  // clientbound packets; polling alone would smear the tick by the poll rate.
  const ev = { drop: null, arrow: null, gone: null };
  let mob = null;
  let lastHealth = baselineClient;
  const onHealth = () => {
    const h = bot.health;
    if (typeof h !== 'number') return;
    if (!ev.drop && lastHealth !== null && h < lastHealth - 1e-9) {
      ev.drop = { at: Date.now(), prev: lastHealth, health: h, src: 'client' };
    }
    lastHealth = h;
  };
  const onSpawn = (e) => {
    if (kind === 'skeleton' && !ev.arrow && e && e.name === 'arrow') ev.arrow = { at: Date.now() };
  };
  const onGone = (e) => {
    if (mob && e && e.id === mob.id && !ev.gone) ev.gone = { at: Date.now() };
  };
  bot.on('health', onHealth);
  bot.on('entitySpawn', onSpawn);
  bot.on('entityGone', onGone);

  try {
    // --- summon; t.summon is stamped before the command goes out so every
    // packet that follows belongs to this mob.
    const t = { summon: Date.now() };
    const seen = new Set(Object.values(bot.entities).map((e) => e.id));
    const reply = await rc.cmd(`summon minecraft:${kind} ${MOB_POS.x} ${MOB_POS.y} ${MOB_POS.z}`);
    if (!okReply(reply) && !/summoned/i.test(String(reply))) {
      throw new Error(`/summon ${kind} failed: ${String(reply).trim()}`);
    }
    mob = await H.waitFor(
      () => Object.values(bot.entities).find((e) => e.name === kind && !seen.has(e.id)
        && Math.hypot(e.position.x - MOB_POS.x, e.position.z - MOB_POS.z) < 3),
      { timeout: MOB_APPEAR_MS, interval: 50, label: `summoned ${kind} entity` });
    row.entity_id = mob.id;

    // --- wait for the metrics, polling `bot.entities` each tick
    const deadline = t.summon + (kind === 'zombie' ? ZOMBIE_WAIT_MS : SKELETON_WAIT_MS);
    let rconPrev = baselineServer;
    let polls = 0;
    let reachAt = null;
    while (Date.now() < deadline) {
      polls++;
      const m = bot.entities[mob.id];
      const me = bot.entity;
      if (m && me && reachAt === null) {
        const d = Math.hypot(m.position.x - me.position.x, m.position.z - me.position.z);
        if (d < REACH) reachAt = Date.now();
      }
      // RCON health fallback: only needed when the client never sent a drop.
      if (polls % HEALTH_POLL_EVERY === 0 && !ev.drop) {
        const h = await H.serverHealth(rc, name);
        if (h !== null) {
          if (rconPrev !== null && h < rconPrev - 1e-9) {
            ev.drop = { at: Date.now(), prev: rconPrev, health: h, src: 'rcon' };
          }
          rconPrev = h;
        }
      }
      const have = kind === 'zombie' ? (reachAt !== null && ev.drop) : (ev.arrow && ev.drop);
      if (have) break;
      if (ev.gone) break; // removed early — record what was observed
      await H.sleep(POLL_MS);
    }
    if (reachAt !== null) {
      row.reach_ticks = toTicks(reachAt, t.summon);
      row.reach_ticks_wall = tickOf(reachAt, t.summon);
    }
    if (ev.arrow) {
      row.first_arrow_ticks = toTicks(ev.arrow.at, t.summon);
      row.first_arrow_ticks_wall = tickOf(ev.arrow.at, t.summon);
    }

    // --- first health drop: amount + tick, client tick / authoritative amount
    if (ev.drop) {
      const amountClient = ev.drop.src === 'client' ? +(ev.drop.prev - ev.drop.health).toFixed(3) : null;
      const after = await H.serverHealth(rc, name);
      const amountServer = baselineServer !== null && after !== null ? +(baselineServer - after).toFixed(3) : null;
      row.first_hit = {
        tick: toTicks(ev.drop.at, t.summon),
        tick_wall: tickOf(ev.drop.at, t.summon),
        amount: amountServer !== null ? amountServer : amountClient,
        source: amountServer !== null ? 'rcon' : 'client',
        amount_client: amountClient,
        amount_rcon: amountServer,
        health_before: baselineServer !== null ? baselineServer : baselineClient,
        health_after: after !== null ? after : ev.drop.health,
      };
    }

    row.clock = {
      source: clock.samples() > 0 ? 'age' : 'wall',
      samples: clock.samples(),
      tps_est: clock.tpsEst(),
      tick_ms: TICK_MS,
    };

    // --- remove it and wait for the client to see it gone
    row.despawn = await despawnMob(bot, rc, name, kind, mob);
    return row;
  } finally {
    bot.off('health', onHealth);
    bot.off('entitySpawn', onSpawn);
    bot.off('entityGone', onGone);
    clock.stop();
  }
}

// ---- one trial ----------------------------------------------------------------
// Join a fresh bot (full health), build the platform, freeze midnight, then
// run the zombie phase, re-centre (knockback moved the bot) and run the
// skeleton phase.
async function trial(ep, index) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const name = BOTNAME;

  // World prep before the join so no ambient hostile can spawn onto the arena.
  await rc.cmds([
    'gamerule advance_time false', // GameRules (doDaylightCycle is gone in 26.1)
    'gamerule mob_drops false',    // GameRules
    'gamerule spawn_mobs false',   // GameRules
    'difficulty normal',
    'time set 18000',              // midnight: the platform is sky-exposed
    'weather clear'
  ]);

  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  try {
    await H.waitFor(() => bot.entity, { timeout: 20000, interval: 100, label: 'bot entity' });
    await H.setupPlatform(rc, [name]); // also difficulty normal/weather clear/time set 6000
    await rc.cmd('gamerule advance_time false');
    await rc.cmd('gamerule mob_drops false');
    await rc.cmd('time set 18000');
    const centre = async (label) => {
      await rc.cmd(`tp ${name} ${BOT_POS.x} ${BOT_POS.y} ${BOT_POS.z}`);
      await H.waitFor(() => bot.entity.position.distanceTo(BOT_POS) < 1.5,
        { timeout: 8000, interval: 50, label });
      await bot.look(EAST_YAW, 0, true); // face +X, the summon direction
    };
    await centre('bot at platform centre');
    await H.sleep(800); // settle: chunk + metadata sync

    const zombie = await runPhase(bot, rc, name, 'zombie');
    await centre('bot re-centred'); // the zombie's knockback moved it
    await H.sleep(500);
    const skeleton = await runPhase(bot, rc, name, 'skeleton');
    return { trial: index, zombie, skeleton };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

// ---- per-server run -------------------------------------------------------------
function statOf(rows, pick) {
  const vals = rows.map(pick).filter((v) => v !== null && v !== undefined && Number.isFinite(v));
  if (!vals.length) return null;
  return {
    n: vals.length,
    mean: +(vals.reduce((a, b) => a + b, 0) / vals.length).toFixed(3),
    values: vals,
  };
}

function meansOf(rows) {
  return {
    zombie_reach_ticks: statOf(rows, (r) => r.zombie && r.zombie.reach_ticks),
    zombie_first_hit_tick: statOf(rows, (r) => r.zombie && r.zombie.first_hit && r.zombie.first_hit.tick),
    zombie_first_hit_damage: statOf(rows, (r) => r.zombie && r.zombie.first_hit && r.zombie.first_hit.amount),
    skeleton_first_arrow_ticks: statOf(rows, (r) => r.skeleton && r.skeleton.first_arrow_ticks),
    skeleton_first_hit_tick: statOf(rows, (r) => r.skeleton && r.skeleton.first_hit && r.skeleton.first_hit.tick),
    skeleton_first_hit_damage: statOf(rows, (r) => r.skeleton && r.skeleton.first_hit && r.skeleton.first_hit.amount),
  };
}

function fmtHit(h) {
  return h ? `+${h.amount}@${h.tick}t` : '-';
}
function fmtPhase(row, kind) {
  const p = row[kind];
  if (!p) return `${kind}=ERROR`;
  const reach = kind === 'zombie' ? `reach=${p.reach_ticks === null ? '-' : p.reach_ticks + 't'}` : `arrow=${p.first_arrow_ticks === null ? '-' : p.first_arrow_ticks + 't'}`;
  const desp = p.despawn ? (p.despawn.gone ? p.despawn.via : `NOT-GONE(${p.despawn.via || '?'})`) : '-';
  return `${kind} ${reach} hit=${fmtHit(p.first_hit)} despawn=${desp}`;
}
function fmtMeans(m) {
  const v = (s) => (s ? String(s.mean) : '-');
  return `zombie reach ${v(m.zombie_reach_ticks)}t hit ${v(m.zombie_first_hit_damage)} ${m.zombie_first_hit_tick ? '@' + m.zombie_first_hit_tick.mean + 't' : ''}` +
    ` | skeleton arrow ${v(m.skeleton_first_arrow_ticks)}t hit ${v(m.skeleton_first_hit_damage)} ${m.skeleton_first_hit_tick ? '@' + m.skeleton_first_hit_tick.mean + 't' : ''}`;
}

async function runServer(role, ep, trials) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const rules = await captureRules(rc);
  const t0 = Date.now();
  const rows = [];
  try {
    for (let i = 1; i <= trials; i++) {
      let row;
      try {
        row = await trial(ep, i);
      } catch (e) {
        throw new SetupError(`${role} trial ${i}: ${(e && e.message) || e}`);
      }
      rows.push(row);
      console.log(`  ${role} trial ${i}/${trials}: ${fmtPhase(row, 'zombie')} | ${fmtPhase(row, 'skeleton')}`);
    }
  } finally {
    await restoreRules(rc, rules); // put the shared oracle's gamerules back
  }
  const means = meansOf(rows);
  const server = {
    role,
    endpoint: `${ep.host}:${ep.port}`,
    rcon: `${ep.host}:${ep.rconPort}`,
    ms: Date.now() - t0,
    rows,
    means,
  };
  // Per-server JSON result file: `results/<scenario>-<role>-<host>-<port>.json`
  // (the README's `results/<scenario>-<host>-<port>.json` naming, with the
  // role added so an oracle-vs-oracle run cannot clobber itself).
  const dir = path.join(__dirname, 'results');
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, `mob_ai_diff-${role}-${ep.host}-${ep.port}.json`);
  fs.writeFileSync(file, JSON.stringify(server, null, 2));
  server.result_file = file;
  console.log(`  ${role} means: ${fmtMeans(means)}`);
  console.log(`  ${role} result: ${file}`);
  return server;
}

// ---- comparison -----------------------------------------------------------------
// ±pct% of the oracle mean (the oracle's row IS the expected value).
function pctCheck(name, o, u, pct) {
  const om = o === null || o === undefined ? null : o.mean;
  const um = u === null || u === undefined ? null : u.mean;
  const ok = om !== null && um !== null && om > 0 && Math.abs(um - om) <= (pct / 100) * om;
  return {
    name, pass: ok,
    oracle: om, ours: um,
    tol_pct: pct,
    detail: om === null || um === null
      ? `no measurement (oracle ${om === null ? '-' : om} vs ours ${um === null ? '-' : um})`
      : `ours mean ${um} vs oracle mean ${om} (±${pct}%)`,
  };
}
function floatCheck(name, o, u, tol) {
  const om = o === null || o === undefined ? null : o.mean;
  const um = u === null || u === undefined ? null : u.mean;
  const ok = om !== null && um !== null && Math.abs(um - om) <= tol;
  return {
    name, pass: ok,
    oracle: om, ours: um,
    tol,
    detail: om === null || um === null
      ? `no measurement (oracle ${om === null ? '-' : om} vs ours ${um === null ? '-' : um})`
      : `ours ${um} vs oracle ${om} (tol ${tol})`,
  };
}

// A trial is "complete" when both phases produced their judged metrics and
// both mobs really left the client's view.
function completenessOf(server) {
  const issues = [];
  for (const row of server.rows) {
    const tags = [];
    for (const kind of ['zombie', 'skeleton']) {
      const p = row[kind];
      if (!p) { tags.push(`${kind} missing`); continue; }
      if (kind === 'zombie' && p.reach_ticks === null) tags.push('zombie reach unmeasured');
      if (kind === 'skeleton' && p.first_arrow_ticks === null) tags.push('skeleton arrow unseen');
      if (!p.first_hit) tags.push(`${kind} no health drop`);
      if (p.despawn && p.despawn.gone === false) tags.push(`${kind} not despawned`);
    }
    if (tags.length) issues.push(`trial ${row.trial}: ${tags.join(', ')}`);
  }
  return {
    name: `${server.role}_trials_complete`,
    pass: issues.length === 0,
    detail: issues.length ? issues.join('; ') : `all ${server.rows.length} trial(s) measured`,
  };
}

// Harness gates: the same evidence the suite's finish() fails on (a decode
// error drops packets silently, out-of-range chunks are dropped by real
// clients, chat gaps kick them) — any of these makes the comparison
// unreliable.
function gateChecks() {
  const checks = [];
  const dec = H.decodeSummary();
  if (dec.count > 0) checks.push({ name: 'client_decode_errors', pass: false, detail: JSON.stringify(dec.byPacket) });
  if (H.getChunkViolations().length > 0) {
    checks.push({ name: 'client_chunk_range', pass: false, detail: JSON.stringify(H.chunkSummary()) });
  }
  if (H.getChatGaps().length > 0) {
    checks.push({ name: 'client_chat_index_gaps', pass: false, detail: JSON.stringify({ count: H.getChatGaps().length }) });
  }
  return checks;
}

// ---- main ---------------------------------------------------------------------
async function main() {
  // `--ours` is measured when given explicitly, or when the default endpoint
  // is already listening. Never dial the default blindly.
  let includeOurs = OURS_GIVEN;
  if (!OURS_GIVEN) {
    const why = await preflight(OURS);
    if (why) console.log(`mob_ai_diff: ours skipped — ${OURS.host}:${OURS.rconPort} not reachable (${why})`);
    else { includeOurs = true; console.log(`mob_ai_diff: ours default ${OURS.host}:${OURS.port} is listening`); }
  }

  const targets = [['oracle', ORACLE]];
  if (includeOurs) targets.push(['ours', OURS]);
  for (const [label, ep] of targets) {
    const why = await preflight(ep);
    if (why) throw new SetupError(`${label} rcon unreachable: ${why}`);
  }

  // Backstop: every phase has its own timeout; this catches a wedge anywhere else.
  setTimeout(() => { console.error('SETUP-FAIL  global timeout'); process.exit(2); },
    (2 * targets.length * TRIALS + 4) * 70 * 1000).unref();

  console.log(`mob_ai_diff: ${TRIALS} trial(s), bot ${BOTNAME}, ` +
    `summon ${MOB_POS.x} ${MOB_POS.y} ${MOB_POS.z} vs bot ${BOT_POS.x} ${BOT_POS.y} ${BOT_POS.z}`);
  const servers = [];
  for (const [role, ep] of targets) {
    console.log(`--- ${role} ${ep.host}:${ep.port} (rcon ${ep.rconPort}) ---`);
    const s = await runServer(role, ep, TRIALS);
    servers.push(s);
  }

  const oracle = servers.find((s) => s.role === 'oracle');
  const ours = servers.find((s) => s.role === 'ours');

  const checks = [];
  checks.push(completenessOf(oracle));
  let compared = false;
  if (ours) {
    checks.push(completenessOf(ours));
    // The judged metrics: the oracle's mean IS the expected value.
    checks.push(pctCheck('zombie_reach_ticks',
      oracle.means.zombie_reach_ticks, ours.means.zombie_reach_ticks, 20));
    checks.push(floatCheck('zombie_first_hit_damage',
      oracle.means.zombie_first_hit_damage, ours.means.zombie_first_hit_damage, 0.001));
    checks.push(pctCheck('skeleton_first_arrow_ticks',
      oracle.means.skeleton_first_arrow_ticks, ours.means.skeleton_first_arrow_ticks, 20));
    compared = true;
  }
  checks.push(...gateChecks());

  const bad = checks.filter((c) => !c.pass);
  console.log('');
  for (const c of checks) {
    console.log(` ${c.pass ? 'PASS' : 'FAIL'}  ${c.name}  ${c.detail}`);
  }
  console.log(`\n${checks.length - bad.length}/${checks.length} checks passed` +
    (compared ? ' (ours vs oracle)' : ' (oracle only)'));

  const out = {
    scenario: 'mob_ai_diff',
    version: H.VERSION,
    timestamp: new Date().toISOString(),
    trials: TRIALS,
    bot: BOTNAME,
    geometry: {
      bot: [BOT_POS.x, BOT_POS.y, BOT_POS.z],
      summon: [MOB_POS.x, MOB_POS.y, MOB_POS.z],
      distance: +(MOB_POS.x - BOT_POS.x).toFixed(1),
      reach: REACH,
      tick_ms: TICK_MS,
      facing: '+X',
    },
    servers,
    compare: checks,
    pass: bad.length === 0,
  };
  console.log(JSON.stringify(out, null, 2));
  exitSoon(bad.length === 0 ? 0 : 1);
}

main().catch((e) => {
  if (e instanceof SetupError) return failSetup(e.message);
  return failSetup((e && e.stack) || String(e)); // unexpected crash: the run could not complete
});
