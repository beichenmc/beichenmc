// Shared harness for the BeichenMC behavior bot suite.
// Usage: const H = require('./lib/harness'); then H.parseArgs(), H.spawn(), H.rcon(), etc.
const net = require('net');
const path = require('path');

// BEICHEN_BOT_PROTOCOL=26.2 -> bots speak 26.2 (protocol 776) natively, with the patched mineflayer stack in
// tools/bots/node262 (see its README.md); no Via front is needed against a 26.2 backend.
// BEICHEN_BOT_PROTOCOL=26.3 -> the same, on the 26.3 stack in tools/bots/node263 (protocol 777).
// BEICHEN_BOT_PROTOCOL=1.21.11 -> the same 26.3 stack (its minecraft-protocol also lists 1.21.11, protocol 774): a
// 1.21.11 client, which reaches a 26.x backend only through the Velocity+ViaBackwards front.
// Unset (default) -> 26.1 from tools/bots/node_modules, which reaches newer servers through the
// Velocity+Via front.
const SUPPORTED_VERSIONS = ['26.1', '26.2', '26.3', '1.21.11'];
const PROTOCOL = { '26.1': 775, '26.2': 776, '26.3': 777, '1.21.11': 774 };
const VERSION = process.env.BEICHEN_BOT_PROTOCOL || '26.1';
if (!SUPPORTED_VERSIONS.includes(VERSION)) {
  throw new Error(`BEICHEN_BOT_PROTOCOL must be 26.1, 26.2, 26.3 or 1.21.11, got '${VERSION}'`);
}
// The old client the proxy drivers speak through ViaBackwards. BEICHEN_OLD_CLIENT_PROTOCOL overrides it.
const OLD_CLIENT_VERSION = process.env.BEICHEN_OLD_CLIENT_PROTOCOL || '1.21.11';
if (!SUPPORTED_VERSIONS.includes(OLD_CLIENT_VERSION)) {
  throw new Error(`BEICHEN_OLD_CLIENT_PROTOCOL must be one of ${SUPPORTED_VERSIONS.join(', ')}, got '${OLD_CLIENT_VERSION}'`);
}
const NODE262 = path.join(__dirname, '..', 'node262', 'node_modules');
const NODE263 = path.join(__dirname, '..', 'node263', 'node_modules');
// Node modules root of the native stack that speaks `version`, or null for the default 26.1 tree.
function stackRootFor(version) {
  if (version === '26.2') return NODE262;
  if (version === '26.3' || version === '1.21.11') return NODE263;
  return null;
}
const STACK_ROOT = stackRootFor(VERSION);
// Module from a stack root (null = the default tree). Every library the bots share a protocol view with (mineflayer,
// minecraft-data, vec3) must come from the same tree, so a native stack never mixes with the 26.1 one.
function requireFrom(root, name) {
  return root ? require(require.resolve(name, { paths: [root] })) : require(name);
}
function stackRequire(name) {
  return requireFrom(STACK_ROOT, name);
}
const mineflayer = stackRequire('mineflayer');
const Vec3 = stackRequire('vec3').Vec3;
// ---- strict client-decode guard -------------------------------------------
// node-minecraft-protocol silently DROPS packets it cannot parse
// (FullPacketParser swallows PartialReadError with a console.log), so wire
// bugs are invisible to behaviour checks. Every bot spawned through this
// harness (and every direct client in tools/bots/*.js via
// attachDecodeGuard) records clientbound decode failures here; finish()
// turns a non-empty list into a FAIL row + result-JSON payload.
const decodeErrors = [];
const guardedClients = new WeakSet();
const mcDataByVersion = new Map();
// bot._client -> the protocol version it speaks, so the packet-name fallback reads the right minecraft-data.
const versionOfClient = new WeakMap();

// Best-effort packet name for a raw clientbound frame: read the leading
// packet-id varint and reverse-map it through minecraft-data for the
// client's current protocol state.
function packetNameFor(client, buffer) {
  try {
    if (!buffer || buffer.length === 0) return 'empty';
    let id = 0;
    let shift = 0;
    for (let i = 0; i < buffer.length && i < 5; i++) {
      const b = buffer[i];
      id |= (b & 0x7f) << shift;
      if ((b & 0x80) === 0) break;
      shift += 7;
    }
    const version = versionOfClient.get(client) || VERSION;
    if (!mcDataByVersion.has(version)) mcDataByVersion.set(version, requireFrom(stackRootFor(version), 'minecraft-data')(version));
    const mcData = mcDataByVersion.get(version);
    const state = (client && (client.protocolState || client.state)) || 'play';
    const dir = mcData.protocol[state] && mcData.protocol[state].toClient;
    const pkt = dir && dir.types && dir.types.packet;
    const mapper = pkt && pkt[1] && pkt[1][0] && pkt[1][0].type;
    const mappings = mapper && mapper[1] && mapper[1].mappings;
    if (mappings) {
      for (const k of Object.keys(mappings)) {
        if (Number(k) === id) return mappings[k];
      }
    }
    return `id_0x${id.toString(16)}`;
  } catch (_) {
    return 'unknown';
  }
}

function isDecodeError(e) {
  if (!e) return false;
  if (e.partialReadError) return true;
  if (e.buffer) return true;
  return /parse error|read error|partialread|unexpected buffer|deserial/i.test(String((e && e.message) || e));
}

// Attach the strict decode guard to a mineflayer bot or a raw
// minecraft-protocol client. Safe to call twice (WeakSet dedupe). Never
// throws: guard wiring must not break spawning.
function attachDecodeGuard(botOrClient, username) {
  try {
    const client = (botOrClient && botOrClient._client) || botOrClient;
    if (!client || typeof client.on !== 'function' || guardedClients.has(client)) return client;
    guardedClients.add(client);
    const who = username || (botOrClient && botOrClient.username) || client.username || '?';
    const record = (packet, err) => {
      // Hard (non-partial) failures pass through BOTH the parsePacketBuffer
      // wrapper below and the client 'error' re-emit (same object travels
      // the stream-error chain). The wrapper flags what it already logged.
      if (err && err.__strictRecorded) return;
      if (err) { try { err.__strictRecorded = true; } catch (_) { /* frozen error — record anyway */ } }
      let head = null;
      try {
        const buf = (err && err.buffer) || null;
        if (Buffer.isBuffer(buf)) head = buf.slice(0, 32).toString('hex');
      } catch (_) { /* head is best-effort */ }
      decodeErrors.push({
        bot: who,
        packet,
        error: String((err && err.message) || err).slice(0, 500),
        state: (client && (client.protocolState || client.state)) || null,
        head,
        at: new Date().toISOString()
      });
      // Immediate line: suite scripts print only a trailing summary, and
      // meetups scripts call finish() in a catch that may never show per-bot
      // context. The triggering-step correlation comes from this timestamp.
      try {
        console.log(`DECODE-ERROR  bot=${who} state=${(client && (client.protocolState || client.state)) || '?'} packet=${packet}  ${String((err && err.message) || err).slice(0, 300)}`);
      } catch (_) { /* logging must never throw */ }
    };
    // Packet name fallback order: (1) the error's own `field` path
    // (`play.toClient.<name>...`, attached by client.js/protodef), which is
    // authoritative even when the raw frame is unavailable; (2) the
    // parsePacketBuffer wrapper's varint reverse-map; (3) 'unknown'.
    const packetNameFromError = (e) => {
      try {
        const f = String((e && e.field) || '');
        const m = f.match(/(?:^|\.)toClient\.([A-Za-z0-9_]+)/);
        if (m) return m[1];
      } catch (_) { /* fall through */ }
      return null;
    };
    if (botOrClient && botOrClient._client) {
      // Mineflayer bot: the loader forwards every client 'error' to bot
      // 'error', so listen on the bot exactly once (avoids double records).
      // This persistent listener also keeps a post-spawn decode error from
      // becoming an unhandled-'error' crash: the run reaches finish() and
      // FAILs with evidence instead.
      botOrClient.on('error', (e) => { if (isDecodeError(e)) record(packetNameFromError(e) || 'unknown', e); });
    } else {
      // Raw minecraft-protocol client: hard parse failures arrive as
      // `Parse error for <state>.toClient...` (client.js re-emits the
      // deserializer stream 'error'). Other client errors
      // (socket/kick/keepalive) are ignored by the filter.
      client.on('error', (e) => { if (isDecodeError(e)) record(packetNameFromError(e) || 'unknown', e); });
    }
    // Silent drops: FullPacketParser swallows PartialReadError (console.log
    // + drop, no 'error' event). Wrap parsePacketBuffer on the live
    // deserializer so the drop is recorded with its packet name, then
    // rethrown to preserve stock behaviour. The deserializer is recreated
    // on every protocol-state change, so re-wrap on 'state' (emitted after
    // setSerializer rebuilds it).
    const wrap = () => {
      try {
        const d = client.deserializer;
        if (!d || d.__strictWrapped) return;
        d.__strictWrapped = true;
        const orig = d.parsePacketBuffer.bind(d);
        d.parsePacketBuffer = (buffer) => {
          try {
            return orig(buffer);
          } catch (e) {
            // Name order matches the comment below: protodef attaches
            // `field` = 'play.toClient.<name>…' to every read failure, and
            // that is authoritative — the varint reverse-map only knows the
            // packets minecraft-data defines, so it misses exactly the
            // undefined ones (the 26.2 `sound` frame) that matter most.
            record(packetNameFromError(e) || packetNameFor(client, buffer), e);
            throw e;
          }
        };
      } catch (_) { /* wrap is best-effort */ }
    };
    wrap();
    client.on('state', wrap);
  } catch (_) { /* guard must never break spawning */ }
  return (botOrClient && botOrClient._client) || botOrClient;
}

function getDecodeErrors() { return decodeErrors; }

function decodeSummary() {
  const byPacket = {};
  for (const e of decodeErrors) byPacket[`${e.state || '?'}.${e.packet}`] = (byPacket[`${e.state || '?'}.${e.packet}`] || 0) + 1;
  return { count: decodeErrors.length, byPacket };
}

// Prints the first 20 recorded decode errors as DECODE-ERROR lines (finish() and the drivers share this).
function printDecodeErrors() {
  for (const e of decodeErrors.slice(0, 20)) {
    console.log(`DECODE-ERROR  bot=${e.bot} state=${e.state} packet=${e.packet}  ${e.error}` +
      (e.head ? `  head=${e.head}` : ''));
  }
  if (decodeErrors.length > 20) console.log(`DECODE-ERROR  ... +${decodeErrors.length - 20} more`);
}

// For drivers that do not end in finish(): returns `code` when no bot recorded a decode error. Otherwise it prints the
// DECODE-ERROR lines and the client_decode_errors FAIL line (finish()'s rule) and returns 1, so the driver exits non-zero.
function decodeExitCode(code = 0) {
  if (decodeErrors.length === 0) return code;
  printDecodeErrors();
  console.log(`FAIL  client_decode_errors  actual=${JSON.stringify(decodeSummary())}  expected={"count":0}`);
  return 1;
}

// One process can hold bots of several versions (26.1, 26.3, 1.21.11), so each native stack's mineflayer is loaded once
// from its own tree; the process's own stack is reused as is.
const mineflayerByRoot = new Map();
function mineflayerFor(version) {
  const root = stackRootFor(version);
  if (root === STACK_ROOT) return mineflayer;
  if (!mineflayerByRoot.has(root)) mineflayerByRoot.set(root, requireFrom(root, 'mineflayer'));
  return mineflayerByRoot.get(root);
}

// Creates a bot on the native stack of `version` (default VERSION) with the strict decode guard attached before its
// first packet can arrive: the same wiring spawnBot uses. Every driver that connects a bot goes through here.
function createBot(options) {
  const version = options.version || VERSION;
  const bot = mineflayerFor(version).createBot({ ...options, version });
  if (bot._client) versionOfClient.set(bot._client, version);
  attachDecodeGuard(bot, options.username);
  return bot;
}

// ---- out-of-range chunk + chat watchers ----------------------------------
// The vanilla client DROPS map_chunk outside its cache center
// (SetChunkCacheCenter ± (view distance + 3)) — bots near 0,0 never saw the
// missing SetChunkCacheCenter bug. mineflayer has no such check, so the
// harness replays it: track the last update_view_position per bot and flag
// every map_chunk outside the accepted range. mineflayer 26.1 names the
// center packet `update_view_position` (older `update_view_distance` is
// the radius packet — do not confuse them).
const borderWatchers = new WeakSet();
const chunkWatchers = new WeakSet();
const chunkViolations = [];
// Track the world border this client is told about (`initialize_world_border`
// / `world_border_center` / `world_border_size`) — attached before spawn so
// the login `initialize_world_border` is captured. Bots expose it as
// `bot._border` (`{cx, cz, size, seen}`).
function watchBorder(bot) {
  try {
    const client = (bot && bot._client) || null;
    if (!client || typeof client.on !== 'function' || borderWatchers.has(client)) return;
    borderWatchers.add(client);
    bot._border = { cx: null, cz: null, size: 0, seen: 0, names: [] };
    client.on('packet', (data, meta) => {
      const n = (meta && meta.name) || '';
      if (!n.includes('border')) return;
      const b = bot._border;
      b.seen++;
      if (b.names.length < 8) b.names.push(n);
      const num = (...keys) => {
        for (const k of keys) if (data && typeof data[k] === 'number') return data[k];
        return undefined;
      };
      const x = num('x', 'centerX', 'center_x');
      const z = num('z', 'centerZ', 'center_z');
      if (x !== undefined) b.cx = x;
      if (z !== undefined) b.cz = z;
      const d = num('diameter', 'newDiameter', 'new_diameter', 'oldDiameter', 'old_diameter', 'size');
      if (d !== undefined && d > 0) b.size = d;
    });
  } catch (_) { /* never break spawn */ }
}

function watchChunks(bot, username) {
  try {
    const client = (bot && bot._client) || null;
    if (!client || typeof client.on !== 'function' || chunkWatchers.has(client)) return;
    chunkWatchers.add(client);
    const who = username || (bot && bot.username) || '?';
    const st = { cx: 0, cz: 0, view: 10, hasCenter: false };
    client.on('update_view_position', (p) => {
      st.cx = p.chunkX | 0; st.cz = p.chunkZ | 0; st.hasCenter = true;
    });
    // Radius announcements (login + update_view_distance); default 10.
    client.on('login', (p) => { if (p && Number.isFinite(p.viewDistance)) st.view = p.viewDistance; });
    client.on('update_view_distance', (p) => { if (p && Number.isFinite(p.viewDistance)) st.view = p.viewDistance; });
    const checkChunk = (kind, x, z) => {
      const r = (st.view | 0) + 3;
      if (Math.abs(x - st.cx) > r || Math.abs(z - st.cz) > r) {
        chunkViolations.push({
          bot: who, kind, x, z,
          center: [st.cx, st.cz], view: st.view, hasCenter: st.hasCenter,
          at: new Date().toISOString()
        });
        try {
          console.log(`CHUNK-RANGE  bot=${who} ${kind} ${x},${z} outside center ${st.cx},${st.cz} view=${st.view}${st.hasCenter ? '' : ' (NO CENTER YET)'}`);
        } catch (_) { /* logging must never throw */ }
      }
    };
    client.on('map_chunk', (p) => {
      if (p && Number.isFinite(p.x) && Number.isFinite(p.z)) checkChunk('map_chunk', p.x, p.z);
    });
    client.on('chunk_biomes', (p) => {
      try {
        const list = (p && p.biomes) || [];
        for (const b of list) {
          const pos = b && b.position;
          if (pos && Number.isFinite(pos.x) && Number.isFinite(pos.z)) checkChunk('chunk_biomes', pos.x, pos.z);
        }
      } catch (_) { /* best-effort */ }
    });
  } catch (_) { /* watchers must never break spawning */ }
}

function getChunkViolations() { return chunkViolations; }

function chunkSummary() {
  return { count: chunkViolations.length, sample: chunkViolations.slice(0, 10) };
}

// Player-chat link watchdog: the client kicks on a globalIndex gap. Record
// every player_chat per bot; finish() reports gaps/stalls as evidence.
const chatWatchers = new WeakSet();
const chatGaps = [];
function watchChat(bot, username) {
  try {
    const client = (bot && bot._client) || null;
    if (!client || typeof client.on !== 'function' || chatWatchers.has(client)) return;
    chatWatchers.add(client);
    const who = username || (bot && bot.username) || '?';
    let last = null;
    client.on('player_chat', (p) => {
      try {
        const g = p && p.globalIndex;
        if (typeof g === 'number') {
          if (last !== null && g !== last + 1) {
            chatGaps.push({ bot: who, prev: last, got: g, at: new Date().toISOString() });
            try { console.log(`CHAT-GAP  bot=${who} globalIndex ${last} -> ${g} (want ${last + 1})`); } catch (_) {}
          }
          last = g;
        }
      } catch (_) { /* best-effort */ }
    });
  } catch (_) { /* watchers must never break spawning */ }
}

function getChatGaps() { return chatGaps; }

function parseArgs() {
  // node script.js [host] [port] [rconPort] [rconPassword]
  return {
    host: process.argv[2] || '127.0.0.1',
    port: Number(process.argv[3] || 25590),
    rconPort: Number(process.argv[4] || 25591),
    rconPass: process.argv[5] || 'oracle'
  };
}

// The vanilla oracle a diff bot compares against, as `{host, port, rconPort,
// rconPass}`. `BEICHEN_ORACLE=host:port:rconPort:rconPass` (the password
// defaults to `oracle`, and the game port defaults to rconPort - 1) overrides
// the DEFAULT below.
//
// Why this exists: the gate's suite and the workers used to share ONE oracle
// (25590/25591), and both sides build fixtures at fixed coordinates and kill
// items on the same platform. That cross-talk produced wave61's two phantom
// diff failures (`give_diff enchantments_empty`, `crafting_diff grid2x2`) —
// see the harness fixes in this same branch. The gate now exports
// `BEICHEN_ORACLE` for the oracle it owns, and workers point their own
// `cargo xtask oracle-front` instance at it (`docs/plan/worker-contract.md`
// rule 16). A diff bot run by hand with NO env var still targets the
// historical gate oracle, so every existing invocation keeps working.
const DEFAULT_ORACLE = { host: '127.0.0.1', port: 25590, rconPort: 25591, rconPass: 'oracle' };

/// Parse `host:port:rconPort[:rconPass]` (the suffix may be omitted).
function parseOracleSpec(spec) {
  const parts = String(spec).split(':');
  if (parts.length < 3 || parts.length > 4) {
    throw new Error(`BEICHEN_ORACLE=${spec}: expected host:port:rconPort[:rconPass]`);
  }
  const port = Number(parts[1]);
  const rconPort = Number(parts[2]);
  if (!Number.isFinite(port) || !Number.isFinite(rconPort)) {
    throw new Error(`BEICHEN_ORACLE=${spec}: ports must be numbers`);
  }
  return { host: parts[0], port, rconPort, rconPass: parts[3] || 'oracle' };
}

function oracleEndpoint() {
  const spec = process.env.BEICHEN_ORACLE;
  return spec ? parseOracleSpec(spec) : { ...DEFAULT_ORACLE };
}

// Cross-process oracle lock. The vanilla/Paper oracles are ONE shared world,
// and the diff bots build their fixtures at fixed coordinates, so two agents
// running diff bots at once corrupt each other's scenarios (observed
// 2026-10-06: menus/anvil/place diffs failing only under concurrency; observed
// again 2026-10-07 for place_diff `sand_falls`: a concurrent process writing
// the fixture cells turned the oracle row into the pre-fall `stone`). The
// first RCON client a process opens to an oracle RCON port takes an
// exclusive lock file (pid inside) and holds it until the process exits;
// other processes wait. A lock whose pid is dead is stale and taken over.
// The lock MUST live on a path shared by every checkout: only `run/worlds`
// is junctioned into agent worktrees (`cargo xtask worktree add`), while
// `run/` itself is per-checkout — a per-checkout lock file silently failed
// to exclude another worktree's bot.
const ORACLE_RCON_PORTS = new Set([25591, 25595]);
const heldOracleLocks = new Set();
function acquireOracleLock(port) {
  if (!ORACLE_RCON_PORTS.has(port) || heldOracleLocks.has(port)) return;
  const fs = require('fs');
  const path = require('path');
  const dir = path.join(__dirname, '..', '..', '..', 'run', 'worlds', '.oracle-locks');
  fs.mkdirSync(dir, { recursive: true });
  const lock = path.join(dir, `oracle-${port}.lock`);
  const sleeper = new Int32Array(new SharedArrayBuffer(4));
  let announced = false;
  for (;;) {
    try {
      fs.writeFileSync(lock, String(process.pid), { flag: 'wx' });
      break;
    } catch (e) {
      if (e.code !== 'EEXIST') throw e;
      let owner = NaN;
      try { owner = Number(fs.readFileSync(lock, 'utf8').trim()); } catch (_) {}
      let alive = false;
      if (Number.isFinite(owner) && owner > 0) {
        try { process.kill(owner, 0); alive = true; } catch (err) { alive = err.code === 'EPERM'; }
      }
      if (!alive) {
        try { fs.unlinkSync(lock); } catch (_) {}
        continue;
      }
      if (!announced) {
        console.error(`[harness] oracle ${port} busy (pid ${owner}); waiting for the lock`);
        announced = true;
      }
      Atomics.wait(sleeper, 0, 0, 1000);
    }
  }
  heldOracleLocks.add(port);
  const release = () => {
    try {
      if (fs.readFileSync(lock, 'utf8').trim() === String(process.pid)) fs.unlinkSync(lock);
    } catch (_) {}
  };
  process.on('exit', release);
  for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, () => { release(); process.exit(130); });
}

function rconClient(host, port, pass) {
  acquireOracleLock(Number(port));
  function cmd(command) {
    return new Promise((resolve, reject) => {
      const s = net.connect(port, host, () => {});
      const id = 7;
      function send(rid, type, body) {
        const b = Buffer.from(body, 'utf8');
        const p = Buffer.alloc(14 + b.length);
        p.writeInt32LE(10 + b.length, 0);
        p.writeInt32LE(rid, 4);
        p.writeInt32LE(type, 8);
        b.copy(p, 12);
        p.writeInt16LE(0, 12 + b.length);
        s.write(p);
      }
      let authed = false;
      let acc = Buffer.alloc(0);
      s.on('data', (d) => {
        acc = Buffer.concat([acc, d]);
        while (acc.length >= 12) {
          const L = acc.readInt32LE(0);
          if (acc.length < 4 + L) break;
          const rid = acc.readInt32LE(4);
          const body = acc.toString('utf8', 12, 4 + L - 2);
          acc = acc.slice(4 + L);
          if (!authed) {
            if (rid === -1) { reject(new Error('rcon auth failed')); s.end(); return; }
            authed = true;
            send(id, 2, command);
          } else {
            resolve(body);
            s.end();
            return;
          }
        }
      });
      s.on('connect', () => send(id, 3, pass));
      s.on('error', reject);
      setTimeout(() => { reject(new Error('rcon timeout: ' + command)); s.destroy(); }, 15000);
    });
  }
  async function cmds(list) {
    const out = [];
    for (const c of list) out.push(await cmd(c));
    return out;
  }
  return { cmd, cmds };
}

function spawnBot({ host, port, username }) {
  return new Promise((resolve, reject) => {
    const bot = createBot({ host, port, username, version: VERSION, auth: 'offline' });
    // Attach BEFORE spawn resolves: join/config packets must be covered too.
    // Attach synchronously — bot._client exists as soon as createBot returns
    // (loader.js assigns it before the first tick).
    try { attachDecodeGuard(bot, username); } catch (_) { /* never break spawn */ }
    try { watchChunks(bot, username); } catch (_) { /* never break spawn */ }
    try { watchBorder(bot); } catch (_) { /* never break spawn */ }
    try { watchChat(bot, username); } catch (_) { /* never break spawn */ }
    bot.once('spawn', () => {
      try { attachDecodeGuard(bot, username); } catch (_) { /* never break spawn */ }
      try { watchChunks(bot, username); } catch (_) { /* never break spawn */ }
      try { watchBorder(bot); } catch (_) { /* never break spawn */ }
      try { watchChat(bot, username); } catch (_) { /* never break spawn */ }
      resolve(bot);
    });
    bot.once('kicked', (r) => reject(new Error('kicked ' + JSON.stringify(r).slice(0, 300))));
    bot.once('error', reject);
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function toNotchYaw(yaw) { return 180 - (yaw * 180) / Math.PI; }
function toNotchPitch(pitch) { return (-pitch * 180) / Math.PI; }

let useSeq = 10000;
// Right-click / use held item in place (buckets, pearls, splash potions, bow
// release path is separate). 26.1 uses the `use_item` packet (hand, sequence,
// rotation); buckets/fluids do NOT go through block_place.
function useHeldItem(bot) {
  useSeq += 1;
  bot._client.write('use_item', {
    hand: 0,
    sequence: useSeq,
    rotation: { x: toNotchYaw(bot.entity.yaw), y: toNotchPitch(bot.entity.pitch) }
  });
  bot.swingArm();
}

// Wait until cond() is truthy. Returns the value or throws on timeout.
async function waitFor(cond, { timeout = 10000, interval = 100, label = 'condition' } = {}) {
  const t0 = Date.now();
  for (;;) {
    const v = await cond();
    if (v) return v;
    if (Date.now() - t0 > timeout) throw new Error('timeout waiting for ' + label);
    await sleep(interval);
  }
}

// Minimal assertion collector: records named checks with pass/fail + values.
function checks() {
  const rows = [];
  function check(name, ok, actual, expected) {
    rows.push({ name, pass: !!ok, actual: actual ?? null, expected: expected ?? null });
  }
  function approx(name, actual, expected, tol) {
    const ok = Number.isFinite(actual) && Number.isFinite(expected) && Math.abs(actual - expected) <= tol;
    rows.push({ name, pass: ok, actual, expected, tolerance: tol });
  }
  return { rows, check, approx };
}

function summarize(rows) {
  const failed = rows.filter((r) => !r.pass);
  return { total: rows.length, passed: rows.length - failed.length, failed: failed.length };
}

// Print PASS/FAIL lines + JSON result file. Exits non-zero when any check fails.
function finish(scenario, args, rows, metrics) {
  const fs = require('fs');
  const path = require('path');
  // Strict decode gate: ANY clientbound packet the client failed to parse
  // (dropped PartialReadError or hard deserializer error) fails the run.
  if (decodeErrors.length > 0) {
    rows.push({
      name: 'client_decode_errors',
      pass: false,
      actual: decodeSummary(),
      expected: { count: 0 }
    });
    printDecodeErrors();
  }
  // Out-of-range chunk gate: chunks the vanilla client would drop (outside
  // the last SetChunkCacheCenter ± view+3) fail the run. Vanilla sends the
  // center before spawn chunks; a missing center shows as hasCenter=false.
  if (chunkViolations.length > 0) {
    rows.push({
      name: 'client_chunk_range',
      pass: false,
      actual: chunkSummary(),
      expected: { count: 0 }
    });
    for (const v of chunkViolations.slice(0, 20)) {
      console.log(`CHUNK-RANGE  bot=${v.bot} ${v.kind} ${v.x},${v.z} outside center ${v.center} view=${v.view}${v.hasCenter ? '' : ' (NO CENTER YET)'}`);
    }
    if (chunkViolations.length > 20) console.log(`CHUNK-RANGE  ... +${chunkViolations.length - 20} more`);
  }
  // Chat-link gate: globalIndex gaps kick real clients; record as evidence
  // but FAIL only when a gap was actually observed.
  if (chatGaps.length > 0) {
    rows.push({
      name: 'client_chat_index_gaps',
      pass: false,
      actual: { count: chatGaps.length, sample: chatGaps.slice(0, 10) },
      expected: { count: 0 }
    });
    for (const g of chatGaps.slice(0, 20)) {
      console.log(`CHAT-GAP  bot=${g.bot} globalIndex ${g.prev} -> ${g.got} (want ${g.prev + 1})`);
    }
    if (chatGaps.length > 20) console.log(`CHAT-GAP  ... +${chatGaps.length - 20} more`);
  }
  const s = summarize(rows);
  const pass = s.failed === 0;
  for (const r of rows) {
    console.log(`${r.pass ? 'PASS' : 'FAIL'}  ${r.name}` +
      (r.actual !== null && r.actual !== undefined ? `  actual=${JSON.stringify(r.actual)}` : '') +
      (r.expected !== null && r.expected !== undefined ? `  expected=${JSON.stringify(r.expected)}` : '') +
      (r.tolerance !== undefined ? `  tol=${r.tolerance}` : ''));
  }
  const result = {
    scenario,
    target: `${args.host}:${args.port}`,
    version: VERSION,
    timestamp: new Date().toISOString(),
    pass,
    summary: s,
    checks: rows,
    metrics: metrics || {},
    decodeErrors,
    chunkViolations,
    chatGaps
  };
  const dir = path.join(__dirname, '..', 'results');
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, `${scenario}-${args.host}-${args.port}.json`);
  fs.writeFileSync(file, JSON.stringify(result, null, 2));
  console.log(pass ? 'PASS' : 'FAIL', `${scenario} ${s.passed}/${s.total} -> ${file}`);
  return pass;
}

// Build a flat stone test platform with bedrock base and clear air above,
// then teleport the named bots onto it. Platform spans x,z in [-15,15].
//
// The bots are teleported onto the platform column BEFORE the fills run:
// `fill`/`setblock` refuse coordinates whose chunk is not resident
// ("That position is not loaded"), and a bot may spawn far from (0,0) —
// the Meetups game parks joiners on its lobby cell, which walks the venue
// grid as rounds consume cells, so on a meetups slot the spawn column is
// wherever the cursor last landed. Filling first silently built nothing
// there and the settle teleport then dropped the bots through the unbuilt
// platform (plugins_api_e2e saw it as /sit finding no floor).
async function setupPlatform(rc, names) {
  for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);
  await sleep(500); // let the platform chunk become resident before filling
  await rc.cmds([
    'fill -15 199 -15 15 199 15 minecraft:bedrock',
    'fill -15 200 -15 15 200 15 minecraft:stone',
    'fill -15 201 -15 15 215 15 minecraft:air',
    'difficulty normal',
    'weather clear',
    'time set 6000'
  ]);
  for (const n of names) {
    await rc.cmds([
      `gamemode survival ${n}`,
      `clear ${n}`,
      `effect clear ${n}`
    ]);
  }
  await sleep(500); // let gamemode/clear settle before tp
  for (const n of names) await rc.cmd(`tp ${n} 0 201 0`);
}

// Authoritative server-side health via RCON `data get entity <name> Health`.
// Returns null on 'No entity was found' or unparseable output.
async function serverHealth(rc, name) {
  const s = await rc.cmd(`data get entity ${name} Health`);
  const m = String(s).match(/([\d.]+)f?\s*$/);
  return m ? parseFloat(m[1]) : null;
}

/// Registry entry id for a `minecraft:data_component_type` name (wire id —
/// the registry order is the protocol order). Read from the generated
/// registries asset so diff scripts never hardcode component ids.
let _dataComponentIds = null;
function dataComponentId(name) {
  if (_dataComponentIds === null) {
    _dataComponentIds = {};
    try {
      const path = require('path').join(__dirname, '..', '..', '..', 'crates', 'data', 'assets', 'registries.json');
      const reg = JSON.parse(require('fs').readFileSync(path, 'utf8'));
      const table = reg['minecraft:data_component_type'] || reg.data_component_type || {};
      const entries = table.entries || table;
      for (const [k, v] of Object.entries(entries)) {
        _dataComponentIds[k] = typeof v === 'number' ? v : v && v.protocol_id;
      }
    } catch (_) { /* lookup stays empty */ }
  }
  return _dataComponentIds[name] != null ? _dataComponentIds[name] : null;
}

module.exports = {
  watchBorder,
  VERSION, OLD_CLIENT_VERSION, PROTOCOL, Vec3, parseArgs, oracleEndpoint, parseOracleSpec, rconClient, spawnBot, createBot, sleep,
  toNotchYaw, toNotchPitch, useHeldItem, waitFor, checks, finish, setupPlatform,
  serverHealth,
  attachDecodeGuard, getDecodeErrors, decodeSummary, decodeExitCode,
  watchChunks, getChunkViolations, chunkSummary,
  watchChat, getChatGaps,
  dataComponentId, stackRequire
};
