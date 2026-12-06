// crafting_diff.js — crafting behaviour diff: beichenmc vs the vanilla oracle.
//
// Three scenarios, same scripted sequence on both servers; the oracle's row
// IS the expected value:
//   1. `grid2x2`: 30 oak logs → 2x2 grid → single take + shift-click-all.
//   2. `table_pickaxe`: crafting table, sticks + planks → wooden_pickaxe.
//   3. `table_close`: close-with-items-in-grid returns inputs, not result.
//
// Compares final inventories exactly (name x count per item) plus the
// shaped result item. Run with both servers up:
//   node crafting_diff.js
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25670:25770:smoke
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
let OURS = { host: '127.0.0.1', port: 25670, rconPort: 25770, rconPass: 'smoke' };
let BOTNAME = 'CraftD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else only.push(argv[i]);
}

const TABLE_POS = { x: 1, y: 201, z: 0 };

// Server-confirmed clicks. mineflayer's `clickWindow` resolves on the FIRST
// slot update of the frame, which for a two-slot change (grid stack + result)
// can be the grid half: the next click then acts on a stale result/cursor and
// the row changes shape between runs (observed on the ORACLE: `carriedAfterTake`
// 8 vs null on the same input). Clicking with `stateId: -1` makes the server
// take its full-resync branch (`ServerGamePacketListenerImpl`)
// and broadcast the whole window, so every click ends with a fresh mirror.
function rawClick(bot, slot, mouseButton, mode) {
  const win = bot.currentWindow || bot.inventory;
  const synced = new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      bot.removeListener(`setWindowItems:${win.id}`, onSynced);
      reject(new Error(`no window resync after click slot=${slot}`));
    }, 5000);
    function onSynced() { clearTimeout(timer); resolve(); }
    bot.once(`setWindowItems:${win.id}`, onSynced);
  });
  bot._client.write('window_click', {
    windowId: win.id, stateId: -1, slot, mouseButton, mode, changedSlots: [], cursorItem: null,
  });
  return synced;
}

async function click(bot, slot, mouseButton, mode) {
  await rawClick(bot, slot, mouseButton, mode);
  await H.sleep(60);
}

// Final inventory fingerprint: sorted name x count over non-empty stacks.
function invRow(bot) {
  const rows = [];
  for (const it of bot.inventory.items()) rows.push(`${it.name}x${it.count}`);
  rows.sort();
  return rows.join(',');
}

function invCounts(bot) {
  const m = {};
  for (const it of bot.inventory.items()) m[it.name] = (m[it.name] || 0) + it.count;
  return m;
}

async function prep(ep, name) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  await rc.cmd(`tp ${name} 0.5 201 0.5`);
  await H.waitFor(
    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,
    { label: 'tp landed' }
  );
  await H.setupPlatform(rc, [name]);
  await rc.cmds([
    `setblock ${TABLE_POS.x} ${TABLE_POS.y} ${TABLE_POS.z} minecraft:air`,
    `setblock ${TABLE_POS.x} ${TABLE_POS.y} ${TABLE_POS.z} minecraft:crafting_table`,
    `gamemode survival ${name}`,
  ]);
  await H.waitFor(
    () => (bot.blockAt(new H.Vec3(TABLE_POS.x, TABLE_POS.y, TABLE_POS.z)) || {}).name === 'crafting_table',
    { label: 'table placed' }
  );
  await rc.cmd(`clear ${name}`);
  // Earlier diff bots (anvil_diff's disconnect drops its inputs, as vanilla does) can leave item
  // entities on the shared platform; the bot would pick them up mid-scenario on one server only.
  // `spawn_diff`/`place_diff` add more, and the oracle is shared with other agents, so one kill is
  // not enough: kill until the server has nothing left to pick up.
  for (let i = 0; i < 3; i++) {
    const out = String(await rc.cmd('kill @e[type=item]'));
    if (/No entity/i.test(out)) break;
    await H.sleep(250);
  }
  await H.sleep(400);
  return { rc, bot };
}

// 2x2 logs → planks: single take, then shift-click the refilled result.
async function scenGrid2x2(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await rc.cmd(`give ${name} minecraft:oak_log 30`);
    await H.waitFor(() => bot.inventory.items().length >= 1, { label: 'logs land' });
    await H.sleep(400);
    const log = bot.inventory.items().find((i) => i.name === 'oak_log');
    // 2x2 grid slot 1 of the player inventory window (slots 0..4 = craft).
    await click(bot, log.slot, 0, 0); // pick up
    await click(bot, 1, 0, 0); // place whole stack into grid 1
    await H.sleep(400);
    const resultBefore = bot.inventory.slots[0]
      ? `${bot.inventory.slots[0].name}x${bot.inventory.slots[0].count}` : null;
    await click(bot, 0, 0, 0); // single take
    await H.sleep(400);
    const carriedAfterTake = bot.heldItem ? `${bot.heldItem.name}x${bot.heldItem.count}` : null;
    // Put the taken planks away, then shift-click the refilled result.
    await click(bot, 0, 0, 0); // place carried back (no-op on result) or pick refill
    await H.sleep(300);
    // Ensure cursor empty: toss remainder into an empty main slot if needed.
    if (bot.heldItem) {
      const empty = bot.inventory.firstEmptyInventorySlot();
      if (empty !== null) {
        await click(bot, empty, 0, 0);
        await H.sleep(300);
      }
    }
    await click(bot, 0, 0, 1); // shift-click result: craft-all loop
    await H.sleep(800);
    // A drop that lands during the shift-click loop shows up as one extra
    // stack (the pickup resync), on one server only. The flow asserts a CLEAN
    // platform instead: kill leftovers and require the log count to be spent.
    await rc.cmd('kill @e[type=item]').catch(() => {});
    await H.sleep(300);
    return { resultBefore, carriedAfterTake, inv: invRow(bot), counts: invCounts(bot) };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}
// Crafting table: sticks + planks → wooden_pickaxe shaped recipe.
// Setup moves use `transfer` (whole-stack, robust on both servers); only
// the 3-way split of the plank stack uses single-place right-clicks, which
// is the only click pattern that needs cursor tracking.
async function scenTablePickaxe(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await rc.cmd(`give ${name} minecraft:oak_planks 3`);
    await rc.cmd(`give ${name} minecraft:stick 2`);
    await H.waitFor(() => bot.inventory.items().length >= 2, { label: 'mats land' });
    await H.sleep(400);
    const table = bot.blockAt(new H.Vec3(TABLE_POS.x, TABLE_POS.y, TABLE_POS.z));
    const win = await bot.openBlock(table);
    async function putStack(itemName, dest, count) {
      const it = bot.inventory.items().find((i) => i.name === itemName);
      if (!it) throw new Error(`no ${itemName} in inventory`);
      await bot.transfer({
        window: win, itemType: it.type, metadata: null, count, nbt: null,
        sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd,
        destStart: dest, destEnd: dest + 1,
      });
      await H.sleep(300);
    }
    await putStack('oak_planks', 1, 3); // whole stack into grid 1
    await click(bot, 1, 0, 0); // pick the 3 back up (cursor-tracked)
    await H.sleep(300);
    await click(bot, 1, 1, 0); // place 1 (cursor shrinks 3→2)
    await H.sleep(300);
    await click(bot, 2, 1, 0); // place 1 (2→1)
    await H.sleep(300);
    await click(bot, 3, 1, 0); // place 1 (1→0, cursor clears)
    await H.sleep(300);
    await putStack('stick', 5, 1);
    await putStack('stick', 8, 1);
    await H.sleep(500);
    const result = win.slots[0] ? `${win.slots[0].name}x${win.slots[0].count}` : null;
    if (win.slots[0]) {
      await click(bot, 0, 0, 0);
      await H.sleep(400);
    }
    const carried = win.selectedItem
      ? `${win.selectedItem.name}x${win.selectedItem.count}` : null;
    // The crafted pickaxe sits on the CURSOR, not in the player inventory —
    // closing keeps the cursor stack on vanilla (only container-0 close
    // drops it). Compare cursor + grid leftovers, not the inventory.
    const gridLeft = [1, 2, 3, 5, 8].map((s) => (win.slots[s] ? `${win.slots[s].name}x${win.slots[s].count}` : '-')).join(',');
    try { win.close(); } catch (_) {}
    await H.sleep(300);
    return { result, carried, gridLeft };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

// Close-with-items-in-grid: inputs return, virtual result must not dupe.
async function scenTableClose(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await rc.cmd(`give ${name} minecraft:oak_planks 5`);
    await H.waitFor(() => bot.inventory.items().length >= 1, { label: 'planks land' });
    await H.sleep(400);
    const table = bot.blockAt(new H.Vec3(TABLE_POS.x, TABLE_POS.y, TABLE_POS.z));
    const win = await bot.openBlock(table);
    const planks = bot.inventory.items().find((i) => i.name === 'oak_planks');
    await bot.transfer({
      window: win, itemType: planks.type, metadata: null, count: 5, nbt: null,
      sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd, destStart: 1, destEnd: 2,
    });
    await H.sleep(400);
    const resultBefore = win.slots[0] ? `${win.slots[0].name}x${win.slots[0].count}` : null;
    try { win.close(); } catch (_) {}
    await H.sleep(500);
    return { resultBefore, inv: invRow(bot), counts: invCounts(bot) };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

const SCENARIOS = { grid2x2: scenGrid2x2, table_pickaxe: scenTablePickaxe, table_close: scenTableClose };

function rowEqual(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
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
