// menus_diff.js — enchant / smithing / grindstone behaviour vs the vanilla oracle.
//
// Three scenarios, same scripted sequence on both servers; the oracle's row
// IS the expected value:
//   1. `enchant_sword`: 15-bookshelf table, diamond sword + lapis + 40 XP
//      levels, click the 30-level button. Seed (`Player.enchantmentSeed`)
//      is RandomSource.create() at join (Player), so it cannot
//      be matched via UUID/name. Compared:
//        - cost[2] (always 30 with ≥15 bookshelves: getEnchantmentCost
//          slot==2 is max(selected, bookcases*2))
//        - costsPositive: all three costs > 0 (bookshelf-derived floor)
//        - cluesOk: each offered slot has enchant id ≥ 0 and level ≥ 1
//        - result name + whether the item carries enchantments
//        - costsZeroAfter: after the click the enchanted item is no longer
//          `isEnchantable`, so `slotsChanged` clears all three costs
//        - seedRerolled: data slot 3 carries the player's NEW
//          `enchantmentSeed` (`EnchantmentMenu`), and it is kept
//          while a second sword is enchanted
//        - refusal: a second click on the same item spends no level, no lapis
//          and adds no enchantment; a bow put in afterwards offers again from
//          the seed the enchant left behind
//      NOT compared: exact cost[0]/cost[1], clue ids, the seed's VALUE, or the
//      resulting enchant list (all seed-RNG).
//   2. `smithing_netherite`: template + diamond sword + netherite ingot →
//      netherite sword. Compared: result-slot name and whether the taken
//      netherite sword is in inventory (or still on the cursor). Input
//      leftovers are not compared: prismarine-windows maps 26.1 smithing as
//      39 slots (inventoryStart=3) so a diamond can still appear in
//      `inventory.items()` after a successful take.
//   3. `grindstone_disenchant`: sharpness-5 diamond sword → plain sword.
//      Compared: result name + unenchanted, and whether XP was awarded
//      (vanilla `ExperienceOrb.award` at the grindstone, GrindstoneMenu;
//      ours `give_xp` via onTake). Orb *amount* is level-RNG on vanilla
//      (halfAmount + nextInt(halfAmount)) so only the boolean is compared.
//
// Run with both servers up:
//   node menus_diff.js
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
let BOTNAME = 'MenuD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else only.push(argv[i]);
}

const TABLE = { x: 1, y: 201, z: 0 };

function isEnchanted(item) {
  if (!item) return false;
  if (Array.isArray(item.enchants) && item.enchants.length > 0) return true;
  const comps = item.components;
  if (Array.isArray(comps)) {
    for (const c of comps) {
      const t = c && (c.type || c.name || '');
      if (t === 'enchantments' || t === 'stored_enchantments' || t === 'minecraft:enchantments' || t === 'minecraft:stored_enchantments') {
        const d = c.data;
        if (d && typeof d === 'object') {
          const keys = Object.keys(d).filter((k) => k !== 'show_in_tooltip' && k !== 'levels');
          const levels = d.levels && typeof d.levels === 'object' ? Object.keys(d.levels) : keys;
          if (levels.length > 0) return true;
        }
      }
    }
  }
  if (item.nbt) {
    const s = JSON.stringify(item.nbt);
    if (/enchantments/i.test(s) && !/"enchantments"\s*:\s*\{\s*\}/.test(s)) return true;
  }
  return false;
}

function slotName(item) {
  return item ? item.name : null;
}

async function addXp(rc, name, levels) {
  const r = await rc.cmd(`experience add ${name} ${levels} levels`).catch(() => null);
  if (r === null || /error|unknown|Syntax|incorrect/i.test(String(r))) {
    await rc.cmd(`xp add ${name} ${levels} levels`).catch(() => {});
  }
}

async function prep(ep, name, blockId) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  try { bot.setControlState('sneak', false); } catch (_) {}
  await rc.cmd(`tp ${name} 0.5 201 0.5`);
  await H.waitFor(
    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,
    { label: 'tp landed' }
  );
  await H.setupPlatform(rc, [name]);
  await rc.cmd(`tp ${name} 0.5 201 0.5`);
  await H.waitFor(
    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,
    { label: 'tp after platform' }
  );
  await rc.cmds([
    `fill -1 201 -2 3 202 2 minecraft:air`,
    `setblock ${TABLE.x} ${TABLE.y} ${TABLE.z} minecraft:air`,
  ]);
  const placed = await rc.cmd(`setblock ${TABLE.x} ${TABLE.y} ${TABLE.z} ${blockId}`);
  if (/Could not|not loaded|no chunk|That position/i.test(String(placed))) {
    await H.sleep(800);
    await rc.cmd(`tp ${name} 0.5 201 0.5`);
    await H.sleep(400);
    const retry = await rc.cmd(`setblock ${TABLE.x} ${TABLE.y} ${TABLE.z} ${blockId}`);
    if (/Could not|not loaded|no chunk|That position/i.test(String(retry))) {
      throw new Error(`setblock failed: ${retry}`);
    }
  }
  await rc.cmd(`gamemode survival ${name}`);
  const want = blockId.replace('minecraft:', '').split('[')[0];
  await H.waitFor(
    () => (bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z)) || {}).name === want,
    { label: `${want} placed` }
  );
  await rc.cmd(`clear ${name}`);
  await H.sleep(400);
  return { rc, bot };
}

async function putStack(bot, win, itemName, dest, count) {
  const it = (win
    ? win.slots.slice(win.inventoryStart, win.inventoryEnd).find((i) => i && i.name === itemName)
    : null) || bot.inventory.items().find((i) => i.name === itemName);
  if (!it) throw new Error(`no ${itemName} in inventory`);
  await bot.transfer({
    window: win,
    itemType: it.type,
    metadata: null,
    count: count || it.count,
    nbt: null,
    sourceStart: win.inventoryStart,
    sourceEnd: win.inventoryEnd,
    destStart: dest,
    destEnd: dest + 1,
  });
  await H.sleep(300);
}

async function openBlockTimed(bot, block, label) {
  if (!block) throw new Error(`no block for ${label}`);
  try { bot.setControlState('sneak', false); } catch (_) {}
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`timeout opening ${label} (${block.name})`)), 10000);
  });
  try {
    return await Promise.race([bot.openBlock(block), timeout]);
  } finally {
    clearTimeout(timer);
  }
}

async function stowCursor(bot, win) {
  const cur = (win && win.selectedItem) || null;
  if (!cur) return;
  // Skip container locals. prismarine-windows still sizes 1.20 smithing as
  // 3 input slots (inventoryStart=3) but vanilla 26.1 smithing has 4 locals
  // so slot 3 is the result — depositing there eats the taken item.
  const start = Math.max(win.inventoryStart || 0, 4);
  const end = win.inventoryEnd || start + 36;
  for (let s = start; s < end; s++) {
    if (!win.slots[s]) {
      await bot.clickWindow(s, 0, 0);
      await H.sleep(250);
      return;
    }
  }
}

function nearbyBookshelves(bot) {
  let n = 0;
  for (let dx = -2; dx <= 2; dx++) {
    for (let dy = 0; dy <= 1; dy++) {
      for (let dz = -2; dz <= 2; dz++) {
        if (Math.abs(dx) !== 2 && Math.abs(dz) !== 2) continue;
        const b = bot.blockAt(new H.Vec3(TABLE.x + dx, TABLE.y + dy, TABLE.z + dz));
        if (b && b.name === 'bookshelf') n++;
      }
    }
  }
  return n;
}

function xpOrbsNear(bot) {
  const origin = new H.Vec3(TABLE.x + 0.5, TABLE.y + 0.5, TABLE.z + 0.5);
  let n = 0;
  for (const e of Object.values(bot.entities || {})) {
    const name = e.name || e.displayName || '';
    if (name !== 'experience_orb' && name !== 'xp_orb' && e.type !== 'orb') continue;
    if (!e.position) {
      n++;
      continue;
    }
    if (e.position.distanceTo(origin) < 8) n++;
  }
  return n;
}

// 15-bookshelf cap via a full BOOKSHELF_OFFSETS ring (32 positions, min(n,15)=15).
// Hollow the inner 3×3 on both layers so EnchantingTableBlock.isValidBookShelf
// transmitter cells (offset/2, EnchantingTableBlock) stay air.
async function placeBookshelfRing(rc) {
  const tx = TABLE.x;
  const ty = TABLE.y;
  const tz = TABLE.z;
  await rc.cmds([
    `fill ${tx - 2} ${ty} ${tz - 2} ${tx + 2} ${ty + 1} ${tz + 2} minecraft:bookshelf`,
    `fill ${tx - 1} ${ty} ${tz - 1} ${tx + 1} ${ty + 1} ${tz + 1} minecraft:air`,
    `setblock ${tx} ${ty} ${tz} minecraft:enchanting_table`,
  ]);
}

async function scenEnchantSword(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name, 'minecraft:enchanting_table');
  try {
    await placeBookshelfRing(rc);
    await H.waitFor(
      () => (bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z)) || {}).name === 'enchanting_table',
      { label: 'table restored' }
    );
    await H.waitFor(
      () => nearbyBookshelves(bot) >= 15,
      { label: '15 bookshelves visible', timeout: 8000 }
    );
    await rc.cmd(`give ${name} minecraft:diamond_sword 1`);
    await rc.cmd(`give ${name} minecraft:lapis_lazuli 16`);
    await addXp(rc, name, 40);
    await H.waitFor(() => bot.inventory.items().length >= 2, { label: 'enchant mats land' });
    await H.sleep(400);
    const block = bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z));
    const win = await bot.openEnchantmentTable(block);
    const props = {};
    const onData = (p) => {
      props[p.property] = p.value;
    };
    bot._client.on('craft_progress_bar', onData);
    await putStack(bot, win, 'diamond_sword', 0, 1);
    await H.waitFor(() => slotName(win.slots[0]) === 'diamond_sword', { label: 'sword in table' });
    await putStack(bot, win, 'lapis_lazuli', 1, 16);
    try {
      await H.waitFor(
        () => (props[2] === 30) || (win.enchantments && win.enchantments[2] && win.enchantments[2].level === 30),
        { label: 'cost2=30', timeout: 8000 }
      );
    } catch (e) {
      throw new Error(
        `${e.message} shelves=${nearbyBookshelves(bot)} slot0=${slotName(win.slots[0])} ` +
        `props=${JSON.stringify(props)} ench=${JSON.stringify(win.enchantments)}`
      );
    }
    await H.sleep(300);
    // The seed data slot BEFORE the enchant: `EnchantmentMenu` copies
    // `player.getEnchantmentSeed()` into it when it opens (`:76`) and writes the
    // NEW seed after a successful click (`:178`). The value is RNG, so only the
    // change is comparable — the offers are the function of it.
    const seedBefore = props[3];
    const lapisBefore = win.slots[1] ? win.slots[1].count : 0;
    const costs = [0, 1, 2].map((i) => (win.enchantments && win.enchantments[i] && win.enchantments[i].level) ?? props[i] ?? 0);
    const clues = [0, 1, 2].map((i) => {
      const e = win.enchantments && win.enchantments[i] && win.enchantments[i].expected;
      return {
        enchant: (e && e.enchant) ?? props[4 + i] ?? -1,
        level: (e && e.level) ?? props[7 + i] ?? -1,
      };
    });
    bot._client.write('enchant_item', { windowId: win.id, enchantment: 2 });
    await H.waitFor(
      () => isEnchanted(win.slots[0]) || isEnchanted(win.targetItem && win.targetItem()),
      { label: 'sword enchanted', timeout: 8000 }
    );
    await H.sleep(300);
    // Row 25: the enchanted item may not be enchanted again. Vanilla clears the
    // three costs (`slotsChanged` only offers for `isEnchantable`), so a second
    // click is refused: level, lapis and the item's enchantment list stay put.
    let costsZeroAfter = false;
    try {
      await H.waitFor(() => [0, 1, 2].every((i) => (props[i] ?? 0) === 0), { label: 'offers cleared', timeout: 5000 });
      costsZeroAfter = true;
    } catch (_) {}
    let seedRerolled = false;
    try {
      await H.waitFor(() => props[3] !== undefined && props[3] !== seedBefore, { label: 'seed rerolled', timeout: 5000 });
      seedRerolled = true;
    } catch (_) {}
    const seedAfter = props[3];
    const lapisBeforeRefusal = win.slots[1] ? win.slots[1].count : 0;
    const levelBeforeRefusal = bot.experience && bot.experience.level;
    const enchantedBefore = JSON.stringify((win.slots[0] || {}).nbt || (win.slots[0] || {}).components || null);
    bot._client.write('enchant_item', { windowId: win.id, enchantment: 2 });
    await H.sleep(500);
    const levelAfterRefusal = bot.experience && bot.experience.level;
    const lapisAfterRefusal = win.slots[1] ? win.slots[1].count : 0;
    const enchantedAfter = JSON.stringify((win.slots[0] || {}).nbt || (win.slots[0] || {}).components || null);
    // Take the enchanted sword out and put the second one in: the table offers
    // again, from the NEW seed (the reroll is what makes the offers change).
    const result = win.slots[0] || (win.targetItem && win.targetItem()) || null;
    // Close and reopen the table (vanilla `removed()` returns the item), then
    // put a BOW in: the offers come back, computed from the seed the enchant
    // left behind — a different item class, so the match cannot be the
    // enchanted sword.
    try { win.close(); } catch (_) {}
    await H.sleep(600);
    let secondItemOffers = false;
    let seedKept = false;
    try {
      await rc.cmd(`give ${name} minecraft:bow 1`);
      await H.sleep(400);
      const block2 = bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z));
      const win2 = await bot.openEnchantmentTable(block2);
      await putStack(bot, win2, 'bow', 0, 1);
      await H.waitFor(() => slotName(win2.slots[0]) === 'bow', { label: 'bow in table', timeout: 5000 });
      await H.waitFor(() => [0, 1, 2].some((i) => (props[i] ?? 0) > 0), { label: 'bow offers', timeout: 5000 });
      secondItemOffers = true;
      seedKept = props[3] === seedAfter;
      try { win2.close(); } catch (_) {}
    } catch (_) {}
    bot._client.removeListener('craft_progress_bar', onData);
    try { win.close(); } catch (_) {}
    return {
      cost2: costs[2],
      costsPositive: costs.map((c) => c > 0),
      cluesOk: clues.map((c) => c.enchant >= 0 && c.level >= 1),
      resultName: slotName(result),
      resultEnchanted: isEnchanted(result),
      costsZeroAfter,
      seedRerolled,
      refusalSpentNoLevel: levelBeforeRefusal === levelAfterRefusal,
      refusalSpentNoLapis: lapisBeforeRefusal === lapisAfterRefusal,
      refusalKeptEnchantments: enchantedBefore === enchantedAfter && isEnchanted(result),
      secondItemOffers,
      seedKeptForSecondItem: seedKept,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(800);
  }
}

async function scenSmithingNetherite(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name, 'minecraft:smithing_table');
  try {
    await rc.cmds([
      `give ${name} minecraft:netherite_upgrade_smithing_template 1`,
      `give ${name} minecraft:diamond_sword 1`,
      `give ${name} minecraft:netherite_ingot 1`,
    ]);
    await H.waitFor(() => bot.inventory.items().length >= 3, { label: 'smith mats land' });
    await H.sleep(400);
    try { bot.setControlState('sneak', false); } catch (_) {}
    const block = bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z));
    const win = await openBlockTimed(bot, block, 'smithing_table');
    await putStack(bot, win, 'netherite_upgrade_smithing_template', 0, 1);
    await putStack(bot, win, 'diamond_sword', 1, 1);
    await putStack(bot, win, 'netherite_ingot', 2, 1);
    await H.waitFor(
      () => slotName(win.slots[3]) === 'netherite_sword',
      { label: 'netherite result', timeout: 8000 }
    );
    const result = slotName(win.slots[3]);
    await bot.clickWindow(3, 0, 0);
    await H.sleep(300);
    await stowCursor(bot, win);
    try { win.close(); } catch (_) {}
    await H.sleep(400);
    const names = bot.inventory.items().map((i) => i.name);
    const carried = win.selectedItem ? win.selectedItem.name : null;
    return {
      result,
      hasNetherite: names.includes('netherite_sword') || carried === 'netherite_sword',
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(800);
  }
}

async function scenGrindstoneDisenchant(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name, 'minecraft:grindstone');
  try {
    // Floor-mounted grindstone so the click AABB sits on the stone platform
    // (`GrindstoneBlock` default is wall-attached).
    await rc.cmd(`setblock ${TABLE.x} ${TABLE.y} ${TABLE.z} minecraft:grindstone[face=floor,facing=north]`);
    await H.waitFor(
      () => (bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z)) || {}).name === 'grindstone',
      { label: 'floor grindstone' }
    );
    await rc.cmd(`give ${name} minecraft:diamond_sword[enchantments={sharpness:5}] 1`);
    await H.waitFor(() => bot.inventory.items().some((i) => i.name === 'diamond_sword'), { label: 'enchanted sword lands' });
    await H.sleep(400);
    const xpBefore = (bot.experience && (bot.experience.points ?? bot.experience.level)) || 0;
    const block = bot.blockAt(new H.Vec3(TABLE.x, TABLE.y, TABLE.z));
    const win = await openBlockTimed(bot, block, 'grindstone');
    await putStack(bot, win, 'diamond_sword', 0, 1);
    await H.waitFor(
      () => slotName(win.slots[2]) === 'diamond_sword',
      { label: 'grindstone result', timeout: 8000 }
    );
    const resultItem = win.slots[2];
    const result = slotName(resultItem);
    const resultEnchanted = isEnchanted(resultItem);
    await bot.clickWindow(2, 0, 0);
    await H.sleep(400);
    await stowCursor(bot, win);
    try { win.close(); } catch (_) {}
    await H.sleep(800);
    const xpAfter = (bot.experience && (bot.experience.points ?? bot.experience.level)) || 0;
    const orbs = xpOrbsNear(bot);
    return {
      result,
      resultEnchanted,
      xpAwarded: orbs > 0 || xpAfter > xpBefore,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(800);
  }
}

const SCENARIOS = {
  enchant_sword: scenEnchantSword,
  smithing_netherite: scenSmithingNetherite,
  grindstone_disenchant: scenGrindstoneDisenchant,
};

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
