// furnace_diff.js — furnace behaviour diff: beichenmc vs the vanilla oracle.
//
// Scenario `smelt_iron` (the plan's P4 acceptance): 8 iron ore + 1 coal in a
// furnace → 8 iron ingots + XP.
//   * 1 coal burns 1600 ticks (`FuelValues`, coal = 8 × 200); 8 smelts at
//     200 ticks each = exactly 1600 progress ticks — the 8th ingot lands on
//     the tick the fuel reaches 1.
//
// Compared per row (the oracle's row IS the expected value):
//   * `ingots`   — the result-slot ItemStack bytes (OPTIONAL_STREAM_CODEC
//                  payload, tapped before nmp's deserializer) + count.
//   * `lit_total`— data slot 1 (`litTotalTime`) → 1600 for coal.
//   * `cook_total` — data slot 3 (`cookingTotalTime`) → 200 for iron ore.
//   * `cook_ticks` — samples of data slot 2 (`cookingTimer`) for the first
//                  cook: 0→200, one sample per tick while it runs.
//   * `lit`      — the furnace block's `lit` property while cooking (the
//                  `AbstractFurnaceBlock.LIT` state write).
//   * `xp`       — `bot.experience.points` delta after taking the result
//                  (8 × 0.7 = 5.6 → 5 + a 0.6 fraction roll, so ±1 between
//                  servers is vanilla-correct RNG variance).
//
//   node furnace_diff.js [scenarios...]
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25640:25740:smoke   (slot 4)
// Exit 0 = identical rows on both servers, 1 = any diff/error.
const H = require('./lib/harness');

const argv = process.argv.slice(2);
function parseEndpoint(spec, def) {
  const parts = String(spec).split(':');
  if (parts.length !== 4) throw new Error(`bad endpoint ${spec}`);
  return { host: parts[0], port: Number(parts[1]), rconPort: Number(parts[2]), rconPass: parts[3] };
}
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25640, rconPort: 25740, rconPass: 'smoke' };
let BOTNAME = 'FurnD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  if (a === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (a === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (a === '--name') BOTNAME = argv[++i];
  else only.push(a);
}

// Private pad at x/z 299..302 — the oracle is SHARED with the other diff
// scripts (which rebuild the -15..15 platform), so this scenario owns its own
// pad far outside every other script's area.
const PAD = { x0: 299, y0: 99, z0: 299, x1: 302, y1: 110, z1: 302 };
const FURNACE_POS = { x: 301, y: 100, z: 300 };
const STAND_POS = { x: 300.5, y: 100, z: 300.5 };
// `AbstractFurnaceMenu` slots: 0 ingredient, 1 fuel, 2 result.
const [SLOT_INPUT, SLOT_FUEL, SLOT_RESULT] = [0, 1, 2];

async function retryUntilLoaded(rc, cmd) {
  for (let i = 0; i < 60; i++) {
    const out = await rc.cmd(cmd);
    if (!/not loaded/i.test(String(out))) return out;
    await H.sleep(250);
  }
  throw new Error(`chunk never loaded for: ${cmd}`);
}

async function buildPad(rc, name) {
  await rc.cmd(`tp ${name} ${STAND_POS.x} ${STAND_POS.y} ${STAND_POS.z}`);
  await retryUntilLoaded(rc, `fill ${PAD.x0} ${PAD.y0} ${PAD.z0} ${PAD.x1} ${PAD.y0} ${PAD.z1} minecraft:bedrock`);
  await retryUntilLoaded(rc, `fill ${PAD.x0} ${PAD.y0 + 1} ${PAD.z0} ${PAD.x1} ${PAD.y1} ${PAD.z1} minecraft:air`);
  await retryUntilLoaded(rc, `setblock ${FURNACE_POS.x} ${FURNACE_POS.y} ${FURNACE_POS.z} minecraft:furnace`);
  await rc.cmd(`tp ${name} ${STAND_POS.x} ${STAND_POS.y} ${STAND_POS.z}`);
}

// --- wire readers (same rules as give_diff.js / brewing_diff.js) -----------
function readVarInt(buf, pos) {
  let value = 0;
  let shift = 0;
  const start = pos;
  for (;;) {
    const b = buf[pos++];
    if (b === undefined) throw new Error('varint overrun');
    value |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) break;
    shift += 7;
    if (pos - start > 5) throw new Error('varint too long');
  }
  return { value: value | 0, next: pos };
}
const readShort = (buf, pos) => ({ value: buf.readInt16BE(pos), next: pos + 2 });
const skipVarInt = (buf, pos) => readVarInt(buf, pos).next;

// Component values we may meet on the result stack: nothing (plain ingot).
// Anything else aborts the frame parse (a component we cannot skip would
// silently desync the read).
function skipPatch(buf, pos) {
  const added = readVarInt(buf, pos);
  const removed = readVarInt(buf, added.next);
  if (added.value !== 0 || removed.value !== 0) {
    throw new Error(`unexpected component patch (added=${added.value} removed=${removed.value})`);
  }
  return removed.next;
}

function readItem(buf, pos) {
  const start = pos;
  const count = readVarInt(buf, pos);
  if (count.value === 0) return { empty: true, next: count.next };
  let p = skipVarInt(buf, count.next); // item id
  p = skipPatch(buf, p);
  return { empty: false, count: count.value, next: p, bytes: buf.slice(start, p) };
}

// Slots of a `window_items` / `set_slot` frame, `{ slot: {count, hex} }`.
function frameSlots(name, payload) {
  let pos = readVarInt(payload, 0).next; // packet id
  const container = readVarInt(payload, pos);
  pos = container.next;
  pos = readVarInt(payload, pos).next; // state id
  const out = { containerId: container.value, slots: {} };
  if (name === 'set_slot') {
    const slot = readShort(payload, pos);
    const item = readItem(payload, slot.next);
    if (!item.empty) out.slots[slot.value] = { count: item.count, hex: item.bytes.toString('hex') };
    pos = item.next;
  } else if (name === 'window_items') {
    const n = readVarInt(payload, pos);
    pos = n.next;
    for (let i = 0; i < n.value; i++) {
      const item = readItem(payload, pos);
      pos = item.next;
      if (!item.empty) out.slots[i] = { count: item.count, hex: item.bytes.toString('hex') };
    }
    pos = readItem(payload, pos).next; // carried
  } else {
    return null;
  }
  if (pos !== payload.length) {
    throw new Error(`${name} parse left ${payload.length - pos} of ${payload.length} bytes unread`);
  }
  return out;
}

// ---------------------------------------------------------------------------
// Furnace watch
// ---------------------------------------------------------------------------

function attachFurnaceWatch(bot) {
  const w = { containerId: null, slots: {}, lit: [], litTotal: [], progress: [], cookTotal: [] };
  const onPacket = (data, meta, buffer) => {
    const name = meta && meta.name;
    if (name !== 'window_items' && name !== 'set_slot') return;
    try {
      const f = frameSlots(name, buffer);
      if (!f || w.containerId == null || f.containerId !== w.containerId) return;
      for (const [slot, v] of Object.entries(f.slots)) w.slots[slot] = v;
    } catch (_) { /* unrelated resync frame */ }
  };
  const onData = (p) => {
    const id = p.windowId ?? p.containerId;
    if (w.containerId == null || id !== w.containerId) return;
    if (p.property === 0) w.lit.push(p.value);
    if (p.property === 1) w.litTotal.push(p.value);
    if (p.property === 2) w.progress.push(p.value);
    if (p.property === 3) w.cookTotal.push(p.value);
  };
  bot._client.on('packet', onPacket);
  bot._client.on('craft_progress_bar', onData);
  return w;
}

/// Ticks the first cook took, from the progress samples: the run of values
/// 1..total before the first wrap to 0 (one sample per tick).
function firstCookTicks(progress) {
  let start = -1;
  for (let i = 0; i < progress.length; i++) {
    if (progress[i] === 1) { start = i; break; }
  }
  if (start < 0) return null;
  let end = start;
  for (let i = start; i < progress.length; i++) {
    if (progress[i] === 0) { end = i; break; }
    end = i;
  }
  return end - start + 1;
}

async function prep(ep, name) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  await rc.cmds([
    'difficulty normal',
    'weather clear',
    'time set 6000',
    `gamemode survival ${name}`,
    `clear ${name}`,
    `effect clear ${name}`,
  ]);
  await buildPad(rc, name);
  await H.waitFor(
    () => (bot.blockAt(new H.Vec3(FURNACE_POS.x, FURNACE_POS.y, FURNACE_POS.z)) || {}).name === 'furnace',
    { label: 'furnace placed', timeout: 20000 }
  );
  await H.sleep(600);
  return { rc, bot };
}

async function put(bot, win, itemName, dest, count) {
  const it = bot.inventory.items().find((i) => i.name === itemName);
  if (!it) {
    const inv = bot.inventory.items().map((i) => `${i.name}x${i.count}@${i.slot}`).join(', ');
    throw new Error(`no ${itemName} in inventory (have: ${inv})`);
  }
  await bot.transfer({
    window: win, itemType: it.type, metadata: null, count, nbt: null,
    sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd,
    destStart: dest, destEnd: dest + 1,
  });
  await H.sleep(250);
}

async function openFurnace(bot, rc) {
  const pos = new H.Vec3(FURNACE_POS.x, FURNACE_POS.y, FURNACE_POS.z);
  if ((bot.blockAt(pos) || {}).name !== 'furnace') {
    await rc.cmd(`setblock ${FURNACE_POS.x} ${FURNACE_POS.y} ${FURNACE_POS.z} minecraft:furnace`);
    await H.sleep(600);
  }
  const blk = bot.blockAt(pos);
  if (!blk || blk.name !== 'furnace') {
    throw new Error(`furnace missing at ${FURNACE_POS.x},${FURNACE_POS.y},${FURNACE_POS.z} (got ${blk && blk.name})`);
  }
  const win = await bot.openBlock(blk);
  if (win.type !== 'minecraft:furnace') {
    throw new Error(`opened ${win.type}, not a furnace`);
  }
  await H.sleep(400);
  return win;
}

async function scenSmelt(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  const w = attachFurnaceWatch(bot);
  try {
    await rc.cmd(`give ${name} minecraft:iron_ore 8`);
    await rc.cmd(`give ${name} minecraft:coal 1`);
    await H.waitFor(() => bot.inventory.items().length >= 2, { label: 'materials land' });
    await H.sleep(400);
    const win = await openFurnace(bot, rc);
    w.containerId = win.id;
    const xpBefore = bot.experience ? bot.experience.points : null;
    await put(bot, win, 'iron_ore', SLOT_INPUT, 8);
    await put(bot, win, 'coal', SLOT_FUEL, 1);
    // Sample the LIT state early, while the first cook runs: the fuel runs
    // out on the very tick the 8th ingot lands, so a late sample races the
    // `lit` write (`AbstractFurnaceBlock.LIT`).
    {
      const litDeadline = Date.now() + 30000;
      while (Date.now() < litDeadline && w.progress.length < 5) await H.sleep(50);
    }
    const lit = (() => {
      const b = bot.blockAt(new H.Vec3(FURNACE_POS.x, FURNACE_POS.y, FURNACE_POS.z));
      return b && b.getProperties ? b.getProperties().lit : null;
    })();
    // Wait for the 8th ingot (the fuel runs out on the same tick).
    const deadline = Date.now() + 180000;
    while (Date.now() < deadline) {
      if (bot._client && bot._client.ended) throw new Error('bot disconnected mid-smelt');
      const r = w.slots[SLOT_RESULT];
      if (r && r.count === 8) break;
      await H.sleep(100);
    }
    const result = w.slots[SLOT_RESULT];
    if (!result || result.count !== 8) {
      throw new Error(`expected 8 ingots, got ${JSON.stringify(result)} (progress n=${w.progress.length} tail=${w.progress.slice(-3)})`);
    }
    // Take the result (shift-click → inventory) and let the XP orbs land.
    await bot.clickWindow(SLOT_RESULT, 0, 1);
    const xpDeadline = Date.now() + 15000;
    let xpAfter = xpBefore;
    while (Date.now() < xpDeadline) {
      xpAfter = bot.experience ? bot.experience.points : xpAfter;
      if (xpAfter > xpBefore) {
        await H.sleep(1500); // orbs merging/landing
        xpAfter = bot.experience ? bot.experience.points : xpAfter;
        break;
      }
      await H.sleep(200);
    }
    try { win.close(); } catch (_) {}
    return {
      ingots: result.hex,
      count: result.count,
      lit_total: w.litTotal.length ? w.litTotal[w.litTotal.length - 1] : null,
      cook_total: w.cookTotal.length ? w.cookTotal[w.cookTotal.length - 1] : null,
      cook_ticks: firstCookTicks(w.progress),
      lit,
      xp: xpAfter - xpBefore,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

const SCENARIOS = { smelt_iron: scenSmelt };

function rowEqual(n, oracle, ours) {
  if (JSON.stringify(oracle.ingots) !== JSON.stringify(ours.ingots)) return false;
  if (oracle.count !== ours.count) return false;
  if (oracle.lit_total !== ours.lit_total) return false;
  if (oracle.cook_total !== ours.cook_total) return false;
  if (oracle.cook_ticks == null || ours.cook_ticks == null) return false;
  if (Math.abs(oracle.cook_ticks - ours.cook_ticks) > 1) return false;
  if (String(oracle.lit) !== String(ours.lit)) return false;
  // 8 × 0.7 = 5.6 → 5 plus a 0.6 fraction roll: ±1 is vanilla RNG variance.
  if (Math.abs(oracle.xp - ours.xp) > 1) return false;
  return true;
}

async function main() {
  const names = only.length ? only : Object.keys(SCENARIOS);
  let bad = 0;
  for (const n of names) {
    const fn = SCENARIOS[n];
    if (!fn) { console.log('unknown scenario', n); bad++; continue; }
    let oracle, ours, err = null;
    try { oracle = await fn(ORACLE); }
    catch (e) { err = `oracle: ${e.message}`; }
    if (!err) {
      try { ours = await fn(OURS); }
      catch (e) { err = `ours: ${e.message}`; }
    }
    if (err) {
      bad++;
      console.log(` FAIL ${n}: ${err}`);
      continue;
    }
    const same = rowEqual(n, oracle, ours);
    if (!same) bad++;
    console.log(` ${same ? ' OK ' : 'DIFF'} ${n}`);
    console.log(`   oracle ${JSON.stringify(oracle)}`);
    console.log(`   ours   ${JSON.stringify(ours)}`);
  }
  console.log(`\n${names.length - bad}/${names.length} scenarios identical`);
  const decode = H.decodeSummary();
  if (decode.count > 0) console.log('client decode errors:', JSON.stringify(decode));
  process.exit(bad === 0 && decode.count === 0 ? 0 : 1);
}

main().catch((e) => { console.error(e); process.exit(1); });
