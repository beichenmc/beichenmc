// containers_diff.js — shulker-box and ender-chest behaviour vs the vanilla oracle.
//
//   1. `shulker_roundtrip`: a shulker box given WITH contents
//      (`container=[…]` component) is placed, opened (contents read), broken
//      (the dropped item must carry the contents back — the loot table's
//      `copy_components`), picked up and placed again (contents still there).
//      Compared: the menu slots at the end of the first open, the picked-up
//      item's raw ItemStack bytes (byte-identical item), and the second
//      open's slots.
//   2. `ender_relog`: items put into an ender chest, the bot quits and
//      rejoins with the same name, the ender chest is re-opened and its
//      contents read (`PlayerDataStorage` `<world>/players/data/<uuid>.dat`).
//
//   node containers_diff.js [scenarios...]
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
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25640, rconPort: 25740, rconPass: 'smoke' };
let BOTNAME = 'ContD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else only.push(argv[i]);
}

// Private pad at x/z 399..402 (every diff script owns its own area).
const PAD = { x0: 399, y0: 99, z0: 399, x1: 402, y1: 110, z1: 402 };
const SHULKER_FLOOR = { x: 400, y: 99, z: 400 }; // shulker placed at y=100
const CHEST_FLOOR = { x: 402, y: 99, z: 402 }; // ender chest placed at y=100

async function retryUntilLoaded(rc, cmd) {
  for (let i = 0; i < 60; i++) {
    const out = await rc.cmd(cmd);
    if (!/not loaded/i.test(String(out))) return out;
    await H.sleep(250);
  }
  throw new Error(`chunk never loaded for: ${cmd}`);
}

async function buildPad(rc, name, stand) {
  await rc.cmd(`tp ${name} ${stand.x} 100 ${stand.z}`);
  await retryUntilLoaded(rc, `fill ${PAD.x0} ${PAD.y0} ${PAD.z0} ${PAD.x1} ${PAD.y0} ${PAD.z1} minecraft:bedrock`);
  await retryUntilLoaded(rc, `fill ${PAD.x0} ${PAD.y0 + 1} ${PAD.z0} ${PAD.x1} ${PAD.y1} ${PAD.z1} minecraft:air`);
  await rc.cmd(`tp ${name} ${stand.x} 100 ${stand.z}`);
}

// --- wire reader: optional ItemStack payload bytes -------------------------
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
const skipVarInt = (buf, pos) => readVarInt(buf, pos).next;

// `container` is `data_component_type` id 75 in this build; its value is
// `ByteBufCodecs.optional(ItemStackTemplate.STREAM_CODEC).apply(list(256))`.
// Patch values are self-delimiting (no length prefix), so every component we
// can meet must be skipped structurally; anything unknown throws so a silent
// desync is impossible.
let CONTAINER_ID = null;

function skipItemTemplate(buf, pos) {
  pos = skipVarInt(buf, pos); // item id
  pos = skipVarInt(buf, pos); // count
  return skipPatch(buf, pos); // DataComponentPatch
}

function skipComponentValue(id, buf, pos) {
  if (CONTAINER_ID != null && id === CONTAINER_ID) {
    const n = readVarInt(buf, pos);
    let p = n.next;
    for (let i = 0; i < n.value; i++) {
      const has = buf[p];
      p += 1;
      if (has) p = skipItemTemplate(buf, p);
    }
    return p;
  }
  throw new Error(`no skip rule for component id ${id}`);
}

function skipPatch(buf, pos) {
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

function readItem(buf, pos) {
  const start = pos;
  const count = readVarInt(buf, pos);
  if (count.value === 0) return { empty: true, next: count.next };
  let p = skipVarInt(buf, count.next);
  p = skipPatch(buf, p);
  return { empty: false, count: count.value, next: p, bytes: buf.slice(start, p) };
}

function frameSlots(name, payload) {
  let pos = readVarInt(payload, 0).next;
  const container = readVarInt(payload, pos);
  pos = container.next;
  pos = readVarInt(payload, pos).next;
  const out = { containerId: container.value, slots: {} };
  if (name === 'set_slot') {
    const slot = { value: payload.readInt16BE(pos), next: pos + 2 };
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
    pos = readItem(payload, pos).next;
  } else {
    return null;
  }
  if (pos !== payload.length) {
    throw new Error(`${name} parse left ${payload.length - pos} of ${payload.length} bytes unread`);
  }
  return out;
}

/// Record the latest wire bytes per slot of one window.
function attachSlotWatch(bot, containerId) {
  const w = { containerId, slots: {} };
  bot._client.on('packet', (data, meta, buffer) => {
    const name = meta && meta.name;
    if (name !== 'window_items' && name !== 'set_slot') return;
    try {
      const f = frameSlots(name, buffer);
      if (!f || f.containerId !== w.containerId) return;
      for (const [slot, v] of Object.entries(f.slots)) w.slots[slot] = v;

    } catch (_) { /* unrelated resync frame */ }
  });
  return w;
}

async function prep(ep, name, stand) {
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
  await buildPad(rc, name, stand);
  await H.sleep(600);
  return { rc, bot };
}

async function giveEquip(bot, rc, name, itemSpec, bare) {
  await rc.cmd(`give ${name} ${itemSpec} 1`);
  await H.waitFor(
    () => bot.inventory.items().some((i) => (bare ? i.name === bare : i.name.startsWith('shulker_box') || i.name.includes('shulker'))),
    { label: `give ${itemSpec}`, timeout: 10000 }
  );
  const it = bot.inventory.items().find((i) => (bare ? i.name === bare : i.name.includes('shulker')));
  await bot.equip(it, 'hand');
  await H.sleep(150);
}

async function placeOn(bot, floor) {
  const ref = bot.blockAt(new H.Vec3(floor.x, floor.y, floor.z));
  if (!ref) throw new Error(`no block at ${floor.x},${floor.y},${floor.z}`);
  await bot.placeBlock(ref, new H.Vec3(0, 1, 0));
  await H.sleep(300);
}

async function openAt(bot, x, y, z, label) {
  const blk = bot.blockAt(new H.Vec3(x, y, z));
  if (!blk) throw new Error(`no block at ${x},${y},${z} for ${label}`);
  const win = await bot.openBlock(blk);
  await H.sleep(400);
  return win;
}

function slotName(win, slot) {
  const s = win.slots[slot];
  return s ? { name: s.name, count: s.count } : null;
}

async function scenShulker(ep) {
  const name = BOTNAME;
  // Stand 2.5 blocks off the shulker column — the placement target cell must
  // not contain the player.
  const { rc, bot } = await prep(ep, name, { x: PAD.x1 + 0.5, z: PAD.z1 + 0.5 });
  const invWatch = attachSlotWatch(bot, 0);
  try {
    await giveEquip(
      bot, rc, name,
      'minecraft:shulker_box[container=[{slot:0b,item:{id:"minecraft:diamond",count:3}},{slot:5b,item:{id:"minecraft:gold_ingot",count:7}}]]'
    );
    await placeOn(bot, SHULKER_FLOOR);
    const pos = new H.Vec3(SHULKER_FLOOR.x, SHULKER_FLOOR.y + 1, SHULKER_FLOOR.z);
    const win = await openAt(bot, pos.x, pos.y, pos.z, 'shulker');
    const first = { s0: slotName(win, 0), s5: slotName(win, 5), s1: slotName(win, 1) };
    try { win.close(); } catch (_) {}
    await H.sleep(300);
    // Break it: the dropped item must carry the contents back.
    const blk = bot.blockAt(pos);
    await bot.dig(blk);
    // Walk onto the drop so the item is picked up (item pickup radius is 1
    // block; the bot stood 2.5 off to place).
    invWatch.slots = {};
    await rc.cmd(`tp ${name} ${SHULKER_FLOOR.x + 0.5} 100 ${SHULKER_FLOOR.z + 0.5}`);
    await H.waitFor(
      () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(SHULKER_FLOOR.x + 0.5, 100, SHULKER_FLOOR.z + 0.5)) < 1.0,
      { label: 'tp onto drop', timeout: 10000 }
    );
    const deadline = Date.now() + 15000;
    let picked = null;
    while (Date.now() < deadline) {
      picked = Object.values(invWatch.slots).find((s) => s.hex && s.hex.length > 0) || null;
      if (picked) break;
      await H.sleep(200);
    }
    if (!picked) throw new Error('shulker item never landed in the inventory frames');
    // Re-place the picked-up box and re-open: contents must still be there.
    // Step back off the target cell first (placement into the player's own
    // cell is refused).
    await rc.cmd(`tp ${name} ${PAD.x1 + 0.5} 100 ${PAD.z1 + 0.5}`);
    await H.sleep(600);
    // Equip from mineflayer's own inventory model, which can trail the raw frame watch above under
    // load (gate uhc1109b: twice `equip(undefined)` on the oracle; a quiet rerun passed with the box
    // in slot 36). Wait for the model like `giveEquip` does, and name what it holds on a timeout.
    const shulkerItem = () => bot.inventory.items().find((i) => i.name.includes('shulker'));
    try {
      await H.waitFor(() => !!shulkerItem(), { label: 'picked-up shulker in the inventory model', timeout: 10000 });
    } catch (_) {
      const held = bot.inventory.items().map((i) => `${i.slot}:${i.name}`).join(',') || 'nothing';
      throw new Error(`picked-up shulker (raw frame ${picked.hex.length / 2} B) never reached the inventory model; it holds ${held}`);
    }
    await bot.equip(shulkerItem(), 'hand');
    await H.sleep(150);
    await placeOn(bot, SHULKER_FLOOR);
    const win2 = await openAt(bot, pos.x, pos.y, pos.z, 'shulker2');
    const second = { s0: slotName(win2, 0), s5: slotName(win2, 5) };
    try { win2.close(); } catch (_) {}
    return { first, picked_hex: picked.hex, second };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

async function scenEnderRelog(ep) {
  const name = BOTNAME;
  let { rc, bot } = await prep(ep, name, { x: SHULKER_FLOOR.x + 0.5, z: SHULKER_FLOOR.z + 0.5 });
  try {
    // The ender chest is per-player persistent data, so earlier runs leave
    // stacks behind: empty all 27 slots first so both servers start equal.
    for (let s = 0; s < 27; s++) {
      await rc.cmd(`item replace entity ${name} enderchest.${s} with minecraft:air`);
    }
    await giveEquip(bot, rc, name, 'minecraft:ender_chest', 'ender_chest');
    await placeOn(bot, CHEST_FLOOR);
    const pos = new H.Vec3(CHEST_FLOOR.x, CHEST_FLOOR.y + 1, CHEST_FLOOR.z);
    // Give the cargo BEFORE opening: while a container window is open the
    // server's inventory updates land in the window's inventory region, not
    // container 0, so `bot.inventory.items()` would stay stale.
    await rc.cmd(`give ${name} minecraft:diamond 3`);
    await rc.cmd(`give ${name} minecraft:gold_ingot 7`);
    await H.waitFor(() => bot.inventory.items().length >= 2, { label: 'ender materials' });
    await H.sleep(300);
    // Put two stacks in (slots 3 and 10), then close.
    let win = await openAt(bot, pos.x, pos.y, pos.z, 'ender chest');
    for (const [itemName, dest] of [['diamond', 3], ['gold_ingot', 10]]) {
      const it = bot.inventory.items().find((i) => i.name === itemName);
      await bot.transfer({
        window: win, itemType: it.type, metadata: null, count: it.count, nbt: null,
        sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd,
        destStart: dest, destEnd: dest + 1,
      });
      await H.sleep(250);
    }
    const before = { s3: slotName(win, 3), s10: slotName(win, 10) };
    try { win.close(); } catch (_) {}
    await H.sleep(300);
    // Relog with the same name (same offline uuid).
    try { bot.quit(); } catch (_) {}
    await H.sleep(1500);
    bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
    await H.sleep(1500);
    await rc.cmd(`tp ${name} ${SHULKER_FLOOR.x + 0.5} 100 ${SHULKER_FLOOR.z + 0.5}`);
    await H.sleep(800);
    win = await openAt(bot, pos.x, pos.y, pos.z, 'ender chest after relog');
    const after = { s3: slotName(win, 3), s10: slotName(win, 10) };
    try { win.close(); } catch (_) {}
    return { before, after };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

const SCENARIOS = { shulker_roundtrip: scenShulker, ender_relog: scenEnderRelog };

function rowEqual(oracle, ours) {
  return JSON.stringify(oracle) === JSON.stringify(ours);
}

async function main() {
  // `container` component id from the data component registry (for the wire
  // skipper); H.dataComponentId looks it up in crates/data/assets/registries.json.
  CONTAINER_ID = H.dataComponentId ? H.dataComponentId('minecraft:container') : null;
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
    const same = rowEqual(oracle, ours);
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
