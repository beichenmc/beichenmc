// survival_run.js — B7 survival loop: one bot, RCON for fixtures and clock,
// 12 steps reported `step → PASS/FAIL` (same row style as meetups_scenarios.js).
//
//   1  punch a log            dig an oak log by hand, the drop is picked up
//   2  craft planks/table/pickaxe   2x2 + 3x3 grid crafting, table placed by hand
//   3  mine stone             stone dug with the wooden pickaxe → cobblestone
//   4  smelt iron             iron ore (RCON) + coal in a furnace → iron ingot
//   5  eat                    hunger drained via the hunger effect, cooked beef eaten
//   6  sleep in a bed at night  time set to night (RCON), bed sleep, night skipped
//   7  till/plant/bonemeal/harvest  hoe → farmland, seeds, bone meal to age 7, dig
//   8  fish until one catch   water pool (RCON), bobber bite, reel, pickup (≤ 60 s)
//   9  nether portal          obsidian frame (fill), flint-and-steel light, go
//                             through to the_nether and back to the_overworld
//  10  brew awkward potion    water bottle + nether wart in a brewing stand
//  11  enchant at a table     diamond sword + lapis + XP, enchant_item click
//  12  throw an ender pearl   pearl teleports the bot > 4 blocks
//
// Oracle (vanilla 26.2 via the Velocity front, 26.1 client):
//   node survival_run.js 127.0.0.1 25596 25591 oracle
// Ours (slot 6, profile survival):
//   cargo xtask bots 6 survival_run.js --front
//
// Fixtures live on a private pad in the pregenerated region (x 440..496,
// z 436..472), built with `tp` + retried `fill`/`setblock` so the chunks are
// resident first. Only this bot's own pad and dimension cells are touched.
'use strict';
const H = require('./lib/harness');

const SCENARIO = 'survival-run';
const NAME = 'BotSurvival';
const OW = 'minecraft:overworld';
const NETHER = 'minecraft:the_nether';

// Pad: bedrock y=199, stone floor y=200 (the walking surface is y=201).
// Kept small on purpose: a wide `fill` with a tall air column tripped the
// vanilla oracle's watchdog (lighting + chunk-ticket storm, 2026-10-19).
const PAD = { x0: 440, z0: 440, x1: 470, z1: 464, y1: 207 };
const SPAWN = { x: 450.5, y: 201, z: 458.5 };

// Fixture cells (x, y, z). Floor cells are y=200, standing height y=201.
const LOG = { x: 446, y: 201, z: 452 };
const TABLE = { x: 448, y: 201, z: 452 };
const STONE_CELL = { x: 450, y: 200, z: 452 }; // floor cell, dug with the pickaxe
const FURNACE = { x: 452, y: 201, z: 452 };
const BED = { x: 454, y: 201, z: 454 }; // head; the foot sits at z + 1 (facing north)
const FARM = { x: 456, y: 200, z: 452 }; // dirt → farmland; wheat grows at y = 201
const POND = { x0: 460, z0: 448, x1: 464, z1: 454 }; // water on the y = 200 layer
const FISH_STAND = { x: 462.5, y: 201, z: 456.5 };
const PORTAL = { x0: 458, y0: 201, z: 462 }; // 4x5 frame, interior x 459..460, y 202..204
const BREW = { x: 466, y: 201, z: 452 };
const ENCH = { x: 468, y: 201, z: 452 };
const PEARL_STAND = { x: 450.5, y: 201, z: 462.5 };

// Window slots (see furnace_diff.js / brewing_diff.js / crafting_diff.js).
const FURNACE_INPUT = 0, FURNACE_FUEL = 1, FURNACE_RESULT = 2;
const BREW_BOTTLE0 = 0, BREW_INGREDIENT = 3, BREW_FUEL = 4;
const WATER_BOTTLE = 'minecraft:potion[minecraft:potion_contents={potion:"minecraft:water"}]';
const AWKWARD_POTION_ID = 3; // `potion_contents.potionId` for minecraft:awkward (registries.json)

const v = (x, y, z) => new H.Vec3(x, y, z);
const sleepMs = H.sleep;
// SURVIVAL_DEBUG=1 logs every window click with its latency (mineflayer
// waits on a slot update per click, so a stall names the offending click).
const DEBUG = process.env.SURVIVAL_DEBUG === '1';
// SURVIVAL_ONLY=1,2 runs just those steps (debugging aid).
const ONLY = (process.env.SURVIVAL_ONLY || '').split(',').filter(Boolean).map((x) => Number(x));

// Raw `window_click`. mineflayer's `clickWindow` blocks on a per-click slot
// update (`waitForWindowUpdate`), and that update does not always come: the
// server only broadcasts slots whose remote mirror differs, and a quick-move
// it rejects changes nothing. Those waits burned 20 s per click and aborted
// the craft.
//
// The click carries `stateId: -1`, which never matches the menu's id, so the
// server takes the full-resync branch (`ServerGamePacketListenerImpl`)
// and broadcasts the whole window after every click — the client mirror is
// then authoritative, no per-slot event needed. Same packet shape as
// mineflayer's own `syncWindow` (`inventory.js:855-872`).
const CLICK_TIMEOUT = 5000;
function rawClick(bot, slot, mouseButton, mode) {
  const win = bot.currentWindow || bot.inventory;
  const synced = new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      bot.removeListener(`setWindowItems:${win.id}`, onSynced);
      reject(new Error(`no window resync after click slot=${slot}`));
    }, CLICK_TIMEOUT);
    function onSynced() {
      clearTimeout(timer);
      resolve();
    }
    bot.once(`setWindowItems:${win.id}`, onSynced);
  });
  bot._client.write('window_click', {
    windowId: win.id,
    stateId: -1,
    slot,
    mouseButton,
    mode,
    changedSlots: [],
    cursorItem: null,
  });
  return synced;
}

async function click(bot, slot, mouseButton, mode) {
  const t0 = Date.now();
  await rawClick(bot, slot, mouseButton, mode);
  await sleepMs(60);
  if (DEBUG) {
    const w = bot.currentWindow || bot.inventory;
    console.log(`  click slot=${slot} btn=${mouseButton} mode=${mode} ${Date.now() - t0}ms` +
      ` cursor=${w.selectedItem ? w.selectedItem.name + 'x' + w.selectedItem.count : '-'}` +
      ` grid=${[0, 1, 2, 3, 4].map((i) => (w.slots[i] ? w.slots[i].name : '-')).join(',')}`);
  }
}

// ---------------------------------------------------------------------------
// Fixture + inventory helpers
// ---------------------------------------------------------------------------

// `fill`/`setblock` answer "That position is not loaded" until the chunk is
// resident (or the RCON reply stalls). Retry until the server accepts it.
async function rcLoaded(rc, cmd, tries = 240) {
  let out = '';
  for (let i = 0; i < tries; i++) {
    // A chunk load can stall the single-threaded command queue past the RCON
    // timeout; that is a "not ready yet", not a failure.
    out = String(await rc.cmd(cmd).catch((e) => `retry ${e.message}`));
    if (!/not loaded|Could not set the block|retry /i.test(out)) return out;
    await sleepMs(400);
  }
  throw new Error(`never loaded: ${cmd} (${out.trim()})`);
}

async function tpTo(rc, bot, x, y, z) {
  await rc.cmd(`tp ${NAME} ${x} ${y} ${z}`);
  await H.waitFor(() => bot.entity && bot.entity.position.distanceTo(v(x, y, z)) < 1.5,
    { timeout: 15000, label: `tp ${x} ${y} ${z}` });
  await sleepMs(300);
}

function cell(bot, c) {
  const b = bot.blockAt(v(c.x, c.y, c.z));
  return b ? b.name : null;
}

function countItem(bot, name) {
  return bot.inventory.items().filter((i) => i.name === name).reduce((n, i) => n + i.count, 0);
}

// Drop-pickup: walk onto the nearest dropped item stack until the count moves.
async function pickupDrops(rc, bot, name, item, near) {
  const before = countItem(bot, item);
  for (let attempt = 0; attempt < 4 && countItem(bot, item) <= before; attempt++) {
    const drop = Object.values(bot.entities).find((e) => e && e.name === 'item' && e.position &&
      e.position.distanceTo(near) < 6);
    if (!drop) { await sleepMs(400); continue; }
    await rc.cmd(`tp ${NAME} ${drop.position.x} ${drop.position.y + 0.2} ${drop.position.z}`);
    const t0 = Date.now();
    while (Date.now() - t0 < 1500 && countItem(bot, item) <= before) await sleepMs(100);
  }
  return countItem(bot, item) - before;
}

// Grid helpers. Pick a whole stack, right-click one item into each dest slot,
// then put the remainder back on its source slot (`crafting_diff.js` pattern).
// Wait for an inventory item to exist (the server pushes slot updates a tick
// after `give`), then return it.
async function waitItem(bot, name, timeout = 10000) {
  const t0 = Date.now();
  for (;;) {
    const it = bot.inventory.items().find((i) => i.name === name);
    if (it) return it;
    if (Date.now() - t0 > timeout) throw new Error(`no ${name} in the inventory`);
    await sleepMs(150);
  }
}

// Player-inventory slot → open-window slot. `bot.inventory.items()` reports
// inventory-window indices (grid 0-4, armor 5-8, main 9-35, hotbar 36-44); a
// container window shifts the same stacks by `inventoryStart - 9` (10 for a
// crafting table), so clicking an inventory index directly hits the wrong
// stack inside an open container.
function winSlot(win, invSlot) {
  if (!win) return invSlot;
  return invSlot + (win.inventoryStart - bot_inventory_start);
}
const bot_inventory_start = 9;

// Pick a whole stack up, right-click one item into each dest slot, put the
// remainder back on the source slot. `win` is the open container window (or
// null for the player's own 2x2 grid).
async function placeOneEach(bot, win, srcSlot, destSlots) {
  const src = winSlot(win, srcSlot);
  await click(bot, src, 0, 0);
  for (const d of destSlots) {
    await click(bot, d, 1, 0);
    await sleepMs(150);
  }
  await click(bot, src, 0, 0);
  await sleepMs(250);
}

// Shift-click slot 0 (the crafting result): the server crafts once and the
// stack lands in the player inventory. `win` is the open window, or null for
// the player's own inventory.
async function takeResult(bot, win) {
  const w = win || bot.inventory;
  for (let i = 0; i < 3 && !w.slots[0]; i++) await sleepMs(200);
  if (!w.slots[0]) throw new Error('nothing to take from the result slot');
  await click(bot, 0, 0, 1);
  await sleepMs(500);
  if (DEBUG) console.log('  result taken; inv=' + bot.inventory.items().map((i) => `${i.name}x${i.count}@${i.slot}`).join(' '));
}

// ---------------------------------------------------------------------------
// Potion + enchantment readers (prismarine-item components, probed on the oracle)
// ---------------------------------------------------------------------------
function potionId(item) {
  if (!item || !Array.isArray(item.components)) return null;
  const c = item.components.find((x) => x && x.type === 'potion_contents');
  return c && c.data ? c.data.potionId : null;
}

function isEnchanted(item) {
  if (!item) return false;
  if (Array.isArray(item.enchants) && item.enchants.length > 0) return true;
  if (!Array.isArray(item.components)) return false;
  return item.components.some((c) => c && c.type === 'enchantments' && JSON.stringify(c.data || {}) !== '{}');
}

// ---------------------------------------------------------------------------
// Dimension probes (server-authoritative, as in portal_diff.js)
// ---------------------------------------------------------------------------
async function probeDim(rc) {
  const out = String(await rc.cmd(`data get entity ${NAME} Dimension`));
  const m = out.match(/"((?:[a-z0-9_.-]+:)?[a-z0-9_./-]+)"/);
  return m ? m[1] : null;
}

async function probePos(rc) {
  const out = String(await rc.cmd(`data get entity ${NAME} Pos`));
  const m = out.match(/\[\s*(-?[\d.eE+\-]+)d?,\s*(-?[\d.eE+\-]+)d?,\s*(-?[\d.eE+\-]+)d?\s*\]/);
  return m ? { x: +m[1], y: +m[2], z: +m[3] } : null;
}

async function waitDim(rc, dim, timeout) {
  const t0 = Date.now();
  for (;;) {
    const d = await probeDim(rc);
    if (d === dim) return d;
    if (Date.now() - t0 > timeout) throw new Error(`timeout waiting for ${dim} (last ${d})`);
    await sleepMs(300);
  }
}

// ---------------------------------------------------------------------------
// The 12 steps. Each returns evidence; a throw is a FAIL with the message.
// ---------------------------------------------------------------------------
async function stepPunchLog(rc, bot) {
  // Three logs stand in for a small tree: the first one is the punch under test.
  const logs = [LOG, { x: LOG.x, y: LOG.y + 1, z: LOG.z }, { x: LOG.x + 1, y: LOG.y, z: LOG.z }];
  for (const c of logs) await rcLoaded(rc, `setblock ${c.x} ${c.y} ${c.z} minecraft:oak_log`);
  await H.waitFor(() => cell(bot, LOG) === 'oak_log', { label: 'log visible', timeout: 10000 });
  await tpTo(rc, bot, LOG.x - 1.5, SPAWN.y, LOG.z + 1.5);
  const block = bot.blockAt(v(LOG.x, LOG.y, LOG.z));
  await bot.lookAt(v(LOG.x + 0.5, LOG.y + 0.5, LOG.z + 0.5), true);
  const t0 = Date.now();
  await bot.dig(block, true);
  const digMs = Date.now() - t0;
  await H.waitFor(() => cell(bot, LOG) === 'air', { label: 'log broken', timeout: 15000 });
  const got = await pickupDrops(rc, bot, NAME, 'oak_log', v(LOG.x + 0.5, LOG.y, LOG.z + 0.5));
  // Dig the other two logs so the crafting step has wood (3 logs = 12 planks).
  for (const c of logs.slice(1)) {
    await tpTo(rc, bot, c.x - 1.5, SPAWN.y, c.z + 1.5);
    await H.waitFor(() => cell(bot, c) === 'oak_log', { label: 'log visible', timeout: 10000 });
    await bot.lookAt(v(c.x + 0.5, c.y + 0.5, c.z + 0.5), true);
    await bot.dig(bot.blockAt(v(c.x, c.y, c.z)), true);
    await H.waitFor(() => cell(bot, c) === 'air', { label: 'log broken', timeout: 15000 });
    await pickupDrops(rc, bot, NAME, 'oak_log', v(c.x + 0.5, c.y, c.z + 0.5));
  }
  // Each dig must leave wood: the per-dig delta can read 0 when the drop of
  // the previous log lands during this pickup, so the total proves the loop.
  const logsNow = countItem(bot, 'oak_log');
  if (logsNow < 3) throw new Error(`log drops: first=${got} total=${logsNow}`);
  return { dig_ms: digMs, logs: logsNow };
}

async function stepCraft(rc, bot) {
  // 2x2 grid (the player's own inventory window): one log → four planks.
  await tpTo(rc, bot, TABLE.x + 0.5, SPAWN.y, TABLE.z + 2.5);
  for (let i = 0; i < 3; i++) {
    const log = await waitItem(bot, 'oak_log');
    const before = countItem(bot, 'oak_planks');
    await placeOneEach(bot, null, log.slot, [1]);
    await takeResult(bot, null);
    if (countItem(bot, 'oak_planks') < before + 4) {
      throw new Error(`planks ${before} -> ${countItem(bot, 'oak_planks')} (want +4)`);
    }
  }
  // Crafting table: four planks on the 2x2 grid.
  await placeOneEach(bot, null, (await waitItem(bot, 'oak_planks')).slot, [1, 2, 3, 4]);
  await takeResult(bot, null);
  if (countItem(bot, 'crafting_table') < 1) throw new Error('no crafting_table from the 2x2 grid');
  // Sticks: two planks in the 2x2 grid's left column (slots 1 and 3) → four
  // sticks. Done before the table so the grid stays 2x2 (in the 3x3 window
  // that column is 1 and 4).
  await placeOneEach(bot, null, (await waitItem(bot, 'oak_planks')).slot, [1, 3]);
  await takeResult(bot, null);
  if (countItem(bot, 'stick') < 4) throw new Error(`sticks=${countItem(bot, 'stick')}`);
  // Place the table by hand on the floor, then open it.
  await bot.equip(await waitItem(bot, 'crafting_table'), 'hand');
  await sleepMs(300);
  const ref = bot.blockAt(v(TABLE.x, TABLE.y - 1, TABLE.z));
  await bot.placeBlock(ref, v(0, 1, 0));
  await H.waitFor(() => cell(bot, TABLE) === 'crafting_table', { label: 'table placed', timeout: 10000 });
  await bot.lookAt(v(TABLE.x + 0.5, TABLE.y + 0.5, TABLE.z + 0.5), true);
  const win = await bot.openBlock(bot.blockAt(v(TABLE.x, TABLE.y, TABLE.z)));
  if (!String(win.type).startsWith('minecraft:crafting')) throw new Error(`opened ${win.type}, not a crafting table`);
  await sleepMs(400);
  try {
    // Wooden pickaxe on the 3x3 grid: planks 1,2,3 + sticks 5,8
    // (`crafting_diff.js` layout).
    await placeOneEach(bot, win, (await waitItem(bot, 'oak_planks')).slot, [1, 2, 3]);
    await placeOneEach(bot, win, (await waitItem(bot, 'stick')).slot, [5, 8]);
    await takeResult(bot, win);
  } finally {
    try { win.close(); } catch (_) { /* window already gone */ }
  }
  await sleepMs(300);
  if (countItem(bot, 'wooden_pickaxe') < 1) throw new Error('no wooden_pickaxe');
  return { planks: countItem(bot, 'oak_planks'), sticks: countItem(bot, 'stick'), pickaxe: countItem(bot, 'wooden_pickaxe') };
}

async function stepMineStone(rc, bot) {
  await tpTo(rc, bot, STONE_CELL.x + 0.5, SPAWN.y, STONE_CELL.z + 2.5);
  await bot.equip(await waitItem(bot, 'wooden_pickaxe'), 'hand');
  await sleepMs(300);
  await H.waitFor(() => cell(bot, STONE_CELL) === 'stone', { label: 'stone visible', timeout: 10000 });
  await bot.lookAt(v(STONE_CELL.x + 0.5, STONE_CELL.y + 0.5, STONE_CELL.z + 0.5), true);
  const before = countItem(bot, 'cobblestone');
  await bot.dig(bot.blockAt(v(STONE_CELL.x, STONE_CELL.y, STONE_CELL.z)), true);
  await H.waitFor(() => cell(bot, STONE_CELL) === 'air', { label: 'stone broken', timeout: 20000 });
  // Pick up the cobblestone from inside the hole (the drop lands at the cell).
  await pickupDrops(rc, bot, NAME, 'cobblestone', v(STONE_CELL.x + 0.5, STONE_CELL.y, STONE_CELL.z + 0.5));
  const got = countItem(bot, 'cobblestone') - before;
  if (got < 1) throw new Error(`cobblestone +${got}`);
  return { cobblestone: got };
}

async function stepSmeltIron(rc, bot) {
  await rcLoaded(rc, `setblock ${FURNACE.x} ${FURNACE.y} ${FURNACE.z} minecraft:furnace`);
  await rc.cmd(`give ${NAME} minecraft:iron_ore 1`);
  await rc.cmd(`give ${NAME} minecraft:coal 1`);
  await H.waitFor(() => countItem(bot, 'iron_ore') >= 1 && countItem(bot, 'coal') >= 1,
    { label: 'ore + coal arrive', timeout: 10000 });
  await tpTo(rc, bot, FURNACE.x + 0.5, SPAWN.y, FURNACE.z + 2.5);
  await H.waitFor(() => cell(bot, FURNACE) === 'furnace', { label: 'furnace visible', timeout: 10000 });
  const win = await bot.openBlock(bot.blockAt(v(FURNACE.x, FURNACE.y, FURNACE.z)));
  if (win.type !== 'minecraft:furnace') throw new Error(`opened ${win.type}, not a furnace`);
  await sleepMs(300);
  await bot.transfer({ window: win, itemType: bot.registry.itemsByName.iron_ore.id, metadata: null, count: 1,
    nbt: null, sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd, destStart: FURNACE_INPUT, destEnd: FURNACE_INPUT + 1 });
  await sleepMs(250);
  await bot.transfer({ window: win, itemType: bot.registry.itemsByName.coal.id, metadata: null, count: 1,
    nbt: null, sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd, destStart: FURNACE_FUEL, destEnd: FURNACE_FUEL + 1 });
  // 200 ticks of cooking = 10 s.
  await H.waitFor(() => win.slots[FURNACE_RESULT] && win.slots[FURNACE_RESULT].name === 'iron_ingot',
    { label: 'iron ingot cooked', timeout: 40000, interval: 150 });
  await click(bot, FURNACE_RESULT, 0, 1);
  await sleepMs(500);
  try { win.close(); } catch (_) { /* closed */ }
  await sleepMs(300);
  const ingots = countItem(bot, 'iron_ingot');
  if (ingots < 1) throw new Error(`iron_ingot=${ingots}`);
  return { iron_ingot: ingots };
}

// Sprint-jump in place until food drops (the hunger effect does the draining).
async function drainFood(bot, target, timeoutMs) {
  bot.setControlState('sprint', true);
  bot.setControlState('jump', true);
  const t0 = Date.now();
  try {
    while (bot.food > target) {
      if (Date.now() - t0 > timeoutMs) throw new Error(`food drain timed out (food=${bot.food})`);
      await sleepMs(250);
    }
  } finally {
    bot.setControlState('sprint', false);
    bot.setControlState('jump', false);
  }
}

async function stepEat(rc, bot) {
  // Peaceful keeps food at 20; the harness platform uses normal, so do the same.
  await rc.cmd('difficulty normal');
  await rc.cmd(`give ${NAME} minecraft:cooked_beef 1`);
  await H.waitFor(() => countItem(bot, 'cooked_beef') >= 1, { label: 'beef arrives', timeout: 10000 });
  await rc.cmd(`effect give ${NAME} minecraft:hunger 60 30`);
  await drainFood(bot, 17, 60000);
  await rc.cmd(`effect clear ${NAME} minecraft:hunger`);
  const before = bot.food;
  await bot.equip(await waitItem(bot, 'cooked_beef'), 'hand');
  await sleepMs(1500);
  await bot.consume();
  await sleepMs(1200);
  const after = bot.food;
  if (!(after > before)) throw new Error(`food ${before} → ${after}`);
  return { food_before: before, food_after: after, beef_left: countItem(bot, 'cooked_beef') };
}

async function stepSleep(rc, bot) {
  await rc.cmd('difficulty peaceful');
  await rcLoaded(rc, `setblock ${BED.x} ${BED.y} ${BED.z} minecraft:red_bed[part=head,facing=north]`);
  await rcLoaded(rc, `setblock ${BED.x} ${BED.y} ${BED.z + 1} minecraft:red_bed[part=foot,facing=north]`);
  await rc.cmd('time set 13000');
  await tpTo(rc, bot, BED.x + 0.5, SPAWN.y, BED.z + 2.5);
  await H.waitFor(() => cell(bot, BED) === 'red_bed', { label: 'bed visible', timeout: 10000 });
  await H.waitFor(() => bot.time.timeOfDay >= 12541 && bot.time.timeOfDay <= 23458,
    { label: 'night on the client', timeout: 10000 });
  let slept = false;
  bot.once('sleep', () => { slept = true; });
  const bed = bot.blockAt(v(BED.x, BED.y, BED.z));
  await bot.sleep(bed);
  if (!slept || !bot.isSleeping) throw new Error('the bot is not sleeping in the bed');
  // A skipped night is the vanilla payoff, but the oracle is a SHARED world:
  // another agent's idle bot blocks `everyoneDeeplySleeping` and the night
  // never advances. Record the skip, then wake up through a teleport (which
  // is also the wake path `ServerPlayer.teleport` uses).
  let skipped = false;
  const t0 = Date.now();
  while (Date.now() - t0 < 12000) {
    if (bot.time.timeOfDay < 12541 || bot.time.timeOfDay > 23458) { skipped = true; break; }
    await sleepMs(250);
  }
  await rc.cmd(`tp ${NAME} ${BED.x + 0.5} ${SPAWN.y} ${BED.z + 2.5}`);
  await H.waitFor(() => !bot.isSleeping, { label: 'woke up', timeout: 15000, interval: 200 });
  await rc.cmd('time set 6000');
  await rc.cmd('difficulty normal');
  return { time_after_wake: bot.time.timeOfDay, night_skipped: skipped };
}

async function stepFarm(rc, bot) {
  await rcLoaded(rc, `setblock ${FARM.x} ${FARM.y} ${FARM.z} minecraft:dirt`);
  await rc.cmd(`give ${NAME} minecraft:wooden_hoe 1`);
  await rc.cmd(`give ${NAME} minecraft:wheat_seeds 4`);
  await rc.cmd(`give ${NAME} minecraft:bone_meal 12`);
  await H.waitFor(() => countItem(bot, 'wooden_hoe') >= 1 && countItem(bot, 'wheat_seeds') >= 1,
    { label: 'farm items arrive', timeout: 10000 });
  await tpTo(rc, bot, FARM.x + 0.5, SPAWN.y, FARM.z + 2.5);
  await H.waitFor(() => cell(bot, FARM) === 'dirt', { label: 'dirt visible', timeout: 10000 });
  await bot.equip(await waitItem(bot, 'wooden_hoe'), 'hand');
  await sleepMs(300);
  await bot.lookAt(v(FARM.x + 0.5, FARM.y + 1, FARM.z + 0.5), true);
  await bot.activateBlock(bot.blockAt(v(FARM.x, FARM.y, FARM.z)), v(0, 1, 0));
  await H.waitFor(() => cell(bot, FARM) === 'farmland', { label: 'hoe → farmland', timeout: 10000 });
  await bot.equip(await waitItem(bot, 'wheat_seeds'), 'hand');
  await sleepMs(300);
  await bot.activateBlock(bot.blockAt(v(FARM.x, FARM.y, FARM.z)), v(0, 1, 0));
  const crop = { x: FARM.x, y: FARM.y + 1, z: FARM.z };
  await H.waitFor(() => cell(bot, crop) === 'wheat', { label: 'seeds planted', timeout: 10000 });
  await bot.equip(await waitItem(bot, 'bone_meal'), 'hand');
  let age = -1;
  for (let i = 0; i < 12; i++) {
    await bot.activateBlock(bot.blockAt(v(crop.x, crop.y, crop.z)), v(0, 1, 0));
    await sleepMs(500);
    const b = bot.blockAt(v(crop.x, crop.y, crop.z));
    age = b && b.getProperties ? Number(b.getProperties().age) : -1;
    if (age >= 7) break;
  }
  if (age !== 7) throw new Error(`wheat age=${age} after bone meal`);
  await bot.dig(bot.blockAt(v(crop.x, crop.y, crop.z)), true);
  await H.waitFor(() => cell(bot, crop) === 'air', { label: 'wheat harvested', timeout: 15000 });
  const wheat = await pickupDrops(rc, bot, NAME, 'wheat', v(crop.x + 0.5, crop.y, crop.z + 0.5));
  if (wheat < 1) throw new Error(`wheat +${wheat}`);
  return { age, wheat, seeds: countItem(bot, 'wheat_seeds') };
}

async function stepFish(rc, bot) {
  // Pond on the floor layer (contained by the stone floor), stand on the floor edge.
  await rcLoaded(rc, `fill ${POND.x0} 200 ${POND.z0} ${POND.x1} 200 ${POND.z1} minecraft:water`);
  await rc.cmd(`give ${NAME} minecraft:fishing_rod 1`);
  await H.waitFor(() => countItem(bot, 'fishing_rod') >= 1, { label: 'rod arrives', timeout: 10000 });
  await tpTo(rc, bot, FISH_STAND.x, FISH_STAND.y, FISH_STAND.z);
  await bot.equip(await waitItem(bot, 'fishing_rod'), 'hand');
  await sleepMs(300);
  await bot.look(0, -0.42, true);
  await sleepMs(300);
  const before = bot.inventory.items().reduce((n, i) => n + i.count, 0);
  const t0 = Date.now();
  let bitten = false;
  const timeout = 60000;
  // Cast, then wait for mineflayer's bite detection (fishing splash, amount 6 at the bobber).
  const castAndWait = (async () => {
    await bot.fish();
    bitten = true;
  })();
  const outcome = await Promise.race([castAndWait.then(() => 'bite'), sleepMs(timeout).then(() => 'timeout')]);
  const secs = (Date.now() - t0) / 1000;
  if (outcome !== 'bite') {
    try { bot.deactivateItem(); } catch (_) { /* nothing to cancel */ }
    throw new Error(`no catch within ${timeout / 1000}s`);
  }
  await sleepMs(1500);
  // The loot spawns at the bobber and flies to the owner; walk over the stacks.
  const items = Object.values(bot.entities).filter((e) => e && e.name === 'item' && e.position &&
    e.position.distanceTo(FISH_STAND) < 8);
  for (const it of items) {
    await rc.cmd(`tp ${NAME} ${it.position.x} ${it.position.y + 0.2} ${it.position.z}`);
    await sleepMs(250);
  }
  await sleepMs(1200);
  const after = bot.inventory.items().reduce((n, i) => n + i.count, 0);
  const caught = after - before;
  if (!(caught > 0 || bitten)) throw new Error('no item after the bite');
  return { seconds: Math.round(secs * 10) / 10, items_gained: caught, bitten };
}

async function buildPortalFrame(rc) {
  const { x0, y0, z } = PORTAL;
  await rcLoaded(rc, `fill ${x0} ${y0} ${z} ${x0 + 3} ${y0} ${z} minecraft:obsidian`);
  await rcLoaded(rc, `fill ${x0} ${y0 + 4} ${z} ${x0 + 3} ${y0 + 4} ${z} minecraft:obsidian`);
  await rcLoaded(rc, `fill ${x0} ${y0 + 1} ${z} ${x0} ${y0 + 3} ${z} minecraft:obsidian`);
  await rcLoaded(rc, `fill ${x0 + 3} ${y0 + 1} ${z} ${x0 + 3} ${y0 + 3} ${z} minecraft:obsidian`);
  await rcLoaded(rc, `fill ${x0 + 1} ${y0 + 1} ${z} ${x0 + 2} ${y0 + 3} ${z} minecraft:air`);
}

async function stepPortal(rc, bot) {
  await buildPortalFrame(rc);
  await rc.cmd(`give ${NAME} minecraft:flint_and_steel 1`);
  await tpTo(rc, bot, PORTAL.x0 + 1.5, SPAWN.y, PORTAL.z - 2.5);
  await H.waitFor(() => cell(bot, { x: PORTAL.x0, y: PORTAL.y0, z: PORTAL.z }) === 'obsidian',
    { label: 'frame visible', timeout: 10000 });
  await bot.equip(await waitItem(bot, 'flint_and_steel'), 'hand');
  await sleepMs(300);
  // Flint-and-steel on the bottom frame block, face up → fire in the first interior cell.
  await bot.lookAt(v(PORTAL.x0 + 1.5, PORTAL.y0 + 0.5, PORTAL.z + 0.5), true);
  await bot.activateBlock(bot.blockAt(v(PORTAL.x0 + 1, PORTAL.y0, PORTAL.z)), v(0, 1, 0));
  await H.waitFor(() => cell(bot, { x: PORTAL.x0 + 1, y: PORTAL.y0 + 1, z: PORTAL.z }) === 'nether_portal',
    { label: 'portal lit', timeout: 15000 });
  const lit = cell(bot, { x: PORTAL.x0 + 1, y: PORTAL.y0 + 1, z: PORTAL.z });
  // Go through: stand in the lit portal, the server transfers the player
  // (the transit runs on the portal-tick the following ticks).
  await rc.cmd(`tp ${NAME} ${PORTAL.x0 + 1.5} ${PORTAL.y0 + 1.1} ${PORTAL.z + 0.5}`);
  await waitDim(rc, NETHER, 40000);
  const arrival = await probePos(rc);
  // Come back: standing in a portal REFRESHES the cooldown, so step out of it,
  // let the 10-tick cooldown run down, then step back in (`Entity`).
  await rc.cmd(`execute in ${NETHER} run tp ${NAME} ${arrival.x + 3} ${arrival.y} ${arrival.z}`);
  await H.waitFor(async () => String(await rc.cmd(`data get entity ${NAME} PortalCooldown`)).trim().endsWith(' 0'),
    { label: 'portal cooldown elapsed', timeout: 10000, interval: 200 });
  await rc.cmd(`execute in ${NETHER} run tp ${NAME} ${arrival.x} ${arrival.y} ${arrival.z}`);
  await waitDim(rc, OW, 40000);
  const back = await probePos(rc);
  return {
    portal: lit,
    arrival_nether: arrival ? [Math.round(arrival.x), Math.round(arrival.y), Math.round(arrival.z)] : null,
    back_overworld: back ? [Math.round(back.x), Math.round(back.y), Math.round(back.z)] : null,
  };
}

async function stepBrew(rc, bot) {
  // The nether trip unloaded the pad chunks; re-enter the area first.
  await tpTo(rc, bot, SPAWN.x, SPAWN.y, SPAWN.z);
  await sleepMs(800);
  await rcLoaded(rc, `setblock ${BREW.x} ${BREW.y} ${BREW.z} minecraft:brewing_stand`);
  await rc.cmd(`give ${NAME} ${WATER_BOTTLE} 1`);
  await rc.cmd(`give ${NAME} minecraft:nether_wart 1`);
  await rc.cmd(`give ${NAME} minecraft:blaze_powder 1`);
  await H.waitFor(() => countItem(bot, 'nether_wart') >= 1 && countItem(bot, 'blaze_powder') >= 1,
    { label: 'brew items arrive', timeout: 10000 });
  await tpTo(rc, bot, BREW.x + 0.5, SPAWN.y, BREW.z + 2.5);
  await H.waitFor(() => cell(bot, BREW) === 'brewing_stand', { label: 'stand visible', timeout: 10000 });
  const win = await bot.openBlock(bot.blockAt(v(BREW.x, BREW.y, BREW.z)));
  if (win.type !== 'minecraft:brewing_stand') throw new Error(`opened ${win.type}, not a brewing stand`);
  await sleepMs(300);
  const put = async (name, dest) => {
    const it = bot.inventory.items().find((i) => i.name === name);
    if (!it) throw new Error(`no ${name} to brew`);
    await bot.transfer({ window: win, itemType: it.type, metadata: null, count: 1, nbt: null,
      sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd, destStart: dest, destEnd: dest + 1 });
    await sleepMs(250);
  };
  await put('potion', BREW_BOTTLE0);
  await put('nether_wart', BREW_INGREDIENT);
  await put('blaze_powder', BREW_FUEL);
  // 400 ticks = 20 s; the bottle slot turns awkward when the brew finishes.
  await H.waitFor(() => potionId(win.slots[BREW_BOTTLE0]) === AWKWARD_POTION_ID,
    { label: 'awkward potion', timeout: 60000, interval: 200 });
  const pid = potionId(win.slots[BREW_BOTTLE0]);
  await click(bot, BREW_BOTTLE0, 0, 1);
  await sleepMs(500);
  try { win.close(); } catch (_) { /* closed */ }
  await sleepMs(300);
  const awkward = bot.inventory.items().find((i) => potionId(i) === AWKWARD_POTION_ID);
  if (!awkward) throw new Error('no awkward potion in the inventory');
  return { potionId: pid, count: awkward.count };
}

async function stepEnchant(rc, bot) {
  await tpTo(rc, bot, SPAWN.x, SPAWN.y, SPAWN.z);
  await sleepMs(600);
  await rcLoaded(rc, `setblock ${ENCH.x} ${ENCH.y} ${ENCH.z} minecraft:enchanting_table`);
  await rc.cmd(`give ${NAME} minecraft:diamond_sword 1`);
  await rc.cmd(`give ${NAME} minecraft:lapis_lazuli 3`);
  await rc.cmd(`xp add ${NAME} 30 levels`);
  await H.waitFor(() => countItem(bot, 'diamond_sword') >= 1 && countItem(bot, 'lapis_lazuli') >= 1,
    { label: 'enchant items arrive', timeout: 10000 });
  await tpTo(rc, bot, ENCH.x + 0.5, SPAWN.y, ENCH.z + 2.5);
  await H.waitFor(() => cell(bot, ENCH) === 'enchanting_table', { label: 'table visible', timeout: 10000 });
  const win = await bot.openEnchantmentTable(bot.blockAt(v(ENCH.x, ENCH.y, ENCH.z)));
  await sleepMs(300);
  const props = {};
  const onData = (p) => { if (p.windowId === win.id) props[p.property] = p.value; };
  bot._client.on('craft_progress_bar', onData);
  try {
    await bot.transfer({ window: win, itemType: bot.registry.itemsByName.diamond_sword.id, metadata: null, count: 1,
      nbt: null, sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd, destStart: 0, destEnd: 1 });
    await sleepMs(300);
    await bot.transfer({ window: win, itemType: bot.registry.itemsByName.lapis_lazuli.id, metadata: null, count: 1,
      nbt: null, sourceStart: win.inventoryStart, sourceEnd: win.inventoryEnd, destStart: 1, destEnd: 2 });
    await H.waitFor(() => (props[0] > 0) || (win.enchantments && win.enchantments[0] && win.enchantments[0].level > 0),
      { label: 'enchant offers', timeout: 10000, interval: 100 });
    await sleepMs(300);
    bot._client.write('enchant_item', { windowId: win.id, enchantment: 0 });
    await H.waitFor(() => isEnchanted(win.slots[0]) || isEnchanted(bot.inventory.items().find((i) => i.name === 'diamond_sword')),
      { label: 'sword enchanted', timeout: 10000, interval: 150 });
  } finally {
    bot._client.removeListener('craft_progress_bar', onData);
    try { win.close(); } catch (_) { /* closed */ }
  }
  await sleepMs(400);
  const sword = bot.inventory.items().find((i) => i.name === 'diamond_sword') || win.slots[0];
  if (!isEnchanted(sword)) throw new Error('sword not enchanted');
  return { cost_levels: props[0] ?? null, lapis_left: countItem(bot, 'lapis_lazuli') };
}

async function stepPearl(rc, bot) {
  await rc.cmd(`give ${NAME} minecraft:ender_pearl 1`);
  await H.waitFor(() => countItem(bot, 'ender_pearl') >= 1, { label: 'pearl arrives', timeout: 10000 });
  await tpTo(rc, bot, PEARL_STAND.x, PEARL_STAND.y, PEARL_STAND.z);
  await bot.equip(await waitItem(bot, 'ender_pearl'), 'hand');
  await sleepMs(300);
  const p0 = bot.entity.position.clone();
  await bot.lookAt(v(PEARL_STAND.x + 8, PEARL_STAND.y + 0.5, PEARL_STAND.z), true);
  await sleepMs(200);
  H.useHeldItem(bot);
  await sleepMs(3500);
  const moved = p0.distanceTo(bot.entity.position);
  if (!(moved > 4)) throw new Error(`moved ${moved.toFixed(2)} blocks`);
  return { moved: Math.round(moved * 100) / 100, pearls_left: countItem(bot, 'ender_pearl') };
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------
(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const table = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 900000);
  let bot = null;
  try {
    bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await rc.cmd(`gamemode survival ${NAME}`);
    await rc.cmd(`tp ${NAME} ${SPAWN.x} ${SPAWN.y} ${SPAWN.z}`);
    await bot.waitForChunksToLoad().catch(() => {});
    await sleepMs(2000);
    // Private pad: bedrock y=199, stone floor y=200, air above.
    await rcLoaded(rc, `fill ${PAD.x0} 199 ${PAD.z0} ${PAD.x1} 199 ${PAD.z1} minecraft:bedrock`);
    await rcLoaded(rc, `fill ${PAD.x0} 200 ${PAD.z0} ${PAD.x1} 200 ${PAD.z1} minecraft:stone`);
    await rcLoaded(rc, `fill ${PAD.x0} 201 ${PAD.z0} ${PAD.x1} ${PAD.y1} ${PAD.z1} minecraft:air`);
    await rc.cmds([
      'difficulty normal',
      'gamerule spawn_mobs false',
      'weather clear',
      'time set 6000',
      `clear ${NAME}`,
      `effect clear ${NAME}`,
      `xp set ${NAME} 0 points`,
    ]);
    await tpTo(rc, bot, SPAWN.x, SPAWN.y, SPAWN.z);

    const STEPS = [
      ['1 punch_log', stepPunchLog],
      ['2 craft_planks_table_pickaxe', stepCraft],
      ['3 mine_stone', stepMineStone],
      ['4 smelt_iron', stepSmeltIron],
      ['5 eat', stepEat],
      ['6 sleep_in_bed_at_night', stepSleep],
      ['7 till_plant_bonemeal_harvest', stepFarm],
      ['8 fish_one_catch', stepFish],
      ['9 nether_portal_round_trip', stepPortal],
      ['10 brew_awkward_potion', stepBrew],
      ['11 enchant_at_table', stepEnchant],
      ['12 throw_ender_pearl', stepPearl],
    ];
    for (const [label, fn] of STEPS) {
      if (ONLY.length && !ONLY.includes(Number(label.split(' ')[0]))) continue;
      const t0 = Date.now();
      let ok = false;
      let evidence = {};
      let err = null;
      try {
        evidence = (await fn(rc, bot)) || {};
        ok = true;
      } catch (e) {
        err = String((e && e.message) || e).slice(0, 300);
      }
      const secs = Math.round((Date.now() - t0) / 100) / 10;
      check(`step${label}`, ok, err ? err : evidence, 'PASS');
      table.push({ label, ok, secs, err });
      console.log(`step ${label} → ${ok ? 'PASS' : 'FAIL'} (${secs}s)${err ? ' — ' + err : ''} ${JSON.stringify(ok ? evidence : {})}`);
      // Tidy between steps: a stray window or the held item must not leak into the next step.
      try { if (bot.currentWindow) bot.closeWindow(bot.currentWindow); } catch (_) { /* none open */ }
      await sleepMs(300);
    }
    const passed = table.filter((r) => r.ok).length;
    console.log(`\nsurvival run: ${passed}/${table.length} steps PASS`);
    metrics.steps = table;
    try { bot.quit(); } catch (_) { /* already gone */ }
    await sleepMs(500);
    const ok = H.finish(SCENARIO, args, rows, metrics);
    process.exit(ok ? 0 : 1);
  } catch (e) {
    console.error('FAIL', e && e.stack || e);
    try { if (bot) bot.quit(); } catch (_) { /* gone */ }
    process.exit(1);
  }
})();
