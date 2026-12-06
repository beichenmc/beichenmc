// teams_probe.js — capture the RAW `teams` (ClientboundSetPlayerTeamPacket)
// frames a server sends for a scripted set of /team commands, and show how the
// bot stack decodes them.
//
// Why: `meetups_e2e.js` reported `client_decode_errors {"play.teams":N}` with
// "Missing characters in string". This tool made the bytes visible on both
// sides, which settled it: vanilla sends a `0x08` String root for a plain
// display name/prefix/suffix and a `0x0A` compound for a styled one, and ours
// matched it exactly. The decode error came from a 775 client being admitted
// instead of refused (`crates/testkit/tests/login_protocol_gate.rs`). Keep this
// around to re-check either side after a codec change.
//
// Usage:
//   node teams_probe.js <host> <port> <rconPort> <rconPass> [--version 26.2]
//                       [--name Probe] [--cmd "…"] [--cmd "…"] …
//
// Default commands reproduce the Meetups shape: a plain display name, a styled
// prefix (`§4[RED] `) and a plain suffix, plus a component-JSON display name.
//
// Output: one line per captured frame with the packet-id varint, the full
// payload hex, the decode outcome and the decoded parameters (when it parses).

const net = require('net');
const path = require('path');

const argv = process.argv.slice(2);
let VERSION = '26.2';
let NAME = 'Probe';
const CMDS = [];
const pos = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--version') VERSION = argv[++i];
  else if (argv[i] === '--name') NAME = argv[++i];
  else if (argv[i] === '--cmd') CMDS.push(argv[++i]);
  else pos.push(argv[i]);
}
const host = pos[0] || '127.0.0.1';
const port = Number(pos[1] || 25650);
const rconPort = Number(pos[2] || 25750);
const rconPass = pos[3] || 'smoke';

const NODE262 = path.join(__dirname, 'node262', 'node_modules');
const NODE263 = path.join(__dirname, 'node263', 'node_modules');
// Same selection as lib/harness.js: the native stack named by BEICHEN_BOT_PROTOCOL owns every
// protocol-view library, so mineflayer/minecraft-protocol/minecraft-data never mix trees.
const stackRoot = VERSION === '26.2' ? NODE262 : VERSION === '26.3' ? NODE263 : null;
const stackRequire = (n) => (stackRoot ? require(require.resolve(n, { paths: [stackRoot] })) : require(n));
const mc = stackRequire('minecraft-protocol');
const mcData = stackRequire('minecraft-data')(VERSION);

const defaultCmds = [
  'team add probe plainname',
  'team add probe2 [{"text":"Styled","color":"red","bold":true}]',
  'team modify probe prefix "§4[RED] "',
  'team modify probe suffix " tail"',
  'team modify probe2 prefix [{"text":"[","color":"gold"},{"text":"G","color":"green","bold":true}]',
  'team modify probe displayName [{"text":"Disp","color":"aqua"},{"text":"lay","color":"blue","underlined":true}]',
];
const cmds = CMDS.length ? CMDS : defaultCmds;

// The `teams` packet id for this version (the bots' `play.teams`).
let teamsId = null;
try {
  const m = mcData.protocol.play.toClient.types.packet[1][0].type[1].mappings;
  for (const [k, v] of Object.entries(m)) if (v === 'teams') teamsId = Number(k);
} catch (_) { /* resolved lazily below */ }

function rconCmd(command) {
  return new Promise((resolve, reject) => {
    const s = net.connect(rconPort, host, () => {});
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
        } else { resolve(body); s.end(); return; }
      }
    });
    s.on('connect', () => send(id, 3, rconPass));
    s.on('error', reject);
    setTimeout(() => { reject(new Error('rcon timeout')); s.destroy(); }, 15000);
  });
}

const frames = [];
const client = mc.createClient({ host, port, username: NAME, version: VERSION, auth: 'offline' });

// Independent decoder so a parse failure is reported rather than swallowed.
function decode(raw) {
  let deser;
  try { deser = mc.createDeserializer({ state: 'play', isServer: false, version: VERSION, noErrorLogging: true }); } catch (e) { return { error: 'deserializer: ' + e.message }; }
  try {
    const parsed = deser.parsePacketBuffer(raw);
    return { name: parsed.data && parsed.data.name, params: parsed.data && parsed.data.params, size: parsed.metadata && parsed.metadata.size };
  } catch (e) { return { error: e.message }; }
}

let hooked = new WeakSet();
let total = 0;
// The tap must read DECOMPRESSED packet bodies. While compression is being
// negotiated the live source is the splitter (compressed frames); after
// `set_compression` nmp swaps in a decompressor. Hook every source once, so a
// late decompressor is still covered.
function hook() {
  const src = client.decompressor || client.splitter;
  if (!src || hooked.has(src)) return;
  hooked.add(src);
  src.on('data', onFrame);
}
function onFrame(raw) {
  if (!Buffer.isBuffer(raw) || raw.length === 0) return;
  // packet-id varint
  let id = 0, shift = 0, i = 0;
  for (; i < raw.length && i < 5; i++) {
    const b = raw[i];
    id |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) { i++; break; }
    shift += 7;
  }
  total++;
  if (process.env.PROBE_DEBUG && total < 25) console.log(`frame id=0x${id.toString(16)} len=${raw.length} hex=${raw.slice(0,24).toString('hex')}`);
  const d = decode(raw);
  if (teamsId != null ? id !== teamsId : d.name !== 'teams') return;
  frames.push({ id, hex: raw.toString('hex'), d });
  console.log(`teams frame id=0x${id.toString(16)} len=${raw.length} bytes=${raw.toString('hex')}`);
  if (d.error) console.log(`  DECODE FAIL: ${d.error}`);
  else console.log(`  decoded: ${JSON.stringify(d.params)}`);
}
function hookAll() {
  hook();
  const origSet = client.setCompressionThreshold && client.setCompressionThreshold.bind(client);
  if (origSet && !client.__probeWrapped) {
    client.__probeWrapped = true;
    client.setCompressionThreshold = (t) => { const r = origSet(t); hook(); return r; };
  }
}

client.on('packet', () => hookAll());
let started = false;
async function run() {
  if (started) return;
  started = true;
  hookAll();
  console.log(`spawned as ${NAME} on ${host}:${port} (${VERSION}); teamsId=${teamsId}`);
  await new Promise((r) => setTimeout(r, 2000));
  for (const c of cmds) {
    let out;
    try { out = await rconCmd(c); } catch (e) { out = 'rcon error: ' + e.message; }
    console.log(`rcon> ${c}  => ${String(out).slice(0, 200)}`);
    await new Promise((r) => setTimeout(r, 700));
  }
  await new Promise((r) => setTimeout(r, 2000));
  console.log(`--- ${frames.length} teams frame(s) captured (${total} frames seen)`);
  try { client.end(); } catch {}
  setTimeout(() => process.exit(frames.some((f) => f.d.error) ? 1 : 0), 300);
}
// 26.2 names the initial player position packet `position`; 26.1 calls it
// `player_position`. Either one means play state is live.
client.on('login', () => setTimeout(run, 500));
client.on('position', () => run());
client.on('player_position', () => run());
client.on('error', (e) => { console.log('client error:', e.message); });
setTimeout(() => { console.log('global timeout'); process.exit(2); }, 60000);
