// anvil_diff.js — anvil behaviour diff: beichenmc vs the vanilla oracle.
//
// For each scenario the script connects a mineflayer 26.1 bot to BOTH servers,
// opens a real anvil via right-click, places inputs, reads the anvil's
// computed result (result slot item + `craft_progress_bar` cost), takes it,
// and records the XP level drain. The per-server rows are then compared —
// the oracle's row IS the expected value.
//
// Usage:
//   node anvil_diff.js [scenarios...]
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25650:25750:smoke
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
let OURS = { host: '127.0.0.1', port: 25650, rconPort: 25750, rconPass: 'smoke' };
let BOTNAME = 'AnvD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else only.push(argv[i]);
}

const ANVIL_POS = { x: 1, y: 201, z: 0 };

// Scenario = gives (vanilla give syntax, component-bearing items) → anvil
// inputs (left/right = Nth given stack by order) → optional rename.
// Empty `right` means a single input (repair material or rename).
const SCENARIOS = {
  sword_sword_merge: {
    gives: ['diamond_sword[damage=800]', 'diamond_sword[damage=800]'],
    left: 'diamond_sword', right: 'diamond_sword',
  },
  sword_sharp5_book: {
    gives: ['diamond_sword', 'enchanted_book[stored_enchantments={sharpness:5}]'],
    left: 'diamond_sword', right: 'enchanted_book',
  },
  sword_smite5_book: {
    gives: ['diamond_sword', 'enchanted_book[stored_enchantments={smite:5}]'],
    left: 'diamond_sword', right: 'enchanted_book',
  },
  sharp3_upgrade_to_4: {
    gives: ['diamond_sword[enchantments={sharpness:3}]', 'enchanted_book[stored_enchantments={sharpness:3}]'],
    left: 'diamond_sword', right: 'enchanted_book',
  },
  book_merge_sharp5: {
    gives: ['enchanted_book[stored_enchantments={sharpness:4}]', 'enchanted_book[stored_enchantments={sharpness:4}]'],
    left: 'enchanted_book', right: 'enchanted_book',
  },
  incompatible_all: {
    gives: ['diamond_sword[enchantments={sharpness:5}]', 'enchanted_book[stored_enchantments={bane_of_arthropods:5}]'],
    left: 'diamond_sword', right: 'enchanted_book',
  },
  plain_book_left_rejected: {
    // `EnchantmentHelper.canStoreEnchantments` gate — plain book has no
    // stored_enchantments component, so createResult must leave it empty.
    gives: ['book', 'enchanted_book[stored_enchantments={sharpness:5}]'],
    left: 'book', right: 'enchanted_book',
  },
  rename_only: {
    gives: ['diamond_sword'],
    left: 'diamond_sword', right: null,
    rename: 'Muramasa',
  },
  repair_cost_tax: {
    gives: ['diamond_sword[repair_cost=7]', 'enchanted_book[stored_enchantments={sharpness:1}]'],
    left: 'diamond_sword', right: 'enchanted_book',
  },
  diamond_repair_material: {
    gives: ['diamond_sword[damage=800]', 'diamond'],
    left: 'diamond_sword', right: 'diamond',
  },
  iron_pick_iron_ingot: {
    gives: ['iron_pickaxe[damage=200]', 'iron_ingot'],
    left: 'iron_pickaxe', right: 'iron_ingot',
  },
  shield_planks: {
    gives: ['shield[damage=150]', 'oak_planks'],
    left: 'shield', right: 'oak_planks',
  },
};

function itemRow(item) {
  if (!item) return null;
  const out = { name: item.name, count: item.count };
  if (item.nbt) out.nbt = JSON.stringify(item.nbt);
  if (item.components) {
    // `damage:0` and `repair_cost:0` are defaults — vanilla omits the
    // component when it equals the default, ours may still emit it.
    // Normalize both away so the comparison is on semantic content.
    const comps = item.components.filter(
      (c) => !((c.type === 'damage' || c.type === 'repair_cost') && c.data === 0)
    );
    out.components = JSON.stringify(comps);
  }
  return out;
}

/// Open the anvil at `ANVIL_POS`, retrying the click.
///
/// `openAnvil` is `openBlock` (a `block_place` click) + `once(bot, 'windowOpen')`
/// with no timeout of its own; when the click is dropped the promise hangs until
/// the caller's wrapper gives up. Drop causes seen on the shared oracle: the
/// anvil chunk was unloaded while the server was empty, and the client had not
/// received the re-placed block yet. Idempotent per attempt: re-assert the
/// block, wait for the client to SEE it, look at it, then click.
async function openAnvilRetry(bot, rc, attempts = 3) {
  let lastErr = null;
  for (let i = 0; i < attempts; i++) {
    if (i > 0) {
      await rc.cmd(`setblock ${ANVIL_POS.x} ${ANVIL_POS.y} ${ANVIL_POS.z} minecraft:air`).catch(() => {});
      await rc.cmd(`setblock ${ANVIL_POS.x} ${ANVIL_POS.y} ${ANVIL_POS.z} minecraft:anvil`).catch(() => {});
      // The client must have the block before the click raycast can target it.
      await H.waitFor(
        () => (bot.blockAt(new H.Vec3(ANVIL_POS.x, ANVIL_POS.y, ANVIL_POS.z)) || {}).name === 'anvil',
        { label: `anvil re-placed (attempt ${i + 1})`, timeout: 8000 }
      ).catch(() => {});
    }
    const block = bot.blockAt(new H.Vec3(ANVIL_POS.x, ANVIL_POS.y, ANVIL_POS.z));
    if (!block || block.name !== 'anvil') continue;
    // Close any window an earlier attempt opened late, so `currentWindow` is clean.
    try { if (bot.currentWindow) bot.closeWindow(bot.currentWindow); } catch (_) { /* none */ }
    try {
      return await Promise.race([
        bot.openAnvil(block),
        new Promise((_, rej) => setTimeout(() => rej(new Error('windowOpen timeout')), 8000)),
      ]);
    } catch (e) {
      lastErr = e;
      console.log(`   note: anvil open attempt ${i + 1} failed (${e.message}); retrying`);
      if (process.env.ANVIL_DEBUG === '1') {
        const b = bot.blockAt(new H.Vec3(ANVIL_POS.x, ANVIL_POS.y, ANVIL_POS.z));
        console.log('   debug block=' + (b && b.name) +
          ' pos=' + JSON.stringify(bot.entity.position) +
          ' currentWindow=' + (bot.currentWindow ? bot.currentWindow.type + '#' + bot.currentWindow.id : 'none') +
          ' held=' + (bot.heldItem ? bot.heldItem.name : 'none') +
          ' entities=' + Object.values(bot.entities).filter((x) => x && x.name !== 'player').map((x) => x.name).slice(0, 8).join(','));
        try { bot._client.write('close_window', { windowId: bot.currentWindow ? bot.currentWindow.id : 0 }); } catch (_) {}
      }
      await H.sleep(500);
    }
  }
  throw new Error(`anvil window never opened: ${lastErr && lastErr.message}`);
}

// Run one scenario on one endpoint; returns the comparable row.
async function runScenario(ep, scenName, scen) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const name = BOTNAME;
  // Vanilla renamed the xp command to `experience` in 1.21; ours exposes
  // the `xp` alias. Try the modern form first, fall back on parse errors.
  async function addXp(levels) {
    const r = await rc.cmd(`experience add ${name} ${levels} levels`).catch(() => null);
    if (r === null || /error|unknown|Syntax|incorrect/i.test(r)) {
      await rc.cmd(`xp add ${name} ${levels} levels`).catch(() => {});
    }
  }
  await rc.cmd(`gamemode survival ${name}`).catch(() => {});
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  try {
    // tp must come after spawn — the player entity doesn't exist before.
    await rc.cmd(`tp ${name} 0.5 201 0.5`);
    // Wait until the bot's physics position reflects the tp — activating the
    // anvil from the pre-tp position is out of reach and silently ignored.
    await H.waitFor(
      () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,
      { label: 'tp landed' }
    );
    // Platform + a fresh anvil only now: vanilla unloads the spawn chunk
    // while the server is empty, and `fill`/`setblock` into an unloaded chunk
    // fails ("That position is not loaded"). A fresh anvil per scenario also
    // undoes the previous scenario's damage roll.
    await H.setupPlatform(rc, [name]);
    await rc.cmds([
      `setblock ${ANVIL_POS.x} ${ANVIL_POS.y} ${ANVIL_POS.z} minecraft:air`,
      `setblock ${ANVIL_POS.x} ${ANVIL_POS.y} ${ANVIL_POS.z} minecraft:anvil`,
      `gamemode survival ${name}`,
    ]);
    await H.waitFor(
      () => (bot.blockAt(new H.Vec3(ANVIL_POS.x, ANVIL_POS.y, ANVIL_POS.z)) || {}).name === 'anvil',
      { label: 'anvil placed' }
    );
    // `clear` in setupPlatform ran before the player existed (no-op); wipe
    // again now or items from the previous scenario leak into `put` reads.
    await rc.cmd(`clear ${name}`);
    for (const g of scen.gives) await rc.cmd(`give ${name} ${g} 1`);
    await addXp(50);
    await H.waitFor(() => bot.inventory.items().length >= scen.gives.length, { label: 'gives land' });
    await H.sleep(400);

    // Open the anvil with retries. `bot.openAnvil` waits for `windowOpen`,
    // which never arrives when the block_place click is dropped (the anvil was
    // set in a chunk the client has not received yet, or the entity is a tick
    // behind the tp). Vanilla opens on the click's own tick, so a silent drop
    // is a harness race, not a server result: re-place the anvil, re-face it and
    // click again. Repeated failure still throws, so a real server bug (no
    // window ever) keeps failing the row.
    const anvil = await openAnvilRetry(bot, rc);
    if (!String(anvil.type).startsWith('minecraft:anvil')) {
      throw new Error(`opened ${anvil.type}, not an anvil`);
    }

    const costs = [];
    const onData = (p) => {
      // nmp names the field `windowId` (the container window id).
      if ((p.windowId ?? p.containerId) === anvil.id) costs.push({ property: p.property, value: p.value });
    };
    bot._client.on('craft_progress_bar', onData);

    async function put(itemName, dest) {
      const it = bot.inventory.items().find((i) => i.name === itemName);
      if (!it) throw new Error(`no ${itemName} in inventory`);
      await bot.transfer({
        window: anvil,
        itemType: it.type,
        metadata: null,
        count: 1,
        nbt: null,
        sourceStart: anvil.inventoryStart,
        sourceEnd: anvil.inventoryEnd,
        destStart: dest,
        destEnd: dest + 1,
      });
    }
    await put(scen.left, 0);
    if (scen.right) await put(scen.right, 1);
    if (scen.rename) {
      bot._client.write('name_item', { name: scen.rename });
    }
    // `createResult` fires server-side per input change and pushes the cost
    // through `craft_progress_bar` property 0 — wait for that data packet
    // (not a fixed sleep) before reading the result slot. Rejected ops also
    // emit property 0 (value 0), so this settles empty results too.
    try {
      await H.waitFor(() => costs.some((c) => c.property === 0), { label: 'cost data', timeout: 8000 });
    } catch (_) {}
    await H.sleep(300);

    const resultSlot = anvil.slots[2] || null;
    const cost = costs.filter((c) => c.property === 0).pop()?.value ?? 0;

    // Take the result only when it exists and we can afford it; the level
    // drain is part of the compared row. The taken item itself is NOT
    // compared (cursor/inventory reads are unreliable) — `result` already
    // carries the vanilla computation.
    let xpBefore = bot.experience.level ?? 0;
    let xpAfter = xpBefore;
    if (resultSlot && cost <= xpBefore) {
      await bot.clickWindow(2, 0, 0);
      await H.sleep(400);
      xpAfter = bot.experience.level ?? 0;
    }
    bot._client.removeListener('craft_progress_bar', onData);
    try { anvil.close(); } catch (_) {}
    return {
      result: itemRow(resultSlot),
      cost,
      xpDrain: xpBefore - xpAfter,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(300);
  }
}

function rowEqual(a, b) {
  return JSON.stringify(a.result) === JSON.stringify(b.result)
    && a.cost === b.cost
    && a.xpDrain === b.xpDrain;
}

async function main() {
  const names = only.length ? only : Object.keys(SCENARIOS);
  const rows = [];
  let bad = 0;
  for (const n of names) {
    const scen = SCENARIOS[n];
    if (!scen) { console.log('unknown scenario', n); bad++; continue; }
    let oracle, ours, err = null;
    try { oracle = await runScenario(ORACLE, n, scen); }
    catch (e) { err = `oracle: ${e.message}`; }
    if (!err) {
      try { ours = await runScenario(OURS, n, scen); }
      catch (e) { err = `ours: ${e.message}`; }
    }
    if (err) {
      bad++;
      rows.push({ scenario: n, error: err });
      console.log(` FAIL ${n}: ${err}`);
      continue;
    }
    const same = rowEqual(oracle, ours);
    if (!same) bad++;
    const diff = same ? '' : `  ORACLE ${JSON.stringify(oracle)}\n  OURS   ${JSON.stringify(ours)}`;
    console.log(` ${same ? ' OK ' : 'DIFF'} ${n}: result=${JSON.stringify(oracle.result)} cost=${oracle.cost} xpDrain=${oracle.xpDrain}${diff ? '\n' + diff : ''}`);
    rows.push({ scenario: n, same, oracle, ours });
  }
  console.log(`\n${names.length - bad}/${names.length} scenarios identical`);
  const decode = H.decodeSummary();
  if (decode.count > 0) console.log('client decode errors:', JSON.stringify(decode));
  process.exit(bad === 0 && decode.count === 0 ? 0 : 1);
}

main().catch((e) => { console.error(e); process.exit(1); });
