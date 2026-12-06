#!/usr/bin/env node
// Self-test for the per-scenario `selfOnly` filter in `fold` (tools/bots/lib/packets.js).
//
// A `selfOnly` scenario (packet_diff `lava`, `sprint`, `swim`, ...) compares only the
// records addressed to the bot itself. Any other entity's entity_metadata that happens to
// be in view (a creeper that catches fire in the test world) is world residue, and must not
// reach the diff: before this filter was restored, `lava` failed on that creeper's
// shared-flags byte (`DATA_SHARED_FLAGS_ID`, key 0) alone.
//
// Offline, no server: fold() is handed two framed entity_metadata records, one for `self`
// and one for another entity, both carrying the watched key 0.
//
// Usage: node tools/bots/lib/packets_selftest.js
// Exit 0 + "PACKETS-SELFTEST-PASS"; 1 + the reason otherwise.

'use strict';

const P = require('./packets');

const watched = [{ key: 0, type: 'byte', value: 1 }];
const frames = [
  { name: 'entity_metadata', data: { entityId: 'self', watched } },
  { name: 'entity_metadata', data: { entityId: 'e4', watched } },
];

const out = P.fold(frames, new Set(['entity_metadata']), { selfOnly: true });
const got = out.entity_metadata || [];

function fail(reason) {
  console.error(`PACKETS-SELFTEST-FAIL: ${reason}`);
  process.exit(1);
}

if (got.length !== 1) fail(`selfOnly kept ${got.length} entity_metadata records, want 1: ${JSON.stringify(got)}`);
if (got[0].entityId !== 'self') fail(`kept the record of ${got[0].entityId}, want self`);

// Without selfOnly the same frames are both compared (the scenarios that name other entities rely on it).
const all = P.fold(frames, new Set(['entity_metadata']), {}).entity_metadata || [];
if (all.length !== 2) fail(`without selfOnly kept ${all.length} records, want 2`);

// `bow` pins `spawnTypes` to the arrow (nextwave52/56: a late zombie or a death's orb in a window made `spawn_entity` len 2 vs 1
// on one server only). With `firstOnly`, a non-arrow spawn that precedes the arrow in the window must not become the step's
// compared record.
const ARROW = 8;
const ZOMBIE = 130;
const spawns = [
  { name: 'spawn_entity', data: { entityId: 'e1', type: ZOMBIE, objectData: 0 } },
  { name: 'spawn_entity', data: { entityId: 'e2', type: ARROW, objectData: 'self' } },
];
const bowFold = P.fold(spawns, new Set(['spawn_entity']), { spawnTypes: new Set([ARROW]), firstOnly: new Set(['spawn_entity']), shapeOnly: true });
const bowSpawns = bowFold.spawn_entity || [];
if (bowSpawns.length !== 1) fail(`spawnTypes kept ${bowSpawns.length} spawn_entity records, want 1: ${JSON.stringify(bowSpawns)}`);
if (bowSpawns[0].type !== '<n>' || bowSpawns[0].objectData !== '<id>') fail(`kept ${JSON.stringify(bowSpawns[0])}, want the arrow's shape`);
const noArrow = P.fold(spawns.slice(0, 1), new Set(['spawn_entity']), { spawnTypes: new Set([ARROW]), firstOnly: new Set(['spawn_entity']), shapeOnly: true });
if ((noArrow.spawn_entity || []).length !== 0) fail(`a lone zombie spawn survived spawnTypes: ${JSON.stringify(noArrow.spawn_entity)}`);

console.log('PACKETS-SELFTEST-PASS');
