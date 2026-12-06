// brewing_diff.js — brewing-stand behaviour diff: beichenmc vs the vanilla oracle.
//
// The same scripted chain runs on both servers and the oracle's row IS the
// expected value:
//   3 filled water bottles → awkward (nether wart) → strength (blaze powder)
//   → strength II (glowstone dust) → splash (gunpowder).
// A second scenario checks close-return: items stay in the stand, not the
// player inventory.
//
// Compared per row: the resulting potion ItemStack bytes (OPTIONAL_STREAM_CODEC
// payload — count | item id | DataComponentPatch, tapped before nmp's
// deserializer like give_diff.js), the brew duration in ticks (±1), and the
// fuel counter.
//
// The bottles are `/give`n WITH `potion_contents={potion:"minecraft:water"}`:
// `Items.POTION`'s default component is `PotionContents.EMPTY` (Items),
// so a bare `give potion` is not brewable on either server.
//
//   node brewing_diff.js [scenarios...]
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25640:25740:smoke   (slot 4)
// Exit 0 = identical rows on both servers, 1 = any diff/error.
// The 26.3 bot stack by default. The 26.1 stack cannot join a 26.3 server, and
// the window frames are decoded by the stack's own item codec, so the 26.3
// data component ids below must match that stack. `lib/harness` reads the env
// once at load, so this runs before the require.
if (!process.env.BEICHEN_BOT_PROTOCOL) process.env.BEICHEN_BOT_PROTOCOL = '26.3';
const H = require('./lib/harness');

const argv = process.argv.slice(2);
function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25640, rconPort: 25740, rconPass: 'smoke' };
let BOTNAME = 'BrewD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else only.push(argv[i]);
}

// Private pad at x/z 199..202 — the oracle is SHARED with the other diff
// scripts, and every one of them calls `setupPlatform`, which re-fills the
// whole -15..15 platform (`fill -15 201 -15 15 215 15 air`). A stand on that
// platform is deleted mid-brew (or replaced by another script's anvil at
// (1,201,0)), so this scenario builds its own 4x4 pad far outside every
// other script's area. A 400-tick brew must survive ~20 s undisturbed.
const PAD = { x0: 199, y0: 99, z0: 199, x1: 202, y1: 110, z1: 202 };
const STAND_POS = { x: 201, y: 100, z: 200 };
const STAND_STAND = { x: 200.5, y: 100, z: 200.5 };

/// Retry a block command until the server has the target chunk resident
/// (`/tp` queues the chunk load; an immediate `fill` answers "That position is
/// not loaded").
async function retryUntilLoaded(rc, cmd) {
  for (let i = 0; i < 60; i++) {
    const out = await rc.cmd(cmd);
    if (!/not loaded/i.test(String(out))) return out;
    await H.sleep(250);
  }
  throw new Error(`chunk never loaded for: ${cmd}`);
}

async function buildPad(rc, name) {
  // The teleport both moves the bot and requests the chunk — then the pad
  // has to exist before the bot is put back on top of it.
  await rc.cmd(`tp ${name} ${STAND_STAND.x} ${STAND_STAND.y} ${STAND_STAND.z}`);
  await retryUntilLoaded(
    rc,
    `fill ${PAD.x0} ${PAD.y0} ${PAD.z0} ${PAD.x1} ${PAD.y0} ${PAD.z1} minecraft:bedrock`
  );
  await retryUntilLoaded(
    rc,
    `fill ${PAD.x0} ${PAD.y0 + 1} ${PAD.z0} ${PAD.x1} ${PAD.y1} ${PAD.z1} minecraft:air`
  );
  await retryUntilLoaded(rc, `setblock ${STAND_POS.x} ${STAND_POS.y} ${STAND_POS.z} minecraft:brewing_stand`);
  await rc.cmd(`tp ${name} ${STAND_STAND.x} ${STAND_STAND.y} ${STAND_STAND.z}`);
}
// `/give`-able filled water bottle (BottleItem / PotionContents.createItemStack).
const WATER_BOTTLE = 'minecraft:potion[potion_contents={potion:"minecraft:water"}]';
// Stand menu slots: 0-2 bottles, 3 ingredient, 4 fuel (BrewingStandMenu).
const [SLOT_BOTTLE0, SLOT_INGREDIENT, SLOT_FUEL] = [0, 3, 4];

// --- wire readers (same rules as give_diff.js) -----------------------------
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

// `potion_contents` is `data_component_type` protocol id 53 on 26.3
// (`crates/data/assets/registries.json`; 26.3 `DataComponents` registers it
// fifth after `MAP_DECORATIONS` 49). Id 51 is 26.1's and made every bottle frame
// fail to parse. `PotionContents.STREAM_CODEC`: optional potion holder, optional
// custom_color (i32), list(custom_effects), optional custom_name.
function skipComponentValue(id, buf, pos) {
  if (id !== 53) throw new Error(`no skip rule for component id ${id}`);
  const hasPotion = buf[pos];
  pos += 1;
  if (hasPotion) pos = skipVarInt(buf, pos); // holderRegistry: plain entry id
  const hasColor = buf[pos];
  pos += 1;
  if (hasColor) pos += 4;
  const effects = readVarInt(buf, pos);
  pos = effects.next;
  if (effects.value !== 0) throw new Error(`unexpected ${effects.value} custom effects`);
  const hasName = buf[pos];
  pos += 1;
  if (hasName) {
    const n = readVarInt(buf, pos);
    pos = n.next + n.value;
  }
  return pos;
}
function skipPatch(buf, pos) {
  // DataComponentPatch: added-count, removed-count, (id, value)*, removed ids*.
  const added = readVarInt(buf, pos);
  const removed = readVarInt(buf, added.next);
  let p = removed.next;
  for (let i = 0; i < added.value; i++) {
    const id = readVarInt(buf, p);
    p = skipComponentValue(id.value, buf, id.next);
  }
  for (let i = 0; i < removed.value; i++) p = skipVarInt(buf, p);
  return p;
}
// One optional ItemStack: `{ empty, next, bytes }`.
function readItem(buf, pos) {
  const start = pos;
  const count = readVarInt(buf, pos);
  if (count.value === 0) return { empty: true, next: count.next };
  let p = skipVarInt(buf, count.next); // item id
  p = skipPatch(buf, p);
  return { empty: false, next: p, bytes: buf.slice(start, p) };
}

// ItemStack payloads of slots 0..2 from a `window_items` frame, and the slot
// carried by a `set_slot` frame. `payload` includes the leading packet-id
// varint (nmp `client.on('packet')` buffer).
function frameSlots(name, payload) {
  let pos = readVarInt(payload, 0).next; // packet id
  const container = readVarInt(payload, pos);
  pos = container.next;
  pos = readVarInt(payload, pos).next; // state id
  const out = { containerId: container.value, slots: {} };
  if (name === 'set_slot') {
    const slot = readShort(payload, pos);
    const item = readItem(payload, slot.next);
    if (!item.empty) out.slots[slot.value] = item.bytes.toString('hex');
    pos = item.next;
  } else if (name === 'window_items') {
    const n = readVarInt(payload, pos);
    pos = n.next;
    for (let i = 0; i < n.value; i++) {
      const item = readItem(payload, pos);
      pos = item.next;
      if (!item.empty) out.slots[i] = item.bytes.toString('hex');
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
// Brew watch
// ---------------------------------------------------------------------------

function attachBrewWatch(bot) {
  const brew = { containerId: null, slots: {}, values: [], fuel: [], parseErrors: [] };
  const onPacket = (data, meta, buffer) => {
    const name = meta && meta.name;
    if (name !== 'window_items' && name !== 'set_slot') return;
    let f;
    try {
      f = frameSlots(name, buffer);
    } catch (e) {
      // A frame the codec cannot read is a tool gap, not an empty slot: keep it
      // so the wait reports it instead of timing out on a slot that never came.
      brew.parseErrors.push(`${name}: ${e.message}`);
      return;
    }
    // Only the open stand window counts — before it opens, container-0
    // (player inventory) frames would pollute slot 0.
    if (!f || brew.containerId == null || f.containerId !== brew.containerId) return;
    for (const [slot, hex] of Object.entries(f.slots)) brew.slots[slot] = hex;
  };
  // nmp exposes ContainerSetData as `craft_progress_bar` ({ windowId, property, value }).
  const onData = (p) => {
    const id = p.windowId ?? p.containerId;
    if (brew.containerId == null || id !== brew.containerId) return;
    if (p.property === 0) brew.values.push(p.value);
    if (p.property === 1) brew.fuel.push(p.value);
  };
  bot._client.on('packet', onPacket);
  bot._client.on('craft_progress_bar', onData);
  return brew;
}

// Brew length from the data-slot samples: the last 0 and the nearest 400
// before it. Samples are one per tick while brewing, so the gap is the
// decrement count (vanilla 400 → 0).
function brewDuration(values) {
  let end = -1;
  for (let i = values.length - 1; i >= 0; i--) {
    if (values[i] === 0) { end = i; break; }
  }
  if (end < 0) return null;
  let start = -1;
  for (let i = end; i >= 0; i--) {
    if (values[i] >= 399) { start = i; break; }
  }
  return start < 0 ? null : end - start;
}

// ---------------------------------------------------------------------------
// Scenario helpers
// ---------------------------------------------------------------------------

async function prep(ep, name) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  // Gamerules only — NOT `setupPlatform`: its `fill` would wipe the shared
  // platform other scripts are using (and ours would be wiped by theirs).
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
    () => (bot.blockAt(new H.Vec3(STAND_POS.x, STAND_POS.y, STAND_POS.z)) || {}).name === 'brewing_stand',
    { label: 'stand placed', timeout: 20000 }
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

async function openStand(bot, rc) {
  const pos = new H.Vec3(STAND_POS.x, STAND_POS.y, STAND_POS.z);
  // Re-assert the block: the oracle is shared, and a foreign agent's
  // setblock at our spot would silently open the WRONG container.
  if ((bot.blockAt(pos) || {}).name !== 'brewing_stand') {
    await rc.cmd(`setblock ${STAND_POS.x} ${STAND_POS.y} ${STAND_POS.z} minecraft:brewing_stand`);
    await H.sleep(600);
  }
  const stand = bot.blockAt(pos);
  if (!stand || stand.name !== 'brewing_stand') {
    throw new Error(`stand missing at ${STAND_POS.x},${STAND_POS.y},${STAND_POS.z} (got ${stand && stand.name})`);
  }
  const win = await bot.openBlock(stand);
  if (win.type !== 'minecraft:brewing_stand') {
    throw new Error(`opened ${win.type}, not a brewing stand`);
  }
  await H.sleep(400);
  return win;
}

async function waitBrew(bot, brew, prevBytes) {
  // 400 ticks = 20 s of game time; the shared oracle can be loaded by other
  // agents' diff runs, so allow a generous wall-clock window.
  const deadline = Date.now() + 120000;
  while (Date.now() < deadline) {
    if (bot._client && bot._client.ended) {
      throw new Error('bot disconnected mid-brew');
    }
    const duration = brewDuration(brew.values);
    const changed = brew.slots[SLOT_BOTTLE0] && brew.slots[SLOT_BOTTLE0] !== prevBytes;
    if (duration != null && duration >= 350 && changed) {
      await H.sleep(150); // let the final slot update land
      return duration;
    }
    await H.sleep(50);
  }
  throw new Error(
    `brew did not finish (values n=${brew.values.length} head=${brew.values.slice(0, 6)} ` +
    `tail=${brew.values.slice(-4)} slot0=${brew.slots[SLOT_BOTTLE0]} prev=${prevBytes} ` +
    `parseErrors=${brew.parseErrors.length} ${brew.parseErrors.slice(0, 2).join(' | ')})`
  );
}

// One brew step: insert `ingredient` into `destSlot`, wait for the timer to
// run 400 → 0, then read back duration / fuel / bottle bytes.
async function oneBrew(bot, win, brew, ingredient, destSlot) {
  const prev = brew.slots[SLOT_BOTTLE0];
  brew.values.length = 0;
  brew.fuel.length = 0;
  await put(bot, win, ingredient, destSlot, 1);
  const duration = await waitBrew(bot, brew, prev);
  return {
    duration,
    fuel: brew.fuel.length ? brew.fuel[brew.fuel.length - 1] : null,
    bottles: [0, 1, 2].map((s) => brew.slots[s] ?? null),
  };
}

async function scenChain(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  const brew = attachBrewWatch(bot);
  try {
    await rc.cmd(`give ${name} ${WATER_BOTTLE} 3`);
    await rc.cmd(`give ${name} minecraft:nether_wart 1`);
    await rc.cmd(`give ${name} minecraft:blaze_powder 2`); // 1 fuel + 1 ingredient
    await rc.cmd(`give ${name} minecraft:glowstone_dust 1`);
    await rc.cmd(`give ${name} minecraft:gunpowder 1`);
    await H.waitFor(() => bot.inventory.items().length >= 5, { label: 'materials land' });
    await H.sleep(400);
    const win = await openStand(bot, rc);
    brew.containerId = win.id;
    // One bottle per slot — mineflayer's `transfer` count path is unreliable
    // for max-stack-1 items across a slot range.
    for (const s of [SLOT_BOTTLE0, SLOT_BOTTLE0 + 1, SLOT_BOTTLE0 + 2]) {
      await put(bot, win, 'potion', s, 1);
    }
    await put(bot, win, 'blaze_powder', SLOT_FUEL, 1);
    const steps = [
      await oneBrew(bot, win, brew, 'nether_wart', SLOT_INGREDIENT),
      await oneBrew(bot, win, brew, 'blaze_powder', SLOT_INGREDIENT),
      await oneBrew(bot, win, brew, 'glowstone_dust', SLOT_INGREDIENT),
      await oneBrew(bot, win, brew, 'gunpowder', SLOT_INGREDIENT),
    ];
    try { win.close(); } catch (_) {}
    return {
      potions: steps.map((s) => s.bottles),
      durations: steps.map((s) => s.duration),
      fuel: steps[steps.length - 1].fuel,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

async function scenCloseKeeps(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await rc.cmd(`give ${name} ${WATER_BOTTLE} 1`);
    await rc.cmd(`give ${name} minecraft:nether_wart 1`);
    await H.waitFor(() => bot.inventory.items().length >= 2, { label: 'materials land' });
    await H.sleep(400);
    const win = await openStand(bot, rc);
    await put(bot, win, 'potion', SLOT_BOTTLE0, 1);
    await put(bot, win, 'nether_wart', SLOT_INGREDIENT, 1);
    try { win.close(); } catch (_) {}
    await H.sleep(500);
    const inv = bot.inventory.items().map((i) => i.name).sort();
    const win2 = await openStand(bot, rc);
    await H.sleep(400);
    const row = {
      inv,
      slot0: win2.slots[SLOT_BOTTLE0] ? win2.slots[SLOT_BOTTLE0].name : null,
      slot3: win2.slots[SLOT_INGREDIENT] ? win2.slots[SLOT_INGREDIENT].name : null,
    };
    try { win2.close(); } catch (_) {}
    return row;
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

const SCENARIOS = { brew_chain: scenChain, close_keeps: scenCloseKeeps };

function durationsClose(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  return a.every((d, i) => d != null && b[i] != null && Math.abs(d - b[i]) <= 1);
}

function rowEqual(n, oracle, ours) {
  if (n === 'brew_chain') {
    return JSON.stringify(oracle.potions) === JSON.stringify(ours.potions)
      && oracle.fuel === ours.fuel
      && durationsClose(oracle.durations, ours.durations);
  }
  return JSON.stringify(oracle) === JSON.stringify(ours);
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
