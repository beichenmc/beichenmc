#!/usr/bin/env node
// Self-test for the strict client-decode guard (tools/bots/lib/harness.js).
//
// The guard has two jobs and this file pins both, offline — no server, no
// mineflayer connection:
//
//   1. a clientbound frame the decoder cannot parse is RECORDED, with the
//      packet name and the bytes around the failure;
//   2. that record makes a run FAIL. `finish()` turns any recorded decode
//      error into a `client_decode_errors` FAIL row, and every bot script
//      built on the harness therefore fails with it.
//
// It works by handing the guard a fake client whose deserializer throws the
// way node-minecraft-protocol does for a truncated frame
// (FullPacketParser.parsePacketBuffer → PartialReadError with `buffer` set).
//
// Usage: node tools/bots/lib/decode_guard_selftest.js
// Exit 0 + "DECODE-GUARD-SELFTEST-PASS"; 1 + the reason otherwise.

'use strict';

const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { EventEmitter } = require('events');

// The harness pulls in the bot protocol stack (mineflayer + minecraft-data)
// at require time, which only exists after `npm install` in tools/bots. The
// guard itself is pure JS and this test uses nothing from the stack, so a
// checkout without node_modules reports SKIP rather than a stack trace.
let H;
try {
  H = require('./harness');
} catch (e) {
  if (e && e.code === 'MODULE_NOT_FOUND') {
    console.log('DECODE-GUARD-SELFTEST-SKIP  tools/bots/node_modules missing (npm install there first)');
    process.exit(0);
  }
  throw e;
}

// A `clientbound/minecraft:sound` frame the 26.2 client cannot parse. The
// real packet is VarInt(packet id) + sound holder + source + x/y/z ints +
// volume + pitch + seed; the holder's inline branch is
// `VarInt(0) + Identifier + Optional<Float>` and this frame stops inside the
// identifier, so any conforming decoder raises PartialReadError.
// The leading varint is the 26.2 `sound` id in the play.toClient direction.
const SOUND_PACKET_ID = 0x69;
const MALFORMED_SOUND = Buffer.from([
  SOUND_PACKET_ID,        // packet id
  0x00,                   // holder: inline sound (not a registry id)
  0x0d,                   // identifier length 13…
  0x6d, 0x69, 0x6e,       // "min" — and then the frame ENDS, mid-identifier
]);

/** A stand-in for a minecraft-protocol client with a failing deserializer. */
function fakeClient() {
  const client = new EventEmitter();
  client.protocolState = 'play';
  client.deserializer = {
    parsePacketBuffer(buffer) {
      // What FullPacketParser does on a short frame: PartialReadError with
      // the raw buffer attached (`buffer` is what the guard slices for head).
      const err = new Error(
        "PartialReadError: Read error for undefined : undefined"
      );
      err.partialReadError = true;
      err.buffer = buffer;
      err.field = 'play.toClient.sound';
      throw err;
    },
  };
  return client;
}

let failures = 0;
function check(name, fn) {
  try {
    fn();
    console.log(`PASS  ${name}`);
  } catch (e) {
    failures++;
    console.log(`FAIL  ${name}: ${e && e.message}`);
  }
}

// --- 1. the guard records the failure, named, with the bytes ----------------
check('a malformed sound frame is recorded with its packet name and head', () => {
  const before = H.getDecodeErrors().length;
  const client = fakeClient();
  H.attachDecodeGuard(client, 'SelftestBot');
  // Drive it through the same path the live client does: the deserializer
  // throws, and the guard's wrapper records before rethrowing.
  let threw = false;
  try {
    client.deserializer.parsePacketBuffer(MALFORMED_SOUND);
  } catch (_) {
    threw = true;
  }
  assert.ok(threw, 'the deserializer still throws (stock behaviour preserved)');
  const errs = H.getDecodeErrors();
  assert.strictEqual(errs.length, before + 1, 'exactly one record added');
  const rec = errs[errs.length - 1];
  assert.strictEqual(rec.bot, 'SelftestBot');
  assert.strictEqual(rec.packet, 'sound', 'the packet name comes from the error field');
  assert.strictEqual(rec.state, 'play');
  assert.ok(rec.head && rec.head.startsWith('69'), `head carries the leading bytes: ${rec.head}`);
  assert.ok(rec.error.length > 0, 'the error text is kept');
});

// --- 2. that record is a hard FAIL for a run -------------------------------
check('finish() turns the record into a client_decode_errors FAIL row', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'decode-guard-selftest-'));
  const outPath = path.join(tmp, 'result.json');
  const rows = [];
  const logs = [];
  const origLog = console.log;
  console.log = (...a) => { logs.push(a.join(' ')); };
  let result;
  try {
    result = H.finish(
      'decode-guard-selftest',
      { host: 'selftest', port: 0, out: outPath },
      rows,
      {}
    );
  } finally {
    console.log = origLog;
  }
  const failRow = rows.find((r) => r.name === 'client_decode_errors');
  assert.ok(failRow, 'a client_decode_errors row was pushed');
  assert.strictEqual(failRow.pass, false, 'the row is a FAIL');
  assert.ok(failRow.actual.count >= 1, 'it counts the recorded error');
  assert.ok(
    failRow.actual.byPacket['play.sound'] >= 1,
    `byPacket names the packet: ${JSON.stringify(failRow.actual.byPacket)}`
  );
  assert.strictEqual(result && result.pass, false, 'the run result is pass=false');
  assert.ok(
    logs.some((l) => l.includes('DECODE-ERROR') && l.includes('packet=sound')),
    'the summary prints the packet name'
  );
  // The result JSON on disk carries the same evidence.
  if (fs.existsSync(outPath)) {
    const disk = JSON.parse(fs.readFileSync(outPath, 'utf8'));
    assert.strictEqual(disk.pass, false, 'result JSON says pass=false');
  }
  fs.rmSync(tmp, { recursive: true, force: true });
});

if (failures) {
  console.log(`DECODE-GUARD-SELFTEST-FAIL  ${failures} check(s) failed`);
  process.exit(1);
}
console.log('DECODE-GUARD-SELFTEST-PASS');
process.exit(0);
