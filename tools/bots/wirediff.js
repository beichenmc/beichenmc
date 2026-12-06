// wirediff.js — wire-level diff of beichenmc vs the vanilla oracle.
//
// For each scenario in SCENARIOS the tool connects a raw 26.1
// node-minecraft-protocol client to BOTH servers (oracle first, then ours),
// taps the raw frame stream *before* nmp's own deserializer consumes it
// (decompressor 'data' — or splitter 'data' while compression is off), decodes
// every frame with an independent per-state FullPacketParser (parse errors,
// unknown packet ids and trailing bytes are hard FAILs with a hex dump),
// normalizes volatile fields (entity ids, uuids, keep-alive/ping ids, teleport
// ids, hashed seeds, timestamps, chat indices, positions/rotations within a
// tolerance) and prints a per-packet-type structural diff.
//
// It additionally flags any map_chunk/update_light delivered outside the last
// update_view_position ± (viewDistance + 3) — the vanilla client drops those
// ("Ignoring chunk since it's not in the view range").
//
// Usage:
//   node wirediff.js [scenarios...]
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>   (default WDiff)
//     --dump  (also write tools/bots/results/wirediff-*.json captures)
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25620:25720:smoke
// Exit code: 0 = every captured scenario structurally identical, 1 otherwise.
//
// Note: our RCON grammar is a vanilla-ish subset (no selectors → the tool
// substitutes the bot's name for @p; `summon` takes debug kinds not registry
// ids; `attribute` is not implemented). Command substitutions live in
// `cmdFor`; a command that errors on one side is itself reported as a diff.

const mc = require('minecraft-protocol');
const fs = require('fs');
const path = require('path');
const H = require('./lib/harness');

const VERSION = '26.1';

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------
function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}
const argv = process.argv.slice(2);
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25620, rconPort: 25720, rconPass: 'smoke' };
let BOTNAME = 'WDiff';
let DUMP = false;
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else if (argv[i] === '--dump') DUMP = true;
  else only.push(argv[i]);
}

// ---------------------------------------------------------------------------
// Normalization. Fields listed here are replaced by a sentinel ('~ID') so
// structural comparisons don't flag per-server/per-run values. Everything
// else compares exactly (numbers within a tiny relative tolerance for f64
// positions/rotations sent by each server — see numClose()).
// ---------------------------------------------------------------------------
const VOLATILE_KEYS = new Set([
  'entityId', 'id', 'eid', 'uuid', 'UUID', 'objectUUID', 'senderUuid', 'targetUuid',
  'playerId', 'entityIds', 'keepAliveId', 'teleportId', 'hashedSeed', 'seed',
  'timestamp', 'salt', 'sessionId', 'globalIndex', 'index', 'latency',
  'conversationId', 'messageId', 'checksum', 'sequence',
]);
// Whole-packet volatile (compare only that the packet exists, not contents).
const WHOLE_PACKET_VOLATILE = new Set([
  'keep_alive', 'ping', 'ping_response', 'update_time', 'player_info',
  'player_remove', 'entity_destroy', 'spawn_position', 'world_event',
  'entity_status', 'entity_head_rotation', 'set_passengers', 'attach_entity',
  'action_bar', 'system_chat', 'player_chat', 'profileless_chat',
]);
// Position-ish keys compared with tolerance rather than equality.
const COORD_KEYS = new Set(['x', 'y', 'z', 'yaw', 'pitch', 'dx', 'dy', 'dz', 'headPitch']);
const COORD_TOL = 0.02;     // ~2 cm / deg — real client packets quantize angles
const POS_PACKETS = new Set(['position', 'entity_teleport', 'sync_entity_position', 'spawn_entity']);
// Timer-driven clientbound packets; excluded from the per-type count comparison.
// `player_info` here is the UPDATE_LATENCY broadcast vanilla sends every 601 ticks
// (PlayerList.tick, PlayerList). It is not part of the give choreography,
// and it lands in the capture window at random; ours does not send it yet.
const PERIODIC = new Set(['keep_alive', 'update_time', 'ping', 'ping_response', 'player_info']);
// For movement packets, positions are replaced by a rounded fingerprint so
// same-ish starts still count equal (relative diffs stay exact below).
const POS_QUANT = 0.05;

function numClose(a, b, tol = 1e-6) {
  if (typeof a !== 'number' || typeof b !== 'number') return false;
  if (a === b) return true;
  const tolAbs = Math.max(tol, Math.max(Math.abs(a), Math.abs(b)) * 1e-6);
  return Math.abs(a - b) <= tolAbs;
}

function normValue(key, value, ctx) {
  if (VOLATILE_KEYS.has(key)) {
    if (Array.isArray(value)) return '~ARR:' + value.length;
    if (typeof value === 'number' || typeof value === 'bigint') return '~ID';
    if (typeof value === 'string') return '~ID';
    return '~ID';
  }
  if (Buffer.isBuffer(value)) return { hexLen: value.length, hex: value.toString('hex') };
  if (Array.isArray(value)) {
    const out = value.map((v) => normValue(key, v, ctx));
    // Enchantment maps encode in hash-iteration order (ItemEnchantments wraps an
    // Object2IntOpenHashMap keyed by identity-hashed holders), so their entry order is
    // not a wire contract. Compare them as sets.
    if (key === 'enchantments' || key === 'stored_enchantments') {
      out.sort((a, b) => (JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
    }
    return out;
  }
  if (value && typeof value === 'object') return normObj(value, ctx);
  return value;
}

function normObj(obj, ctx) {
  const out = {};
  for (const k of Object.keys(obj).sort()) out[k] = normValue(k, obj[k], ctx);
  return out;
}

// Normalize a parsed packet to a diffable structure. `name` is the packet name.
// Returns { sig: string } for whole-volatile packets (name-only), or a
// normalized params object otherwise.
function normalizePacket(name, params, ctx) {
  if (WHOLE_PACKET_VOLATILE.has(name)) return { volatile: true };
  let p = normObj(params, ctx);
  if (POS_PACKETS.has(name)) {
    // Round positions so a ~5 cm spawn jitter doesn't produce noise; yaw/pitch
    // i8 angle bytes still compare exactly via the raw field names.
    const round = (v, tol = POS_QUANT) => (typeof v === 'number' ? Math.round(v / tol) : v);
    for (const k of COORD_KEYS) if (k in p && typeof p[k] === 'number') p[k] = round(p[k]);
    if (p.velocity && typeof p.velocity === 'object') {
      for (const k of ['x', 'y', 'z']) if (k in p.velocity) p.velocity[k] = round(p.velocity[k], 0.01);
    }
  }
  return p;
}

// Structural diff of two normalized values. Returns list of human-readable
// mismatch descriptions (empty = equal). Numbers use relative tolerance.
function diffVals(a, b, path$, diffs) {
  if (diffs.length >= 40) return;
  if (typeof a === 'number' && typeof b === 'number') {
    if (!numClose(a, b)) diffs.push(`${path$}: ${a} != ${b}`);
    return;
  }
  if (a === b) return;
  if (typeof a !== typeof b || a === null || b === null || typeof a !== 'object') {
    diffs.push(`${path$}: ${JSON.stringify(a)?.slice(0, 120)} != ${JSON.stringify(b)?.slice(0, 120)}`);
    return;
  }
  if (Array.isArray(a) !== Array.isArray(b)) {
    diffs.push(`${path$}: array-ness differs`);
    return;
  }
  if (Array.isArray(a)) {
    if (a.length !== b.length) diffs.push(`${path$}: array len ${a.length} != ${b.length}`);
    for (let i = 0; i < Math.min(a.length, b.length); i++) diffVals(a[i], b[i], `${path$}[${i}]`, diffs);
    return;
  }
  const ka = Object.keys(a).sort();
  const kb = Object.keys(b).sort();
  const onlyA = ka.filter((k) => !(k in b));
  const onlyB = kb.filter((k) => !(k in a));
  for (const k of onlyA) diffs.push(`${path$}.${k}: only in oracle`);
  for (const k of onlyB) diffs.push(`${path$}.${k}: only in ours`);
  for (const k of ka) if (k in b) diffVals(a[k], b[k], `${path$}.${k}`, diffs);
}

// ---------------------------------------------------------------------------
// Frame tap — attach to decompressor (compressed) or splitter (plain) 'data'
// and run every chunk through an independent deserializer so a nmp
// PartialReadError drop can't hide a malformed packet from us.
// ---------------------------------------------------------------------------
function makeDecoder(state) {
  const deser = mc.createDeserializer({ state, isServer: false, version: VERSION, noErrorLogging: true });
  return function decode(raw) {
    // raw = one decompressed frame body INCLUDING the packet-id varint
    // (FullPacketParser takes the whole packet: id + params).
    const parsed = deser.parsePacketBuffer(raw);
    const consumed = parsed.metadata && parsed.metadata.size;
    const trailing = consumed != null ? raw.length - consumed : null;
    const name = parsed.data && parsed.data.name;
    return { parsed, consumed, trailing, name };
  };
}

// One capture session on one server.
class Capture {
  constructor(ep, name) {
    this.ep = ep;
    this.name = name;
    this.client = null;
    this.frames = [];          // {state, name, params, size, rawHex?, warnings:[]}
    this.errors = [];          // hard parse/decode failures
    this.warnings = [];        // soft anomalies (out-of-center chunks, …)
    this.decoders = {};
    this.curState = 'handshaking';
    this.viewCenter = null;    // last update_view_position {chunkX,chunkZ}
    this.viewDistance = null;  // last update_view_distance
    this.spawnSeen = false;
    this._tapInstalled = false;
    this._waiting = {};
    this.chunksSeen = new Set();   // "x,z" of every map_chunk received
    this.lastChunkAt = 0;      // arrival time of the last chunk-carrying packet
    this.lastPosAt = 0;        // arrival time of the last clientbound position packet
    this.log = [];
  }

  decoder(state) {
    if (!this.decoders[state]) this.decoders[state] = makeDecoder(state);
    return this.decoders[state];
  }

  connect() {
    this.client = mc.createClient({
      host: this.ep.host, port: this.ep.port,
      username: this.name, version: VERSION, auth: 'offline',
    });
    const c = this.client;
    c.on('error', (e) => {
      // nmp emits deserializer errors here; a mineflayer-style silent drop is
      // exactly what we don't want — record and keep capturing.
      this.errors.push(`client error in ${this.curState}: ${String(e.message).slice(0, 200)}`);
    });
    // Track the protocol state so raw frames decode with the right table.
    c.on('state', (ns) => { this.curState = ns; });
    // Auto-respond like a real client: teleport_confirm + pong, so position /
    // ping scenarios don't stall.
    c.on('packet', (data, meta) => {
      if (meta.name === 'position' && data.teleportId != null) {
        try { c.write('teleport_confirm', { teleportId: data.teleportId }); } catch {}
      } else if (meta.name === 'ping' && data.id != null) {
        try { c.write('pong', { id: data.id }); } catch {}
      }
      if (meta.name === 'chunk_batch_finished') {
        // Vanilla acknowledges every chunk batch. Until it does, the server sends nothing
        // more (PlayerChunkSender.max_unacknowledged_batches starts at 1), so an unacked
        // raw client stops receiving chunks after its first batch.
        try { c.write('chunk_batch_received', { chunksPerTick: 7.0 }); } catch {}
      }
      if (meta.name === 'update_view_position') {
        this.viewCenter = { x: data.chunkX, z: data.chunkZ };
      } else if (meta.name === 'update_view_distance') {
        this.viewDistance = data.viewDistance;
      } else if (meta.name === 'login') {
        this.viewDistance = data.viewDistance;
      }
    });
    return new Promise((resolve, reject) => {
      const to = setTimeout(() => reject(new Error(`${this.ep.host}:${this.ep.port} login timeout`)), 30000);
      let done = false;
      const finish = () => { if (!done) { done = true; clearTimeout(to); resolve(); } };
      // Wait for the spawn position before resolving so phase windows start at
      // the same point on both servers (join packets + RCON-quiesced play).
      c.once('login', () => {
        this.installTap();
        c.once('position', () => setTimeout(finish, 800));
        setTimeout(finish, 6000);
      });
      c.once('end', () => { if (!done) reject(new Error('connection ended before spawn')); });
    });
  }
  // Attach the raw-frame tap as soon as the socket exists: compression turns on
  // during LOGIN, so the splitter/decompressor swap can happen either before or
  // after our 'login' event. We tap whichever source exists at call time; if
  // compression is negotiated later the 'compression' packet handler re-points
  // us at the new decompressor.
  installTap() {
    if (this._tapInstalled) return;
    this._tapInstalled = true;
    const c = this.client;
    const hook = (src) => { if (src) src.on('data', (raw) => this.onFrame(raw)); };
    hook(c.decompressor || c.splitter);
    // If compression gets negotiated after we hooked the splitter, re-hook the
    // decompressor (both sources then feed the same decoder — splitter emits
    // framed chunks while decompressor emits decompressed packet bodies).
    const origSet = c.setCompressionThreshold && c.setCompressionThreshold.bind(c);
    if (origSet) {
      c.setCompressionThreshold = (t) => {
        const r = origSet(t);
        hook(c.decompressor);
        return r;
      };
    }
  }

  onFrame(raw) {
    const state = this.curState;
    let entry;
    try {
      const { parsed, trailing, name } = this.decoder(state)(raw);
      if (name === -1 || name == null) {
        const id = raw.length ? raw[0] : -1;
        this.errors.push(`unknown packet id 0x${id.toString(16)} state=${state} len=${raw.length} hex=${raw.slice(0, 24).toString('hex')}`);
        return;
      }
      entry = {
        state, name, params: parsed.data.params, size: raw.length,
      };
      if (trailing) {
        entry.trailing = trailing;
        this.errors.push(`packet ${name} state=${state} has ${trailing} trailing byte(s) hex=${raw.slice(-Math.min(trailing, 16)).toString('hex')}`);
      }
    } catch (e) {
      this.errors.push(`decode error state=${state} len=${raw.length}: ${String(e.message).slice(0, 160)} hex=${raw.slice(0, 24).toString('hex')}`);
      return;
    }
    this.frames.push(entry);
    entry.time = Date.now();
    if (entry.name === 'position') this.lastPosAt = Date.now();
    if (entry.name === 'map_chunk' && entry.params) this.chunksSeen.add(`${entry.params.x},${entry.params.z}`);
    if (entry.name === 'map_chunk' || entry.name === 'chunk_biomes' || entry.name === 'update_light') {
      this.lastChunkAt = Date.now();
    }
    // Out-of-center chunk check (vanilla "Ignoring chunk … not in the view range").
    if ((entry.name === 'map_chunk' || entry.name === 'chunk_biomes' || entry.name === 'update_light')
      && this.viewCenter && this.viewDistance != null && entry.params) {
      const cx = entry.params.x ?? entry.params.chunkX;
      const cz = entry.params.z ?? entry.params.chunkZ;
      const r = this.viewDistance + 3;
      if (cx != null && cz != null
        && (Math.abs(cx - this.viewCenter.x) > r || Math.abs(cz - this.viewCenter.z) > r)) {
        this.warnings.push(`${entry.name} outside view center ${this.viewCenter.x},${this.viewCenter.z}±${r}: chunk ${cx},${cz}`);
      }
    }
  }

  // Waits until the teleport was acknowledged (a position packet at or after sinceMs),
  // the viewer's own chunk `chunk` has been received, and no chunk or position packet
  // arrived for quietMs. The viewer's chunk is what makes an entity at that position
  // pairable: ChunkMap pairs only with a viewer whose sender has sent the chunk
  // (Player.isChunkTracked). A give that runs before it loses its spawn pairing
  // (the fake item is discarded the next tick). Timing out is a warning.
  async settle(sinceMs, chunk, quietMs = 1500, maxMs = 20000) {
    const t0 = Date.now();
    const key = `${chunk.x},${chunk.z}`;
    while (Date.now() - t0 < maxMs) {
      const last = Math.max(this.lastChunkAt, this.lastPosAt);
      if (this.lastPosAt >= sinceMs && this.chunksSeen.has(key) && Date.now() - last >= quietMs) {
        if (process.env.WIREDIFF_SETTLE_LOG) {
          console.log(`  settle[${this.name}] chunk ${key} + teleport acked, quiet after ${Date.now() - sinceMs}ms`);
        }
        return true;
      }
      await sleep(100);
    }
    this.warnings.push(`settle timed out (chunk ${key} received=${this.chunksSeen.has(key)}, teleport acked=${this.lastPosAt >= sinceMs})`);
    return false;
  }


  async waitPacket(name, timeout = 15000) {
    const start = Date.now();
    while (Date.now() - start < timeout) {
      const f = this.frames.find((x) => x.name === name && !x._consumed);
      if (f) { f._consumed = true; return f; }
      await H.sleep(60);
    }
    return null;
  }

  markPhase(tag) {
    this.phaseCursor = this.frames.length;
    this.curPhase = tag;
  }
  // Frames up to `endCursor` (set after the scenario) are the compared window.
  sincePhase() { return this.frames.slice(this.phaseCursor || 0, this.endCursor ?? this.frames.length); }

  end() { try { this.client && this.client.end(); } catch {} }
}

// ---------------------------------------------------------------------------
// Scenario driver. A scenario = RCON setup → action → capture window →
// optional client action (respawn / chat). Commands run on BOTH servers;
// cmdFor() translates the one or two places the grammars differ.
// ---------------------------------------------------------------------------
const sleep = H.sleep;

// Substitute @p / @s / @e[player-ish] with the bot's name — ours' RCON
// doesn't implement selectors (vanilla does).
function cmdFor(cmd, name, ep, side) {
  let out = cmd.replace(/@p|@s/g, name);
  const isOurs = ep && ep.port === OURS.port;
  // `kill @e[type=!player]` runs on both sides: ours parses `@e[...]`
  // selectors with negation (command/selectors.rs), so the oracle's ambient
  // mobs are cleared on ours too (otherwise ours keeps the world's mobs in the
  // capture window and its entity packets never match the oracle's).
  // ours' summon takes debug kinds (no registry ids, no NBT, no ~).
  if (/^summon /i.test(out)) {
    if (isOurs) {
      const m = out.match(/^summon\s+(\S+)/i);
      if (m) {
        const kind = SUMMON_KIND[m[1].toLowerCase().replace(/^minecraft:/, '')] || m[1].replace(/^minecraft:/, '');
        out = `summon ${kind} 0.5 201 0.5`;
      }
    }
    return out;
  }
  return out;
}
const SUMMON_KIND = {
  arrow: 'arrow', tnt: 'tnt', item: 'item', firework_rocket: 'firework',
  snowball: 'snowball', ender_pearl: 'pearl', splash_potion: 'potion',
  wind_charge: 'wind', falling_block: 'falling', tnt_minecart: 'minecart',
  experience_orb: 'orb',
  zombie: 'zombie', creeper: 'creeper', slime: 'slime', sheep: 'sheep',
  cow: 'cow', pig: 'pig',
};

async function rc(ep, cmd) {
  const c = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  try { return await c.cmd(cmd); } catch (e) { return `RCON-ERR ${e.message}`; }
}
async function rcs(ep, cmds, name) {
  const out = [];
  for (const c of cmds) {
    const line = cmdFor(c, name, ep);
    if (!line) { out.push('(skipped)'); continue; }
    out.push(await rc(ep, line));
  }
  return out;
}

// Platform at origin (used by join/give/effect/attribute/damage/kill/summon).
// Ambient spawning and random block ticks are switched off on both servers first
// (the oracle already runs with them off): natural spawns after the kill and
// random grass decay are world noise, not the choreography under test.
// Entities near spawn are cleared so the platform itself is the only input; the
// platform itself is built so spawns are deterministic.
// The teleport is followed by cap.settle(): the scenario only starts once the
// viewer is chunk-tracked. A give fired earlier loses its spawn pairing on some
// runs (ChunkMap.updatePlayers only pairs entities for tracked viewers).
async function setupPlatform(cap, name, y = 200) {
  const sinceMs = Date.now();
  await rcs(cap.ep, [
    'gamerule spawn_mobs false', 'gamerule random_tick_speed 0',
    'kill @e[type=!player]',
    'fill -15 199 -15 15 199 15 minecraft:bedrock',
    'fill -15 200 -15 15 200 15 minecraft:stone',
    'fill -15 201 -15 15 215 15 minecraft:air',
    'difficulty normal', 'weather clear', 'time set 6000',
    `gamemode survival ${name}`, `clear ${name}`, `effect clear ${name}`,
    `tp ${name} 0 ${y + 1} 0`,
  ], name);
  // The first kill only reaches entities in chunks that are already loaded; the teleport
  // loads the spawn chunks, and their leftover entities (dropped items, world mobs) would
  // otherwise move inside the capture window on one server only.
  await rcs(cap.ep, ['kill @e[type=!player]'], name);
  await cap.settle(sinceMs, { x: 0, z: 0 });
}
// Platform far from 0,0 for the cache-center check. Fill uses absolute coords
// around the target — vanilla refuses to fill unloaded chunks so this runs
// AFTER the teleport that loads them.
async function setupPlatformFar(cap, name) {
  const sinceMs = Date.now();
  await rcs(cap.ep, [
    `gamemode survival ${name}`, `clear ${name}`, `effect clear ${name}`,
    `tp ${name} 1800 300 1800`,
  ], name);
  await cap.settle(sinceMs, { x: 112, z: 112 });
  const sinceMs2 = Date.now();
  await rcs(cap.ep, [
    'fill 1785 199 1785 1815 199 1815 minecraft:bedrock',
    'fill 1785 200 1785 1815 200 1815 minecraft:stone',
    'fill 1785 201 1785 1815 215 1815 minecraft:air',
    `tp ${name} 1800 201 1800`,
  ], name);
  await cap.settle(sinceMs2, { x: 112, z: 112 });
}

const GIVES = [
  'give @p diamond_sword[enchantments={sharpness:5,unbreaking:3}] 1',
  'give @p enchanted_book[stored_enchantments={sharpness:5}] 1',
  'give @p potion[minecraft:potion_contents={potion:"minecraft:strong_healing"}] 1',
  'give @p splash_potion[minecraft:potion_contents={potion:"minecraft:strong_healing"}] 1',
  'give @p tipped_arrow[minecraft:potion_contents={potion:"minecraft:strong_healing"}] 1',
  'give @p golden_apple 1',
  'give @p written_book[written_book_content={title:"T",author:"A",pages:["hi"]}] 1',
  'give @p diamond_sword[custom_name="Bob",lore=["line1"]] 1',
  'give @p leather_chestplate[dyed_color=16711680] 1',
  'give @p diamond_chestplate[trim={pattern:"minecraft:sentry",material:"minecraft:gold"}] 1',
  'give @p iron_sword[attribute_modifiers=[{type:"minecraft:attack_damage",id:"minecraft:sharp",amount:5.0,operation:"add_value",slot:"mainhand"}]] 1',
  'give @p firework_rocket[fireworks={flight_duration:2,explosions:[{shape:"burst",colors:[16711680]}]}] 1',
];

const SUMMONS = [
  // absolute coords (our summon has no ~ / NBT support; cmdFor strips both)
  'summon minecraft:arrow 0.5 202 0.5 {pickup:1b}',
  'summon minecraft:tnt 0.5 201 0.5 {fuse:80}',
  'summon minecraft:item 0.5 201 0.5 {Item:{id:"minecraft:stone",Count:1b}}',
  'summon minecraft:firework_rocket 0.5 201 0.5',
  'summon minecraft:snowball 0.5 201 0.5',
  'summon minecraft:ender_pearl 0.5 201 0.5',
  'summon minecraft:splash_potion 0.5 201 0.5',
  'summon minecraft:wind_charge 0.5 201 0.5',
  'summon minecraft:falling_block 0.5 201 0.5 {BlockState:{Name:"minecraft:sand"}}',
  'summon minecraft:tnt_minecart 0.5 201 0.5',
  'summon minecraft:experience_orb 0.5 201 0.5 {Value:5}',
  // Living mobs (M0): metadata layout (living 8-14, mob 15, per-type 16+).
  'summon minecraft:zombie 0.5 201 0.5',
  'summon minecraft:creeper 0.5 201 0.5',
  'summon minecraft:slime 0.5 201 0.5',
  'summon minecraft:sheep 0.5 201 0.5',
  'summon minecraft:cow 0.5 201 0.5',
  'summon minecraft:pig 0.5 201 0.5',
];

const SCENARIOS = {
  // join: login + spawn traffic only.
  join: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('join');
      await sleep(2500);
    },
  },
  // give: every component-bearing item.
  give: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      await sleep(1500);
      cap.markPhase('give');
      for (const g of GIVES) {
        cap.log.push(await rc(cap.ep, cmdFor(g, name, cap.ep)));
        // One give per ~3 server ticks on both sides: back-to-back RCON calls can land in
        // the same tick on one server and not the other, which reorders the spawn/pickup
        // packets of neighbouring items.
        await sleep(150);
      }
      await sleep(3000);
    },
  },
  // effects: two different amplifiers.
  effect: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('effect');
      for (const e of [
        'effect give @p minecraft:speed 30 1',
        'effect give @p minecraft:resistance 30 4',
      ]) cap.log.push(await rc(cap.ep, cmdFor(e, name, cap.ep)));
      await sleep(2000);
    },
  },
  // attribute: ours may not implement /attribute — the diff then reports the
  // missing RCON reply itself.
  attribute: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('attribute');
      for (const a of [
        'attribute @p minecraft:scale base set 1.5',
        'attribute @p minecraft:max_health base set 40',
      ]) cap.log.push(await rc(cap.ep, cmdFor(a, name, cap.ep)));
      await sleep(2000);
    },
  },
  // damage: hurt packets + update_health.
  damage: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('damage');
      cap.log.push(await rc(cap.ep, cmdFor('damage @p 2 minecraft:generic', name, cap.ep)));
      await sleep(2500);
    },
  },
  // kill + client respawn (client_command actionId 0).
  kill: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('kill');
      cap.log.push(await rc(cap.ep, cmdFor('kill @p', name, cap.ep)));
      // Wait for death packet then send client_command perform_respawn.
      const died = await cap.waitPacket('death_combat_event', 15000) || await cap.waitPacket('update_health', 15000);
      if (died) {
        try { cap.client.write('client_command', { actionId: 0 }); } catch (e) { cap.errors.push('respawn write: ' + e.message); }
      } else cap.errors.push('no death/update_health packet observed after kill');
      await sleep(3000);
    },
  },
  // time: update_time packet.
  time: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('time');
      cap.log.push(await rc(cap.ep, 'time set night'));
      await sleep(2500);
    },
  },
  // summon: non-player entity metadata (the Float-vs-Int index-13 bug class).
  summon: {
    async run(cap, name) {
      await setupPlatform(cap, name);
      cap.markPhase('summon');
      for (const s of SUMMONS) cap.log.push(await rc(cap.ep, cmdFor(s, name, cap.ep)));
      await sleep(4000);
    },
  },
  // far: tp 1800 away — chunk cache-center + out-of-range flag.
  far: {
    async run(cap, name) {
      await setupPlatformFar(cap, name);
      cap.markPhase('far');
      await sleep(4000);
    },
  },
  // chat: serverbound chat_message → clientbound player_chat for both bots.
  chat: {
    async run(cap, name, ep2) {
      await setupPlatform(cap, name);
      cap.markPhase('chat');
      const ts = BigInt(Date.now());
      try {
        cap.client.write('chat_message', {
          message: 'wirediff chat check', timestamp: ts, salt: 0n,
          signature: null, offset: 0, acknowledged: Buffer.alloc(3), checksum: 0,
        });
      } catch (e) { cap.errors.push('chat write: ' + e.message); }
      await sleep(2500);
    },
  },
};

// ---------------------------------------------------------------------------
// Compare two captures.
// ---------------------------------------------------------------------------
function indexByName(frames) {
  const m = new Map();
  for (const f of frames) {
    if (!m.has(f.name)) m.set(f.name, []);
    m.get(f.name).push(f);
  }
  return m;
}

function compareCaptures(oracle, ours) {
  const report = { packetDiffs: [], errors: [], warnings: [], scenarioNotes: [] };
  const O = indexByName(oracle.sincePhase());
  const U = indexByName(ours.sincePhase());
  const names = new Set([...O.keys(), ...U.keys()]);
  for (const name of [...names].sort()) {
    // Timer-driven packets: their count depends on the capture window's phase, not
    // on the choreography under test (keep-alive every 15 s, time every second).
    if (PERIODIC.has(name)) continue;
    const oa = O.get(name) || [];
    const ua = U.get(name) || [];
    const entry = { packet: name, oracleCount: oa.length, oursCount: ua.length, diffs: [] };
    if (oa.length !== ua.length) entry.diffs.push(`count: oracle ${oa.length} vs ours ${ua.length}`);
    const n = Math.min(oa.length, ua.length);
    for (let i = 0; i < n; i++) {
      const on = normalizePacket(name, oa[i].params || {});
      const un = normalizePacket(name, ua[i].params || {});
      const diffs = [];
      diffVals(on, un, `${name}#${i}`, diffs);
      if (diffs.length) entry.diffs.push(...diffs.slice(0, 12));
      if (oa[i].trailing || ua[i].trailing) {
        if ((oa[i].trailing || 0) !== (ua[i].trailing || 0)) {
          entry.diffs.push(`trailing bytes oracle=${oa[i].trailing || 0} ours=${ua[i].trailing || 0}`);
        }
      }
    }
    // Entity-metadata deep-compare: match oracle↔ours packets by metadata
    // signature so a different spawn order doesn't mask the real diff.
    if (name === 'entity_metadata' && oa.length && ua.length) {
      const sig = (f) => JSON.stringify(normalizePacket(name, f.params || {}));
      const oursUsed = new Array(ua.length).fill(false);
      const unmatched = [];
      for (const o of oa) {
        const s = sig(o);
        const j = ua.findIndex((u, i) => !oursUsed[i] && sig(u) === s);
        if (j >= 0) oursUsed[j] = true;
        else unmatched.push(o);
      }
      if (unmatched.length) {
        entry.diffs.push(`metadata-by-signature: ${unmatched.length} oracle packet(s) have no matching ours packet`);
        // show first two unmatched oracle metas and any ours metas left over
        for (const o of unmatched.slice(0, 2)) {
          entry.diffs.push(`  oracle-only ${JSON.stringify(normalizePacket(name, o.params || {})).slice(0, 200)}`);
        }
        ua.forEach((u, i) => { if (!oursUsed[i] && entry.diffs.length < 15) entry.diffs.push(`  ours-only ${JSON.stringify(normalizePacket(name, u.params || {})).slice(0, 200)}`); });
      }
    }
    if (entry.diffs.length) report.packetDiffs.push(entry);
  }
  report.errors.push(...oracle.errors.map((e) => `ORACLE ${e}`));
  report.errors.push(...ours.errors.map((e) => `OURS ${e}`));
  report.warnings.push(...oracle.warnings.map((e) => `ORACLE ${e}`));
  report.warnings.push(...ours.warnings.map((e) => `OURS ${e}`));
  return report;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------
async function runScenario(scenName, scen, epOracle, epOurs) {
  const name = `${BOTNAME}${scenName[0].toUpperCase()}`;
  const results = {};
  for (const [side, ep] of [['oracle', epOracle], ['ours', epOurs]]) {
    const cap = new Capture(ep, `${name}${side === 'ours' ? 'O' : 'V'}`);
    try {
      await cap.connect();
      await scen.run(cap, `${name}${side === 'ours' ? 'O' : 'V'}`, ep);
      // drain any stragglers
      await sleep(800);
      // Empty the bot's inventory after the window (the oracle keeps playerdata, so the
      // next run's `clear` would otherwise emit one ContainerSetSlot per leftover item and
      // advance its state id before the window starts). The clear is outside the window.
      cap.endCursor = cap.frames.length;
      await rc(cap.ep, `clear ${name}${side === 'ours' ? 'O' : 'V'}`);
    } catch (e) {
      cap.errors.push(`scenario driver: ${String(e.message).slice(0, 200)}`);
    }
    cap.end();
    results[side] = cap;
    // give the server a moment before the next client reuses the world
    await sleep(1200);
  }
  const rep = compareCaptures(results.oracle, results.ours);
  rep.scenario = scenName;
  rep.oracleLog = results.oracle.log;
  rep.oursLog = results.ours.log;
  return rep;
}

function printReport(rep) {
  const hdr = `\n=== scenario ${rep.scenario} ===`;
  console.log(hdr);
  if (rep.errors.length) {
    console.log('  DECODE/PROTOCOL ERRORS:');
    for (const e of rep.errors.slice(0, 20)) console.log('   !', e);
  }
  if (rep.warnings.length) {
    console.log('  WARNINGS:');
    for (const w of rep.warnings.slice(0, 20)) console.log('   ~', w);
  }
  if (!rep.packetDiffs.length && !rep.errors.length) {
    console.log('  identical (within normalization)');
    return;
  }
  for (const d of rep.packetDiffs) {
    console.log(`  ${d.packet}  oracle×${d.oracleCount} ours×${d.oursCount}`);
    for (const x of d.diffs.slice(0, 12)) console.log('    ', x);
    if (d.diffs.length > 12) console.log(`     … ${d.diffs.length - 12} more`);
  }
  if (rep.oracleLog && rep.oracleLog.length) {
    console.log('  rcon replies (oracle | ours):');
    for (let i = 0; i < rep.oracleLog.length; i++) {
      const o = String(rep.oracleLog[i]).slice(0, 90);
      const u = String((rep.oursLog || [])[i] ?? '').slice(0, 90);
      if (o !== u) console.log(`    [${i}] ${o}  |  ${u}`);
    }
  }
}

(async () => {
  const names = only.length ? only : Object.keys(SCENARIOS);
  const reports = [];
  let anyDiff = false;
  for (const n of names) {
    const scen = SCENARIOS[n];
    if (!scen) { console.log('unknown scenario', n); continue; }
    const rep = await runScenario(n, scen, ORACLE, OURS);
    reports.push(rep);
    printReport(rep);
    if (rep.packetDiffs.length || rep.errors.length) anyDiff = true;
    if (DUMP) {
      const dir = path.join(__dirname, 'results');
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, `wirediff-${n}-${Date.now()}.json`), JSON.stringify(rep, null, 1));
    }
  }
  console.log('\n=== summary ===');
  for (const r of reports) {
    const status = r.errors.length ? 'ERR' : r.packetDiffs.length ? 'DIFF' : 'SAME';
    console.log(` ${status.padEnd(4)} ${r.scenario}: ${r.packetDiffs.length} packet-type diff(s), ${r.errors.length} error(s), ${r.warnings.length} warning(s)`);
  }
  process.exit(anyDiff ? 1 : 0);
})().catch((e) => { console.log('fatal', e); process.exit(2); });
