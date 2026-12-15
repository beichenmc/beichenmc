// smp_player.js — one offline bot session for the SMP save round-trip gate,
// on the real protocol-778 client (tools/bedrock-bots/java263_client.mjs).
//
// Joins a loopback 26.4 server, optionally digs the fixture dirt block
// (statistics), sends chat commands, stays online a fixed time (the gate
// teleports it between dimensions meanwhile), then disconnects and writes
// a JSON report.  The client has no inventory/equip surface, so the held
// map is arranged server-side by the gate (`item replace ... mainhand`);
// this helper only proves the session spawns, stays connected without
// disconnect/decode errors, and moves/looks — player-inventory correctness
// is asserted by the gate on the saved playerdata, not over the wire.
//
// Usage:
//   node tools/save_diff/smp_player.js --host 127.0.0.1 --port 25580 \
//     --name SmpFixture --stay-seconds 30 --dig --chat "/say hi" \
//     --out report.json
//
// Exit 0 iff the bot reached Play, got a position, and saw no disconnect.
'use strict';

const fs = require('fs');

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i >= 0 && i + 1 < process.argv.length ? process.argv[i + 1] : fallback;
}
function hasFlag(name) { return process.argv.includes(name); }
function allArgs(name) {
  const out = [];
  for (let i = 0; i < process.argv.length - 1; i++) {
    if (process.argv[i] === name) out.push(process.argv[i + 1]);
  }
  return out;
}

const report = {
  name: arg('--name', 'SmpFixture'),
  protocol: 778,
  port: Number(arg('--port', '25565')),
  spawned: false,
  gotPosition: false,
  position: null,
  dig: null,
  chatsSent: [],
  chatMessagesSeen: 0,
  errors: [],
};

const outPath = arg('--out', null);
function finish(code) {
  if (outPath) {
    try { fs.writeFileSync(outPath, JSON.stringify(report, null, 1)); } catch (_) {}
  }
  try { process.stdout.write(JSON.stringify(report) + '\n'); } catch (_) {}
  // Hard exit: a kicked socket/keepalive can otherwise keep the loop alive.
  setTimeout(() => process.exit(code), 100);
  process.exit(code);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// The fixture is stationary; teleports are acknowledged by the client.
// Do not synthesize falling or modify a just-received teleport position.
async function main() {
  let mod;
  try {
    mod = await import('../bedrock-bots/java263_client.mjs');
  } catch (e) {
    report.errors.push('client load failed: ' + (e && e.stack || e));
    finish(1);
  }
  const { connectJava263Bot, encodeVarInt, encodeBlockPos, encodeString } = mod;

  const client = await connectJava263Bot({
    host: arg('--host', '127.0.0.1'),
    port: report.port,
    username: report.name,
    timeoutMs: Number(arg('--timeout', '90')) * 1000,
  }).catch((e) => {
    report.errors.push('connect failed: ' + e.message);
    return null;
  });
  if (!client) finish(1);

  client.on('error', (e) => report.errors.push('client error: ' + e.message));

  const deadline = Date.now() + Number(arg('--timeout', '90')) * 1000;
  while (!client.gotPosition && Date.now() < deadline) {
    if (client.errors.length) break;
    await sleep(200);
  }
  report.spawned = !!client.spawned;
  report.gotPosition = !!client.gotPosition;
  if (!report.gotPosition) {
    report.errors.push(`no position packet (spawned=${client.spawned}, state=${client.state})`);
    client.close();
    finish(1);
  }
  report.position = { ...client.pos };
  const ready = arg('--ready-file', null);
  if (ready) fs.writeFileSync(ready, '', { flag: 'wx' });

  for (const cmd of allArgs('--chat')) {
    try {
      // Serverbound Chat packet (id 7 in 26.4): bare string payload, no
      // signed-chat envelope (loopback servers run enforce-secure-profile=false).
      client.sendPacket(7, encodeString(cmd.startsWith('/') ? cmd.slice(1) : cmd));
      report.chatsSent.push(cmd);
    } catch (e) {
      report.errors.push(`chat failed ${cmd}: ${e.message}`);
    }
  }

  if (hasFlag('--dig')) {
    // Survival dig needs START, progress time, then FINISH (a same-tick
    // start+finish pair is rejected by vanilla).  Block is across the
    // west face from the bot teleport point (121,66,120).
    const target = { x: 122, y: 65, z: 120 };
    const face = 4; // west
    const act = (id) => {
      client.sendPacket(41, Buffer.concat([ // PLAYER_ACTION
        encodeVarInt(id),
        encodeBlockPos(target.x, target.y, target.z),
        Buffer.from([face]),
        encodeVarInt(client.actionSeq++),
      ]));
    };
    try {
      const digDelay = Number(arg('--dig-delay-seconds', '0')) * 1000;
      if (digDelay > 0) await sleep(digDelay);
      act(0);
      await sleep(1500);
      act(3);
      await sleep(300);
      report.dig = `dig start+finish sent at ${target.x},${target.y},${target.z}`;
    } catch (e) {
      report.dig = 'dig failed: ' + e.message;
    }
  }

  if (hasFlag('--use-map')) {
    // Protocol 778 UseItem: main hand, sequence, yaw and pitch.
    client.sendPacket(67, Buffer.concat([
      encodeVarInt(0), encodeVarInt(client.actionSeq++), Buffer.alloc(8),
    ]));
  }
  const stayMs = Number(arg('--stay-seconds', '5')) * 1000;
  const started = Date.now();
  while (Date.now() - started < stayMs) {
    await sleep(100);
    if (client.errors.length) break;
  }

  report.position = { ...client.pos };
  report.chatMessagesSeen = client.chatMessages.length;
  for (const e of client.errors || []) report.errors.push(String(e).replace(/[^\x20-\x7e]+/g, ' ').trim());
  client.close();
  finish(report.errors.length === 0 && report.spawned && report.gotPosition ? 0 : 1);
}

main().catch((e) => {
  report.errors.push(String(e && e.stack || e));
  finish(1);
});
