// packet_diff.js — differential clientbound-packet harness.
//
// One client implementation (mineflayer on the 26.2 stack, tools/bots/node262)
// runs the same scripted steps against two servers — normally the vanilla 26.2
// oracle and BeichenMC — and the captured clientbound packet streams are
// compared step by step, after ids, uuids, absolute times and positions are
// folded to stable aliases (lib/packets.js).
//
// Why this exists: the playtest on 2026-10-25 found bugs (inventory ghost
// items, 2x2 crafting, stuck sprint FOV, no swim pose, fast day cycle, a sound
// packet the client cannot decode, respawn stuck loading terrain) that 3,241
// green tests missed. Those tests assert *server state* through FakeClient,
// which models what we think a client does. This harness asserts *what vanilla
// puts on the wire* for the same inputs, and it fails on any packet the client
// itself cannot parse.
//
// Usage:
//   node packet_diff.js                        # all scenarios
//   node packet_diff.js inventory crafting     # named ones
//     --oracle host:port:rconPort:rconPass     # default: $BEICHEN_ORACLE, else 127.0.0.1:25590:25591:oracle
//     --ours   host:port:rconPort:rconPass     # default: 127.0.0.1:25660:25760:smoke
//     --verbose                                # print every differing packet
//     --json FILE                              # write the full report
// Exit 0: every scenario identical. 1: at least one divergence or decode error.
'use strict';

const fs = require('fs');
const path = require('path');
const H = require('./lib/harness');
const P = require('./lib/packets');

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------
function parseEndpoint(spec, fallback) {
  if (!spec) return fallback;
  const [host, port, rconPort, rconPass] = String(spec).split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass: rconPass || 'smoke' };
}

const argv = process.argv.slice(2);
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25660, rconPort: 25760, rconPass: 'smoke' };
let VERBOSE = false;
let JSON_OUT = null;
// Unified-runner determinism (tools/parity/runner.py): `--pin` derives the
// bot name (hence its offline UUID) from `--seed` instead of the wall
// clock, so a rerun is byte-reproducible; `--list` prints the scenario
// names for discovery without touching a server; `--freeze` brackets each
// scenario with `tick freeze`/`tick unfreeze` after its platform setup
// (command-driven scenarios only — most steps need gametime to advance).
let SEED = null;
let PIN = false;
let FREEZE = false;
let LIST = false;
const only = [];
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  if (a === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (a === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (a === '--verbose' || a === '-v') VERBOSE = true;
  else if (a === '--json') JSON_OUT = argv[++i];
  else if (a === '--seed') {
    SEED = argv[++i];
    if (!/^\d+$/.test(SEED || '')) { console.error(`packet-diff: --seed needs a non-negative integer, got '${SEED}'`); process.exit(2); }
    SEED = Number(SEED);
  }
  else if (a === '--pin') PIN = true;
  else if (a === '--freeze') FREEZE = true;
  else if (a === '--list') LIST = true;
  else only.push(a);
}

/// A bot name derived from the scenario index and the seed — never the wall
/// clock. Offline-mode UUIDs are a hash of the name, so a pinned name pins
/// the UUID the normaliser then aliases deterministically. Unpinned runs
/// keep the historical fresh-per-run name (saved player data must not leak
/// inventory across runs on a reused world).
function pinnedBotName(index, seed = SEED) {
  let h = 0x811c9dc5;
  for (const ch of `${seed === null ? 0 : seed}:${index}`) {
    h ^= ch.charCodeAt(0);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return `Pd${String(index).padStart(2, '0')}${h.toString(36).padStart(6, '0').slice(0, 6)}`.slice(0, 16);
}

// ---------------------------------------------------------------------------
// Connecting
// ---------------------------------------------------------------------------
//
// `H.spawnBot` resolves on the `spawn` event, which happens *after* `login` — and
// `login` is the packet that names the local player. A session that starts
// listening there never learns its own entity id, and a `selfOnly` comparison
// then silently matches nothing (a vacuous PASS). So this harness creates the
// client itself and attaches the capture listener before the first frame.
// `minecraft:overworld`'s protocol id in the `minecraft:world_clock` registry.
// Two entries exist, in id order (`data/minecraft/world_clock/`):
// `overworld` = 0, `the_end` = 1 — confirmed on the oracle's own join packet.
const WORLD_CLOCK_OVERWORLD = 0;

// Same stack as the bot (`H.stackRequire`): `mineflayer`, `minecraft-data` and `vec3` must all come
// from the stack BEICHEN_BOT_PROTOCOL names — 26.2 (tools/bots/node262) or 26.3 (tools/bots/node263) —
// or `blockAt`/`placeBlock` reject the position object.
const mineflayer = H.stackRequire('mineflayer');
const Vec3 = H.stackRequire('vec3').Vec3;
const mcData = H.stackRequire('minecraft-data')(process.env.BEICHEN_BOT_PROTOCOL || '26.2');
const BOT_VERSION = process.env.BEICHEN_BOT_PROTOCOL || '26.2';

/// Connect and call `onPacket(data, meta)` for every packet from the first one.
function connect(ep, username, onPacket) {
  return new Promise((resolve, reject) => {
    const bot = mineflayer.createBot({
      host: ep.host, port: ep.port, username, version: BOT_VERSION, auth: 'offline',
    });
    bot._client.on('packet', onPacket);
    try { H.attachDecodeGuard(bot, username); } catch (_) { /* guard is best-effort */ }
    bot.once('spawn', () => resolve(bot));
    bot.once('kicked', (r) => reject(new Error('kicked ' + JSON.stringify(r).slice(0, 200))));
    bot.once('error', reject);
  });
}

// ---------------------------------------------------------------------------
// Session capture
// ---------------------------------------------------------------------------
//
// Frames are recorded into whichever step is open. `meta.name` is nmp's packet
// name for the current protocol state; a frame with no name is skipped (it is
// not a play packet).
function recorder(session) {
  const state = { step: null, frames: [], raw: [], steps: [], opts: {} };
  const onPacket = (data, meta) => {
    if (!meta || !meta.name) return;
    // Every packet teaches the session its ids, inside a step or not.
    P.observe(meta, data, session);
    // A deserializer failure shows up as a missing packet, not an empty one;
    // the decode guard (H.attachDecodeGuard) counts those separately.
    if (!state.step) return;
    // `PD_TRACE=name,name` prints every such packet inside a step (debugging a divergence; see `tools/bots/PACKET-DIFF.md`).
    if (process.env.PD_TRACE && process.env.PD_TRACE.split(',').includes(meta.name)) {
      console.log(`   trace t=${Date.now() % 100000} step=${state.step} ${meta.name} ${JSON.stringify(data).slice(0, 300)}`);
    }
    // `spawnScoped` bookkeeping: the step's entities, in spawn order. `observe`
    // above already gave each one its session alias, inside a step or not; this
    // only remembers WHICH aliases this window spawned. `spawnScoped.at` narrows
    // it to the feet positions the step summons at: a window also catches what
    // the world spawns on its own — a stored mob whose chunk streams in as the
    // bot's view fills, a natural spawn — and those are churn, not the spawns
    // under test (measured: a natural chicken in the oracle's window and absent
    // from ours, 9 spawns against 8, on the same binaries as a PASS).
    if (state.opts.spawnScoped && meta.name === 'spawn_entity' && data) {
      const at = state.opts.spawnScoped.at;
      const mine = !at || at.some(([x, y, z]) => Math.abs(data.x - x) < 1e-3
        && Math.abs(data.y - y) < 1e-3 && Math.abs(data.z - z) < 1e-3);
      if (mine) (state.spawnAliases ||= []).push(session.entityAlias(data.entityId ?? data.entity_id));
    }
    // `dropAnchor` (`mobdrop`): an item drop's raw position, from the packet itself. `fold` scrubs x/y/z as
    // volatile, so the position is kept here and reduced to an offset from the killed mob in `end`.
    if (state.opts.dropAnchor && meta.name === 'spawn_entity' && Number(data?.type) === state.opts.dropAnchor.itemType) {
      (state.drops ||= []).push({ x: data.x, y: data.y, z: data.z });
    }
    // `window_items`/`set_slot` carry `windowId` + `stateId`, both of which the
    // frame scrubber drops as run-specific. A window-count DIFF needs exactly
    // those two numbers, so keep them aside, unscrubbed, for `PD_RAW`.
    if (process.env.PD_RAW_CLICK && ['window_click', 'window_close', 'window_items', 'set_slot'].includes(meta?.name)) {
      console.error(`  [cli] ${meta.name} ${JSON.stringify(data).slice(0, 160)}`);
    }
    if (process.env.PD_RAW && (meta.name === 'window_items' || meta.name === 'set_slot')) {
      (state.windowRaw ||= []).push({
        name: meta.name,
        windowId: data?.windowId ?? data?.window_id,
        stateId: data?.stateId ?? data?.state_id,
        slot: data?.slot,
        item: data?.item ? JSON.stringify(data.item).slice(0, 120) : undefined,
      });
    }
    // Same reason for the entity packets: `entityId` is scrubbed as
    // run-specific, but "which entity was told to move" is exactly the
    // question when an `entity_velocity` is missing.
    if (process.env.PD_RAW && ['entity_velocity', 'damage_event', 'spawn_entity', 'entity_destroy', 'update_health'].includes(meta.name)) {
      (state.entRaw ||= []).push({
        name: meta.name,
        id: data?.entityId ?? data?.entity_id ?? data?.id,
        type: data?.entityTypeId ?? data?.type,
        source: data?.sourceCauseId ?? data?.source_cause_id,
        direct: data?.sourceDirectId ?? data?.source_direct_id,
        health: data?.health,
        vx: data?.velocity?.x ?? data?.velocityX ?? data?.velocity_x,
        vy: data?.velocity?.y ?? data?.velocityY ?? data?.velocity_y,
        vz: data?.velocity?.z ?? data?.velocityZ ?? data?.velocity_z,
      });
    }
    // `multi_block_change` is `ClientboundSectionBlocksUpdatePacket`: ONE packet
    // carrying several cell changes. `P.frame` folds it to a `block_change`
    // record with one entry per cell, but a record-per-packet model needs the
    // expansion here so the fold's set comparison sees plain `{type}` records
    // (a nested array compares as one opaque value and hides what changed).
    if (meta.name === 'multi_block_change' && Array.isArray(data?.records)) {
      for (const r of data.records) {
        // `P.frame` returns null for a record a step's `box` excludes.
        const rec = P.frame(
          { name: 'multi_block_change' },
          { chunkCoordinates: data.chunkCoordinates, records: [r] },
          session,
          state.opts,
        );
        if (rec) state.frames.push(rec);
      }
      return;
    }
    {
      const rec = P.frame(meta, data, session, state.opts);
      if (rec) state.frames.push(rec);
    }
    // A `clock` scenario measures how fast the server advances its clocks over
    // WALL time, so it needs the undecorated payload (`P.frame`/`scrub` drops
    // `age`, `totalTicks` and `gameTime` as inherently-local absolutes, which is
    // right for a packet diff and useless for a rate).
    if (state.opts.clock) state.raw.push({ t: Date.now(), name: meta.name, data });
  };
  return {
    session,
    onPacket,
    start(name, opts = {}) {
      if (process.env.PD_TRACE) console.log(`   trace t=${Date.now() % 100000} step=${name} window opens`);
      state.step = name;
      state.frames = [];
      state.raw = [];
      state.spawnAliases = [];
      state.opts = opts;
    },
    end(focus, options) {
      if (!state.step) return;
      if (process.env.PD_RAW) {
        // Debugging aid (wt/poses): the raw entity_status ids each side sent, so
        // a DIFF on that packet names the event instead of only its absence.
        const st = state.frames
          .filter((f) => f.name === 'entity_status')
          .map((f) => JSON.stringify(f.data || f));
        const names = [...new Set(state.frames.map((f) => f.name))].join(',');
        console.error(`  [raw] ${state.step} names=[${names}]`);
        if (st.length) console.error(`  [raw] ${state.step} entity_status ${st.join(' ')}`);
        const snd = state.frames
          .filter((f) => f.name === 'sound_effect')
          .map((f) => `${f.data && f.data.sound && f.data.sound.soundId}:${f.data && f.data.soundCategory}`);
        if (snd.length) console.error(`  [raw] ${state.step} sound_effect ${snd.join(' ')}`);
        // were: the container id and state id say whether the extra content was
        // the open's own sync, a click resync, or the join sync of container 0.
        // Entity identity for the packets whose COUNT or ADDRESSEE is the
        // question: which entity was spawned and which one was told to move.
        const ents = (state.entRaw || []).map((e) =>
          `${e.name}(id=${e.id},type=${e.type ?? '-'}${e.source !== undefined ? `,src=${e.source}` : ''}${e.health !== undefined ? `,hp=${e.health}` : ''}${e.vx !== undefined ? `,v=${e.vx},${e.vy},${e.vz}` : ''})`);
        if (ents.length) console.error(`  [raw] ${state.step} entities ${ents.join(' ')}`);
        state.entRaw = [];
        const win = (state.windowRaw || []).map((w) => `${w.name}(w=${w.windowId},s=${w.stateId}${w.slot !== undefined ? `,slot=${w.slot}` : ''}${w.item ? `,item=${w.item}` : ''})`);
        if (win.length) console.error(`  [raw] ${state.step} window ${win.join(' ')}`);
        state.windowRaw = [];
      }
      // `spawnScoped`: the step is about the entities IT spawns. A window also
      // carries `entity_metadata` for whatever else was in view — a mob that took
      // damage, a burning one (`0:byte 1` + `9:float 19` on the oracle, measured)
      // — and which of those land inside a 15-tick window is world churn, not the
      // contract. Keep the packets addressed to entities first spawned in this
      // step, renamed to their spawn ordinal so both sides compare "the 1st
      // spawn's metadata, the 2nd spawn's, …" instead of per-session aliases.
      if (state.opts.spawnScoped) {
        const order = state.spawnAliases || [];
        state.frames = state.frames.filter((f) => {
          if (!f.data || typeof f.data !== 'object' || !('entityId' in f.data)) return true;
          const k = order.indexOf(f.data.entityId);
          if (k < 0) return false;
          f.data = { ...f.data, entityId: `s${k + 1}` };
          return true;
        });
      }
      const step = { name: state.step, packets: P.fold(state.frames, focus, options) };
      if (state.opts.dropAnchor) {
        // Offsets from the anchor, rounded to half a block, as a SET: a kill rolls its stacks, and the
        // count is random, but every drop of a melee kill sits on the mob (vanilla spawns it at the mob, yOffset 0).
        const a = state.opts.dropAnchor;
        const offs = new Set((state.drops || []).map((d) => JSON.stringify([d.x - a.x, d.y - a.y, d.z - a.z].map((v) => Math.round(v * 2) / 2))));
        step.dropOffsets = [...offs].sort();
      }
      state.drops = [];
      if (state.opts.clock) step.clockFrames = state.raw;
      state.steps.push(step);
      state.step = null;
      state.frames = [];
      state.raw = [];
    },
    steps: state.steps,
  };
}

// ---------------------------------------------------------------------------
// Scenario helpers
// ---------------------------------------------------------------------------
const sleep = H.sleep;
const TICKS = (n) => sleep(Math.ceil(n * 50));

/// The server's own game time (`time query gametime`). `TICKS` is wall time, so on a loaded host either side can tick
/// fewer times than asked; a window that must hold a fixed number of server ticks waits on this instead.
async function gameTime(rc) {
  const m = String(await rc.cmd('time query gametime')).match(/(\d+)/);
  if (!m) throw new Error('time query gametime answered without a number');
  return Number(m[1]);
}

async function untilGameTime(rc, target) {
  while (await gameTime(rc) < target) await sleep(50);
}

// `ServerboundUseItemOnPacket` as the server decodes it (`hand`, the `BlockHitResult` fields — the
// cursor is BLOCK-relative — and the sequence). Written raw because a real client raytraces inside
// its own reach and never sends an out-of-reach click: the measurement is what the SERVER does
// with one.
function rawUseItemOn (bot, pos, direction, cx, cy, cz, sequence) {
  bot._client.write('block_place', {
    hand: 0,
    location: pos,
    direction,
    cursorX: cx,
    cursorY: cy,
    cursorZ: cz,
    insideBlock: false,
    worldBorderHit: false,
    sequence,
  });
}

// `ServerboundPlayerActionPacket` (`status` is the `Action` ordinal: 0 START, 3 STOP in 26.3 —
// `ServerboundPlayerActionPacket` inserted CHANGE_DESTROY_DIRECTION at 1).
function rawDig (bot, pos, face, status, sequence) {
  bot._client.write('block_dig', { status, location: pos, face, sequence });
}

/// A flat 31x31 stone platform at y=200 with air above: every scenario builds
/// on it, so terrain generation never takes part in a diff.
async function platform(rc, name) {
  // Clear the platform's air space BEFORE the teleport too: a previous scenario
  // can leave fluid there (`bucket`'s place-lava step ends with a lava pool next
  // to 0,201,0), and the 600 ms the bot then stands at 0,201,0 waiting for the
  // fill below set it on fire on whichever server the lava had spread far
  // enough on. The burn outlived the instant_health reset, so the next
  // scenario's combat tracker held on_fire entries: a `death` run after `bucket`
  // read `death.fell.killer` ("doomed to fall") on one side and
  // `death.fell.accident.generic` on the other, and the oracle produced both.
  // The chunk is resident when another bot was just here; when it is not, the
  // fill below still runs after the wait.
  await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
  await rc.cmd(`tp ${name} 0 201 0`);
  // Carried fire survives a quit (`Fire` is saved in the player file), so a
  // previous scenario or session can start this one already burning — the same
  // cross-session state the `bucket` teardown drains for. A water cell under
  // the bot extinguishes it (`WaterFluid.entityInside` → `Entity.clearFire`),
  // and the platform fill below removes the cell again.
  await rc.cmd('setblock 0 201 0 minecraft:water');
  await sleep(600);
  await rc.cmd('setblock 0 201 0 minecraft:air');
  // Rule names are 26.2's, not the 1.21 spellings: `GameRuleRegistryFix`
  // renames `doDaylightCycle` → `minecraft:advance_time`, and
  // `GameRules` name the rest `advance_weather`/`spawn_mobs`/
  // `block_drops`/`random_tick_speed`. The old spellings are "Incorrect
  // argument" on the oracle and were silently ignored (RCON replies were never
  // checked), so every protection this platform relies on — fixed time, no mob
  // spawning, no random ticks — was OFF until this was fixed.
  // Rules that change what a scenario COMPARES must be identical on both
  // servers, or the diff measures the world files instead of the code. `keep_inventory`
  // is the one that bit: the slot's copied world had it true while the oracle's
  // had false, so the `pvpdeath` scenario compared a non-dropping death against a
  // dropping one and read it as "we drop nothing".
  await rc.cmds([
    'gamerule keep_inventory false',
    'gamerule natural_health_regeneration true',
    'gamerule spawn_mobs false',
    'gamerule fire_spread_radius_around_player 0',
    'gamerule advance_time false',
    'gamerule advance_weather false',
    'gamerule entity_drops false',
    'gamerule random_tick_speed 0',
    'fill -15 199 -15 15 199 15 minecraft:bedrock',
    'fill -15 200 -15 15 200 15 minecraft:stone',
    'fill -15 201 -15 15 215 15 minecraft:air',
    'kill @e[type=!player]',
    'difficulty normal',
    'weather clear',
    'time set 6000',
  ]);
  await rc.cmds([`gamemode survival ${name}`, `clear ${name}`, `effect clear ${name}`]);
  // Full health, so a scenario that damages the player measures ITS OWN damage.
  // `/damage` accumulates across the two sessions of one scenario run (the world
  // is shared), and without a reset a 10-block fall measured 3.5 HP left on the
  // second session against 12 on the first — the first four runs of the `fall`
  // scenario reported that as a server DIFF. `instant_health` is the only command
  // that raises health (there is no `/heal`), and `effect clear` drops the
  // leftover saturation it grants.
  await rc.cmd(`effect give ${name} minecraft:instant_health 1 100 true`);
  await sleep(250);
  await rc.cmd(`effect clear ${name}`);
  await rc.cmd(`tp ${name} 0.5 201 0.5 0 0`);
  await sleep(400);
}

async function clearInventory(rc, name) {
  await rc.cmds([`clear ${name}`, `effect clear ${name}`, 'kill @e[type=item]']);
  await sleep(250);
}

/// A block-state id's comparable form: its block name and its property values.
///
/// The wire id is only comparable across servers when the *state* is a function
/// of the action. `minecraft-data`'s table gives the block and its property list
/// per id; the registry enumerates a block's states with the LAST property
/// varying fastest (cocoa: `facing` steps before `age`), and a boolean's values
/// are `[true, false]`, which is what decodes `cave_vines` id 33639 back to
/// `[age=16, berries=false]`. A scenario that compares states this way drops the
/// properties vanilla itself rolls (see `place_variants`).
function decodeBlockState(id) {
  const def = mcData.blocksByStateId && mcData.blocksByStateId[id];
  if (!def || !Array.isArray(def.states)) return { block: `unknown:${id}`, props: {} };
  let off = id - def.minStateId;
  const props = {};
  for (let i = def.states.length - 1; i >= 0; i--) {
    const p = def.states[i];
    const n = p.num_values;
    const values = p.values || ['true', 'false'];
    props[p.name] = values[off % n];
    off = Math.floor(off / n);
  }
  // `minecraft-data` names a block `cave_vines`; the registry key the packets
  // carry is `minecraft:cave_vines`, and every other name in this harness is
  // written that way.
  const block = def.name.includes(':') ? def.name : `minecraft:${def.name}`;
  return { block, props };
}

/// Put one block in place and wait for both servers to have flushed the reply
/// traffic, so a capture window that opens afterwards sees only the scenario.
async function blockAndWait(rc, pos, block) {
  await rc.cmd(`setblock ${pos} ${block}`);
  // Two server ticks plus the flush: `setblock` answers with a `block_update`
  // (and, for a container, `block_entity_data`), and the answer is written by
  // the tick loop, not by the command thread.
  await sleep(300);
}

/// Break one block, turning a client-side refusal into a recorded note rather
/// than an opaque scenario FAIL. `bot.dig` rejects when the client's own model
/// says the block is out of reach or not in view (a limit of the harness, not of
/// the server), and the packets that DID arrive are still worth comparing.
async function digOrReport(bot, pos, label) {
  const block = bot.blockAt(pos);
  if (!block || block.name === 'air') {
    console.log(`   note: ${label} at ${pos} is ${block ? block.name : 'unloaded'} — nothing to dig`);
    return;
  }
  try {
    await bot.dig(block, true);
  } catch (e) {
    console.log(`   note: dig ${label} threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
  }
}


/// A fresh, empty 27-slot chest at `pos` holding `items` (`[slot, "id", count]`).
/// `setblock` + `item replace` write the block entity and answer with
/// `block_update`/`block_entity_data`; the wait lets both servers flush so the
/// capture window that follows sees only the container's own traffic.
async function chestAndWait(rc, pos, items) {
  // `setblock` onto the SAME block keeps its contents (vanilla leaves an unchanged block alone), so a chest
  // or furnace left by an earlier run would carry its items and cook progress into this one. Clear first.
  await rc.cmd(`setblock ${pos} minecraft:air`);
  await sleep(200);
  await rc.cmd(`setblock ${pos} minecraft:chest`);
  await sleep(200);
  for (const [slot, id, count] of items) {
    await rc.cmd(`item replace block ${pos} container.${slot} with ${id} ${count}`);
  }
  await sleep(300);
}

/// A furnace at `pos` with the given contents (`[slot, "id", count]`) and the
/// given burn/cook state. `container.0/1/2` is input/fuel/output.
async function furnaceAndWait(rc, pos, items) {
  await rc.cmd(`setblock ${pos} minecraft:air`);
  await sleep(200);
  await rc.cmd(`setblock ${pos} minecraft:furnace`);
  await sleep(200);
  for (const [slot, id, count] of items) {
    await rc.cmd(`item replace block ${pos} container.${slot} with ${id} ${count}`);
  }
  await sleep(300);
}

/// Wait until the client actually has an entity of `name` in view. A freshly
/// summoned mob reaches the client one or two ticks later; attacking before that
/// sends nothing, and whether it arrives in time depends on how loaded the host
/// is — which is how a control run (same server, twice) produced a DIFF.
async function awaitMob(bot, name, timeoutMs = 4000, maxDist = 6) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    if (nearestNamed(bot, name, maxDist)) return true;
    await sleep(100);
  }
  return false;
}

/// Wait until the client holds no entity of `name` within `radius` of the bot. A step that re-summons a mob of the same
/// kind after `uhcMobSetup`/`uhcNetherRoom` killed the previous step's mob must wait for that mob's `entity_destroy`:
/// the kill reaches the server at once, but the destroy can land after the new mob's spawn, so `awaitMob` returned on
/// the stale one (the blaze's stale-mob race, `uhc-blaze`). Call it between the kill and the summon.
async function awaitGone(bot, name, timeoutMs = 4000, radius = 16) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    if (!nearestNamed(bot, name, radius)) return true;
    await sleep(50);
  }
  return false;
}

/// Remove every `name` mob from the Nether and wait until the bot's client holds none. A killed mob is not gone at once:
/// `LivingEntity.tickDeath` keeps it for 20 ticks (`deathTime >= 20`), still in the client's entity table and still the
/// nearest target, and a size>1 slime splits only when it is finally removed (`Slime.remove`, `Slime`), so the
/// children appear a second later and need the same kill. `kill` answers "No entity was found" once nothing living is left;
/// two such answers a dying-time apart mean the chain ended, and `awaitGone` then waits for the last `entity_destroy`.
async function clearMobsOf(rc, bot, name) {
  let quiet = 0;
  for (let i = 0; i < 12 && quiet < 2; i++) {
    const answer = await rc.cmd('execute in minecraft:the_nether run kill @e[type=minecraft:' + name + ']');
    quiet = /No entity/i.test(String(answer)) ? quiet + 1 : 0;
    await sleep(1100);
  }
  if (!(await awaitGone(bot, name, 6000, 64))) console.log(`   note: a ${name} was still on the client after the kills`);
}

/// The nearest entity of `name` within `maxDist`, by scanning the client's own
/// entity table. `bot.nearestEntity` only consults the entities mineflayer has
/// admitted to its world model, which lags a freshly spawned mob by a tick or
/// two, and a `null` there made a step do nothing on one side only.
function nearestNamed(bot, name, maxDist = 6) {
  let best = null;
  let bestD = Infinity;
  for (const e of Object.values(bot.entities)) {
    if (!e || e === bot.entity || e.name !== name) continue;
    const d = e.position.distanceTo(bot.entity.position);
    if (d < bestD && d <= maxDist) {
      bestD = d;
      best = e;
    }
  }
  return best;
}

/// The server's own health for the entity `selector`, or `null` if the command
/// did not answer with a number.
async function serverHealth(rc, selector) {
  const out = await rc.cmd(`data get entity ${selector} Health`);
  const m = /(-?\d+(?:\.\d+)?)f?\b/.exec(String(out || '').split(':').pop() || '');
  return m ? parseFloat(m[1]) : null;
}

/// Attack `target` repeatedly until the SERVER reports its health dropped below
/// `before`, then stop.
///
/// A single `bot.attack()` is not a deterministic input: it depends on the
/// client's own raycast succeeding at that instant, which on a loaded host can
/// miss by a tick — and a missed attack makes the step's whole point (the
/// damage/hurt/knockback packet set) appear on one side only. Retrying until the
/// server's Health confirms the hit turns "did the raycast land" into a settled
/// precondition, so the capture window that follows contains the hit on both
/// sides. Returns whether the hit landed.
async function attackUntilDamaged(bot, rc, selector, target, tries = 12) {
  const before = await serverHealth(rc, selector);
  if (before === null) return false;
  for (let i = 0; i < tries; i++) {
    const t = target() || nearestNamed(bot, selector.split('[')[0].replace('minecraft:', '').replace('type=', ''));
    if (t) await orNote('attack', () => bot.attack(t));
    await TICKS(4);
    const now = await serverHealth(rc, selector);
    if (now !== null && now < before) return true;
  }
  return false;
}

/// Whether the entity `selector` is dead or gone server-side: `/data get`
/// fails for a removed entity, and reports `Health 0` for one in its 20-tick
/// death animation (`LivingEntity.tickDeath`, `LivingEntity`).
async function serverDead(rc, selector) {
  const h = await serverHealth(rc, selector);
  return h === null || h <= 0;
}

/// `attackUntilDamaged` keeps attacking until the SERVER reports the target
/// dead. Whether a mob dies inside a capture window is kill timing, not
/// contract — and the death statuses (3 then 60) are the only `entity_status`
/// this comparison can see, so a mob that survives its window made one side
/// send none (uhc-enchants oracle-vs-ours DIFF, 2/5).
async function attackUntilDead(bot, rc, selector, target, tries = 20) {
  for (let i = 0; i < tries; i++) {
    if (await serverDead(rc, selector)) return true;
    const t = target() || nearestNamed(bot, selector.split('[')[0].replace('minecraft:', '').replace('type=', ''));
    if (t) await orNote('attack', () => bot.attack(t));
    await TICKS(4);
  }
  return serverDead(rc, selector);
}

/// Run `fn` and swallow a mineflayer-side refusal into a note: a client that
/// cannot reach/see the target is a harness limit, not a server statement, and
/// the packets that DID arrive are still worth comparing.
async function orNote(label, fn) {
  try {
    await fn();
  } catch (e) {
    console.log(`   note: ${label} threw (${String(e.message).slice(0, 140)}) — comparing what arrived`);
  }
}

// ---------------------------------------------------------------------------
// Playtest-class scenarios: shared helpers (`wt/v263pdiff`)
// ---------------------------------------------------------------------------

/// Item entity type id in 26.3 (`minecraft-data` 26.3 `entities.json`: item 72). The 26.2 id 71 that
/// `pvpdeath` pins is NOT this one.
const ENTITY_ITEM_263 = 72;

/// `data get entity <selector> <field>` as a number, or null when the entity or the field is absent.
/// The reply reads `<Name> has the following entity data: <value>`, with an `f`/`s`/`b` suffix on floats,
/// shorts and bytes.
async function dataNum(rc, selector, field) {
  const out = await rc.cmd(`data get entity ${selector} ${field}`);
  const m = /^(-?\d+(?:\.\d+)?)/.exec(String(out || '').split(':').pop().trim());
  return m ? parseFloat(m[1]) : null;
}

/// Poll `selector`'s `field` over RCON until `ok(value)` holds. True if it did before the deadline.
async function awaitData(rc, selector, field, ok, timeoutMs) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    const v = await dataNum(rc, selector, field);
    if (v !== null && ok(v)) return true;
    if (Date.now() >= until) return false;
    await sleep(150);
  }
}

/// Poll until the OBSERVER's player-info shows `name` in game mode `id`
/// (0 survival … 3 spectator). This is the same tab-list state a real
/// client exposes on both servers, so it pins the step boundary on the
/// transition's LAST packet (`PlayerInfoUpdate`) instead of on a fixed
/// `TICKS()` guess — the skew that let a transition's packets land in the
/// next window on one side.
async function waitObserverGamemode(observer, name, id, timeoutMs = 10000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    if (observer?.players?.[name]?.gamemode === id) return true;
    if (Date.now() >= until) return false;
    await sleep(100);
  }
}

/// Poll until `bot.entity.effects` (the client's own tracked effect map,
/// fed by `entity_effect`/`remove_entity_effect`) has at least `n` entries.
async function waitOwnEffectCount(bot, n, timeoutMs = 10000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    if (bot.entity && Object.keys(bot.entity.effects || {}).length >= n) return true;
    if (Date.now() >= until) return false;
    await sleep(100);
  }
}

/// Poll until the OBSERVER's `entities` map does (or does not) hold `eid` —
/// the subject's `entity_destroy`/`spawn_entity`, not just the tab
/// list. `waitObserverGamemode` pins on `player_info`, which vanilla sends
/// before the entity un-pairs/re-pairs, so a step that closed on the tab
/// list alone let the destroy land in the next window on one side and read
/// as a DIFF on the oracle-vs-oracle control.
async function waitObserverEntity(observer, eid, present, timeoutMs = 10000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    const has = observer?.entities && observer.entities[eid] !== undefined;
    if (has === present) return true;
    if (Date.now() >= until) return false;
    await sleep(50);
  }
}

/// Poll until the OBSERVER's view of `eid` does (`present` true) or does not carry the sprint speed modifier
/// (`minecraft:sprinting`, `LivingEntity`). That is the attribute packet the server sends for
/// `setSprinting`, so a sprint step closes on it instead of a fixed tick count.
async function waitObserverSprintModifier(observer, eid, present, timeoutMs = 10000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    const attrs = observer?.entities?.[eid]?.attributes || {};
    const has = Object.values(attrs).some((a) => (a.modifiers || []).some((m) => m.uuid === 'minecraft:sprinting'));
    if (has === present) return true;
    if (Date.now() >= until) return false;
    await sleep(20);
  }
}

/// Poll until the OBSERVER stands on the block (x, y, z): its client has the column under it, so it is not falling through
/// terrain that has not arrived yet. A fall through the air kills the observer on the oracle, and its respawn re-pairs
/// every entity into the next compared window (`sprint-stop`, 2026-11-25). A `/tp` to whole coordinates centres the player
/// on that block (`tp 6 201 6` leaves the observer at 6.5, 201, 6.5), so x and z are compared to the block centre.
async function waitObserverStanding(observer, x, y, z, timeoutMs = 10000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    const e = observer?.entity;
    if (e && e.onGround && Math.abs(e.position.x - (x + 0.5)) < 0.5 && Math.abs(e.position.y - y) < 0.5 && Math.abs(e.position.z - (z + 0.5)) < 0.5) return true;
    if (Date.now() >= until) return false;
    await sleep(50);
  }
}

/// Current value (`true` / `false`) of a gamerule, or null.
async function gameruleValue(rc, name) {
  const m = /: (true|false)\s*$/.exec(String(await rc.cmd(`gamerule ${name}`) || ''));
  return m ? m[1] : null;
}

/// `mob_drops` as the world had it before a drops scenario, per server, so the teardown can put it back.
const savedMobDrops = new WeakMap();

/// Turn the loot gamerules on for a drops scenario. `platform()` switches `entity_drops` off each run.
async function dropsOn(rc) {
  if (!savedMobDrops.has(rc)) savedMobDrops.set(rc, (await gameruleValue(rc, 'mob_drops')) ?? 'true');
  await rc.cmds(['gamerule mob_drops true', 'gamerule entity_drops true']);
}

/// Teardown of a drops scenario: restore `mob_drops`, and leave `entity_drops` as `platform()` expects.
async function dropsOff({ rc }) {
  const was = savedMobDrops.get(rc);
  if (was !== undefined) {
    await rc.cmd(`gamerule mob_drops ${was}`);
    savedMobDrops.delete(rc);
  }
  await rc.cmd('gamerule entity_drops false');
}

/// The setup every melee step shares: a NoAI, Silent, persistent mob one block in front of the player, and
/// the player holding a diamond sword on the platform.
async function meleeSetup(bot, rc, mob) {
  await rc.cmds([
    'kill @e[type=!player]',
    'kill @e[type=item]',
    'kill @e[type=experience_orb]',
    'effect clear ' + bot.username,
    'clear ' + bot.username,
    'gamemode survival ' + bot.username,
    'give ' + bot.username + ' minecraft:diamond_sword 1',
    `summon minecraft:${mob} 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}`,
    'tp ' + bot.username + ' 0.5 201 0.5 0 0',
  ]);
  await sleep(500);
  const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
  if (sword) await orNote('equip the sword', () => bot.equip(sword, 'hand'));
  if (!(await awaitMob(bot, mob))) console.log(`   note: the ${mob} never reached the client`);
  await orNote(`lookAt ${mob}`, () => bot.lookAt(new Vec3(1.5, 201.4, 0.5), true));
  await TICKS(4);
}

/// Hit `mob` until the server reports it gone (`data get entity` fails on a dead mob). The hits are 14 ticks
/// apart: a sword's attack strength recharges over its attack delay (`Player.getCurrentItemAttackStrengthDelay`,
/// Player), and an early hit does too little to kill in a dozen tries.
async function meleeKill(bot, rc, mob) {
  const sel = `@e[type=minecraft:${mob},limit=1]`;
  for (let i = 0; i < 12; i++) {
    if ((await dataNum(rc, sel, 'Health')) === null) return true;
    const target = nearestNamed(bot, mob);
    if (target) await orNote('attack', () => bot.attack(target));
    await TICKS(14);
  }
  if ((await dataNum(rc, sel, 'Health')) === null) return true;
  console.log(`   note: the ${mob} survived 12 hits`);
  return false;
}

/// Wait for the chest at `pos` to be in the client's world, and turn to face it.
async function chestInView(bot, pos) {
  for (let i = 0; i < 80; i++) {
    const b = bot.blockAt(pos);
    if (b && b.name === 'chest') break;
    await sleep(100);
  }
  await orNote('lookAt chest', () => bot.lookAt(pos.offset(-0.5, 0.5, 0.5), true));
  await TICKS(8);
}

/// Two steps, open then close, over a chest that `place` builds. `place(rc, bot)` moves the player too.
function chestLidSteps(place, pos) {
  return [
    {
      name: 'open',
      setup: async ({ rc, bot }) => {
        await rc.cmds(['kill @e[type=!player]', 'kill @e[type=item]', 'effect clear ' + bot.username, 'clear ' + bot.username]);
        await place(rc, bot);
      },
      run: async ({ bot }) => {
        const chest = bot.blockAt(pos);
        if (!chest) {
          console.log('   note: chest block not loaded — comparing what arrived');
          return;
        }
        await orNote('open the chest', async () => {
          try {
            await bot.openContainer(chest);
          } catch (_) {
            await bot.activateBlock(chest);
            await TICKS(4);
          }
        });
        await TICKS(12);
      },
    },
    {
      name: 'close',
      run: async ({ bot }) => {
        if (bot.currentWindow) await orNote('close the chest', () => bot.closeWindow(bot.currentWindow));
        else console.log('   note: no chest window to close');
        await TICKS(12);
      },
    },
  ];
}

/// Throw one held item straight down so it breaks on the platform underfoot —
/// the shape the `potion` and `potionevents` steps need.
async function throwAtFeet(bot, itemName) {
  const item = bot.inventory.items().find((i) => i.name === itemName);
  if (!item) throw new Error('no ' + itemName + ' in the inventory after /give');
  await bot.equip(item, 'hand');
  await TICKS(4);
  await bot.lookAt(new Vec3(0.5, 199.95, 1.5), true);
  bot.activateItem();
  await TICKS(6);
  bot.deactivateItem();
  await TICKS(40);
}

/// Poll the client's own inventory until `name` shows up: a `/give` answers with a `set_slot` after the command
/// returns, so a step that reads the inventory at once can see nothing and compare an empty window.
async function awaitInventoryItem(bot, name, timeoutMs = 6000) {
  const until = Date.now() + timeoutMs;
  while (Date.now() < until) {
    if (bot.inventory.items().some((i) => i.name === name)) return true;
    await sleep(100);
  }
  return false;
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------
//
// Each scenario: `{ label, steps: [{ name, run(ctx) }] }`. `run` gets
// `{ bot, rc, rec, session }` and the recorder is open for it automatically.
//
// The steps are deliberately small and state-free (a platform at y=201, no
// mobs, fixed time), so the only source of divergence is the server's own
// behaviour.
// `clientLimited` records what the client cannot do, so a PASS or DIFF is read
// with the right confidence. Anything named here is a limit of this harness, not
// a statement about the server.
// ---- elytra, portal and End helpers (UhcTravelSweep part 2, 2026-11-23) ----

async function equipNamed(bot, name) {
  const item = bot.inventory.items().find((i) => i.name === name);
  if (!item) throw new Error(`${name} is not in ${bot.username}'s inventory`);
  await bot.equip(item, 'hand');
  await TICKS(2);
}

async function giveAndEquip(rc, bot, name, count = 1) {
  await rc.cmd(`give ${bot.username} minecraft:${name} ${count}`);
  await TICKS(4);
  await equipNamed(bot, name);
}

/// Elytra on the chest, then the player placed in the air at `y` (no ground to land on yet).
async function elytraReady(rc, bot, y) {
  await rc.cmds([
    `item replace entity ${bot.username} armor.chest with minecraft:elytra`,
    `tp ${bot.username} 0.5 ${y} 0.5 0 0`,
  ]);
  await sleep(400);
}

/// `ServerboundPlayerCommandPacket` START_FALL_FLYING, as the real client sends it while airborne.
function startGliding(bot) {
  bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_fall_flying', jumpBoost: 0 });
}

/// A 4x5 obsidian frame in the plane z=5 (interior x 6..7, y 202..204), air inside.
async function buildPortalFrame(rc) {
  await rc.cmds([
    'fill 5 201 5 8 201 5 minecraft:obsidian',
    'fill 5 205 5 8 205 5 minecraft:obsidian',
    'fill 5 202 5 5 204 5 minecraft:obsidian',
    'fill 8 202 5 8 204 5 minecraft:obsidian',
    'fill 6 202 5 7 204 5 minecraft:air',
  ]);
}

/// Flint and steel on the frame's floor block: the fire goes to (6,202,5) and lights the portal.
async function lightPortal(rc, bot) {
  // The frame is at z=5 and the bot's platform cell is at z=0: vanilla's block-interaction reach (4.5 + 1.0)
  // rejects a flint click from there. Stand at (6.5, 201, 3.5), outside the frame, first.
  await rc.cmd(`tp ${bot.username} 6.5 201 3.5 0 0`);
  await TICKS(4);
  await equipNamed(bot, 'flint_and_steel');
  await bot.activateBlock(bot.blockAt(new Vec3(6, 201, 5)), new Vec3(0, 1, 0));
  await TICKS(20);
}

/// Nether arrival pocket: stone floor at y=98, air to y=126, force-loaded (released in the teardown).
/// Same normalisation as `portal_diff.js` so PortalForcer's search is deterministic on both servers.
async function netherPocket(rc) {
  await rc.cmds([
    'execute in minecraft:the_nether run forceload add -16 -16 16 16',
    'execute in minecraft:the_nether run fill -15 98 -15 15 98 15 minecraft:stone',
    'execute in minecraft:the_nether run fill -15 99 -15 15 126 15 minecraft:air',
  ]);
}

/// Waits until the client reports the dimension (`bot.game.dimension`, `minecraft:` stripped); throws on timeout
/// so a missed transfer fails the scenario instead of passing with an empty window.
async function awaitDimension(bot, needle, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  while (!String(bot.game.dimension).includes(needle)) {
    if (Date.now() > deadline) throw new Error(`the bot never reached ${needle} (dimension ${bot.game.dimension})`);
    await sleep(100);
  }
}

/// Steps onto the nearest nether portal block the bot can see (the return portal PortalForcer built, or the
/// original overworld link).
async function enterNearestNetherPortal(rc, bot) {
  const portal = bot.findBlock({ matching: mcData.blocksByName.nether_portal.id, maxDistance: 64 });
  if (!portal) throw new Error('no nether_portal block near the arrival');
  await rc.cmd(`tp ${bot.username} ${portal.position.x + 0.5} ${portal.position.y} ${portal.position.z + 0.5} 0 0`);
}

/// The 12 end portal frames around the 3x3 interior (y=201, x and z in -2..2). `stand` is an air cell outside
/// the ring the bot teleports to before it right-clicks that frame.
function endFrames() {
  const out = [];
  for (const x of [-1, 0, 1]) {
    out.push({ x, z: -2, facing: 'south', stand: [x + 0.5, 201, -3.5] });
    out.push({ x, z: 2, facing: 'north', stand: [x + 0.5, 201, 3.5] });
  }
  for (const z of [-1, 0, 1]) {
    out.push({ x: -2, z, facing: 'east', stand: [-3.5, 201, z + 0.5] });
    out.push({ x: 2, z, facing: 'west', stand: [3.5, 201, z + 0.5] });
  }
  return out;
}

async function endFrameRing(rc) {
  await rc.cmd('fill -2 201 -2 2 201 2 minecraft:air');
  for (const f of endFrames()) await rc.cmd(`setblock ${f.x} 201 ${f.z} minecraft:end_portal_frame[facing=${f.facing}]`);
}

async function placeEye(rc, bot, frame) {
  await rc.cmd(`tp ${bot.username} ${frame.stand[0]} ${frame.stand[1]} ${frame.stand[2]} 0 0`);
  await TICKS(2);
  await bot.activateBlock(bot.blockAt(new Vec3(frame.x, 201, frame.z)), new Vec3(0, 1, 0));
  await TICKS(4);
}


// ---------------------------------------------------------------------------
/// `hunger` setup: full food and saturation (`SaturationMobEffect` feeds `FoodData.eat(amplifier + 1, 1.0)`,
/// clamped to 20 food and 20 saturation, SaturationMobEffect), full health (`instant_health`),
/// and the natural regeneration rule OFF. Exhaustion is deliberately NOT reset: it carries across steps.
async function hungerFull(rc, bot) {
  await rc.cmds([
    'gamemode survival ' + bot.username,
    'gamerule natural_health_regeneration false',
    'effect clear ' + bot.username,
    `effect give ${bot.username} minecraft:instant_health 1 255 true`,
    `effect give ${bot.username} minecraft:saturation 1 255 true`,
    'fill -12 201 -12 12 203 12 minecraft:air',
  ]);
  await sleep(500);
}

/// `hunger` eat setup: drain until the client sees food 0. Saturation drains first, then food, so
/// the drain ends at food 0 and saturation 0 whatever exhaustion was carried in (HungerMobEffect,
/// FoodData): the eaten food then starts from the same state on both servers.
///
/// The spot and the item are set BEFORE the drain, so that from food 0 to the end of the eat there is
/// nothing but one `effect clear` round trip. Starvation is the reason: at food 0 the food tick counts
/// `tickTimer` up and hurts the player 1 HP when it reaches 80 (FoodData, `tickTimer >= 80`),
/// and a window that opened late caught that hit. Measured with a 2.5 s pause after food 0: every eat
/// window then held a `damage_event` and an `update_health` at 19 HP, and the unpaused control passed
/// only 3 runs in 4 (its last run differed in one eat step's distinct-state count). Eating takes 4 + 32
/// ticks from the window's opening, well under the 80 the timer needs.
async function hungerEat(rc, bot, item) {
  await rc.cmd('clear ' + bot.username);
  await hungerFull(rc, bot);
  await rc.cmds([
    `tp ${bot.username} 0.5 201 0.5 0 0`,
    `give ${bot.username} minecraft:${item} 1`,
    `effect give ${bot.username} minecraft:hunger 160 255 true`,
  ]);
  const until = Date.now() + 30000;
  while (Date.now() < until && bot.food !== 0) await sleep(50);
  if (bot.food !== 0) console.log(`   note: ${item} drain never reached food 0 (food ${bot.food})`);
  // The hunger effect has ticks left when the client first sees food 0; with food and saturation at 0
  // nothing spends its exhaustion into food, so the clear is the last server change before the window.
  await rc.cmd(`effect clear ${bot.username}`);
}

/// Eat the held-to-be item: equip it, hold 4 ticks, then `consume` (the use lasts its own duration).
async function eatHeld(bot, item) {
  const stack = bot.inventory.items().find((i) => i.name === item);
  if (!stack) throw new Error(`no ${item} in the inventory after /give`);
  await bot.equip(stack, 'hand');
  await TICKS(4);
  try {
    await bot.consume();
  } catch (e) {
    console.log(`   note: consume ${item} threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
  }
  await TICKS(30);
}

/// A sealed Nether room for the UHC mob scenarios: a stone floor at y 59, walls and a roof closing it at y 72, air inside,
/// and the bot on the floor at (0.5, 60, 0.5). The chunks are force-loaded, so both servers get the same fill. It is
/// refilled every step, because fireballs and explosions break the walls. Natural spawning is off, and the room's own
/// mobs are killed first.
async function uhcNetherRoom(rc, bot) {
  const nether = 'execute in minecraft:the_nether run ';
  await rc.cmds([
    nether + 'forceload add -17 -17 17 17',
    nether + 'fill -16 58 -16 16 73 16 minecraft:air',
    nether + 'fill -16 59 -16 16 59 16 minecraft:stone',
    nether + 'fill -16 60 -16 -16 72 16 minecraft:stone',
    nether + 'fill 16 60 -16 16 72 16 minecraft:stone',
    nether + 'fill -16 60 -16 16 72 -16 minecraft:stone',
    nether + 'fill -16 60 16 16 72 16 minecraft:stone',
    nether + 'fill -16 73 -16 16 73 16 minecraft:stone',
    nether + 'kill @e[type=!player]',
    nether + 'kill @e[type=item]',
    'gamerule spawn_mobs false',
    'gamerule entity_drops false',
    'effect clear ' + bot.username,
    'clear ' + bot.username,
    'gamemode survival ' + bot.username,
    'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
    nether + 'tp ' + bot.username + ' 0.5 60 0.5 0 0',
  ]);
  await awaitDimension(bot, 'the_nether');
  await sleep(250);
  await rc.cmd('effect clear ' + bot.username);
  await sleep(400);
}

/// Undo a UHC mob scenario after its windows close: kill the room's mobs, wait out a fire the bot may carry (the remaining
/// fire ticks are saved with the player, so the next session would start burning), and return the bot to the overworld
/// platform every scenario starts from.
async function uhcNetherTeardown(rc, bot) {
  await rc.cmd('execute in minecraft:the_nether run kill @e[type=!player]');
  await rc.cmd('gamerule entity_drops false');
  await sleep(6000);
  await rc.cmd(`execute in minecraft:overworld run tp ${bot.username} 0.5 201 0.5 0 0`);
  await sleep(400);
}

// UHC mob scenarios (2026-11-23, `wt/pdiffmobs`): night (`time set 18000`; `advance_time false` keeps it there, so no mob
// burns in the sun), no natural spawning (`platform`), every other mob cleared, the bot healed and its inventory emptied.
// The platform is re-filled around the spawn point, because a creeper's blast leaves holes in it.
async function uhcMobSetup(rc, bot) {
  await rc.cmds([
    'kill @e[type=!player]',
    'kill @e[type=item]',
    'effect clear ' + bot.username,
    'effect give ' + bot.username + ' minecraft:instant_health 1 255',
    'clear ' + bot.username,
    'gamerule mob_griefing true',
    'time set 18000',
    'weather clear',
    'fill -6 200 -6 8 200 6 minecraft:stone',
    'fill -6 201 -6 8 215 6 minecraft:air',
    'tp ' + bot.username + ' 0.5 201 0.5 0 0',
  ]);
  await sleep(500);
}

// `ServerboundSpectatorActionPacket` as the 26.3 server reads it. Its payload is
// `ByteBufCodecs.OPTIONAL_VAR_INT` (`ByteBufCodecs`): 0 for no target,
// otherwise id + 1. Packet id 0x3F: `GameProtocols` registers the serverbound
// packets in order (attack = 0x01, `teleport_to_entity` = 0x40 in minecraft-data).
// mineflayer's 26.3 schema writes that field as a bool plus VarInt and has no entry
// for the packet name, so the frame is built here: the server rejects the schema's
// bytes and the next packet on the stream fails to decode.
function spectatorActionFrame(entityId) {
  const out = [0x3f];
  let v = entityId === undefined || entityId === null ? 0 : entityId + 1;
  do {
    let b = v & 0x7f;
    v >>>= 7;
    if (v) b |= 0x80;
    out.push(b);
  } while (v);
  return Buffer.from(out);
}

// The subject's view of another player's entity, once it is in view. `setup`
// runs before the capture window opens, so the spawn is never compared.
async function peerEntity(bot, name, timeoutMs = 5000) {
  const until = Date.now() + timeoutMs;
  for (;;) {
    const entity = bot.players[name]?.entity;
    if (entity) return entity;
    if (Date.now() > until) throw new Error(`no entity in view for ${name}`);
    await sleep(100);
  }
}

// The uhc-enderman pen. Stone walls at feet level and a stone roof above the enderman's head keep it in the middle cell
// (x 5, y 201, z 0): its stroll goal keeps moving it (`Enderman`, probability 0.0F), and unpinned it walks out of the
// bot's view, so the stare flag (key 18) and the arrow hit's teleport landed in one run and not the other. The box its take
// goal samples (x 3..7, y 201..203, z -2..2) then holds stone and air only. The roof is at y 204: the enderman is 2.9 blocks
// tall, so a roof at 203 suffocates it, and a suffocation hurt teleports it (`Enderman`).
async function enderPen(rc) {
  await rc.cmds([
    'fill 3 201 -2 7 201 2 minecraft:stone',
    'setblock 5 201 0 minecraft:air',
    'fill 3 204 -2 7 204 2 minecraft:stone',
  ]);
}

const SCENARIOS = {
  // A bad omen in sight of a trial spawner turns it ominous: `applyOminous` writes the
  // block with `ominous=true` (`TrialSpawner`), and
  // `transformBadOmenIntoTrialOmen` (`TrialSpawnerStateData`) swaps the bad
  // omen for a trial omen one level up. On the wire: the spawner's `block_change` and the
  // `entity_effect` SET for trial omen (amplifier 0) with the bad omen removed.
  'trial-omen': {
    label: 'trial-omen: bad omen in sight makes a trial spawner ominous (26.3)',
    focus: new Set(['block_change', 'entity_effect']),
    steps: [
      {
        name: 'place-spawner-and-omen',
        box: [-1, 200, -1, 1, 202, 1],
        run: async ({ rc, bot }) => {
          // Bare `setblock` plus `data merge block`: our `setblock` refuses block-entity NBT (see `trial-cycle`).
          await rc.cmd('setblock 0 201 0 minecraft:trial_spawner');
          await rc.cmd(
            'data merge block 0 201 0 {normal_config:"minecraft:trial_chamber/melee/zombie/normal",ominous_config:"minecraft:trial_chamber/melee/zombie/ominous"}',
          );
          await TICKS(20);
          await rc.cmd(`effect give ${bot.username} minecraft:bad_omen 1000 1`);
          await TICKS(60);
        },
      },
    ],
  },

  // A whole normal trial-spawner cycle with a player in range: detection (WAITING_FOR_PLAYERS →
  // ACTIVE), one mob per spawn (`TrialSpawnerState`, `markUpdated` at :108 on the spawn
  // branch), the wave's end (WAITING_FOR_REWARD_EJECTION), the shutter (EJECTING_REWARD) and
  // the close into COOLDOWN (`TrialSpawnerState`). Every state change is
  // `TrialSpawnerBlockEntity.setState` (`setChanged` + `setBlockAndUpdate`, so a `block_change`)
  // and every `markUpdated` is `TrialSpawnerBlockEntity.markUpdated` (`:98-103`: `setChanged` +
  // `sendBlockUpdated`, which is the `tile_entity_data` packet). The bot kills each wave's mobs
  // so the state machine advances without waiting out a wave; the comparison is shape-only, so
  // tick timing and the mob count per window are not part of it.
  'trial-cycle': {
    label: 'trial-cycle: detect, waves, reward ejection and cooldown send their state updates (26.3)',
    shapeOnly: true,
    focus: new Set(['block_change', 'tile_entity_data', 'world_event']),
    steps: [
      {
        name: 'cycle',
        // Only the spawner's cell: fluid states elsewhere in the platform change on one server only.
        box: [-1, 200, -1, 1, 202, 1],
        setup: async ({ rc, bot }) => {
          // `setblock` with block-entity NBT is refused by our command parser (`world_cmds.rs`
          // `parse_block_state`: "No NBT block-entity tags"), so the spawner is placed bare and its
          // config is merged in with `data merge block`, which both servers accept.
          // Clear the cell first: a spawner left by an earlier run may keep its block entity and its
          // cooldown, and then the cycle never starts (seen on the oracle after one run).
          await rc.cmd('setblock 0 201 0 minecraft:air');
          await rc.cmd('setblock 0 201 0 minecraft:trial_spawner');
          await rc.cmd(
            'data merge block 0 201 0 {normal_config:"minecraft:trial_chamber/melee/zombie/normal",ominous_config:"minecraft:trial_chamber/melee/zombie/ominous"}',
          );
          // `platform` leaves the bot on the spawner's cell; step it 6 blocks off (inside the 14-block
          // `required_player_range`, `TrialSpawner`) so the spawner can detect it.
          await rc.cmd(`tp ${bot.username} 4.5 201 4.5 0 0`);
          // `canSpawnInLevel` needs `spawn_mobs` (`TrialSpawner`); `platform` sets it false.
          await rc.cmd('gamerule spawn_mobs true');
          await rc.cmd(`gamemode survival ${bot.username}`);
          await TICKS(20);
        },
        run: async ({ rc }) => {
          for (let round = 0; round < 40; round++) {
            await rc.cmd('kill @e[type=minecraft:zombie,x=0,y=201,z=0,distance=..30]');
            await TICKS(40);
          }
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('gamerule spawn_mobs false');
    },
  },

  // An empty end portal frame takes an eye of ender from the hand: `EndPortalFrameBlock.useItemOn`
  // sets `eye=true`, consumes the eye and plays the fill sound (`block.end_portal_frame.fill`). The
  // stronghold's frames are filled this way (`/locate structure stronghold` finds the ring, the
  // eyes finish it). Measured here is the frame's own block change and sound, as a player sees them.
  'end-portal-frame-eye': {
    label: 'end-portal-frame-eye: an eye of ender fills an empty end portal frame (26.3)',
    focus: new Set(['block_change', 'sound_effect', 'world_event']),
    steps: [
      {
        name: 'fill-frame',
        box: [5, 201, 0, 5, 201, 0],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            `tp ${bot.username} 0.5 201 0.5 0 0`,
            'fill -15 201 -15 15 215 15 minecraft:air',
            'setblock 5 201 0 minecraft:end_portal_frame[facing=north,eye=false]',
            `give ${bot.username} minecraft:ender_eye 1`,
          ]);
          await sleep(1500);
          bot.setQuickBarSlot(0);
        },
        run: async ({ bot }) => {
          rawUseItemOn(bot, { x: 5, y: 201, z: 0 }, 1, 0.5, 1, 0.5, 201);
          await TICKS(8);
        },
      },
    ],
  },

  'mob-conversion': {
    label: 'mob-conversion: cure and zombification replace the watched client entity (26.3)',
    focus: new Set(['spawn_entity', 'entity_destroy']),
    // The port retains its server eid. Compare the replacement TYPE and the
    // removed old subject, not whether vanilla allocated a distinct new id.
    spawnTypes: new Set(['villager', 'zombified_piglin'].map(n => mcData.entitiesByName[n].id)),
    relabelAliases: true,
    steps: [
      { name: 'cure', from: 'zombie_villager', to: 'villager', nbt: 'NoAI:1b,ConversionTime:-1', change: '{ConversionTime:1}' },
      { name: 'zombify', from: 'piglin', to: 'zombified_piglin', nbt: 'IsImmuneToZombification:1b', change: '{IsImmuneToZombification:0b,TimeInOverworld:300}' },
    ].map(({ name, from, to, nbt, change }) => ({
      name,
      setup: async ({ rc }) => {
        await rc.cmd('kill @e[tag=pd_conversion]');
        await rc.cmd(`summon minecraft:${from} 3 201 0 {Tags:["pd_conversion"],PersistenceRequired:1b,${nbt}}`);
        await TICKS(12);
      },
      run: async ({ rc, bot }) => {
        const old = Object.values(bot.entities).find(e => e.name === from);
        if (!old) throw new Error(`conversion fixture ${from} is not tracked`);
        const targetType = mcData.entitiesByName[to].id;
        let removed = false;
        let replacement = null;
        let metadata = false;
        const errors = [];
        const onPacket = (p, meta) => {
          if (meta.name === 'entity_destroy' && p.entityIds.includes(old.id)) removed = true;
          if (meta.name === 'spawn_entity' && p.type === targetType) {
            // Vanilla adds a distinct id before discarding the old one
            // (Mob). Reusing an id MUST remove first.
            if (p.entityId === old.id && !removed) errors.push('reused id added before old remove');
            replacement = p.entityId;
          }
          if (meta.name === 'entity_metadata' && replacement !== null && p.entityId === replacement) metadata = true;
        };
        bot._client.on('packet', onPacket);
        try {
          await rc.cmd(`data merge entity @e[tag=pd_conversion,limit=1] ${change}`);
          await TICKS(40);
          if (errors.length || !removed || replacement === null || !metadata) {
            throw new Error(`conversion ${from}->${to}: removed=${removed} add=${replacement} metadata=${metadata} ${errors.join('; ')}`);
          }
        } finally {
          bot._client.removeListener('packet', onPacket);
        }
      },
    })),
    teardown: async ({ rc }) => { await rc.cmd('kill @e[tag=pd_conversion]'); },
  },
  // Pairing metadata. `ServerEntity`'s first `set_entity_data` is
  // `SynchedEntityData.getNonDefaultValues()` (`ServerEntity`),
  // and the first `sendChanges` re-sends the slots the constructor/NBT `set`
  // calls dirtied (`sendDirtyEntityData`, `:336-349`). Two servers that agree
  // on the entity state must therefore put the SAME entry lists on the wire —
  // a fresh zombie only `9:float` (health 20.0 off its `1.0F` default), a white
  // sheep nothing beyond the base slots that moved. `wt/pairmeta` filters every
  // accessor through the vanilla default table (`entity::meta_defaults`), so a
  // slot still at its registered default no longer rides along; the flush half
  // (`ServerEntity`) is why every one of these spawns sends its
  // set TWICE.
  //
  // `spawnScoped`: the window also carries `entity_metadata` for whatever else
  // was in view (a mob that took damage, a burning one), and which of those land
  // inside 15 ticks is world churn. Scope the comparison to the spawns and their
  // spawn ordinal, so both sides compare "1st spawn, 2nd spawn, …".
  'mob-pairing': {
    label: 'mob-pairing: fresh spawns pair with the non-default metadata set (26.3)',
    focus: new Set(['spawn_entity', 'entity_metadata']),
    // The feet positions of the nine summons in the step below, in the same order.
    // Centred (x.5): `summon` centre-corrects integer x/z (`WorldCoordinate`,
    // `Vec3Argument.vec3()`), and our parser does not yet (follow-up, `entity_cmds.rs` `parse_xyz`),
    // so integer coordinates would place the two servers' spawns differently.
    // only spawns at these coordinates enter the comparison. The world spawns on
    // its own too (a stored mob whose chunk streams in as the bot's view fills, a
    // natural spawn), and those land in the window on one side only — measured: a
    // natural chicken in the oracle's window, absent from ours, 9 spawns against 8.
    // `run` checks this list against the summon lines so the two cannot drift.
    spawnScoped: {
      at: [
        [2.5, 201, 2.5], [4.5, 201, 2.5],
        [2.5, 201, 4.5], [4.5, 201, 4.5],
        [2.5, 201, 6.5], [6.5, 201, 6.5],
        [8.5, 201, 2.5], [8.5, 201, 4.5], [8.5, 201, 6.5],
      ],
    },
    steps: [
      {
        name: 'summon-pairing',
        setup: async ({ rc }) => {
          await rc.cmd('kill @e[tag=pd_pairing]');
          // Night, so no sun burn: a sky-lit monster rolls
          // `random.nextFloat() * 30 < (brightness - 0.4) * 2` every tick
          // (`Mob.isSunBurnTick`, `Mob`) and ignites for 8s
          // (`:487-497`), which writes the shared-flags fire bit and its falling
          // health at a tick each server samples on its own RNG. Measured on the
          // same binaries at noon: ours 17 vs the oracle's 16 `entity_metadata` in
          // one run, 17 vs 24 in the next. `MONSTERS_BURN` is false at night, so
          // the roll is the only thing this removes; `teardown` restores noon.
          await rc.cmd('time set 18000');
        },
        run: async ({ rc }) => {
          // Two blocks apart so cramming damage never lands inside the window,
          // `NoAI` so no AI write rides along (it sets `DATA_MOB_FLAGS_ID`), and
          // `PersistenceRequired` so none despawns mid-capture.
          const mob = (nbt) => `{Tags:["pd_pairing"],PersistenceRequired:1b,NoAI:1b,${nbt}}`;
          const summons = [
            // Only mobs whose `finalizeSpawn` draws nothing random: a sheep's
            // colour or a slime's size would differ between the two servers and
            // read as a pairing divergence that is only RNG.
            'minecraft:zombie 2.5 201 2.5 ' + mob('IsBaby:0b'),
            'minecraft:zombie 4.5 201 2.5 ' + mob('IsBaby:1b'),
            'minecraft:armor_stand 2.5 201 4.5 {Tags:["pd_pairing"],NoGravity:1b}',
            'minecraft:villager 4.5 201 4.5 ' + mob('Age:-24000'),
            'minecraft:creeper 2.5 201 6.5 ' + mob(''),
            'minecraft:snow_golem 6.5 201 6.5 ' + mob(''),
            // Base `Entity` slots only: `show_bottom` is `true`, its registered
            // value (`EndCrystal`), so no metadata packet at all.
            'minecraft:end_crystal 8.5 201 2.5 {Tags:["pd_pairing"]}',
            // `DATA_ITEM_STACK` is the thrown stack, off the `ItemStack.EMPTY`
            // default (`ItemEntity`).
            'minecraft:item 8.5 201 4.5 {Tags:["pd_pairing"],Item:{id:"minecraft:diamond_sword",count:1}}',
            // `DATA_VALUE` 7 off its 0 default (`ExperienceOrb`).
            'minecraft:experience_orb 8.5 201 6.5 {Tags:["pd_pairing"],Value:7}',
            // No primed TNT here, unlike the other spawn rows: its fuse is
            // re-pushed on its own tick counter, so how many flushes land inside
            // the window is sampling (measured 21, 22 and 19 on the same
            // binaries), not the spawn contract this row is about. A ticking
            // entity's all-default pairing is covered by the testkit test.
          ];
          // The roster `spawnScoped.at` pins the window to, read back out of the
          // summon lines so the two cannot drift apart: a position that matches no
          // summon would drop that spawn from BOTH sides and pass vacuously.
          const where = summons.map((s) => s.split(' ').slice(1, 4).map(Number));
          const pinned = SCENARIOS['mob-pairing'].spawnScoped.at;
          if (JSON.stringify(where) !== JSON.stringify(pinned)) {
            throw new Error(`mob-pairing spawnScoped.at is out of step with the summons: ${JSON.stringify(where)}`);
          }
          for (const summon of summons) {
            await rc.cmd(`summon ${summon}`);
            await TICKS(1);
          }
          await TICKS(4);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[tag=pd_pairing]');
      // `setupPlatform` sets noon for every scenario; give it back.
      await rc.cmd('time set 6000');
    },
  },
  // Playtest row 5/6: sprint must show up as vanilla shows it — the
  // `generic.movement_speed` *modifier* (id 1, +30 %, MULTIPLY_TOTAL) that the
  // client's FOV uses, and the sprinting bit in `entity_metadata` shared flags.
  // A missing modifier on the stop packet is what leaves the FOV stuck.
  sprint: {
    label: 'sprint: START/STOP_SPRINTING sync to other players',
    focus: new Set(['entity_metadata', 'entity_update_attributes']),
    observer: true,
    metadataKeys: true,
    steps: [
      {
        name: 'sprint-start',
        // mineflayer models sprint client-side only: `setControlState('sprint')`
        // never sends `START_SPRINTING` (plugins/physics.js sends only
        // `start_elytra_flying` through `entity_action`). Vanilla turns that
        // packet into `player.setSprinting(true)`
        // (ServerGamePacketListenerImpl), which sets shared flag 3 and
        // applies the movement-speed modifier — the two things the observer
        // must see. So the harness sends the packet the real client sends.
        run: async ({ bot, observer }) => {
          bot.setControlState('forward', true);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_sprinting', jumpBoost: 0 });
          // The step is over once the observer has the modifier, not after a fixed count of ticks.
          await waitObserverSprintModifier(observer, bot.entity.id, true);
          await TICKS(10);
        },
      },
      {
        name: 'sprint-stop',
        run: async ({ bot, observer }) => {
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'stop_sprinting', jumpBoost: 0 });
          bot.setControlState('forward', false);
          // Close on the server's answer, not a tick count: the modifier removal is the packet this step is about
          // (`ServerEntity.sendDirtyEntityData`). The settle covers the rest of the window.
          await waitObserverSprintModifier(observer, bot.entity.id, false);
          await TICKS(10);
        },
      },
    ],
  },

  // Playtest row 5: a click that moves a stack must produce the same
  // `set_slot`/`window_items` traffic; the client's "ghost item" comes from a
  // slot the server never corrected.
  inventory: {
    label: 'inventory: pickup, move between slots, drop',
    // Correction to an earlier note: mineflayer DOES track the window
    // `stateId` (`mineflayer/lib/plugins/inventory.js:33-37`) and both servers
    // accept the click. What differs is that vanilla answers a correctly
    // predicted click with NOTHING (`AbstractContainerMenu.broadcastChanges`
    // finds every `remoteSlot`/`remoteCarried` matching) while we answer with
    // `set_slot` + `set_cursor_item`. The scenario is therefore not
    // client-limited at all: the asymmetry IS the divergence.
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item', 'set_player_inventory']),
    steps: [
      { name: 'give', run: async ({ rc, bot }) => { await rc.cmd(`give ${bot.username} minecraft:stone 16`); await TICKS(6); } },
      {
        name: 'move-slot',
        run: async ({ bot }) => {
          // Hotbar 0 (slot 36) -> slot 9: a plain left-click pick-up/place pair.
          await bot.clickWindow(36, 0, 0);
          await TICKS(3);
          await bot.clickWindow(9, 0, 0);
          await TICKS(6);
        },
      },
      {
        name: 'hotswap',
        run: async ({ bot }) => {
          bot.setQuickBarSlot(1);
          await TICKS(2);
          bot.setQuickBarSlot(0);
          await TICKS(4);
        },
      },
    ],
  },

  // 2026-11-15 inventory playtest regression comparisons (rows 11, 19, 21,
  // 18, 37). Strict item/cursor packets, not shape-only or server-state copies.
  'invsync-cursor': {
    label: 'cursor-only inventory close returns the stack (row 11)',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item', 'set_player_inventory']),
    steps: [{
      name: 'close-cursor-only',
      setup: async ({ rc, bot }) => {
        await rc.cmd(`item replace entity ${bot.username} hotbar.0 with minecraft:oak_log 12`);
        await TICKS(6);
      },
      run: async ({ bot }) => {
        await bot.clickWindow(36, 0, 0);
        await TICKS(3);
        bot._client.write('close_window', { windowId: 0 });
        bot.inventory.selectedItem = null;
        await TICKS(8);
        if (bot.inventory.count(bot.registry.itemsByName.oak_log.id) !== 12) throw new Error('cursor close lost logs');
      },
    }],
  },
  'invsync-bucket': {
    label: 'stacked empty bucket pickup retains unused buckets (row 19)',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item', 'set_player_inventory']),
    steps: [{
      name: 'fill-one-of-three',
      setup: async ({ rc, bot }) => {
        await rc.cmd(`item replace entity ${bot.username} hotbar.0 with minecraft:bucket 3`);
        await blockAndWait(rc, '2 201 2', 'minecraft:water');
        await bot.lookAt(new Vec3(2.5, 201.3, 2.5), true);
        bot.setQuickBarSlot(0);
        await TICKS(4);
      },
      run: async ({ bot }) => {
        H.useHeldItem(bot);
        await TICKS(8);
        if (bot.inventory.count(bot.registry.itemsByName.bucket.id) !== 2) throw new Error('stacked fill lost empty buckets');
        if (bot.inventory.count(bot.registry.itemsByName.water_bucket.id) !== 1) throw new Error('stacked fill has no filled bucket');
      },
    }],
  },
  'invsync-equip': {
    label: 'right-click diamond armour equips and swaps (rows 21, 24)',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item', 'sound_effect']),
    steps: [{
      name: 'equip-diamond-helmet',
      setup: async ({ rc, bot }) => {
        await rc.cmd(`item replace entity ${bot.username} hotbar.0 with minecraft:diamond_helmet`);
        bot.setQuickBarSlot(0);
        await TICKS(6);
      },
      run: async ({ bot }) => {
        H.useHeldItem(bot);
        await TICKS(8);
        if (bot.inventory.slots[5]?.name !== 'diamond_helmet') throw new Error('right-click did not equip diamond helmet');
      },
    }, {
      name: 'swap-iron-helmet',
      setup: async ({ rc, bot }) => {
        await rc.cmd(`item replace entity ${bot.username} hotbar.0 with minecraft:iron_helmet`);
        await TICKS(6);
      },
      run: async ({ bot }) => {
        H.useHeldItem(bot);
        await TICKS(8);
        if (bot.inventory.slots[5]?.name !== 'iron_helmet' || bot.inventory.slots[36]?.name !== 'diamond_helmet') {
          throw new Error('right-click did not swap equipped helmet to hand');
        }
      },
    }],
  },
  // A sneaking player with empty hands opens a chest. `ServerPlayerGameMode.useItemOn` suppresses the block's use
  // only while the hands hold something (`ServerPlayerGameMode`), and `ChestBlock.useWithoutItem` has no
  // sneak check (`ChestBlock`), so vanilla sends open_window and the lid's block_action. Ours sent
  // neither before the chest-sneak fix (`open_chest_menu` refused every sneaking player).
  'chest-sneak-open': {
    label: 'chest-sneak-open: a sneaking player with empty hands opens a chest (open_window + lid)',
    focus: new Set(['open_window', 'block_action', 'close_window']),
    setCompared: new Set(['block_action']),
    steps: [{
      name: 'open-sneaking',
      setup: async ({ rc, bot }) => {
        await rc.cmds(['kill @e[type=!player]', 'kill @e[type=item]', 'effect clear ' + bot.username, 'clear ' + bot.username]);
        await platform(rc, bot.username);
        await rc.cmd('setblock 2 201 0 minecraft:air');
        await sleep(200);
        await rc.cmd('setblock 2 201 0 minecraft:chest');
        await sleep(300);
        await chestInView(bot, new Vec3(2, 201, 0));
        bot.setControlState('sneak', true);
        await TICKS(10);
      },
      run: async ({ bot }) => {
        const chest = bot.blockAt(new Vec3(2, 201, 0));
        if (!chest) {
          console.log('   note: chest block not loaded — comparing what arrived');
          return;
        }
        await orNote('open the chest sneaking', async () => {
          try {
            await bot.openContainer(chest);
          } catch (_) {
            await bot.activateBlock(chest);
            await TICKS(4);
          }
        });
        await TICKS(12);
      },
    }, {
      name: 'close',
      run: async ({ bot }) => {
        if (bot.currentWindow) await orNote('close the chest', () => bot.closeWindow(bot.currentWindow));
        await TICKS(12);
      },
    }],
    teardown: async ({ rc, bot }) => {
      bot.setControlState('sneak', false);
      await rc.cmd('setblock 2 201 0 minecraft:air');
    },
  },
  'invsync-fuel': {
    label: 'lava furnace fuel leaves an empty bucket (row 18)',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item']),
    steps: [{
      name: 'lava-fuel-remainder',
      setup: async ({ rc, bot }) => {
        await furnaceAndWait(rc, '2 201 0', [[0, 'minecraft:raw_iron', 2]]);
        await rc.cmd(`item replace entity ${bot.username} hotbar.0 with minecraft:lava_bucket`);
        await TICKS(6);
        await bot.activateBlock(bot.blockAt(new Vec3(2, 201, 0)));
        await TICKS(6);
        if (!bot.currentWindow) throw new Error('furnace did not open');
      },
      run: async ({ bot }) => {
        await bot.clickWindow(30, 0, 0);
        await bot.clickWindow(1, 0, 0);
        await TICKS(8);
        if (bot.currentWindow.slots[1]?.name !== 'bucket') throw new Error('lava fuel lost its bucket');
        bot.closeWindow(bot.currentWindow);
        await TICKS(4);
      },
    }],
  },
  'invsync-creative-book': {
    label: 'creative drops preserve stored enchantments (row 37)',
    focus: new Set(['spawn_entity', 'entity_metadata']),
    relabelAliases: true,
    steps: [{
      name: 'drop-enchanted-book',
      setup: async ({ rc, bot }) => {
        await rc.cmd(`gamemode creative ${bot.username}`);
        await rc.cmd(`item replace entity ${bot.username} hotbar.0 with minecraft:enchanted_book[stored_enchantments={"minecraft:sharpness":3}]`);
        await TICKS(6);
      },
      run: async ({ bot }) => {
        const Item = H.stackRequire('prismarine-item')(bot.registry);
        const book = bot.inventory.slots[36];
        if (!book || book.name !== 'enchanted_book') throw new Error('component book fixture missing');
        const untrusted = Item.toNotch(book);
        // Creative uses UntrustedSlot: each component value is a byte array,
        // NOT SlotComponent's decoded object (DataComponentPatch.DELIMITED).
        untrusted.components = untrusted.components.map((component) => {
          const encoded = bot._client.serializer.proto.createPacketBuffer('SlotComponent', component);
          let offset = 0;
          while (encoded[offset++] & 0x80) {}
          return { type: component.type, data: encoded.subarray(offset) };
        });
        bot._client.write('set_creative_slot', { slot: -1, item: untrusted });
        await TICKS(8);
        if (!Object.values(bot.entities).some((e) => e.name === 'item')) throw new Error('creative enchanted book drop missing');
      },
    }],
  },

  // Playtest row 5: the 2x2 grid must craft logs -> planks. The client shows
  // the result slot from `window_items`/`set_slot`; a server that never fills
  // slot 0 leaves the grid looking dead.
  crafting: {
    label: 'crafting: 2x2 logs -> planks, take the result',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item', 'craft_progress_bar', 'craft_recipe_response']),
    steps: [
      {
        name: 'grid',
        run: async ({ rc, bot }) => {
          await rc.cmd(`give ${bot.username} minecraft:oak_log 4`);
          await TICKS(6);
          // Window 0: slot 0 result, 1..4 the 2x2 grid, 5..8 armour, 9..35
          // main, 36..44 hotbar, 45 offhand.
          await bot.clickWindow(36, 0, 0); // pick the logs up onto the cursor
          await TICKS(3);
          await bot.clickWindow(1, 0, 0); // one log into the grid
          await TICKS(6);
        },
      },
      {
        name: 'take-result',
        run: async ({ bot }) => {
          await bot.clickWindow(0, 0, 0); // shift-free click on the result
          await TICKS(6);
        },
      },
    ],
  },

  // Playtest §2 (2x2 crafting, shift-click): one log per grid slot by right-click (button 1 places one), then a shift-click on
  // the result (mode 1 = QUICK_MOVE on slot 0). The planks must land in the inventory, not on the cursor.
  craftshift: {
    label: '2x2 logs -> planks, one log per grid slot, shift-click the result',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item']),
    steps: [
      {
        name: 'grid-and-shift',
        run: async ({ rc, bot }) => {
          await rc.cmd(`give ${bot.username} minecraft:oak_log 4`);
          await TICKS(6);
          await bot.clickWindow(36, 0, 0); // four logs onto the cursor
          await TICKS(3);
          for (const slot of [1, 2, 3, 4]) {
            await bot.clickWindow(slot, 1, 0); // right-click places one log
            await TICKS(2);
          }
          await bot.clickWindow(0, 0, 1); // shift-click the result
          await TICKS(6);
        },
      },
    ],
  },

  // Playtest row 7: swimming has to set the `swimming` pose in entity_metadata
  // and the sprint-swim speed modifier; a server that never sets the pose leaves
  // the client upright in water.
  swim: {
    label: 'swim: pose + speed modifier while moving in water',
    focus: new Set(['entity_update_attributes', 'entity_metadata', 'entity_status']),
    observer: true,
    metadataKeys: true,
    steps: [
      {
        name: 'pool',
        // The pool is ARRANGEMENT, not the thing under test: building it and
        // teleporting into it happens before the window opens (the `setup`
        // hook), for two measured reasons. `/fill` and `/tp` answer with packets
        // of their own, and how many land inside a fixed window depends on when
        // the tick loop flushed them — the ORACLE differed from itself on the
        // same server. And the teleport re-pairs the observer, so whether the
        // pairing attribute pack (`water_movement_efficiency`) lands inside the
        // window is a scheduler race the oracle won one run in three
        // (2026-10-25). The sprint-swim pose is the contract and it starts at
        // `swim-forward`.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'fill -6 199 -6 6 199 6 minecraft:stone',
            'fill -6 200 -6 6 204 6 minecraft:water',
            `tp ${bot.username} 0.5 202 0.5 0 0`,
          ]);
          await sleep(600);
        },
        run: async () => {
          await TICKS(20);
        },
        run: async () => {
          await TICKS(2);
        },
      },
      {
        name: 'swim-forward',
        run: async ({ bot }) => {
          bot.setControlState('forward', true);
          bot.setControlState('sprint', true);
          await TICKS(30);
          bot.setControlState('sprint', false);
          bot.setControlState('forward', false);
          await TICKS(6);
        },
      },
    ],
  },

  // Playtest row 8: the day/night rate. `update_time` carries
  // (worldAge, timeOfDay, ...); with the cycle off both servers must send the
  // same *rate* of advance, and with it on the same increment. The rule is
  // `advance_time` in 26.2 (`GameRuleRegistryFix` renames
  // `doDaylightCycle`), and the old spelling is an "Incorrect argument" on the
  // oracle — this step used to compare two servers that both had the cycle ON.
  daycycle: {
    label: 'daycycle: update_time rate with advance_time on and off',
    focus: new Set(['update_time']),
    steps: [
      {
        name: 'cycle-off',
        run: async ({ rc }) => {
          await rc.cmd('gamerule advance_time false');
          await rc.cmd('time set 6000');
          await TICKS(45);
        },
      },
      {
        name: 'cycle-on',
        run: async ({ rc }) => {
          await rc.cmd('gamerule advance_time true');
          await rc.cmd('time set 6000');
          await TICKS(45);
        },
      },
    ],
  },

  // A mob standing inside the player's box must push it. The observable on the
  // wire is the PUSHER's own `entity_velocity`, not the player's: vanilla's
  // `Entity.push(double,double,double)` sets `needsSync`, not `hurtMarked`
  // (`Entity`), so `ServerEntity.sendChanges` uses
  // `sendToTrackingPlayers` (`:177-195`) — everyone except the entity itself.
  // Measured on the dedicated oracle: with a zombie overlapping the player,
  // every `entity_velocity` in the window is addressed to the zombie and the
  // player gets none.
  //
  // So this scenario checks the pair: the ZOMBIE receives its own push reply
  // (which only happens when `pushEntities`/`doPush`/`Entity.push` ran), and
  // the PLAYER receives none (which is what `needsSync` rather than
  // `hurtMarked` means). A port that never pushes fails the first; a port that
  // took the `sendToTrackingPlayersAndSelf` shortcut fails the second.
  //
  // The magnitude is bucketed rather than compared verbatim: the impulse
  // depends on the exact overlap, but a server that never pushes sends nothing
  // and one that teleports sends a huge value.
  crowd: {
    label: 'crowd: a zombie overlapping the player is pushed by it (entity_velocity)',
    focus: new Set(['entity_velocity']),
    steps: [
      {
        name: 'summon-overlap',
        run: async ({ rc, bot }) => {
          // NoAI so the zombie cannot walk off; PersistenceRequired so it does
          // not despawn mid-window. Summoned 0.1 blocks off the player's centre
          // on both axes, which is inside the player's 0.6-wide box.
          await rc.cmd(
            `summon minecraft:zombie 0.6 201 0.6 {NoAI:1b,PersistenceRequired:1b}`
          );
          await TICKS(20);
        },
      },
      {
        name: 'settled',
        run: async ({ rc }) => {
          // A second window: the push repeats while the boxes still overlap,
          // so a server that pushed once and forgot is a divergence too.
          await TICKS(20);
          await rc.cmd('kill @e[type=minecraft:zombie]');
          await TICKS(4);
        },
      },
    ],
  },

  // Playtest row 9: `clientbound/minecraft:sound` failed to decode. The holder
  // encoding (inline sound vs. registry id) is what differs; a decode error is
  // recorded by the guard and fails the run.
  sound: {
    label: 'sound: playsound master (holder encoding)',
    focus: new Set(['sound_effect', 'entity_sound_effect', 'stop_sound']),
    steps: [
      {
        name: 'playsound',
        run: async ({ rc, bot }) => {
          await rc.cmd(`playsound minecraft:entity.player.levelup master ${bot.username} 0 201 0 1 1`);
          await TICKS(12);
        },
      },
      {
        name: 'playsound-block',
        run: async ({ rc, bot }) => {
          await rc.cmd(`playsound minecraft:block.note_block.bell block ${bot.username} 0 200 0 1 1`);
          await TICKS(12);
        },
      },
    ],
  },

  // Playtest row 10: respawn stuck on "loading terrain". Vanilla's `respawn`
  // and the packets that follow it (login/position/SetChunkCacheCenter) are the
  // contract; a missing `position` or chunk centre leaves the client loading.
  respawn: {
    label: 'respawn: death -> respawn -> position and chunk centre',
    // Only the packets that let the client leave the loading screen. The
    // spawn coordinates themselves are excluded by `scrub` (positions are
    // dropped), and the two servers are different worlds, so `/setworldspawn`
    // below pins the respawn point to the same place on both.
    focus: new Set(['respawn', 'position', 'update_view_position', 'update_health']),
    steps: [
      {
        name: 'pin-spawn',
        run: async ({ rc, bot }) => {
          await rc.cmds(['setworldspawn 0 201 0', `spawnpoint ${bot.username} 0 201 0`]);
          await TICKS(5);
        },
      },
      {
        name: 'die-and-respawn',
        // mineflayer auto-respawns on death (`bot.respawn()` sends
        // client_command action 0 = PERFORM_RESPAWN), so the client behaves
        // identically on both servers: the diff is entirely in what the server
        // sends back.
        run: async ({ rc, bot }) => {
          await rc.cmd(`kill ${bot.username}`);
          for (let i = 0; i < 60 && bot.isAlive; i++) await sleep(100);
          for (let i = 0; i < 100 && !bot.isAlive; i++) await sleep(100);
          await TICKS(20);
        },
      },
      {
        name: 'after-respawn',
        run: async () => {
          await TICKS(30);
        },
      },
    ],
  },

  // Slice pstate2, residual 1: the pairing attribute list. `ServerEntity.sendPairingData`
  // sends `getSyncableAttributes` (`ServerEntity`, `AttributeMap`)
  // — the attributes the entity's map HOLDS — so a player who ever had an armour,
  // effect or `/attribute` entry re-pairs with exactly those, at whatever value they hold
  // now. The port derived that list from a fixed three-name set, which drops every
  // attribute gameplay materialized. The re-pair is produced by the tracker, not by the
  // distance rule: a `/tp` past the observer's chunk-tracking view un-pairs
  // (`isChunkTracked`, `ChunkMap`) and coming back pairs again, inside
  // the compared window. Gear goes in during `setup`, so the equipment traffic of the
  // arrangement is not part of the diff.
  pairing_attributes: {
    label: 'pairing: a geared player re-pairs with the attribute list the map holds',
    // `entity_update_attributes` only: `spawn_entity`/`entity_destroy` records carry a
    // list of ids or no id at all, so `onlyEntity` cannot fold the world's own mob
    // traffic out of them, and the two servers' spawn populations are unrelated.
    focus: new Set(['entity_update_attributes']),
    observer: true,
    steps: [
      {
        name: 'gear',
        setup: async ({ rc, bot }) => {
          // The world's own mobs and their attribute packs are not part of this
          // comparison: the two servers' spawn populations are unrelated.
          await rc.cmds([
            'kill @e[type=!minecraft:player]',
            'gamerule spawn_mobs false',
            // Keep the drop out of the window: a dropped armour set makes the DEATH tick
            // produce its own removal pack, and whether that pack merges with the respawn
            // one is a scheduler race. The contract compared here is the respawn pack.
            'gamerule keep_inventory true',
          ]);
          await rc.cmds([
            `gamemode survival ${bot.username}`,
            `attribute ${bot.username} minecraft:max_health base set 30`,
            // A modifier from a NON-equipment source: it materializes
            // `max_absorption` and never expires, so the pack that carries it cannot
            // land in a different step on the two servers.
            `attribute ${bot.username} minecraft:max_absorption modifier add minecraft:probe_absorb 8 add_value`,
            `give ${bot.username} minecraft:diamond_helmet 1`,
            `give ${bot.username} minecraft:diamond_chestplate 1`,
          ]);
          await TICKS(6);
          // The client's own click path is what makes vanilla's per-tick
          // `detectEquipmentUpdates` (`LivingEntity` → `:2944`) pick the
          // worn stack up on BOTH servers; `/item replace` would only be seen on
          // the next tick's detection, which the port does not run.
          const helmet = bot.inventory.items().find((i) => i.name === 'diamond_helmet');
          if (helmet) await bot.equip(helmet, 'head').catch(() => {});
          await TICKS(4);
          const chest = bot.inventory.items().find((i) => i.name === 'diamond_chestplate');
          if (chest) await bot.equip(chest, 'torso').catch(() => {});
          await TICKS(10);
        },
        run: async () => {
          await TICKS(10);
        },
      },
      {
        name: 'unpair',
        // 200 blocks is past a view distance of 10 chunks (160 blocks), so the
        // subject's chunk leaves the observer's tracking view and
        // `TrackedEntity.updatePlayer` un-pairs it (`ChunkMap`).
        // The destination platform is ARRANGEMENT (a teleport into open air would
        // drop the subject to its death): top surface at y=200, so the subject
        // lands standing.
        setup: async ({ rc }) => {
          await rc.cmd('fill 196 199 -4 204 199 4 minecraft:stone');
          await TICKS(6);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 200 200 0 0 0`);
          await TICKS(25);
        },
      },
      {
        name: 'pair',
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(25);
        },
      },
    ],
  },

  // Slice pstate2, residual 2: where the attribute packs land around a death and a
  // respawn. Vanilla sends NONE from `PlayerList.respawn` itself: the new `ServerPlayer`
  // gets the old map's entries through `restoreFrom` → `AttributeMap.assignBaseValues`
  // (`ServerPlayer`, `AttributeMap`) and `ServerEntity
  // .sendDirtyEntityData` drains them on the next `sendChanges`
  // (`ServerEntity`) — to the player itself and to every viewer that
  // re-pairs with the new entity. A port that sends at respawn time, or not at all,
  // differs in this window. `selfCompare` compares the subject's own stream, which is
  // the only place its own pack appears.
  respawn_attributes: {
    label: 'respawn: attribute packs at death/respawn (own stream + viewer re-pair)',
    focus: new Set(['entity_update_attributes', 'respawn']),
    observer: true,
    selfCompare: true,
    steps: [
      {
        name: 'gear',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!minecraft:player]',
            'gamerule spawn_mobs false',
            // Keep the drop out of the window: a dropped armour set makes the DEATH tick
            // produce its own removal pack, and whether that pack merges with the respawn
            // one is a scheduler race. The contract compared here is the respawn pack.
            'gamerule keep_inventory true',
          ]);
          await rc.cmds([
            `gamemode survival ${bot.username}`,
            `attribute ${bot.username} minecraft:max_health base set 30`,
            // A modifier from a NON-equipment source: it materializes
            // `max_absorption` and never expires, so the pack that carries it cannot
            // land in a different step on the two servers.
            `attribute ${bot.username} minecraft:max_absorption modifier add minecraft:probe_absorb 8 add_value`,
            `give ${bot.username} minecraft:diamond_helmet 1`,
            // The respawn lands on the world spawn, which must be the platform both
            // servers build — otherwise the subject respawns in open air.
            'setworldspawn 0 201 0',
            `spawnpoint ${bot.username} 0 201 0`,
          ]);
          await TICKS(6);
          const helmet = bot.inventory.items().find((i) => i.name === 'diamond_helmet');
          if (helmet) await bot.equip(helmet, 'head').catch(() => {});
          await TICKS(10);
        },
        run: async () => {
          await TICKS(10);
        },
      },
      {
        name: 'die',
        run: async ({ rc, bot }) => {
          await rc.cmd(`kill ${bot.username}`);
          for (let i = 0; i < 120 && bot.isAlive; i++) await sleep(100);
          await TICKS(20);
        },
      },
      {
        name: 'respawn',
        run: async ({ bot }) => {
          for (let i = 0; i < 120 && !bot.isAlive; i++) await sleep(100);
          await TICKS(25);
        },
      },
    ],
  },

  // Slice pstate2, mob half of the pairing rule: a store mob that enters a viewer's
  // view is paired with `getSyncableAttributes` of ITS map (`ServerEntity`
  // covers every `LivingEntity`), so whatever materialized an instance — an
  // `/attribute` base write, an effect's modifier, equipment — rides the pairing packet,
  // and nothing the mob's type template only declares does.
  mob_pairing_attributes: {
    label: 'pairing: a mob entering view carries the attributes its own map holds',
    focus: new Set(['entity_update_attributes']),
    // Each side numbers entities in the order its session first saw them, so the mob's
    // alias differs between the two runs (e30 vs e12 for the same summon).
    relabelAliases: true,
    // NO `observer`: an observer step folds every record to the SUBJECT PLAYER's alias
    // (`onlyEntity`), which would drop the mob's own attribute pack. The bot's own stream
    // sees the mobs pair, so it is the compared side.
    //
    // The mob is a SLIME on purpose: `Slime.setSize` writes `max_health` and
    // `movement_speed` through `getAttribute` on BOTH sides (vanilla `Slime.setSize`,
    // the port's `mobs::cubemob`), so each server materializes the same two instances at
    // summon and the pairing list is exactly what the two writes below add. A sheep or a
    // zombie would differ in WHEN `movement_speed` is materialized: the oracle's mobs gain
    // it on their first tick (measured 2026-11-16) and the port has no matching site.
    steps: [
      {
        name: 'pair-base',
        // The mob is summoned on a forceloaded platform 200 blocks out (a `/summon` into
        // an unloaded chunk drops the entity — that is what made the first version of this
        // scenario empty on both servers), modified there, and only then moved in, so the
        // compared window holds the pairing the move causes and nothing else.
        setup: async ({ rc }) => {
          await rc.cmds([
            'kill @e[type=!minecraft:player]',
            'gamerule spawn_mobs false',
            'fill 196 199 -4 206 199 4 minecraft:stone',
            'forceload add 196 0 206 16',
          ]);
          await TICKS(10);
          await rc.cmds([
            'summon minecraft:slime 200 200 0 {Size:2,NoAI:1b,PersistenceRequired:1b,Silent:1b}',
            'attribute @e[type=minecraft:slime,limit=1] minecraft:max_health base set 40',
          ]);
          await TICKS(10);
        },
        run: async () => {
          await TICKS(6);
        },
      },
      {
        name: 'in-base',
        run: async ({ rc }) => {
          await rc.cmd('tp @e[type=minecraft:slime,limit=1] 1.5 201 1.5');
          await TICKS(30);
        },
      },
      {
        name: 'pair-modifier',
        // The second path that materializes an instance: a modifier from a source that is
        // not the type template (an effect), rather than a base write.
        setup: async ({ rc }) => {
          await rc.cmds([
            'kill @e[type=!minecraft:player]',
          ]);
          // A slime splits on death: kill the children the previous mob left behind in a
          // second pass, or their own pairing lands inside the compared window.
          await TICKS(10);
          await rc.cmds([
            'kill @e[type=!minecraft:player]',
            'summon minecraft:slime 200 200 0 {Size:2,NoAI:1b,PersistenceRequired:1b,Silent:1b}',
            'effect give @e[type=minecraft:slime,limit=1] minecraft:speed 1200 2',
          ]);
          await TICKS(10);
        },
        run: async ({ rc }) => {
          await rc.cmd('tp @e[type=minecraft:slime,limit=1] 1.5 201 1.5');
          await TICKS(30);
        },
      },
    ],
  },

  // Transition matrix (slice pstate; playtest 2026-11-14 rows 9, 22, 23, 26).
  // One scenario per transition family so a divergence names the transition
  // that broke. Every family is observed by a second bot (`observer: true`):
  // the invisibility and attribute bugs are visible only to other players.
  gamemode_command: {
    label: 'gamemode: every mode pair by command, seen by the observer',
    focus: new Set(['abilities', 'game_state_change', 'player_info', 'entity_metadata', 'entity_update_attributes', 'entity_destroy', 'spawn_entity']),
    observer: true,
    selfCompare: true,
    metadataKeys: true,
    // Every step ends pinned on the OBSERVER's tab-list game mode, the last
    // packet of the transition — without it a slow flush drops the step's
    // packets into the next window on one side only (measured skew, first
    // run of this scenario).
    steps: [
      { name: 'to-creative', run: async ({ rc, bot, observer }) => { await rc.cmd(`gamemode creative ${bot.username}`); await waitObserverGamemode(observer, bot.username, 1); await TICKS(6); } },
      { name: 'to-spectator', run: async ({ rc, bot, observer }) => { await rc.cmd(`gamemode spectator ${bot.username}`); await waitObserverGamemode(observer, bot.username, 3); await TICKS(6); } },
      { name: 'spectator-to-creative', run: async ({ rc, bot, observer }) => { await rc.cmd(`gamemode creative ${bot.username}`); await waitObserverGamemode(observer, bot.username, 1); await TICKS(6); } },
      { name: 'to-adventure', run: async ({ rc, bot, observer }) => { await rc.cmd(`gamemode adventure ${bot.username}`); await waitObserverGamemode(observer, bot.username, 2); await TICKS(6); } },
      { name: 'to-spectator-again', run: async ({ rc, bot, observer }) => { await rc.cmd(`gamemode spectator ${bot.username}`); await waitObserverGamemode(observer, bot.username, 3); await TICKS(6); } },
      { name: 'spectator-to-survival', run: async ({ rc, bot, observer }) => { await rc.cmd(`gamemode survival ${bot.username}`); await waitObserverGamemode(observer, bot.username, 0); await TICKS(6); } },
    ],
  },

  // Playtest rows 9 and 23: the F3+F4 / F3+N client switch sends serverbound
  // `change_game_mode` (id 5, bare `VarInt gameType`, ServerboundChangeGameModePacket).
  // mineflayer's 26.3 schema has no serverbound entry for it, so the frame is
  // written raw: packet id 5, then the one-byte game type (0..3, single VarInt).
  // `writeRaw` goes through the framer/compressor, so this IS what a real
  // client puts on the wire — but vanilla's handler is gated on
  // `GameModeCommand.PERMISSION_CHECK` (op level 2,
  // `ServerGamePacketListenerImpl.handleChangeGameMode`), so the subject is
  // opped first or the packet is a silent no-op on BOTH servers (which is
  // what the first run measured: an EMPTY scenario, not a pass).
  gamemode_packet: {
    label: 'gamemode: F3+F4 / F3+N ChangeGameMode packet, seen by the observer',
    focus: new Set(['abilities', 'game_state_change', 'player_info', 'entity_metadata', 'entity_update_attributes', 'entity_destroy', 'spawn_entity']),
    observer: true,
    selfCompare: true,
    metadataKeys: true,
    steps: [
      {
        name: 'f3n-creative',
        setup: async ({ rc, bot }) => { await rc.cmds([`op ${bot.username}`, `gamemode survival ${bot.username}`]); await TICKS(4); },
        run: async ({ bot, observer }) => { bot._client.writeRaw(Buffer.from([5, 1])); await waitObserverGamemode(observer, bot.username, 1); await TICKS(6); },
      },
      { name: 'f3n-spectator', run: async ({ bot, observer }) => { bot._client.writeRaw(Buffer.from([5, 3])); await waitObserverGamemode(observer, bot.username, 3); await TICKS(6); } },
      { name: 'f3n-creative-back', run: async ({ bot, observer }) => { bot._client.writeRaw(Buffer.from([5, 1])); await waitObserverGamemode(observer, bot.username, 1); await TICKS(6); } },
      { name: 'f3n-survival', run: async ({ bot, observer }) => { bot._client.writeRaw(Buffer.from([5, 0])); await waitObserverGamemode(observer, bot.username, 0); await TICKS(6); } },
    ],
  },

  // Playtest row 23 family: death -> respawn -> survival with an effect set and
  // absorption applied before the death. The respawn must carry the mode, drop
  // transient effects and absorption, and re-pair the body for the observer.
  // The subject's own stream is compared too (`selfCompare`): `respawn`,
  // `position`, `update_health`, `abilities` and the effect packets are
  // addressed to the subject, never to the observer — without the self view
  // the oracle "never sends" half the focus list.
  death_respawn_state: {
    label: 'death -> respawn: effects, absorption, mode and observer view',
    focus: new Set(['respawn', 'position', 'update_health', 'entity_effect', 'remove_entity_effect', 'entity_update_attributes', 'entity_metadata', 'abilities']),
    observer: true,
    selfCompare: true,
    metadataKeys: true,
    steps: [
      {
        name: 'pin-spawn',
        run: async ({ rc, bot }) => {
          await rc.cmds(['setworldspawn 0 201 0', `spawnpoint ${bot.username} 0 201 0`]);
          await TICKS(5);
        },
      },
      {
        name: 'apply-state',
        // The window closes only when the SUBJECT's client tracked both
        // effects — proof the `entity_effect` packets arrived on this side,
        // not a hope they did within 10 ticks.
        run: async ({ rc, bot }) => {
          await rc.cmds([
            `effect give ${bot.username} minecraft:absorption 60 1 true`,
            `effect give ${bot.username} minecraft:speed 60 0 true`,
          ]);
          await waitOwnEffectCount(bot, 2);
          await TICKS(5);
        },
      },
      {
        name: 'die-and-respawn',
        run: async ({ rc, bot, observer }) => {
          await rc.cmd(`kill ${bot.username}`);
          for (let i = 0; i < 60 && bot.isAlive; i++) await sleep(100);
          for (let i = 0; i < 100 && !bot.isAlive; i++) await sleep(100);
          // The pairing churn that follows respawn (remove + spawn + fresh
          // attributes) must land INSIDE this window on both sides, so the
          // step ends when the observer's view settled, not on a countdown.
          await waitObserverGamemode(observer, bot.username, 0);
          await TICKS(15);
        },
      },
      {
        name: 'after-respawn',
        run: async () => {
          await TICKS(30);
        },
      },
    ],
  },

  // Playtest row 26: golden-apple absorption hearts must leave with the
  // Absorption effect when it expires (`AbsorptionMobEffect` + `clampAbsorption`).
  // `entity_effect`/`remove_entity_effect`/`update_health` are subject-only
  // packets (`ServerPlayer`), so this is compared on the
  // subject's own stream (`selfCompare`) — the observer can only see the
  // metadata/attribute echoes.
  absorption_expiry: {
    label: 'absorption: hearts and max_absorption leave with the effect',
    focus: new Set(['entity_effect', 'remove_entity_effect', 'update_health', 'entity_update_attributes', 'entity_metadata']),
    observer: true,
    selfCompare: true,
    metadataKeys: true,
    steps: [
      {
        name: 'apply',
        run: async ({ rc, bot }) => {
          await rc.cmd(`effect give ${bot.username} minecraft:absorption 3 1 true`);
          await waitOwnEffectCount(bot, 1);
          await TICKS(5);
        },
      },
      {
        name: 'expire',
        // 3 seconds + slack is 60+ ticks; the window stays open until the
        // client's own effect map emptied, so the remove packet is captured
        // however late the tick that fires it lands.
        run: async ({ bot }) => {
          const until = Date.now() + 15000;
          while (bot.entity && Object.keys(bot.entity.effects || {}).length > 0 && Date.now() < until) {
            await sleep(100);
          }
          await TICKS(10);
        },
      },
    ],
  },

  // --- test-method P1 scenarios (wt/scenarios1) ----------------------------
  //
  // Six real-client behaviours from `docs/plan/notes/test-method.md` P1 that the
  // playtest bug sheet's classes need, each proven by diffing what the client
  // receives against the vanilla oracle.

  // Spectator camera (`ServerPlayer.setCamera`, `ServerPlayer`).
  // A spectator's click on an entity is `spectator_action` (`ServerboundSpectatorActionPacket`),
  // handled by `handleSpectatorAction` (`ServerGamePacketListenerImpl`): within
  // 3 blocks and pickable, the camera becomes the target, which sends `SetCamera` and teleports
  // the spectator onto it. The camera then follows each tick (`ServerPlayer.tick`, `:594-605`),
  // and sneaking releases it (`wantsToStopRiding`). A click with no id does nothing.
  spectator_camera: {
    label: 'spectator camera: click a player (SetCamera), follow it, sneak to release',
    peer: true,
    focus: new Set(['camera', 'position', 'entity_teleport']),
    steps: [
      {
        name: 'click-player',
        setup: async ({ rc, bot, peer }) => {
          await rc.cmds([
            `gamemode spectator ${bot.username}`,
            `tp ${peer.username} 2 201 0 0 0`,
            `tp ${bot.username} 0 201 0 0 0`,
          ]);
          await TICKS(10);
          await peerEntity(bot, peer.username);
        },
        run: async ({ bot, peer }) => {
          bot._client.writeRaw(spectatorActionFrame((await peerEntity(bot, peer.username)).id));
          await TICKS(10);
        },
      },
      {
        name: 'camera-follows-player',
        run: async ({ rc, peer }) => {
          await rc.cmd(`tp ${peer.username} 5 201 3 0 0`);
          await TICKS(12);
        },
      },
      {
        name: 'sneak-releases-camera',
        run: async ({ bot }) => {
          bot.setControlState('sneak', true);
          await TICKS(12);
          bot.setControlState('sneak', false);
          await TICKS(4);
        },
      },
      {
        name: 'click-player-again',
        run: async ({ bot, peer }) => {
          bot._client.writeRaw(spectatorActionFrame((await peerEntity(bot, peer.username)).id));
          await TICKS(10);
        },
      },
      {
        name: 'click-with-no-target',
        run: async ({ bot }) => {
          bot._client.writeRaw(spectatorActionFrame(undefined));
          await TICKS(6);
        },
      },
    ],
  },

  // Spectator menu teleport (`ServerGamePacketListenerImpl.handleTeleportToEntityPacket`,
  // `:1436-1447`). The menu sends `ServerboundTeleportToEntityPacket` (a UUID; mineflayer's
  // `spectate`). The spectator is teleported onto the entity with `resetCamera = true`
  // (`ServerPlayer.teleportTo`, `:1771-1773`), in the first level that resolves the UUID
  // (`getAllLevels`). The nether step crosses a dimension.
  spectator_teleport: {
    label: 'spectator menu teleport: same dimension, then to a player in the nether',
    peer: true,
    focus: new Set(['camera', 'position', 'respawn', 'login', 'entity_teleport', 'game_state_change', 'update_view_position']),
    steps: [
      {
        name: 'menu-teleport-same-dimension',
        setup: async ({ rc, bot, peer }) => {
          await rc.cmds([
            `gamemode spectator ${bot.username}`,
            `tp ${peer.username} 2 201 0 0 0`,
            `tp ${bot.username} 20 201 20 0 0`,
          ]);
          await TICKS(10);
          await peerEntity(bot, peer.username);
        },
        run: async ({ bot, peer }) => {
          bot._client.write('spectate', { target: bot.players[peer.username].uuid });
          await TICKS(10);
        },
      },
      {
        name: 'menu-teleport-other-dimension',
        setup: async ({ rc, bot, peer }) => {
          await rc.cmds([
            'execute in minecraft:the_nether run fill -3 200 -3 3 200 3 minecraft:stone',
            `execute in minecraft:the_nether run tp ${peer.username} 0 201 0 0 0`,
          ]);
          await TICKS(20);
          if (!bot.players[peer.username]) throw new Error(`${peer.username} missing from tab list`);
        },
        run: async ({ bot, peer }) => {
          bot._client.write('spectate', { target: bot.players[peer.username].uuid });
          await TICKS(12);
        },
      },
    ],
    teardown: async ({ rc, bot }) => {
      await rc.cmds([
        'execute in minecraft:the_nether run fill -3 200 -3 3 200 3 minecraft:air',
        `execute in minecraft:overworld run tp ${`${bot.username}p`.slice(0, 16)} 2 201 0 0 0`,
      ]);
      await TICKS(6);
    },
  },

  // What a survival observer receives about a spectator (`ServerPlayer.broadcastToPlayer`
  // hides spectators from non-spectators except through the tab list). The spectator
  // moves, goes through a wall and comes back to survival: the observer must see only
  // tab-list changes, and the body must reappear when the mode leaves spectator.
  spectator_visibility: {
    label: 'spectator visibility: what a survival observer receives while the spectator moves',
    observer: true,
    metadataKeys: true,
    playerInfoGameModeOnly: true,
    focus: new Set(['player_info', 'entity_teleport', 'spawn_entity', 'entity_destroy', 'entity_metadata', 'game_state_change', 'entity_move_look', 'rel_entity_move', 'entity_look', 'entity_velocity']),
    steps: [
      {
        name: 'to-spectator',
        setup: async ({ rc, bot }) => {
          // Ambient mobs must not be in the observer's view: their destroys,
          // moves and metadata land in the subject-scoped window under
          // session-ordered aliases and read as a DIFF even on the
          // oracle-vs-oracle control (measured: entity_destroy, rel_entity_move
          // timing, an entity_metadata 0:byte on a burning mob). The platform
          // keeps noon, so nothing ignites between kills.
          await rc.cmds([
            // `spawn_monsters` stops fresh mobs appearing between the kill and
            // the window (26.3's name for doMobSpawning, `GameRules`);
            // teardown restores it.
            'gamerule spawn_monsters false',
            'kill @e[type=!player]',
            `gamemode survival ${bot.username}`,
          ]);
          await TICKS(6);
        },
        // A move/look/metadata record for the subject that lands inside this
        // window is the tail of its pre-spectator traffic (the periodic
        // 60-tick resync, or the invisible-flag flush racing the unpair on
        // ours) — timing, not the transition contract, which is the
        // destroy + the tab-list update. The mid steps below still compare
        // every focus type: anything for the subject THERE is a real leak.
        skip: new Set(['rel_entity_move', 'entity_look', 'entity_move_look', 'entity_teleport', 'sync_entity_position', 'entity_metadata', 'entity_velocity']),
        run: async ({ rc, bot, observer }) => {
          await rc.cmd(`gamemode spectator ${bot.username}`);
          await waitObserverGamemode(observer, bot.username, 3);
          // The subject's body un-pairs (`broadcastToPlayer` → false): wait
          // for the destroy itself, not just the tab-list update, or the
          // packet can land past the window on one side.
          await waitObserverEntity(observer, bot.entity.id, false);
          await TICKS(6);
        },
      },
      {
        name: 'spectator-moves',
        setup: async ({ rc }) => { await rc.cmd('kill @e[type=!player]'); await TICKS(4); },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 10 205 10 0 0`);
          await TICKS(10);
        },
      },
      {
        name: 'spectator-through-wall',
        setup: async ({ rc }) => { await rc.cmds(['fill 10 202 10 12 204 12 minecraft:stone', 'kill @e[type=!player]']); await TICKS(6); },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 11 203 11 0 0`);
          await TICKS(10);
        },
      },
      {
        name: 'to-survival',
        setup: async ({ rc }) => { await rc.cmd('kill @e[type=!player]'); await TICKS(4); },
        // Same straggler rule as `to-spectator`: a pre-repair move/metadata
        // tail inside the window is timing. The transition contract is the
        // tab-list update + the re-paired spawn.
        skip: new Set(['rel_entity_move', 'entity_look', 'entity_move_look', 'entity_teleport', 'sync_entity_position', 'entity_metadata', 'entity_velocity']),
        run: async ({ rc, bot, observer }) => {
          await rc.cmd(`gamemode survival ${bot.username}`);
          await waitObserverGamemode(observer, bot.username, 0);
          // The body re-pairs (`spawn_entity` on vanilla): wait for it
          // in the observer's entity map before the window closes.
          await waitObserverEntity(observer, bot.entity.id, true);
          await TICKS(6);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmds(['fill 10 202 10 12 204 12 minecraft:air', 'gamerule spawn_monsters true']);
    },
  },

  // A spectator opens a chest it reaches through stone (`ServerPlayerGameMode.useItemOn`,
  // `:382-388`: a spectator opens any menu it can reach) and cannot take anything out:
  // `handleContainerClick` refuses the click for spectators (`ServerGamePacketListener
  // Impl`, `:2083`).
  spectator_chest: {
    label: 'spectator chest: open through stone, read-only',
    focus: new Set(['open_window', 'window_items', 'set_slot', 'set_cursor_item', 'close_window', 'block_action']),
    steps: [
      {
        name: 'open-chest-through-stone',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            `gamemode spectator ${bot.username}`,
            'fill 4 202 4 8 205 8 minecraft:stone',
            'setblock 9 203 6 minecraft:chest',
            'item replace block 9 203 6 container.0 with minecraft:diamond 5',
            `tp ${bot.username} 7.5 203 6 0 0`,
          ]);
          await TICKS(10);
        },
        run: async ({ bot }) => {
          bot.activateBlock(bot.blockAt(new Vec3(9, 203, 6)));
          await TICKS(12);
        },
      },
      {
        name: 'click-chest-slot',
        run: async ({ bot }) => {
          // The ack is never sent for a refused click, so the promise is not awaited.
          if (bot.currentWindow) bot.clickWindow(0, 0, 0).catch(() => {});
          await TICKS(8);
        },
      },
      {
        name: 'close-chest',
        run: async ({ bot }) => {
          if (bot.currentWindow) bot.closeWindow(bot.currentWindow);
          await TICKS(6);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('fill 4 202 4 8 205 8 minecraft:air');
      await rc.cmd('setblock 9 203 6 minecraft:air');
    },
  },

  // P1 "movement states: sneak". Shift is a `player_input` bit in 26.2, not an
  // `entity_action`: `ServerboundPlayerInputPacket` carries an `Input` record
  // (`Input`, STREAM_CODEC flags `shift=32`), and vanilla's handler is
  // the only thing that sets the shared flag:
  // `ServerGamePacketListenerImpl.handlePlayerInput` → `setShiftKeyDown` →
  // `setSharedFlag(1, shift)` (`ServerGamePacketListenerImpl`,
  // `Entity`). The pose then follows from
  // `Player.updatePlayerPose` in `Player.tick` (`Player`):
  // `getDesiredPose` returns CROUCHING when `isShiftKeyDown()` and not flying,
  // and `setPose` writes `DATA_POSE` (ordinal 5 for CROUCHING, `Pose`).
  //
  // Both packets go to the OBSERVER only — vanilla never sends a player its own
  // metadata — so this scenario is `observer: true` and watches metadata keys 0
  // (`DATA_SHARED_FLAGS_ID`) and 6 (`DATA_POSE`) by VALUE (`metadataWatch`), not
  // just by presence: `metadataKeys` alone would pass on a STANDING pose.
  sneak: {
    label: 'sneak: CROUCHING pose + shared shift flag, seen by the observer',
    focus: new Set(['entity_metadata']),
    observer: true,
    // `Entity`'s own accessors, in define order (`Entity`):
    // 0 = DATA_SHARED_FLAGS_ID (byte; bit 1 = shift, `Entity`),
    // 6 = DATA_POSE (pose id; 5 = crouching, `Pose`).
    metadataWatch: new Set([0, 6]),
    steps: [
      {
        name: 'sneak-on',
        // mineflayer's `setControlState('sneak', true)` already writes
        // `player_input` with `shift` set (`physics.js:262-269`), which is the
        // packet the real client sends; nothing extra is needed here.
        run: async ({ bot }) => {
          bot.setControlState('sneak', true);
          await TICKS(15);
        },
      },
      {
        name: 'sneak-off',
        run: async ({ bot }) => {
          bot.setControlState('sneak', false);
          await TICKS(15);
        },
      },
    ],
  },

  // P1 "block break/place with the client's prediction sequence".
  //
  // The client predicts a break and stamps every action with a monotonically
  // increasing `sequence`; the server must echo the highest one it consumed in
  // `ClientboundBlockChangedAckPacket` (nmp `acknowledge_player_digging`), once
  // per tick (`ServerGamePacketListenerImpl.tick`, `:295-298`), after
  // `ackBlockChangesUpTo` takes the max (`:1475-1481`). Without the ack the
  // client's predicted block stays "unconfirmed" and the client re-requests it.
  //
  // The break itself: `START_DESTROY_BLOCK` records the start tick and calls
  // `destroyBlockProgress`; `STOP_DESTROY_BLOCK` for the same pos with
  // `getDestroyProgress * (ticks + 1) >= 0.7` destroys the block
  // (`ServerPlayerGameMode`), which sends `block_update`
  // (`destroyAndAck` → `destroyBlock` → `Level.removeBlock` +
  // `block.playerDestroy`) and spawns the drop (`Block.popResource`).
  //
  // `block_break_animation` (vanilla `block_destruction`) is deliberately NOT a
  // required packet here: `ServerLevel.destroyBlockProgress` skips the digger
  // (`player.getId() != id`, `ServerLevel`) — the client draws its
  // own crack overlay from its prediction — so a correct server never sends it to
  // this client. It stays in `focus` so the observed set is reported, and its
  // absence on the oracle is expected (`notSentByOracle`).
  //
  // Dirt, stone and a log: three different `destroySpeed`/tool combinations, so
  // the progress divisor and the `hasCorrectToolForDrops` gate both take part.
  blockbreak: {
    label: 'blockbreak: prediction ack, block update and item drop',
    // `block_change` is vanilla's `block_update`, `block_break_animation` its
    // `block_destruction`; nmp keeps the pre-1.19.3 names.
    focus: new Set(['acknowledge_player_digging', 'block_change', 'block_break_animation', 'spawn_entity']),
    // The step's `spawn_entity` is the DROP: only the item type is contract. The
    // oracle's own world puts other entities into view while the window is open —
    // measured 5, 8, 9 and 12 `spawn_entity` frames of chickens (entity type 26)
    // in four runs, against our one dirt item — so the scenario's spawn comparison
    // is pinned to the item type, exactly like the `spawnTypes` note in `fold`.
    spawnTypes: new Set([mcData.entitiesByName.item.id]),
    steps: [
      {
        name: 'break-dirt',
        // The broken cell and its neighbours only: the oracle world's cave fluid settles
        // inside the loaded chunks during the window (lava/water flow, cobblestone from
        // a lava-water meeting), and unscoped `block_change` compared that churn (P.frame `box`).
        box: [1, 199, -1, 3, 201, 1],
        setup: async ({ rc }) => { await blockAndWait(rc, '2 200 0', 'minecraft:dirt'); },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(2, 200, 0), 'dirt');
          await TICKS(20);
        },
      },
      {
        name: 'break-stone',
        box: [2, 199, -1, 4, 201, 1],
        setup: async ({ rc, bot }) => {
          // An iron pickaxe is the "correct tool for drops" for stone: without
          // it `hasCorrectToolForDrops` is false and vanilla destroys the block
          // with no drop (`ServerPlayerGameMode`).
          await rc.cmds(['give ' + bot.username + ' minecraft:iron_pickaxe']);
          await blockAndWait(rc, '3 200 0', 'minecraft:stone');
        },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(3, 200, 0), 'stone');
          await TICKS(20);
        },
      },
      {
        name: 'break-log',
        box: [3, 199, -1, 5, 201, 1],
        setup: async ({ rc, bot }) => {
          await rc.cmds(['give ' + bot.username + ' minecraft:iron_axe']);
          await blockAndWait(rc, '4 200 0', 'minecraft:oak_log');
        },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(4, 200, 0), 'oak_log');
          await TICKS(20);
        },
      },
    ],
  },

  // The other half of the sequence contract: `ServerboundUseItemOnPacket`
  // acks the client's sequence *before* the placement runs
  // (`ServerGamePacketListenerImpl.handleUseItemOn`, `:1336-1344`), then the
  // placed block reaches the client as a `block_update`.
  place: {
    label: 'place: block update + prediction ack',
    focus: new Set(['acknowledge_player_digging', 'block_change']),
    steps: [
      {
        name: 'place-stone',
        // The clicked platform cell (0,200,2) and the placed cell (0,201,2), plus
        // one shape pass (see `P.frame`'s `box`).
        box: [-3, 197, 0, 3, 205, 5],
        setup: async ({ rc, bot }) => {
          await rc.cmds(['clear ' + bot.username, 'give ' + bot.username + ' minecraft:stone 8']);
          await blockAndWait(rc, '0 201 2', 'minecraft:air');
        },
        run: async ({ bot }) => {
          // Place on the top face of the platform block under the target cell.
          const ref = bot.blockAt(new Vec3(0, 200, 2));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, 1, 0));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
      {
        name: 'place-door',
        // A door is TWO cells: `DoorItem.place` writes the upper half through its
        // own `setBlock` (`DoorItem`, flags 3), a cell that is neither
        // the clicked cell nor `clicked.relative(direction)`. It can therefore only
        // reach the client through the tick broadcast — the exact packet whose
        // absence leaves a client-predicted upper half as a ghost block.
        box: [-2, 198, 0, 4, 206, 5],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:oak_door 4',
            'setblock 1 201 2 minecraft:air',
            'setblock 1 202 2 minecraft:air',
          ]);
          await blockAndWait(rc, '1 200 2', 'minecraft:stone');
        },
        run: async ({ bot }) => {
          const ref = bot.blockAt(new Vec3(1, 200, 2));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, 1, 0));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
    ],
  },

  // Playtest 2026-11-08 rows 77/78 (`docs/playtest-2026-11-08.md`): the `BlockItem`s
  // whose item name differs from their block name (`Items`
  // `createBlockItemWithCustomItemName`). `Items.GLOW_BERRIES` is a `BlockItem` over
  // `Blocks.CAVE_VINES` (`:2699-2702`), `Items.STRING` over `Blocks.TRIPWIRE` (`:1698`),
  // `Items.REDSTONE` over `Blocks.REDSTONE_WIRE` (`:1211`), `Items.SWEET_BERRIES` over
  // `Blocks.SWEET_BERRY_BUSH` (`:2693-2697`) and `Items.COCOA_BEANS` over `Blocks.COCOA`
  // (`:2044`). A name-only item→block lookup placed nothing for the first four; the
  // compared `block_update` is the oracle's own placement state, properties included
  // (`cave_vines[age,berries]`, `tripwire[north…west,attached,disarmed,powered]`,
  // `redstone_wire[power,north…west]`, `sweet_berry_bush[age]`, `cocoa[age,facing]`).
  //
  // Every step scopes its `block_change` comparison to a `box` around the placement
  // (see `P.frame`): the cell set + state ids the client is told about near the
  // action IS the contract, while each server's loaded world keeps rewriting cells
  // of its own (a freshly generated oracle world settles its cave fluid for the
  // first minute of chunk tracking — observed cells at y=5…66, e.g. lava at
  // (-46,5,-9) — and `random_tick_speed 0` does not stop scheduled fluid ticks).
  // Unscoped, that churn made this scenario read `19/16/22/13/26` `block_change`
  // states against our `2/2/2/2/7` with no placement difference at all.
  place_variants: {
    label: 'place_variants: seeded BlockItems place the block their item belongs to',
    focus: new Set(['acknowledge_player_digging', 'block_change']),
    // `GrowingPlantHeadBlock.getStateForPlacement(random)`
    // (`GrowingPlantHeadBlock`) rolls `AGE = random.nextInt(25)` for a
    // fresh `cave_vines` head, so the AGE — and with it the wire state id — differs
    // on every placement, on the oracle as much as on ours: a control run against
    // ONE oracle read id 33639 (`cave_vines[age=16,berries=false]`) for one run
    // and 33647 (`[age=20,berries=false]`) for the next. The contract is the block
    // plus the properties the action decides, so the rolled AGE is dropped.
    blockStateOf: (id) => {
      const state = decodeBlockState(id);
      if (state.block === 'minecraft:cave_vines') delete state.props.age;
      return state;
    },
    steps: [
      {
        name: 'place-glow-berries-under-a-ceiling',
        // The placed cell (0,202,2), the clicked ceiling (0,203,2) and one shape
        // pass around them.
        box: [-3, 199, -1, 3, 206, 5],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:glow_berries 8',
            'setblock 0 202 2 minecraft:air',
            'setblock 0 201 2 minecraft:air',
          ]);
          await blockAndWait(rc, '0 203 2', 'minecraft:stone');
        },
        run: async ({ bot }) => {
          // The clicked ceiling face, so the plant hangs in the cell below it
          // (`GrowingPlantBlock.getStateForPlacement`, cave-vine growth DOWN).
          const ref = bot.blockAt(new Vec3(0, 203, 2));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, -1, 0));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
      {
        name: 'place-string',
        // Tripwire into (2,201,2) off the stone at (2,200,2).
        box: [-1, 198, -1, 5, 204, 5],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:string 8',
            'setblock 2 201 2 minecraft:air',
          ]);
          await blockAndWait(rc, '2 200 2', 'minecraft:stone');
        },
        run: async ({ bot }) => {
          const ref = bot.blockAt(new Vec3(2, 200, 2));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, 1, 0));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
      {
        name: 'place-redstone',
        // Dust into (3,201,0) off the stone at (3,200,0).
        box: [0, 198, -3, 6, 204, 3],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:redstone 8',
            'setblock 3 201 0 minecraft:air',
          ]);
          await blockAndWait(rc, '3 200 0', 'minecraft:stone');
        },
        run: async ({ bot }) => {
          const ref = bot.blockAt(new Vec3(3, 200, 0));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, 1, 0));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
      {
        name: 'place-sweet-berries',
        // Bush into (4,201,0) on the dirt at (4,200,0).
        box: [1, 198, -3, 7, 204, 3],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:sweet_berries 8',
            'setblock 4 201 0 minecraft:air',
          ]);
          // `SweetBerryBushBlock` needs `#supports_vegetation` under it.
          await blockAndWait(rc, '4 200 0', 'minecraft:dirt');
        },
        run: async ({ bot }) => {
          const ref = bot.blockAt(new Vec3(4, 200, 0));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, 1, 0));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
      {
        name: 'place-cocoa-on-a-log',
        // Pod into (6,201,-1), the north face of the log at (6,201,0).
        box: [3, 198, -4, 9, 204, 2],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:cocoa_beans 8',
            'setblock 6 201 -1 minecraft:air',
            // Stand north of the log and look south at its north face: FACING is
            // `getNearestLookingDirections()[0]` (`CocoaBlock`), so the pod
            // must end up with `facing=south` against the log (`#supports_cocoa`).
            'tp ' + bot.username + ' 6.5 201 -3.5',
          ]);
          await blockAndWait(rc, '6 201 0', 'minecraft:jungle_log');
        },
        run: async ({ bot }) => {
          const ref = bot.blockAt(new Vec3(6, 201, 0));
          if (ref) {
            try {
              await bot.placeBlock(ref, new Vec3(0, 0, -1));
            } catch (e) {
              console.log(`   note: place threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
            }
          }
          await TICKS(20);
        },
      },
    ],
  },

  // P1 "inventory and menus" adjacent: food. Eating is the one use-item path
  // with a server-side duration. Vanilla's `ServerPlayer.completeUsingItem`
  // (`ServerPlayer`) sends `entity_status` 9 to the eater when
  // the use completes, then `LivingEntity.completeUsingItem` runs
  // `ItemStack.finishUsingItem` (`LivingEntity`), so the stack
  // shrinks (`set_slot`) and the food/saturation come back in `update_health`.
  // `update_health`'s three fields are all compared (health, food,
  // foodSaturation), which is where a food bug shows.
  eat: {
    label: 'eat: finish-using event, stack consumed, food restored',
    focus: new Set(['entity_status', 'set_slot', 'update_health']),
    steps: [
      {
        name: 'eat-golden-apple',
        // A FULL hunger bar refuses food (`Player.eat` gates on it), and neither
        // `/damage` (health only) nor `data merge` (vanilla rejects player-data
        // edits: "Unable to modify player data") can lower it. A golden apple's
        // item component sets `can_always_eat`, so the client and server both
        // accept the use at food 20 and the consumption path runs in full:
        // `ServerPlayer.completeUsingItem` sends `entity_status` 9
        // (`ServerPlayer`), the stack shrinks and regenerates
        // (`update_health` carries health, food AND saturation).
        setup: async ({ rc, bot }) => {
          const out = await rc.cmds([
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'give ' + bot.username + ' minecraft:golden_apple 2',
          ]);
          await sleep(600);
          void out;
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'golden_apple');
          if (!item) throw new Error('no golden_apple in the inventory after /give');
          await bot.equip(item, 'hand');
          await TICKS(4);
          try {
            await bot.consume();
          } catch (e) {
            console.log(`   note: consume threw (${String(e.message).slice(0, 120)}) — comparing what arrived`);
          }
          await TICKS(30);
        },
      },
    ],
  },

  // `hunger`: UHC runs `natural_health_regeneration false`, so food, saturation and exhaustion
  // decide fights, and every value reaches the client in `update_health` (health, food, saturation).
  // Each step starts from a known state (`hungerFull`, `hungerDrain`), performs one exhaustion source,
  // and compares every `update_health` it causes. Exhaustion accumulates across steps on purpose:
  // one sprint leg is 3.0 exhaustion, below the 4.0 quantum, so a lone step can show nothing.
  // Vanilla sources: `ServerPlayer.checkMovementStatistics` (ServerPlayer),
  // `ServerPlayer.jumpFromGround` (:1609-1616, via ServerGamePacketListenerImpl),
  // `Player.attack` (Player, :1235), `Block.playerDestroy` (Block),
  // `Player.actuallyHurt` (Player), `HungerMobEffect` (HungerMobEffect),
  // `FoodData.tick` (FoodData).
  hunger: {
    label: 'hunger: food/saturation/exhaustion from sprint, jump, attack, mine, swim, eat, damage, starve',
    focus: new Set(['update_health']),
    teardown: async ({ rc, bot }) => {
      await rc.cmds([
        'difficulty normal',
        'effect clear ' + bot.username,
        'fill -40 199 -40 40 215 40 minecraft:air',
      ]);
      await sleep(300);
    },
    steps: [
      {
        name: 'sprint-30',
        setup: async ({ rc, bot }) => {
          // The player's saved FoodData carries exhaustion into the next session under the same name,
          // and exhaustion is not settable by command. A death respawns with a fresh FoodData (food 20,
          // saturation 5, exhaustion 0), so every session starts from the same state on both servers.
          await rc.cmd(`kill ${bot.username}`);
          await sleep(2500);
          // 81x81 floor so a 30-block sprint leg fits; the teardown clears it again.
          await rc.cmds([
            'fill -40 199 -40 40 199 40 minecraft:bedrock',
            'fill -40 200 -40 40 200 40 minecraft:stone',
            'fill -40 201 -40 40 205 40 minecraft:air',
          ]);
          await hungerFull(rc, bot);
          await rc.cmd(`tp ${bot.username} 0.5 201 -20.5 0 0`);
          await sleep(600);
        },
        run: async ({ bot }) => {
          // Yaw 0 walks toward +z. Sprint until the client has moved 30 blocks.
          const start = bot.entity.position.clone();
          bot.setControlState('forward', true);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_sprinting', jumpBoost: 0 });
          const until = Date.now() + 20000;
          while (Date.now() < until && bot.entity.position.distanceTo(start) < 30) await sleep(50);
          bot.setControlState('forward', false);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'stop_sprinting', jumpBoost: 0 });
          await TICKS(20);
        },
      },
      {
        name: 'sprint-jump-10',
        setup: async ({ rc, bot }) => {
          await hungerFull(rc, bot);
          await rc.cmd(`tp ${bot.username} 0.5 201 -20.5 0 0`);
          await sleep(600);
        },
        run: async ({ bot }) => {
          bot.setControlState('forward', true);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_sprinting', jumpBoost: 0 });
          await TICKS(10);
          for (let i = 0; i < 10; i++) {
            bot.setControlState('jump', true);
            await TICKS(1);
            bot.setControlState('jump', false);
            await TICKS(18);
          }
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'stop_sprinting', jumpBoost: 0 });
          bot.setControlState('forward', false);
          await TICKS(10);
        },
      },
      {
        name: 'attack-mob-10',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'summon minecraft:iron_golem 1.5 201 0.5 {NoAI:1b,PersistenceRequired:1b,Silent:1b}',
            'give ' + bot.username + ' minecraft:diamond_sword 1',
          ]);
          await hungerFull(rc, bot);
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await sleep(600);
          if (!(await awaitMob(bot, 'iron_golem'))) console.log('   note: no iron golem reached the client');
          const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
          if (sword) await orNote('equip sword', () => bot.equip(sword, 'hand'));
          await orNote('lookAt golem', () => bot.lookAt(new Vec3(1.5, 201.8, 0.5), true));
          await TICKS(10);
        },
        run: async ({ bot }) => {
          // One hit per 12 ticks: an iron golem is invulnerable for 10 ticks after each
          // hit, so every attack lands and each one is a `Player.attack` exhaustion.
          for (let i = 0; i < 10; i++) {
            const golem = nearestNamed(bot, 'iron_golem', 4);
            if (golem) await orNote('attack', () => bot.attack(golem));
            await TICKS(12);
          }
        },
      },
      {
        name: 'mine-20',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'fill 20 201 -2 20 204 2 minecraft:stone',
            'give ' + bot.username + ' minecraft:diamond_pickaxe 1',
          ]);
          await hungerFull(rc, bot);
          // The wall sits at x=20: the swim pool (x -12..12) and its air fill in `hungerFull` must not reach it.
          await rc.cmd(`tp ${bot.username} 18.5 201 0.5 0 0`);
          await sleep(600);
          const pick = bot.inventory.items().find((i) => i.name === 'diamond_pickaxe');
          if (pick) await orNote('equip pickaxe', () => bot.equip(pick, 'hand'));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          // x=20, y 201..204, z -2..2: twenty stone blocks, each a harvesting break
          // (`Block.playerDestroy`, Block).
          for (let y = 201; y <= 204; y++) {
            for (let z = -2; z <= 2; z++) {
              await digOrReport(bot, new Vec3(20, y, z), `stone ${y} ${z}`);
            }
          }
          await TICKS(20);
        },
      },
      {
        name: 'swim',
        setup: async ({ rc, bot }) => {
          await rc.cmd('kill @e[type=!player]');
          await hungerFull(rc, bot);
          // After `hungerFull`, which empties the pool: the other steps stand in that space, so
          // the pool must not outlive this step (a bot left in water drowns).
          await rc.cmd('fill -12 201 -12 12 203 12 minecraft:water');
          await rc.cmd(`tp ${bot.username} 0.5 201.5 -10.5 0 0`);
          await sleep(800);
        },
        run: async ({ bot }) => {
          // Swimming forward through the pool: `ServerPlayer.checkMovementStatistics`'s
          // in-fluid branch (0.01 per metre). Sprint in water is the SWIMMING pose.
          bot.setControlState('forward', true);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_sprinting', jumpBoost: 0 });
          await TICKS(120);
          bot.setControlState('forward', false);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'stop_sprinting', jumpBoost: 0 });
          await TICKS(10);
        },
      },
      {
        name: 'eat-bread',
        setup: async ({ rc, bot }) => hungerEat(rc, bot, 'bread'),
        run: async ({ bot }) => eatHeld(bot, 'bread'),
      },
      {
        name: 'eat-cooked-beef',
        setup: async ({ rc, bot }) => hungerEat(rc, bot, 'cooked_beef'),
        run: async ({ bot }) => eatHeld(bot, 'cooked_beef'),
      },
      {
        name: 'eat-golden-apple',
        setup: async ({ rc, bot }) => hungerEat(rc, bot, 'golden_apple'),
        run: async ({ bot }) => eatHeld(bot, 'golden_apple'),
      },
      {
        name: 'eat-golden-carrot',
        setup: async ({ rc, bot }) => hungerEat(rc, bot, 'golden_carrot'),
        run: async ({ bot }) => eatHeld(bot, 'golden_carrot'),
      },
      {
        name: 'eat-rotten-flesh',
        setup: async ({ rc, bot }) => hungerEat(rc, bot, 'rotten_flesh'),
        run: async ({ bot }) => eatHeld(bot, 'rotten_flesh'),
      },
      {
        name: 'damage-cactus-10',
        setup: async ({ rc, bot }) => {
          await rc.cmd('kill @e[type=!player]');
          await hungerFull(rc, bot);
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await sleep(600);
        },
        run: async ({ rc, bot }) => {
          // `cactus` costs 0.1 exhaustion per hurt that lands (damage_type cactus.json),
          // and `Player.actuallyHurt` pays it only when the damage is not zero (Player).
          for (let i = 0; i < 10; i++) {
            await rc.cmd(`damage ${bot.username} 1 minecraft:cactus`);
            await TICKS(11);
          }
        },
      },
      {
        name: 'starve-hard',
        setup: async ({ rc, bot }) => {
          await rc.cmd('difficulty hard');
          await hungerFull(rc, bot);
          // 160 ticks of hunger 255 (1.28 exhaustion per tick) empties saturation and food.
          await rc.cmd(`effect give ${bot.username} minecraft:hunger 160 255 true`);
          // Wait until the client SEES food 0 (from update_health): FoodData's tickTimer counts from the
          // first food-0 tick, so the starvation clock starts at a known point of the window.
          const until = Date.now() + 30000;
          while (Date.now() < until && bot.food !== 0) await sleep(50);
          if (bot.food !== 0) console.log(`   note: food never reached 0 (food ${bot.food})`);
        },
        run: async () => {
          // Every 80 ticks from food 0 `hurtServer(starve, 1.0)` (FoodData). 330 ticks is four
          // hits with a margin on each edge: a 400-tick window put the fifth hit on its edge, and the
          // oracle read 6 vs 5 hits against itself.
          await TICKS(330);
        },
      },
    ],
  },


  // -------------------------------------------------------------------------
  // P2: the UHC core loop. Each scenario drives the player's own actions and
  // compares the packets a real 26.2 client receives, so the diff is about what
  // the SERVER says, not about server state.
  // -------------------------------------------------------------------------

  // Melee: the attacker's client must see the same consequences vanilla sends.
  //
  // Vanilla's path (`Player.attack`, `Player`): the crit gate is
  // `fallDistance > 0 && !onGround && !onClimbable && !isPassenger &&
  // !isSprinting`, the target's `LivingEntity.hurtServer` broadcasts
  // `damage_event` (`ServerLevel.broadcastDamageEvent`), `hurtMarked` sends
  // `ClientboundSetEntityMotionPacket` (the knockback velocity), the hurt
  // animation is `entity_status` 2 on the target, the arm swing is `animation`,
  // and a sweeping-sword hit at `getAttackStrengthScale(0.5F) > 0.9F` sends the
  // SWEEP_ATTACK particle (`world_particles`). `update_health` carries the
  // attacker's own health after any thorns/retaliation.
  //
  // Everything here is addressed to the ATTACKER (a target it can see), so this
  // is a self-view scenario — no observer. That also keeps it cheap: the
  // observer path replaces the subject's view, and the attacker's own view is
  // exactly what these packets live in.
  melee: {
    label: 'melee: crit + sprint knockback (animation, hurt, damage_event, velocity, health)',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    // The one-off types are compared as their first record: `world_particles`
    // carries the damage-indicator burst's `amount` (2 vs 3 depending on when
    // the server sampled the crit) and `damage_event` can be re-sent for the
    // same hit; presence and shape are the contract, not the count.
    firstOnly: new Set(['world_particles', 'damage_event', 'entity_status']),
    focus: new Set([
      'animation',
      'entity_status',
      'damage_event',
      'entity_velocity',
      'world_particles',
      'update_health',
    ]),
    steps: [
      {
        name: 'melee-zombie-crit',
        // `NoAI` pins the zombie so it cannot walk out of reach between setup
        // and the hit; `Silent` keeps idle sounds out of the window.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'summon minecraft:zombie 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(1.5, 201.4, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot, rc }) => {
          // The crit gate needs `fallDistance > 0 && !onGround`: jump, then
          // attack on the way down.
          bot.setControlState('jump', true);
          await TICKS(6);
          bot.setControlState('jump', false);
          const hit = await attackUntilDamaged(bot, rc, '@e[type=minecraft:zombie,limit=1]', () => nearestNamed(bot, 'zombie'));
          if (!hit) console.log('   note: the zombie never took damage — the crit step compares what arrived');
          await TICKS(24);
        },
      },
      {
        name: 'melee-sweep-sprint',
        // A second hit with a sweeping sword at full attack strength: the
        // sweep particle is `Player.attack`'s `SWEEP_ATTACK` and is the one
        // packet a plain single-target hit does not produce. Sprinting here
        // adds the 1.5x knockback multiplier.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'summon minecraft:zombie 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'summon minecraft:zombie 1.5 201 1.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: no zombie reached the client');
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(1.5, 201.4, 1.0), true));
          await TICKS(30);
        },
        run: async ({ bot, rc }) => {
          bot.setControlState('forward', true);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_sprinting', jumpBoost: 0 });
          await TICKS(10);
          const hit = await attackUntilDamaged(bot, rc, '@e[type=minecraft:zombie,limit=1]', () => nearestNamed(bot, 'zombie'));
          if (!hit) console.log('   note: the sweep never damaged a zombie — comparing what arrived');
          await TICKS(24);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'stop_sprinting', jumpBoost: 0 });
          bot.setControlState('forward', false);
          await TICKS(6);
        },
      },
    ],
  },

  // Ghast fireball turned back by a melee hit (playtest row 28). Vanilla:
  // `Player.attack` → `deflectProjectile` (`Player`) →
  // `Projectile.deflect(AIM_DEFLECT)`, which sets `needsSync`
  // (`ProjectileDeflection`); the next `ServerEntity.sendChanges` then
  // sends the motion in a bundle with `ClientboundProjectilePowerPacket`
  // (`ServerEntity`). The deflection plays `PLAYER_ATTACK_NODAMAGE`.
  deflect: {
    label: 'deflect: melee turns a ghast fireball back (motion, power, nodamage sound)',
    shapeOnly: true,
    firstOnly: new Set(['entity_velocity', 'set_projectile_power', 'sound_effect', 'spawn_entity', 'entity_status']),
    focus: new Set(['entity_velocity', 'set_projectile_power', 'sound_effect']),
    steps: [
      {
        name: 'melee-deflects-fireball',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
            'summon minecraft:fireball -2.0 201.5 0.5',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'fireball'))) console.log('   note: the fireball never reached the client');
        },
        run: async ({ bot }) => {
          const f = nearestNamed(bot, 'fireball');
          if (!f) {
            console.log('   note: no fireball in reach — comparing what arrived');
            return;
          }
          await orNote('attack fireball', () => bot.attack(f));
          await TICKS(30);
        },
      },
    ],
  },

  // Arrow blocked by a raised shield (playtest row 32). Vanilla:
  // `LivingEntity.applyItemBlocking` (`LivingEntity`) runs
  // `BlocksAttacks.hurtBlockingItem` (`BlocksAttacks`) for the
  // blocked arrow, so the shield's `damage` changes: a `set_slot` for the
  // off-hand (flat slot 45). The projectile is no `blockUsingItem` source.
  shield_arrow: {
    label: 'shield-arrow: a raised shield blocks an arrow and pays durability (set_slot)',
    shapeOnly: true,
    firstOnly: new Set(['set_slot', 'entity_velocity', 'spawn_entity', 'damage_event', 'entity_status', 'sound_effect']),
    focus: new Set(['set_slot', 'entity_status', 'sound_effect']),
    steps: [
      {
        name: 'arrow-into-shield',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:shield',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot, rc }) => {
          await orNote('raise shield', () => bot.activateItem(true));
          await TICKS(8);
          await rc.cmd('summon minecraft:arrow -2.5 201.25 0.5 {Motion:[3.0d,0.0d,0.0d],pickup:0b,damage:2.0d}');
          await TICKS(40);
          await orNote('lower shield', () => bot.deactivateItem());
        },
      },
    ],
  },

  // `DATA_LIVING_ENTITY_FLAGS` (metadata 8) is STORED entity data
  // (`LivingEntity`, defined to 0 at `:324`), written bit-wise by
  // `setLivingEntityFlag` (`:3484-3492`) at exactly the item-use edges:
  // `startUsingItem` sets bit 1 (`isHandActive`) and writes bit 2 from the
  // hand (`:3502-3503`), `stopUsingItem` clears ONLY bit 1 (`:3617`) — the
  // off-hand value stays behind — and `startAutoSpinAttack`/
  // `checkAutoSpinAttack` set/clear bit 4 (`Player`,
  // `LivingEntity`).
  //
  // The refreshed combat baseline caught us projecting the byte from
  // `use_item_stack` (`axe_shield_flags` 2 on the 26.3 oracle, 0 on ours) and
  // losing the off-hand bit whenever a use ended. This scenario watches the
  // observer's copy of the byte BY VALUE (`metadataWatch` key 8) across every
  // edge that projection got wrong: an off-hand shield raise (3), a normal
  // lower (2), an axe disable (2), a main-hand eat (1 then 0 — a main-hand
  // start also CLEARS a stale bit 2), a bow draw/release and the riptide
  // auto-spin (bit 4 set, then cleared).
  'living-flags': {
    label: 'living-flags: stored DATA_LIVING_ENTITY_FLAGS across use-item edges',
    focus: new Set(['entity_metadata']),
    observer: true,
    metadataWatch: new Set([8]),
    // `riptide-spin` places a water source at the subject's feet; put the
    // platform cell back so the next scenario does not boot inside it.
    teardown: async ({ rc }) => {
      await rc.cmd('setblock 0 201 0 minecraft:stone');
    },
    steps: [
      {
        name: 'shield-raise',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:shield',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await orNote('raise the off-hand shield', () => bot.activateItem(true));
          await TICKS(8);
        },
      },
      {
        name: 'shield-lower',
        run: async ({ bot }) => {
          await orNote('lower the shield', () => bot.deactivateItem());
          await TICKS(8);
        },
      },
      {
        name: 'shield-axe-disable',
        // The block must be up and facing the attacker (`LivingEntity
        // .isDamageSourceBlocked` compares the source position with the view
        // vector), so the observer steps in front with a diamond axe and the
        // subject turns to it. `BlocksAttacks.disable`
        // (`BlocksAttacks`) then stops the use, which is the edge
        // that keeps bit 2.
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:shield',
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:diamond_axe',
            'gamemode survival ' + observer.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(400);
          await bot.lookAt(new Vec3(2.5, 202.2, 0.5), true);
          await observer.lookAt(new Vec3(0.5, 202.2, 0.5), true);
          await TICKS(4);
        },
        run: async ({ bot, observer }) => {
          await orNote('raise the off-hand shield', () => bot.activateItem(true));
          await TICKS(6);
          const target = Object.values(observer.entities).find((e) => e.username === bot.username);
          if (!target) throw new Error('the observer does not see the subject entity');
          await orNote('axe hit', () => observer.attack(target));
          await TICKS(12);
        },
      },
      {
        name: 'eat',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'give ' + bot.username + ' minecraft:golden_apple 2',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'golden_apple');
          if (!item) throw new Error('no golden_apple after /give');
          await orNote('equip the apple', () => bot.equip(item, 'hand'));
          await TICKS(4);
          // `Player.consume()` sends `use_item`, waits for the 32-tick use and
          // its completion; the byte goes 1 (main-hand use) then 0.
          await orNote('eat the apple', () => bot.consume());
          await TICKS(12);
        },
      },
      {
        name: 'bow-draw',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'give ' + bot.username + ' minecraft:bow 1',
            'give ' + bot.username + ' minecraft:arrow 16',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          const bow = bot.inventory.items().find((i) => i.name === 'bow');
          if (!bow) throw new Error('no bow after /give');
          await orNote('equip the bow', () => bot.equip(bow, 'hand'));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          await orNote('draw the bow', () => bot.activateItem());
          await TICKS(15);
        },
      },
      {
        name: 'bow-release',
        run: async ({ bot }) => {
          await orNote('release the bow', () => bot.deactivateItem());
          await TICKS(12);
        },
      },
      {
        name: 'riptide-spin',
        // `TridentItem.use` needs `isInWaterOrRain` (the flat platform has
        // none, and `/weather rain` would depend on the spawn biome having
        // precipitation on BOTH servers), so the subject stands in a placed
        // water block. The 10-tick threshold then `startAutoSpinAttack(20,
        // 8.0F, stack)` on release (`TridentItem`) sets bit 4;
        // `checkAutoSpinAttack` clears it when the ticks run out
        // (`LivingEntity`).
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'give ' + bot.username + ' minecraft:trident[enchantments={riptide:1}] 1',
            'setblock 0 201 0 minecraft:water',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          const trident = bot.inventory.items().find((i) => i.name === 'trident');
          if (!trident) throw new Error('no trident after /give');
          await orNote('equip the trident', () => bot.equip(trident, 'hand'));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          await orNote('charge the riptide', () => bot.activateItem());
          await TICKS(14);
          await orNote('release the riptide', () => bot.deactivateItem());
          await TICKS(25);
        },
      },
    ],
  },

  // Bow: charge, release, the arrow entity itself, its velocity, the impact's
  // damage/knockback, and the pickup.
  //
  // Vanilla: `ServerboundPlayerActionPacket` RELEASE_USE_ITEM on a drawn bow runs
  // `BowItem.releaseUsing` (`BowItem`), which spawns the arrow
  // (`ClientboundAddEntityPacket`, nmp `spawn_entity`) with the bow's velocity
  // (`ClientboundSetEntityMotionPacket`), plays the shoot sound, and on impact
  // `AbstractArrow.onHitEntity` damages through the same `hurtServer` path a
  // melee hit takes (`damage_event` + the target's hurt `entity_status`). An
  // arrow that lands on a block becomes a pickup-able item entity
  // (`AbstractArrow.playerTouch`).
  bow: {
    label: 'bow: charge, shoot, hit, arrow pickup',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    // The arrow's flight produces one `entity_velocity` per tick and the
    // pickup window catches whatever item traffic the platform had; both are
    // timing. Presence + shape is the contract.
    firstOnly: new Set(['entity_velocity', 'sound_effect', 'spawn_entity', 'set_slot', 'entity_status', 'damage_event']),
    // Only the ARROW's spawn is the contract (`BowItem.releaseUsing`, `BowItem`). Any other `spawn_entity` in a
    // window (the target zombie arriving late on a loaded host, a drop or an orb from a death) is world churn that either
    // side can show alone: nextwave52 and nextwave56 failed with `spawn_entity` len 2 vs 1 and an oracle-only
    // `entity_status`, and the oracle's own log showed the target dying (the `Monster Hunter` advancement) in that run.
    spawnTypes: new Set([mcData.entitiesByName.arrow.id]),
    focus: new Set([
      'spawn_entity',
      'entity_velocity',
      'damage_event',
      'entity_status',
    ]),
    steps: [
      {
        name: 'bow-shoot-a-zombie',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            // The target must survive every arrow and the daylight burn it stands in (`Mob.burnUndead`, `Mob`):
            // a death sends an `entity_status` (and drops) on whichever side the random 6-10 damage rolls and the wall-time
            // sleeps happened to kill it, which is a coin flip between two sessions, not a server property.
            'summon minecraft:zombie 2.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b,Health:1000f,attributes:[{id:"minecraft:max_health",base:1000.0d}]}',
            'give ' + bot.username + ' minecraft:bow 1',
            'give ' + bot.username + ' minecraft:arrow 8',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(2.5, 201.6, 0.5), true));
          await TICKS(6);
        },
        run: async ({ bot }) => {
          const bow = bot.inventory.items().find((i) => i.name === 'bow');
          if (!bow) {
            console.log('   note: no bow in the inventory — comparing what arrived');
            return;
          }
          await orNote('equip bow', () => bot.equip(bow, 'hand'));
          await TICKS(4);
          // A full draw: `BowItem.getPowerForTime` reaches 1.0 at 20 ticks and
          // the arrow leaves at ~3.0 blocks/tick. Short draws would still fire
          // but with a different velocity class.
          await orNote('draw and release', async () => {
            bot.activateItem();
            await TICKS(25);
            bot.deactivateItem();
          });
          // Flight to a target 4 blocks away plus the impact handling.
          await TICKS(40);
        },
      },
      {
        name: 'bow-pickup',
        // The arrow that missed (or landed) becomes a pickup-able entity; the
        // collection is `take_item_entity` + `collect` + a `set_slot`.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'give ' + bot.username + ' minecraft:arrow 8',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(300);
          await orNote('aim at the ground', async () => {
            const arrow = bot.inventory.items().find((i) => i.name === 'arrow');
            if (arrow) await bot.equip(arrow, 'hand');
          });
        },
        run: async ({ rc, bot }) => {
          // Drop and re-collect: `Block.dropStack`/`/give` … the simplest
          // deterministic pickup is an arrow shot into the platform below.
          await orNote('shoot the ground', async () => {
            const bow = bot.inventory.items().find((i) => i.name === 'bow');
            if (!bow) return;
            await bot.equip(bow, 'hand');
            await bot.lookAt(new Vec3(0.5, 199.95, 3.5), true);
            bot.activateItem();
            await TICKS(22);
            bot.deactivateItem();
          });
          await TICKS(30);
          await orNote('walk onto the arrow', () => rc.cmd('tp ' + bot.username + ' 0.5 201 3.5'));
          await TICKS(30);
        },
      },
    ],
  },

  // Golden apple: the absorption and regeneration effects, the health packet and
  // the stack shrinking.
  //
  // `ItemStack.finishUsingItem` applies `Consumable` effects
  // (`Consumable`), the client is told with `entity_effect`
  // (`ClientboundUpdateMobEffectPacket`) per effect, `update_health` carries the
  // absorption/health delta, and the eaten stack leaves `set_slot`.
  gapple: {
    label: 'gapple: eat a golden apple (absorption, regeneration, health, slot)',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    // Health is re-sent whenever it changes, so the count follows the exact
    // tick the regeneration landed on; the SET of health states is what the
    // client must agree on, which `update_health` already compares as.
    // `update_health` arrives on every change and one run can sample one more
    // intermediate regeneration step than the other; the FINAL health is the
    // contract, so compare its last record.
    lastOnly: new Set(['update_health']),
    focus: new Set(['entity_effect', 'remove_entity_effect', 'update_health', 'set_slot', 'entity_status']),
    steps: [
      {
        name: 'eat-golden-apple',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            // Damage first so regeneration has something to restore; a golden
            // apple's effects apply regardless, but a full bar hides the regen
            // in `update_health`.
            'damage ' + bot.username + ' 12 minecraft:generic',
            'give ' + bot.username + ' minecraft:golden_apple 2',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(600);
          await TICKS(10);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'golden_apple');
          if (!item) {
            console.log('   note: no golden_apple after /give — comparing what arrived');
            return;
          }
          await orNote('equip golden apple', () => bot.equip(item, 'hand'));
          await TICKS(4);
          await orNote('consume', () => bot.consume());
          // Absorption is 2:00 and regeneration 0:05 at level II — the regen
          // heals one point per 25 ticks for 5 s, so the window must span it.
          await TICKS(80);
        },
      },
    ],
  },

  // Potion: a drinkable and a splash potion. The effect packets are the same
  // shape as the gapple's; the splash adds the particle/level event and the
  // area application to every entity in range.
  //
  // `ThrownPotion` on impact (`ThrownPotion`) applies its `PotionContents`
  // effects through `LivingEntity.addEffect` (so `entity_effect` per target) and
  // sends `ClientboundLevelEventPacket` for the break (`LevelEvent.PARTICLES_
  // SPLASH_POTION`) plus a particle burst (`world_particles`).
  potion: {
    label: 'potion: drink + splash (effects, splash particle/level_event)',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    // nmp decodes `ClientboundLevelEventPacket` as `world_event` (`level_event`
    // was the old name, so this list used to drop the break event entirely).
    firstOnly: new Set(['world_particles', 'world_event', 'entity_velocity']),
    focus: new Set(['entity_effect', 'remove_entity_effect', 'world_particles', 'world_event', 'spawn_entity', 'entity_velocity', 'update_health']),
    steps: [
      {
        name: 'drink-potion',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            // Leftover item entities from earlier runs drift into view at
            // different ticks and show up as `spawn_entity(type=item)`, which
            // reads as a spawn divergence. Every other scenario clears them.
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:potion[minecraft:potion_contents={potion:"minecraft:swiftness"}] 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'potion');
          if (!item) {
            console.log('   note: no potion after /give — comparing what arrived');
            return;
          }
          await orNote('equip potion', () => bot.equip(item, 'hand'));
          await TICKS(4);
          await orNote('drink', () => bot.consume());
          await TICKS(40);
        },
      },
      {
        name: 'splash-potion',
        // Thrown at the player's own feet so the splash covers `self`: the
        // effect packet goes to the thrower too.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:poison"}] 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'splash_potion');
          if (!item) {
            console.log('   note: no splash_potion after /give — comparing what arrived');
            return;
          }
          await orNote('equip splash potion', () => bot.equip(item, 'hand'));
          await TICKS(4);
          // Aim at the platform so the potion breaks immediately underfoot.
          await orNote('aim down', () => bot.lookAt(new Vec3(0.5, 199.95, 1.5), true));
          await orNote('throw', async () => {
            bot.activateItem();
            await TICKS(6);
            bot.deactivateItem();
          });
          await TICKS(40);
        },
      },
    ],
  },

  // UHC core loop (2026-11-23, `wt/pdiffuhc`): the three actions a UHC death match repeats in every fight.
  // Each is driven by the player's own action through a 26.3 client, and the comparison is what the SERVERS put
  // on the wire. Counts and tick-dependent values are shape-compared (see `shapeOf`), as in `gapple`/`potion`.
  'uhc-gapple': {
    label: 'uhc-gapple: eat a golden apple at 14 hp (regeneration and absorption, consume sound and particles, health, slot)',
    shapeOnly: true,
    lastOnly: new Set(['update_health']),
    focus: new Set(['entity_effect', 'remove_entity_effect', 'update_health', 'set_slot', 'entity_status',
      'world_particles', 'world_event', 'sound_effect', 'entity_sound_effect', 'entity_update_attributes']),
    steps: [
      {
        name: 'eat-golden-apple',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            // 14 hp: the regeneration has something to restore, so it reaches the client as `update_health`.
            'damage ' + bot.username + ' 6 minecraft:generic',
            'give ' + bot.username + ' minecraft:golden_apple 2',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          if (!(await awaitInventoryItem(bot, 'golden_apple'))) throw new Error('no golden_apple in the inventory after /give');
          await TICKS(10);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'golden_apple');
          await bot.equip(item, 'hand');
          await TICKS(4);
          await orNote('consume', () => bot.consume());
          // Regeneration II runs 5 s (100 ticks); the window spans all of it.
          await TICKS(120);
        },
      },
    ],
  },

  // A healing potion drunk at 12 hp, then a splash of harming II thrown at a cow 5 blocks away. A cow is not undead,
  // so harming damages it (undead are `isInvertedHealAndHarm`, `LivingEntity`). The bot stands 5 blocks past the
  // cow, so the splash centre (where the potion falls, about 5 blocks along a horizontal throw) lies within
  // `SPLASH_RANGE` (4 blocks, `AbstractThrownPotion`) of the cow and outside it for the bot. A zombie or a
  // bot 3 blocks away both took the splash on the oracle, so the geometry is what decides the comparison.
  'uhc-harm': {
    label: 'uhc-harm: drink healing, splash harming II at a cow (heal, splash event and sound, cow damage and knockback)',
    shapeOnly: true,
    focus: new Set(['entity_effect', 'remove_entity_effect', 'update_health', 'set_slot', 'entity_status',
      'world_particles', 'world_event', 'sound_effect', 'entity_sound_effect', 'damage_event', 'entity_velocity',
      'spawn_entity', 'entity_metadata']),
    // The pose item (6) by VALUE: a killed mob's `Pose.DYING` (`LivingEntity`) is the record the oracle
    // sends with its 0-health float. The rest of each packet (air supply, health, the potion's item) rides on
    // flush timing and would only add control-run noise, so the watch keeps the pose entry alone.
    metadataWatch: new Set([6]),
    setCompared: new Set(['entity_metadata']),
    spawnTypes: new Set(['cow', 'splash_potion'].map((n) => mcData.entitiesByName[n].id)),
    skip: new Set(['entity_destroy']),
    steps: [
      {
        name: 'drink-healing',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'damage ' + bot.username + ' 8 minecraft:generic',
            'give ' + bot.username + ' minecraft:potion[minecraft:potion_contents={potion:"minecraft:healing"}] 1',
            'tp ' + bot.username + ' -9.5 201 0.5 0 0',
          ]);
          if (!(await awaitInventoryItem(bot, 'potion'))) throw new Error('no healing potion in the inventory after /give');
          await TICKS(10);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'potion');
          await bot.equip(item, 'hand');
          await TICKS(4);
          await orNote('drink', () => bot.consume());
          await TICKS(40);
        },
      },
      {
        name: 'splash-harming-cow',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:strong_harming"}] 1',
            'tp ' + bot.username + ' -9.5 201 0.5 0 0',
          ]);
          if (!(await awaitInventoryItem(bot, 'splash_potion'))) throw new Error('no splash_potion in the inventory after /give');
          await TICKS(10);
        },
        run: async ({ bot, rc }) => {
          const item = bot.inventory.items().find((i) => i.name === 'splash_potion');
          await bot.equip(item, 'hand');
          await TICKS(4);
          await rc.cmd('summon minecraft:cow -4.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'cow'))) console.log('   note: the cow never reached the client');
          // Horizontal look: the potion leaves 20 degrees above the look and falls to the ground about 5 blocks out,
          // next to the cow.
          await orNote('aim at cow', () => bot.lookAt(new Vec3(-4.5, 201 + 1.62, 0.5), true));
          await orNote('throw', async () => {
            bot.activateItem();
            await TICKS(6);
            bot.deactivateItem();
          });
          await TICKS(40);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=!player]');
    },
  },

  // An ender pearl thrown at the platform 6 blocks away (the look is at the landing point, so it lands on the
  // platform), then the teleport. `ThrownEnderpearl.onHit` sends the pearl's teleport sound
  // (`PLAYER_TELEPORT`, `ThrownEnderpearl`) and deals 5 damage to the owner (`:125`).
  'uhc-pearl': {
    label: 'uhc-pearl: throw an ender pearl and land (pearl entity, teleport, 5 damage, teleport sound)',
    focus: new Set(['spawn_entity', 'entity_velocity', 'entity_destroy', 'entity_status', 'position', 'damage_event',
      'sound_effect', 'entity_sound_effect', 'world_particles', 'world_event', 'set_slot', 'window_items']),
    spawnTypes: new Set([mcData.entitiesByName.ender_pearl.id]),
    skip: new Set(['entity_destroy']),
    steps: [
      {
        name: 'throw-and-land',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:ender_pearl 4',
            `tp ${bot.username} 0.5 201 0.5 0 0`,
          ]);
          if (!(await awaitInventoryItem(bot, 'ender_pearl'))) throw new Error('no ender_pearl in the inventory after /give');
          await TICKS(10);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'ender_pearl');
          await bot.equip(item, 'hand');
          await TICKS(4);
          await orNote('aim at landing point', () => bot.lookAt(new Vec3(6.5, 201, 0.5), true));
          await orNote('throw', async () => {
            bot.activateItem();
            await TICKS(4);
            bot.deactivateItem();
          });
          await TICKS(60);
        },
      },
    ],
  },

  // UHC's Nether mobs (blaze rods, nether wart, the wither, piglin and magma fights). Each scenario runs in a sealed
  // Nether room (`uhcNetherRoom`, above `SCENARIOS`) with natural spawning off, so the only mobs are the ones a step
  // summons. The fights are the mob's own AI against the bot's self view: a bot that is hit receives the damage and
  // effect packets, and a bot that is not hit receives nothing from the mob.
  'uhc-blaze': {
    label: 'uhc-blaze: a blaze shoots small fireballs at the bot (spawn, fire damage, set on fire), and drops blaze rods when killed',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'damage_event', 'entity_status', 'sound_effect', 'world_event', 'update_health']),
    spawnTypes: new Set(['blaze', 'small_fireball'].map((n) => mcData.entitiesByName[n].id)),
    skip: new Set(['entity_destroy']),
    steps: [
      {
        name: 'shoots-at-bot',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          // Summoned NoAI: with AI running since the spawn, the window opened at a random phase of the blaze's attack cycle
          // (`Blaze` BlazeAttackGoal: a 60-tick charge, three shots 6 ticks apart, a 100-tick rest), so a 200-tick window
          // held one volley or two. Target acquisition is random as well (`NearestAttackableTargetGoal`, randomInterval 10).
          await rc.cmd('execute in minecraft:the_nether run summon minecraft:blaze 5.5 60 0.5 {PersistenceRequired:1b,NoAI:1b}');
          if (!(await awaitMob(bot, 'blaze'))) console.log('   note: the blaze never reached the client');
        },
        run: async ({ rc, bot }) => {
          // AI on at the window's open. The first fireball the client receives is the volley's first shot (`Blaze`, the
          // charge ends 60 ticks after the target is acquired); 60 more ticks cover its two siblings and end before the next
          // charge (the 100-tick rest after the volley), so the window holds exactly one volley whatever the acquisition tick.
          await rc.cmd('execute in minecraft:the_nether run data merge entity @e[type=minecraft:blaze,limit=1] {NoAI:0b}');
          if (!(await awaitMob(bot, 'small_fireball', 8000))) console.log('   note: the first fireball never reached the client');
          await TICKS(60);
        },
      },
      {
        name: 'killed-drops-rods',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          await rc.cmds([
            'gamerule entity_drops true',
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'execute in minecraft:the_nether run summon minecraft:blaze 1.5 60 0.5 {NoAI:1b,PersistenceRequired:1b,Health:2f}',
          ]);
          if (!(await awaitInventoryItem(bot, 'diamond_sword'))) throw new Error('no diamond_sword in the inventory after /give');
          // The step-one blaze may still be in the client's table (uhcNetherRoom has just killed it; its destroy lands later).
          // A 6-block wait returned on that stale mob, so this blaze's own spawn went out inside the window on one side only.
          if (!(await awaitMob(bot, 'blaze', 4000, 2))) console.log('   note: the blaze never reached the client');
        },
        run: async ({ bot }) => {
          const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
          if (sword) await orNote('equip the sword', () => bot.equip(sword, 'hand'));
          await TICKS(4);
          const b = nearestNamed(bot, 'blaze', 4);
          if (b) {
            await orNote('look at the blaze', () => bot.lookAt(b.position.offset(0, 1, 0), true));
            await TICKS(2);
            await orNote('attack the blaze', () => bot.attack(b));
          } else console.log('   note: the blaze never reached the client');
          await TICKS(60);
        },
      },
    ],
    teardown: async ({ rc, bot }) => uhcNetherTeardown(rc, bot),
  },

  // A ghast's fireball (`Ghast`, `LargeFireball`) explodes on the bot, and a fireball the bot hits is deflected back
  // at its thrower (`Fireball.hurtServer`), so a deflected fireball that reaches a 1-HP ghast kills it.
  'uhc-ghast': {
    label: 'uhc-ghast: a ghast fireball explodes on the bot (damage, knockback), and a deflected fireball kills a ghast',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'damage_event', 'entity_status', 'entity_velocity', 'world_event']),
    // A ghast shoots on its own schedule (`GhastShootFireballGoal`, random charge and cooldown): one run shot one fireball
    // more inside the 240-tick window, so the shots are compared as a set (the distinct records), not as a count.
    setCompared: new Set(['spawn_entity', 'world_event']),
    spawnTypes: new Set(['ghast', 'fireball'].map((n) => mcData.entitiesByName[n].id)),
    skip: new Set(['entity_destroy']),
    steps: [
      {
        name: 'fireball-hits-bot',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          // A ghast targets a player only within 4 blocks vertically (`Ghast`), and it wanders at random
          // (`RandomFloatAroundGoal`): one run in several never shot inside the window. A ceiling at y 68 keeps its feet at
          // y 60-64, so it always has the bot in range; the next `uhcNetherRoom` clears the ceiling again.
          await rc.cmds([
            'execute in minecraft:the_nether run fill -16 68 -16 16 68 16 minecraft:stone',
            'execute in minecraft:the_nether run summon minecraft:ghast 12.5 61 0.5 {PersistenceRequired:1b}',
          ]);
          await sleep(400);
        },
        run: async () => {
          // The ghast charges and shoots at a bot in view (`GhastShootFireballGoal`); 12 s covers at least one fireball.
          await TICKS(240);
        },
      },
      {
        name: 'deflected-kills-ghast',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          if (!(await awaitGone(bot, 'fireball'))) console.log('   note: a fireball from the first step is still in the client table');
          await rc.cmds([
            'execute in minecraft:the_nether run summon minecraft:ghast -4.5 61 0.5 {NoAI:1b,PersistenceRequired:1b,Health:1f}',
            'execute in minecraft:the_nether run summon minecraft:fireball -1.5 61.5 0.5',
          ]);
          await sleep(600);
          if (!(await awaitMob(bot, 'fireball'))) console.log('   note: the fireball never reached the client');
        },
        run: async ({ bot }) => {
          const f = nearestNamed(bot, 'fireball', 4);
          if (!f) {
            console.log('   note: no fireball in reach');
            return;
          }
          await orNote('look at the ghast', () => bot.lookAt(new Vec3(-4.5, 62, 0.5), true));
          await TICKS(2);
          await orNote('hit the fireball', () => bot.attack(f));
          await TICKS(60);
        },
      },
    ],
    teardown: async ({ rc, bot }) => uhcNetherTeardown(rc, bot),
  },

  // Wither skeleton (`WitherSkeleton`): its hit applies the wither effect to the bot, whose damage ticks follow
  // until the effect runs out. The first step lets the skeleton land its hits; the second removes it and watches the
  // wither ticks alone.
  'uhc-wither-skeleton': {
    label: 'uhc-wither-skeleton: a hit applies wither (effect packet, damage ticks) and the stone sword swing',
    shapeOnly: true,
    focus: new Set(['entity_effect', 'remove_entity_effect', 'damage_event', 'update_health', 'entity_status', 'entity_velocity']),
    // Repeated swings inside the window are timing (one skeleton, a 20-tick swing cooldown): the distinct records are the contract.
    setCompared: new Set(['damage_event', 'entity_effect', 'remove_entity_effect', 'entity_status']),
    healthSummary: true,
    steps: [
      {
        name: 'hit-applies-wither',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          // Summoned NoAI: its first swing must land inside the window, not in the gap between setup and run (a hit there
          // sent the effect's ADD packet before the window, and only the refresh landed inside it on one side).
          await rc.cmd('execute in minecraft:the_nether run summon minecraft:wither_skeleton 1.5 60 0.5 {PersistenceRequired:1b,NoAI:1b}');
          if (!(await awaitMob(bot, 'wither_skeleton'))) console.log('   note: the wither skeleton never reached the client');
        },
        run: async ({ rc, bot }) => {
          // The window holds the first hit: AI on at the window's open, then the server-confirmed hit (Health below 20).
          await rc.cmd('execute in minecraft:the_nether run data merge entity @e[type=minecraft:wither_skeleton,limit=1] {NoAI:0b}');
          if (!(await awaitData(rc, bot.username, 'Health', (v) => v < 20, 15000))) console.log('   note: the skeleton never hit the bot');
          await TICKS(40);
        },
      },
      {
        name: 'wither-ticks',
        setup: async ({ rc }) => {
          // The skeleton's swing in flight when it is killed still lands (a re-applied wither restarts the 200-tick
          // effect, so its removal falls outside the window). Wait it out before the window opens.
          await rc.cmd('execute in minecraft:the_nether run kill @e[type=wither_skeleton]');
          await sleep(1500);
        },
        run: async () => {
          await TICKS(200);
        },
      },
    ],
    teardown: async ({ rc, bot }) => uhcNetherTeardown(rc, bot),
  },

  // Piglins (`PiglinAi`): a piglin attacks a bot wearing no gold armor, ignores one wearing a golden helmet
  // (`isWearingSafeArmor`), and opening a chest near it makes it angry.
  'uhc-piglin': {
    label: 'uhc-piglin: piglins attack an unarmoured bot, ignore a golden helmet, and turn angry when a chest is opened',
    shapeOnly: true,
    focus: new Set(['damage_event', 'entity_velocity', 'update_health', 'open_window', 'close_window', 'block_action', 'world_event']),
    steps: [
      {
        name: 'attacks-unarmoured',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          await rc.cmd('execute in minecraft:the_nether run summon minecraft:piglin 4.5 60 0.5 {PersistenceRequired:1b,HandItems:[{id:"minecraft:golden_sword",count:1},{}]}');
          if (!(await awaitMob(bot, 'piglin'))) console.log('   note: the piglin never reached the client');
        },
        run: async () => {
          await TICKS(100);
        },
      },
      {
        name: 'ignores-golden-helmet',
        setup: async ({ rc, bot }) => {
          await uhcNetherRoom(rc, bot);
          await rc.cmds([
            'item replace entity ' + bot.username + ' armor.head with minecraft:golden_helmet',
            'execute in minecraft:the_nether run summon minecraft:piglin 4.5 60 0.5 {PersistenceRequired:1b,HandItems:[{id:"minecraft:golden_sword",count:1},{}]}',
          ]);
          await sleep(600);
          if (!(await awaitMob(bot, 'piglin'))) console.log('   note: the piglin never reached the client');
        },
        run: async () => {
          await TICKS(100);
        },
      },
      {
        name: 'chest-angers',
        setup: async ({ rc }) => {
          await rc.cmd('execute in minecraft:the_nether run setblock -2 60 0 minecraft:chest');
          await sleep(400);
        },
        run: async ({ bot }) => {
          const pos = new Vec3(-2, 60, 0);
          await chestInView(bot, pos);
          const chest = bot.blockAt(pos);
          if (!chest) {
            console.log('   note: chest block not loaded — comparing what arrived');
            return;
          }
          await orNote('open the chest', async () => {
            try {
              await bot.openContainer(chest);
            } catch (_) {
              await bot.activateBlock(chest);
              await TICKS(4);
            }
          });
          await TICKS(80);
        },
      },
      {
        name: 'close-chest',
        run: async ({ bot }) => {
          if (bot.currentWindow) await orNote('close the chest', () => bot.closeWindow(bot.currentWindow));
          else console.log('   note: no chest window to close');
          await TICKS(12);
        },
      },
    ],
    teardown: async ({ rc, bot }) => uhcNetherTeardown(rc, bot),
  },

  // Magma cube (`MagmaCube`, `Slime`): a size-2 cube hops at the bot, and killing it splits it into smaller
  // cubes (`Slime.remove`). The second step kills a cube that does not move, so the split is the only effect.
  'uhc-magma-cube': {
    label: 'uhc-magma-cube: a magma cube jumps at the bot, and killing a size-2 cube splits it into smaller cubes',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'entity_destroy', 'entity_velocity', 'damage_event', 'entity_status', 'sound_effect']),
    spawnTypes: new Set(['magma_cube'].map((n) => mcData.entitiesByName[n].id)),
    skip: new Set(['entity_destroy']),
    steps: [
      {
        name: 'jumps-at-bot',
        setup: async ({ rc, bot }) => {
          // The bot must outlive the 160 ticks the cube hops at it. A size-2 cube hits for several hearts per hop and killed
          // the 20-health bot in a run in four ("was slain by Magma Cube" in the oracle log); a dead bot's swing in the next
          // step is refused. 200 health cannot run out, and `uhcNetherRoom`'s instant health fills it.
          await rc.cmd('attribute ' + bot.username + ' minecraft:max_health base set 200');
          await uhcNetherRoom(rc, bot);
          await rc.cmd('execute in minecraft:the_nether run summon minecraft:magma_cube 5.5 60 0.5 {Size:2,PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'magma_cube'))) console.log('   note: the magma cube never reached the client');
        },
        run: async ({ bot }) => {
          await TICKS(160);
          if (bot.health <= 0) console.log('   note: the bot died to the cube — the next step\'s swing is refused and its attack sound will be missing');
        },
      },
      {
        name: 'killed-splits',
        setup: async ({ rc, bot }) => {
          // Step 1's cube is still alive (and hopping at the bot) when the room is rebuilt: `uhcNetherRoom`'s `kill` leaves
          // it dying for 20 ticks, `awaitMob` then returns on it, `nearestNamed` hands the swing to it instead of the fresh
          // cube, and its removal (the death poof, the split children, their sounds) lands in this window on one server
          // only. Observed with `PD_TRACE`: the swing at the old cube's id and no `hurt`/`attack.weak` sounds. Clear the
          // cubes first, so the window holds only the cube it summons (gate nextwave57: ours 2 sound records, oracle 1; the
          // same DIFF with the sign reversed on `wt/nw56`, 3 runs in 8).
          await clearMobsOf(rc, bot, 'magma_cube');
          await uhcNetherRoom(rc, bot);
          await rc.cmds([
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'execute in minecraft:the_nether run summon minecraft:magma_cube 1.5 60 0.5 {Size:2,NoAI:1b,PersistenceRequired:1b}',
          ]);
          if (!(await awaitInventoryItem(bot, 'diamond_sword'))) throw new Error('no diamond_sword in the inventory after /give');
          if (!(await awaitMob(bot, 'magma_cube'))) console.log('   note: the magma cube never reached the client');
        },
        run: async ({ bot }) => {
          const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
          if (sword) await orNote('equip the sword', () => bot.equip(sword, 'hand'));
          await TICKS(4);
          const c = nearestNamed(bot, 'magma_cube', 4);
          if (c) {
            await orNote('look at the cube', () => bot.lookAt(c.position.offset(0, 0.5, 0), true));
            await TICKS(2);
            if (process.env.PD_TRACE) console.log(`   trace t=${Date.now() % 100000} step=killed-splits swing at entity ${c.id} (${c.name}, ${c.position})`);
            await orNote('attack the cube', () => bot.attack(c));
          } else console.log('   note: the magma cube never reached the client');
          await TICKS(60);
        },
      },
    ],
    teardown: async ({ rc, bot }) => {
      await rc.cmd('attribute ' + bot.username + ' minecraft:max_health base set 20');
      await uhcNetherTeardown(rc, bot);
    },
  },

  // UHC PvP, part 4 (2026-11-23, `wt/pdiffpvp`). Six fights the scenarios above do not cover. `bot` is the SUBJECT
  // (hit, burned, reeled in or walked into the web); `observer` is the actor where a second player is needed. Event
  // packets compare SHAPES (see shapeOf), as the other P2 event rows do: presence, names and field layout are the
  // contract, the sampled numbers are not.
  'uhc-rod': {
    label: 'uhc-rod: a hook lands on a player and reels it in (bobber spawn, pull velocity, bobber removal)',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    focus: new Set(['spawn_entity', 'entity_velocity', 'entity_destroy', 'entity_status', 'sound_effect', 'entity_sound_effect']),
    spawnTypes: new Set([mcData.entitiesByName.fishing_bobber.id]),
    steps: [
      {
        name: 'cast-and-hook',
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:fishing_rod',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 5.5 201 0.5 -90 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'fishing_rod'))) throw new Error('no fishing_rod in the observer inventory after /give');
          await equipNamed(observer, 'fishing_rod');
          await orNote('aim the actor at the subject', () => observer.lookAt(new Vec3(0.5, 202.6, 0.5), true));
          await TICKS(4);
        },
        run: async ({ observer }) => {
          await orNote('cast the hook', () => observer.activateItem());
          await TICKS(30);
        },
      },
      {
        name: 'reel-in',
        run: async ({ observer }) => {
          // A second right-click while the hook is out is `FishingRodItem.use` → `FishingHook.retrieve`.
          await orNote('reel in', () => observer.activateItem());
          await TICKS(30);
        },
      },
    ],
  },

  'uhc-shield-axe': {
    label: 'uhc-shield-axe: a raised shield blocks a sword hit (block sound, no damage), an axe hit disables it (cooldown, break sound)',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    metadataKeys: true,
    focus: new Set(['entity_metadata', 'entity_status', 'sound_effect', 'entity_sound_effect', 'set_cooldown', 'damage_event']),
    steps: [
      {
        name: 'shield-blocks-sword',
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:shield',
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:diamond_sword',
            'item replace entity ' + observer.username + ' hotbar.1 with minecraft:diamond_axe',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'diamond_sword'))) throw new Error('no diamond_sword in the observer inventory after /give');
          await equipNamed(observer, 'diamond_sword');
          await orNote('subject faces the actor', () => bot.lookAt(new Vec3(2.5, 202.2, 0.5), true));
          await orNote('actor faces the subject', () => observer.lookAt(new Vec3(0.5, 202.2, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot, observer }) => {
          await orNote('raise the off-hand shield', () => bot.activateItem(true));
          await TICKS(8);
          const target = Object.values(observer.entities).find((e) => e.username === bot.username);
          if (!target) throw new Error('the observer does not see the subject entity');
          // The block is up and faces the attacker (`LivingEntity.isDamageSourceBlocked`), so this is `blockUsingItem`.
          await orNote('sword hit into the shield', () => observer.attack(target));
          await TICKS(12);
        },
      },
      {
        name: 'axe-disables-shield',
        // `Weapon.AXE_DISABLES_BLOCKING_FOR_SECONDS` (5 s) on the attacker's held weapon, applied by
        // `Player.blockUsingItem` → `BlocksAttacks.disable`: the cooldown goes to the subject and the use stops.
        setup: async ({ bot, observer }) => {
          if (!(await awaitInventoryItem(observer, 'diamond_axe'))) throw new Error('no diamond_axe in the observer inventory after /give');
          await equipNamed(observer, 'diamond_axe');
          await TICKS(4);
          await orNote('re-raise the shield', () => bot.activateItem(true));
          await TICKS(6);
        },
        run: async ({ bot, observer }) => {
          const target = Object.values(observer.entities).find((e) => e.username === bot.username);
          if (!target) throw new Error('the observer does not see the subject entity');
          await orNote('axe hit into the shield', () => observer.attack(target));
          await TICKS(20);
        },
      },
    ],
  },

  'uhc-crit-sprint': {
    label: 'uhc-crit-sprint: a falling critical hit (crit animation, sounds, damage) and a sprint hit (knockback sound, sprint reset)',
    shapeOnly: true,
    observer: true,
    metadataKeys: true,
    focus: new Set(['animation', 'entity_status', 'damage_event', 'world_particles', 'sound_effect', 'entity_sound_effect',
      'entity_metadata', 'entity_update_attributes']),
    steps: [
      {
        name: 'falling-crit',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'summon minecraft:zombie 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          await orNote('equip the sword', async () => {
            const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
            if (sword) await bot.equip(sword, 'hand');
          });
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(1.5, 201.4, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot, rc }) => {
          // The crit gate needs `fallDistance > 0 && !onGround` (`Player.canCriticalAttack`): jump, hit on the way down.
          bot.setControlState('jump', true);
          await TICKS(6);
          bot.setControlState('jump', false);
          const hit = await attackUntilDamaged(bot, rc, '@e[type=minecraft:zombie,limit=1]', () => nearestNamed(bot, 'zombie'));
          if (!hit) console.log('   note: the zombie never took the falling crit');
          await TICKS(24);
        },
      },
      {
        name: 'sprint-hit',
        // A sprinting full-strength hit plays `PLAYER_ATTACK_KNOCKBACK` (`Player`) and `causeExtraKnockback`
        // ends with `setSprinting(false)` (`Player`): the sprint reset is the metadata/attribute change.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
          ]);
          // The falling-crit step's zombie is killed by the batch above: wait for its destroy before this one is awaited.
          if (!(await awaitGone(bot, 'zombie'))) console.log('   note: the falling-crit zombie is still in the client table');
          await rc.cmds([
            'summon minecraft:zombie 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: no zombie reached the client');
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(1.5, 201.4, 0.5), true));
          await TICKS(30);
        },
        run: async ({ bot, rc }) => {
          bot.setControlState('forward', true);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'start_sprinting', jumpBoost: 0 });
          await TICKS(10);
          const hit = await attackUntilDamaged(bot, rc, '@e[type=minecraft:zombie,limit=1]', () => nearestNamed(bot, 'zombie'));
          if (!hit) console.log('   note: the sprint hit never damaged a zombie — comparing what arrived');
          await TICKS(24);
          bot._client.write('entity_action', { entityId: bot.entity.id, actionId: 'stop_sprinting', jumpBoost: 0 });
          bot.setControlState('forward', false);
          await TICKS(6);
        },
      },
    ],
  },

  'uhc-enchants': {
    label: 'uhc-enchants: sharpness V, fire aspect II and knockback II sword hits; power, punch and flame arrows',
    shapeOnly: true,
    // `spawn_entity`/`entity_destroy`/`entity_metadata` are not compared: the bow step's arrows land and despawn on a
    // timing the control run does not repeat (the control sampled 2 vs 5 destroy ids and 2 vs 3 metadata entries
    // between two oracle runs), so those counts cannot be a verdict.
    focus: new Set(['animation', 'entity_status', 'damage_event', 'world_particles', 'sound_effect', 'entity_sound_effect',
      'entity_velocity']),
    metadataKeys: true,
    steps: [
      {
        name: 'sword-enchants',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'summon minecraft:zombie 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'item replace entity ' + bot.username + ' weapon.mainhand with minecraft:diamond_sword',
            'enchant ' + bot.username + ' minecraft:sharpness 5',
            'enchant ' + bot.username + ' minecraft:fire_aspect 2',
            'enchant ' + bot.username + ' minecraft:knockback 2',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          if (!(await awaitInventoryItem(bot, 'diamond_sword'))) throw new Error('no enchanted diamond_sword after /give');
          await equipNamed(bot, 'diamond_sword');
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(1.5, 201.4, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot, rc }) => {
          // The kill is the step's `entity_status` (death 3, then the discard poof 60): a zombie that
          // survives its window on one side reads as a missing type, so the kill is confirmed
          // server-side and the window outlasts the 20-tick death animation.
          const dead = await attackUntilDead(bot, rc, '@e[type=minecraft:zombie,limit=1]', () => nearestNamed(bot, 'zombie'));
          if (!dead) console.log('   note: the zombie never died to the enchanted sword');
          await TICKS(45);
        },
      },
      {
        name: 'bow-enchants',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
          ]);
          // The sword step's zombie is killed by the batch above: wait for its destroy before the bow one is awaited.
          if (!(await awaitGone(bot, 'zombie'))) console.log('   note: the sword-step zombie is still in the client table');
          await rc.cmds([
            'summon minecraft:zombie 4.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'item replace entity ' + bot.username + ' weapon.mainhand with minecraft:bow',
            'enchant ' + bot.username + ' minecraft:power 5',
            'enchant ' + bot.username + ' minecraft:punch 2',
            'enchant ' + bot.username + ' minecraft:flame 1',
            'give ' + bot.username + ' minecraft:arrow 4',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          if (!(await awaitInventoryItem(bot, 'bow'))) throw new Error('no enchanted bow after /give');
          await equipNamed(bot, 'bow');
          await orNote('aim at the zombie', () => bot.lookAt(new Vec3(4.5, 202.6, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot, rc }) => {
          // As the sword step: the kill is confirmed server-side so the death statuses reach both
          // windows. One Power V shot should do it; a miss re-aims and re-shoots (4 arrows given).
          let dead = false;
          for (let i = 0; i < 4 && !dead; i++) {
            await orNote('aim at the zombie', () => bot.lookAt(new Vec3(4.5, 202.6, 0.5), true));
            // A full draw (`BowItem.getPowerForTime` reaches 1.0 at 20 ticks), then the release.
            await orNote('draw the bow', () => bot.activateItem());
            await TICKS(22);
            await orNote('release the bow', () => bot.deactivateItem());
            await TICKS(15);
            dead = await serverDead(rc, '@e[type=minecraft:zombie,limit=1]');
          }
          if (!dead) console.log('   note: the zombie never died to the enchanted bow');
          await TICKS(45);
        },
      },
    ],
  },

  'uhc-fire': {
    label: 'uhc-fire: flint and steel light the victim (fire, burning ticks, water puts it out), a lava bucket at the feet',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    focus: new Set(['block_change', 'damage_event', 'sound_effect', 'entity_sound_effect', 'entity_status', 'world_event']),
    steps: [
      {
        name: 'flint-lights-victim',
        box: [-1, 200, -1, 1, 202, 1],
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:flint_and_steel',
            'setblock 0 200 0 minecraft:stone',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'flint_and_steel'))) throw new Error('no flint_and_steel in the observer inventory after /give');
          await equipNamed(observer, 'flint_and_steel');
          await orNote('actor faces the block', () => observer.lookAt(new Vec3(0.5, 200.5, 0.5), true));
          await TICKS(4);
        },
        run: async ({ observer, rc, bot }) => {
          // Top face of (0,200,0): the fire goes to (0,201,0), the subject's feet (`BaseFireBlock` on the clicked side).
          await orNote('flint and steel', () => observer.activateBlock(observer.blockAt(new Vec3(0, 200, 0)), new Vec3(0, 1, 0)));
          await TICKS(30);
          // Fire burns ~1 per 10-20 ticks; a subject that DIES inside the window resets its
          // fire and combat state, which is the drift that made this scenario's controls
          // flaky. `instant_health`'s packets (`entity_effect`, `update_health`) are outside
          // the focus set, so the heal is invisible to the comparison on both servers.
          await rc.cmd('effect give ' + bot.username + ' minecraft:instant_health 1 100 true');
          await TICKS(30);
        },
      },
      {
        name: 'water-puts-it-out',
        // Only the victim's column is the contract: the water the pour lands in the victim's
        // feet cell, and the extinguish sound. A neighbour-flow `block_change` landing inside
        // or outside the window is fluid scheduling, not the step's point — this is what the
        // 3x3 box's `block_change` set was comparing (control flake: an extra flow cell).
        box: [0, 200, 0, 0, 202, 0],
        setup: async ({ rc, bot, observer }) => {
          // Extinguish and heal first, and clear leftover fire cells: the step RE-IGNITES the
          // subject inside the window, so the ignite → pour → extinguish sequence is the same
          // on both servers. A victim still burning from the previous step burns for a random
          // leftover length (fireAspect-style `igniteForSeconds`), and whether its last
          // `on_fire`/`in_fire` tick lands inside the window was the drift this box compared.
          await rc.cmds([
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
            'setblock 0 201 0 minecraft:water',
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
            'clear ' + observer.username,
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:water_bucket',
          ]);
          await sleep(600);
          if (!(await awaitData(rc, bot.username, 'Fire', (v) => v <= 0, 3000))) {
            console.log('   note: the subject is still burning before the water step — comparing what arrives');
          }
          await rc.cmd('setblock 0 201 0 minecraft:air');
          // The setup's water must be GONE before the window opens: a source left in the feet cell (the removal lands a
          // tick or more after the RCON call) puts the subject out inside the window, as an extinguish sound BEFORE the
          // pour's bucket sound. Wait for the subject to be out of the water and not burning, then a few more ticks.
          if (!(await awaitData(rc, bot.username, 'Fire', (v) => v <= 0, 3000))) console.log('   note: the subject is still burning after the setup water');
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'water_bucket'))) throw new Error('no water_bucket in the observer inventory after /give');
          await equipNamed(observer, 'water_bucket');
          await TICKS(4);
        },
        run: async ({ observer, rc, bot }) => {
          // Ignite in-window (`BaseFireBlock.entityInside` → `fireIgnite`, `BaseFireBlock`)
          // and wait until the SERVER confirms a burn tick landed (Health < 20): the `in_fire`
          // damage event is then guaranteed inside the window on both sides — a pour fired
          // while the previous step's invulnerability was still absorbing (`hurt`'s
          // `damage_cooldown_time` gate) was the "no damage_event" side of the control flake.
          // The pour is the same two-packet bucket use as `bucket`'s `place-lava`
          // (`Minecraft`), and the water in the victim's cell is what
          // `updateFluidInteraction` → `clearFire` (`Entity`) extinguishes with,
          // ending in the `entity.generic.extinguish_fire` sound (`Entity`).
          // The fire needs `infiniburn` support to outlive a tick — on plain stone it burns
          // out instantly, which is why the subject sometimes never took damage in the window.
          // `BucketItem.use` raycasts the player's own rotation (`use_item`'s rotation), so the
          // observer looks at the feet cell before pouring.
          await rc.cmd('setblock 0 200 0 minecraft:netherrack');
          await rc.cmd('setblock 0 201 0 minecraft:fire');
          await orNote('observer looks at the feet cell', () => observer.lookAt(new Vec3(0.5, 200.5, 0.5), true));
          const burnt = await awaitData(rc, bot.username, 'Health', (v) => v < 20, 4000);
          if (!burnt) console.log('   note: the subject never took fire damage at the water step — comparing what arrives');
          await orNote('pour water onto the subject feet', async () => {
            await observer.placeBlock(observer.blockAt(new Vec3(0, 200, 0)), new Vec3(0, 1, 0)).catch(() => {});
            observer.activateItem();
            await TICKS(12);
            observer.deactivateItem();
          });
          await TICKS(15);
        },
      },
      {
        name: 'lava-at-feet',
        // Only the feet cell: which lava states the neighbours carry is flow scheduling
        // (`fluid_diff`/`bucket` compare the flow set in a wide box; this step is about the
        // pour and the burn).
        box: [0, 200, 0, 0, 202, 0],
        setup: async ({ rc, bot, observer }) => {
          // EVERY fluid cell at the play height goes, not just the poured source: water the
          // previous step spread to neighbours would otherwise meet the lava inside the window
          // and its `block.lava.extinguish` + obsidian/cobblestone `block_change` read as
          // divergent fluid scheduling (the control's lava-at-feet extra sound flake).
          // The subject is extinguished and healed first: a still-burning victim brings
          // `on_fire` damage events and hurt sounds into the window on top of the lava's.
          await rc.cmds([
            'setblock 0 200 0 minecraft:stone',
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
            'setblock 0 201 0 minecraft:water',
            'clear ' + observer.username,
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:lava_bucket',
            'effect clear ' + bot.username,
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
          ]);
          await sleep(600);
          await rc.cmds([
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:water',
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:lava',
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
          ]);
          if (!(await awaitData(rc, bot.username, 'Fire', (v) => v <= 0, 3000))) {
            console.log('   note: the subject is still burning at the lava step — comparing what arrives');
          }
          if (!(await awaitInventoryItem(observer, 'lava_bucket'))) throw new Error('no lava_bucket in the observer inventory after /give');
          await equipNamed(observer, 'lava_bucket');
          await TICKS(4);
        },
        run: async ({ observer, rc, bot }) => {
          await orNote('observer looks at the feet cell', () => observer.lookAt(new Vec3(0.5, 200.5, 0.5), true));
          await orNote('empty the lava bucket onto the subject feet', async () => {
            await observer.placeBlock(observer.blockAt(new Vec3(0, 200, 0)), new Vec3(0, 1, 0)).catch(() => {});
            observer.activateItem();
            await TICKS(12);
            observer.deactivateItem();
          });
          await TICKS(22);
          // Lava hurts 4.0 per landed `lavaHurt` and a dead victim's respawn traffic is not
          // the step: the invisible heal keeps the burn on both sides (see the flint step).
          await rc.cmd('effect give ' + bot.username + ' minecraft:instant_health 1 100 true');
          await TICKS(23);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmds([
        'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:water',
        'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:lava',
        'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
      ]);
    },
  },

  'uhc-web-mlg': {
    label: 'uhc-web-mlg: walking into a cobweb (movement, no fall damage), a 30-block fall into water (no fall damage, bucket refill)',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    focus: new Set(['sync_entity_position', 'damage_event', 'sound_effect', 'entity_sound_effect', 'set_slot', 'entity_velocity']),
    steps: [
      {
        name: 'walk-into-cobweb',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'gamemode survival ' + bot.username,
            'setblock 2 201 0 minecraft:cobweb',
            'setblock 2 202 0 minecraft:air',
            'tp ' + bot.username + ' -1.5 201 0.5 0 0',
          ]);
          await sleep(500);
          await orNote('face the cobweb', () => bot.lookAt(new Vec3(5.5, 201.9, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          bot.setControlState('forward', true);
          await TICKS(40);
          bot.setControlState('forward', false);
          await TICKS(10);
        },
      },
      {
        name: 'fall-30-into-water',
        // A 3x3 water pool on the platform: the subject lands in it, and the fall distance resets
        // (`Entity.updateFluidInteraction` → `resetFallDistance`), so the 30-block drop does no damage.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'fill -1 201 -1 1 201 1 minecraft:water',
            'effect clear ' + bot.username,
            'setblock 2 201 0 minecraft:air',
            'tp ' + bot.username + ' 0.5 231 0.5 0 0',
          ]);
          await sleep(600);
        },
        run: async () => {
          await TICKS(90);
        },
      },
      {
        name: 'refill-bucket',
        setup: async ({ rc, bot }) => {
          await rc.cmd('give ' + bot.username + ' minecraft:bucket 1');
          await sleep(500);
          if (!(await awaitInventoryItem(bot, 'bucket'))) throw new Error('no bucket in the inventory after /give');
          await equipNamed(bot, 'bucket');
          await orNote('look at the water', () => bot.lookAt(new Vec3(1.5, 201.5, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          // `BucketItem.use` raycasts fluid sources from the look direction and fills the bucket from the source.
          await orNote('fill the bucket', () => bot.activateItem());
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('fill -1 201 -1 1 201 1 minecraft:air');
    },
  },

  // UHC fight moves the gate did not cover (2026-11-24, `wt/pdiffuhc8`). Report-only: not in `GATE_BLOCKING_SCENARIOS`
  // until two consecutive gate passes (`tools/bots/PACKET-DIFF.md`).
  'uhc-lava-bucket': {
    label: 'uhc-lava-bucket: an actor pours lava at the subject feet (block change, lava and fire on the subject, bucket swap to an empty one)',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    focus: new Set(['block_change', 'damage_event', 'set_player_inventory', 'set_slot', 'window_items', 'entity_status', 'world_event']),
    steps: [
      {
        name: 'pour-lava-at-feet',
        box: [0, 200, 0, 0, 202, 0],
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:lava',
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:water',
            'setblock 0 200 0 minecraft:stone',
            'setblock 0 201 0 minecraft:air',
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:lava_bucket',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'lava_bucket'))) throw new Error('no lava_bucket in the observer inventory after /give');
          await equipNamed(observer, 'lava_bucket');
          await orNote('actor faces the feet cell', () => observer.lookAt(new Vec3(0.5, 200.5, 0.5), true));
          await TICKS(4);
        },
        run: async ({ observer, rc, bot }) => {
          // `BucketItem.emptyContents` puts the lava in the feet cell (`BucketItem`, `BUCKET_EMPTY_LAVA`), the
          // subject is set on fire and takes `lavaHurt`; the bucket then becomes an empty one (`getEmptySuccessItem`).
          await orNote('empty the lava bucket onto the subject feet', async () => {
            await observer.placeBlock(observer.blockAt(new Vec3(0, 200, 0)), new Vec3(0, 1, 0)).catch(() => {});
            observer.activateItem();
            await TICKS(12);
            observer.deactivateItem();
          });
          await TICKS(20);
          await rc.cmd('effect give ' + bot.username + ' minecraft:instant_health 1 100 true');
          await TICKS(20);
        },
      },
    ],
  },

  // A flint and steel lights the block under the subject (`FlintAndSteelItem`): fire in the feet cell, the
  // lighter's use sound, and one point of durability per use (`hurtAndBreak`, sent as the actor's slot). Netherrack
  // carries the fire (infiniburn), so the subject burns for the whole window instead of one tick.
  'uhc-flint-steel': {
    label: 'uhc-flint-steel: an actor lights the block under the subject (fire, burning damage, lighter sound, durability), then lights it again',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    // Every `block_change` of each step is compared. The fire's age updates on random ticks are written with flags 260
    // (`FireBlock`, `UPDATE_NONE`, `Block`), which send no client packet, so only placements show up.
    // Five full-comparison runs of ours and of the oracle agree on the record count (see PACKET-DIFF.md).
    focus: new Set(['block_change', 'damage_event', 'sound_effect', 'entity_sound_effect', 'set_slot', 'entity_status', 'world_event']),
    steps: [
      {
        name: 'flint-lights-feet',
        box: [0, 200, 0, 0, 202, 0],
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
            'setblock 0 200 0 minecraft:netherrack',
            'setblock 0 201 0 minecraft:air',
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:flint_and_steel',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'flint_and_steel'))) throw new Error('no flint_and_steel in the observer inventory after /give');
          await equipNamed(observer, 'flint_and_steel');
          await orNote('actor faces the block', () => observer.lookAt(new Vec3(0.5, 200.5, 0.5), true));
          await TICKS(4);
        },
        run: async ({ observer }) => {
          await orNote('flint and steel on the top face of the block', () => observer.activateBlock(observer.blockAt(new Vec3(0, 200, 0)), new Vec3(0, 1, 0)));
          await TICKS(60);
        },
      },
      {
        name: 'relight-after-burnout',
        // The first fire and the subject's burning are cleared in setup, outside the window: the second light must be
        // the only fire the window sees, and the subject must not die inside it (the heal is outside the window too).
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire',
            'setblock 0 201 0 minecraft:air',
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
          ]);
          await sleep(500);
          await orNote('actor faces the block', () => observer.lookAt(new Vec3(0.5, 200.5, 0.5), true));
          await TICKS(4);
        },
        run: async ({ observer, rc, bot }) => {
          await orNote('flint and steel again', () => observer.activateBlock(observer.blockAt(new Vec3(0, 200, 0)), new Vec3(0, 1, 0)));
          await TICKS(40);
          await rc.cmd('effect give ' + bot.username + ' minecraft:instant_health 1 100 true');
          await TICKS(10);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('fill -15 201 -15 15 202 15 minecraft:air replace minecraft:fire');
    },
  },

  // A golden apple eaten while an actor hits the subject (`PACKET-DIFF.md`, UHC PvP). Vanilla does not stop eating on damage:
  // `LivingEntity.hurtServer` (`LivingEntity`) never calls `stopUsingItem`; only a death does (`:1470`) and a
  // shield block (`blockUsingItem`). The apple's effects and the slot shrink therefore land on both sides after the hit.
  'uhc-gapple-hit': {
    label: 'uhc-gapple-hit: the subject eats a golden apple while an actor hits it (the eat completes, hurt, knockback, regeneration, slot)',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    lastOnly: new Set(['update_health']),
    focus: new Set(['entity_effect', 'remove_entity_effect', 'update_health', 'set_slot', 'entity_status', 'damage_event',
      'world_particles', 'world_event', 'sound_effect', 'entity_sound_effect', 'entity_velocity']),
    steps: [
      {
        name: 'hit-while-eating',
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            // 14 hp: regeneration has something to restore, as in `uhc-gapple`.
            'damage ' + bot.username + ' 6 minecraft:generic',
            'give ' + bot.username + ' minecraft:golden_apple 2',
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:diamond_sword',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(bot, 'golden_apple'))) throw new Error('no golden_apple in the subject inventory after /give');
          if (!(await awaitInventoryItem(observer, 'diamond_sword'))) throw new Error('no diamond_sword in the observer inventory after /give');
          await equipNamed(bot, 'golden_apple');
          await equipNamed(observer, 'diamond_sword');
          await orNote('subject faces the actor', () => bot.lookAt(new Vec3(2.5, 201.5, 0.5), true));
          await orNote('actor faces the subject', () => observer.lookAt(new Vec3(0.5, 201.5, 0.5), true));
          await TICKS(10);
        },
        run: async ({ bot, observer }) => {
          const target = Object.values(observer.entities).find((e) => e.username === bot.username);
          if (!target) throw new Error('the observer does not see the subject entity');
          await orNote('subject starts eating', () => bot.activateItem());
          await TICKS(8);
          await orNote('actor hits the eating subject', () => observer.attack(target));
          // The eat is 32 ticks (`GoldenAppleItem`, `FoodProperties`): the window outlasts it, then the use is released (a no-op
          // once the apple is finished).
          await TICKS(45);
          await orNote('release the use (no-op if finished)', () => bot.deactivateItem());
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('effect clear @a');
    },
  },

  // A water bucket placed under the falling subject (`BucketItem`): the subject falls 15 blocks onto the
  // platform, lands in the water and takes no fall damage (`resetFallDistance` on entering a fluid, `Entity`),
  // and the bucket empties. The refill then takes the water back from the pool it made.
  'uhc-bucket-clutch': {
    label: 'uhc-bucket-clutch: a water bucket placed under the falling subject (no fall damage, the bucket empties), then refilled from the water',
    shapeOnly: true,
    focus: new Set(['damage_event', 'set_player_inventory', 'set_slot', 'window_items', 'entity_status', 'block_change']),
    steps: [
      {
        name: 'clutch-into-water',
        box: [0, 200, 0, 0, 202, 0],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'gamemode survival ' + bot.username,
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
            'fill -15 201 -15 15 202 15 minecraft:air replace minecraft:water',
            'setblock 0 201 0 minecraft:air',
            'item replace entity ' + bot.username + ' hotbar.0 with minecraft:water_bucket',
            'tp ' + bot.username + ' 0.5 216 0.5 0 90',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(bot, 'water_bucket'))) throw new Error('no water_bucket in the subject inventory after /give');
          await equipNamed(bot, 'water_bucket');
          await orNote('look straight down', () => bot.lookAt(new Vec3(0.5, 150, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          // The bucket's raycast reaches 4.5 blocks from the eye (`BucketItem.use`): empty it while the feet are within
          // 3.4 blocks of the platform top (y 201), so the feet cell (0,201,0) takes the water and the eye reaches the stone.
          const until = Date.now() + 8000;
          while (Date.now() < until && bot.entity.position.y > 203.4) await sleep(10);
          if (bot.entity.position.y > 203.4) console.log('   note: the subject never came within reach of the platform');
          await orNote('look straight down at the platform', () => bot.lookAt(new Vec3(0.5, 150, 0.5), true));
          await orNote('clutch: empty the water bucket under the subject', () => bot.activateItem());
          await TICKS(40);
        },
      },
      {
        name: 'refill-from-the-water',
        setup: async ({ bot }) => {
          if (!(await awaitInventoryItem(bot, 'bucket'))) throw new Error('no empty bucket in the subject inventory after the clutch');
          await equipNamed(bot, 'bucket');
          await orNote('look at the water', () => bot.lookAt(new Vec3(0.5, 201.5, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          await orNote('fill the bucket from the water', () => bot.activateItem());
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('fill -15 201 -15 15 202 15 minecraft:air replace minecraft:water');
    },
  },

  // A cobweb at the subject's feet (`WebBlock.entityInside` → `makeStuckInBlock`, `WebBlock`, `Entity`).
  // An actor hits the stuck subject: the knockback is applied inside the web (`LivingEntity.knockback`, `:1647-1666`), the
  // web's slowdown keeps the subject in place, then the subject walks out of the web.
  'uhc-cobweb-escape': {
    label: 'uhc-cobweb-escape: an actor hits the subject stuck in a cobweb (knockback and hurt inside the web), then the subject walks out',
    shapeOnly: true,
    observer: true,
    selfCompare: true,
    focus: new Set(['entity_velocity', 'damage_event', 'entity_status', 'sound_effect', 'entity_sound_effect']),
    steps: [
      {
        name: 'hit-stuck-in-web',
        setup: async ({ rc, bot, observer }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'effect clear ' + observer.username,
            'clear ' + bot.username,
            'clear ' + observer.username,
            'gamemode survival ' + bot.username,
            'gamemode survival ' + observer.username,
            'effect give ' + bot.username + ' minecraft:instant_health 1 100 true',
            'setblock 0 201 0 minecraft:cobweb',
            'setblock 0 202 0 minecraft:air',
            'item replace entity ' + observer.username + ' hotbar.0 with minecraft:diamond_sword',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
            'tp ' + observer.username + ' 2.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitInventoryItem(observer, 'diamond_sword'))) throw new Error('no diamond_sword in the observer inventory after /give');
          await equipNamed(observer, 'diamond_sword');
          await orNote('actor faces the subject', () => observer.lookAt(new Vec3(0.5, 201.9, 0.5), true));
          await TICKS(20);
        },
        run: async ({ bot, observer }) => {
          const target = Object.values(observer.entities).find((e) => e.username === bot.username);
          if (!target) throw new Error('the observer does not see the subject entity');
          await orNote('actor hits the stuck subject', () => observer.attack(target));
          await TICKS(20);
        },
      },
      {
        name: 'walk-out-of-the-web',
        setup: async ({ rc, bot }) => {
          await rc.cmd('effect give ' + bot.username + ' minecraft:instant_health 1 100 true');
          await sleep(300);
          // Yaw pi/2 faces west (-x), the way the knockback pushed the subject: walking forward leaves the web cell.
          await orNote('face west', () => bot.look(Math.PI / 2, 0, true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          bot.setControlState('forward', true);
          await TICKS(30);
          bot.setControlState('forward', false);
          await TICKS(10);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('setblock 0 201 0 minecraft:air');
    },
  },

  // A zombie killed beside the subject (`LivingEntity`: XP needs `mob_drops`; `entity_drops` stays off so the
  // only spawns are orbs). Orbs merge and fly to the nearest player within 8 blocks (`ExperienceOrb`), and a touch
  // takes them (`:280-287`: `take`, then `giveExperiencePoints`), which sends the experience to the subject.
  'uhc-xp-pickup': {
    label: 'uhc-xp-pickup: a zombie killed beside the subject; its orbs are taken by the subject (take_item_entity per orb, experience total)',
    // Not `shapeOnly` (it collapses every number, so a count of pickups would compare equal to any other count). `collect` is
    // a LIST: one record per orb unit taken (`ExperienceOrb.playerTouch` takes one unit per touch, `:282-294`), so three orbs
    // give three records on both sides. `experience` is `lastOnly`: the running totals depend on which orb value the bot touched
    // first (1, 1, 3 here, in either order), and only the final total (the zombie's 5 XP) is the contract.
    lastOnly: new Set(['experience']),
    // The wire names: `collect` is ClientboundTakeItemEntityPacket and `experience` is ClientboundSetExperiencePacket
    // (minecraft-data 26.3 `packet_collect`, `packet_experience`). `take_item_entity`/`set_experience` never match a packet.
    // Only the pickup packets are compared: the orb spawn ids, the entity_status alias and the attack swings' sounds depend on
    // which entities each session saw first and on how many swings the attack loop took, so they are not the contract.
    focus: new Set(['collect', 'experience']),
    steps: [
      {
        name: 'kill-beside-subject',
        setup: async ({ rc, bot }) => {
          await dropsOn(rc);
          await rc.cmd('gamerule entity_drops false');
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'xp set ' + bot.username + ' 0 levels',
            'xp add ' + bot.username + ' -1000000 points',
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'item replace entity ' + bot.username + ' weapon.mainhand with minecraft:diamond_sword',
            'summon minecraft:zombie 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b,DeathLootTable:"minecraft:empty"}',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          if (!(await awaitInventoryItem(bot, 'diamond_sword'))) throw new Error('no diamond_sword in the inventory after /give');
          await equipNamed(bot, 'diamond_sword');
          await orNote('lookAt zombie', () => bot.lookAt(new Vec3(1.5, 201.4, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot, rc }) => {
          // One swing per full sword cooldown (13 ticks at 1.6 attacks/s): a swing inside the cooldown does a fraction of the
          // damage, so a 4-tick cadence left the zombie alive after its 20 tries in some runs.
          let dead = false;
          for (let i = 0; i < 8 && !dead; i++) {
            const t = nearestNamed(bot, 'zombie');
            if (t) await orNote('attack', () => bot.attack(t));
            await TICKS(13);
            dead = await serverDead(rc, '@e[type=minecraft:zombie,limit=1]');
          }
          // No kill, no orbs: the step would compare nothing and pass vacuously, so it fails instead.
          if (!dead) throw new Error('the zombie never died to the sword: no orbs to compare');
          // The orbs spawn where the zombie fell and fly to the nearest player (`ExperienceOrb.followNearbyPlayer`,
          // `ExperienceOrb`). The subject takes them from its pickup box (`Player.aiStep`, `Player`,
          // `ExperienceOrb.playerTouch`, `ExperienceOrb`); the walk onto the kill spot keeps the window on them.
          await orNote('walk onto the kill spot', () => bot.lookAt(new Vec3(1.5, 201.9, 0.5), true));
          bot.setControlState('forward', true);
          await TICKS(25);
          bot.setControlState('forward', false);
          await TICKS(60);
        },
      },
    ],
    teardown: dropsOff,
  },

  // UHC mobs (2026-11-23, `wt/pdiffmobs`): the early-game mobs a UHC player meets at night, one per scenario, AI on (the
  // AI is what is under test), against one survival bot. Watched metadata keys, from the 26.3 tree: Entity 0-7, LivingEntity
  // 8-14 (9 = DATA_HEALTH_ID), Mob 15, then the subclass's own: Creeper DATA_SWELL_DIR 16, Spider DATA_FLAGS_ID 16 (bit 0 =
  // climbing), Witch DATA_USING_ITEM 16, Enderman DATA_CREEPY 17 and DATA_STARED_AT 18. Metadata is a set of watched values.
  'uhc-creeper': {
    label: 'uhc-creeper: approaches, swells (DATA_SWELL_DIR), explodes beside the bot (fuse, damage, knockback, block damage); melee kill drops',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'entity_metadata', 'sound_effect', 'entity_sound_effect', 'damage_event', 'entity_velocity',
      'explosion', 'world_particles', 'world_event', 'entity_status', 'update_health']),
    // The blast's destroyed cells are random (`Explosion.explode` rolls a ray length per cell), so `block_change` is
    // not compared cell by cell: the `explosion` packet (its `blockCount` and block particles) carries the block damage.
    // `entity_destroy` is chunk churn on a long-lived oracle world (17 unrelated ids measured), as in `uhc-pearl`.
    skip: new Set(['entity_destroy']),
    metadataWatch: new Set([9, 16, 17, 18]),
    skipSelfMetadata: true,
    // A passive mob that loads into the long-lived oracle world's view inside the window (a chicken: its variant is metadata
    // key 18, the creeper's `DATA_IS_IGNITED`) is world residue, not the creeper: the metadata is the creeper's own.
    metadataOfSubject: true,
    spawnTypes: new Set(['creeper', 'item'].map((n) => mcData.entitiesByName[n].id)),
    dropAnchor: { itemType: ENTITY_ITEM_263, x: 1.5, y: 201, z: 0.5 },
    steps: [
      {
        name: 'approach-fuse-explode',
        // The blast (radius 3 around the creeper at x 4.5) and the bot's own cell; every other cell is churn.
        box: [-3, 199, -4, 8, 203, 5],
        setup: async ({ rc, bot }) => uhcMobSetup(rc, bot),
        run: async ({ bot, rc, subject }) => {
          await rc.cmd('summon minecraft:creeper 4.5 201 0.5');
          if (!(await awaitMob(bot, 'creeper'))) console.log('   note: the creeper never reached the client');
          const c = nearestNamed(bot, 'creeper', 20);
          if (c) subject.eid = c.id;
          await TICKS(120);
        },
      },
      {
        name: 'melee-kill-drops',
        setup: async ({ rc, bot }) => {
          await uhcMobSetup(rc, bot);
          // The first step's creeper is killed here; wait for its destroy so `meleeSetup`'s awaitMob cannot return on it.
          if (!(await awaitGone(bot, 'creeper'))) console.log('   note: the first creeper is still in the client table');
          await dropsOn(rc);
          await meleeSetup(bot, rc, 'creeper');
        },
        run: async ({ bot, rc, subject }) => {
          const c = nearestNamed(bot, 'creeper', 6);
          if (c) subject.eid = c.id;
          await meleeKill(bot, rc, 'creeper');
          await TICKS(30);
        },
      },
    ],
    teardown: dropsOff,
  },

  'uhc-skeleton': {
    label: 'uhc-skeleton: shoots the bot from 10 blocks (arrow spawn, velocity, hit damage), then moves (strafe or retreat)',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'entity_velocity', 'damage_event', 'entity_status', 'sound_effect', 'entity_sound_effect',
      'update_health', 'entity_move_look', 'rel_entity_move', 'sync_entity_position', 'entity_teleport']),
    // Movement packets are compared as a set: how many a 10-second window catches is timing (the strafe is random), and the
    // arrows' `entity_velocity` samples are their flight, which `setCompared` reads as pushes (see `entity_velocity`).
    setCompared: new Set(['entity_velocity', 'entity_move_look', 'rel_entity_move', 'sync_entity_position', 'entity_teleport']),
    // Arrows leave the world on their own schedule (4 `entity_destroy` ids on the oracle, 1 on ours in one control run).
    skip: new Set(['entity_destroy']),
    spawnTypes: new Set(['skeleton', 'arrow'].map((n) => mcData.entitiesByName[n].id)),
    steps: [
      {
        name: 'shoot-the-bot',
        setup: async ({ rc, bot }) => uhcMobSetup(rc, bot),
        run: async ({ bot, rc }) => {
          await rc.cmd('summon minecraft:skeleton 10.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'skeleton'))) console.log('   note: the skeleton never reached the client');
          await TICKS(200);
        },
      },
      {
        // The skeleton is the subject here: its own movement, addressed to it alone.
        name: 'move-after-shots',
        run: async ({ bot, subject }) => {
          const sk = nearestNamed(bot, 'skeleton', 20);
          if (sk) subject.eid = sk.id;
          await TICKS(120);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=!player]');
    },
  },

  'uhc-spider': {
    label: 'uhc-spider: leaps at the bot (LeapAtTargetGoal velocity, bite), climbs a 2-high wall (climbing flag, DATA_FLAGS_ID)',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'entity_metadata', 'entity_velocity', 'damage_event', 'entity_status', 'sound_effect',
      'entity_sound_effect', 'update_health', 'entity_destroy']),
    // `entity_destroy` is chunk churn on the long-lived oracle (the previous spider, the killed mob's neighbours), as in
    // `uhc-creeper` and `uhc-pearl`: counted in the control, not compared.
    skip: new Set(['entity_destroy']),
    skipSelfMetadata: true,
    metadataWatch: new Set([9, 16]),
    spawnTypes: new Set([mcData.entitiesByName.spider.id]),
    steps: [
      {
        name: 'leap-at-bot',
        setup: async ({ rc, bot }) => uhcMobSetup(rc, bot),
        run: async ({ bot, rc }) => {
          await rc.cmd('summon minecraft:spider 3.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'spider'))) console.log('   note: the spider never reached the client');
          await TICKS(120);
        },
      },
      {
        name: 'climb-wall',
        setup: async ({ rc, bot }) => {
          await uhcMobSetup(rc, bot);
          await rc.cmds(['tp ' + bot.username + ' 12.5 201 0.5 0 0']);
          await sleep(300);
          // The first step's spider is killed by `uhcMobSetup`: wait for its destroy before the next spider is awaited.
          if (!(await awaitGone(bot, 'spider'))) console.log('   note: the first spider is still in the client table');
        },
        run: async ({ bot, rc, subject }) => {
          // The wall is raised once the spider is walking at the bot. A spider only targets what it can see
          // (`NearestAttackableTargetGoal`, mustSee), so a wall that is already up keeps it from ever targeting the bot.
          await rc.cmd('summon minecraft:spider 0.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'spider'))) console.log('   note: the spider never reached the client');
          const sp = nearestNamed(bot, 'spider', 20);
          if (sp) subject.eid = sp.id;
          let moved = false;
          for (let i = 0; i < 100 && !moved; i++) {
            await TICKS(1);
            const s = nearestNamed(bot, 'spider', 20);
            moved = !!s && s.position.x >= 1.0;
          }
          if (!moved) console.log('   note: the spider never walked toward the bot before the wall went up');
          // A stone wall two blocks high across the whole platform (x = 3): the spider reaches the bot only by climbing.
          await rc.cmd('fill 3 201 -15 3 202 15 minecraft:stone');
          await TICKS(160);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=!player]');
      await rc.cmd('fill 3 201 -15 3 202 15 minecraft:air');
    },
  },

  'uhc-witch': {
    label: 'uhc-witch: throws harming and slowness splash at the bot; drinks healing when hurt (DATA_USING_ITEM, health)',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'entity_metadata', 'entity_effect', 'remove_entity_effect', 'update_health', 'damage_event',
      'entity_velocity', 'sound_effect', 'entity_sound_effect', 'world_particles', 'world_event']),
    // Thrown potions and arrows leave the world on their own schedule; how many health and effect packets a window catches is timing.
    skip: new Set(['entity_destroy']),
    // Splash potions are thrown on the witch's own schedule: `spawn_entity` is compared as a set, so one throw more or less
    // in the window is not a divergence.
    setCompared: new Set(['update_health', 'entity_effect', 'spawn_entity']),
    skipSelfMetadata: true,
    metadataWatch: new Set([9, 16]),
    spawnTypes: new Set(['witch', 'splash_potion'].map((n) => mcData.entitiesByName[n].id)),
    steps: [
      {
        name: 'splash-at-bot',
        setup: async ({ rc, bot }) => uhcMobSetup(rc, bot),
        run: async ({ bot, rc }) => {
          await rc.cmd('summon minecraft:witch 6.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'witch'))) console.log('   note: the witch never reached the client');
          await TICKS(200);
        },
      },
      {
        // Hurt by the server (16 of its 26 hp), so the drink roll (`Witch`, 5 % a tick below full health) fires.
        name: 'drink-when-hurt',
        setup: async ({ rc, bot }) => {
          await uhcMobSetup(rc, bot);
          // The first step's witch is killed here: wait for its destroy so the awaitMob in `run` cannot return on it.
          if (!(await awaitGone(bot, 'witch'))) console.log('   note: the first witch is still in the client table');
        },
        run: async ({ bot, rc, subject }) => {
          await rc.cmd('summon minecraft:witch 6.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'witch'))) console.log('   note: the witch never reached the client');
          const w = nearestNamed(bot, 'witch', 20);
          if (w) subject.eid = w.id;
          await rc.cmd('damage @e[type=minecraft:witch,limit=1] 16 minecraft:generic');
          await TICKS(160);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=!player]');
    },
  },

  'uhc-enderman': {
    label: 'uhc-enderman: the bot looks at it (stare aggro, creepy and stared-at flags), an arrow hit teleports it (teleport sound)',
    shapeOnly: true,
    focus: new Set(['spawn_entity', 'entity_metadata', 'sound_effect', 'entity_sound_effect', 'entity_status', 'world_particles', 'world_event', 'entity_velocity']),
    // Once aggro'd the enderman walks to the bot and hits it: the bot's damage is then random arrival, not the mob's
    // behaviour under test (one control run had it on one side only), so it is not compared.
    skip: new Set(['entity_destroy', 'damage_event', 'update_health']),
    // The walk and the teleports are random, so their packet counts are timing: compared as sets.
    setCompared: new Set(['entity_status', 'entity_velocity', 'world_event']),
    // `mob_griefing` is off for both steps (set after `uhcMobSetup`, restored in teardown). `EndermanTakeBlockGoal.canUse` and
    // `EndermanLeaveBlockGoal.canUse` both return false without it (`Enderman`, `:458-466`; the take goal is at
    // `:604-612`). The take goal picks any `#enderman_holdable` block in a 4x3x4 box around the enderman, and every teleport
    // (the daylight one at `:248-258`, the stare one at `:580`, the hurt one at `:387`, `repeatedlyTryToTeleport` at `:313`)
    // lands at a random spot up to 32 blocks away, where natural dirt or grass can be in reach. The room is stone and air, so only
    // such a teleport can make the carry state (key 16) appear: it did on one side only in promote run 5. The rule is still
    // checked: with the gamerule off, a carry on either side is a DIFF. The stare and teleport timing is not pinned here.
    metadataWatch: new Set([16, 17, 18]),
    spawnTypes: new Set(['enderman', 'arrow'].map((n) => mcData.entitiesByName[n].id)),
    steps: [
      {
        name: 'stare-aggro',
        setup: async ({ rc, bot }) => {
          await uhcMobSetup(rc, bot);
          await rc.cmd('gamerule mob_griefing false');
          await enderPen(rc);
        },
        run: async ({ bot, rc, subject }) => {
          await rc.cmd('summon minecraft:enderman 5.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'enderman'))) console.log('   note: the enderman never reached the client');
          const e = nearestNamed(bot, 'enderman', 20);
          if (e) subject.eid = e.id;
          await orNote('look at its eyes', () => bot.lookAt(new Vec3(5.5, 201 + 2.55, 0.5), true));
          await TICKS(120);
        },
      },
      {
        name: 'arrow-teleport',
        setup: async ({ rc, bot }) => {
          await uhcMobSetup(rc, bot);
          await rc.cmd('gamerule mob_griefing false');
          await enderPen(rc);
          // The stare step's enderman is killed by `uhcMobSetup`: wait for its destroy before this one is summoned.
          if (!(await awaitGone(bot, 'enderman'))) console.log('   note: the first enderman is still in the client table');
          await rc.cmds(['give ' + bot.username + ' minecraft:bow 1', 'give ' + bot.username + ' minecraft:arrow 8']);
          if (!(await awaitInventoryItem(bot, 'bow'))) throw new Error('no bow in the inventory after /give');
          await rc.cmd('summon minecraft:enderman 5.5 201 0.5 {PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'enderman'))) console.log('   note: the enderman never reached the client');
          await TICKS(10);
        },
        run: async ({ bot }) => {
          const bow = bot.inventory.items().find((i) => i.name === 'bow');
          if (!bow) {
            console.log('   note: no bow in the inventory, comparing what arrived');
            return;
          }
          await orNote('equip bow', () => bot.equip(bow, 'hand'));
          await TICKS(4);
          await orNote('aim at its eyes', () => bot.lookAt(new Vec3(5.5, 201 + 2.55, 0.5), true));
          await orNote('draw and release', async () => {
            bot.activateItem();
            await TICKS(20);
            bot.deactivateItem();
          });
          await TICKS(60);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=!player]');
      await rc.cmd('gamerule mob_griefing true');
      await rc.cmd('fill -6 201 -6 8 215 6 minecraft:air');
    },
  },

  // Potion impact level events (`AbstractThrownPotion.onHit`,
  // `AbstractThrownPotion`): the impact sends particle event 2007 +
  // the instant break sound 1054 when the registered potion has an instant
  // effect, and 2002 + 1053 otherwise. The particle event's data is
  // `PotionContents.getColor()` (`PotionContents`): `custom_color`,
  // else the visible effects' weighted colour, else the water default
  // -13083194. The sound's data is 0. The experience bottle sends 2002 with the
  // water colour and 1053 (`ThrownExperienceBottle`).
  //
  // `location` is in `VOLATILE_FIELDS` (dropped), so what each step compares is
  // the SET of `{effectId, data, global}` records: the ids name the arm and the
  // data is the colour (`exact` comparison — no shapeOnly here, because the
  // numbers ARE the contract).
  potionevents: {
    label: 'potionevents: thrown-potion impact events (2007+1054 instant, 2002+1053 otherwise, colour data)',
    focus: new Set(['world_event']),
    setCompared: new Set(['world_event']),
    steps: [
      {
        name: 'throw-healing',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:healing"}] 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await throwAtFeet(bot, 'splash_potion');
        },
      },
      {
        name: 'throw-swiftness',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:swiftness"}] 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await throwAtFeet(bot, 'splash_potion');
        },
      },
      {
        name: 'throw-water',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:water"}] 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await throwAtFeet(bot, 'splash_potion');
        },
      },
      {
        name: 'throw-custom-color',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:swiftness",custom_color:1193046}] 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await throwAtFeet(bot, 'splash_potion');
        },
      },
      {
        name: 'throw-experience-bottle',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'kill @e[type=experience_orb]',
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:experience_bottle 1',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await throwAtFeet(bot, 'experience_bottle');
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=experience_orb]');
    },
  },

  // XP: kill a mob and collect the orb.
  //
  // The mob's death (`LivingEntity.die` → `dropExperience`) spawns an
  // experience orb (`spawn_entity` with `minecraft:experience_orb`), the pickup
  // is `collect` (`ClientboundTakeItemEntityPacket`) and `experience` (`ClientboundSetExperiencePacket`:
  // progress/level/total), and `entity_status` carries the death animation.
  xp: {
    label: 'xp: kill a mob, orb spawn, pickup, experience',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    // The XP running totals depend on which orb value the bot touched first, so only the final total is the contract
    // (`experience` is `lastOnly`, as in `uhc-xp-pickup`); the orb's spawn/velocity are one record each.
    lastOnly: new Set(['experience']),
    firstOnly: new Set(['entity_velocity', 'spawn_entity', 'update_health']),
    focus: new Set(['spawn_entity', 'collect', 'experience', 'entity_status', 'update_health', 'entity_velocity']),
    steps: [
      {
        name: 'kill-a-chicken',
        // A chicken dies to one hit and drops a small orb, so the window does
        // not have to wait out a fight.
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'kill @e[type=experience_orb]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'xp set ' + bot.username + ' 0 points',
            'summon minecraft:chicken 1.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'gamemode survival ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'chicken'))) console.log('   note: the chicken never reached the client');
          await orNote('lookAt chicken', () => bot.lookAt(new Vec3(1.5, 201.3, 0.5), true));
          await TICKS(6);
        },
        run: async ({ bot, rc }) => {
          const hit = await attackUntilDamaged(bot, rc, '@e[type=minecraft:chicken,limit=1]', () => nearestNamed(bot, 'chicken'));
          if (!hit) console.log('   note: the chicken never took damage — comparing what arrived');
          // The death animation, the orb spawn and the walk-in pickup.
          await TICKS(30);
          await orNote('step onto the orb', () => {
            bot.setControlState('forward', true);
            return sleep(1500).then(() => bot.setControlState('forward', false));
          });
          await TICKS(30);
        },
      },
    ],
  },

  // Chest: open, move a stack, close.
  //
  // Opening is `ClientboundOpenScreenPacket` + `ClientboundContainerSetContent`
  // (`window_items`), the lid is the block event (`block_action`, nms
  // `block_event`), moving a stack is `set_slot` on both the chest window and
  // the player inventory, and closing restores the inventory window.
  chest: {
    label: 'chest: open, move a stack, close (open_window, content, set_slot, lid)',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    focus: new Set([
      'open_window',
      'window_items',
      'set_slot',
      'set_cursor_item',
      'block_action',
      'close_window',
    ]),
    // The container content and the slot deltas are state, compared as lists;
    // the lid is one block event and the window open is one packet.
    firstOnly: new Set(['block_action', 'open_window']),
    steps: [
      {
        name: 'open-and-move',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await chestAndWait(rc, '-2 201 0', [
            [0, 'minecraft:diamond', 5],
            [1, 'minecraft:iron_ingot', 12],
          ]);
          // `bot.blockAt` only answers for chunks the client has loaded, and a
          // block two metres away is not necessarily in the view yet: stand
          // right next to it and wait until the client knows the block.
          await rc.cmd('tp ' + bot.username + ' -0.9 201 0.5 90 0');
          for (let i = 0; i < 80; i++) {
            const b = bot.blockAt(new Vec3(-2, 201, 0));
            if (b && b.name === 'chest') break;
            await sleep(100);
          }
          await orNote('lookAt chest', () => bot.lookAt(new Vec3(-2.5, 201.5, 0.5), true));
          await TICKS(8);
        },
        run: async ({ bot }) => {
          const chest = bot.blockAt(new Vec3(-2, 201, 0));
          if (!chest) {
            console.log('   note: chest block not loaded — comparing what arrived');
            return;
          }
          await orNote('open the chest', async () => {
            try {
              await bot.openContainer(chest);
            } catch (_) {
              await bot.activateBlock(chest);
              await TICKS(4);
            }
          });
          await TICKS(12);
          // Chest slot 0 holds the diamonds; move them to the cursor, then into
          // the player's hotbar slot 0 (window slot 27 + 27 = 54 in a large
          // chest menu; mineflayer maps by index).
          await orNote('pick up the diamonds', () => bot.clickWindow(0, 0, 0));
          await TICKS(4);
          await orNote('place into the hotbar', () => bot.clickWindow(54, 0, 0));
          await TICKS(8);
          await orNote('close the chest', () => bot.closeWindow(bot.currentWindow));
          await TICKS(12);
        },
      },
    ],
  },

  // Furnace: smelting with fuel, i.e. the container property traffic.
  //
  // `AbstractFurnaceBlockEntity.sendUpdatePacket` sends
  // `ClientboundContainerSetDataPacket` for the cook progress and the remaining
  // burn time (`craft_progress_bar` in nmp) whenever they change, and the item
  // movement is `set_slot`. A furnace with fuel and a smeltable input starts
  // burning on the first tick and the two properties advance every tick, so the
  // window must be long enough for both to move.
  furnace: {
    label: 'furnace: smelt with fuel (container_set_data progress/fuel)',
    // Compare SHAPES (see shapeOf): counts and tick-dependent values move
    // between two runs against the same server; packet presence, enums and the
    // field layout are the contract.
    shapeOnly: true,
    // `craft_progress_bar` advances every tick, so its VALUE is timing; what the
    // client must agree on is that the property traffic exists and names the
    // same property ids. `set_slot` is state (the smelted output appeared).
    firstOnly: new Set(['craft_progress_bar', 'block_action', 'open_window']),
    focus: new Set(['craft_progress_bar', 'set_slot', 'window_items', 'open_window', 'block_action', 'close_window']),
    steps: [
      {
        name: 'smelt-iron',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          // container.0 = input, .1 = fuel, .2 = output.
          await furnaceAndWait(rc, '-2 201 0', [
            [0, 'minecraft:raw_iron', 3],
            [1, 'minecraft:coal', 2],
          ]);
          await rc.cmd('tp ' + bot.username + ' -0.9 201 0.5 90 0');
          // Wait for the CHUNK to be resident on the client, then for the block
          // to be the furnace we placed: `blockAt` answers `null` until the chunk
          // arrives, and the first `setblock` answer may still be in flight.
          for (let i = 0; i < 80; i++) {
            const b = bot.blockAt(new Vec3(-2, 201, 0));
            if (b && b.name === 'furnace') break;
            await sleep(100);
          }
          await orNote('lookAt furnace', () => bot.lookAt(new Vec3(-2.5, 201.5, 0.5), true));
          await TICKS(8);
        },
        run: async ({ bot }) => {
          const furnace = bot.blockAt(new Vec3(-2, 201, 0));
          if (!furnace) {
            console.log('   note: furnace block not loaded — comparing what arrived');
            return;
          }
          await orNote('open the furnace', async () => {
            try {
              await bot.openContainer(furnace);
            } catch (_) {
              // Fall back to the same right-click the real client sends.
              await bot.activateBlock(furnace);
              await TICKS(4);
            }
          });
          // Raw iron takes 200 ticks; the burn and cook properties both move
          // inside the first 40, which is what the diff needs.
          await TICKS(60);
          await orNote('close the furnace', () => bot.closeWindow(bot.currentWindow));
          await TICKS(10);
        },
      },
    ],
  },

  // P1 "time and weather over 60 s", and playtest row 8 (the day ran at 2x).
  //
  // A one-step diff cannot see this: both servers advance their clock every
  // tick, so a single delta matches while the RATE is doubled. The bug was
  // `SetTime` reporting `time_of_day + tick_count`
  // (`day_time_wire`, fixed on `wt/daycycle`, `3c7198f6`), which put two ticks
  // of advance into every tick of playback. Vanilla sends one tick per tick:
  // `ServerClockManager.ClockInstance.tick` adds `rate` (1.0) to `partialTick`
  // and floors it into `totalTicks` (`ServerClockManager`), and the
  // packet carries that `totalTicks` verbatim (`ClockNetworkState`),
  // resent every 20 ticks (`MinecraftServer`).
  //
  // So the measure is ticks advanced per WALL second, over 60 s, on the clock
  // the client's day/night actually reads.
  daycycle60: {
    label: 'daycycle60: clock ticks advanced per wall second over 60 s',
    focus: new Set(['update_time']),
    clock: true,
    steps: [
      {
        name: 'cycle-60s',
        // Vanilla's 20-tick resend carries an EMPTY clock map
        // (`MinecraftServer.forceGameTimeSynchronization` broadcasts
        // `ClientboundSetTimePacket(age, Map.of())`, `:1158-1163`); a clock entry
        // only rides a state CHANGE (`ServerClockManager.modifyClock`,
        // `:109-120`). So the rate cannot be read passively — the step drives one
        // sample per second with `/time add 0`, which is exactly what
        // `modifyClock` answers with the clock's current state, and reads
        // `totalTicks` from that.
        run: async ({ rc }) => {
          await rc.cmds(['gamerule advance_time true', 'time set 1000']);
          // Let the set's own broadcast and the client's first frames settle;
          // the samples must all come from the steady state.
          await sleep(1500);
          const until = Date.now() + 60_000;
          while (Date.now() < until) {
            await rc.cmd('time add 0');
            await sleep(1000);
          }
        },
      },
    ],
  },

  // --- P3 UHC-game scenarios (wt/scenarios3) ------------------------------
  //
  // `border`: the world border's packet family. `InitializeWorldBorderPacket`
  // carries the centre, the old and new diameter, the lerp speed (ms per block)
  // and the warning distances (`ClientboundInitializeBorderPacket`); an
  // in-progress lerp then streams `world_border_lerp_size` and terminates with a
  // `world_border_size` (`WorldBorder.lerpSizeBetween` /
  // `ClientboundSetBorderLerpSizePacket`). The DAMAGE side is
  // `WorldBorder.isWithinBounds` failing → `Player.tick`'s border hurt
  // (`ServerPlayer.tick`, `hurtServer(..., damageSources().outOfWorld(), 0.2F)`
  // per block past the edge), which reaches the client as `damage_event` +
  // `update_health`.
  border: {
    label: 'border: initialize, size lerp, warning, border damage',
    // The COUNT of border hurts depends on how many ticks the player spent
    // outside, which is wall time; the contract is that the damage happened, with
    // the `outside_border` source, and that the player was not snapped back in.
    // `update_health` is compared as the outcome booleans (`damaged`): how many
    // snapshot the tick loop gated out is wall time. `damage_event` is in
    // `focus` so a border hurt is VISIBLE in the report, but it is not the
    // comparison's subject: the world also carries natural mob damage (a zombie
    // hitting a bat) that both servers legitimately see different amounts of.
    // The hurt itself is proven by `update_health`'s `damaged`, and by the
    // testkit test that pins `outside_border` directly.
    healthSummary: true,
    ignore: new Set(['damage_event']),
    // The border is WORLD state: it persists in level.dat across restarts. Left at
    // 32 blocks on the shared oracle, it broke every later gate's `suite`
    // (furnace_diff, containers_diff: "oracle: chunk never loaded" at 300-400;
    // wave86c and wave86d, 2026-10-25). Restore vanilla's defaults
    // (`WorldBorder.Settings.DEFAULT`: centre 0 0, 59999968 wide, damage buffer 5,
    // 0.2 per block, warning 5 blocks / 15 s) whether the scenario passed or not.
    teardown: async ({ rc }) => {
      await rc.cmds([
        'worldborder center 0 0',
        'worldborder set 59999968',
        'worldborder damage buffer 5',
        'worldborder damage amount 0.2',
        'worldborder warning distance 5',
        'worldborder warning time 15',
      ]);
    },
    // `world_border_center`/`world_border_warning_delay` are one-shot deltas that
    // vanilla only sends when the value CHANGES relative to what it last sent, so
    // which of the four setup commands lands them inside the window depends on
    // command dispatch order, not on the server. `initialize_world_border`
    // carries the full state (centre, old/new diameter, speed, both warning
    // values) and `world_border_lerp_size`/`world_border_size` cover the lerp
    // itself, so those three plus the damage path are what is compared.
    // `world_border_size` is the terminal packet of a lerp
    // (`WorldBorder.lerpSizeBetween` sends it when the lerp completes on the tick
    // loop). Which STEP it lands in depends on wall time, not on the server, so it
    // is excluded: `initialize_world_border` + `world_border_lerp_size` carry the
    // target diameters the client interpolates to.
    focus: new Set([
      'initialize_world_border', 'world_border_lerp_size',
      'damage_event', 'update_health',
    ]),
    steps: [
      {
        name: 'set-and-lerp',
        run: async ({ rc }) => {
          await rc.cmds([
            'worldborder center 0 0',
            'worldborder set 64',
            'worldborder warning distance 5',
            'worldborder warning time 15',
            'worldborder set 32 6',
          ]);
          await TICKS(160);
        },
      },
      {
        name: 'outside-the-border',
        setup: async ({ rc, bot }) => {
          // Park the player well outside the settled 32-block border (radius 16).
          await rc.cmd(`tp ${bot.username} 40 201 0`);
          await sleep(400);
        },
        run: async ({ rc }) => {
          await TICKS(80);
        },
      },
    ],
  },

  // `pvpdeath`: one player kills another with a sword. The killer's client must
  // see the death screen message (`player_combat_kill`), the victim's items
  // (`spawn_entity` per dropped stack) and the XP orbs
  // (`ExperienceOrb.award`, one orb entity per split), then the victim's respawn.
  // In vanilla that is the ordinary respawn screen; the UHC spectator swap is a
  // plugin rule and is deliberately out of scope here.
  pvpdeath: {
    label: 'pvpdeath: kill message, item drops, xp orbs, respawn',
    // Continuous healing/recovery is sampled by wall time; see the
    // `healthSummary` branch in lib/packets.js.
    healthSummary: true,
    // `entity_destroy` is deliberately out: the kill window also collects the
    // natural population's despawns (the copied world spawns and kills its own
    // mobs), so the destroyed-id set is world churn rather than anything about
    // the death. The drops (`spawn_entity`) and the respawn sequence are the
    // contract.
    //
    // The per-entity packets are filtered to the VICTIM (`selfOnlyTypes`): the same
    // window also carries every nearby mob's status, and two runs of the same
    // server see different amounts of that (the first measured comparison here read
    // `entity_status` 2 vs 11). `spawn_entity` is deliberately NOT filtered — the
    // dropped items are other entities, and filtering would silently drop the very
    // evidence this row is about.
    selfOnlyTypes: new Set(['entity_status', 'update_health', 'position', 'death_combat_event']),
    // The population guard: the copied world spawns its own mobs, and which of
    // them exists in a given window differs run to run (measured: two extra
    // `spawn_entity` entries from a mob spawn and an item pickup neither side
    // causes). Only the DROP types are the contract — the victim's items (71) and
    // XP orbs (49) — so other spawn types are dropped from the comparison.
    keepSpawnTypes: new Set([71, 49]),
    focus: new Set([
      'death_combat_event', 'spawn_entity', 'respawn',
      'position', 'update_health', 'entity_status',
    ]),
    observer: false,
    steps: [
      {
        name: 'kill',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            'give ' + bot.username + ' minecraft:diamond_sword',
            'xp set ' + bot.username + ' 30 levels',
            'give ' + bot.username + ' minecraft:stone 5',
          ]);
          await sleep(500);
        },
        run: async ({ rc, bot }) => {
          // `/kill` goes through the same `Player.die` path a sword hit ends in
          // (`ServerPlayer.die`: combat tracker message, drops, `player_combat_kill`),
          // so the KILL MESSAGE and the drop traffic are what is compared, not the
          // damage arithmetic of a swing.
          await rc.cmd(`kill ${bot.username}`);
          for (let i = 0; i < 120 && bot.isAlive; i++) await sleep(100);
          for (let i = 0; i < 120 && !bot.isAlive; i++) await sleep(100);
          await TICKS(20);
        },
      },
    ],
  },

  // `fall`: a fall-damage tier. A 3-block fall is free (fall damage starts after
  // the 3-block grace, `LivingEntity.calculateFallDamage`), 10 blocks hurts, and
  // water resets the accumulated distance (`Entity.updateFluidInteraction` →
  // `resetFallDistance`), so landing in water costs nothing.
  fall: {
    label: 'fall: 3-block (free), 10-block (damage + sound), water breaks it',
    // `damage_event` only. The damage AMOUNT is not compared because it is not a
    // server property here: the drop is driven by mineflayer's own physics (a
    // teleport, then free fall), so how many blocks the SERVER sees depends on
    // when the client's move packets landed. Oracle-vs-ORACLE differed 12 HP
    // against 10 HP on the same server for that reason, twice in a row.
    // `damage_event`'s source type is the contract: falling damage was applied for
    // the 10-block drop, and (water case) the type present or absent is what the
    // tier is about. The amount's arithmetic is `LivingEntity
    // .calculateFallDamage`'s, already covered by the testkit.
    clientLimited: 'the fall distance the server sees depends on the client\'s own physics timing, '
      + 'so the damage AMOUNT is not comparable across two sessions; the damage TYPE is',
    focus: new Set(['damage_event', 'sound_effect', 'entity_sound_effect', 'entity_status']),
    steps: [
      // NOTE: the 3-block tier is deliberately not a compared step. Its whole
      // point is that NO damage happens, so a step that compares `update_health`
      // measures only how many times each server happened to resend an identical
      // full-health snapshot while the bot settled — the first run of this
      // scenario differed 3-vs-1 on exactly that and nothing else. The free tier is
      // covered by `ten-blocks` still being the first DAMAGING drop, and by
      // `water-breaks-the-fall` where the same height hurts on stone and does not
      // in water.
      {
        name: 'ten-blocks',
        setup: async ({ rc, bot }) => {
          await rc.cmds([`tp ${bot.username} 0.5 211 0.5`, 'effect clear ' + bot.username]);
          await sleep(500);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 211.5 0.5`);
          await TICKS(50);
        },
      },
      {
        name: 'water-breaks-the-fall',
        setup: async ({ rc, bot }) => {
          // A 1-deep water column at the bottom of the drop.
          await rc.cmds([
            'fill -1 200 -1 1 200 1 minecraft:water',
            'effect clear ' + bot.username,
            `tp ${bot.username} 0.5 213 0.5`,
          ]);
          await sleep(600);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 213.5 0.5`);
          await TICKS(60);
        },
      },
    ],
  },

  // `regen`: natural regeneration on and off, the way UHC runs it. With
  // `natural_health_regeneration false` a hurt player must NOT heal; with it true
  // the food-driven regen (`FoodData.tick` → `Heal`) runs and the client sees
  // `update_health`. Saturation/exhaustion cadence rides the same packet, which is
  // why the gate added on `wt/p1fixes` matters here.
  regen: {
    label: 'regen: natural_health_regeneration off/on, update_health cadence',
    // Continuous healing/recovery is sampled by wall time; see the
    // `healthSummary` branch in lib/packets.js.
    healthSummary: true,
    focus: new Set(['update_health']),
    steps: [
      {
        name: 'regen-off',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            'gamerule natural_health_regeneration false',
            'effect clear ' + bot.username,
          ]);
          // Heal to full in its OWN call, then damage: both in one `rc.cmds`
          // batch land on the same tick and `instant_health` (queued after the
          // damage) heals the damage straight back, so the player sat at 20 HP
          // and the window measured nothing. The previous step also left the
          // player hurt, and `damage 12` from 8 HP is a DEATH — the respawn then
          // restores full health, same empty result.
          await rc.cmd(`effect give ${bot.username} minecraft:instant_health 1 100 true`);
          await sleep(250);
          await rc.cmd(`damage ${bot.username} 12`);
          // Saturation is what the regen branch spends.
          await rc.cmd(`give ${bot.username} minecraft:golden_carrot 4`);
          await sleep(600);
        },
        run: async () => {
          // The rule is OFF, so 30 s of healing-capable conditions must produce
          // no health change at all.
          await TICKS(600);
        },
      },
      {
        name: 'regen-on',
        setup: async ({ rc, bot }) => {
          await rc.cmds(['gamerule natural_health_regeneration true', 'effect clear ' + bot.username]);
          await rc.cmd(`effect give ${bot.username} minecraft:instant_health 1 100 true`);
          await sleep(250);
          await rc.cmd(`damage ${bot.username} 12`);
          await rc.cmd(`give ${bot.username} minecraft:golden_carrot 4`);
          // The regen branch spends saturation, and at food 20 with low saturation
          // the first heal can take longer than the window (a 15 s probe healed
          // 4.7 HP, a 20 s window in the scenario healed none). Eating the carrot
          // in setup — before the capture window opens — puts the player at full
          // food with saturation so the heal interval starts immediately.
          await sleep(600);
          const carrot = bot.inventory.items().find((i) => i.name === 'golden_carrot');
          if (carrot) {
            try {
              await bot.equip(carrot, 'hand');
              await TICKS(4);
              await bot.consume();
            } catch (e) {
              console.log(`   note: regen carrot threw (${String(e.message).slice(0, 100)})`);
            }
          }
          await sleep(400);
        },
        run: async () => {
          // The rule is ON: food 20 plus the saturation from the golden carrot
          // makes `FoodData.tick` heal, which must show as `update_health`.
          await TICKS(600);
        },
      },
    ],
  },

  // `lava`: stepping into lava sets the `DATA_SHARED_FLAGS_ID` on-fire bit
  // (`Entity.setRemainingFireTicks` → `setSharedFlag(0, value)`,
  // `Entity`), burns every 20 ticks, and jumping into water clears
  // the flag again (`extinguish`). The metadata is the client's fire overlay, so
  // it is compared by VALUE (`metadataWatch` key 0).
  lava: {
    label: 'lava: on-fire flag, burn damage, water extinguishes',
    focus: new Set(['entity_metadata', 'update_health', 'damage_event', 'sound_effect', 'entity_sound_effect']),
    metadataWatch: new Set([0]),
    selfOnly: true,
    steps: [
      {
        name: 'into-lava',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            'gamerule fire_damage true',
            'effect clear ' + bot.username,
            'fill -1 200 -1 1 200 1 minecraft:lava',
          ]);
          await sleep(400);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 200.5 0.5`);
          await TICKS(60);
        },
      },
      {
        name: 'water-extinguishes',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'fill -1 200 -1 1 200 1 minecraft:water',
          ]);
          await sleep(300);
        },
        run: async () => {
          await TICKS(60);
        },
      },
    ],
  },

  // `enderpearl`: a thrown pearl teleports the thrower on landing
  // (`ThrownEnderpearl.onHit` → `teleport` with `Relative.union(ROTATION, DELTA)`),
  // spawns the pearl entity (`spawn_entity`, type ender_pearl) and destroys it
  // (`entity_destroy`), and the teleport carries the pearl's 5 damage
  // (`damageSources().fall()`).
  enderpearl: {
    label: 'enderpearl: throw, teleport, pearl entity, fall damage 5',
    // `update_health` is out of the comparison on purpose: the pearl's 5 fall
    // damage lands on the tick the pearl resolves, and the recovery that follows
    // is continuous, so which fractional snapshots arrive inside the window is a
    // sampling race (oracle vs oracle read 6 snapshots against 1). The
    // `damage_event` is the single contract for "the 5 damage happened".
    focus: new Set(['spawn_entity', 'entity_destroy', 'position', 'damage_event', 'sound_effect']),
    // Only the pearl itself is the subject's spawn (44 =
    // minecraft:ender_pearl, `entities.json`); a mob wandering into view is
    // world churn. And `entity_destroy` is dropped: the pearl's destroy is
    // folded with the base `player_identities`-style alias, but a neighbouring
    // entity's destroy in the same window carries a session-dependent alias
    // (the harness's own note on row 9), so the pearl's removal is already
    // covered by the teleport and the pearl no longer being tracked.
    spawnTypes: new Set([44]),
    skip: new Set(['entity_destroy']),
    steps: [
      {
        name: 'throw',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:ender_pearl 4',
            `tp ${bot.username} 0.5 201 0.5 0 0`,
          ]);
          await sleep(600);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'ender_pearl');
          if (!item) throw new Error('no ender_pearl in the inventory after /give');
          await bot.equip(item, 'hand');
          await TICKS(4);
          try {
            await bot.look(bot.entity.yaw, 0, true);
            bot.activateItem();
            await TICKS(4);
            bot.deactivateItem();
          } catch (e) {
            console.log(`   note: throw threw (${String(e.message).slice(0, 120)})`);
          }
          await TICKS(60);
        },
      },
    ],
  },

  // `bucket`: water and lava place and pickup. A bucket use is a `block_place`
  // that either writes fluid (`block_change` ×2 for source+flow) or drains it,
  // and the held stack swaps between bucket and fluid bucket (`set_slot`).
  bucket: {
    label: 'bucket: water/lava place and pickup',
    focus: new Set(['block_change', 'set_slot', 'sound_effect', 'entity_sound_effect', 'world_event']),
    // The place-lava step leaves a pool by 0,201,0, which is where ours puts a
    // joining player (no `PlayerSpawnFinder` fuzz/liquid check yet) and where
    // `platform()` teleports one: a following `death` then burned through the
    // fall and read `death.fell.killer` (the oracle did too, before the
    // platform cleared first). Drain it once the windows are closed.
    // The place-lava step stands the bot beside the lava it pours, and lava sets a player on fire. That fire is
    // saved with the player on quit, so the next session of the same name starts burning, and its place-water
    // reads `entity.generic.extinguish_fire` when it walks into the water: the oracle-vs-oracle control showed
    // that sound on the second session only. Put the fire out in a water cell away from the lava, then drain.
    teardown: async ({ rc, bot }) => {
      await rc.cmds([
        'setblock 2 201 2 minecraft:water',
        `tp ${bot.username} 2.5 201 2.5 0 0`,
      ]);
      await sleep(500);
      await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
      await sleep(200);
    },
    steps: [
      {
        name: 'place-water',
        // The platform's own air space (y=201) and the stone it stands on: the fluid the bucket
        // places spreads across this square, and the oracle world's cave fluid below the
        // platform is not part of the action (P.frame `box`).
        box: [-8, 200, -8, 8, 202, 8],
        setup: async ({ rc, bot }) => {
          // Clear the air space above the platform first: a fire, lava or water block left there by an earlier
          // session would set the bot alight or pour fluid under it. A burning bot is what plays
          // `entity.generic.extinguish_fire` when water lands (Entity, `extinguishFire`). One extra
          // such `sound_effect` in this window is the bucket divergence the gate reported. Not reproduced since: the
          // probe read the bot's Fire as -20 (not burning) before this step in each session, so this guards the leftover.
          await rc.cmds([
            'gamemode survival ' + bot.username,
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'fill -8 201 -8 8 203 8 minecraft:air',
            'give ' + bot.username + ' minecraft:water_bucket',
            'fill -3 200 -3 3 200 3 minecraft:stone',
            `tp ${bot.username} 0.5 201 2.5 0 0`,
          ]);
          await sleep(600);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'water_bucket');
          if (!item) throw new Error('no water_bucket after /give');
          await bot.equip(item, 'hand');
          await TICKS(4);
          try {
            // A bucket use raycasts along the look vector of `use_item`'s
            // rotation (`ServerGamePacketListenerImpl.handleUseItem` snaps to it),
            // so the bot must actually look at the block it means to fill.
            // mineflayer's pitch is positive UP (`conversions.toNotchianPitch` = -pitch), so
            // straight down is -PI/2. `+PI/2` aimed the ray at the sky and nothing was ever used.
            await bot.look(bot.entity.yaw, -Math.PI / 2, true);
            await TICKS(2);
            await bot.activateItem();
            await TICKS(20);
            bot.deactivateItem();
          } catch (e) {
            console.log(`   note: water place threw (${String(e.message).slice(0, 120)})`);
          }
          // The placed source spreads 7 cells, one step per 5 server ticks (`WaterFluid.getTickDelay`), about 35
          // ticks plus the edge falls. `TICKS` is wall time, so with 40 ticks of window a loaded host (either side
          // below 20 TPS) closed it mid-spread: nextwave26's gate read block_change 112 on the oracle and 85 on ours
          // while a later A/B of the same binaries passed 4/4. Wait for the spread to settle on both sides.
          await TICKS(60);
        },
      },
      {
        name: 'pickup-water',
        box: [-8, 200, -8, 8, 202, 8],
        setup: async ({ rc, bot }) => {
          await rc.cmds(['clear ' + bot.username, 'give ' + bot.username + ' minecraft:bucket']);
          await sleep(400);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'bucket');
          if (!item) throw new Error('no bucket after /give');
          await bot.equip(item, 'hand');
          await TICKS(4);
          try {
            // A bucket is `BucketItem.use` on the block the client's `use_item`
            // rotation points at, so the bot looks DOWN and then sends `use_item`
            // — the pickup half of the two-packet sequence the real client sends
            // (`Minecraft`).
            await bot.look(bot.entity.yaw, -Math.PI / 2, true);
            await TICKS(2);
            bot.activateItem();
            await TICKS(12);
            bot.deactivateItem();
          } catch (e) {
            console.log(`   note: water pickup threw (${String(e.message).slice(0, 120)})`);
          }
          await TICKS(20);
        },
      },
      {
        name: 'place-lava',
        box: [-8, 200, -8, 8, 202, 8],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:lava_bucket',
            'fill -3 200 -3 3 200 3 minecraft:stone',
            `tp ${bot.username} 0.5 201 -2.5 0 0`,
          ]);
          await sleep(600);
        },
        run: async ({ bot }) => {
          const item = bot.inventory.items().find((i) => i.name === 'lava_bucket');
          if (!item) throw new Error('no lava_bucket after /give');
          await bot.equip(item, 'hand');
          await TICKS(4);
          try {
            const ref = bot.blockAt(new Vec3(0, 200, -2));
            if (!ref) throw new Error('the reference block is not loaded');
            // The real client's two packets: `block_place` (which PASSes for a
            // bucket — `handleUseItemOn` ends at `useItemOn`), then its own
            // `use_item`, which `BucketItem.use` serves (`Minecraft`).
            // Sending only `block_place` emptied nothing (the note above this
            // comment in the first version) and the step measured a bucket that
            // was never used.
            await bot.placeBlock(ref, new Vec3(0, 1, 0)).catch(() => {});
            bot.activateItem();
            await TICKS(12);
            bot.deactivateItem();
          } catch (e) {
            console.log(`   note: lava place threw (${String(e.message).slice(0, 120)})`);
          }
          await TICKS(20);
        },
      },
    ],
  },

  // Reach — the block-interaction gate every handler owes vanilla.
  // `Player.isWithinBlockInteractionRange` (`Player`: the
  // `block_interaction_range` attribute + the handler's verification buffer) is
  // `handleUseItemOn`'s first gate (`ServerGamePacketListenerImpl`)
  // after the sequence ack (`:1412`): out of reach the interaction AND both
  // `block_change` re-asserts are skipped (`:1464-1465`), while the ack still
  // goes out. The second gate (`:1421-1423`) refuses a hit location more than
  // 1.0000001 off the block centre on any axis. `handleBlockBreakAction` gates
  // the dig the same way before anything else (`ServerPlayerGameMode`).
  // The numbers (a chest at x=5 is 4.54 blocks from the eye, at x=6 it is 5.535;
  // a dig at x=10 is 9.5) come from that formula and were checked on the 26.3
  // oracle.
  reach: {
    label: 'reach: out-of-reach use_item_on / dig refused, sequence still acked',
    focus: new Set(['block_change', 'acknowledge_player_digging', 'open_window', 'block_break_animation']),
    steps: [
      {
        name: 'chest-in-reach',
        // Only the clicked cell and its clicked face are contract here: the box
        // drops the platform setup's own `block_change` streaming, which lands in
        // whichever window the two hosts' io timing puts it in.
        box: [5, 201, 0, 5, 202, 0],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'gamemode survival ' + bot.username,
            `tp ${bot.username} 0.5 201 0.5 0 0`,
            'fill -15 201 -15 15 215 15 minecraft:air',
            'setblock 5 201 0 minecraft:chest',
          ]);
          // The setup's block_change packets must have arrived before the window
          // opens, on both hosts (the oracle streams them from its io thread).
          await sleep(1500);
        },
        run: async ({ bot }) => {
          rawUseItemOn(bot, { x: 5, y: 201, z: 0 }, 1, 0.5, 0.5, 0.5, 101);
          await TICKS(8);
          try { bot.closeWindow(bot.currentWindow) } catch (e) {}
          await TICKS(4);
        },
      },
      {
        name: 'chest-out-of-reach',
        box: [6, 201, 0, 6, 202, 0],
        setup: async ({ rc }) => {
          await rc.cmd('setblock 6 201 0 minecraft:chest');
          await sleep(1500);
        },
        run: async ({ bot }) => {
          rawUseItemOn(bot, { x: 6, y: 201, z: 0 }, 1, 0.5, 0.5, 0.5, 102);
          await TICKS(8);
        },
      },
      {
        name: 'hit-outside-the-block',
        box: [5, 201, 0, 5, 202, 0],
        run: async ({ bot }) => {
          // 4.5 blocks off the centre of an in-reach cell.
          rawUseItemOn(bot, { x: 5, y: 201, z: 0 }, 1, 5.0, 0.5, 0.5, 103);
          await TICKS(8);
        },
      },
      {
        name: 'dig-out-of-reach',
        box: [10, 200, 0, 10, 200, 0],
        setup: async ({ rc }) => {
          await rc.cmd('setblock 10 200 0 minecraft:stone');
          await sleep(1500);
        },
        run: async ({ bot }) => {
          rawDig(bot, { x: 10, y: 200, z: 0 }, 1, 0, 104);
          await TICKS(12);
          rawDig(bot, { x: 10, y: 200, z: 0 }, 1, 3, 105);
          await TICKS(6);
        },
      },
    ],
  },

  // P1 "death/respawn (same level)": a fall-damage death, the death screen
  // message, and the respawn that carries `lastDeathLocation`.
  //
  // Vanilla sends `player_combat_kill` with the combat tracker's message
  // (`ServerPlayer`; nmp calls it `death_combat_event`), then on
  // respawn `ClientboundRespawnPacket` carries a `SpawnInfo` whose `death` is a
  // `GlobalPos` of where the player died (`ServerPlayer`,
  // `SpawnInfo`), which is what the client's death marker and recovery
  // compass read. The `respawn` step compares that field's PRESENCE (the
  // coordinates themselves are normalised away — the two worlds are unrelated).
  death: {
    label: 'death: fall damage message and respawn death location',
    // `update_health` is deliberately out: `foodSaturation` came back 20 on one
    // run and 5 on the other against the SAME oracle, because saturation carries
    // over from whatever the previous scenario left in the shared world's player
    // data. Hunger is the `eat` scenario's subject; this one is the death path.
    focus: new Set(['death_combat_event', 'respawn', 'position']),
    steps: [
      {
        name: 'fall-death',
        run: async ({ rc, bot }) => {
          await rc.cmds([
            'gamerule fall_damage true',
            'gamemode survival ' + bot.username,
            'effect clear ' + bot.username,
            'spawnpoint ' + bot.username + ' 0 201 0',
          ]);
          await TICKS(5);
          // 39 blocks of fall is 36 damage after the 3-block grace
          // (`LivingEntity.calculateFallDamage`), well past 20 HP. The teleport
          // resets the accumulated fall distance
          // (`ServerGamePacketListenerImpl`), so the whole drop
          // counts from y=240.
          await rc.cmd('tp ' + bot.username + ' 0 240 0');
          for (let i = 0; i < 120 && bot.isAlive; i++) await sleep(100);
          // mineflayer answers the server's `respawn` with
          // `client_command PERFORM_RESPAWN` (`health.js:42-45`), exactly as the
          // real client does; wait for the new life to start.
          for (let i = 0; i < 120 && !bot.isAlive; i++) await sleep(100);
          await TICKS(20);
        },
      },
    ],
  },

  // `stepped-slide`: an armor stand (a `LivingEntity` with no AI, so no wandering; a NoAI mob does not
  // travel at all, `LivingEntity`) falls onto the platform and slides across it under gravity
  // and friction. Its `ServerEntity` runs the 26.3 `SteppedInterpolationTracker`
  // (`SteppedInterpolationTracker`): the sync and move packets carry the path it passed
  // through, a `PositionPath.Stepped` whose steps are the syncs (`tickOffset` = ticks since the previous
  // step), and the `MoveEntityPos` deltas become `VecDelta.Stepped` (`VecDeltaCodec`).
  // Positions are normalised to 1/8 block.
  'stepped-slide': {
    label: 'stepped-slide: a sliding mob sends its PositionPath steps and stepped deltas (26.3)',
    focus: new Set(['sync_entity_position', 'rel_entity_move', 'entity_move_look', 'entity_look']),
    observer: false,
    // Entity aliases are per-session counters; relabel by first appearance (see `relabelStepAliases`).
    relabelAliases: true,
    steps: [
      {
        name: 'slide',
        setup: async ({ rc, bot }) => {
          // The copied world keeps its own mobs, which wander differently on each server: clear them so the
          // window holds only the armor stand's packets.
          await rc.cmd('kill @e[type=!player]');
          await rc.cmd(`tp ${bot.username} 0 201 0`);
          await sleep(400);
        },
        run: async ({ bot, rc, subject }) => {
          await rc.cmd('summon minecraft:armor_stand 2.5 214.0 0.5 {Motion:[0.25d,0.0d,0.0d]}');
          await TICKS(90);
          // The world's cows keep wandering whatever the setup killed, so the window is not only the stand's
          // traffic. The stand is the only armor stand the bot sees, so its raw id names the subject exactly.
          const stand = nearestNamed(bot, 'armor_stand', 64);
          if (!stand) throw new Error('stepped-slide: the armor stand never reached the bot');
          subject.eid = stand.id;
        },
      },
    ],
  },

  // `walk-observed`: a player walks across the platform while a second client watches it. A player is a
  // `LivingEntity`, so its `ServerEntity` runs the 26.3 stepped tracker (`LivingEntity`):
  // the observer's move and sync packets carry the path the walker passed through, not a bare position.
  // The walk is ordinary client movement, so each step is a `PlayerInput`-driven move (`recordMovement`
  // with PLAYER moverType, Entity).
  'walk-observed': {
    label: 'walk-observed: a walking player seen by an observer carries its stepped path (26.3)',
    focus: new Set(['rel_entity_move', 'entity_move_look', 'entity_look', 'sync_entity_position']),
    observer: true,
    steps: [
      {
        name: 'walk',
        setup: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} -6 201 0`);
          await sleep(400);
        },
        run: async ({ bot }) => {
          bot.setControlState('forward', true);
          await TICKS(30);
          bot.setControlState('forward', false);
          await TICKS(10);
        },
      },
    ],
  },

  // -------------------------------------------------------------------------
  // Playtest-class scenarios (`wt/v263pdiff`, 2026-11-06). Run by name. They are NOT in the gate's
  // `GATE_SCENARIOS` (xtask/src/gate.rs) until the fixes for their rows merge: each one is expected to
  // DIFF against the oracle today.
  // -------------------------------------------------------------------------

  // Drops: a player's melee kill leaves the mob's loot as item entities. Vanilla gates mob loot on
  // `GameRules.MOB_DROPS` (`mob_drops`, GameRules) and the item-entity gate on `ENTITY_DROPS`
  // (GameRules); both are switched on here, on both servers. Each stack is one ItemEntity, added
  // as an `add_entity` (nmp `spawn_entity`) of type 72 in 26.3. Counts are random (leather 0-2 on a cow),
  // so the comparison is the SET of item types each kill spawned, not how many stacks it rolled.
  mobdrop: {
    label: 'mobdrop: a melee kill of a cow and a sheep leaves their item drops (add_entity, item type)',
    focus: new Set(['spawn_entity']),
    keepSpawnTypes: new Set([ENTITY_ITEM_263]),
    steps: [
      {
        name: 'kill-cow',
        setup: async ({ rc, bot }) => {
          await dropsOn(rc);
          await meleeSetup(bot, rc, 'cow');
        },
        run: async ({ bot, rc }) => {
          await meleeKill(bot, rc, 'cow');
          await TICKS(30);
        },
      },
      {
        name: 'kill-sheep',
        setup: async ({ rc, bot }) => {
          await dropsOn(rc);
          await meleeSetup(bot, rc, 'sheep');
        },
        run: async ({ bot, rc }) => {
          await meleeKill(bot, rc, 'sheep');
          await TICKS(30);
        },
      },
    ],
    teardown: dropsOff,
    // The killed mob was summoned at (1.5, 201, 0.5), and a melee kill's loot spawns at the mob (vanilla
    // `spawnAtLocation` with yOffset 0, Entity). Each drop is compared as an offset from that point.
    dropAnchor: { itemType: ENTITY_ITEM_263, x: 1.5, y: 201, z: 0.5 },
  },

  // Burning: a zombie in daylight catches fire. Vanilla's sun roll is `Mob.burnUndead` (Mob),
  // run from `Mob.aiStep` for every BURN_IN_DAYLIGHT mob, so NoAI does not stop it. `isSunBurnTick`
  // (Mob) rolls about 4 % per tick at noon under open sky, and `igniteForSeconds(8)` sets the
  // fire. The on-fire state is shared-flags bit 0 (`Entity.setSharedFlagOnFire`, Entity),
  // which reaches trackers as `set_entity_data` (nmp `entity_metadata`, key 0). The zombie is SUMMONED inside
  // the window, so both its spawn-time flags (0) and its later ignition are captured; the compared state is
  // the final watched flag, which is "burning" for as long as the window runs in daylight.
  burnday: {
    label: 'burnday: a zombie in daylight catches fire (set_entity_data shared flags, bit 0)',
    focus: new Set(['entity_metadata']),
    metadataWatch: new Set([0]),
    steps: [
      {
        name: 'zombie-in-sunlight',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            // Sky-exposed: `platform()` clears the airspace to y=215; clear the rest of the column too.
            'fill -15 216 -15 15 240 15 minecraft:air',
            'time set 6000',
            'weather clear',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot, rc, subject }) => {
          await rc.cmd('summon minecraft:zombie 3.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}');
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          const zombie = nearestNamed(bot, 'zombie');
          if (zombie) subject.eid = zombie.id;
          // Selected by position: the world may hold another zombie, and `limit=1` alone could pick it.
          const sel = '@e[type=minecraft:zombie,x=3.5,y=201,z=0.5,distance=..1,limit=1]';
          if (!(await awaitData(rc, sel, 'Fire', (v) => v > 0, 20000))) console.log('   note: the zombie never caught fire');
          await TICKS(20);
        },
      },
    ],
  },

  // Armour-stand pose slots 16-21 (`ArmorStand.DATA_HEAD_POSE` … `DATA_RIGHT_LEG_POSE`,
  // `ArmorStand`; indices from `crates/data/assets/entity_data.json`, generated from
  // the 26.3 accessor table). A summon's `Pose` and, more importantly, `/data merge` on it must reach the
  // client: `EntityDataAccessor.setData` (`EntityDataAccessor`) runs `Entity.load`, whose setters
  // dirty exactly the slots they change (`SynchedEntityData.assignValues`,
  // `SynchedEntityData`), and `ServerEntity.sendChanges` ships them in one `set_entity_data`.
  // A merge that replaced the entity's data without re-queueing the changed slots left every client on the
  // pre-merge pose (playtest 2026-11-14, armour-stand row).
  'pose-merge': {
    label: 'pose-merge: armor-stand Pose by summon NBT and /data merge (set_entity_data 16-21)',
    // Only the synched slots: the pairing metadata arrives as its own `set_entity_data`
    // (`ServerEntity`), so the `add_entity` record adds nothing here.
    focus: new Set(['entity_metadata']),
    metadataWatch: new Set([16, 17, 18, 19, 20, 21]),
    steps: [
      {
        name: 'summon-with-pose',
        setup: async ({ rc, bot }) => {
          // The copied world keeps its own mobs, which wander differently on each server: clear them so
          // the window holds only the stand's traffic.
          await rc.cmd('kill @e[type=!player]');
          await rc.cmd(`tp ${bot.username} 0.5 201.0 0.5 0 0`);
          await sleep(400);
        },
        run: async ({ bot, rc, subject }) => {
          // `Pose` is `ArmorStandPose.CODEC` (`ArmorStand`) over `Rotations.CODEC`, a float
          // list per part; `Rotations` canonicalizes each angle `% 360` (`Rotations`). Every
          // part is set to a NON-default angle here (`ArmorStand` holds the defaults), because
          // the pairing packet carries `SynchedEntityData.getNonDefaultValues()`
          // (`ServerEntity`) and a default-valued slot would not be on the wire at all.
          await rc.cmd(
            'summon minecraft:armor_stand 2.5 201.0 0.5 {NoGravity:1b,Silent:1b,Invulnerable:1b,Pose:{Head:[-30.0f,45.0f,0.0f],Body:[10.0f,0.0f,0.0f],LeftArm:[0.0f,0.0f,-90.0f],RightArm:[15.0f,0.0f,10.0f],LeftLeg:[-45.0f,0.0f,0.0f],RightLeg:[45.0f,0.0f,0.0f]}}'
          );
          await TICKS(10);
          const stand = nearestNamed(bot, 'armor_stand', 64);
          if (!stand) throw new Error('pose-merge: the armor stand never reached the bot');
          subject.eid = stand.id;
        },
      },
      {
        name: 'merge-partial-pose',
        run: async ({ rc }) => {
          // A partial `Pose`: the codec's `optionalFieldOf` defaults every absent part
          // (`ArmorStand`), so Body/RightArm/RightLeg fall back to DEFAULT in this merge.
          await rc.cmd(
            'data merge entity @e[type=minecraft:armor_stand,x=2.5,y=201.5,z=0.5,limit=1] {Pose:{Head:[0.0f,0.0f,0.0f],LeftLeg:[-45.0f,0.0f,0.0f]}}'
          );
          await TICKS(10);
        },
      },
      {
        name: 'merge-wrapped-angles',
        run: async ({ rc }) => {
          // 540 % 360 = 180 and -540 % 360 = -180: the wire value is the wrapped one.
          await rc.cmd(
            'data merge entity @e[type=minecraft:armor_stand,x=2.5,y=201.5,z=0.5,limit=1] {Pose:{Body:[540.0f,-540.0f,720.0f]}}'
          );
          await TICKS(10);
        },
      },
    ],
  },

  // Water: a burning player walks into water. The player catches fire by walking into a fire block on netherrack
  // (netherrack keeps fire alight: the `infiniburn_overworld` tag, `minecraft/tags/block/infiniburn_overworld.json`).
  // `BaseFireBlock.entityInside` applies `FIRE_IGNITE` (BaseFireBlock), which `fireIgnite` turns into 8 s
  // of fire (BaseFireBlock). The water is placed only for the second step, so nothing puts the fire
  // out early. Water puts the fire out:
  // `WaterFluid.entityInside` applies `EXTINGUISH` (WaterFluid), which is `Entity::clearFire`
  // (InsideBlockEffectType). `Entity.move` then plays `GENERIC_EXTINGUISH_FIRE`
  // (Entity) and the flag clears on the next tick (`setSharedFlagOnFire`,
  // Entity). The observer sees the subject's flag and the sounds about it. `soundIds` keeps the
  // extinguish sound (704, `entity.generic.extinguish_fire`) and drops the swim sounds (1325) the walk makes.
  waterput: {
    label: 'waterput: a burning player walks into water (fire ends, flag clears, extinguish sound)',
    focus: new Set(['entity_metadata', 'sound_effect']),
    observer: true,
    metadataWatch: new Set([0]),
    soundIds: new Set([704]),
    steps: [
      {
        name: 'catch-fire',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'setblock 1 200 0 minecraft:netherrack',
            'setblock 1 201 0 minecraft:fire',
            'tp ' + bot.username + ' 0.5 201 0.5 -90 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot, rc }) => {
          // Step into the fire cell, then stay in it: a player's fire counter starts at -20 and only climbs while
          // it is inside fire (`fireIgnite`, BaseFireBlock), reset on any tick it is not
          // (`Entity`). About a second in the cell lights it.
          bot.setControlState('forward', true);
          await sleep(300);
          bot.setControlState('forward', false);
          if (!(await awaitData(rc, bot.username, 'Fire', (v) => v > 0, 4000))) console.log('   note: the player never caught fire');
          await TICKS(10);
        },
      },
      {
        name: 'into-water',
        setup: async ({ rc }) => {
          await rc.cmd('setblock 3 201 0 minecraft:water');
          await sleep(300);
        },
        run: async ({ bot, rc }) => {
          bot.setControlState('forward', true);
          if (!(await awaitData(rc, bot.username, 'Fire', (v) => v <= 0, 10000))) console.log('   note: the fire never went out');
          bot.setControlState('forward', false);
          await TICKS(10);
        },
      },
    ],
  },

  // Crafting grid drag: a RIGHT-button drag over the 2x2 grid. Vanilla's quick craft is a `window_click`
  // in mode 5 (`ContainerInput.QUICK_CRAFT`). The drag start and end are slot -999, the adds are the grid
  // slot, and the button is `header | type << 2`: type 1 is the greedy right drag (one item per slot), so
  // the buttons are 4 (start), 5 (add), 6 (end) (`AbstractContainerMenu.getQuickcraftMask`,
  // AbstractContainerMenu; `doClick`, :340-410). Nothing reaches the grid before the end click.
  // Two planks in the left column make a stick recipe: the result slot is the answer the client needs.
  dragcraft: {
    label: 'dragcraft: right-button drag over the 2x2 grid (quick craft, mode 5), then take the result',
    focus: new Set(['set_slot', 'window_items', 'set_cursor_item']),
    steps: [
      {
        name: 'right-drag-planks',
        setup: async ({ rc, bot }) => {
          await rc.cmds(['clear ' + bot.username, 'give ' + bot.username + ' minecraft:oak_planks 2']);
          await sleep(500);
          // The raw clicks need the server's window state id, which rides on every window_items/set_slot.
          bot._pdStateId = -1;
          for (const name of ['window_items', 'set_slot']) {
            bot._client.on(name, (p) => { if (typeof p.stateId === 'number') bot._pdStateId = p.stateId; });
          }
          const planks = bot.inventory.items().find((i) => i.name === 'oak_planks');
          if (planks) await orNote('pick up the planks', () => bot.clickWindow(planks.slot, 0, 0));
          // A correctly predicted pick-up is answered with nothing, so ask for the full window state.
          await orNote('sync the window', () => bot._syncWindow(bot.inventory));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          const Item = H.stackRequire('prismarine-item')(bot.registry);
          const cursor = Item.toNotch(bot.inventory.selectedItem);
          const click = (slot, button) => bot._client.write('window_click', {
            windowId: 0,
            stateId: bot._pdStateId,
            slot,
            mouseButton: button,
            mode: 5,
            changedSlots: [],
            cursorItem: cursor,
          });
          click(-999, 4); // right-drag start
          await TICKS(2);
          for (const slot of [1, 3]) { // the grid's left column: top-left and bottom-left
            click(slot, 5); // add
            await TICKS(2);
          }
          click(-999, 6); // end: one plank per slot
          await TICKS(12);
        },
      },
      {
        name: 'take-result',
        run: async ({ bot }) => {
          await orNote('take the result', () => bot.clickWindow(0, 0, 0));
          await TICKS(8);
        },
      },
    ],
  },

  // Breaking: the break sound and the break effect reach everyone EXCEPT the breaker. Vanilla emits
  // `Block.spawnDestroyByEntityParticles` as `level.levelEvent(entity, 2001, ...)` (Block),
  // and `ServerLevel.levelEvent` broadcasts it with the source player excluded (ServerLevel,
  // PlayerList). The breaker's client draws its own break from its prediction. The mining
  // progress events (2019/2020, ServerPlayerGameMode) DO reach the digger, so the comparison is
  // the SET of distinct world events: a 2001 sent to the breaker is a new record.
  breaksound: {
    label: 'breaksound: a block break sends the break effect (level event 2001) and sound to the others, not the breaker',
    focus: new Set(['world_event', 'sound_effect', 'block_change', 'acknowledge_player_digging']),
    setCompared: new Set(['world_event']),
    steps: [
      {
        name: 'break-dirt',
        setup: async ({ rc }) => { await blockAndWait(rc, '2 200 0', 'minecraft:dirt'); },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(2, 200, 0), 'dirt');
          await TICKS(20);
        },
      },
      {
        name: 'break-stone',
        setup: async ({ rc, bot }) => {
          await rc.cmds(['give ' + bot.username + ' minecraft:iron_pickaxe']);
          await blockAndWait(rc, '3 200 0', 'minecraft:stone');
        },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(3, 200, 0), 'stone');
          await TICKS(20);
        },
      },
    ],
  },

  // Chest lid: opening and closing a chest is a `block_event` (nmp `block_action`) that reaches every
  // viewer, the opener included: `ChestBlockEntity.signalOpenCount` calls `level.blockEvent(pos, block, 1,
  // viewers)` (ChestBlockEntity), which `ServerLevel.blockEvent` sends as
  // `ClientboundBlockEventPacket` to the players in range (ServerLevel). The viewer count is
  // the parameter: 1 on open, 0 on close. The exact values are compared (setCompared), so an open that
  // reports 0, or a close that never arrives, is a DIFF. The lid sounds (ChestBlockEntity) ride
  // along as `sound_effect`.
  chestlid: {
    label: 'chestlid: open and close a chest in the overworld (block_action lid, exact viewer counts)',
    focus: new Set(['block_action', 'sound_effect', 'open_window', 'close_window']),
    setCompared: new Set(['block_action']),
    steps: chestLidSteps(async (rc, bot) => {
      await rc.cmd('setblock -2 201 0 minecraft:chest');
      await sleep(200);
      await rc.cmd(`tp ${bot.username} -0.9 201 0.5 90 0`);
      await chestInView(bot, new Vec3(-2, 201, 0));
    }, new Vec3(-2, 201, 0)),
  },

  // The same chest in the Nether (`minecraft:the_nether`): the player is moved there by `execute in`, the
  // chest and a platform are built there, and the same open/close is compared. Reaches the same
  // `signalOpenCount` path in another dimension.
  'chestlid-nether': {
    label: 'chestlid-nether: open and close a chest in the Nether (block_action lid, exact viewer counts)',
    focus: new Set(['block_action', 'sound_effect', 'open_window', 'close_window']),
    setCompared: new Set(['block_action']),
    steps: chestLidSteps(async (rc, bot) => {
      await rc.cmds([
        // No player is in the Nether, so its chunks are not loaded: force-load them for the build (vanilla's
        // `forceload`, released in the teardown).
        'execute in minecraft:the_nether run forceload add -16 -16 16 16',
        'execute in minecraft:the_nether run fill -15 59 -15 15 59 15 minecraft:stone',
        'execute in minecraft:the_nether run fill -15 60 -15 15 70 15 minecraft:air',
        'execute in minecraft:the_nether run setblock -2 60 0 minecraft:chest',
        `execute in minecraft:the_nether run tp ${bot.username} -0.9 60 0.5 90 0`,
      ]);
      await sleep(800);
      await chestInView(bot, new Vec3(-2, 60, 0));
    }, new Vec3(-2, 60, 0)),
    teardown: async ({ rc }) => { await rc.cmd('execute in minecraft:the_nether run forceload remove -16 -16 16 16'); },
  },

  // Sound sources (`SoundSource`, `SoundSource`). Every clientbound sound
  // carries the source ordinal of its vanilla call site, and the client picks the volume slider from it:
  // a player's hurt sent as WEATHER follows the weather slider. The families below are the ones the
  // 2026-11-14 audit found wrong — a player's hurt (`Player.getSoundSource()` = PLAYERS), an animal's
  // (`Entity.getSoundSource()` = NEUTRAL), a monster's (`Monster.getSoundSource()` = HOSTILE) and a
  // barrel's open and close (`SoundSource.BLOCKS`, `BarrelBlockEntity`) — plus the two pickup
  // sounds vanilla never sends as packets (`ItemEntity.playerTouch`/`ExperienceOrb.playerTouch` have no
  // `playSound`; the client plays them from `handleTakeItemEntity`), so any such packet on our side is a
  // DIFF. `soundIds` reduces each `sound_effect` to id + category (volume and pitch are drawn randomly
  // per play); the ids are the synced 26.3 `minecraft:sound_event` registry's
  // (`crates/data/assets/registries.json`), which the oracle serves too. The block-break (2001) and door
  // (1006/1007) level events carry no source and ride in the same window as `world_event`.
  soundsrc: {
    label: 'soundsrc: sound source categories (player/animal/monster hurt, barrel, pickups) + break and door events',
    focus: new Set(['sound_effect', 'world_event']),
    setCompared: new Set(['world_event']),
    soundIds: new Set([
      1316, // minecraft:entity.player.hurt
      451,  // minecraft:entity.cow.hurt
      1885, // minecraft:entity.zombie.hurt
      915,  // minecraft:entity.item.pickup
      622,  // minecraft:entity.experience_orb.pickup
      141,  // minecraft:block.barrel.open
      140,  // minecraft:block.barrel.close
    ]),
    steps: [
      {
        name: 'player-hurt',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'time set midnight',
            'gamerule doDaylightCycle false',
            'fill -3 200 -3 3 200 3 minecraft:stone',
            'fill -3 201 -3 3 203 3 minecraft:air',
            `tp ${bot.username} 0.5 201 0.5 0 0`,
          ]);
          await sleep(500);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`damage ${bot.username} 1 minecraft:generic`);
          await TICKS(12);
        },
      },
      {
        name: 'cow-hurt',
        setup: async ({ rc }) => {
          await rc.cmds(['kill @e[type=minecraft:cow]', 'summon minecraft:cow 2.5 201 0.5 {NoAI:1b}']);
          await sleep(300);
        },
        run: async ({ rc }) => {
          await rc.cmd('damage @e[type=minecraft:cow,limit=1,sort=nearest] 1');
          await TICKS(12);
        },
      },
      {
        name: 'zombie-hurt',
        setup: async ({ rc }) => {
          await rc.cmds(['kill @e[type=minecraft:zombie]', 'summon minecraft:zombie 4.5 201 0.5 {NoAI:1b,PersistenceRequired:1b}']);
          await sleep(300);
        },
        run: async ({ rc }) => {
          await rc.cmd('damage @e[type=minecraft:zombie,limit=1,sort=nearest] 1');
          await TICKS(12);
        },
      },
      {
        name: 'pickups',
        setup: async ({ rc, bot }) => {
          await rc.cmds(['clear ' + bot.username, `tp ${bot.username} 0.5 201 0.5 0 0`]);
          await sleep(300);
        },
        run: async ({ rc }) => {
          // `ItemEntity.playerTouch` and `ExperienceOrb.playerTouch` send no sound; the client's
          // `handleTakeItemEntity` plays both. The take packets themselves are not in `focus`.
          await rc.cmd('summon minecraft:item 0.5 201 0.5 {Item:{id:"minecraft:stick",count:1},PickupDelay:0s}');
          await TICKS(12);
          await rc.cmd('summon minecraft:experience_orb 0.5 201 0.5 {Value:1s}');
          await TICKS(12);
        },
      },
      {
        name: 'barrel',
        setup: async ({ rc, bot }) => {
          await rc.cmds(['setblock -2 201 0 minecraft:barrel', `tp ${bot.username} -0.9 201 0.5 90 0`]);
          await sleep(400);
        },
        run: async ({ bot }) => {
          const barrel = bot.blockAt(new Vec3(-2, 201, 0));
          if (!barrel) {
            console.log('   note: the barrel is not loaded — comparing what arrived');
            return;
          }
          await orNote('open the barrel', async () => {
            try {
              await bot.openContainer(barrel);
            } catch (_) {
              await bot.activateBlock(barrel);
            }
          });
          await TICKS(12);
          if (bot.currentWindow) await orNote('close the barrel', () => bot.closeWindow(bot.currentWindow));
          await TICKS(12);
        },
      },
      {
        name: 'break-dirt',
        setup: async ({ rc }) => { await blockAndWait(rc, '-3 200 0', 'minecraft:dirt'); },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(-3, 200, 0), 'dirt');
          await TICKS(20);
        },
      },
      {
        name: 'door',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'setblock -4 201 0 minecraft:oak_door[half=lower,facing=east,hinge=left]',
            'setblock -4 202 0 minecraft:oak_door[half=upper,facing=east,hinge=left]',
            `tp ${bot.username} -3.2 201 0.5 -90 0`,
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          const door = bot.blockAt(new Vec3(-4, 201, 0));
          if (!door) {
            console.log('   note: the door is not loaded — comparing what arrived');
            return;
          }
          await orNote('open the door', () => bot.activateBlock(door));
          await TICKS(10);
          await orNote('close the door', () => bot.activateBlock(door));
          await TICKS(10);
        },
      },
    ],
  },

  // Stuck arrows are stored entity data. `AbstractArrow.onHitEntity` (`AbstractArrow`) does
  // `if (!level.isClientSide && getPierceLevel() <= 0) mob.setArrowCount(getArrowCount() + 1)` on a landed
  // hit, and `setArrowCount` (`LivingEntity`) writes `DATA_ARROW_COUNT_ID` (12), which
  // `SynchedEntityData` broadcasts to the trackers. The player's client never receives its own metadata, so
  // the OBSERVER's copy of the subject is what is compared (`observer: true`), by VALUE (`metadataWatch` 12):
  // a landed arrow leaves exactly one arrow, so one `12:int 1` entry must reach the observer on both servers.
  // A missing entry (the count never written or never synced) is the bug class; the countdown is 580 ticks
  // (`20 * (30 - 1)`, `LivingEntity`), far past the window.
  //
  // The stinger half (index 13, `Bee`) is its own scenario (`beesting` below): a live bee's sting
  // writes it, and that needs `Bee.BeeAttackGoal` (`Bee`) to fly the bee in first.
  stuckarrow: {
    label: 'stuckarrow: a landed arrow leaves arrow_count 1 in the player (set_entity_data 12)',
    focus: new Set(['entity_metadata']),
    observer: true,
    metadataWatch: new Set([12, 13]),
    steps: [
      {
        name: 'arrow-into-body',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            // No shield and no armour: the arrow must land (`hurt` true) for the count to rise.
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:air',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
          ]);
          await sleep(500);
        },
        run: async ({ rc, bot }) => {
          // Same summon shape as `shield_arrow`: a plain arrow flies into the body from 3 blocks west.
          await rc.cmd('summon minecraft:arrow -2.5 201.25 0.5 {Motion:[3.0d,0.0d,0.0d],pickup:0b,damage:2.0d}');
          await TICKS(40);
          // A note, not an assertion: the diff itself is the check (the oracle always sends the entry).
          if (!bot.entity) console.log('   note: the subject entity is gone');
        },
      },
    ],
  },

  // `Bee.BeeAttackGoal` (`Bee`): a bee HURT by a player is angry at it
  // (`BeeHurtByOtherGoal` + `NeutralMob.updatePersistentAnger`), targets it (`BeeBecomeAngryTargetGoal`,
  // `isAngryAt`), flies in and stings (`MeleeAttackGoal` -> `Bee.doHurtTarget`, `Bee`). The
  // sting's client-visible writes are `DATA_FLAGS_ID` (18, bit 4 `HasStung`) and `DATA_ANGER_END_TIME`
  // (19): `setHasStung` dirties 18 and `stopBeingAngry` (`Bee` -> `NeutralMob`)
  // recovers 19 to -1. The subject is the BEE (the step hands its eid to `subject`), so the bot's own view
  // of the bee's metadata is folded and compared by VALUE (`metadataWatch` 18/19).
  //
  // The anger timer is `game_time + PERSISTENT_ANGER_TIME` (400..780) sampled from each server's own
  // entity random, so the two ends differ by construction; the step pins both to the same value with a
  // `/data merge` before the sting (`SynchedEntityData.assignValues` dirties the slot on both sides) and
  // the LAST value inside the window - the -1 the sting leaves - is what the fold compares.
  beeattack: {
    label: 'beeattack: a hurt bee stings and clears its anger (bee metadata 18/19)',
    focus: new Set(['entity_metadata']),
    metadataWatch: new Set([18, 19]),
    steps: [
      {
        name: 'hurt-and-sting',
        // The bee is summoned BEFORE the window: a fresh mob's pairing metadata carries its default
        // slots, and that pairing shape is a separate class (the port sends defaults the oracle omits).
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:air',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
            'summon minecraft:bee 2.5 201 0.5 {Tags:["s"],PersistenceRequired:1b}',
          ]);
          await sleep(500);
        },
        run: async ({ bot, rc, subject }) => {
          const sel = '@e[type=minecraft:bee,tag=s,limit=1]';
          // `HurtByTargetGoal` targets the attacker and `updatePersistentAnger` starts the timer.
          await rc.cmd(`damage ${sel} 1 minecraft:player_attack by ${bot.username}`);
          await TICKS(5);
          // Both servers hold the same anger end from here on: the sting then clears it to -1.
          // The value must be in the FUTURE on each server — `NeutralMob.isAngry` is
          // `angerEndTime > gameTime` (`NeutralMob`) — and the two instances' world clocks
          // differ (each world carries its own `gameTime`), so a small constant lands in the past on a
          // long-running server and the bee then never attacks. 2^31-1 ticks is decades of uptime away.
          await rc.cmd(`data merge entity ${sel} {anger_end_time:2147483647L}`);
          await TICKS(3);
          if (!(await awaitData(rc, sel, 'HasStung', (v) => v === 1, 20000))) {
            throw new Error('beeattack: the bee never stung the player');
          }
          await TICKS(10);
          const bee = nearestNamed(bot, 'bee', 16);
          if (!bee) throw new Error('beeattack: the bee never reached the bot view');
          subject.eid = bee.id;
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=minecraft:bee]');
    },
  },

  // The same sting seen by a SECOND client: `Bee.doHurtTarget`'s `livingTarget.setStingerCount(
  // getStingerCount() + 1)` (`Bee`) writes `DATA_STINGER_COUNT_ID` (13) and `SynchedEntityData`
  // broadcasts it to the trackers. A player never receives its own metadata, so the observer's copy of
  // the subject is what is compared (`observer: true`), by VALUE (`metadataWatch` 13): exactly one
  // `13:int 1` entry must reach the observer on both servers.
  beesting: {
    label: 'beesting: a bee sting leaves stinger_count 1 in the player (observer, 13)',
    focus: new Set(['entity_metadata']),
    observer: true,
    metadataWatch: new Set([13]),
    steps: [
      {
        name: 'sting-the-subject',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'item replace entity ' + bot.username + ' weapon.offhand with minecraft:air',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
            'summon minecraft:bee 2.5 201 0.5 {Tags:["s"],PersistenceRequired:1b}',
          ]);
          await sleep(500);
        },
        run: async ({ bot, rc }) => {
          const sel = '@e[type=minecraft:bee,tag=s,limit=1]';
          await rc.cmd(`damage ${sel} 1 minecraft:player_attack by ${bot.username}`);
          // The countdown half is in `mobs_bee_sting`; here only the one stinger must reach the observer.
          if (!(await awaitData(rc, sel, 'HasStung', (v) => v === 1, 20000))) {
            throw new Error('beesting: the bee never stung the player');
          }
          await TICKS(10);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=minecraft:bee]');
    },
  },

  // -------------------------------------------------------------------------
  // P3: combat sweep (2026-11-23). Each scenario drives the player's own action and
  // compares what the SERVERS put on the wire against the vanilla 26.3 oracle.
  // -------------------------------------------------------------------------

  // Mace smash (`MaceItem`): a falling player (fallDistance > 1.5, not
  // fall-flying) hits with a mace. The bonus per fall distance d is 4d, then 12+2(d-3),
  // then 22+(d-8) (`MaceItem`, fall curve), the impact plays the ground smash
  // level event (2013) and sound, and every living mob within 3.5 blocks of the player
  // other than the target is pushed (`knockback` power 0.7, ×2 above 5 blocks).
  'mace-smash': {
    label: 'mace-smash: falls of 2, 5 and 10 blocks (smash level event, sound, neighbour knockback)',
    shapeOnly: true,
    firstOnly: new Set(['world_event', 'world_particles', 'sound_effect', 'damage_event', 'entity_status', 'entity_velocity']),
    focus: new Set(['world_event', 'sound_effect', 'damage_event', 'entity_velocity']),
    steps: [2, 5, 10].map((fall) => {
      // The bot starts 12 blocks above the platform and falls past a NoAI target
      // (x 1.5) whose feet sit `fall` blocks below the start; the swing lands when the
      // bot's feet reach the target's feet, so the fall distance at the hit is `fall`.
      const start = 212.5;
      const zy = start - fall - 0.5;
      return {
        name: `smash-fall-${fall}`,
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'give ' + bot.username + ' minecraft:mace 1',
            `summon minecraft:zombie 1.5 ${zy} 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}`,
            `summon minecraft:zombie 3.0 ${zy} 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}`,
          ]);
          await sleep(500);
        },
        run: async ({ bot, rc }) => {
          const mace = bot.inventory.items().find((i) => i.name === 'mace');
          if (mace) await orNote('equip the mace', () => bot.equip(mace, 'hand'));
          await rc.cmd(`tp ${bot.username} 0.5 ${start} 0.5 0 0`);
          const target = () => nearestAt(bot, 'zombie', 1.5, 0.5);
          // The `tp` reaches the client a few ticks after RCON returns. Until then the client still sits on the
          // platform, and the fall loop below would end at once and swing with no fall (no smash). Wait for the
          // client to be at the teleport height, then for the fall to reach the target.
          const arrived = Date.now() + 3000;
          while (Date.now() < arrived && bot.entity.position.y < start - 0.5) await sleep(10);
          const until = Date.now() + 8000;
          while (Date.now() < until && bot.entity.position.y > zy + 0.5) await sleep(10);
          await orNote('lookAt target', () => bot.lookAt(new Vec3(1.5, zy + 0.9, 0.5), true));
          const t = target();
          if (t) await orNote('smash', () => bot.attack(t));
          else console.log('   note: the mace target never reached the client');
          await TICKS(30);
        },
      };
    }),
  },

  // Wind charge (`WindChargeItem`, `WindCharge`, `AbstractWindCharge`):
  // thrown at its own feet it bursts on the platform and launches the thrower (radius 1.2,
  // knockback 1.22); thrown at a mob it hits for 1.0 and bursts there.
  'wind-charge': {
    label: 'wind-charge: self launch at the feet, and a direct hit on a mob (burst, 1.0 hit, knockback)',
    shapeOnly: true,
    firstOnly: new Set(['explosion', 'sound_effect', 'world_particles', 'entity_velocity', 'damage_event', 'entity_status', 'spawn_entity']),
    focus: new Set(['explosion', 'sound_effect', 'damage_event', 'entity_status']),
    steps: [
      {
        name: 'self-launch',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'give ' + bot.username + ' minecraft:wind_charge 4',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await orNote('throw at the feet', () => throwAtFeet(bot, 'wind_charge'));
          await TICKS(20);
        },
      },
      {
        name: 'hit-a-zombie',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'give ' + bot.username + ' minecraft:wind_charge 4',
            'summon minecraft:zombie 2.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
        },
        run: async ({ bot }) => {
          const wind = bot.inventory.items().find((i) => i.name === 'wind_charge');
          if (!wind) throw new Error('no wind_charge in the inventory after /give');
          await orNote('equip the wind charge', () => bot.equip(wind, 'hand'));
          await TICKS(4);
          await orNote('look at the zombie', () => bot.lookAt(new Vec3(2.5, 201.9, 0.5), true));
          await TICKS(4);
          bot.activateItem();
          await TICKS(6);
          bot.deactivateItem();
          await TICKS(30);
        },
      },
    ],
  },

  // Trident with loyalty (`TridentItem`, `ThrownTrident`):
  // a held throw of 10+ ticks spawns the trident, it hits the mob, and loyalty returns it
  // to the thrower, who picks it back up.
  'trident-loyalty': {
    label: 'trident-loyalty: a thrown trident hits a mob and returns to the thrower',
    shapeOnly: true,
    firstOnly: new Set(['entity_velocity', 'sound_effect', 'entity_sound_effect', 'spawn_entity', 'entity_status', 'damage_event', 'set_slot']),
    focus: new Set(['spawn_entity', 'damage_event', 'entity_status', 'sound_effect', 'entity_sound_effect']),
    steps: [
      {
        name: 'throw-and-return',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'give ' + bot.username + ' minecraft:trident[enchantments={loyalty:3}] 1',
            'summon minecraft:zombie 3.5 201 0.5 {NoAI:1b,Silent:1b,PersistenceRequired:1b}',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'zombie'))) console.log('   note: the zombie never reached the client');
          const trident = bot.inventory.items().find((i) => i.name === 'trident');
          if (trident) await orNote('equip the trident', () => bot.equip(trident, 'hand'));
          await TICKS(4);
          await orNote('look at the zombie', () => bot.lookAt(new Vec3(3.5, 201.9, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          await orNote('charge the trident', () => bot.activateItem());
          await TICKS(12);
          await orNote('release the trident', () => bot.deactivateItem());
          await TICKS(90);
        },
      },
    ],
  },

  // Riptide in water (`TridentItem`, `Player`): the release
  // pushes the player along its look vector (`player.push`, `Entity`), arms
  // the 20-tick spin and plays the riptide sound. The push reaches trackers only
  // (`ServerEntity.sendChanges`), so the observer is what is compared.
  riptide: {
    label: 'riptide: a release in water pushes the player and plays the riptide sound (observer)',
    focus: new Set(['entity_velocity', 'sound_effect']),
    observer: true,
    teardown: async ({ rc }) => {
      await rc.cmd('setblock 0 201 0 minecraft:stone');
    },
    steps: [
      {
        name: 'riptide-launch',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'effect clear ' + bot.username,
            'give ' + bot.username + ' minecraft:trident[enchantments={riptide:3}] 1',
            'setblock 0 201 0 minecraft:water',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
          const trident = bot.inventory.items().find((i) => i.name === 'trident');
          if (!trident) throw new Error('no trident after /give');
          await orNote('equip the trident', () => bot.equip(trident, 'hand'));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          await orNote('charge the riptide', () => bot.activateItem());
          await TICKS(14);
          await orNote('release the riptide', () => bot.deactivateItem());
          await TICKS(25);
        },
      },
    ],
  },

  // End crystal (`EndCrystal`, `mobs/crystal.rs:167`): a sword hit kills the crystal,
  // which explodes at its centre with power 6.0 (fire false, block interaction), sending the
  // explosion packet with the player's own knockback.
  'end-crystal': {
    label: 'end-crystal: a sword hit detonates the crystal (6.0 explosion, sound, particles)',
    shapeOnly: true,
    firstOnly: new Set(['explosion', 'sound_effect', 'world_particles', 'entity_velocity', 'entity_destroy']),
    focus: new Set(['explosion', 'sound_effect', 'world_particles']),
    steps: [
      {
        name: 'hit-crystal',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'give ' + bot.username + ' minecraft:diamond_sword 1',
            'summon minecraft:end_crystal 2.5 201 0.5 {ShowBottom:0b}',
            'tp ' + bot.username + ' 0.5 201 0.5 90 0',
          ]);
          await sleep(500);
          if (!(await awaitMob(bot, 'end_crystal'))) console.log('   note: the crystal never reached the client');
          const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
          if (sword) await orNote('equip the sword', () => bot.equip(sword, 'hand'));
          await TICKS(4);
          await orNote('look at the crystal', () => bot.lookAt(new Vec3(2.5, 201.9, 0.5), true));
          await TICKS(4);
        },
        run: async ({ bot }) => {
          const crystal = nearestNamed(bot, 'end_crystal', 4);
          if (!crystal) throw new Error('the end crystal is not in reach of the client');
          await orNote('hit the crystal', () => bot.attack(crystal));
          await TICKS(30);
        },
      },
    ],
  },

  // Respawn anchor outside the Nether (`RespawnAnchorBlock`): a charged
  // anchor in an overworld explodes (5.0 blast, bad_respawn_point). With water beside the
  // anchor the anchor cell resists as water (`inWater` → `Blocks.WATER` resistance, `:156-164`).
  'respawn-anchor': {
    label: 'respawn-anchor: overworld blast, dry and with a water source beside the anchor',
    shapeOnly: true,
    firstOnly: new Set(['explosion', 'sound_effect', 'world_particles']),
    focus: new Set(['explosion', 'sound_effect']),
    steps: [
      {
        name: 'dry',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=!player]',
            'kill @e[type=item]',
            'effect clear ' + bot.username,
            'clear ' + bot.username,
            'difficulty normal',
            'gamemode survival ' + bot.username,
            'setblock 3 201 3 minecraft:respawn_anchor[charges=1]',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await anchorUse(bot);
        },
      },
      {
        name: 'water-beside',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'clear ' + bot.username,
            'setblock 3 201 3 minecraft:respawn_anchor[charges=1]',
            'setblock 4 201 3 minecraft:water',
            'tp ' + bot.username + ' 0.5 201 0.5 0 0',
          ]);
          await sleep(500);
        },
        run: async ({ bot }) => {
          await anchorUse(bot);
        },
      },
    ],
  },

  // UhcTravelSweep part 2 (2026-11-23): elytra, firework boost, durability, nether and End portals. Helpers
  // are module-scope functions below `SCENARIOS`. Every scenario runs against the 26.3 oracle; a missed
  // teleport or dimension change throws, so a scenario never passes by doing nothing.
  elytra: {
    label: 'elytra: START_FALL_FLYING and landing; the fall-flying flag (shared flag 7) seen by an observer',
    focus: new Set(['entity_metadata']),
    observer: true,
    metadataWatch: new Set([0]),
    steps: [
      {
        name: 'glide-start',
        setup: async ({ rc, bot }) => { await elytraReady(rc, bot, 240); },
        run: async ({ bot }) => {
          startGliding(bot);
          await TICKS(20);
        },
      },
      {
        name: 'glide-stop',
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(20);
        },
      },
    ],
  },

  'firework-boost': {
    label: 'firework-boost: a rocket used while gliding (attached rocket entity and boost velocity), seen by an observer',
    focus: new Set(['spawn_entity', 'entity_destroy', 'entity_velocity', 'entity_metadata']),
    observer: true,
    metadataWatch: new Set([0]),
    steps: [
      {
        name: 'glide-start',
        setup: async ({ rc, bot }) => { await elytraReady(rc, bot, 240); },
        run: async ({ bot }) => {
          startGliding(bot);
          await TICKS(20);
        },
      },
      {
        name: 'boost',
        setup: async ({ rc, bot }) => { await giveAndEquip(rc, bot, 'firework_rocket'); },
        run: async ({ bot }) => {
          await bot.activateItem();
          await TICKS(20);
        },
      },
      {
        name: 'glide-stop',
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('kill @e[type=minecraft:firework_rocket]'); },
  },

  'elytra-durability': {
    label: 'elytra-durability: one point per 20 gliding ticks, shown in the chest slot',
    focus: new Set(['set_slot', 'entity_equipment', 'set_player_inventory', 'window_items']),
    steps: [
      {
        name: 'glide-start',
        setup: async ({ rc, bot }) => { await elytraReady(rc, bot, 240); },
        run: async ({ rc, bot }) => {
          bot._glideT0 = await gameTime(rc);
          startGliding(bot);
          await TICKS(2);
        },
      },
      {
        // Points fall at gliding ticks 20, 40 and 60 (`LivingEntity.updateFallFlying`). A wall-time `TICKS(60)` put the
        // third point on either side of this window on a loaded host (nextwave27's gate: set_slot 2 then 1 on the
        // oracle, 3 then 0 on ours). Waiting on each server's own clock to 70 ticks after the start holds all three
        // points, and the stop's teleport lands before the fourth (80).
        name: 'glide-70',
        run: async ({ rc, bot }) => { await untilGameTime(rc, bot._glideT0 + 70); },
      },
      {
        name: 'glide-stop',
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(20);
        },
      },
    ],
  },

  'portal-light': {
    label: 'portal-light: flint and steel on the obsidian floor of a 4x5 frame lights the interior',
    focus: new Set(['block_change', 'multi_block_change', 'sound_effect', 'world_event']),
    steps: [
      {
        name: 'light',
        box: [4, 199, 4, 9, 207, 6],
        setup: async ({ rc, bot }) => {
          await buildPortalFrame(rc);
          await giveAndEquip(rc, bot, 'flint_and_steel');
        },
        run: async ({ rc, bot }) => { await lightPortal(rc, bot); },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('fill 6 202 5 7 204 5 minecraft:air'); },
  },

  'portal-cross': {
    label: 'portal-cross: a survival player lights, waits 80 ticks, crosses, builds the return portal and comes back',
    focus: new Set(['respawn', 'login', 'position', 'update_view_position', 'game_state_change', 'sound_effect', 'block_change', 'multi_block_change']),
    steps: [
      {
        name: 'light',
        setup: async ({ rc, bot }) => {
          await netherPocket(rc);
          await buildPortalFrame(rc);
          await giveAndEquip(rc, bot, 'flint_and_steel');
        },
        run: async ({ rc, bot }) => { await lightPortal(rc, bot); },
      },
      {
        name: 'enter-nether',
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 6.5 202 5.5 0 0`);
          await awaitDimension(bot, 'the_nether');
          await TICKS(20);
        },
      },
      {
        name: 'return',
        run: async ({ rc, bot }) => {
          await enterNearestNetherPortal(rc, bot);
          await awaitDimension(bot, 'overworld');
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('fill 6 202 5 7 204 5 minecraft:air');
      await rc.cmd('execute in minecraft:the_nether run forceload remove -16 -16 16 16');
    },
  },

  'portal-items': {
    label: 'portal-items: a dropped item and a pig cross a lit portal (spawn and removal seen from the overworld)',
    focus: new Set(['spawn_entity', 'entity_destroy', 'entity_metadata', 'entity_velocity']),
    steps: [
      {
        name: 'light',
        setup: async ({ rc, bot }) => {
          await netherPocket(rc);
          await buildPortalFrame(rc);
          await giveAndEquip(rc, bot, 'flint_and_steel');
        },
        run: async ({ rc, bot }) => { await lightPortal(rc, bot); },
      },
      {
        name: 'item-cross',
        run: async ({ rc }) => {
          await rc.cmd('summon minecraft:item 6.5 202.5 5.5 {Item:{id:"minecraft:stone",count:1},PickupDelay:0s}');
          await TICKS(40);
        },
      },
      {
        name: 'pig-cross',
        run: async ({ rc }) => {
          await rc.cmd('summon minecraft:pig 6.5 202 5.5 {NoAI:1b,PersistenceRequired:1b}');
          await TICKS(40);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('kill @e[type=!player]');
      await rc.cmd('fill 6 202 5 7 204 5 minecraft:air');
      await rc.cmd('execute in minecraft:the_nether run forceload remove -16 -16 16 16');
    },
  },

  'portal-frame-break': {
    label: 'portal-frame-break: breaking the obsidian frame removes the lit portal cells',
    focus: new Set(['block_change', 'multi_block_change', 'sound_effect', 'world_event', 'acknowledge_player_digging']),
    // The dig sends a destroy-progress event (2019, every fourth tick 2020) per server tick of mining
    // (`ServerPlayerGameMode.tick`), and how many ticks pass between the bot's START and STOP is client timing: nextwave16
    // saw 1507 events on ours against 1506 on the oracle, one more 2019 before the same 2001. The cells the break removes
    // are compared exactly through `block_change`; the events are compared as the set of `{effectId, data}` records.
    setCompared: new Set(['world_event']),
    steps: [
      {
        name: 'light',
        box: [4, 199, 4, 9, 207, 6],
        setup: async ({ rc, bot }) => {
          await buildPortalFrame(rc);
          await giveAndEquip(rc, bot, 'flint_and_steel');
        },
        run: async ({ rc, bot }) => { await lightPortal(rc, bot); },
      },
      {
        name: 'break-frame',
        box: [4, 199, 4, 9, 207, 6],
        setup: async ({ rc, bot }) => { await giveAndEquip(rc, bot, 'diamond_pickaxe'); },
        run: async ({ bot }) => {
          await digOrReport(bot, new Vec3(5, 203, 5), 'break the frame side');
          await TICKS(10);
        },
      },
    ],
  },

  'end-frame': {
    label: 'end-frame: twelve eyes of ender onto end portal frames; the 12th lights the 3x3 end portal',
    focus: new Set(['block_change', 'multi_block_change', 'sound_effect', 'world_event']),
    steps: [
      {
        name: 'eyes-1-11',
        box: [-3, 199, -4, 3, 203, 4],
        setup: async ({ rc, bot }) => {
          await endFrameRing(rc);
          await giveAndEquip(rc, bot, 'ender_eye', 12);
        },
        run: async ({ rc, bot }) => {
          for (const f of endFrames().slice(0, 11)) await placeEye(rc, bot, f);
        },
      },
      {
        name: 'eye-12-activate',
        box: [-3, 199, -4, 3, 203, 4],
        run: async ({ rc, bot }) => {
          await placeEye(rc, bot, endFrames()[11]);
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('fill -2 201 -2 2 201 2 minecraft:air'); await rc.cmd('fill -1 201 -1 1 201 1 minecraft:air'); },
  },

  'end-enter': {
    label: 'end-enter: a player steps into an overworld end portal; the End arrival platform is built',
    focus: new Set(['respawn', 'login', 'position', 'update_view_position', 'game_state_change', 'block_change', 'multi_block_change']),
    steps: [
      {
        name: 'enter-end',
        // The portal is placed INSIDE the window: the transfer and its packets are what the step measures.
        run: async ({ rc, bot }) => {
          await rc.cmd('setblock 0 201 0 minecraft:end_portal');
          await awaitDimension(bot, 'the_end');
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('setblock 0 201 0 minecraft:air'); },
  },

  'end-exit': {
    label: 'end-exit: a player steps into an End exit portal and returns to the overworld (respawn position)',
    focus: new Set(['respawn', 'login', 'position', 'update_view_position', 'game_state_change', 'block_change', 'multi_block_change']),
    steps: [
      {
        name: 'enter-end',
        run: async ({ rc, bot }) => {
          await rc.cmd('setblock 0 201 0 minecraft:end_portal');
          await awaitDimension(bot, 'the_end');
          await TICKS(20);
        },
      },
      {
        name: 'leave-end',
        run: async ({ rc, bot }) => {
          // An End portal under the bot's feet: the End exit back to the overworld. The first
          // exit shows the end credits instead (`EndPortalBlock.entityInside`, EndPortalBlock;
          // `ServerPlayer.showEndCredits` sets `wonGame`, ServerPlayer). The client
          // answers the credits with PERFORM_RESPAWN (action 0), which sends it to the overworld
          // (ServerGamePacketListenerImpl); the scenario does the same.
          await rc.cmd(`execute in minecraft:the_end at ${bot.username} run setblock ~ ~ ~ minecraft:end_portal`);
          await TICKS(20);
          try { bot._client.write('client_command', { action: 0 }); } catch {}
          await awaitDimension(bot, 'overworld');
          await TICKS(20);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('setblock 0 201 0 minecraft:air');
      await rc.cmd('execute in minecraft:the_end run fill -4 46 -4 4 60 4 minecraft:air');
    },
  },

  'end-gateway': {
    label: 'end-gateway: a player steps into an end gateway in the End and is teleported',
    focus: new Set(['respawn', 'position', 'sync_entity_position', 'game_state_change', 'block_change', 'multi_block_change', 'sound_effect', 'world_event', 'block_action']),
    steps: [
      {
        name: 'enter-end',
        run: async ({ rc, bot }) => {
          await rc.cmd('setblock 0 201 0 minecraft:end_portal');
          await awaitDimension(bot, 'the_end');
          await TICKS(20);
        },
      },
      {
        name: 'gateway-teleport',
        run: async ({ rc, bot }) => {
          await rc.cmd(`execute in minecraft:the_end at ${bot.username} run setblock ~ ~ ~ minecraft:end_gateway`);
          await TICKS(40);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('setblock 0 201 0 minecraft:air');
      await rc.cmd('execute in minecraft:the_end run fill -4 46 -4 4 60 4 minecraft:air');
    },
  },

  // --- RedstoneLiveScenarios (wt/redlive, 2026-11-23): redstone and entity behaviour the offline redstone
  // harnesses cannot reach (they run with entities off). Every row is oracle-vs-ours on a dedicated 26.3 oracle.
  // A stone plate is MOBS-sensitive (`BlockSetType`, `PressurePlateBlock`): a player is a LivingEntity.
  'redstone-pressure-plate': {
    label: 'redstone-pressure-plate: a stone plate stepped on and off (powered state, click sounds)',
    focus: new Set(['block_change', 'sound_effect']),
    steps: [
      {
        name: 'step-on-and-off',
        box: [0, 201, 0, 0, 201, 0],
        setup: async ({ rc, bot }) => {
          // The bot must stand OFF the plate when it is placed. A bot standing on it presses it at placement
          // (`BasePressurePlateBlock.entityInside`, `:80-89`), and the release (`scheduleTick` 20 ticks, `:111`)
          // then lands on the window's first tick, so its click_off was captured or missed by a tick.
          await rc.cmd(`tp ${bot.username} 4.5 201 4.5 0 0`);
          await rc.cmd('setblock 0 201 0 minecraft:air');
          await rc.cmd('setblock 0 201 0 minecraft:stone_pressure_plate');
          await TICKS(20);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(40);
          await rc.cmd(`tp ${bot.username} 4.5 201 4.5 0 0`);
          await TICKS(40);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('setblock 0 201 0 minecraft:air'); },
  },

  // The same plate placed UNDER a standing player, then the player moved away in the same console gap (the
  // old setup of `redstone-pressure-plate`, before it stepped the bot off first). Vanilla runs the RCON
  // commands in `runAllTasks` between two ticks (`MinecraftServer`, `:1040`), so the three
  // commands land before the next tick and the plate is never pressed: 5/5 clean. A press here means a tick
  // ran between the placement and the move.
  'redstone-pressure-plate-standing': {
    label: 'redstone-pressure-plate-standing: a plate placed under a standing player, who steps away in the same gap',
    focus: new Set(['block_change', 'sound_effect']),
    steps: [
      {
        name: 'step-on-and-off',
        box: [0, 201, 0, 0, 201, 0],
        setup: async ({ rc, bot }) => {
          // The bot stands on the empty cell, then the plate is placed under it and the bot is moved off in the
          // same console gap (the setup is outside the capture window, as before).
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(20);
          await rc.cmd('setblock 0 201 0 minecraft:air');
          await rc.cmd('setblock 0 201 0 minecraft:stone_pressure_plate');
          await rc.cmd(`tp ${bot.username} 4.5 201 4.5 0 0`);
          await TICKS(20);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(40);
          await rc.cmd(`tp ${bot.username} 4.5 201 4.5 0 0`);
          await TICKS(40);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('setblock 0 201 0 minecraft:air'); },
  },

  // Dispensers and droppers fired by a redstone block above them (`DispenserBlock`). The
  // arrow is `ProjectileDispenseBehavior` (sound 1002), water and bone meal are `filledBucketBehavior` and
  // `BONE_MEAL` (1505 on success), TNT primes a `PrimedTnt` with its sound (`DispenseItemBehavior`),
  // and the dropper spawns an item with the default click (1000) and smoke (2000) events.
  'redstone-dispenser': {
    label: 'redstone-dispenser: a redstone block fires arrow, water bucket, bone meal, TNT; a dropper drops an apple',
    focus: new Set(['block_change', 'world_event', 'spawn_entity', 'sound_effect']),
    // The spawn SET is compared on the dispensed products only (arrow, item, TNT). The one unexplained DIFF
    // (1 in 11, swe-RedLive3) was a WORLD entity far from the platform entering the bot's view during a window:
    // a gravel `falling_block` (objectData 127) at about (116,-10,-73) on ours, and a `chicken` (type 26) on the
    // oracle's arrow step. Neither is a dispenser product, and the spawn packets are not box-scoped.
    spawnTypes: new Set(['arrow', 'item', 'tnt'].map((n) => mcData.entitiesByName[n].id)),
    steps: [
      dispenseStep('dispense-arrow', 'dispenser', 'arrow', 1),
      dispenseStep('dispense-water-bucket', 'dispenser', 'water_bucket', 1),
      dispenseStep('dispense-bone-meal', 'dispenser', 'bone_meal', 1, 'minecraft:wheat[age=0]'),
      dispenseStep('dispense-tnt', 'dispenser', 'tnt', 1),
      dispenseStep('drop-apple', 'dropper', 'apple', 1),
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('fill -4 201 -3 4 203 3 minecraft:air');
      await rc.cmd('kill @e[type=minecraft:tnt]');
    },
  },

  // A lit TNT block: a redstone block above it primes it (`TntBlock.neighborChanged`, the fuse is 80 ticks,
  // `TntBlock` plays the primed sound), and the `PrimedTnt` explodes at fuse 0 (`PrimedTnt`).
  // The explosion's stone is blast resistant (6, above the 4-power rays), but which cells the rays destroy is random
  // (`ServerExplosion.calculateExplodedPositions` draws per ray). Oracle vs oracle measured 557/552 blocks and a different
  // destroyed cell, so the blast is compared as SHAPE and the box keeps only the TNT's own cell: its removal is exact.
  'redstone-tnt-prime': {
    label: 'redstone-tnt-prime: a redstone block primes TNT; the spawn, the primed sound, and the explosion shape',
    shapeOnly: true,
    // The blast breaks random blocks and `block_drops` spawns their item drops, so the spawn SET is noise; the
    // primed TNT itself is the contract.
    spawnTypes: new Set([mcData.entitiesByName.tnt.id]),
    focus: new Set(['block_change', 'sound_effect', 'explosion', 'spawn_entity', 'world_particles']),
    steps: [
      {
        name: 'prime-and-explode',
        box: [0, 201, 0, 0, 201, 0],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'kill @e[type=minecraft:tnt]',
            'setblock 0 202 0 minecraft:air',
            'setblock 0 201 0 minecraft:tnt',
            `tp ${bot.username} 9.5 201 9.5 0 0`,
          ]);
          await TICKS(20);
        },
        run: async ({ rc }) => {
          await rc.cmd('setblock 0 202 0 minecraft:redstone_block');
          await TICKS(100);
        },
      },
    ],
    teardown: async ({ rc }) => {
      await rc.cmd('setblock 0 202 0 minecraft:air');
      await rc.cmd('kill @e[type=minecraft:tnt]');
    },
  },

  // A tripwire string between two hooks, crossed by the bot (`TripWireBlock.entityInside` → `checkPressed`,
  // `TripWireBlock`; the hook pulses with `TripWireHookBlock.emitState`, `:194-205`).
  // The step measures the string's powered state, the hook's attached/powered state and the click sounds.
  'redstone-tripwire': {
    label: 'redstone-tripwire: the bot crosses a string between two hooks (hook state, click on/off)',
    focus: new Set(['block_change', 'sound_effect']),
    steps: [
      {
        name: 'cross-the-string',
        box: [-4, 201, -1, 4, 201, 1],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'fill -4 201 -1 4 201 1 minecraft:air',
            'setblock -3 201 0 minecraft:tripwire_hook[facing=east,attached=false,powered=false]',
            'setblock 3 201 0 minecraft:tripwire_hook[facing=west,attached=false,powered=false]',
            'fill -2 201 0 2 201 0 minecraft:tripwire',
            `tp ${bot.username} 4.5 201 4.5 0 0`,
          ]);
          await TICKS(20);
        },
        run: async ({ rc, bot }) => {
          await rc.cmd(`tp ${bot.username} 0.5 201 0.5 0 0`);
          await TICKS(30);
          await rc.cmd(`tp ${bot.username} 4.5 201 4.5 0 0`);
          await TICKS(30);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('fill -4 201 -1 4 201 1 minecraft:air'); },
  },

  // A chest above a hopper, the hopper feeding a second hopper that feeds a chest. The bot holds the far chest
  // open, so its window shows every `set_slot` the chain writes. Each transfer sets an 8-tick cooldown
  // (`HopperBlockEntity`), and the second hopper's cooldown rules are in `tryMoveInItem` (`:340`).
  'redstone-hopper-chain': {
    label: 'redstone-hopper-chain: chest → hopper → hopper → chest; the far chest window sees each item',
    focus: new Set(['set_slot', 'window_items', 'open_window']),
    steps: [
      {
        name: 'chain-five-diamonds',
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'fill -4 201 -3 4 203 3 minecraft:air',
            'setblock 0 201 0 minecraft:hopper[facing=east]',
            'setblock 1 201 0 minecraft:hopper[facing=east]',
            'setblock 2 201 0 minecraft:chest',
            'setblock 0 202 0 minecraft:chest',
          ]);
          await rc.cmd(`tp ${bot.username} 3.5 201 0.5 90 0`);
          await chestInView(bot, new Vec3(2, 201, 0));
          await TICKS(10);
          await orNote('open the far chest', () => bot.openContainer(bot.blockAt(new Vec3(2, 201, 0))));
          await TICKS(10);
        },
        run: async ({ rc }) => {
          await rc.cmd('item replace block 0 202 0 container.0 with minecraft:diamond 5');
          await TICKS(160);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('fill -4 201 -3 4 203 3 minecraft:air'); },
  },

  // The same chain with a redstone block beside the first hopper: `HopperBlock.neighborChanged` disables the hopper
  // while it is powered (its `enabled` property), so the diamonds wait in the chest above and move once it is released.
  'redstone-hopper-lock': {
    label: 'redstone-hopper-lock: a redstone block locks a hopper (enabled=false); removing it resumes the transfer',
    focus: new Set(['block_change', 'set_slot', 'window_items']),
    steps: [
      {
        name: 'lock-and-release',
        box: [-1, 201, -1, 2, 203, 2],
        setup: async ({ rc, bot }) => {
          await rc.cmds([
            'kill @e[type=item]',
            'fill -4 201 -3 4 203 3 minecraft:air',
            'setblock 0 201 0 minecraft:hopper[facing=east]',
            'setblock 1 201 0 minecraft:chest',
            'setblock 0 202 0 minecraft:chest',
          ]);
          await rc.cmd(`tp ${bot.username} 2.5 201 0.5 90 0`);
          await chestInView(bot, new Vec3(1, 201, 0));
          await TICKS(10);
          await orNote('open the far chest', () => bot.openContainer(bot.blockAt(new Vec3(1, 201, 0))));
          await TICKS(10);
        },
        run: async ({ rc }) => {
          await rc.cmd('setblock 0 201 1 minecraft:redstone_block');
          await TICKS(4);
          await rc.cmd('item replace block 0 202 0 container.0 with minecraft:diamond 5');
          await TICKS(40);
          await rc.cmd('setblock 0 201 1 minecraft:air');
          await TICKS(60);
        },
      },
    ],
    teardown: async ({ rc }) => { await rc.cmd('fill -4 201 -3 4 203 3 minecraft:air'); },
  },
};

/// One dispenser or dropper step: a fresh `block` facing east at (0,201,0) holding `count` of `item`, an optional
/// `target` block at (1,201,0), then a redstone block above it for 12 ticks (`DispenserBlock.neighborChanged`
/// schedules the 4-tick dispense, `DispenserBlock`). The box covers the dispenser cell, the
/// dispensed cell and the spawn point; the wider clear keeps one step's water and entities out of the next.
function dispenseStep(name, block, item, count, target = null) {
  return {
    name,
    box: [-1, 201, -1, 2, 203, 1],
    setup: async ({ rc }) => {
      await rc.cmds([
        'kill @e[type=item]',
        'kill @e[type=minecraft:arrow]',
        'kill @e[type=minecraft:tnt]',
        'fill -4 201 -3 4 203 3 minecraft:air',
        `setblock 0 201 0 minecraft:${block}[facing=east]`,
      ]);
      if (target) await rc.cmd(`setblock 1 201 0 ${target}`);
      await rc.cmd(`item replace block 0 201 0 container.0 with minecraft:${item} ${count}`);
      await TICKS(10);
    },
    run: async ({ rc }) => {
      await rc.cmd('setblock 0 202 0 minecraft:redstone_block');
      await TICKS(12);
      await rc.cmd('setblock 0 202 0 minecraft:air');
      await TICKS(12);
    },
  };
}

/// The nearest entity named `name` standing at feet `(x, z)` (within 0.3 blocks), by the client's own table.
function nearestAt(bot, name, x, z) {
  for (const e of Object.values(bot.entities)) {
    if (e && e !== bot.entity && e.name === name
      && Math.abs(e.position.x - x) < 0.3 && Math.abs(e.position.z - z) < 0.3) return e;
  }
  return null;
}

/// Use a respawn anchor at (3,201,3) with an empty hand (mineflayer's `activateBlock`), then let the
/// blast's packets arrive.
async function anchorUse(bot) {
  const anchor = bot.blockAt(new Vec3(3, 201, 3));
  if (!anchor) throw new Error('the respawn anchor is not loaded on the client');
  await orNote('look at the anchor', () => bot.lookAt(new Vec3(3.5, 201.5, 3.5), true));
  await TICKS(4);
  await orNote('use the anchor', () => bot.activateBlock(anchor));
  await TICKS(30);
}

// `relabelStepAliases(packets)`: renumber every `e<N>`/`u<N>` alias inside one folded step by its first
// appearance, so two sessions whose session-wide alias counters differ compare on identity, not number.
function relabelStepAliases(packets) {
  const seen = new Map();
  const text = JSON.stringify(packets).replace(/"([eu])(\d+)"/g, (m, p, n) => {
    const key = p + n;
    if (!seen.has(key)) seen.set(key, `${p}${seen.size + 1}`);
    return `"${seen.get(key)}"`;
  });
  return JSON.parse(text);
}

// ---------------------------------------------------------------------------
// One scenario on one server
// ---------------------------------------------------------------------------
async function runScenario(ep, scenarioName, botName) {
  const scenario = SCENARIOS[scenarioName];
  if (process.env.PD_TRACE) console.log(`   trace-session ${ep.host}:${ep.port} ${scenarioName}`);
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const session = new P.Session();
  const rec = recorder(session);
  const bot = await connect(ep, botName, rec.onPacket);
  const timeline = [];
  // An `observer` scenario runs the actions on `bot` but compares the packets a
  // SECOND client receives about it. Vanilla never sends the local player its
  // own `entity_update_attributes`/`entity_metadata`: sprint state, pose and
  // attributes are only visible to other players, so a self-view diff of those
  // packets can only ever be empty (and would pass vacuously).
  let observer = null;
  let obsRec = null;
  if (scenario.observer) {
    const obsSession = new P.Session();
    obsRec = recorder(obsSession);
    observer = await connect(ep, `${botName}o`.slice(0, 16), obsRec.onPacket);
    await observer.waitForChunksToLoad();
  }
  // `peer`: a second survival player a scenario can spectate. It is not
  // recorded; its packets reach the subject only as ordinary world traffic.
  let peer = null;
  if (scenario.peer) {
    peer = await connect(ep, `${botName}p`.slice(0, 16), () => {});
    await peer.waitForChunksToLoad();
  }
  try {
    await bot.waitForChunksToLoad();
    await platform(rc, botName);
    await clearInventory(rc, botName);
    // `--freeze`: the platform already pins advance_time off, random ticks 0
    // and time 6000; this additionally freezes the game-element tick so the
    // window sees only command-driven packets. Unfrozen in `finally` below,
    // before teardown (which may need ticks to settle).
    if (FREEZE) await rc.cmd('tick freeze');
    // The observer goes onto the platform only once `platform()` has laid its floor. Teleported earlier, it fell
    // through the air while the floor was still arriving, and on the oracle it died: the respawn re-paired the
    // subject into the sprint-stop window (2026-11-25 triage).
    if (observer) {
      await rc.cmd(`tp ${observer.username} 6 201 6 0 0`);
      await waitObserverStanding(observer, 6, 201, 6);
      await waitObserverEntity(observer, bot.entity.id, true);
    }
    // The observer's session numbers entities in the order it first sees them,
    // which differs between two runs. Its raw eid for the subject is stable
    // within a run, but `P.frame` has already rewritten `entityId` to that
    // session's ALIAS, so fold must be given the alias: comparing the records'
    // aliased `entityId` against the raw eid matched nothing, and every observer
    // step was empty (a vacuous PASS). `entityAlias` returns the observer's
    // existing alias for the subject (it has been in view since the join).
    const subjectEid = scenario.observer ? obsRec.session.entityAlias(bot.entity.id) : null;
    const recOpts = {
      // `metadataWatch` (Poses) records the VALUES of a watch list and takes
      // precedence; `metadataKeys` records only `key:type`. A scenario that sets
      // either must also be able to ask for `healthSummary` (the P1 healing
      // scenarios), so both option groups ride together.
      ...(scenario.metadataWatch
        ? { metadataWatch: scenario.metadataWatch }
        : { metadataKeys: !!scenario.metadataKeys }),
      // `skipSelfMetadata`: drop the bot's own entity_metadata (its health, its main hand): timing and client noise,
      // not the mob under test (see `lib/packets.js` `frame`).
      skipSelfMetadata: !!scenario.skipSelfMetadata,
      healthSummary: !!scenario.healthSummary,
      dropAnchor: scenario.dropAnchor || null,
      clock: !!scenario.clock,
      // `blockStateOf`: how a `block_change` state id becomes comparable inside a
      // step's `box` (see `P.frame`). A scenario whose placements set properties
      // vanilla rolls at random must normalise them, or two runs against the SAME
      // server differ by construction.
      blockStateOf: scenario.blockStateOf || null,
      // `spawnScoped`: compare only the packets addressed to the entities this
      // step spawns, renamed to their spawn ordinal (see `end`). A window that
      // summons mobs also carries metadata for whatever else was in view.
      // An object form (`{ at: [[x,y,z], …] }`) also pins the spawns to the feet
      // positions the step summons at, which drops the world's own spawns.
      spawnScoped: scenario.spawnScoped || false,
    };
    for (const step of scenario.steps) {
      // `setup` runs BEFORE the capture window opens. Both servers answer a
      // `/setblock`/`/give`/`/time` with packets of its own, and a window that
      // opened first compared that reply traffic — which is exactly the
      // platform-churn noise the `focus` list exists to exclude, arriving at a
      // send-time determined by when the tick loop happened to flush it. The
      // scenario is about what the SERVER says in answer to the player, so the
      // world is arranged first and then the window opens.
      if (step.setup) await step.setup({ bot, rc, session, observer, peer });
      // A step may scope its `block_change` comparison to a box
      // (`[x1, y1, z1, x2, y2, z2]`, see `P.frame`): outside it, every loaded
      // world keeps changing blocks on its own schedule (fluid settling in a
      // freshly generated chunk, a random tick, a mob's path), and those cells
      // are not what the step is about.
      const stepOpts = step.box ? { ...recOpts, box: step.box } : recOpts;
      if (obsRec) obsRec.start(`${step.name} (observer)`, stepOpts);
      rec.start(step.name, stepOpts);
      const before = H.getDecodeErrors().length;
      // `run` fills `subject` when the step names its subject (the stepped-slide stand).
      const subject = {};
      await step.run({ bot, rc, rec, session, observer, subject, peer });
      const endOpts = {
        selfOnly: !!scenario.selfOnly,
        selfOnlyTypes: scenario.selfOnlyTypes || null,
        keepSpawnTypes: scenario.keepSpawnTypes || null,
        healthSummary: !!scenario.healthSummary,
        ignore: scenario.ignore || null,
        spawnTypes: scenario.spawnTypes || null,
        skip: step.skip
          ? new Set([...(scenario.skip || []), ...step.skip])
          : scenario.skip || null,
        firstOnly: scenario.firstOnly || null,
        lastOnly: scenario.lastOnly || null,
        shapeOnly: !!scenario.shapeOnly && !process.env.PACKET_DIFF_VALUES,
        setCompared: scenario.setCompared || null,
        soundIds: scenario.soundIds || null,
        playerInfoGameModeOnly: !!scenario.playerInfoGameModeOnly,
        // A subject the step named compares on that entity alone (fold's `onlyEntity`), so the world's own
        // mobs wandering through the window are not part of the comparison.
        ...(subject.eid !== undefined && !scenario.metadataOfSubject ? { onlyEntity: session.entityAlias(subject.eid) } : {}),
        // `metadataOfSubject`: only the subject's own entity_metadata is compared; every other packet keeps the whole-world scope.
        ...(subject.eid !== undefined && scenario.metadataOfSubject ? { metadataEntity: session.entityAlias(subject.eid) } : {}),
      };
      rec.end(scenario.focus || null, endOpts);
      if (obsRec) obsRec.end(scenario.focus || null, { ...endOpts, onlyEntity: subjectEid });
      timeline.push({ name: step.name, decodeErrors: H.getDecodeErrors().length - before });
    }
    // With an observer, its view REPLACES the subject's own: a player is never
    // sent its own pose, sprint flags or attributes (verified against the
    // oracle), and the streaming/metadata traffic it does get is unrelated
    // noise. The self steps are kept in the report as context, not compared.
    const steps = obsRec ? obsRec.steps : rec.steps;
    return { ok: true, steps, contextSteps: rec.steps, timeline, decodeErrors: H.getDecodeErrors() };
  } finally {
    if (FREEZE && rc) {
      try { await rc.cmd('tick unfreeze'); } catch (_) { /* best effort */ }
    }
    // A scenario that leaves a hazard in the shared world (a lava pool, a shrunken
    // border) undoes it AFTER every window closed, so the next scenario (and, on the
    // shared oracle, the next gate) does not start inside it. In `finally`: a scenario
    // that failed mid-way left the hazard just the same.
    if (scenario.teardown && rc) {
      try {
        await scenario.teardown({ rc, bot });
      } catch (e) {
        console.log(`   note: ${scenarioName} teardown failed (${String(e.message || e).slice(0, 120)})`);
      }
    }
    for (const b of [observer, peer, bot]) {
      if (!b) continue;
      try { b.quit(); } catch (_) { /* already gone */ }
    }
    await sleep(400);
  }
}


/// The day clock's advance rate from a `clock` step's raw frames, in ticks per
/// WALL second.
///
/// The packet is `ClientboundSetTimePacket`: `age` (the world age) plus a map of
/// `ClockNetworkState {totalTicks, partialTick, rate}` per world clock
/// (`ClientboundSetTimePacket`, `ClockNetworkState`).
/// The day/night the client draws reads `totalTicks` of the `overworld` clock, so
/// that is what is measured — not `age`, which advances even while
/// `advance_time` is off (`ServerLevel.tickTime` is constructed `true` for the
/// overworld, `MinecraftServer`).
///
/// Two conflation traps this avoids:
///  * `totalTicks` is a VAR_LONG, which nmp hands over as a BigInt or as an
///    `[hi, lo]` pair depending on the path — `longOf` normalises both.
///  * `clockUpdates` is a MAP serialised as a count + entries, and vanilla only
///    lists a clock when its state CHANGED (`ServerClockManager.modifyClock`,
///    `:113-120`); the periodic 20-tick resend carries an EMPTY map
///    (`MinecraftServer.forceGameTimeSynchronization`, `:1158-1163`). So the
///    samples are the frames that do carry the overworld entry.
function clockRate(steps) {
  const frames = (steps[0] && steps[0].clockFrames) || [];
  const samples = [];
  for (const f of frames) {
    if (f.name !== 'update_time' || !f.data) continue;
    const updates = Array.isArray(f.data.clockUpdates) ? f.data.clockUpdates : [];
    // `minecraft:overworld` is the day clock the client draws; `the_end` also
    // ticks at rate 1 (`data/minecraft/world_clock/{overworld,the_end}.json`).
    // A single-entry map is taken as the day clock either way, so a server that
    // ships only one clock still measures rather than silently reporting
    // "unmeasured".
    const entry = updates.find((u) => u && u.id === WORLD_CLOCK_OVERWORLD)
      || (updates.length === 1 ? updates[0] : null);
    if (!entry) continue;
    const ticks = P.longOf(entry.totalTicks);
    if (ticks === null) continue;
    samples.push({ t: f.t, ticks });
  }
  if (samples.length < 2) return { samples: samples.length, rate: null, dTicks: 0, dtMs: 0 };
  const first = samples[0];
  const last = samples[samples.length - 1];
  const dtMs = last.t - first.t;
  const dTicks = last.ticks - first.ticks;
  // The rate is the MEDIAN of the per-interval rates, not the endpoint slope.
  // Endpoint subtraction is destroyed by a single reset or wrap: the first
  // oracle-vs-oracle run of this scenario reported -62 ticks/s from 62 samples
  // that were advancing all along, because one sample still carried the clock
  // value from before the step's own `time set 1000`. One bad interval must not
  // decide the verdict for sixty good ones — and a genuinely doubled clock
  // doubles every interval, so the median still catches it.
  const rates = [];
  for (let i = 1; i < samples.length; i++) {
    const dt = samples[i].t - samples[i - 1].t;
    if (dt <= 0) continue;
    rates.push(((samples[i].ticks - samples[i - 1].ticks) / (dt / 1000)));
  }
  rates.sort((a, b) => a - b);
  const median = rates.length ? rates[Math.floor(rates.length / 2)] : null;
  return { samples: samples.length, intervals: rates.length, dtMs, dTicks, rate: median };
}

/// Whether two measured clock rates agree. Vanilla advances 20 ticks per second
/// (one `ClockInstance.tick` per server tick at 20 TPS with `rate` 1.0,
/// `ServerClockManager`). The tolerance is 10 % with a 1 tick/s
/// floor: a doubled clock (2x) or a frozen one (0x) clears it by a wide margin,
/// while slow-tick jitter on a loaded box does not.
function clockRatesAgree(oracleRate, oursRate) {
  if (oracleRate === null || oursRate === null) return false;
  return Math.abs(oursRate - oracleRate) <= Math.max(1, Math.abs(oracleRate) * 0.1);
}

/// A scenario declares the packet types it is about (`focus`). If the ORACLE
/// sent none of them, the scenario proved nothing: it is a FAIL, not a PASS.
/// This is the guard that matters most — the first version of this harness
/// "passed" the sprint scenario while capturing zero relevant packets, which is
/// exactly the false confidence the playtest exposed.
///
/// Returns `{ seen, missed }`: `seen` is what the oracle actually sent (reported
/// so a narrower-than-intended scenario is visible), `missed` is what it did
/// not. Only an entirely empty `seen` fails: a focus list may name a packet
/// type a *correct* server has no reason to send in that step.
function coverage(oracleSteps, focus) {
  const all = new Set();
  for (const step of oracleSteps) for (const name of Object.keys(step.packets)) all.add(name);
  if (!focus) return { seen: [...all].sort(), missed: [] };
  const seen = [...focus].filter((name) => all.has(name));
  const missed = [...focus].filter((name) => !all.has(name));
  return { seen, missed };
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
function show(value) {
  const s = JSON.stringify(value);
  return s && s.length > 400 ? s.slice(0, 400) + '…' : s;
}

// Offline harness checks, run before any server is touched. A harness regression otherwise shows up as a scenario DIFF
// (nextwave22's `lava`: a lost `selfOnly` filter) or as a row that silently compares nothing (a packet name the 26.3
// protocol does not have). Exit 2, "could not run", like any other harness failure.
function libSelftests() {
  const { spawnSync } = require('child_process');
  for (const file of ['lib/packets_selftest.js', 'lib/packet_names_selftest.js']) {
    const r = spawnSync(process.execPath, [path.join(__dirname, file)], { encoding: 'utf8' });
    if (r.status !== 0) {
      console.error(`packet-diff: harness selftest ${file} failed (exit ${r.status}):\n${(r.stdout || '') + (r.stderr || '')}`);
      process.exit(2);
    }
  }
}

async function main() {
  if (LIST) {
    for (const name of Object.keys(SCENARIOS)) console.log(name);
    return;
  }
  libSelftests();
  const names = only.length ? only : Object.keys(SCENARIOS);
  const report = {
    oracle: `${ORACLE.host}:${ORACLE.port}`, ours: `${OURS.host}:${OURS.port}`, scenarios: [],
    seed: SEED, pinned: PIN, freeze: FREEZE,
    firstDivergenceByScenario: {},
  };
  let failures = 0;
  console.log(`packet-diff: oracle ${ORACLE.host}:${ORACLE.port}, ours ${OURS.host}:${OURS.port}`);
  for (let i = 0; i < names.length; i++) {
    const name = names[i];
    if (!SCENARIOS[name]) { console.log(` unknown scenario ${name}`); failures++; continue; }
    // A fresh name per scenario *and per run* by default: saved player data
    // would otherwise leak inventory across runs on either server. `--pin`
    // (the unified runner) trades that freshness for reproducibility: the
    // name derives from the seed and the scenario index, never the clock.
    const botName = PIN
      ? pinnedBotName(i)
      : `Pd${String(i).padStart(2, '0')}${String(Date.now() % 1000).padStart(3, '0')}`.slice(0, 16);
    const entry = { scenario: name, label: SCENARIOS[name].label, bot: botName };
    if (SCENARIOS[name].clientLimited) entry.clientLimited = SCENARIOS[name].clientLimited;
    const t0 = Date.now();
    try {
      const oracle = await runScenario(ORACLE, name, botName);
      const ours = await runScenario(OURS, name, botName);
      // `selfCompare` scenarios also diff the SUBJECT's own stream
      // (`contextSteps`): subject-only packets (`respawn`, `abilities`,
      // `entity_effect`) never reach the observer, so without it coverage
      // reads them as "the oracle never sent" and the diff is blind to a
      // missing `respawn` or a wrong `update_health`.
      const oracleSelf = SCENARIOS[name].selfCompare ? (oracle.contextSteps || []) : [];
      const oursSelf = SCENARIOS[name].selfCompare ? (ours.contextSteps || []) : [];
      const covered = coverage([...oracle.steps, ...oracleSelf], SCENARIOS[name].focus);
      entry.covered = covered.seen;
      if (covered.missed.length) entry.notSentByOracle = covered.missed;
      if (!covered.seen.length) {
        entry.ok = false;
        entry.uncoveredPackets = covered.missed;
        failures++;
        console.log(` EMPTY ${name}: the oracle sent none of ${covered.missed.join(', ')} — the scenario proved nothing`);
        report.scenarios.push(entry);
        await sleep(500);
        continue;
      }
      const diffs = [];
      // `shapeOnly` scenarios (the P2 event scenarios) compare ONE union per
      // scenario, not per step.
      //
      // Why: which step window an event lands in is a timing artefact. A hit
      // whose `damage_event` arrives two ticks late falls into the next window,
      // so a per-step comparison reports "damage_event missing" in step 1 and
      // "damage_event extra" in step 2 — for the SAME server, twice (which is
      // exactly what the control runs showed). What the UHC loop needs is: for
      // this whole scripted interaction, did the client get the packet types,
      // with the right shapes? So the steps' folded packets are merged and the
      // union is compared once.
      if (SCENARIOS[name].shapeOnly) {
        const union = (steps) => {
          const merged = {};
          for (const step of steps) {
            for (const [pname, value] of Object.entries(step.packets)) {
              if (!(pname in merged)) merged[pname] = [];
              const list = Array.isArray(value) ? value : [value];
              for (const record of list) {
                if (!merged[pname].some((r) => JSON.stringify(r) === JSON.stringify(record))) {
                  merged[pname].push(record);
                }
              }
            }
          }
          return merged;
        };
        const d = P.diffStep(union(oracle.steps), union(ours.steps));
        if (d.differs) diffs.push({ step: '(whole scenario)', ...d });
      } else
      // `clock` scenarios: compare the RATE the server advances its day clock,
      // not the packet stream. `update_time` carries absolute values, and the
      // normaliser scrubs them (the two worlds are unrelated), so the folded
      // streams can only ever differ in packet COUNT — which a doubled clock
      // does not even change (the cadence is fixed at every 20 ticks,
      // `MinecraftServer`). The rate is the whole point.
      if (SCENARIOS[name].clock) {
        const ro = clockRate(oracle.steps);
        const ru = clockRate(ours.steps);
        entry.oracleClock = ro;
        entry.oursClock = ru;
        if (ro.rate === null || ru.rate === null) {
          entry.ok = false;
          diffs.push({ step: 'clock', clockUnmeasured: { oracle: ro, ours: ru } });
        } else if (!clockRatesAgree(ro.rate, ru.rate)) {
          entry.ok = false;
          diffs.push({ step: 'clock', rateMismatch: { oracle: ro, ours: ru } });
        }
        entry.oracleDecodeErrors = oracle.decodeErrors.length;
        entry.oursDecodeErrors = ours.decodeErrors.length;
        entry.diffs = diffs;
        if (process.env.PACKET_DIFF_DUMP) {
          entry.oracleSteps = oracle.steps;
          entry.oursSteps = ours.steps;
        }
        entry.seconds = Math.round((Date.now() - t0) / 100) / 10;
        entry.ok = entry.ok !== false && diffs.length === 0 && ours.decodeErrors.length === 0;
        if (!entry.ok) failures++;
        report.scenarios.push(entry);
        const fmt = (r) => (r.rate === null ? 'unmeasured' : `${r.rate.toFixed(2)}/s`);
        console.log(`${entry.ok ? ' PASS' : ' DIFF'} ${name}  (${entry.seconds}s) ` +
          `ours ${ru.dTicks} ticks in ${ru.dtMs} ms (${fmt(ru)}), oracle (${fmt(ro)})`);
        for (const d of diffs) console.log(`   ${d.rateMismatch ? 'clock rate mismatch' : 'clock'} ${show(d)}`);
        if (ours.decodeErrors.length) {
          for (const e of ours.decodeErrors.slice(0, 6)) console.log(`   DECODE-ERROR ours: ${e.packet}  ${String(e.error).slice(0, 200)}`);
        }
        await sleep(500);
        continue;
      }
      for (let s = 0; SCENARIOS[name].shapeOnly ? false : s < Math.max(oracle.steps.length, ours.steps.length); s++) {
        const a = oracle.steps[s];
        const b = ours.steps[s];
        if (!a || !b) { diffs.push({ step: a ? a.name : b.name, missingStep: !a ? 'oracle' : 'ours' }); continue; }
        // `relabelAliases`: each side numbers entities in the order its own session first saw them, so a
        // world with more earlier entities shifts every alias (e16 vs e8 for one entity). Relabel by first
        // appearance inside this step before comparing; the packet content is untouched.
        const pa = SCENARIOS[name].relabelAliases ? relabelStepAliases(a.packets) : a.packets;
        const pb = SCENARIOS[name].relabelAliases ? relabelStepAliases(b.packets) : b.packets;
        const d = P.diffStep(pa, pb);
        if (d.differs) diffs.push({ step: a.name, ...d });
        // `dropAnchor`: the drops' offsets from the mob (raw positions, see the recorder).
        if (SCENARIOS[name].dropAnchor && JSON.stringify(a.dropOffsets || []) !== JSON.stringify(b.dropOffsets || [])) {
          diffs.push({ step: a.name, dropOffsets: { oracle: a.dropOffsets || [], ours: b.dropOffsets || [] } });
        }
      }
      // `selfCompare`: the same per-step diff on the subject's own recorded
      // stream (`contextSteps` — every step the subject's client saw, folded
      // with the same focus). Step names get a `[self]` suffix so a report
      // line names WHICH view diverged.
      for (let s = 0; s < Math.max(oracleSelf.length, oursSelf.length); s++) {
        const a = oracleSelf[s];
        const b = oursSelf[s];
        if (!a || !b) { diffs.push({ step: `${a ? a.name : b.name} [self]`, missingStep: !a ? 'oracle' : 'ours' }); continue; }
        const pa = SCENARIOS[name].relabelAliases ? relabelStepAliases(a.packets) : a.packets;
        const pb = SCENARIOS[name].relabelAliases ? relabelStepAliases(b.packets) : b.packets;
        const d = P.diffStep(pa, pb);
        if (d.differs) diffs.push({ step: `${a.name} [self]`, ...d });
      }
      const decode = [...oracle.decodeErrors, ...ours.decodeErrors].filter((e) => e && e.packet);
      entry.oracleDecodeErrors = oracle.decodeErrors.length;
      entry.oursDecodeErrors = ours.decodeErrors.length;
      entry.diffs = diffs;
      if (process.env.PACKET_DIFF_DUMP) {
        entry.oracleSteps = oracle.steps;
        entry.oursSteps = ours.steps;
        // A `selfCompare` scenario also diffs the subject's own stream, so its records
        // have to be in the dump or a `[self]` diff names a step whose packets the
        // report does not carry.
        entry.oracleSelfSteps = oracleSelf;
        entry.oursSelfSteps = oursSelf;
      }
      entry.seconds = Math.round((Date.now() - t0) / 100) / 10;
      entry.ok = diffs.length === 0 && ours.decodeErrors.length === 0;
      if (!entry.ok) failures++;
      const tag = entry.ok ? ' PASS' : ' DIFF';
      if (entry.clientLimited) console.log(`  note: ${name} is client-limited — ${entry.clientLimited}`);
      const cov = entry.covered.length ? entry.covered.join('+') : 'nothing';
      const gap = entry.notSentByOracle && entry.notSentByOracle.length ? ` [oracle never sent: ${entry.notSentByOracle.join(', ')}]` : '';
      console.log(`${tag} ${name}  (${entry.seconds}s, ${oracle.steps.length} steps; compared ${cov})${gap}`);
      for (const d of diffs) {
        console.log(`   step ${d.step}:` +
          (d.missing ? `\n     missing (oracle only): ${d.missing.join(', ')}` : '') +
          (d.extra ? `\n     extra (ours only): ${d.extra.join(', ')}` : '') +
          (d.dropOffsets ? `\n     drop offsets from the mob: oracle ${JSON.stringify(d.dropOffsets.oracle)} ours ${JSON.stringify(d.dropOffsets.ours)}` : '') +
          (d.fields ? Object.keys(d.fields).map((k) => `\n     field ${k}: ${VERBOSE ? JSON.stringify(d.fields[k]) : show(d.fields[k][0])}`).join('') : ''));
      }
      if (!entry.ok && diffs.length) {
        // The step windows' folded packets of a diverging scenario, on both sides: a failed gate keeps only its log and
        // this report, and "spawn_entity len 2 vs 1" alone does not say WHICH extra entity arrived in which window
        // (nextwave52 and nextwave56's `bow`). A passing scenario carries none of it.
        entry.oracleSteps = oracle.steps;
        entry.oursSteps = ours.steps;
        for (const [side, steps] of [['oracle', oracle.steps], ['ours', ours.steps]]) {
          for (const st of steps) console.log(`   ${side} step ${st.name}: ${JSON.stringify(st.packets).slice(0, 900)}`);
        }
      }
      if (ours.decodeErrors.length) {
        for (const e of ours.decodeErrors.slice(0, 6)) console.log(`   DECODE-ERROR ours: ${e.packet}  ${String(e.error).slice(0, 200)}`);
      }
      if (oracle.decodeErrors.length) {
        for (const e of oracle.decodeErrors.slice(0, 6)) console.log(`   DECODE-ERROR oracle: ${e.packet}  ${String(e.error).slice(0, 200)}`);
      }
      void decode;
    } catch (e) {
      entry.ok = false;
      entry.error = String(e.message || e).slice(0, 500);
      failures++;
      console.log(` FAIL ${name}: ${entry.error}`);
    }
    report.scenarios.push(entry);
    await sleep(500);
  }
  // Per-scenario first divergence, lifted to a stable place in the report
  // so tools (the unified runner's minimizer/report) never have to know
  // which of the three push sites above recorded a given scenario.
  for (const entry of report.scenarios) {
    entry.firstDivergence = entry.diffs && entry.diffs.length
      ? entry.diffs[0]
      : (entry.error ? { error: entry.error } : null);
    report.firstDivergenceByScenario[entry.scenario] = entry.firstDivergence;
  }
  if (JSON_OUT) {
    fs.mkdirSync(path.dirname(JSON_OUT), { recursive: true });
    fs.writeFileSync(JSON_OUT, JSON.stringify(report, null, 1));
    console.log(`report: ${JSON_OUT}`);
  }
  const total = report.scenarios.reduce((n, s) => n + (s.seconds || 0), 0);
  console.log(`packet-diff: ${report.scenarios.length} scenarios, ${failures} divergent, ${Math.round(total)}s of scenario time`);
  process.exit(failures ? 1 : 0);
}

/// `--selftest`: prove the clock comparator offline, with no server.
///
/// `daycycle60`'s whole value is that it catches a DOUBLED clock, and the
/// regression that matters (`3c7198f6`) is a pure arithmetic difference in what
/// `totalTicks` reports. This feeds `clockRate` synthetic frames at 20 ticks/s
/// and at 40 ticks/s (the doubled rate exactly as `day_time_wire` produced it,
/// `time_of_day + tick_count`) and then checks `clockRatesAgree`, so the
/// comparator itself is under test even when only one server binary is around.
function selftest() {
  const assert = require('assert');
  // The native 26.3 spawn packet calls its head rotation `headPitch`.
  // Like yaw/pitch it varies with the AI look tick, even oracle-vs-oracle.
  assert.deepEqual(P.scrub({ type: 143, headPitch: 2 }), { type: 143 });
  assert.notDeepEqual(P.scrub({ type: 143 }), P.scrub({ type: 158 }), 'replacement type remains exact');
  const frameAt = (t, ticks, id = WORLD_CLOCK_OVERWORLD) => ({
    t, name: 'update_time', data: { age: [0, t], clockUpdates: [{ id, totalTicks: ticks, partialTick: 0, rate: 1 }] },
  });
  // 20 ticks/s over 60 s of wall time, sampled once a second (the scenario's
  // cadence), plus a BigInt and an [hi, lo] payload to cover `longOf`'s paths.
  const atRate = (perSecond, seconds) => {
    const frames = [];
    for (let i = 0; i <= seconds; i++) frames.push(frameAt(i * 1000, i * perSecond));
    return [{ name: 'cycle-60s', clockFrames: frames }];
  };
  const vanilla = clockRate(atRate(20, 60));
  assert.ok(Math.abs(vanilla.rate - 20) < 1e-9, `vanilla rate ${vanilla.rate}`);
  assert.equal(vanilla.samples, 61);
  assert.ok(clockRatesAgree(vanilla.rate, vanilla.rate), 'identical rates must agree');

  const doubled = clockRate(atRate(40, 60));
  assert.ok(Math.abs(doubled.rate - 40) < 1e-9, `doubled rate ${doubled.rate}`);
  assert.ok(!clockRatesAgree(vanilla.rate, doubled.rate), 'a doubled clock MUST be caught');

  const frozen = clockRate(atRate(0, 60));
  assert.equal(frozen.rate, 0);
  assert.ok(!clockRatesAgree(vanilla.rate, frozen.rate), 'a frozen clock MUST be caught');

  // Slow-tick jitter stays a PASS: 19.2 ticks/s is 4 % under 20.
  assert.ok(clockRatesAgree(vanilla.rate, clockRate(atRate(19.2, 60)).rate), 'jitter must not be a DIFF');
  // 10 % tolerance boundary: 22.1/s is 10.5 % over and must fail.
  assert.ok(!clockRatesAgree(vanilla.rate, clockRate(atRate(22.1, 60)).rate), 'the tolerance edge must hold');

  // The long encodings: a BigInt and an [hi, lo] pair must read the same.
  const bigint = clockRate([{ clockFrames: [
    { t: 0, name: 'update_time', data: { clockUpdates: [{ id: 0, totalTicks: 1000n, partialTick: 0, rate: 1 }] } },
    { t: 1000, name: 'update_time', data: { clockUpdates: [{ id: 0, totalTicks: 1020n, partialTick: 0, rate: 1 }] } },
  ] }]);
  assert.ok(Math.abs(bigint.rate - 20) < 1e-9, `bigint rate ${bigint.rate}`);
  const pair = clockRate([{ clockFrames: [
    { t: 0, name: 'update_time', data: { clockUpdates: [{ id: 0, totalTicks: [0, 1000], partialTick: 0, rate: 1 }] } },
    { t: 1000, name: 'update_time', data: { clockUpdates: [{ id: 0, totalTicks: [0, 1020], partialTick: 0, rate: 1 }] } },
  ] }]);
  assert.ok(Math.abs(pair.rate - 20) < 1e-9, `pair rate ${pair.rate}`);

  // One reset/wrap sample must not decide the verdict: 20/s throughout, with a
  // single stale jump in the middle, still reads 20/s (the -62/s the first
  // oracle-vs-oracle daycycle60 run reported was exactly this artefact).
  const withReset = clockRate([{ clockFrames: (() => {
    const frames = [];
    for (let i = 0; i <= 30; i++) frames.push(frameAt(i * 1000, i === 20 ? 190 : i * 20));
    return frames;
  })() }]);
  assert.ok(Math.abs(withReset.rate - 20) < 1e-9, `reset-tolerant rate ${withReset.rate}`);

  // The empty map of vanilla's periodic resend must be skipped, not counted as
  // a zero-tick sample (that would make the rate wrong in a way that only shows
  // up on the server that does NOT resend a clock, i.e. a false PASS).
  const sparse = clockRate([{ clockFrames: [
    frameAt(0, 1000),
    { t: 500, name: 'update_time', data: { age: [0, 10], clockUpdates: [] } },
    frameAt(1000, 1020),
    { t: 1500, name: 'update_time', data: { age: [0, 40], clockUpdates: [] } },
    frameAt(2000, 1040),
  ] }]);
  assert.equal(sparse.samples, 3, `sparse samples ${sparse.samples}`);
  assert.ok(Math.abs(sparse.rate - 20) < 1e-9, `sparse rate ${sparse.rate}`);

  // Metadata watch: a pose/flags VALUE must reach the comparison, which is what
  // `metadataKeys` cannot do.
  const session = new P.Session();
  session.entityAlias(7, 'subject');
  const md = (flags, pose) => P.frame({ name: 'entity_metadata' }, {
    entityId: 7,
    metadata: [
      { key: 0, type: 'byte', value: flags },
      { key: 6, type: 'pose', value: pose },
      { key: 1, type: 'int', value: 300 },
    ],
  }, session, { metadataWatch: new Set([0, 6]) });
  const crouched = md(2, 5);
  // `wt/poses`' form: the watched keys ride in `data.watched` (one
  // implementation, agreed between the branches).
  assert.deepEqual(crouched.data.watched.map((e) => Number(e.key)), [0, 6], 'only the watched keys');
  assert.equal(crouched.data.watched[1].value, 5, 'the crouching pose value');
  const standing = md(0, 0);
  assert.notEqual(JSON.stringify(crouched), JSON.stringify(standing), 'a pose change MUST differ');

  // The observer fold: `entityId` is already an alias by the time fold sees it,
  // so the alias — not the raw eid — is what selects the subject's records.
  const alias = session.entityAlias(7);
  const folded = P.fold([crouched, P.frame({ name: 'entity_metadata' }, {
    entityId: 8, metadata: [{ key: 6, type: 'pose', value: 0 }],
  }, session, { metadataWatch: new Set([0, 6]) })], new Set(['entity_metadata']), { onlyEntity: alias });
  assert.equal(folded.entity_metadata.length, 1, 'only the subject survives the fold');
  assert.equal(folded.entity_metadata[0].entityId, 'subject', 'and it is renamed to `subject`');
  // The self view of a step that names its subject (stepped-slide's armor stand): the world's cows wandering
  // through the window are dropped, the stand's packets survive and are renamed `subject`.
  const slide = new P.Session();
  const stand = P.frame({ name: 'sync_entity_position' }, { entityId: 50, x: 2.5, y: 214, z: 0.5 }, slide);
  const cow = P.frame({ name: 'sync_entity_position' }, { entityId: 51, x: 9, y: 201, z: 9 }, slide);
  const slideSubject = slide.entityAlias(50);
  const slided = P.fold([cow, stand], new Set(['sync_entity_position']), { onlyEntity: slideSubject });
  assert.equal(slided.sync_entity_position.length, 1, 'only the stand survives the subject filter');
  assert.equal(slided.sync_entity_position[0].entityId, 'subject', 'and the stand is renamed to `subject`');

  // Pinned bot names (the unified runner's `--pin`): a pure function of
  // (seed, index) — same inputs, same name, on every host and run; a
  // different seed or index names a different bot; never over 16 chars.
  assert.equal(pinnedBotName(3, 424242), pinnedBotName(3, 424242), 'pinned names are deterministic');
  assert.notEqual(pinnedBotName(3, 424242), pinnedBotName(3, 424243), 'the seed must change the name');
  assert.notEqual(pinnedBotName(3, 424242), pinnedBotName(4, 424242), 'the index must change the name');
  assert.ok(pinnedBotName(3, 424242).length <= 16 && /^Pd\d{2}/.test(pinnedBotName(3, 424242)));

  console.log('PACKET-DIFF-SELFTEST-PASS  clock comparator (2x caught, jitter passes, long encodings, '
    + 'empty-map skip) + metadataWatch values + observer alias fold + stepped-slide subject filter');
}

module.exports = { SCENARIOS, pinnedBotName };

if (require.main === module) {
  if (process.argv.includes('--selftest')) {
    selftest();
    process.exit(0);
  }
  main().catch((e) => { console.error(e); process.exit(2); });
}
