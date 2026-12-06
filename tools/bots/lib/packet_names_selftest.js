// packet_names_selftest.js — offline check that every packet name the differential harness compares is a real 26.3
// clientbound play packet. A name that is not one never matches anything, so its row records nothing on either side
// and always "matches" (the `uhc-xp-pickup` row listed `take_item_entity`/`set_experience` for that reason).
//
// Reads the scenario table straight from packet_diff.js (no copy) plus the lists in lib/packets.js, and checks each name
// against the clientbound play packets of minecraft-data 26.3, the stack the 26.3 bots decode with.
// Usage: node tools/bots/lib/packet_names_selftest.js   (exit 1 when any name is unknown)
'use strict';

process.env.BEICHEN_BOT_PROTOCOL = '26.3';

const H = require('./harness');
const P = require('./packets');
const { SCENARIOS } = require('../packet_diff');

// Keys whose Set values name packets: the packets a scenario focuses on, compares as a list / first / last record, or
// as a set, and the packets it skips or ignores.
const NAME_KEYS = new Set(['focus', 'lastOnly', 'firstOnly', 'setCompared', 'skip', 'ignore', 'selfOnlyTypes']);

// The 26.3 play clientbound packet names: the `name` mapper of `protocol.play.toClient` (`packet` container, field `name`).
function clientboundPlayNames() {
  const mcData = H.stackRequire('minecraft-data')('26.3');
  const packet = mcData.protocol.play.toClient.types.packet;
  const nameField = packet[1].find((f) => f.name === 'name');
  return new Set(Object.values(nameField.type[1].mappings));
}

// Every (key, name) pair under `node`, at any depth: a scenario's own lists and the lists of its steps.
function collect(scenarioId, node, hits, depth = 0) {
  if (!node || typeof node !== 'object' || depth > 8) return;
  for (const [key, value] of Object.entries(node)) {
    if (NAME_KEYS.has(key) && value instanceof Set) {
      for (const name of value) hits.push({ where: scenarioId, key, name });
    } else if (value && typeof value === 'object') {
      collect(scenarioId, value, hits, depth + 1);
    }
  }
}

const known = clientboundPlayNames();
const hits = [];
for (const [id, scenario] of Object.entries(SCENARIOS)) collect(id, scenario, hits);
for (const name of P.COUNT_ONLY) hits.push({ where: 'lib/packets.js', key: 'COUNT_ONLY', name });
for (const name of P.SET_COMPARED) hits.push({ where: 'lib/packets.js', key: 'SET_COMPARED', name });

const unknown = hits.filter((h) => !known.has(h.name));
for (const h of unknown) console.log(`UNKNOWN  ${h.where}  ${h.key}  ${h.name}`);
console.log(`packet-names: ${hits.length} names across ${Object.keys(SCENARIOS).length} scenarios and the lib lists, `
  + `${unknown.length} not a 26.3 clientbound play packet`);
if (unknown.length === 0) console.log('PACKET-NAMES-SELFTEST-PASS');
process.exit(unknown.length === 0 ? 0 : 1);
