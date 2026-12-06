// capture.js — record RAW decompressed clientbound packet payloads during
// join + a teleport to far-away coordinates so we can byte-diff chunk
// packets between the vanilla oracle and our server.
//
// Usage: node capture.js <host> <port> [rconPort] [rconPass] [--tp x z]
// Writes tools/bots/captures/<host>-<port>.json
//   { packets: {name: [hexPayload...]}, meta: {chunkTarget: "x,z", chunkPackets: {"x,z": hex}} }
//
// Raw buffers come from client.on('packet', data, meta, buffer) — `buffer`
// is the packet payload INCLUDING the leading packet-id varint
// (protodef parsePacketBuffer: buffer.slice(0,size)).
const mc = require('minecraft-protocol');
const fs = require('fs');
const path = require('path');

const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25565);
const rconPort = Number(process.argv[4] || 0);
const rconPass = process.argv[5] || '';
const tpIdx = process.argv.indexOf('--tp');
const TP = tpIdx >= 0 ? { x: Number(process.argv[tpIdx + 1]), z: Number(process.argv[tpIdx + 2]) } : null;

const outDir = path.join(__dirname, 'captures');
fs.mkdirSync(outDir, { recursive: true });
const outFile = path.join(outDir, `${host}-${port}.json`);

const H = require('./lib/harness');

const client = mc.createClient({
  host, port, username: 'CapA', version: '26.1', auth: 'offline',
});
try { H.attachDecodeGuard(client, 'CapA'); } catch (_) { /* capture is best-effort */ }
try { H.watchChunks({ _client: client, username: 'CapA' }, 'CapA'); } catch (_) { /* best-effort */ }
try { H.watchChat({ _client: client, username: 'CapA' }, 'CapA'); } catch (_) { /* best-effort */ }
const chunkPackets = {};
const order = [];
let done = false;

function finish(reason) {
  if (done) return;
  done = true;
  const doc = {
    host, port, capturedAt: new Date().toISOString(), reason,
    meta: { chunkTarget: TP ? `${TP.x >> 4},${TP.z >> 4}` : null },
    order,
    packets: seen,
    chunkPackets,
  };
  fs.writeFileSync(outFile, JSON.stringify(doc, null, 1));
  console.log('wrote', outFile, '| packets:', order.length, '| map_chunk:', Object.keys(chunkPackets).length);
  try { client.end(); } catch {}
  setTimeout(() => process.exit(0), 300);
}

client.on('packet', (data, meta, buffer) => {
  const name = meta && meta.name ? meta.name : 'unknown';
  const hex = buffer ? buffer.toString('hex') : '';
  (seen[name] = seen[name] || []).push(hex);
  order.push(name);
  if (name === 'map_chunk' && data && typeof data.x === 'number' && buffer) {
    chunkPackets[`${data.x},${data.z}`] = hex;
  }
});
client.on('error', (e) => { console.log('client error:', e.message); const bad = H.getDecodeErrors(); if (bad.length) console.log(`decode-errors: ${bad.length}`, JSON.stringify(bad.slice(0, 5))); });
client.on('end', () => { finish('ended'); });
client.once('disconnect', () => { finish('kicked'); });

client.once('player_position', async () => {
  console.log('spawned; capturing join traffic...');
  await new Promise((r) => setTimeout(r, 8000));
  if (TP && rconPort) {
    try {
      const rc = H.rconClient(host, rconPort, rconPass);
      const cmd = `tp CapA ${TP.x} 80 ${TP.z}`;
      console.log('rcon:', cmd);
      await rc.cmd(cmd);
      await new Promise((r) => setTimeout(r, 8000));
    } catch (e) {
      console.log('rcon/tp failed:', e.message);
    }
  }
  finish('timeout');
});

setTimeout(() => finish('global timeout'), 40000);
