// soak-lib.check.mjs — offline check for soak-lib.mjs (no server needed).
//   node tools/smp/soak-lib.check.mjs
// Exits nonzero on the first failed invariant. Sample replies cover the
// vanilla SNBT dialect (byte suffixes, nested custom_data) and the
// beichen plain-number dialect (spaces after colons).
import { laneGeometry, lanesFitArena, menuSlotForInventorySlot, parseItemStacks, countStacks, parseExecuteCount, soaklaneMarker, isPlainItemStack, plainItemTotal, planDirtProvision, parseSelectedItemSlot, parseHeldStack, plainDirtSlot, posWithinTolerance, arenaDropSweep } from './soak-lib.mjs';

let checks = 0;
function eq(actual, want, what) {
  checks++;
  const a = JSON.stringify(actual), w = JSON.stringify(want);
  if (a !== w) { console.error(`FAIL ${what}: got ${a} want ${w}`); process.exit(1); }
}
function ok(cond, what) { eq(!!cond, true, what); }

// --- lanes: 1..16 bots fit, disjoint, barrel off every movement row ---
for (const n of [1, 5, 10, 15, 16]) ok(lanesFitArena(n, { x0: -352, oz: 41 }), `lanesFitArena(${n})`);
let fit17Threw = false;
try { lanesFitArena(17, { x0: -352, oz: 41 }); } catch { fit17Threw = true; }
ok(fit17Threw, 'lanesFitArena(17) rejects unsupported bot count');
const l0 = laneGeometry({ x0: 0, oz: 0, groundY: 64, idx: 0 });
const l9 = laneGeometry({ x0: 0, oz: 0, groundY: 64, idx: 9 });
const l15 = laneGeometry({ x0: 0, oz: 0, groundY: 64, idx: 15 });
eq(l0.cell, { x: 16, y: 65, z: -11 }, 'lane0 cell');
eq(l0.barrel, { x: 18, y: 65, z: 11 }, 'lane0 barrel');
eq(l9.laneZ, -2, 'lane9 row');
eq(l15.cell.x, 106, 'lane15 cell x still inside 128-wide arena');
eq(l15.borderX, 112, 'lane15 border inside arena');
eq(new Set([l0, l9, l15].map((l) => l.laneZ)).size, 3, 'lane rows distinct');
let threw = false;
try { laneGeometry({ x0: 0, oz: 0, groundY: 64, idx: 16 }); } catch { threw = true; }
ok(threw, 'lane16 rejected');

// --- menu slot mapping (generic 9x3) ---
eq(menuSlotForInventorySlot(0), 54, 'hotbar0 menu slot');
eq(menuSlotForInventorySlot(1), 55, 'hotbar1 menu slot');
eq(menuSlotForInventorySlot(8), 62, 'hotbar8 menu slot');
eq(menuSlotForInventorySlot(9), 27, 'main0 menu slot');
eq(menuSlotForInventorySlot(35), 53, 'main26 menu slot');
eq(menuSlotForInventorySlot(36), null, 'armor slot has no generic menu slot');
eq(menuSlotForInventorySlot(-1), null, 'negative slot rejected');

// --- SNBT parsing: vanilla dialect ---
const vanilla = 'smpb3 has the following entity data: [{Slot:0b,id:"minecraft:dirt",count:64b},{Slot:1b,id:"minecraft:emerald",count:7b,components:{"minecraft:custom_data":{soaklane:3,tok:[I;7,3,-3]}}},{Slot:9b,id:"minecraft:emerald",count:2b}]';
let stacks = parseItemStacks(vanilla);
eq(stacks.length, 3, 'vanilla stack count');
eq(countStacks(stacks, 'minecraft:dirt'), 64, 'vanilla dirt total');
eq(countStacks(stacks, 'minecraft:emerald', 3), 7, 'vanilla tagged emerald total');
eq(countStacks(stacks, 'minecraft:emerald', 4), 0, 'other lane tag never matches');
eq(countStacks(stacks, 'minecraft:emerald'), 9, 'untagged query sums all emeralds');
eq(stacks[1].slot, 1, 'vanilla slot parsed');
eq(stacks[1].soaklane, 3, 'vanilla soaklane parsed through nested compound');

// --- SNBT parsing: beichen plain dialect with spaces ---
const beichen = 'The block at 18, 65, 11 has the following block data: [{Slot: 0, id: "minecraft:emerald", count: 7, components: {"minecraft:custom_data": {soaklane: 0, tok: [I; 7, 0, -3]}}}]';
stacks = parseItemStacks(beichen);
eq(stacks.length, 1, 'beichen stack count');
eq(countStacks(stacks, 'minecraft:emerald', 0), 7, 'beichen tagged total');
eq(stacks[0].slot, 0, 'beichen slot parsed');

// --- empty / absent replies parse to no stacks, never to a phantom ---
eq(parseItemStacks('smpb0 has the following entity data: []'), [], 'empty list');
eq(parseItemStacks('smpb0 has no data for Inventory'), [], 'no-data reply');
eq(parseItemStacks(''), [], 'empty reply');
eq(parseItemStacks(undefined), [], 'undefined reply');

// --- execute-if-items reply parsing ---
eq(parseExecuteCount('Test passed. Count: 7'), { passed: true, count: 7 }, 'execute count 7');
eq(parseExecuteCount('Test passed. Count: 0'), { passed: true, count: 0 }, 'execute count 0 is passed');
eq(parseExecuteCount('Test failed'), { passed: false, count: 0 }, 'execute failed is count 0');
eq(parseExecuteCount('Unknown command'), null, 'refusal is unparseable, not zero');
eq(parseExecuteCount(''), null, 'empty reply unparseable');
eq(soaklaneMarker(3), '{soaklane:3,tok:[I;7,3,-3]}', 'marker shape matches SNBT samples');

// --- dirt provisioning plans: explicit counts, recognized stacks only ---
const inv = (list) => parseItemStacks(`x has the following entity data: [${list}]`);
// parser recognition facts
eq(parseItemStacks(vanilla)[0].hasComponents, false, 'plain dirt has no components flag');
eq(parseItemStacks(vanilla)[0].hasCount, true, 'plain dirt count explicit');
eq(parseItemStacks(vanilla)[1].hasComponents, true, 'tagged emerald components flag');
eq(isPlainItemStack(parseItemStacks(vanilla)[0]), true, 'plain dirt recognized');
eq(isPlainItemStack(parseItemStacks(vanilla)[1]), false, 'tagged stack not plain dirt');
// full slot0: nothing to do
let plan = planDirtProvision(inv('{Slot:0b,id:"minecraft:dirt",count:64b}'));
eq(plan.kind, 'full', 'full slot0 kind'); eq(plan.create, 0, 'full slot0 creates 0'); eq(plan.moved, 0, 'full slot0 moves 0');
// partial slot0: create exactly the shortfall
plan = planDirtProvision(inv('{Slot:0b,id:"minecraft:dirt",count:37b}'));
eq(plan.kind, 'topup', 'partial slot0 kind'); eq(plan.current, 37, 'partial current'); eq(plan.create, 27, 'topup creates 64-37');
// empty slot0, plain dirt in main: transfer only, create nothing
plan = planDirtProvision(inv('{Slot:9b,id:"minecraft:dirt",count:64b},{Slot:10b,id:"minecraft:dirt",count:5b}'));
eq(plan.kind, 'transfer', 'empty+main kind'); eq(plan.create, 0, 'transfer creates 0'); eq(plan.moved, 64, 'transfer moves 64');
eq(plan.transfers, [{ slot: 9, take: 64, remaining: 0 }], 'transfer drains lowest slot first');
// partial slot0 + partial elsewhere: mixed, sum invariant holds
plan = planDirtProvision(inv('{Slot:0b,id:"minecraft:dirt",count:50b},{Slot:9b,id:"minecraft:dirt",count:10b}'));
eq(plan.kind, 'mixed', 'mixed kind'); eq(plan.current + plan.moved + plan.create, 64, 'current+moved+create = want');
eq(plan.transfers, [{ slot: 9, take: 10, remaining: 0 }], 'mixed drains elsewhere'); eq(plan.create, 4, 'mixed creates remainder');
// elsewhere stack partially used: source shrinks to remaining, never cleared wrongly
plan = planDirtProvision(inv('{Slot:0b,id:"minecraft:dirt",count:60b},{Slot:9b,id:"minecraft:dirt",count:40b}'));
eq(plan.kind, 'transfer', 'partial-source kind'); eq(plan.transfers, [{ slot: 9, take: 4, remaining: 36 }], 'source shrinks by take only');
// empty everywhere: provision a full stack, counted as create
plan = planDirtProvision(inv(''));
eq(plan.kind, 'provision', 'empty kind'); eq(plan.create, 64, 'provision creates 64'); eq(plan.current, 0, 'provision current 0');
// unrecognized slot0 stacks are refused, never replaced
for (const [snbt, what] of [
  ['{Slot:0b,id:"minecraft:emerald",count:3b}', 'wrong id at slot0'],
  ['{Slot:0b,id:"minecraft:dirt",count:64b,components:{"minecraft:custom_data":{soaklane:2,tok:[I;7,2,-3]}}}', 'tagged dirt at slot0'],
  ['{Slot:0b,id:"minecraft:dirt",count:65b}', 'oversize stack at slot0'],
  ['{Slot:0b,id:"minecraft:dirt"}', 'countless stack at slot0'],
  ['{Slot:0b,id:"minecraft:dirt",count:10b},{Slot:0b,id:"minecraft:dirt",count:5b}', 'duplicate slot0 stacks'],
]) {
  const p = planDirtProvision(inv(snbt));
  eq(p.kind, 'refuse', `${what} refused`);
  ok(p.create === 0 && p.transfers.length === 0, `${what}: refusal touches nothing`);
}
// tagged dirt elsewhere is neither counted nor moved
plan = planDirtProvision(inv('{Slot:9b,id:"minecraft:dirt",count:20b,components:{"minecraft:custom_data":{soaklane:1,tok:[I;7,1,-3]}}}'));
eq(plan.kind, 'provision', 'tagged elsewhere not transferred'); eq(plan.moved, 0, 'tagged elsewhere moved 0');
eq(plainItemTotal(inv('{Slot:0b,id:"minecraft:dirt",count:64b},{Slot:1b,id:"minecraft:emerald",count:7b,components:{"minecraft:custom_data":{soaklane:3,tok:[I;7,3,-3]}}}')), 64, 'plain total ignores tagged/other stacks');
// empty components:{} serialization is still a plain stack
plan = planDirtProvision(inv('{Slot:0b,id:"minecraft:dirt",count:64b,components:{}}'));
eq(plan.kind, 'full', 'empty-components dirt recognized plain');

// --- selected-slot / held-item oracle parsing (scope 0 is real, not a default) ---
eq(parseSelectedItemSlot('smpb5 has the following entity data: 0'), 0, 'SelectedItemSlot 0');
eq(parseSelectedItemSlot('smpb5 has the following entity data: 8'), 8, 'SelectedItemSlot 8');
eq(parseSelectedItemSlot('smpb5 has no data for SelectedItemSlot'), null, 'missing SelectedItemSlot is null, not 0');
eq(parseSelectedItemSlot(''), null, 'empty SelectedItemSlot reply null');
eq(parseSelectedItemSlot(undefined), null, 'undefined SelectedItemSlot reply null');
let held = parseHeldStack('smpb5 has the following entity data: {id: "minecraft:dirt", count: 63}');
ok(!!held, 'held dirt parses');
eq(held.id, 'minecraft:dirt', 'held dirt id'); eq(held.count, 63, 'held dirt count');
eq(isPlainItemStack(held), true, 'held plain dirt recognized');
held = parseHeldStack('smpb5 has the following entity data: {id: "minecraft:emerald", count: 7, components: {"minecraft:custom_data": {soaklane: 4, tok: [I; 7, 4, -3]}}}');
eq(held.soaklane, 4, 'held tagged emerald soaklane');
eq(held.count, 7, 'held tagged emerald count');
eq(isPlainItemStack(held), false, 'held tagged emerald not plain');
eq(parseHeldStack('smpb5 has no data for SelectedItem'), null, 'absent SelectedItem is null');
eq(parseHeldStack(''), null, 'empty SelectedItem reply null');
eq(parseHeldStack('{id: "minecraft:dirt", count: 1'), null, 'unclosed held compound null');

// --- actual slot0 contents vs selection: plain dirt only, never zero-as-loss ---
eq(plainDirtSlot(parseItemStacks(vanilla), 0)?.count, 64, 'plainDirtSlot reads the unique slot0 dirt');
eq(plainDirtSlot(parseItemStacks(vanilla), 1), null, 'plainDirtSlot rejects non-dirt slot');
eq(plainDirtSlot(parseItemStacks('x has the following entity data: []'), 0), null, 'plainDirtSlot empty inventory null');
eq(plainDirtSlot(parseItemStacks('x has the following entity data: [{Slot:0b,id:"minecraft:dirt",count:63b},{Slot:0b,id:"minecraft:dirt",count:1b}]'), 0), null, 'plainDirtSlot duplicate slot null');
eq(plainDirtSlot(parseItemStacks('x has the following entity data: [{Slot:0b,id:"minecraft:dirt",count:63b,components:{"minecraft:custom_data":{soaklane:1,tok:[I;7,1,-3]}}}]'), 0), null, 'plainDirtSlot tagged dirt null');

// --- oracle position tolerance and arena drop sweep geometry ---
ok(posWithinTolerance({ x: 1, y: 65, z: -2 }, { x: 1.9, y: 66.1, z: -1.1 }), 'position within tolerance');
ok(!posWithinTolerance({ x: 0, y: 65, z: 0 }, { x: 1.01, y: 65, z: 0 }), 'horizontal drift rejected');
ok(!posWithinTolerance({ x: 0, y: 65, z: 0 }, { x: 0, y: 66.21, z: 0 }), 'vertical drift rejected');
ok(!posWithinTolerance({ x: NaN, y: 65, z: 0 }, { x: 0, y: 65, z: 0 }), 'NaN position rejected');
const sweep = arenaDropSweep({ x0: 0, z0: -12, z1: 12, feetY: 65 });
eq(sweep, { x: 64, y: 65, z: 0, radius: 90 }, 'arena drop sweep centre/radius');
for (const idx of [0, 15]) {
  const lane = laneGeometry({ x0: 0, oz: 0, groundY: 64, idx });
  for (const p of [lane.cell, lane.barrel, { x: lane.borderX, y: lane.cell.y, z: lane.borderZ }]) {
    ok(Math.hypot(p.x - sweep.x, p.z - sweep.z) < sweep.radius, `lane${idx} point inside arena drop sweep`);
  }
}

console.log(`soak-lib.check: ${checks} checks PASS`);
