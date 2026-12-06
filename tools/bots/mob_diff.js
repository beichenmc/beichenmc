// mob_diff.js — mob (living entity) behaviour diff: beichenmc vs the
// vanilla oracle.
//
// One scenario, the same scripted sequence on both servers; the oracle's row
// IS the expected value:
//   1. `/summon minecraft:zombie <x> <y> <z> {NoAI:1b}` at a fixed spawn
//      point. {NoAI:1b} freezes the zombie on vanilla; our server ignores the
//      NBT (expected — see the task note) so the bot is re-tp'd to the
//      2-block standoff before every hit and drift can never break reach.
//   2. a mineflayer bot stands ~2 blocks away, looks at the zombie and hits
//      it 3x with a diamond sword (hotbar slot 0 selected, full attack
//      cooldown so every hit is full-strength: 20 HP / 7 dmg → dead on
//      hit 3).
//   3. after each hit the zombie's health is read from the entity metadata
//      the client receives — living-entity `health` is metadata index 9 in
//      26.1 (`entity.metadata[9]`, the same field our server pushes via
//      `SetEntityData`/`set_entity_data`). Fallback when a server sends no
//      entity metadata at all (documented at rconHealth): the RCON read
//      `/data get entity @e[type=minecraft:zombie,limit=1] Health`.
//   4. the removal (`entity_destroy`) packet times the zombie's
//      disappearance; the death tick is anchored on the killing blow's
//      health<=0 metadata, so both servers are measured the same way.
//
// Compares the two health sequences exactly and the death timing within
// ±1 tick. Time is set to midnight: a NoAI zombie is still sky-exposed on
// vanilla, so midday would burn it between hits.
//
// Run with both servers up:
//   node mob_diff.js
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25670:25770:smoke
// Exit 0 = identical rows, 1 = any diff, 2 = setup error (unreachable
// server, zombie never spawned, no health source, …).
const fs = require('fs');
const net = require('net');
const H = require('./lib/harness');

// ---- CLI (same shape as crafting_diff.js / anvil_diff.js) -----------------
const argv = process.argv.slice(2);
function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25670, rconPort: 25770, rconPass: 'smoke' };
let BOTNAME = 'MobDiff';

function usageText() {
  return `mob_diff.js — mob behaviour diff: beichenmc vs the vanilla oracle.

Scenario (identical on both servers; the oracle's row IS the expected value):
  summon a zombie at a fixed spawn point, stand ~2 blocks away, hit it 3x
  with a diamond sword at full cooldown, read the living-entity health the
  client receives after each hit (entity metadata index 9) and time the
  entity's removal after the killing blow.
  Vanilla freezes the zombie with {NoAI:1b}; our server ignores the NBT
  (expected), so the bot is re-tp'd to the 2-block standoff before every hit.

  PASS = health sequences identical AND death timing within ±1 tick.

Usage:
  node tools/bots/mob_diff.js
    --oracle host:port:rconPort:rconPass
    --ours   host:port:rconPort:rconPass
    --name <botName>
Defaults: --oracle 127.0.0.1:25590:25591:oracle
          --ours   127.0.0.1:25670:25770:smoke
Exit 0 = identical rows, 1 = any diff, 2 = setup error.`;
}

// Both usage paths exit immediately, so write synchronously: process.exit()
// can drop stdout that is still queued on a pipe.
function usage() {
  fs.writeSync(1, usageText() + '\n');
}

// A setup failure (bad args / unreachable server / no zombie / no health
// source) means the run never reached a comparable state: print the usage
// block, exit 2.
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
  setTimeout(() => process.exit(code), 200);
}

const unknown = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else if (argv[i] === '--help' || argv[i] === '-h') { usage(); process.exit(2); }
  else unknown.push(argv[i]);
}
if (unknown.length) failSetup(`unknown argument(s): ${unknown.join(' ')}`);
for (const [label, ep] of [['oracle', ORACLE], ['ours', OURS]]) {
  if (!ep.host || !Number.isFinite(ep.port) || !Number.isFinite(ep.rconPort) || !ep.rconPass) {
    failSetup(`bad --${label} endpoint (want host:port:rconPort:rconPass)`);
  }
}

// ---- scenario constants ---------------------------------------------------
const ZOMBIE_POS = new H.Vec3(0.5, 201.0, 3.5); // fixed spawn point (platform top = y 201)
const BOT_POS = new H.Vec3(0.5, 201.0, 1.5);    // 2 blocks from the spawn point
const BOT_STANDOFF = 2.0;  // re-tp distance on the -z side of the zombie's live position
const HITS = 3;            // 20 HP zombie / 7 dmg diamond sword → dead on hit 3
const HIT_GAP_MS = 1400;   // sword cooldown is 12.5 ticks (625 ms); mineflayer does not
                           // wait for it, so space swings for full-strength hits.
                           // 1400 ms leaves margin for the RCON tp + lookAt round trips
                           // (the equip below also resets the ticker on vanilla —
                           // `Player.tick`'s main-hand-item-change check).
const TICK_MS = 50;        // 20 TPS

// Living-entity health = metadata index 9 in 26.1 (`metadataKeys` order:
// shared_flags, air_supply, custom_name, custom_name_visible, silent,
// no_gravity, pose, ticks_frozen, living_entity_flags, health, …). Computed
// from the registry so a data bump cannot silently point at another field.
const HEALTH_INDEX = (() => {
  try {
    const keys = require('minecraft-data')(H.VERSION).entitiesByName.zombie.metadataKeys || [];
    const i = keys.indexOf('health');
    return i >= 0 ? i : 9;
  } catch (_) { return 9; }
})();

const hp = (v) => Math.round(v * 100) / 100;
const fmtHp = (v) => (v === null || v === undefined ? '-' : String(hp(v)));

// Zombie health as the client sees it (null = no metadata for the entity yet).
function metadataHealth(entity) {
  if (!entity || !entity.metadata) return null;
  const h = entity.metadata[HEALTH_INDEX];
  return typeof h === 'number' ? h : null;
}

// Fallback health source, per the task brief: when a server never sends
// entity metadata, read the authoritative value over RCON instead —
// `/data get entity @e[type=minecraft:zombie,limit=1] Health` (the oracle's
// answer to "what health does the server hold"); on ours the equivalent
// signal IS the SetEntityData health read via metadata above, so this path
// only ever matters when that packet is missing.
// Only a parsed number counts as a reading. A "No entity was found" reply is
// NOT treated as the zombie dying: an implementation that does not know the
// selector answers with the same message, and a wrong "gone" would fabricate
// death timing (see waitGone — the removal packet is the only removal signal).
async function rconHealth(rc) {
  let out;
  try {
    out = String(await rc.cmd('data get entity @e[type=minecraft:zombie,limit=1] Health'));
  } catch (_) { return null; }
  const m = out.match(/(-?\d+(?:\.\d+)?)f?[\s.,;]*$/);
  return m ? parseFloat(m[1]) : null;
}

// Precise mob event log. Both the health change (`entity_metadata`) and the
// removal (`entity_destroy`) arrive as clientbound packets, so timestamps
// recorded inside the listeners are tick-accurate — polling `bot.entities`
// would smear the ±1-tick death comparison. wait() resolves straight from
// the listener (a timer still fails a hung scenario).
function watchZombie(bot, zid) {
  const log = [];   // { at, health } — one row per health value change
  let gone = null;  // ms of the removal packet
  let waiters = [];
  const fire = () => { const w = waiters; waiters = []; for (const fn of w) fn(); };
  bot.on('entityUpdate', (e) => {
    if (e.id !== zid) return;
    const h = metadataHealth(e);
    if (h === null) return;
    if (log.length && log[log.length - 1].health === h) return;
    log.push({ at: Date.now(), health: h });
    fire();
  });
  bot.on('entityGone', (e) => {
    if (e.id !== zid || gone !== null) return;
    gone = Date.now();
    fire();
  });
  function wait(fn, { timeout = 5000, label = 'mob event' } = {}) {
    return new Promise((resolve, reject) => {
      let settled = false;
      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        reject(new Error('timeout waiting for ' + label));
      }, timeout);
      const attempt = () => {
        if (settled) return;
        const v = fn();
        if (v) { settled = true; clearTimeout(timer); resolve(v); return; }
        waiters.push(attempt);
      };
      attempt();
    });
  }
  return { log, wait, goneAt: () => gone };
}

// Land detection for one hit. Primary: the metadata health drop (the packet
// the oracle client receives; a damage event is guaranteed to sync health).
// Fallback (documented at rconHealth): when this server has sent no metadata,
// sample the RCON value instead — a metadata event that shows up late still
// wins, so the fallback cannot smear the death anchor.
async function waitLanded(watch, rc, before) {
  const metaDrop = () => {
    const last = watch.log[watch.log.length - 1];
    return last && before !== null && last.health < before ? last : null;
  };
  try {
    const ev = await watch.wait(metaDrop, { timeout: 1500, label: 'metadata health drop' });
    return { at: ev.at, health: ev.health, src: 'metadata' };
  } catch (_) { /* no metadata for this hit — the RCON fallback below */ }
  const t0 = Date.now();
  while (Date.now() - t0 < 2500) {
    const h = await rconHealth(rc);
    const late = metaDrop(); // metadata may arrive while we poll
    if (late) return { at: late.at, health: late.health, src: 'metadata' };
    if (h !== null && before !== null && h < before) return { at: Date.now(), health: h, src: 'rcon' };
    if (h === null) break;  // no RCON reading either — stop sampling
    await H.sleep(200);
  }
  const late = metaDrop();
  return late ? { at: late.at, health: late.health, src: 'metadata' } : null;
}

// Removal timing: the entity_destroy packet timestamp, i.e. the exact tick the
// server dropped the entity. Deliberately metadata-only — RCON "No entity was
// found" is indistinguishable from an unavailable selector on a partial
// implementation, and a wrong "gone" would fabricate the death tick.
async function waitGone(watch) {
  try {
    return { at: await watch.wait(() => watch.goneAt(), { timeout: 6000, label: 'zombie removal' }) };
  } catch (_) { return null; }
}

// Re-assert the scripted geometry before every hit: tp the bot to a 2-block
// standoff on the -z side of the zombie's *current* position and face its
// chest. Our server ignores {NoAI:1b}, so the zombie can drift between hits
// (knockback pushes either side back too); re-tp'ing keeps every swing inside
// melee reach with the same rule on both servers. The RCON reply arrives
// after the command ran, so the following attack packet is evaluated against
// the fresh position.
async function standoff(rc, name, bot, z) {
  const x = z.position.x.toFixed(3);
  const zz = (z.position.z - BOT_STANDOFF).toFixed(3);
  await rc.cmd(`tp ${name} ${x} ${BOT_POS.y} ${zz}`);
  await bot.lookAt(z.position.offset(0, 1.0, 0), true);
  await H.sleep(250);
}

// ---- one scenario run on one server ---------------------------------------
async function runServer(ep, name) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  try {
    // Same prep as crafting_diff.js: flat platform, survival, cleared.
    await H.setupPlatform(rc, [name]);
    // Midnight: the platform has sky access and vanilla burns sky-exposed
    // zombies in daylight, which would damage the zombie between hits.
    await rc.cmd('time set 18000');
    // Best-effort: keep the platform free of ambient hostiles so the newest
    // zombie entity cannot be a random night spawn. The reply is ignored —
    // the gamerule may not exist on every build.
    await rc.cmd('gamerule spawn_mobs false');
    await rc.cmd(`tp ${name} ${BOT_POS.x} ${BOT_POS.y} ${BOT_POS.z}`);
    await H.waitFor(
      () => bot.entity && bot.entity.position.distanceTo(BOT_POS) < 1.5,
      { label: 'bot tp landed' }
    );

    // --- summon at the fixed spawn point
    const seen = new Set(Object.values(bot.entities).map((e) => e.id));
    const reply = await rc.cmd(
      `summon minecraft:zombie ${ZOMBIE_POS.x} ${ZOMBIE_POS.y} ${ZOMBIE_POS.z} {NoAI:1b}`
    );
    if (/unknown|error|failed/i.test(String(reply))) {
      throw new Error(`/summon failed: ${String(reply).trim()}`);
    }
    const zombie = await H.waitFor(
      () => Object.values(bot.entities).find((e) => e.name === 'zombie' && !seen.has(e.id)
        && e.position.distanceTo(ZOMBIE_POS) < 3),
      { timeout: 8000, interval: 50, label: 'summoned zombie entity' }
    );
    const zid = zombie.id;

    // --- diamond sword, main hand, hotbar slot 0 selected
    await rc.cmd(`give ${name} minecraft:diamond_sword 1`);
    const sword = await H.waitFor(
      () => bot.inventory.items().find((i) => i.name === 'diamond_sword'),
      { timeout: 8000, label: 'diamond_sword in inventory' }
    );
    bot.setQuickBarSlot(0);
    await bot.equip(sword, 'hand');
    await H.waitFor(
      () => bot.heldItem && bot.heldItem.name === 'diamond_sword',
      { label: 'sword in main hand' }
    );

    // --- health source: client metadata first, RCON fallback (rconHealth)
    const watch = watchZombie(bot, zid);
    let baseline = null;
    try {
      baseline = await H.waitFor(() => metadataHealth(bot.entities[zid]),
        { timeout: 2500, label: 'zombie metadata health' });
    } catch (_) { /* no spawn metadata — the documented fallback below */ }
    let src = 'metadata';
    if (baseline === null) {
      src = 'rcon';
      baseline = await rconHealth(rc);
    }
    if (baseline === null) {
      throw new Error('no health source (no entity metadata, no RCON data get)');
    }

    // --- 3 hits, health read after each
    const hits = [];
    let current = baseline;
    // `lastAttackAt` starts at the equip so hit 1 also waits a full cooldown:
    // switching the main-hand item resets `attackStrengthTicker` on vanilla
    // (`Player.tick`), which would make hit 1 a partial-charge hit.
    let lastAttackAt = Date.now();
    let died = false;
    for (let i = 1; i <= HITS; i++) {
      const z = bot.entities[zid];
      if (!z) { break; } // vanished early: padded below
      const gap = HIT_GAP_MS - (Date.now() - lastAttackAt);
      if (gap > 0) await H.sleep(gap);
      await standoff(rc, name, bot, z);
      const at = Date.now();
      lastAttackAt = at;
      bot.attack(z); // use_entity attack + arm animation
      const landed = await waitLanded(watch, rc, current);
      let value, status;
      if (landed) {
        value = fmtHp(landed.health);
        status = landed.health <= 0 ? 'dead' : 'hit';
        current = landed.health;
        src = landed.src;
      } else {
        value = fmtHp(current); // no health change: the hit did not land
        status = 'missed';
      }
      hits.push({ hit: i, value, status, src, at, landedAt: landed ? landed.at : null });
      if (status === 'dead') { died = true; break; }
    }
    // Table stays N=1..3: hits after the zombie died print `dead`.
    while (hits.length < HITS) {
      hits.push({ hit: hits.length + 1, value: 'dead', status: 'dead', src, at: null, landedAt: null });
    }

    // --- death: ticks from the killing blow (its health<=0 metadata) to removal
    const kill = hits.filter((h) => h.status === 'dead' && h.landedAt !== null).pop() || null;
    const lastHit = hits.filter((h) => h.at !== null).pop() || null;
    const anchor = kill ? { at: kill.landedAt, why: 'from the killing blow' }
      : lastHit ? { at: lastHit.at, why: 'from hit 3' } : null;
    // Only a zombie that died can have a removal to time; a survivor is
    // reported as no death instead of burning the wait.
    const gone = died ? await waitGone(watch) : null;
    return {
      ep,
      src,
      spawnHealth: baseline,
      hits,
      healthSeq: hits.map((h) => h.value),
      death: died && gone && anchor ? {
        ticks: Math.round((gone.at - anchor.at) / TICK_MS),
        ms: gone.at - anchor.at,
        anchor: anchor.why,
      } : null,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

// ---- output ---------------------------------------------------------------
function printRow(row) {
  console.log(`--- ${row.label} ${row.ep.host}:${row.ep.port} (rcon ${row.ep.rconPort}) ---`);
  console.log(`spawn: health = ${fmtHp(row.spawnHealth)}`);
  for (const h of row.hits) {
    const note = h.status === 'missed' ? '  <- hit did not land'
      : h.src === 'rcon' ? '  (rcon fallback)' : '';
    console.log(`hit ${h.hit}: health = ${h.value}${note}`);
  }
  if (row.death) {
    console.log(`death after ${row.death.ticks} ticks  (${row.death.ms} ms ${row.death.anchor})`);
  } else {
    console.log('death after - ticks  (the zombie never died — no removal observed)');
  }
}

function compare(rows) {
  const [o, u] = rows;
  const checks = [];
  const seqSame = JSON.stringify(o.healthSeq) === JSON.stringify(u.healthSeq);
  checks.push({
    name: 'health_sequence',
    pass: seqSame,
    detail: `oracle ${JSON.stringify(o.healthSeq)} vs ours ${JSON.stringify(u.healthSeq)}`,
  });
  const oT = o.death ? o.death.ticks : null;
  const uT = u.death ? u.death.ticks : null;
  const deathSame = oT !== null && uT !== null && Math.abs(oT - uT) <= 1;
  checks.push({
    name: 'death_ticks',
    pass: deathSame,
    detail: `oracle ${oT === null ? '-' : oT} vs ours ${uT === null ? '-' : uT} (tol ±1)`,
  });
  // Harness gates (the same evidence the suite's finish() fails on): a
  // clientbound packet the client failed to parse, chunks outside the view
  // center, or player-chat link gaps would make this comparison unreliable.
  const dec = H.decodeSummary();
  if (dec.count > 0) checks.push({ name: 'client_decode_errors', pass: false, detail: JSON.stringify(dec.byPacket) });
  if (H.getChunkViolations().length > 0) {
    checks.push({ name: 'client_chunk_range', pass: false, detail: JSON.stringify(H.chunkSummary()) });
  }
  if (H.getChatGaps().length > 0) {
    checks.push({
      name: 'client_chat_index_gaps',
      pass: false,
      detail: JSON.stringify({ count: H.getChatGaps().length }),
    });
  }
  let bad = 0;
  console.log('');
  for (const c of checks) {
    if (!c.pass) bad++;
    console.log(` ${c.pass ? 'PASS' : 'FAIL'}  ${c.name}  ${c.detail}`);
  }
  console.log(`\n${checks.length - bad}/${checks.length} checks identical`);
  return bad === 0;
}

// A diff needs both servers answering: a missing RCON port is a setup error
// (exit 2) — probe it up front so "no servers up" fails in ms, not on the
// first 15 s RCON timeout.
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

async function main() {
  const targets = [['oracle', ORACLE], ['ours', OURS]];
  for (const [label, ep] of targets) {
    const why = await preflight(ep);
    if (why) throw new SetupError(`${label} rcon unreachable: ${why}`);
  }
  console.log(`mob_diff: oracle ${ORACLE.host}:${ORACLE.port} (rcon ${ORACLE.rconPort}) ` +
    `vs ours ${OURS.host}:${OURS.port} (rcon ${OURS.rconPort})`);

  const rows = [];
  for (const [label, ep] of targets) {
    let row;
    try {
      row = await runServer(ep, BOTNAME);
    } catch (e) {
      throw new SetupError(`${label}: ${e.message}`);
    }
    row.label = label;
    rows.push(row);
    printRow(row);
  }
  exitSoon(compare(rows) ? 0 : 1);
}

main().catch((e) => {
  if (e instanceof SetupError) return failSetup(e.message);
  return failSetup((e && e.stack) || String(e)); // unexpected crash: the run could not complete
});
