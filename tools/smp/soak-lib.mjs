// soak-lib.mjs — pure helpers for tools/smp/soak.mjs (no I/O, no server).
//
// Three concerns, each independently checkable offline (soak-lib.check.mjs):
//   1. Lane geometry: every bot idx owns exactly one movement row, work
//      cell, chunk-border column and container barrel inside the soak
//      arena, deterministically (idx only — never spawn or RNG), so a
//      `--bots 10` run is ten repeatable isolated lanes and lanes never
//      overlap for any supported bot count (1..16).
//   2. Item-stack accounting: parse `data get ... Inventory|Items|
//      EnderItems` SNBT replies (vanilla suffixed numbers and beichen
//      plain numbers alike) and sum stacks by id / soaklane tag. This is
//      the server oracle for container conservation: a stack is proven
//      conserved when the parsed totals before/after a real GUI move
//      agree, never because a substring appeared in a reply.
//   3. Wire-format facts shared with soak.mjs: generic 9x3 menu slot
//      mapping and `execute if items` Count reply parsing.

export const GENERIC_MENU_HOTBAR0 = 54; // generic_9x3: locals 0..26, main 27..53, hotbar 54..62
export const GENERIC_MENU_MAIN0 = 27;

// Radius of the arena-wide item-entity sweep. The platform spans
// x0..x0+127 and oz-12..oz+12 (half diagonal ~65.3), so 90 from the centre
// covers every lane cell, barrel, border column and the portal.
export const ARENA_DROP_SWEEP_RADIUS = 90;
export function arenaDropSweep({ x0, z0, z1, feetY }) {
  return {
    x: x0 + 64,
    y: feetY,
    z: Math.floor((z0 + z1) / 2),
    radius: ARENA_DROP_SWEEP_RADIUS,
  };
}

// Oracle position tolerance for "settled" placement approaches. A walk
// that returns on the client's predicted position can be ahead of the
// server by the last in-flight move packets (or an anti-cheat setback).
// Placement/use packets are judged against the server's position, so wait
// for the server Pos oracle to agree before acting.
export const PLACE_POS_TOLERANCE = { horiz: 1.0, vert: 1.2 };
export function posWithinTolerance(a, b, tol = PLACE_POS_TOLERANCE) {
  if (!a || !b) return false;
  const nums = [a.x, a.y, a.z, b.x, b.y, b.z];
  if (!nums.every(Number.isFinite)) return false;
  return Math.abs(a.x - b.x) <= tol.horiz &&
    Math.abs(a.z - b.z) <= tol.horiz &&
    Math.abs(a.y - b.y) <= tol.vert;
}

// Deterministic lane for bot idx inside the standard soak arena.
// Arena facts owned by soak.mjs main(): x0 is a multiple of 16, the
// platform spans x0..x0+127 and oz-12..oz+12, feetY = groundY+1.
//   cell    x0+16+6*idx on row laneZ (work cell for place/break)
//   barrel  (cell.x+2, oz+11): a row south of every laneZ (max oz+4 at
//           idx 15), so no movement leg ever crosses a barrel block and
//           approaching it north-side never leaves the platform.
//   borderX first chunk border east of the cell, on the lane row.
export function laneGeometry({ x0, oz, groundY, idx }) {
  if (!Number.isInteger(idx) || idx < 0 || idx > 15) {
    throw new Error(`laneGeometry: idx ${idx} outside supported 0..15`);
  }
  const cellX = x0 + 16 + idx * 6;
  const laneZ = oz - 11 + idx;
  const borderX = (Math.floor(cellX / 16) + 1) * 16;
  return {
    idx,
    laneZ,
    cell: { x: cellX, y: groundY + 1, z: laneZ },
    home: { x: cellX - 1.5, y: groundY + 1, z: laneZ + 0.5 },
    barrel: { x: cellX + 2, y: groundY + 1, z: oz + 11 },
    borderX,
    borderZ: laneZ,
  };
}

// True when every lane for `botCount` bots is cell/barrel/row distinct
// and inside the arena footprint (x0..x0+127, oz-12..oz+12).
export function lanesFitArena(botCount, { x0, oz }) {
  const seenCells = new Set(), seenBarrels = new Set(), seenRows = new Set();
  for (let idx = 0; idx < botCount; idx++) {
    const lane = laneGeometry({ x0, oz, groundY: 64, idx });
    const cellKey = `${lane.cell.x},${lane.cell.z}`;
    const barrelKey = `${lane.barrel.x},${lane.barrel.z}`;
    if (seenCells.has(cellKey) || seenBarrels.has(barrelKey) || seenRows.has(lane.laneZ)) return false;
    seenCells.add(cellKey); seenBarrels.add(barrelKey); seenRows.add(lane.laneZ);
    if (lane.cell.x < x0 || lane.barrel.x > x0 + 127) return false;
    if (lane.laneZ < oz - 12 || lane.laneZ > oz + 12) return false;
    if (lane.barrel.z !== oz + 11 || lane.borderX > x0 + 127) return false;
    // A barrel must never sit on any lane's movement row.
    if (lane.barrel.z === lane.laneZ) return false;
  }
  return true;
}

// Vanilla/GUI menu slot for a player-inventory slot number as printed by
// `data get entity ... Inventory` (0..8 hotbar, 9..35 main), in a generic
// 9x3 menu. Returns null for slots with no generic-menu counterpart.
export function menuSlotForInventorySlot(slot) {
  if (slot >= 0 && slot <= 8) return GENERIC_MENU_HOTBAR0 + slot;
  if (slot >= 9 && slot <= 35) return GENERIC_MENU_MAIN0 + (slot - 9);
  return null;
}

function parseCompound(snbt) {
  const id = /\bid\s*:\s*"([^"]+)"/.exec(snbt);
  const count = /\bcount\s*:\s*(-?\d+)/.exec(snbt);
  const slot = /\bSlot\s*:\s*(-?\d+)/.exec(snbt);
  const lane = /\bsoaklane\s*:\s*(-?\d+)/.exec(snbt);
  return {
    id: id ? id[1] : null,
    count: count ? Number(count[1]) : 1,
    slot: slot ? Number(slot[1]) : null,
    soaklane: lane ? Number(lane[1]) : null,
    // Recognition facts for provisioning: a stack is only ever replaced
    // by soak when its count was explicit and it carries no components
    // (incl. no soaklane custom_data). Absent count defaults to 1 above
    // for counting compat, but hasCount=false must never be provisioned.
    hasCount: count !== null,
    // An empty components:{} serialization carries no components and
    // must not make a plain stack unrecognizable; any non-empty
    // components compound (incl. custom_data tags) counts as tagged.
    hasComponents: /\bcomponents\s*:/.test(snbt) && !/\bcomponents\s*:\s*\{\}/.test(snbt),
  };
}

// Parse every top-level compound of the first SNBT list in a
// `data get ...` reply: [{Slot:0b,id:"minecraft:dirt",count:64b}, ...].
// Handles vanilla byte suffixes (64b), beichen plain numbers (64) and
// spaces after colons/commas; braces inside string literals and the
// nested minecraft:custom_data={...} compound are tracked correctly.
// A reply with no list (empty/absent NBT) parses to [].
export function parseItemStacks(text) {
  if (typeof text !== 'string') return [];
  const start = text.indexOf('[');
  if (start < 0) return [];
  const stacks = [];
  let depth = 0, objStart = -1, inStr = false;
  for (let i = start + 1; i < text.length; i++) {
    const ch = text[i];
    if (inStr) {
      if (ch === '\\') i++;
      else if (ch === '"') inStr = false;
      continue;
    }
    if (ch === '"') { inStr = true; continue; }
    if (ch === '{') { if (depth === 0) objStart = i; depth++; }
    else if (ch === '}') {
      depth--;
      if (depth === 0 && objStart >= 0) { stacks.push(parseCompound(text.slice(objStart, i + 1))); objStart = -1; }
    } else if (ch === ']' && depth === 0) break;
  }
  return stacks;
}

// Total count of stacks with this id (and, when `lane` is given, this
// soaklane tag). Untagged stacks never match a tagged query.
export function countStacks(stacks, id, lane = null) {
  let total = 0;
  for (const s of stacks) {
    if (s.id !== id) continue;
    if (lane !== null && s.soaklane !== lane) continue;
    total += s.count;
  }
  return total;
}

// A "plain" stack of `id`: explicit legal count, no lane tag, no
// components at all. Only plain stacks may be created, shrunk, cleared
// or counted by provisioning; anything else is unrecognized and sacred.
export function isPlainItemStack(stack, id = 'minecraft:dirt') {
  return !!stack && stack.id === id && stack.soaklane === null && !stack.hasComponents &&
    stack.hasCount === true && Number.isInteger(stack.count) && stack.count >= 1 && stack.count <= 64;
}

export function plainItemTotal(stacks, id = 'minecraft:dirt') {
  return stacks.reduce((n, s) => n + (isPlainItemStack(s, id) ? s.count : 0), 0);
}

// Plan an explicit-count hotbar provision for one player Inventory
// (parsed stacks). Goal: `want` (default a full 64) plain `id` in
// `slot` (default hotbar.0). Pure — no I/O; the caller executes and
// re-verifies. Returns one of:
//   { refuse: <reason>, kind: 'refuse', ... }  slot holds an unrecognized
//     stack (wrong id, tagged, components, illegal/missing count) or
//     duplicate slot entries: NEVER replace; the caller fails loudly.
//   { refuse: null, kind: 'full', current: want, transfers: [], create: 0 }
//   { refuse: null, kind, current, transfers: [{slot, take, remaining}],
//     create, moved }  move `moved` plain items from other inventory
//     slots (lowest slot first; each source is set to `remaining`, or
//     cleared when 0) and create exactly `create` new items, so that
//     current + moved + create === want. kind is 'transfer' (moved>0,
//     create=0), 'mixed' (both >0), 'topup' (current>0, moved=0) or
//     'provision' (current=0, moved=0: slot empty and no plain stack
//     elsewhere to transfer from). Unrecognized stacks elsewhere are
//     never touched and never counted toward the goal.
export function planDirtProvision(stacks, { slot = 0, id = 'minecraft:dirt', want = 64 } = {}) {
  const at = stacks.filter((s) => s.slot === slot);
  if (at.length > 1) {
    return { refuse: `duplicate stacks at slot ${slot}`, kind: 'refuse', current: null, transfers: [], create: 0, moved: 0 };
  }
  let current = 0;
  if (at.length === 1) {
    if (!isPlainItemStack(at[0], id)) {
      return {
        refuse: `slot ${slot} holds unrecognized stack id=${at[0].id} count=${at[0].count} soaklane=${at[0].soaklane} components=${at[0].hasComponents}`,
        kind: 'refuse', current: null, transfers: [], create: 0, moved: 0,
      };
    }
    current = at[0].count;
  }
  if (current === want) return { refuse: null, kind: 'full', current, transfers: [], create: 0, moved: 0 };
  const elsewhere = stacks.filter((s) => s.slot !== slot && s.slot !== null && s.slot >= 0 && s.slot <= 35 && isPlainItemStack(s, id));
  const seenSlots = new Set();
  for (const s of elsewhere) {
    if (seenSlots.has(s.slot)) {
      return { refuse: `duplicate plain stacks at slot ${s.slot}`, kind: 'refuse', current, transfers: [], create: 0, moved: 0 };
    }
    seenSlots.add(s.slot);
  }
  elsewhere.sort((a, b) => a.slot - b.slot);
  let need = want - current;
  let moved = 0;
  const transfers = [];
  for (const s of elsewhere) {
    if (need <= 0) break;
    const take = Math.min(need, s.count);
    transfers.push({ slot: s.slot, take, remaining: s.count - take });
    moved += take;
    need -= take;
  }
  const kind = moved > 0 ? (need > 0 ? 'mixed' : 'transfer') : (current > 0 ? 'topup' : 'provision');
  return { refuse: null, kind, current, transfers, create: need, moved };
}

// Tagged stack a lane bot must be able to account for after every move.
export const soaklaneMarker = (lane) => `{soaklane:${lane},tok:[I;7,${lane},-3]}`;
export const soaklaneFilter = (lane) => `[minecraft:custom_data~${soaklaneMarker(lane)}]`;

// Parse an `execute if items ...` reply. Vanilla and beichen both answer
// "Test passed. Count: N" on success and "Test failed" on failure; a
// failed test is a genuine count of 0, anything else is unparseable
// (null) and must never be read as success.
export function parseExecuteCount(text) {
  if (typeof text !== 'string') return null;
  const m = /Test passed\.?\s*Count:\s*(-?\d+)/i.exec(text);
  if (m) return { passed: true, count: Number(m[1]) };
  if (/Test failed/i.test(text)) return { passed: false, count: 0 };
  return null;
}

// Parse `data get entity <name> SelectedItemSlot` (an integer). Unparseable
// replies are null, never a default 0 that could look like hotbar.0.
export function parseSelectedItemSlot(text) {
  if (typeof text !== 'string') return null;
  const m = /:\s*(-?\d+)\s*$/.exec(text.trim());
  if (!m) return null;
  const n = Number(m[1]);
  return Number.isInteger(n) ? n : null;
}

// Parse the single compound in a `data get entity <name> SelectedItem`
// reply into the same shape as parseItemStacks entries. Returns null when
// absent/unparseable (never a phantom stack).
export function parseHeldStack(text) {
  if (typeof text !== 'string') return null;
  const start = text.indexOf('{');
  if (start < 0) return null;
  let depth = 0, inStr = false, end = -1;
  for (let i = start; i < text.length; i++) {
    const ch = text[i];
    if (inStr) {
      if (ch === '\\') i++;
      else if (ch === '"') inStr = false;
      continue;
    }
    if (ch === '"') { inStr = true; continue; }
    if (ch === '{') depth++;
    else if (ch === '}') {
      depth--;
      if (depth === 0) { end = i; break; }
    }
  }
  if (end < 0) return null;
  return parseCompound(text.slice(start, end + 1));
}

// The unique plain-dirt stack in `slot` of a parsed Inventory list, or
// null (missing, duplicate, wrong item, tagged/component stack). Used to
// verify actual fixture contents separately from the selection oracle.
export function plainDirtSlot(stacks, slot = 0) {
  if (!Array.isArray(stacks)) return null;
  const at = stacks.filter((s) => s.slot === slot);
  if (at.length !== 1) return null;
  return isPlainItemStack(at[0], 'minecraft:dirt') ? at[0] : null;
}
