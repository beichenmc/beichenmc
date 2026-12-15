#!/usr/bin/env node
// soak.mjs — deterministic sustained multi-bot SMP break-it stage (bots only).
//
// Connects N real protocol-778 (26.4) bot clients (tools/bedrock-bots/
// java263_client.mjs) to an ALREADY-RUNNING loopback server and hammers it
// with real client actions — place/break, paced movement across chunk
// borders, chat, PvP, mob attacks, inventory + ender-chest GUI roundtrips,
// abrupt relogs, rapid reconnect storms, portal travel — cross-checking
// every claimed effect against a server-side oracle over RCON
// (tools/bench/rcon.js): execute-if-block scoreboard probes, `data get
// entity` Pos/Dimension/SelectedItem/Health, scoreboard persistence.
// A case only passes when the oracle (or a peer bot's decoded packets)
// proves the effect after the action; timeouts, disconnects, empty or
// refused RCON replies and unreadable oracle output are failures, never
// greens. Any unexpected disconnect fails the run unless the bot provably
// reconnects and passes its post-relog identity checks.
//
// The server is launched by the caller (tools/smp/lab.py soak mode), e.g.:
//   SMP_RCON_PASSWORD=... node tools/smp/soak.mjs --port 25565 \
//     --rcon-port 25575 --bots 5 --seconds 432000 --out soak.json
// Loopback only; the RCON password comes from SMP_RCON_PASSWORD env and is
// never printed or written to the report. Deterministic: one mulberry32
// stream seeded by --seed drives all jitter/rotation choices.
//
// Lanes: bot idx owns one deterministic lane (movement row, work cell,
// chunk-border column, barrel) from tools/smp/soak-lib.mjs, so `--bots 10`
// is ten isolated lanes that never share blocks or containers. Per-lane
// tagged stacks (minecraft:custom_data soaklane=<idx>) are moved through
// the real GUI and their totals re-read from the server (player
// Inventory, barrel Items, EnderItems) before/after every move and every
// relog — conservation, not presence substrings. Extra invariants beyond
// the original cases (all oracle-proven, no admin shortcuts for the move
// itself): lane-container-conservation (deposit/withdraw/relog of the
// tagged stack, sibling-lane negative control), stale-container-click
// (a click carrying a stale stateId must be answered with a fresh-state
// ContainerSetContent and must neither lose nor duplicate the stack; the
// same move with the current stateId is the positive control),
// identity-sweep (reverse-order relog of every bot, score/sentinel/uuid/
// live-peer-tracking re-verified per bot), and dimension roundtrip
// assertions in the portal case (identity + inventory unchanged across
// overworld->nether->overworld). New cases are additive: existing case
// names, CLI flags and report fields keep their meaning; schema stays 1
// with `metrics`, `lanes` and `cli` appended.
//
// Bounded memory for multi-day runs (432000 s and beyond): per-bot client
// transcript arrays (chat/block updates/hurt/equipment, plus the client
// error list trimmed to a tail) are drained after every case, the entity
// map is pruned of stale non-player entries, failures keep only the
// FIRST 200 records (failure_total keeps counting), and the JSON report
// is rewritten atomically every 30 s from counters only (no logs, no
// per-cycle history). Interim reports always serialize verdict FAIL with
// completed=false; PASS is written only once, at finalization.
// Dirt is consumed by placing (place-break/tower/relog) and drops may
// despawn unpicked, so hotbar.0 is restocked between cycles and after
// the ender roundtrip by provisionDirtForBot: explicit counts only
// (plan in soak-lib.mjs), transfers from recognized plain dirt stacks
// elsewhere in the inventory first, creation only for the verified
// shortfall, refusal (case failure, inventory untouched) when hotbar.0
// holds anything unrecognized. Provisioning runs outside every case
// baseline, so within-case hotbar.0 before/after conservation checks
// still capture their own starts; created/transferred counts land in
// report.metrics.dirt_* for audit.
// Verdict rules: PASS requires >=1 fully completed cycle, the full time
// budget actually elapsed, zero case failures, zero unrecovered
// disconnects, and a final-tick verification sweep (every bot connected +
// oracle-readable + identity scores intact) after the last action.
// Anything else writes verdict FAIL with compact reproduction detail
// (case, cycle, bot, expected vs observed) and exits nonzero.
import { connectJava263Bot, encodeVarInt, decodeVarInt, encodeBlockPos } from '../bedrock-bots/java263_client.mjs';
import { laneGeometry, lanesFitArena, parseItemStacks, countStacks, parseExecuteCount, soaklaneMarker, soaklaneFilter, GENERIC_MENU_HOTBAR0, isPlainItemStack, plainItemTotal, planDirtProvision, parseSelectedItemSlot, parseHeldStack, plainDirtSlot, posWithinTolerance, arenaDropSweep } from './soak-lib.mjs';
import { createRequire } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';

const require = createRequire(import.meta.url);
const rcon = require('../bench/rcon.js');

// Serverbound play ids (protocol 778) beyond java263_client's PLAY_SB,
// from crates/data/src/packets.rs (play::serverbound) in this repo.
const SB = { PLAYER_ACTION: 41, SET_CARRIED_ITEM: 54, CONTAINER_CLICK: 18, CONTAINER_CLOSE: 19 };
// Clientbound play ids observed by wrapping handlePacket (same table).
const CB = { CONTAINER_SET_CONTENT: 19, OPEN_SCREEN: 61, RESPAWN: 85, SET_CURSOR_ITEM: 99, SET_HELD_SLOT: 108 };

class CaseFail extends Error {}
class Fatal extends Error { constructor(msg) { super(msg); this.fatal = true; } }

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function mulberry32(a) {
  return function () {
    a |= 0; a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const USAGE = `usage: node tools/smp/soak.mjs --port <n> --rcon-port <n> [--host localhost] [--bots 1..16] [--seconds >=30]
  [--out soak-report.json] [--seed <u32>] [--identity-every <cycles>=4] [--container-every <cycles>=1]
Env: SMP_RCON_PASSWORD (required, never printed). Loopback hosts only.
identity-sweep runs on cycle 1 and every --identity-every-th cycle;
lane-container-conservation runs for every bot every --container-every-th cycle.
Ten isolated lanes: --bots 10 (see tools/smp/soak-lib.mjs laneGeometry).`;
function parseArgs(argv) {
  const o = { host: '127.0.0.1', port: 0, rconPort: 0, bots: 5, seconds: 300, out: null, seed: 20261214, identityEvery: 4, containerEvery: 1, help: false };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i]; const v = argv[i + 1];
    const need = () => { if (v === undefined) throw new Error(`missing value for ${k}`); i++; return v; };
    if (k === '--host') o.host = need();
    else if (k === '--port') o.port = Number(need());
    else if (k === '--rcon-port') o.rconPort = Number(need());
    else if (k === '--bots') o.bots = Number(need());
    else if (k === '--seconds') o.seconds = Number(need());
    else if (k === '--out') o.out = need();
    else if (k === '--seed') o.seed = Number(need()) >>> 0;
    else if (k === '--identity-every') o.identityEvery = Number(need());
    else if (k === '--container-every') o.containerEvery = Number(need());
    else if (k === '--help') o.help = true;
    else throw new Error(`unknown argument ${k}`);
  }
  return o;
}

// ---------------------------------------------------------------- report --
const report = {
  schema: 1, tool: 'tools/smp/soak.mjs', verdict: 'FAIL',
  started_at: null, ended_at: null, elapsed_s: 0, seconds_budget: 0,
  seed: null, bots: [], cycles_completed: 0,
  cases: {}, failures: [], failure_total: 0,
  disconnect_total: 0, relog_total: 0, rss_peak_mb: 0,
  final_checks: null, fatal: null, server_probe: {},
  // Additive (schema stays 1): lane layout actually run, the effective CLI,
  // and cumulative invariant counters. `lanes` entries: {idx,name,laneZ,
  // cell,barrel,borderX,borderZ}.
  lanes: null, cli: null,
  // Interim reports (completed=false) always serialize verdict FAIL;
  // see flushReport. flush_error records the last interim write failure.
  completed: false, flush_error: null,
  metrics: {
    chunk_crossings: 0, dimension_roundtrips: 0,
    container_moves: 0, container_items_conserved: 0, container_relogs: 0,
    stale_clicks: 0, stale_resyncs: 0, stale_packets_ignored: 0,
    identity_relogs: 0, identity_checks: 0,
    dirt_provisioned_items: 0, dirt_transferred_items: 0,
    dirt_provision_events: 0, dirt_empty_provisions: 0,
  },
};
const FAILURE_CAP = 200;
function recordFailure(rec) {
  report.failure_total++;
  // Keep the FIRST failures verbatim (bounded); later ones only count.
  if (report.failures.length >= FAILURE_CAP) return;
  const clean = {};
  for (const [k, v] of Object.entries(rec ?? {})) clean[k] = typeof v === 'string' ? v.slice(0, 600) : v;
  report.failures.push(clean);
}
function caseStat(name) {
  return report.cases[name] ??= { runs: 0, pass: 0, fail: 0, last_error: null };
}
let outPath = null;
let reportFinalized = false;
function flushReport() {
  if (!outPath) return;
  report.elapsed_s = Math.round((Date.now() - T0) / 1000);
  const rss = Math.round(process.memoryUsage().rss / 1048576);
  if (rss > report.rss_peak_mb) report.rss_peak_mb = rss;
  // Interim writes can never look like a finished run: until the final
  // flush (reportFinalized, set only in main's finally) the serialized
  // copy always reads verdict FAIL / completed false, whatever the
  // in-memory report later becomes.
  const serialized = { ...report, verdict: reportFinalized ? report.verdict : 'FAIL', completed: reportFinalized };
  const tmp = `${outPath}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, JSON.stringify(serialized, null, 1));
  fs.renameSync(tmp, outPath);
  report.flush_error = null;
}

// ------------------------------------------------------------- RCON oracle --
let rc = null;
async function rconCmd(cmd, { expectRe = null, quiet = false, allowEmpty = false } = {}) {
  if (!rc || !rc.isOpen()) throw new Fatal(`RCON closed before: ${cmd}`);
  const r = await rc.cmd(cmd);
  if (!r.ok) throw new Fatal(`RCON failed for "${cmd}": ${String(r.text).slice(0, 160)}`);
  const text = String(r.text ?? '');
  // Empty replies and refusals are never success (also: an expect regex
  // must match real text, never an empty response). Sole exception:
  // allowEmpty for branched commands (a failed `execute if ... run ...`
  // legitimately replies with no text at all).
  if (!allowEmpty && rcon.refused(text)) throw new CaseFail(`RCON refused "${cmd}": ${text.slice(0, 160) || '<empty>'}`);
  if (allowEmpty && text === '') return text;
  if (expectRe && !expectRe.test(text)) {
    throw new Fatal(`RCON reply for "${cmd}" does not match ${expectRe}: ${text.slice(0, 160)}`);
  }
  if (!quiet) lastRconText = text;
  return text;
}
let lastRconText = '';

// The rcon client serializes single commands, but multi-command probes
// (set probe / execute / read) interleave across concurrent cases and
// can read each other's probe value. Groups that share #soakprobe run
// under this lock; single commands stay atomic via the client queue.
let rconProbeLock = Promise.resolve();
async function withProbeLock(fn) {
  let release;
  const prev = rconProbeLock;
  rconProbeLock = new Promise((r) => { release = r; });
  await prev;
  try { return await fn(); } finally { release(); }
}
// execute-if-block -> scoreboard probe (works where the terminal execute
// reply itself is empty): set probe 0, run the condition to set 1, read.
async function blockIs(x, y, z, blockId) {
  return withProbeLock(async () => {
    await rconCmd('scoreboard players set #soakprobe soakprobe 0', { quiet: true });
    await rconCmd(`execute if block ${x} ${y} ${z} ${blockId} run scoreboard players set #soakprobe soakprobe 1`, { quiet: true, allowEmpty: true });
    const text = await rconCmd('scoreboard players get #soakprobe soakprobe', { quiet: true });
    const m = [...text.matchAll(/-?\d+/g)];
    if (!m.length) throw new Fatal(`unparseable scoreboard probe reply: ${text.slice(0, 160)}`);
    const v = Number(m[m.length - 1][0]);
    return v === 1;
  });
}
async function waitBlock(x, y, z, blockId, want, timeoutMs, what) {
  const t0 = Date.now(); let last = null;
  while (Date.now() - t0 < timeoutMs) {
    last = await blockIs(x, y, z, blockId);
    if (last === want) return true;
    await sleep(250);
  }
  throw new CaseFail(`${what}: block (${x},${y},${z}) is${last ? '' : ' not'} ${blockId} after ${timeoutMs}ms (wanted ${want ? '' : 'not '}${blockId})`);
}
function parseTriple(text, what) {
  // SNBT doubles carry a `d` suffix on vanilla ("[64.0d, ...]"); beichen
  // prints plain numbers. Accept both, suffix after the number capture.
  const m = /\[([-\d.eE]+)[df]?,\s*([-\d.eE]+)[df]?,\s*([-\d.eE]+)[df]?\]/ .exec(text);
  if (!m) throw new Fatal(`unparseable ${what} reply: ${text.slice(0, 200)}`);
  return { x: Number(m[1]), y: Number(m[2]), z: Number(m[3]) };
}
async function entityPos(name) {
  const text = await rconCmd(`data get entity ${name} Pos`);
  return parseTriple(text, `Pos of ${name}`);
}
async function entityDimension(name) {
  const text = await rconCmd(`data get entity ${name} Dimension`);
  const m = /"([^"]+)"/.exec(text);
  return m ? m[1] : null; // null = key unreadable; portal case falls back to RESPAWN+Pos
}
async function entityHealth(selector) {
  const text = await rconCmd(`data get entity ${selector} Health`);
  const m = /data:\s*([-\d.]+)/.exec(text) || /:\s*(-?[\d.]+)f?\s*$/.exec(text.trim());
  if (!m) throw new Fatal(`unparseable Health reply for ${selector}: ${text.slice(0, 200)}`);
  return Number(m[1]);
}
// Poll `execute if loaded` via the scoreboard probe: a chunk only counts
// loaded when the server says so, never on a timer. Returns true once the
// probe flips to 1.
async function waitLoaded(x, y, z, timeoutMs, what) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeoutMs) {
    const loaded = await withProbeLock(async () => {
      await rconCmd('scoreboard players set #soakprobe soakprobe 0', { quiet: true });
      await rconCmd(`execute if loaded ${x} ${y} ${z} run scoreboard players set #soakprobe soakprobe 1`, { quiet: true, allowEmpty: true });
      const text = await rconCmd('scoreboard players get #soakprobe soakprobe', { quiet: true });
      const m = [...text.matchAll(/-?\d+/g)];
      return m.length && Number(m[m.length - 1][0]) === 1;
    });
    if (loaded) return true;
    await sleep(500);
  }
  throw new Fatal(`chunk containing (${x},${y},${z}) never became loaded for ${what}`);
}
async function scoreOf(holder, objective) {
  const text = await rconCmd(`scoreboard players get ${holder} ${objective}`, { quiet: true });
  const m = [...text.matchAll(/-?\d+/g)];
  if (!m.length) throw new Fatal(`unparseable score reply for ${holder}: ${text.slice(0, 160)}`);
  return Number(m[m.length - 1][0]);
}

// ------------------------------------------------------- item-count oracle --
// Two independent server answers, cross-checked in the container cases:
//   (a) `execute if items <slot> <item>[filter]` Count replies (single
//       commands, hence atomic), and
//   (b) parsed SNBT totals from `data get` (soak-lib parseItemStacks).
// An unparseable reply is Fatal — never read as a passing zero.
async function executeItemCount(cmd) {
  const text = await rconCmd(cmd, { quiet: true });
  const parsed = parseExecuteCount(text);
  if (!parsed) throw new Fatal(`unparseable execute-if-items reply for "${cmd}": ${text.slice(0, 160)}`);
  return parsed.count;
}
const slotItemCount = (owner, slot, item, filter = '') =>
  executeItemCount(`execute if items ${owner} ${slot} ${item}${filter}`);
async function stacksFrom(cmd, what) {
  const text = await rconCmd(cmd, { quiet: true });
  return parseItemStacks(text);
}
const inventoryStacks = (name) => stacksFrom(`data get entity ${name} Inventory`, `Inventory of ${name}`);
const blockStacks = ({ x, y, z }) => stacksFrom(`data get block ${x} ${y} ${z} Items`, `Items at (${x},${y},${z})`);
const taggedIn = (stacks, lane) => countStacks(stacks, 'minecraft:emerald', lane);
// Poll a server-side count until it equals `want`; timeout is a case
// failure carrying the last observed value, never a silent pass.
async function waitCount(fn, want, timeoutMs, what) {
  const t0 = Date.now(); let last = null;
  while (Date.now() - t0 < timeoutMs) {
    last = await fn();
    if (last === want) return last;
    await sleep(300);
  }
  throw new CaseFail(`${what}: count=${last} after ${timeoutMs}ms (wanted ${want})`);
}

// ------------------------------------------------- item-drop / selection --
// Dirt placed by earlier cases drops an item entity when dug. A later walk
// across lane rows can collect that drop (63 -> 64), changing a fresh
// baseline. Remove test-generated drops right after each dig and sweep the
// arena before strict inventory baselines so a pickup is attributed to the
// case under test, never to a previous one.
async function itemDropsNear(x, y, z, radius) {
  const sel = `@e[type=minecraft:item,distance=..${radius},limit=1]`;
  return withProbeLock(async () => {
    await rconCmd('scoreboard players set #soakprobe soakprobe 0', { quiet: true });
    await rconCmd(`execute positioned ${x} ${y} ${z} if entity ${sel} run scoreboard players set #soakprobe soakprobe 1`, { quiet: true, allowEmpty: true });
    const text = await rconCmd('scoreboard players get #soakprobe soakprobe', { quiet: true });
    const m = [...text.matchAll(/-?\d+/g)];
    if (!m.length) throw new Fatal(`unparseable item-drop probe reply: ${text.slice(0, 160)}`);
    return Number(m[m.length - 1][0]) === 1;
  });
}
async function killItemDropsNear(x, y, z, radius) {
  const sel = `@e[type=minecraft:item,distance=..${radius}]`;
  await rconCmd(`execute positioned ${x} ${y} ${z} if entity @e[type=minecraft:item,distance=..${radius},limit=1] run kill ${sel}`, { quiet: true, allowEmpty: true });
}
async function clearItemDropsNear(x, y, z, radius, what) {
  await killItemDropsNear(x, y, z, radius);
  if (await itemDropsNear(x, y, z, radius)) {
    await killItemDropsNear(x, y, z, radius);
    if (await itemDropsNear(x, y, z, radius)) {
      throw new CaseFail(`${what}: item drops still present near (${x},${y},${z}) radius ${radius} after cleanup`);
    }
  }
}
async function clearArenaDrops(ctx) {
  const s = arenaDropSweep(ctx);
  await clearItemDropsNear(s.x, s.y, s.z, s.radius, 'arena drop sweep');
}

// Server-side selection oracle (`SelectedItemSlot` + `SelectedItem`),
// independent of the client's local slot guess. `weapon.mainhand`
// returning 0 alone cannot distinguish a stale selection from an empty or
// changed stack, so verification reads both and reports the full state.
async function selectedSlotOf(name) {
  const text = await rconCmd(`data get entity ${name} SelectedItemSlot`, { quiet: true });
  const slot = parseSelectedItemSlot(text);
  if (slot === null) throw new Fatal(`unparseable SelectedItemSlot reply for ${name}: ${text.slice(0, 160)}`);
  return slot;
}
async function selectedHeldOf(name) {
  const text = await rconCmd(`data get entity ${name} SelectedItem`, { quiet: true });
  return { text, stack: parseHeldStack(text) };
}
async function waitSelectedItem(bot, slot, id, { count = null, timeoutMs = 4000, what = 'selection' } = {}) {
  const t0 = Date.now(); let last = null;
  while (Date.now() - t0 < timeoutMs) {
    assertConnected(bot, what);
    const sel = await selectedSlotOf(bot.name);
    const held = await selectedHeldOf(bot.name);
    last = { slot: sel, stack: held.stack, text: held.text };
    if (sel === slot && held.stack?.id === id && (count === null || held.stack.count === count)) return last;
    await sleep(150);
  }
  const inv = await inventoryStacks(bot.name).catch((e) => `ERR ${e.message}`);
  const slot0 = Array.isArray(inv) ? plainDirtSlot(inv, 0) : null;
  const hb0 = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt').catch((e) => `ERR ${e.message}`);
  const mh = await slotItemCount(`entity ${bot.name}`, 'weapon.mainhand', 'minecraft:dirt').catch((e) => `ERR ${e.message}`);
  throw new CaseFail(
    `${bot.name} server selection not ${id}${count === null ? '' : ` x${count}`} in slot ${slot} for ${what} after ${timeoutMs}ms: ` +
    `SelectedItemSlot=${last?.slot} SelectedItem=${JSON.stringify(last?.stack)} raw=${String(last?.text).slice(0, 160)} ` +
    `hotbar.0=${hb0} slot0Stack=${JSON.stringify(slot0)} weapon.mainhand=${mh}`);
}

// Placement/use packets are checked against the server's authoritative
// position. Wait for the server Pos oracle to agree with the approach
// target after a client-predicted walk (in-flight moves or a setback can
// otherwise leave the client ahead/behind when the action is sent).
async function waitServerPosNear(bot, target, timeoutMs, what) {
  const t0 = Date.now(); let last = null;
  while (Date.now() - t0 < timeoutMs) {
    assertConnected(bot, what);
    last = await entityPos(bot.name);
    if (posWithinTolerance(last, target)) return last;
    await sleep(120);
  }
  throw new CaseFail(`${bot.name} server position not settled for ${what}: oracle=${JSON.stringify(last)} target=(${target.x.toFixed(2)},${target.y.toFixed(2)},${target.z.toFixed(2)}) client=${JSON.stringify(bot.client.pos)}`);
}

// ------------------------------------------------------------------- bots --
let SUP = null; // supervisor state set in main
function observePacket(bot, id, body) {
  if (id === CB.OPEN_SCREEN) {
    const a = decodeVarInt(body, 0); if (!a) return;
    const b = decodeVarInt(body, a.nextOffset);
    bot.lastOpen = { containerId: a.value, windowType: b ? b.value : -1, t: Date.now() };
    bot.openCount++;
  } else if (id === CB.CONTAINER_SET_CONTENT) {
    const a = decodeVarInt(body, 0); if (!a) return;
    const b = decodeVarInt(body, a.nextOffset);
    // A player inventory refresh (id 0) may arrive in the same socket
    // read as a barrel resync. Keep the open menu's actual packet.
    if (!b || a.value !== bot.lastOpen?.containerId) return;
    bot.lastSetContent = { containerId: a.value, stateId: b.value };
  } else if (id === CB.SET_HELD_SLOT) {
    const a = decodeVarInt(body, 0); if (a) bot.heldSlot = a.value;
  } else if (id === CB.SET_CURSOR_ITEM) {
    bot.cursorPresent = body.length > 0 && body[0] !== 0;
  } else if (id === CB.RESPAWN) {
    bot.respawnCount++; bot.lastRespawnAt = Date.now();
  }
}
function instrument(bot) {
  const c = bot.client;
  const orig = c.handlePacket.bind(c);
  // Generation guard: after a relog, packets arriving on the PREVIOUS
  // client object are stale responses from a dead session. They must not
  // update this bot's observed state (and are counted, never fabricated).
  c.handlePacket = (id, body) => {
    if (bot.client !== c) { report.metrics.stale_packets_ignored++; return; }
    try { observePacket(bot, id, body); } catch { /* observer must never break the client */ }
    orig(id, body);
  };
  c.on('close', () => {
    if (bot.client !== c) return; // stale client from a previous relog
    bot.connected = false;
    if (!bot.intendedClose) {
      report.disconnect_total++;
      bot.stats.disconnects++;
      recordFailure({ t: elapsed(), kind: 'disconnect', bot: bot.name, detail: `unexpected close (errors: ${(c.errors || []).slice(-3).join(' | ').slice(0, 300)})` });
      if (SUP) SUP.unexpectedDisconnects.push({ bot: bot.name, t: elapsed() });
    }
  });
}
const elapsed = () => Math.round((Date.now() - T0) / 1000);
let T0 = Date.now();

async function connectBot(idx) {
  const name = `smpb${idx}`;
  const client = await connectJava263Bot({ host: SUP.host, port: SUP.port, username: name, timeoutMs: 25000 });
  const bot = SUP.bots[idx] ??= { idx, name, stats: { relogs: 0, disconnects: 0, actions: 0, cases_pass: 0 } };
  bot.client = client; bot.connected = true; bot.intendedClose = false;
  bot.lastOpen = null; bot.lastSetContent = null; bot.openCount = 0; bot.respawnCount = 0;
  bot.cursorPresent = false;
  bot.generation = (bot.generation ?? 0) + 1;
  bot.uuidHex = client.uuid.toString('hex');
  instrument(bot);
  await waitFor(() => client.gotPosition, 20000, 100, `${name} first position`);
  return bot;
}
async function waitFor(fn, timeoutMs, intervalMs, what) {
  const t0 = Date.now(); let v;
  while (Date.now() - t0 < timeoutMs) {
    v = fn();
    if (v) return v;
    await sleep(intervalMs);
  }
  throw new CaseFail(`timeout waiting for ${what} after ${timeoutMs}ms`);
}
async function reconnectBot(bot, why) {
  if (!bot.intendedClose) { bot.intendedClose = true; try { bot.client.close(); } catch { /* already gone */ } }
  await sleep(1200);
  const old = bot.client;
  const client = await connectJava263Bot({ host: SUP.host, port: SUP.port, username: bot.name, timeoutMs: 25000 });
  bot.client = client; bot.connected = true; bot.intendedClose = false;
  bot.lastOpen = null; bot.lastSetContent = null; bot.openCount = 0;
  bot.cursorPresent = false; bot.respawnCount = 0;
  bot.generation = (bot.generation ?? 0) + 1;
  instrument(bot);
  bot.stats.relogs++; report.relog_total++;
  await waitFor(() => client.gotPosition, 20000, 100, `${bot.name} position after relog (${why})`);
  if (old !== client) { /* old client close handler is stale-guarded by identity */ }
  return bot;
}
function drainBot(bot) {
  const c = bot.client; if (!c) return;
  // Bound the client library's unbounded transcripts (multi-day runs).
  // Only called between cases, never mid-case: cases legitimately read
  // these arrays (sawPlacement index, chat token, hurt events).
  c.chatMessages.length = 0; c.blockUpdateList.length = 0; c.hurtEvents.length = 0;
  c.equipmentUpdates.length = 0;
  if (Array.isArray(c.errors) && c.errors.length > 128) {
    // Keep a tail; shift errSeen by the same amount so unseen retained
    // errors are still reported by assertConnected (never silently
    // marked seen, never double-reported beyond the clamp).
    const removed = c.errors.length - 128;
    c.errors.splice(0, removed);
    bot.errSeen = Math.max(0, (bot.errSeen ?? 0) - removed);
  }
  const active = new Set(SUP.bots.map(b => b.client.entityId));
  for (const eid of c.entities.keys()) {
    if (!active.has(eid)) c.entities.delete(eid);
  }
}
function assertConnected(bot, what) {
  if (!bot.connected || !bot.client || bot.client.closed) {
    throw new CaseFail(`${bot.name} not connected during ${what}`);
  }
  const errs = bot.client.errors || [];
  if (errs.length > (bot.errSeen ?? 0)) {
    const fresh = errs.slice(bot.errSeen ?? 0);
    bot.errSeen = errs.length;
    throw new CaseFail(`${bot.name} client errors during ${what}: ${fresh.slice(-3).join(' | ').slice(0, 300)}`);
  }
}
// Paced walking on relative move packets (<=0.45 blocks/100ms ≈ walk speed;
// large jumps would be rubber-banded by any sane anti-cheat).
// Stall recovery: the server collides the bot and corrects client pos back
// to the blocking face, so a head-on target directly behind a feet-level
// block (work-cell dirt, portal pillar) with ~zero perpendicular component
// never slides around it and the plain loop times out (soak13 relog probe:
// stuck at x=143.66 against the cell dirt at x=144, target 1.1 blocks past
// it). On a sustained no-progress stall, sidestep ~1.6 blocks perpendicular
// (real walking, both sides tried), then resume the original target — the
// detour only ever fires where the straight line has already proven stuck,
// and arrival still requires genuinely reaching the target area.
async function walkTo(bot, tx, ty, tz, timeoutMs = 60000, opts = {}) {
  const t0 = Date.now();
  const deadline = t0 + timeoutMs;
  let anchor = null;
  let anchorAt = 0;
  let detours = 0;
  while (Date.now() < deadline) {
    assertConnected(bot, 'walk');
    const p = bot.client.pos;
    const dx = tx - p.x, dy = ty - p.y, dz = tz - p.z;
    const horiz = Math.hypot(dx, dz);
    if (horiz < 0.6 && Math.abs(dy) < 1.2) return { x: p.x, y: p.y, z: p.z };
    if (!anchor || Math.hypot(p.x - anchor.x, p.z - anchor.z) >= 0.25) {
      anchor = { x: p.x, z: p.z }; anchorAt = Date.now();
    } else if (opts.allowDetour !== false && detours < 3 && Date.now() - anchorAt > 1800 && horiz >= 0.6) {
      detours++;
      const ux = dx / horiz, uz = dz / horiz;
      let sidestepped = false;
      for (const s of [1, -1]) {
        const wx = p.x + (-uz * s) * 1.6, wz = p.z + (ux * s) * 1.6;
        const budget = Math.min(12000, Math.max(0, deadline - Date.now()));
        if (budget <= 0) break;
        try { await walkTo(bot, wx, ty, wz, budget, { allowDetour: false }); sidestepped = true; break; } catch { /* try the other side */ }
      }
      anchor = null; anchorAt = Date.now();
      if (sidestepped) continue;
      // Both sidesteps blocked: fall through and keep pushing the direct
      // line until the deadline (still a loud timeout, never a pass).
    }
    let sx = dx, sz = dz;
    if (horiz > 0.45) { sx = (dx / horiz) * 0.45; sz = (dz / horiz) * 0.45; }
    const sy = Math.max(-0.55, Math.min(0.55, dy));
    bot.client.move(sx, sy, sz, true); bot.stats.actions++;
    await sleep(95);
  }
  throw new CaseFail(`${bot.name} walk timeout toward (${tx.toFixed(1)},${ty.toFixed(1)},${tz.toFixed(1)}); client pos=${JSON.stringify(bot.client.pos)}`);
}
// Timed dig: PLAYER_ACTION start, hold for the block's harvest time, finish.
// (client.breakBlock sends start+finish back-to-back, which survival
// rejects for anything but instant-break blocks; encode it split.)
// Aim the crosshair at a point (eye = feet + 1.62). The server raycasts
// place/dig/attack from the last rotation it saw; without this the bot's
// spawn yaw decides where every action lands (usually nowhere).
function aimAt(bot, tx, ty, tz) {
  const p = bot.client.pos;
  const dx = tx - p.x, dy = ty - (p.y + 1.62), dz = tz - p.z;
  const yaw = (Math.atan2(-dx, dz) * 180) / Math.PI;
  const pitch = (-Math.atan2(dy, Math.hypot(dx, dz)) * 180) / Math.PI;
  bot.client.rotate(yaw, pitch);
  bot.stats.actions++;
}
function placeAimed(bot, x, y, z, face = 1) {
  aimAt(bot, x + 0.5, y + 0.5, z + 0.5);
  bot.client.placeBlock(x, y, z, face); bot.stats.actions++;
}
function digStart(bot, x, y, z, face = 1) {
  aimAt(bot, x + 0.5, y + 0.5, z + 0.5);
  const c = bot.client; const seq = c.actionSeq++;
  c.sendPacket(SB.PLAYER_ACTION, Buffer.concat([
    encodeVarInt(0), encodeBlockPos(x, y, z), Buffer.from([face & 0xff]), encodeVarInt(seq),
  ]));
  bot.stats.actions++;
}
function digFinish(bot, x, y, z, face = 1) {
  const c = bot.client; const seq = c.actionSeq++;
  c.sendPacket(SB.PLAYER_ACTION, Buffer.concat([
    encodeVarInt(3), encodeBlockPos(x, y, z), Buffer.from([face & 0xff]), encodeVarInt(seq),
  ]));
  bot.stats.actions++;
}
async function breakBlockTimed(bot, x, y, z, holdMs = 1600) {
  digStart(bot, x, y, z);
  await sleep(holdMs);
  digFinish(bot, x, y, z);
  bot.stats.actions++;
}
function sawPlacement(client, from, cell) {
  const updates = client.blockUpdateList;
  for (let i = from; i < updates.length; i++) {
    const b = updates[i];
    if (b.x === cell.x && b.y === cell.y && b.z === cell.z && b.state > 0) return true;
  }
  return false;
}
function selectSlot(bot, slot) {
  // ServerboundSetCarriedItemPacket is an i16 big-endian slot (NOT a
  // VarInt); a 1-byte VarInt underruns the server's 2-byte read and the
  // server disconnects the bot with an internal buffer-underrun error.
  const b = Buffer.alloc(2); b.writeInt16BE(slot, 0);
  bot.client.sendPacket(SB.SET_CARRIED_ITEM, b);
  bot.heldSlot = slot;
}
function containerClick(bot, containerId, stateId, slot, button = 0, input = 0) {
  const head = Buffer.alloc(2); head.writeInt16BE(slot, 0);
  bot.client.sendPacket(SB.CONTAINER_CLICK, Buffer.concat([
    encodeVarInt(containerId), encodeVarInt(stateId), head, Buffer.from([button & 0xff]),
    encodeVarInt(input), encodeVarInt(0), Buffer.from([0]), // no changed slots, empty cursor stack
  ]));
  bot.stats.actions++;
}
function stateIdNow(bot, cid) {
  return bot.lastSetContent && bot.lastSetContent.containerId === cid ? bot.lastSetContent.stateId : 0;
}
function closeContainer(bot, cid) {
  bot.client.sendPacket(SB.CONTAINER_CLOSE, encodeVarInt(cid)); bot.stats.actions++;
}
// Open this bot's lane barrel from its north stand (barrel row is south
// of every lane; the north side is open platform). Generic 9x3 layout:
// hotbar.0 is menu slot 54. Keep that slot reserved for the dirt stack.
async function openLaneBarrel(bot, ctx, lane, tag) {
  const { x, y, z } = lane.barrel;
  bot.openCount = 0; bot.lastOpen = null; bot.lastSetContent = null;
  await walkTo(bot, x + 0.5, ctx.feetY, z - 1.6, 60000);
  await waitServerPosNear(bot, { x: x + 0.5, y: ctx.feetY, z: z - 1.6 }, 4000, `${bot.name} barrel approach (${tag})`);
  placeAimed(bot, x, y, z, 1);
  await waitFor(() => bot.lastOpen && bot.lastOpen.containerId > 0, 12000, 200, `${bot.name} OPEN_SCREEN for lane barrel (${tag})`);
  if (bot.lastOpen.windowType < 0) throw new CaseFail('OPEN_SCREEN window type unparseable');
  const cid = bot.lastOpen.containerId;
  await waitFor(() => bot.lastSetContent?.containerId === cid, 8000, 150, `${bot.name} container content state (${tag})`);
  return cid;
}
const TAGGED_N = 7;
// Fixture provisioning only (same pattern as the existing dirt/ender
// provisioning): use an empty slot, never replace real pickups from combat.
// Every actual move afterwards is a real GUI click proven by server counts.
async function provisionTagged(bot, lane) {
  const stacks = await inventoryStacks(bot.name);
  if (taggedIn(stacks, lane.idx)) throw new CaseFail(`${bot.name} has a leftover tagged stack`);
  let slot = 1;
  while (slot <= 8 && stacks.some(s => s.slot === slot)) slot++;
  if (slot > 8) throw new CaseFail(`${bot.name} has no free hotbar slot for container test: ${JSON.stringify(stacks)}`);
  await rconCmd(`item replace entity ${bot.name} hotbar.${slot} with minecraft:emerald[minecraft:custom_data=${soaklaneMarker(lane.idx)}] ${TAGGED_N}`,
    { quiet: true, expectRe: /replaced/i });
  const count = await slotItemCount(`entity ${bot.name}`, `hotbar.${slot}`, 'minecraft:emerald', soaklaneFilter(lane.idx));
  if (count !== TAGGED_N) throw new CaseFail(`${bot.name} tagged hotbar.${slot} count=${count} after provision (wanted ${TAGGED_N})`);
  selectSlot(bot, slot);
  await waitSelectedItem(bot, slot, 'minecraft:emerald', { timeoutMs: 3000, what: 'tagged fixture selection' });
  return slot;
}
async function clearTaggedFromPlayer(bot, lane) {
  for (const s of await inventoryStacks(bot.name)) {
    if (s.id === 'minecraft:emerald' && s.soaklane === lane && s.slot !== null && s.slot >= 0 && s.slot <= 35) {
      const slotName = s.slot < 9 ? `hotbar.${s.slot}` : `inventory.${s.slot}`;
      await rconCmd(`item replace entity ${bot.name} ${slotName} with minecraft:air`, { quiet: true });
    }
  }
}
async function clearTaggedFromBarrel(lane) {
  for (const s of await blockStacks(lane.barrel)) {
    if (s.id === 'minecraft:emerald' && s.soaklane === lane.idx && s.slot !== null && s.slot >= 0 && s.slot <= 26) {
      await rconCmd(`item replace block ${lane.barrel.x} ${lane.barrel.y} ${lane.barrel.z} container.${s.slot} with minecraft:air`, { quiet: true });
    }
  }
}
// Withdraw any of this lane's tagged stack still in the barrel through
// the real GUI (used by the stale-click case to restore the fixture).
async function restoreTaggedFromBarrel(bot, ctx, lane) {
  for (let attempt = 0; attempt < 3; attempt++) {
    const stacks = await blockStacks(lane.barrel);
    if (taggedIn(stacks, lane.idx) === 0) return;
    const slot = stacks.find((s) => s.id === 'minecraft:emerald' && s.soaklane === lane.idx)?.slot;
    if (slot === null || slot === undefined || slot < 0 || slot > 26) {
      throw new CaseFail(`${bot.name} barrel tagged stack has unparseable slot=${slot}`);
    }
    const cid = await openLaneBarrel(bot, ctx, lane, 'restore');
    containerClick(bot, cid, stateIdNow(bot, cid), slot, 0, 1);
    await sleep(800);
    closeContainer(bot, cid);
    await sleep(500);
    assertConnected(bot, 'tagged restore');
  }
}

// Between-cycle dirt provisioning (see header): restock hotbar.0 to a
// full plain dirt stack with explicit counts. Transfers plain dirt
// from other inventory slots first (each source shrunk/cleared by the
// exact planned amount), then creates only the remaining shortfall.
// Refuses — inventory untouched, case failure — when hotbar.0 holds an
// unrecognized stack or the cursor carries an item. Afterwards the
// server is re-read and must prove: slot0 = 64 plain dirt, plain-dirt
// total grew by exactly the created count, and every non-plain stack
// is fingerprint-identical. Metrics count only verified operations.
async function provisionDirtForBot(bot) {
  assertConnected(bot, 'dirt provisioning');
  if (bot.cursorPresent) throw new CaseFail(`${bot.name} dirt provisioning refused: cursor holds an item`);
  const before = await inventoryStacks(bot.name);
  const beforePlain = plainItemTotal(before);
  const plan = planDirtProvision(before);
  if (plan.refuse) throw new CaseFail(`${bot.name} dirt provisioning refused: ${plan.refuse} (inventory untouched)`);
  if (plan.kind === 'full') return plan;
  const fingerprint = (stacks) => stacks.filter((s) => !isPlainItemStack(s))
    .map((s) => `${s.slot}:${s.id}x${s.count}:${s.soaklane}:${s.hasComponents}`).sort().join(',');
  const otherBefore = fingerprint(before);
  for (const t of plan.transfers) {
    const slotName = t.slot < 9 ? `hotbar.${t.slot}` : `inventory.${t.slot}`;
    await rconCmd(`item replace entity ${bot.name} ${slotName} with ${t.remaining > 0 ? `minecraft:dirt ${t.remaining}` : 'minecraft:air'}`, { quiet: true });
  }
  const finalCount = plan.current + plan.moved + plan.create; // === 64 by plan invariant
  await rconCmd(`item replace entity ${bot.name} hotbar.0 with minecraft:dirt ${finalCount}`, { quiet: true });
  const after = await inventoryStacks(bot.name);
  const slot0 = after.filter((s) => s.slot === 0);
  const afterPlain = plainItemTotal(after);
  if (slot0.length !== 1 || !isPlainItemStack(slot0[0]) || slot0[0].count !== finalCount ||
      afterPlain !== beforePlain + plan.create || fingerprint(after) !== otherBefore) {
    throw new CaseFail(`${bot.name} dirt provisioning verification failed: kind=${plan.kind} current=${plan.current} moved=${plan.moved} create=${plan.create} beforePlain=${beforePlain} afterPlain=${afterPlain} slot0=${JSON.stringify(slot0)} nonPlainUntouched=${fingerprint(after) === otherBefore}`);
  }
  report.metrics.dirt_provisioned_items += plan.create;
  report.metrics.dirt_transferred_items += plan.moved;
  report.metrics.dirt_provision_events++;
  if (plan.current === 0) report.metrics.dirt_empty_provisions++;
  return plan;
}

// ------------------------------------------------------------------ cases --
async function casePlaceBreak(bot, ctx) {
  const cell = ctx.cellFor(bot);
  assertConnected(bot, 'place/break');
  await walkTo(bot, cell.x - 1.5, ctx.feetY, cell.z + 0.5, 45000);
  await waitServerPosNear(bot, { x: cell.x - 1.5, y: ctx.feetY, z: cell.z + 0.5 }, 4000, `${bot.name} place approach`);
  await rconCmd(`setblock ${cell.x} ${cell.y} ${cell.z} minecraft:air`, { quiet: true });
  await clearItemDropsNear(cell.x, cell.y, cell.z, 2, `${bot.name} place-break clear`);
  selectSlot(bot, 0);
  await waitSelectedItem(bot, 0, 'minecraft:dirt', { timeoutMs: 3000, what: `${bot.name} place-break selection` });
  // Click the SUPPORT block below the cell (face up) so the placed block
  // lands in the cell itself; clicking the (air) cell itself is rejected.
  const observer = ctx.bots[(bot.idx + 1) % ctx.bots.length];
  const from = observer.client.blockUpdateList.length;
  placeAimed(bot, cell.x, cell.y - 1, cell.z, 1);
  await waitBlock(cell.x, cell.y, cell.z, 'minecraft:dirt', true, 10000, `${bot.name} place`);
  try {
    if (observer !== bot) {
      await waitFor(() => sawPlacement(observer.client, from, cell), 8000, 150, `${observer.name} seeing placed block`);
    }
  } finally {
    // A missing notification must not leave an obstacle in the next walking test.
    await breakBlockTimed(bot, cell.x, cell.y, cell.z);
    await waitBlock(cell.x, cell.y, cell.z, 'minecraft:air', true, 10000, `${bot.name} break`);
    // Kill the dirt drop before pickup delay elapses so no later walk can
    // collect it and shift another case's dirt baseline (63 -> 64).
    await clearItemDropsNear(cell.x, cell.y, cell.z, 3, `${bot.name} place-break drop cleanup`);
  }
}
async function caseTowerBorder(bot, ctx) {
  // Stack 3 high on THIS lane's chunk-border column, verify each layer
  // by oracle, then dig back out (section/chunk edge churn). The column
  // is per-lane, so the tower can never be mistaken for a neighbour's.
  const lane = ctx.laneFor(bot);
  const bx = lane.borderX, bz = lane.laneZ;
  await walkTo(bot, bx - 1.5, ctx.feetY, bz + 0.5, 45000);
  await waitServerPosNear(bot, { x: bx - 1.5, y: ctx.feetY, z: bz + 0.5 }, 4000, `${bot.name} tower approach`);
  await clearItemDropsNear(bx, ctx.groundY + 2, bz, 4, `${bot.name} tower clear`);
  for (let lvl = 0; lvl < 3; lvl++) {
    const y = ctx.groundY + 1 + lvl;
    await rconCmd(`setblock ${bx} ${y} ${bz} minecraft:air`, { quiet: true });
    selectSlot(bot, 0);
    await waitSelectedItem(bot, 0, 'minecraft:dirt', { timeoutMs: 3000, what: `${bot.name} tower layer ${lvl} selection` });
    placeAimed(bot, bx, y - 1, bz, 1);
    await waitBlock(bx, y, bz, 'minecraft:dirt', true, 10000, `${bot.name} tower layer ${lvl}`);
  }
  for (let lvl = 2; lvl >= 1; lvl--) {
    const y = ctx.groundY + 1 + lvl;
    await breakBlockTimed(bot, bx, y, bz);
    await waitBlock(bx, y, bz, 'minecraft:air', true, 10000, `${bot.name} tower dig layer ${lvl}`);
    await clearItemDropsNear(bx, y, bz, 3, `${bot.name} tower drop layer ${lvl}`);
  }
  await breakBlockTimed(bot, bx, ctx.groundY + 1, bz);
  await waitBlock(bx, ctx.groundY + 1, bz, 'minecraft:air', true, 10000, `${bot.name} tower dig base`);
  await clearItemDropsNear(bx, ctx.groundY + 1, bz, 3, `${bot.name} tower drop base`);
}
async function caseMovement(bot, ctx, dirSign) {
  const lane = ctx.laneFor(bot);
  // Isolated lane invariant: the leg runs on this bot's own row, proved
  // by the oracle z at the end — never on whatever row a previous case
  // left the bot on (where it could cross another lane's cell/barrel).
  await walkTo(bot, bot.client.pos.x, ctx.feetY, lane.laneZ + 0.5, 60000);
  const start = await entityPos(bot.name);
  if (Math.abs(start.z - (lane.laneZ + 0.5)) > 2.5) {
    throw new CaseFail(`${bot.name} oracle z=${start.z.toFixed(1)} not on lane row ${lane.laneZ} before movement leg`);
  }
  const dist = 40;
  // The straight walking lanes terminate before the ender chest on the
  // west side and the portal's west pillar on the east side.
  const clampX = (x) => Math.max(ctx.ender.x + 2, Math.min(ctx.portal.x - 4, x));
  let targetX = clampX(start.x + dirSign * dist);
  if (Math.abs(targetX - start.x) < 24) targetX = clampX(start.x - dirSign * dist);
  if (Math.abs(targetX - start.x) < 24) {
    throw new CaseFail(`${bot.name} arena too short for a 24+ block leg (x0=${ctx.x0} x1=${ctx.x1} pos=${start.x.toFixed(1)})`);
  }
  const target = { x: targetX, y: ctx.feetY, z: start.z };
  const dirSignEff = Math.sign(target.x - start.x);
  const chunkBefore = Math.floor(start.x / 16);
  await walkTo(bot, target.x, target.y, target.z, 90000);
  const end = await entityPos(bot.name);
  const moved = (end.x - start.x) * dirSignEff;
  const legLen = Math.abs(target.x - start.x);
  if (moved < legLen * 0.55) {
    throw new CaseFail(`${bot.name} oracle Pos moved only ${moved.toFixed(1)} blocks (start ${start.x.toFixed(1)} -> ${end.x.toFixed(1)}, wanted >=${(legLen * 0.55).toFixed(1)} toward ${target.x.toFixed(1)})`);
  }
  if (Math.floor(end.x / 16) === chunkBefore && legLen >= 20) {
    throw new CaseFail(`${bot.name} did not cross a chunk border (x ${start.x.toFixed(1)} -> ${end.x.toFixed(1)})`);
  }
  if (Math.abs(end.z - (lane.laneZ + 0.5)) > 2.5) {
    throw new CaseFail(`${bot.name} oracle z drifted off lane row ${lane.laneZ}: z=${end.z.toFixed(1)}`);
  }
  report.metrics.chunk_crossings++;
}
async function caseChat(sender, ctx, token) {
  for (const b of ctx.bots) b.client.chatMessages.length = 0;
  sender.client.chat(token); sender.stats.actions++;
  for (const b of ctx.bots) {
    if (b === sender) continue;
    await waitFor(() => b.client.chatMessages.some((m) => m.includes(token)), 15000, 200, `${b.name} receiving chat token`);
  }
}
async function casePvp(attacker, victim, ctx) {
  await walkTo(attacker, victim.client.pos.x - 1.2, ctx.feetY, victim.client.pos.z, 45000);
  await walkTo(victim, victim.client.pos.x, ctx.feetY, victim.client.pos.z + 2.5, 30000);
  // After a reconnect the old entity can still have the same UUID in
  // the observer's cache. Require the current login's numeric ID.
  const targetId = victim.client.entityId;
  await waitFor(() => attacker.client.entities.get(targetId)?.uuid.replaceAll('-', '') === victim.uuidHex,
    10000, 250, `${attacker.name} tracking ${victim.name} as ${targetId}`);
  victim.client.hurtEvents.length = 0;
  const hpBefore = victim.client.health;
  for (let i = 0; i < 6; i++) {
    const target = await entityPos(victim.name);
    const from = await entityPos(attacker.name);
    if (Math.hypot(target.x - from.x, target.z - from.z) > 2.2) {
      await walkTo(attacker, target.x - 1.2, ctx.feetY, target.z, 20000);
    }
    aimAt(attacker, target.x, target.y + 0.9, target.z);
    attacker.client.attack(targetId); attacker.stats.actions++;
    await sleep(350);
    if (victim.client.hurtEvents.some(h => h.entityId === targetId) || victim.client.health < hpBefore) break;
  }
  const hit = victim.client.hurtEvents.some(h => h.entityId === targetId) || victim.client.health < hpBefore;
  if (!hit) throw new CaseFail(`PvP: ${victim.name} showed no hurt event / health drop after ${attacker.name} attacks (hp ${hpBefore} -> ${victim.client.health})`);
  // (hit path falls through to heal below)
  // Heal back so repeated cycles start from full health in any gamemode.
  // (Creative victims never drop below 20, so this is already satisfied.)
  await rconCmd(`effect give ${victim.name} minecraft:instant_health 1 5`, { quiet: true });
  try {
    await waitFor(() => victim.client.health >= 19.9, 8000, 250, `${victim.name} health restore`);
  } catch {
    if (victim.client.health < 19.9) {
      throw new CaseFail(`PvP: ${victim.name} health not restored (hp=${victim.client.health})`);
    }
  }
}
async function caseMob(bot, ctx) {
  const p = await entityPos(bot.name);
  const selector = '@e[type=minecraft:pig,tag=soakpig,limit=1]';
  const sx = Math.floor(p.x + 2.5), sy = Math.round(p.y), sz = Math.floor(p.z);
  await rconCmd(`summon minecraft:pig ${sx} ${sy} ${sz} {Tags:["soakpig"],NoAI:1b,PersistenceRequired:1b}`,
    { expectRe: /summoned/i });
  try {
    // Match the exact UUID, never a nearby dropped item or another mob.
    const reply = await rconCmd(`data get entity ${selector} UUID`);
    const words = /\[I;\s*(-?\d+),\s*(-?\d+),\s*(-?\d+),\s*(-?\d+)\]/i.exec(reply);
    if (!words) throw new CaseFail(`unreadable summoned UUID: ${reply}`);
    const uuid = words.slice(1).map(w => (Number(w) >>> 0).toString(16).padStart(8, '0')).join('');
    const pigEid = await waitFor(() => {
      for (const [eid, ent] of bot.client.entities) {
        if (ent.uuid.replaceAll('-', '') === uuid) return eid;
      }
    }, 10000, 100, `${bot.name} seeing pig ${uuid}`);
    const hp0 = await entityHealth(selector);
    bot.client.hurtEvents.length = 0;
    let distance = 0;
    for (let i = 0; i < 6; i++) {
      const pig = await entityPos(selector);
      const from = await entityPos(bot.name);
      distance = Math.hypot(pig.x - from.x, pig.z - from.z);
      if (distance > 2.2) {
        await walkTo(bot, pig.x - 1.2, ctx.feetY, pig.z, 15000);
      }
      aimAt(bot, pig.x, pig.y + 0.4, pig.z);
      bot.client.attack(pigEid); bot.stats.actions++;
      await sleep(450);
      if (await entityHealth(selector) < hp0 || bot.client.hurtEvents.some(h => h.entityId === pigEid)) return;
    }
    throw new CaseFail(`no damage to pig ${pigEid}, health=${hp0}, distance=${distance.toFixed(2)}`);
  } finally {
    await rconCmd(`kill ${selector}`, { quiet: true });
  }
}
async function caseEnderChest(bot, ctx) {
  const { x, y, z } = ctx.ender;
  // Ender contents live on the PLAYER (EnderItems), not in block-entity
  // data — `data get block` on the chest itself has no Items either side,
  // so the roundtrip below moves a real stack through the GUI and reads
  // the result back with `data get entity ... EnderItems/SelectedItem`.
  if (!(await blockIs(x, y, z, 'minecraft:ender_chest'))) {
    throw new CaseFail(`ender chest block missing at (${x},${y},${z})`);
  }
  await clearArenaDrops(ctx);
  // No unconditional restock here: hotbar.0 must already hold a
  // recognized plain dirt stack (between-cycle provisioning owns
  // restocking). Capture exact plain-dirt totals up front so deposit
  // and withdraw are proven by conservation, not presence substrings.
  const enderStacks = () => stacksFrom(`data get entity ${bot.name} EnderItems`, `EnderItems of ${bot.name}`);
  const invBefore = await inventoryStacks(bot.name);
  const slot0Before = invBefore.filter((s) => s.slot === 0);
  if (slot0Before.length !== 1 || !isPlainItemStack(slot0Before[0])) {
    throw new CaseFail(`${bot.name} ender case needs a recognized plain dirt stack in hotbar.0 (got ${JSON.stringify(slot0Before)}); provisioning owns restocking and never replaces unrecognized stacks`);
  }
  const dirtBefore = slot0Before[0].count;
  const playerPlainBefore = plainItemTotal(invBefore);
  const enderPlainBefore = plainItemTotal(await enderStacks());
  selectSlot(bot, 0);
  // Approach from the nearer long side: walking straight at the chest's
  // x-column collides with the (solid) chest block itself.
  const fromSouth = bot.client.pos.z >= z;
  await walkTo(bot, x + 0.5, ctx.feetY, fromSouth ? z + 2.5 : z - 2.5, 45000);
  // Stand off just outside the chest's z face (never target its cell).
  await walkTo(bot, x + 0.5, ctx.feetY, fromSouth ? z + 1.6 : z - 0.6, 45000);
  await waitServerPosNear(bot, { x: x + 0.5, y: ctx.feetY, z: fromSouth ? z + 1.6 : z - 0.6 }, 4000, `${bot.name} ender chest approach`);
  // Generic 9x3 menu layout (ender_chest_menu): locals 0..26, player main
  // 27..53, hotbar 54..62 — hotbar.0 is menu slot 54.
  const HOTBAR0 = 54;
  async function openChest(tag) {
    bot.openCount = 0; bot.lastOpen = null; bot.lastSetContent = null;
    placeAimed(bot, x, y, z, 1);
    await waitFor(() => bot.lastOpen && bot.lastOpen.containerId > 0, 12000, 200, `${bot.name} OPEN_SCREEN for ender chest (${tag})`);
    if (bot.lastOpen.windowType < 0) throw new CaseFail('OPEN_SCREEN window type unparseable');
    const cid = bot.lastOpen.containerId;
    await waitFor(() => bot.lastSetContent?.containerId === cid, 5000, 150, `${bot.name} container content state (${tag})`);
    return cid;
  }
  const stateIdNow = (cid) => (bot.lastSetContent && bot.lastSetContent.containerId === cid ? bot.lastSetContent.stateId : 0);
  // Session 1: shift-click (QUICK_MOVE) the dirt stack into the ender chest.
  let cid = await openChest('deposit');
  containerClick(bot, cid, stateIdNow(cid), HOTBAR0, 0, 1);
  await sleep(800);
  bot.client.sendPacket(SB.CONTAINER_CLOSE, encodeVarInt(cid)); bot.stats.actions++;
  await sleep(500);
  assertConnected(bot, 'ender chest deposit');
  await waitCount(async () => plainItemTotal(await enderStacks()), enderPlainBefore + dirtBefore, 10000, `${bot.name} ender plain dirt after deposit`);
  const invAfterDeposit = await inventoryStacks(bot.name);
  if (plainItemTotal(invAfterDeposit) !== playerPlainBefore - dirtBefore) {
    throw new CaseFail(`${bot.name} player plain dirt after ender deposit: total=${plainItemTotal(invAfterDeposit)} (wanted ${playerPlainBefore - dirtBefore} = ${playerPlainBefore} - deposited ${dirtBefore})`);
  }
  if (invAfterDeposit.some((s) => s.slot === 0)) {
    throw new CaseFail(`${bot.name} hotbar.0 still holds a stack after ender deposit (expected empty; duplicated?)`);
  }
  // Session 2: shift-click it back out and prove it is in hand again.
  cid = await openChest('withdraw');
  containerClick(bot, cid, stateIdNow(cid), 0, 0, 1);
  await sleep(800);
  bot.client.sendPacket(SB.CONTAINER_CLOSE, encodeVarInt(cid)); bot.stats.actions++;
  await sleep(500);
  assertConnected(bot, 'ender chest withdraw');
  // Quick-move out of the chest lands somewhere in the player
  // inventory (not necessarily the selected hotbar slot): prove the
  // exact totals server-side first, then restore the held provision
  // through the same explicit-count provisioning used between cycles
  // (transfer back from recognized plain stacks, counted in metrics;
  // never an unconditional replace, never over unrecognized stacks).
  await waitCount(async () => plainItemTotal(await enderStacks()), enderPlainBefore, 10000, `${bot.name} ender plain dirt after withdraw`);
  const invAfterWithdraw = await inventoryStacks(bot.name);
  if (plainItemTotal(invAfterWithdraw) !== playerPlainBefore) {
    throw new CaseFail(`${bot.name} player plain dirt after ender withdraw: total=${plainItemTotal(invAfterWithdraw)} (wanted ${playerPlainBefore}; lost or duplicated in GUI roundtrip)`);
  }
  selectSlot(bot, 0);
  await provisionDirtForBot(bot);
  const held = await rconCmd(`data get entity ${bot.name} SelectedItem`, { quiet: true }).catch((e) => `ERR ${e.message}`);
  if (!held.includes('minecraft:dirt')) {
    throw new CaseFail(`${bot.name} dirt not in selected hotbar after restore: ${held.slice(0, 300)}`);
  }
  if (!(await blockIs(x, y, z, 'minecraft:ender_chest'))) {
    throw new CaseFail('ender chest block lost during GUI roundtrip');
  }
}
// Exact-name, LIVE-login peer lookup. findPlayerBySubstring('smpb1') also
// matches smpb10..smpb15, which is wrong at --bots 10+. snapshotPlayers()
// is worse after a relog: the peer client keeps the dead login's entity
// (same uuid, old eid, frozen pos — no REMOVE_ENTITIES handling prunes it
// mid-case) and its first-match scan returns that stale entry forever, so
// a peer-tracking probe waits on an entity that can never move (soak13
// identity-sweep: smpb9 really walked, peer snapshot stayed on the old
// eid, `now.entityId === seen.entityId` could never become true while
// moving). Key on the bot's CURRENT login entityId (as casePvp does) and
// verify the uuid, so a reused-eid / stale-cache entry can never satisfy
// the probe — the peer must genuinely track the new login.
function peerSeesBot(peer, bot) {
  const eid = bot.client?.entityId;
  if (eid === null || eid === undefined || eid < 0) return null;
  const ent = peer.client.entities.get(eid);
  if (!ent || ent.uuid.replaceAll('-', '') !== bot.uuidHex) return null;
  const name = peer.client.players.get(ent.uuid) ?? bot.name;
  if (name.toLowerCase() !== bot.name.toLowerCase()) return null;
  return { uuid: ent.uuid, name, entityId: eid, x: ent.x, y: ent.y, z: ent.z };
}
// Live peer-tracking probe shared by identity-sweep and relog-persistence:
// after a relog the peer must (a) hold the bot's new-login entity, (b) move
// it >1 block when the bot really walks, and (c) agree with the RCON oracle
// both before (baseline is the live entity, not a lagging spawn snapshot)
// and after (server-side Pos really moved >1 block the same way). The walk
// goes AWAY from this lane's work cell: the cell block sits at feet level
// on the lane row (cell.x, laneZ) and in caseRelog a dirt marker is
// deliberately still placed there across the relog, so the old blind
// `pos.x + 2` walked east straight into that block's west face and timed
// out at x=cell.x-0.34 (soak13 smpb0). Away-from-cell along the row is
// open platform in both directions (home stand is cell.x-1.5; a bot east
// of the cell walks further east, never through it).
async function probePeerLiveTracking(peer, bot, ctx, lane, label) {
  const seen = await waitFor(() => peerSeesBot(peer, bot), 20000, 250, `peer seeing ${bot.name} ${label}`);
  if (seen.uuid.replaceAll('-', '') !== bot.uuidHex) {
    throw new CaseFail(`${bot.name} peer uuid ${seen.uuid} != expected ${bot.uuidHex} ${label}`);
  }
  // Baseline freshness: the peer's live entity must catch up to the
  // oracle position before we sample x0, otherwise x0 is a spawn/lag
  // snapshot and the >1-block delta measures catch-up, not tracking.
  let oracle0 = await entityPos(bot.name);
  {
    const t0 = Date.now(); let now = seen;
    while (Date.now() - t0 < 8000) {
      now = peerSeesBot(peer, bot) ?? now;
      if (Math.hypot(now.x - oracle0.x, now.z - oracle0.z) <= 2) break;
      await sleep(250);
    }
    if (Math.hypot(now.x - oracle0.x, now.z - oracle0.z) > 2) {
      throw new CaseFail(`${bot.name} peer live entity (${now.x.toFixed(1)},${now.z.toFixed(1)}) not tracking oracle pos (${oracle0.x.toFixed(1)},${oracle0.z.toFixed(1)}) ${label}`);
    }
    oracle0 = await entityPos(bot.name);
  }
  const baseline = peerSeesBot(peer, bot) ?? seen;
  const dir = bot.client.pos.x <= lane.cell.x ? -1 : 1;
  const startX = bot.client.pos.x;
  await walkTo(bot, startX + dir * 3, ctx.feetY, bot.client.pos.z, 30000);
  let last = null;
  const t0 = Date.now();
  while (Date.now() - t0 < 20000) {
    last = peerSeesBot(peer, bot);
    if (last && last.entityId === seen.entityId && (last.x - baseline.x) * dir > 1.0) break;
    await sleep(250);
  }
  if (!last || last.entityId !== seen.entityId || (last.x - baseline.x) * dir <= 1.0) {
    const oracleNow = await entityPos(bot.name).catch(() => null);
    throw new CaseFail(
      `peer live-tracking ${bot.name} movement ${label}: peer eid=${last?.entityId} x=${last?.x?.toFixed?.(2)} ` +
      `(baseline x=${baseline.x.toFixed(2)} eid=${seen.entityId}, dir=${dir}); ` +
      `bot client pos=${JSON.stringify(bot.client.pos)} oracle=${JSON.stringify(oracleNow)}`);
  }
  // Latched server-side proof: the oracle Pos itself moved with the walk.
  const oracle1 = await entityPos(bot.name);
  if ((oracle1.x - oracle0.x) * dir <= 1.0) {
    throw new CaseFail(`${bot.name} oracle Pos did not move >1 block during peer-tracking walk ${label}: ${oracle0.x.toFixed(1)} -> ${oracle1.x.toFixed(1)} (dir=${dir})`);
  }
  return last;
}
async function relogBot(bot, why) {
  bot.intendedClose = true;
  try { bot.client.close(); } catch { /* ignore */ }
  await sleep(1500);
  await reconnectBot(bot, why);
}
// Lane container conservation: this lane's tagged hotbar stack is
// shift-clicked into this lane's barrel and back through the real GUI.
// Server totals (parsed SNBT + execute-if-items, two independent
// answers) must account for all 7 items at every step — in the barrel,
// out of the player, back in the player, and still there after a relog —
// while the sibling lane's barrel with this lane's tag stays at 0
// (negative control: no cross-lane leakage) and hotbar.0 dirt is
// byte-for-byte untouched.
async function caseLaneContainer(bot, ctx) {
  const lane = ctx.laneFor(bot);
  const sibling = ctx.bots[(bot.idx + 1) % ctx.bots.length];
  const hasSibling = sibling !== bot;
  const siblingLane = ctx.laneFor(sibling);
  await clearArenaDrops(ctx);
  const dirt0Before = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
  const slot0Start = plainDirtSlot(await inventoryStacks(bot.name), 0);
  if (!slot0Start || slot0Start.count !== dirt0Before) {
    throw new CaseFail(`${bot.name} lane container start fixture invalid: hotbar.0=${dirt0Before} slot0=${JSON.stringify(slot0Start)}`);
  }
  const siblingOwnBefore = taggedIn(await blockStacks(siblingLane.barrel), sibling.idx);
  try {
    const slot = await provisionTagged(bot, lane);
    const total0 = taggedIn(await inventoryStacks(bot.name), lane.idx);
    if (total0 !== TAGGED_N) throw new CaseFail(`${bot.name} tagged player total=${total0} after provision (wanted exactly ${TAGGED_N}; a leftover from a failed cycle would show here)`);
    if (taggedIn(await blockStacks(lane.barrel), lane.idx) !== 0) {
      throw new CaseFail(`${bot.name} lane barrel already holds its tagged stack before deposit`);
    }
    // Deposit: shift-click (QUICK_MOVE) the tagged stack into the barrel.
    let cid = await openLaneBarrel(bot, ctx, lane, 'deposit');
    containerClick(bot, cid, stateIdNow(bot, cid), GENERIC_MENU_HOTBAR0 + slot, 0, 1);
    report.metrics.container_moves++;
    await sleep(800);
    closeContainer(bot, cid);
    await sleep(500);
    assertConnected(bot, 'lane container deposit');
    await waitCount(async () => taggedIn(await blockStacks(lane.barrel), lane.idx), TAGGED_N, 10000, `${bot.name} barrel tagged after deposit`);
    const hotbarAfter = await slotItemCount(`entity ${bot.name}`, `hotbar.${slot}`, 'minecraft:emerald', soaklaneFilter(lane.idx));
    if (hotbarAfter !== 0) throw new CaseFail(`${bot.name} tagged hotbar.${slot} still ${hotbarAfter} after deposit (duplicate?)`);
    if (taggedIn(await inventoryStacks(bot.name), lane.idx) !== 0) {
      throw new CaseFail(`${bot.name} tagged stack duplicated in player inventory after deposit`);
    }
    if (bot.cursorPresent) throw new CaseFail(`${bot.name} cursor still holds an item after deposit+close`);
    // Sibling negative control: my tag must not appear in the next lane's
    // barrel, and the sibling's own tagged total must not have moved.
    // (Skipped only for a direct 1-bot run, where there is no sibling.)
    if (hasSibling) {
      const siblingStacks = await blockStacks(siblingLane.barrel);
      if (taggedIn(siblingStacks, lane.idx) !== 0) {
        throw new CaseFail(`${bot.name} tagged stack leaked into sibling lane barrel (${sibling.name})`);
      }
      if (taggedIn(siblingStacks, sibling.idx) !== siblingOwnBefore) {
        throw new CaseFail(`${sibling.name} barrel own-tag total changed during ${bot.name} deposit (${siblingOwnBefore} -> ${taggedIn(siblingStacks, sibling.idx)})`);
      }
    }
    // Withdraw: shift-click the parsed barrel slot back to the player.
    const barrelSlot = (await blockStacks(lane.barrel)).find((s) => s.id === 'minecraft:emerald' && s.soaklane === lane.idx)?.slot;
    if (!Number.isInteger(barrelSlot) || barrelSlot < 0 || barrelSlot > 26) {
      throw new CaseFail(`${bot.name} barrel tagged slot unparseable (slot=${barrelSlot})`);
    }
    cid = await openLaneBarrel(bot, ctx, lane, 'withdraw');
    containerClick(bot, cid, stateIdNow(bot, cid), barrelSlot, 0, 1);
    report.metrics.container_moves++;
    await sleep(800);
    closeContainer(bot, cid);
    await sleep(500);
    assertConnected(bot, 'lane container withdraw');
    await waitCount(async () => taggedIn(await blockStacks(lane.barrel), lane.idx), 0, 10000, `${bot.name} barrel tagged after withdraw`);
    const backTotal = taggedIn(await inventoryStacks(bot.name), lane.idx);
    if (backTotal !== TAGGED_N) throw new CaseFail(`${bot.name} tagged player total=${backTotal} after withdraw (wanted ${TAGGED_N})`);
    if (bot.cursorPresent) throw new CaseFail(`${bot.name} cursor still holds an item after withdraw+close`);
    // Restore the dirt selection before disconnecting. Verify the actual
    // hotbar.0 stack AND the server-side selection (SelectedItemSlot +
    // SelectedItem), then cross-check the independent execute-if-items
    // oracle: a zero there is reported alongside contents/selection, never
    // assumed to be loss on its own.
    const slot0BeforeRelog = plainDirtSlot(await inventoryStacks(bot.name), 0);
    if (!slot0BeforeRelog || slot0BeforeRelog.count !== dirt0Before) {
      throw new CaseFail(`${bot.name} hotbar.0 dirt before container relog: slot0=${JSON.stringify(slot0BeforeRelog)} (wanted plain dirt x${dirt0Before})`);
    }
    selectSlot(bot, 0);
    const sel = await waitSelectedItem(bot, 0, 'minecraft:dirt', {
      count: dirt0Before, timeoutMs: 5000, what: 'selected dirt before container relog',
    });
    if (!isPlainItemStack(sel.stack, 'minecraft:dirt')) {
      throw new CaseFail(`${bot.name} selected stack before container relog is not plain dirt: ${JSON.stringify(sel.stack)}`);
    }
    await relogBot(bot, 'lane container relog');
    report.metrics.container_relogs++;
    const reloggedTotal = taggedIn(await inventoryStacks(bot.name), lane.idx);
    if (reloggedTotal !== TAGGED_N) throw new CaseFail(`${bot.name} tagged player total=${reloggedTotal} after relog (wanted ${TAGGED_N})`);
    const dirt0After = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
    if (dirt0After !== dirt0Before) throw new CaseFail(`${bot.name} hotbar.0 dirt changed across container roundtrip+relog (${dirt0Before} -> ${dirt0After})`);
    report.metrics.container_items_conserved += TAGGED_N;
  } finally {
    // Fixture hygiene only, after every assertion above: remove this
    // lane's tagged stack wherever it sits so the next cycle starts
    // from the same provisioned state. A failure here must not mask
    // the case outcome, hence the guarded best-effort cleanup.
    await clearTaggedFromPlayer(bot, lane.idx).catch(() => {});
    await clearTaggedFromBarrel(lane).catch(() => {});
    selectSlot(bot, 0);
  }
}
// Stale container click: send a QUICK_MOVE click carrying a stateId the
// server has never issued for this menu (what a lagged/desynced client
// sends). Vanilla semantics (ServerGamePacketListenerImpl): the click is
// applied, then a full ContainerSetContent resync with the CURRENT
// stateId must follow. The invariant proved here is therefore not
// rejection but: (1) a fresh-state SetContent arrives after the stale
// click, (2) the tagged stack is neither lost nor duplicated across
// player+barrel+cursor combined, (3) the same move with the current
// stateId (positive control) still works afterwards.
async function caseStaleClick(bot, ctx) {
  const lane = ctx.laneFor(bot);
  await clearArenaDrops(ctx);
  const dirt0Before = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
  try {
    const slot = await provisionTagged(bot, lane);
    if (taggedIn(await blockStacks(lane.barrel), lane.idx) !== 0) {
      throw new CaseFail(`${bot.name} lane barrel not empty before stale-click case`);
    }
    const cid = await openLaneBarrel(bot, ctx, lane, 'stale');
    const staleState = stateIdNow(bot, cid) + 997;
    const opening = bot.lastSetContent;
    try {
      containerClick(bot, cid, staleState, GENERIC_MENU_HOTBAR0 + slot, 0, 1);
      report.metrics.stale_clicks++;
      await waitFor(() => bot.lastSetContent !== opening && bot.lastSetContent?.containerId === cid &&
        bot.lastSetContent.stateId !== staleState,
        8000, 150, `${bot.name} fresh-state ContainerSetContent after stale click`);
      report.metrics.stale_resyncs++;
    } finally {
      closeContainer(bot, cid);
    }
    await sleep(500);
    assertConnected(bot, 'stale container click');
    const inPlayer = taggedIn(await inventoryStacks(bot.name), lane.idx);
    const inBarrel = taggedIn(await blockStacks(lane.barrel), lane.idx);
    // A quick-move should not put anything on the cursor. A nonempty
    // cursor alone cannot prove either the item type or the stack size.
    if (bot.cursorPresent || inPlayer + inBarrel !== TAGGED_N) {
      throw new CaseFail(`${bot.name} tagged total after stale click: player=${inPlayer} barrel=${inBarrel} cursorPresent=${bot.cursorPresent} (wanted sum ${TAGGED_N})`);
    }
    // Positive control + restore through the GUI, then fixture cleanup.
    await restoreTaggedFromBarrel(bot, ctx, lane);
    const restored = taggedIn(await inventoryStacks(bot.name), lane.idx);
    // The stack may legitimately be on the cursor if close did not flush
    // it; a second close-path check via close already happened in restore.
    if (restored !== TAGGED_N && bot.cursorPresent) {
      throw new CaseFail(`${bot.name} tagged stack stranded on cursor after restore (player=${restored})`);
    }
    if (restored !== TAGGED_N) throw new CaseFail(`${bot.name} tagged total=${restored} after restore (wanted ${TAGGED_N})`);
    const dirt0After = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
    if (dirt0After !== dirt0Before) throw new CaseFail(`${bot.name} hotbar.0 dirt changed across stale-click case (${dirt0Before} -> ${dirt0After})`);
    report.metrics.container_items_conserved += TAGGED_N;
  } finally {
    await clearTaggedFromPlayer(bot, lane.idx).catch(() => {});
    await clearTaggedFromBarrel(lane).catch(() => {});
    selectSlot(bot, 0);
  }
}
// Identity sweep: relog every bot in REVERSE order (the order that
// exposes swapped player records, cf. conservation.mjs restart mode).
// After each relog, re-verify from the server: soakid score, hotbar.0
// dirt, a per-lane enderchest sentinel (present for the owner, absent
// for the peer — swapped records fail both halves), the peer-observed
// uuid, and live peer tracking (the peer's entity for this bot moves
// when the bot actually walks — a stale cached entity does not).
async function caseIdentitySweep(ctx) {
  await clearArenaDrops(ctx);
  for (const bot of [...ctx.bots].reverse()) {
    const lane = ctx.laneFor(bot);
    const peer = ctx.bots[(bot.idx + 1) % ctx.bots.length];
    const expected = ctx.expectedScore?.get(bot.name);
    if (expected === undefined) throw new CaseFail(`${bot.name} has no expected soakid score`);
    // Per-lane ender sentinel, planted before the relog.
    await rconCmd(`item replace entity ${bot.name} enderchest.26 with minecraft:emerald[minecraft:custom_data=${soaklaneMarker(lane.idx)}] 3`, { quiet: true });
    const before = await entityPos(bot.name);
    const peerBefore = peer !== bot ? peerSeesBot(peer, bot) : null;
    if (peerBefore && peerBefore.uuid.replaceAll('-', '') !== bot.uuidHex) {
      throw new CaseFail(`${bot.name} peer-observed uuid ${peerBefore.uuid} != expected ${bot.uuidHex} BEFORE relog`);
    }
    await relogBot(bot, 'identity sweep');
    report.metrics.identity_relogs++;
    const after = await entityPos(bot.name);
    const dx = Math.abs(after.x - before.x), dy = Math.abs(after.y - before.y), dz = Math.abs(after.z - before.z);
    if (dx > 3 || dy > 3 || dz > 3) throw new CaseFail(`${bot.name} Pos jumped across identity relog: (${before.x.toFixed(1)},${before.y.toFixed(1)},${before.z.toFixed(1)}) -> (${after.x.toFixed(1)},${after.y.toFixed(1)},${after.z.toFixed(1)})`);
    const score = await scoreOf(bot.name, 'soakid');
    if (score !== expected) throw new CaseFail(`${bot.name} soakid=${score} != expected ${expected} after identity relog (swapped record?)`);
    const dirt0 = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
    if (!(dirt0 > 0)) throw new CaseFail(`${bot.name} hotbar.0 dirt count=${dirt0} after identity relog`);
    const ownEnder = await slotItemCount(`entity ${bot.name}`, 'enderchest.26', 'minecraft:emerald', soaklaneFilter(lane.idx));
    if (ownEnder !== 3) throw new CaseFail(`${bot.name} ender sentinel count=${ownEnder} after relog (wanted 3)`);
    if (peer !== bot) {
      const peerEnder = await slotItemCount(`entity ${peer.name}`, 'enderchest.26', 'minecraft:emerald', soaklaneFilter(lane.idx));
      if (peerEnder !== 0) throw new CaseFail(`${bot.name} ender sentinel visible on ${peer.name} (count=${peerEnder}; swapped records?)`);
    }
    await rconCmd(`item replace entity ${bot.name} enderchest.26 with minecraft:air`, { quiet: true });
    // Every other bot must still be connected and error-free.
    for (const other of ctx.bots) if (other !== bot) assertConnected(other, 'identity sweep peer liveness');
    // Peer identity + live (non-stale) tracking (skipped for a direct
    // 1-bot run, where the only peer is the bot itself).
    if (peer !== bot) {
      // Live-login entity only (peerSeesBot), away-from-cell walk, oracle
      // baseline + latched oracle movement — see probePeerLiveTracking.
      await probePeerLiveTracking(peer, bot, ctx, lane, 'after identity relog');
    }
    // Restore the lane home so later cases start from the lane.
    await walkTo(bot, lane.home.x, lane.home.y, lane.home.z, 60000);
    report.metrics.identity_checks++;
  }
}
async function caseRelog(bot, ctx, cycle) {
  const cell = ctx.cellFor(bot);
  const peer = ctx.bots[(bot.idx + 1) % ctx.bots.length];
  const before = peer !== bot ? peerSeesBot(peer, bot) : null;
  const marker = 7000 + cycle * 97 + bot.idx;
  await clearArenaDrops(ctx);
  await rconCmd(`scoreboard players set ${bot.name} soakid ${marker}`, { quiet: true });
  if (ctx.expectedScore) ctx.expectedScore.set(bot.name, marker);
  // Persisted world effect that must survive the relog:
  if (!(await blockIs(cell.x, cell.y, cell.z, 'minecraft:dirt'))) {
    await walkTo(bot, cell.x - 1.5, ctx.feetY, cell.z + 0.5, 45000);
    await waitServerPosNear(bot, { x: cell.x - 1.5, y: ctx.feetY, z: cell.z + 0.5 }, 4000, `${bot.name} pre-relog marker approach`);
    await clearItemDropsNear(cell.x, cell.y, cell.z, 3, `${bot.name} pre-relog clear`);
    selectSlot(bot, 0);
    await waitSelectedItem(bot, 0, 'minecraft:dirt', { timeoutMs: 3000, what: `${bot.name} pre-relog selection` });
    placeAimed(bot, cell.x, cell.y - 1, cell.z, 1);
    await waitBlock(cell.x, cell.y, cell.z, 'minecraft:dirt', true, 10000, `${bot.name} pre-relog marker place`);
  }
  const held0 = await rconCmd(`data get entity ${bot.name} SelectedItem`, { quiet: true }).catch((e) => `ERR ${e.message}`);
  // Count-based persistence probes (stronger than substring presence):
  // hotbar.0 dirt total and a per-lane enderchest sentinel planted now.
  const lane = ctx.laneFor(bot);
  const dirt0Before = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
  await rconCmd(`item replace entity ${bot.name} enderchest.26 with minecraft:emerald[minecraft:custom_data=${soaklaneMarker(lane.idx)}] 3`, { quiet: true });
  // Sample the pre-disconnect position LAST (after any walk above), so the
  // post-relog comparison is against where the bot actually stood when it
  // dropped, not where it was when the case started.
  const pos0 = await entityPos(bot.name);
  bot.intendedClose = true;
  try { bot.client.close(); } catch { /* ignore */ }
  await sleep(1500);
  await reconnectBot(bot, 'persistence relog');
  // Identity + persistence, all re-read from the server after relog:
  const pos1 = await entityPos(bot.name);
  const dx = Math.abs(pos1.x - pos0.x), dz = Math.abs(pos1.z - pos0.z), dy = Math.abs(pos1.y - pos0.y);
  if (dx > 3 || dz > 3 || dy > 3) throw new CaseFail(`${bot.name} Pos jumped across relog: (${pos0.x.toFixed(1)},${pos0.y.toFixed(1)},${pos0.z.toFixed(1)}) -> (${pos1.x.toFixed(1)},${pos1.y.toFixed(1)},${pos1.z.toFixed(1)})`);
  const score = await scoreOf(bot.name, 'soakid');
  if (score !== marker) throw new CaseFail(`${bot.name} soakid score ${score} != persisted marker ${marker} after relog`);
  if (!(await blockIs(cell.x, cell.y, cell.z, 'minecraft:dirt'))) throw new CaseFail(`${bot.name} placed marker block lost across relog`);
  const held1 = await rconCmd(`data get entity ${bot.name} SelectedItem`, { quiet: true }).catch((e) => `ERR ${e.message}`);
  if (held0.startsWith('ERR') || held1.startsWith('ERR')) {
    // SelectedItem is a supported oracle on this server family; if a build
    // omits it, require identical behaviour before/after instead of green.
    if (held0 !== held1 && !held1.includes('minecraft:dirt')) {
      throw new CaseFail(`${bot.name} SelectedItem oracle changed across relog: before=${held0.slice(0, 120)} after=${held1.slice(0, 120)}`);
    }
  } else if (!held1.includes('minecraft:dirt')) {
    throw new CaseFail(`${bot.name} held item not persisted across relog: ${held1.slice(0, 200)}`);
  }
  const dirt0After = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
  if (dirt0After !== dirt0Before) throw new CaseFail(`${bot.name} hotbar.0 dirt count changed across relog (${dirt0Before} -> ${dirt0After})`);
  const ownEnder = await slotItemCount(`entity ${bot.name}`, 'enderchest.26', 'minecraft:emerald', soaklaneFilter(lane.idx));
  if (ownEnder !== 3) throw new CaseFail(`${bot.name} ender sentinel count=${ownEnder} after relog (wanted 3)`);
  if (peer !== bot) {
    const peerEnder = await slotItemCount(`entity ${peer.name}`, 'enderchest.26', 'minecraft:emerald', soaklaneFilter(lane.idx));
    if (peerEnder !== 0) throw new CaseFail(`${bot.name} ender sentinel visible on peer ${peer.name} (count=${peerEnder}; swapped records?)`);
  }
  await rconCmd(`item replace entity ${bot.name} enderchest.26 with minecraft:air`, { quiet: true });
  if (before) {
    // Live-tracking probe on the NEW login's entity (peerSeesBot keys on
    // the current eid, so a stale cached old-login entity cannot pass),
    // walking away from the cell — the dirt marker placed above is still
    // standing at (cell.x, laneZ) and the old blind +2 east walk ran
    // straight into its west face (soak13: stuck x=143.66 vs cell x=144).
    const after = await probePeerLiveTracking(peer, bot, ctx, lane, 'after relog');
    if (after.uuid !== before.uuid) throw new CaseFail(`${bot.name} uuid changed across relog (${before.uuid} -> ${after.uuid})`);
    if (after.uuid.replaceAll('-', '') !== bot.uuidHex) throw new CaseFail(`${bot.name} peer uuid ${after.uuid} != expected ${bot.uuidHex} after relog`);
  }
  // Inventory functionally persisted: place from the same slot again.
  await walkTo(bot, cell.x - 1.5, ctx.feetY, cell.z + 0.5, 45000);
  await waitServerPosNear(bot, { x: cell.x - 1.5, y: ctx.feetY, z: cell.z + 0.5 }, 4000, `${bot.name} post-relog place approach`);
  await rconCmd(`setblock ${cell.x} ${cell.y} ${cell.z} minecraft:air`, { quiet: true });
  await clearItemDropsNear(cell.x, cell.y, cell.z, 3, `${bot.name} post-relog place clear`);
  selectSlot(bot, 0);
  await waitSelectedItem(bot, 0, 'minecraft:dirt', { timeoutMs: 3000, what: `${bot.name} post-relog selection` });
  placeAimed(bot, cell.x, cell.y - 1, cell.z, 1);
  await waitBlock(cell.x, cell.y, cell.z, 'minecraft:dirt', true, 10000, `${bot.name} post-relog place (inventory persistence)`);
  await breakBlockTimed(bot, cell.x, cell.y, cell.z);
  await waitBlock(cell.x, cell.y, cell.z, 'minecraft:air', true, 10000, `${bot.name} post-relog dig`);
  await clearItemDropsNear(cell.x, cell.y, cell.z, 3, `${bot.name} post-relog drop cleanup`);
}
async function caseRapidRelog(bot, ctx) {
  for (let i = 0; i < 3; i++) {
    bot.intendedClose = true;
    try { bot.client.close(); } catch { /* ignore */ }
    await sleep(700);
    await reconnectBot(bot, `rapid relog ${i + 1}`);
    const p = await entityPos(bot.name);
    if (!Number.isFinite(p.x + p.y + p.z)) throw new CaseFail(`${bot.name} oracle Pos bad after rapid relog ${i + 1}`);
    await walkTo(bot, bot.client.pos.x + 0.5, ctx.feetY, bot.client.pos.z, 15000);
  }
}
async function casePortal(bot, ctx) {
  const px = ctx.portal.x, pz = ctx.portal.z;
  const lane = ctx.laneFor(bot);
  // Dimension roundtrip identity baseline: score + full inventory must be
  // identical after overworld -> nether -> overworld. Sweep stale dirt
  // drops before taking the baseline so a pickup along the walk to the
  // portal cannot be mistaken for a dimension-travel change.
  await clearArenaDrops(ctx);
  const scoreBefore = ctx.expectedScore?.get(bot.name);
  const dirt0Before = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
  const inventorySnapshot = () => rconCmd(`data get entity ${bot.name} Inventory`, { quiet: true });
  const before = await inventorySnapshot();
  if (plainDirtSlot(parseItemStacks(before), 0)?.count !== dirt0Before) {
    throw new CaseFail(`${bot.name} invalid portal hotbar baseline: ${before}`);
  }
  // Approach from the north: the frame columns at px±2 block a straight
  // east-west approach along the portal row; enter through the open side.
  // Final approach targets the exact portal cell centre: walkTo's 0.6-block
  // arrival tolerance can leave the bot standing in the air cell just
  // north of the portal plane, where no portal tick ever fires.
  await walkTo(bot, px + 0.5, ctx.feetY, pz - 3, 90000);
  await walkTo(bot, px + 0.5, ctx.feetY, pz + 0.5, 60000);
  {
    const t0 = Date.now();
    while (Date.now() - t0 < 15000) {
      const p = bot.client.pos;
      const dx = px + 0.5 - p.x, dz = pz + 0.5 - p.z;
      if (Math.hypot(dx, dz) < 0.3) break;
      const h = Math.hypot(dx, dz);
      bot.client.move((dx / h) * Math.min(0.3, h), 0, (dz / h) * Math.min(0.3, h), true);
      bot.stats.actions++;
      await sleep(90);
    }
  }
  const respawns0 = bot.respawnCount;
  const t0 = Date.now(); let dim = null;
  while (Date.now() - t0 < 45000) {
    assertConnected(bot, 'portal outbound');
    bot.client.move(0, 0, 0, true);
    dim = await entityDimension(bot.name).catch(() => null);
    if (dim && !dim.includes('overworld')) break;
    if (bot.respawnCount > respawns0) break;
    await sleep(400);
  }
  const posNether = await entityPos(bot.name);
  const travelled = bot.respawnCount > respawns0 || (dim && !dim.includes('overworld'));
  if (!travelled) {
    throw new CaseFail(`${bot.name} portal outbound never fired in 45s (dimension=${dim}, respawns=${bot.respawnCount - respawns0}, pos=${JSON.stringify(posNether)})`);
  }
  if (dim && dim.includes('overworld')) {
    throw new CaseFail(`${bot.name} RESPAWN fired but Dimension still reads overworld (dimension=${dim})`);
  }
  // Return: vanilla sets a portal cooldown (~300 ticks) on travel, then
  // needs the entity inside a portal again — so first just STAND in the
  // arrival portal cell (centred) and let cooldown+delay elapse. Walking
  // out/in resets the portal timer and is the wrong strategy.
  const anchor = await entityPos(bot.name).catch(() => bot.client.pos);
  const cellCx = Math.floor(anchor.x) + 0.5, cellCz = Math.floor(anchor.z) + 0.5;
  const respawnsReturn0 = bot.respawnCount;
  const standInPortal = async (ms) => {
    const t = Date.now();
    while (Date.now() - t < ms) {
      assertConnected(bot, 'portal return');
      const p = bot.client.pos;
      const dx = cellCx - p.x, dz = cellCz - p.z;
      const h = Math.hypot(dx, dz);
      if (h > 0.25) bot.client.move((dx / h) * Math.min(0.3, h), 0, (dz / h) * Math.min(0.3, h), true);
      else bot.client.move(0, 0, 0, true);
      bot.stats.actions++;
      dim = await entityDimension(bot.name).catch(() => dim);
      if (dim && dim.includes('overworld')) return true;
      // Dimension unreadable on this build: a RESPAWN during the return
      // stand is the travel signal, but only accepted when the readable
      // dimension (if any) does not contradict it.
      if (bot.respawnCount > respawnsReturn0 && (!dim || dim.includes('overworld'))) return true;
      await sleep(400);
    }
    return false;
  };
  let back = await standInPortal(45000);
  if (!back) {
    // Arrival cell centre may not be a portal block (frame orientation):
    // step out one block in each direction and re-centre on the anchor.
    for (const [dx, dz] of [[0, -2], [0, 2], [-2, 0], [2, 0]]) {
      if (back) break;
      await walkTo(bot, cellCx + dx, anchor.y, cellCz + dz, 15000).catch(() => {});
      back = await standInPortal(15000);
    }
  }
  if (!back) {
    // Stranded in another dimension: later overworld cases would be
    // meaningless, so this is fatal to the run, with full context kept.
    throw new Fatal(`${bot.name} portal return failed (dimension=${dim}, pos=${JSON.stringify(await entityPos(bot.name).catch(() => null))}, respawns=${bot.respawnCount - respawns0})`);
  }
  // Exit back through the north gap (the route in): walking straight west
  // from the portal cell collides with the frame's west column and sticks.
  await walkTo(bot, px + 0.5, ctx.feetY, pz - 3, 60000);
  await walkTo(bot, ctx.cellFor(bot).x - 1.5, ctx.feetY, ctx.cellFor(bot).z + 0.5, 90000);
  // Roundtrip completion, all re-read from the server in the overworld:
  // back on the home lane, identity score intact, inventory untouched.
  const homePos = await entityPos(bot.name);
  if (Math.abs(homePos.x - lane.home.x) > 3.5 || Math.abs(homePos.z - lane.home.z) > 3.5 || Math.abs(homePos.y - lane.home.y) > 3.5) {
    throw new CaseFail(`${bot.name} portal return did not land home: oracle pos=${JSON.stringify(homePos)} home=${JSON.stringify(lane.home)}`);
  }
  if (scoreBefore !== undefined) {
    const scoreAfter = await scoreOf(bot.name, 'soakid');
    if (scoreAfter !== scoreBefore) throw new CaseFail(`${bot.name} soakid changed across dimension roundtrip (${scoreBefore} -> ${scoreAfter})`);
  }
  const dirt0After = await slotItemCount(`entity ${bot.name}`, 'hotbar.0', 'minecraft:dirt');
  if (dirt0After !== dirt0Before) throw new CaseFail(`${bot.name} hotbar.0 dirt changed across dimension roundtrip (${dirt0Before} -> ${dirt0After})`);
  const after = await inventorySnapshot();
  if (after !== before) {
    throw new CaseFail(`${bot.name} inventory changed across dimension roundtrip: before=${before} after=${after}`);
  }
  report.metrics.dimension_roundtrips++;
}

// ------------------------------------------------------------------- main --
async function runCase(name, fn) {
  const st = caseStat(name); st.runs++;
  try {
    await fn();
    st.pass++; st.last_error = null;
    return true;
  } catch (e) {
    st.fail++; st.last_error = String(e.message || e).slice(0, 400);
    recordFailure({ t: elapsed(), kind: e.fatal ? 'fatal-case' : 'case', case: name, detail: st.last_error });
    if (e.fatal) throw e;
    return false;
  }
}
async function finalSweep(ctx) {
  const checks = [];
  for (const bot of ctx.bots) {
    const rec = { bot: bot.name, connected: false, oracle_pos: false, score_ok: false, held_ok: false, cursor_ok: false, generation: bot.generation ?? null };
    rec.connected = !!bot.connected && !!bot.client && !bot.client.closed;
    if (rec.connected) {
      try { const p = await entityPos(bot.name); rec.oracle_pos = Number.isFinite(p.x + p.y + p.z); rec.pos = p; } catch { /* recorded below */ }
      try {
        const s = await scoreOf(bot.name, 'soakid');
        const expected = ctx.expectedScore?.get(bot.name);
        rec.score = s; rec.expected_score = expected ?? null;
        rec.score_ok = expected === undefined ? Number.isInteger(s) : s === expected;
        const held = await rconCmd(`data get entity ${bot.name} SelectedItem`, { quiet: true });
        rec.held_ok = held.includes('minecraft:dirt');
        if (!rec.held_ok) rec.held_error = held.slice(0, 180);
      } catch { /* recorded as false */ }
    }
    // No case may end with an item stranded on the cursor.
    rec.cursor_ok = !bot.cursorPresent;
    rec.ok = rec.connected && rec.oracle_pos && rec.score_ok && rec.held_ok && rec.cursor_ok;
    checks.push(rec);
  }
  report.final_checks = checks;
  return checks.every((c) => c.ok);
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) { console.log(USAGE); return; }
  if (!['127.0.0.1', '::1', 'localhost'].includes(opts.host)) {
    console.error(`soak: refusing non-loopback host ${opts.host}`); process.exit(2);
  }
  if (!opts.port || !opts.rconPort || opts.port < 1 || opts.port > 65535 || opts.rconPort < 1 || opts.rconPort > 65535) {
    console.error('soak: --port and --rcon-port (1..65535) are required'); process.exit(2);
  }
  if (!Number.isInteger(opts.bots) || opts.bots < 1 || opts.bots > 16) {
    console.error('soak: --bots must be 1..16'); process.exit(2);
  }
  if (!Number.isFinite(opts.seconds) || opts.seconds < 30) {
    console.error('soak: --seconds must be >= 30'); process.exit(2);
  }
  if (!Number.isInteger(opts.identityEvery) || opts.identityEvery < 1) {
    console.error('soak: --identity-every must be an integer >= 1'); process.exit(2);
  }
  if (!Number.isInteger(opts.containerEvery) || opts.containerEvery < 1) {
    console.error('soak: --container-every must be an integer >= 1'); process.exit(2);
  }
  const password = process.env.SMP_RCON_PASSWORD;
  if (!password) { console.error('soak: SMP_RCON_PASSWORD is not set'); process.exit(2); }
  outPath = opts.out || 'soak-report.json';
  fs.mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });

  T0 = Date.now();
  const rng = mulberry32(opts.seed);
  report.started_at = new Date(T0).toISOString();
  report.seconds_budget = opts.seconds; report.seed = opts.seed;
  report.bots = Array.from({ length: opts.bots }, (_, i) => `smpb${i}`);
  report.cli = { host: opts.host, port: opts.port, rconPort: opts.rconPort, bots: opts.bots, seconds: opts.seconds, seed: opts.seed, identityEvery: opts.identityEvery, containerEvery: opts.containerEvery };
  // Interim report every 30 s for the whole run (compact counters only).
  // flushReport serializes verdict FAIL / completed false until the
  // final flush in main's finally, so an interim file can never be
  // mistaken for a finished PASS. Write failures are recorded bounded
  // in flush_error and never crash the soak from the timer.
  let flushTimer = null;
  flushTimer = setInterval(() => {
    try { flushReport(); } catch (e) { report.flush_error = String(e.message || e).slice(0, 200); }
  }, 30000);
  flushTimer.unref?.();
  try { flushReport(); } catch (e) { report.flush_error = String(e.message || e).slice(0, 200); }

  SUP = { host: opts.host, port: opts.port, bots: [], unexpectedDisconnects: [] };
  const deadline = T0 + opts.seconds * 1000;
  const remaining = () => deadline - Date.now();

  let interrupted = null;
  const onSignal = (sig) => { interrupted = sig; };
  process.on('SIGINT', onSignal); process.on('SIGTERM', onSignal);

  let exitCode = 1;
  try {
    // RCON with bounded retry (server may still be coming up).
    let lastErr = null;
    for (let i = 0; i < 60 && !rc; i++) {
      try {
        const c = rcon.client(opts.host, opts.rconPort, password, { timeoutMs: 20000 });
        await c.ready; rc = c;
      } catch (e) { lastErr = e; await sleep(2000); }
    }
    if (!rc) throw new Fatal(`RCON unreachable after retries: ${lastErr && lastErr.message}`);
    await rconCmd('scoreboard objectives add soakprobe dummy', { quiet: true }).catch(() => {});
    await rconCmd('scoreboard objectives add soakid dummy', { quiet: true }).catch(() => {});
    // Oracle self-test before trusting any later verdict.
    // (Provisional location; re-probed at the real arena below.)
    // 26.4 renamed doDaylightCycle -> advance_time (GameRuleRegistryFix);
    // the old spelling is refused by this server generation.
    await rconCmd('gamerule advance_time false', { quiet: true });
    await rconCmd('gamerule spawn_mobs false', { quiet: true }).catch(() => {});
    await rconCmd('time set day', { quiet: true }).catch(() => {});
    await rconCmd('weather clear', { quiet: true }).catch(() => {});

    // Join bot 0 first to learn the spawn surface, then build the arena.
    const boot0 = await connectBot(0);
    SUP.bots[0] = boot0;
    const spawn = await entityPos(boot0.name);
    const groundY = Math.floor(spawn.y) - 1;
    const ox = Math.floor(spawn.x / 16) * 16 - 32;
    const oz = Math.floor(spawn.z);
    const x0 = ox, x1 = ox + 127, z0 = oz - 12, z1 = oz + 12;
    // Arena chunks must be genuinely loaded before any fill lands:
    // forceload the whole footprint, then prove EVERY arena chunk loaded
    // via the execute-if-loaded probe before touching blocks (corners-only
    // sampling could miss a lagging middle chunk and fill would no-op there).
    await rconCmd(`forceload add ${x0} ${z0} ${x1} ${z1}`, { quiet: true });
    for (let cz = z0 >> 4; cz <= (z1 >> 4); cz++) {
      for (let cx = x0 >> 4; cx <= (x1 >> 4); cx++) {
        await waitLoaded(cx * 16 + 8, groundY + 16, cz * 16 + 8, 120000, `arena chunk (${cx},${cz})`);
      }
    }
    // Replacing terrain can break unsupported foliage into the first
    // client's empty slots. Prevent construction debris at its source.
    await rconCmd('gamerule block_drops false');
    await rconCmd(`fill ${x0} ${groundY} ${z0} ${x1} ${groundY} ${z1} minecraft:stone`, { quiet: true });
    await rconCmd(`fill ${x0} ${groundY + 1} ${z0} ${x1} ${groundY + 4} ${z1} minecraft:air`, { quiet: true });
    await rconCmd('gamerule block_drops true');
    // Portal frame at the east end (interior bottom sits on the platform).
    const px = x1 - 8;
    await rconCmd(`fill ${px - 2} ${groundY + 1} ${oz} ${px - 2} ${groundY + 4} ${oz} minecraft:obsidian`, { quiet: true });
    await rconCmd(`fill ${px + 2} ${groundY + 1} ${oz} ${px + 2} ${groundY + 4} ${oz} minecraft:obsidian`, { quiet: true });
    await rconCmd(`fill ${px - 2} ${groundY + 5} ${oz} ${px + 2} ${groundY + 5} ${oz} minecraft:obsidian`, { quiet: true });
    await rconCmd(`fill ${px - 1} ${groundY + 1} ${oz} ${px + 1} ${groundY + 4} ${oz} minecraft:nether_portal`, { quiet: true });
    const ender = { x: ox + 4, y: groundY + 1, z: oz - 8 };
    await rconCmd(`setblock ${ender.x} ${ender.y} ${ender.z} minecraft:ender_chest`, { quiet: true });
    // One barrel per lane (see soak-lib laneGeometry) plus a disjointness
    // proof for the requested bot count before any case trusts it.
    if (!lanesFitArena(opts.bots, { x0, oz })) {
      throw new Fatal(`lane geometry for ${opts.bots} bots does not fit arena x0=${x0} oz=${oz}`);
    }
    for (let i = 0; i < opts.bots; i++) {
      const b = laneGeometry({ x0, oz, groundY, idx: i }).barrel;
      await rconCmd(`setblock ${b.x} ${b.y} ${b.z} minecraft:barrel`, { quiet: true });
    }

    // Oracle self-test at the real arena: probe stone and air truthfully.
    if (!(await blockIs(x0 + 1, groundY, oz, 'minecraft:stone'))) {
      throw new Fatal(`oracle self-test failed: platform stone not readable at (${x0 + 1},${groundY},${oz})`);
    }
    if (!(await blockIs(x0 + 1, groundY + 2, oz, 'minecraft:air'))) {
      throw new Fatal('oracle self-test failed: arena air layer not readable');
    }
    if (await blockIs(x0 + 1, groundY, oz, 'minecraft:dirt')) {
      throw new Fatal('oracle self-test failed: stone cell also reads as dirt (probe inverted?)');
    }

    const bots = [boot0];
    for (let i = 1; i < opts.bots; i++) bots.push(await connectBot(i));
    SUP.bots = bots;

    const feetY = groundY + 1;
    const ctx = {
      bots, groundY, feetY, x0, x1, z0, z1, ender,
      portal: { x: px, z: oz },
      // Kept for report/source compatibility; cases use per-lane borders.
      borderX: Math.ceil((ox + 48) / 16) * 16, borderZ: oz - 8,
      laneFor(bot) { return laneGeometry({ x0, oz, groundY, idx: bot.idx }); },
      cellFor(bot) { return this.laneFor(bot).cell; },
      expectedScore: new Map(),
    };
    ctx.bots = bots;
    report.lanes = bots.map((bot) => {
      const lane = ctx.laneFor(bot);
      return { idx: bot.idx, name: bot.name, laneZ: lane.laneZ, cell: lane.cell, home: lane.home, barrel: lane.barrel, borderX: lane.borderX, borderZ: lane.borderZ };
    });

    // Provision + walk everyone home; identity scores for persistence.
    for (const bot of bots) {
      const cell = ctx.cellFor(bot);
      await walkTo(bot, cell.x - 1.5, feetY, cell.z + 0.5, 90000);
      // Initial fixture through the same verified provisioning path
      // (empty inventory -> explicit 64; unrecognized stack -> refuse).
      await provisionDirtForBot(bot);
      await rconCmd(`scoreboard players set ${bot.name} soakid ${1000 + bot.idx}`, { quiet: true });
      ctx.expectedScore.set(bot.name, 1000 + bot.idx);
      selectSlot(bot, 0);
      bot.errSeen = (bot.client.errors || []).length;
    }
    report.server_probe.list = await rconCmd('list').catch((e) => `ERR ${e.message}`);
    report.server_probe.tps_probe = await rconCmd('tick query', { quiet: true }).catch(async () =>
      (await rconCmd('tps', { quiet: true }).catch((e) => `ERR ${e.message}`)).slice(0, 200));
    flushReport();

    let cycle = 0;
    while (remaining() > 0 && !interrupted) {
      cycle++;
      const rot = cycle - 1;
      const cases = [
        ['place-break', () => Promise.all(bots.map((b) => runCase('place-break', () => casePlaceBreak(b, ctx))))],
        ['tower-border', () => runCase('tower-border', () => caseTowerBorder(bots[rot % bots.length], ctx))],
        ['movement', () => Promise.all(bots.map((b) => runCase('movement', () => caseMovement(b, ctx, (b.idx + cycle) % 2 ? 1 : -1))))],
        ['chunk-crossing-party', () => Promise.all(bots.map((b) => runCase('chunk-crossing-party', async () => {
          await caseMovement(b, ctx, 1);
          await caseMovement(b, ctx, -1);
        })))],
        ['chat', () => runCase('chat', () => caseChat(bots[rot % bots.length], ctx, `soak${opts.seed}-${cycle}-${Math.floor(rng() * 1e6)}`))],
        ['pvp', () => runCase('pvp', () => casePvp(bots[rot % bots.length], bots[(rot + 1) % bots.length], ctx))],
        ['mob-attack', () => runCase('mob-attack', () => caseMob(bots[(rot + 2) % bots.length], ctx))],
        ['ender-chest', () => runCase('ender-chest', () => caseEnderChest(bots[(rot + 1) % bots.length], ctx))],
        ['stale-container-click', () => runCase('stale-container-click', () => caseStaleClick(bots[(rot + 1) % bots.length], ctx))],
        ...(cycle % opts.containerEvery === 0
          ? [['lane-container-conservation', async () => {
              // Sequential per bot: lanes are data-isolated (own barrel,
              // own tag, sibling negative control) and sequential RCON
              // keeps every count attributable to exactly one bot.
              for (const b of bots) await runCase('lane-container-conservation', () => caseLaneContainer(b, ctx));
            }]]
          : []),
        ['relog-persistence', () => runCase('relog-persistence', () => caseRelog(bots[rot % bots.length], ctx, cycle))],
        ...(cycle === 1 || cycle % opts.identityEvery === 0
          ? [['identity-sweep', () => runCase('identity-sweep', () => caseIdentitySweep(ctx))]]
          : []),
        ['rapid-relog', () => runCase('rapid-relog', () => caseRapidRelog(bots[(rot + 2) % bots.length], ctx))],
        ['portal', () => runCase('portal', () => casePortal(bots[(rot + 3) % bots.length], ctx))],
      ];
      let cycleOk = true;
      for (const [name, fn] of cases) {
        if (remaining() <= 0 || interrupted) { cycleOk = false; break; }
        const before = caseStat(name).fail;
        try { await fn(); } catch (e) {
          if (e.fatal) throw e;
          cycleOk = false;
        }
        if (caseStat(name).fail > before) cycleOk = false;
        // Bound client transcripts between cases (never mid-case).
        for (const b of bots) drainBot(b);
        if (SUP.unexpectedDisconnects.length) {
          // A disconnect mid-cycle: try to recover that bot once; the
          // failure is already recorded and sinks the verdict regardless.
          cycleOk = false;
          for (const d of SUP.unexpectedDisconnects.splice(0)) {
            const b = bots.find((x) => x.name === d.bot);
            if (b && !b.connected) {
              try { await reconnectBot(b, 'post-disconnect recovery'); }
              catch (e) { throw new Fatal(`bot ${d.bot} did not reconnect after disconnect: ${e.message}`); }
            }
          }
        }
      }
      for (const b of bots) drainBot(b);
      // Between cycles: restock hotbar.0 for every bot (explicit counts,
      // recognized stacks only). Runs outside every case baseline; a
      // failure sinks the verdict via runCase, but all bots are still
      // attempted so one bad lane does not starve the others.
      const provOk = await runCase('dirt-provisioning', async () => {
        let firstErr = null;
        for (const b of bots) {
          try { await provisionDirtForBot(b); } catch (e) { firstErr ??= e; }
        }
        if (firstErr) throw firstErr;
      });
      if (cycleOk && provOk) report.cycles_completed++;
      flushReport();
      if (!cycleOk && remaining() <= 0) break;
      if (interrupted) break;
      // Small deterministic breather between cycles.
      await sleep(1000 + Math.floor(rng() * 1000));
    }

    // Final-tick sweep: every bot, connected, oracle-readable, scores set.
    let sweepOk = false;
    try { sweepOk = await finalSweep(ctx); }
    catch (e) { recordFailure({ t: elapsed(), kind: 'final-sweep', detail: String(e.message || e).slice(0, 400) }); }
    if (!sweepOk) recordFailure({ t: elapsed(), kind: 'final-sweep', detail: 'final checks failed (see final_checks)' });

    const anyCaseFail = Object.values(report.cases).some((c) => c.fail > 0);
    const elapsedFull = Date.now() - T0 >= opts.seconds * 1000 - 5000;
    const pass = !interrupted && sweepOk && !anyCaseFail && report.failure_total === 0 && report.disconnect_total === 0 &&
      report.cycles_completed >= 1 && elapsedFull;
    report.verdict = pass ? 'PASS' : 'FAIL';
    if (interrupted) report.fatal = `interrupted by ${interrupted}`;
    exitCode = pass ? 0 : 1;
  } catch (e) {
    report.verdict = 'FAIL';
    report.fatal = String(e.message || e).slice(0, 600);
    recordFailure({ t: elapsed(), kind: 'fatal', detail: report.fatal });
    exitCode = 1;
  } finally {
    clearInterval(flushTimer);
    if (interrupted) report.verdict = 'FAIL';
    report.ended_at = new Date(Date.now()).toISOString();
    report.elapsed_s = Math.round((Date.now() - T0) / 1000);
    // Finalization point: only now may flushReport serialize the real
    // verdict (PASS or FAIL) with completed=true.
    reportFinalized = true;
    try { flushReport(); } catch (e) {
      report.verdict = 'FAIL';
      report.flush_error = String(e.message || e).slice(0, 200);
      console.error(`soak: final report write failed: ${report.flush_error}`);
    }
    if (report.verdict !== 'PASS') exitCode = 1;
    for (const b of SUP?.bots ?? []) { try { b.client?.close(); } catch { /* ignore */ } }
    try { rc?.close(); } catch { /* ignore */ }
  }
  console.error(`soak: verdict=${report.verdict} cycles=${report.cycles_completed} failures=${report.failure_total} disconnects=${report.disconnect_total} relogs=${report.relog_total} elapsed=${report.elapsed_s}s/${opts.seconds}s -> ${outPath}`);
  process.exit(exitCode);
}

main().catch((e) => { console.error('soak: unhandled', e); process.exit(1); });
