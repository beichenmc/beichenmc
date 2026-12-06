// inventory.js — give / move / click / equip-armor / drop / pickup.
// Usage: node inventory.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'inventory';
const NAME = 'BotInvA';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 170000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    bots.push(bot);
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(1500);

    // --- give + count ---
    await rc.cmd(`give ${NAME} minecraft:diamond 10`);
    await rc.cmd(`give ${NAME} minecraft:iron_ingot 5`);
    await H.sleep(1000);
    const count = (n) => bot.inventory.items().filter((i) => i.name === n).reduce((a, i) => a + i.count, 0);
    metrics.give_diamond = count('diamond');
    metrics.give_iron = count('iron_ingot');
    check('give_diamond_10', count('diamond') === 10, count('diamond'), 10);
    check('give_iron_5', count('iron_ingot') === 5, count('iron_ingot'), 5);

    // --- moveSlotItem preserves stack ---
    const dia = bot.inventory.items().find((i) => i.name === 'diamond');
    const srcSlot = dia.slot;
    await bot.moveSlotItem(srcSlot, 10);
    await H.sleep(500);
    const diaAfter = bot.inventory.items().find((i) => i.name === 'diamond');
    metrics.move_slot = diaAfter.slot;
    check('move_slot_changed', diaAfter.slot === 10, diaAfter.slot, 10);
    check('move_count_preserved', count('diamond') === 10, count('diamond'), 10);

    // --- clickWindow pickup + place ---
    await rc.cmd(`give ${NAME} minecraft:gold_ingot 3`);
    await H.sleep(800);
    const gold = bot.inventory.items().find((i) => i.name === 'gold_ingot');
    await bot.clickWindow(gold.slot, 0, 0);
    await H.sleep(300);
    check('click_pickup_selected', bot.inventory.selectedItem && bot.inventory.selectedItem.name === 'gold_ingot',
      bot.inventory.selectedItem && bot.inventory.selectedItem.name, 'gold_ingot');
    await bot.clickWindow(20, 0, 0);
    await H.sleep(500);
    const goldAfter = bot.inventory.items().find((i) => i.name === 'gold_ingot');
    check('click_place_slot20', goldAfter && goldAfter.slot === 20 && goldAfter.count === 3,
      goldAfter && `${goldAfter.count}@${goldAfter.slot}`, '3@20');
    metrics.click_slot = goldAfter ? goldAfter.slot : -1;

    // --- equip armor ---
    await rc.cmd(`give ${NAME} minecraft:diamond_chestplate 1`);
    await H.sleep(800);
    const chest = bot.inventory.items().find((i) => i.name === 'diamond_chestplate');
    await bot.equip(chest, 'torso');
    await H.sleep(500);
    const torso = bot.inventory.slots[6];
    check('equip_chestplate', torso && torso.name === 'diamond_chestplate', torso && torso.name, 'diamond_chestplate');
    metrics.armor_torso = torso ? torso.name : 'null';

    // --- drop (tossStack) removes from inv + spawns item entity ---
    // `clear` first AND assert the count is exactly 5: earlier platform
    // pickups or a prior run's leftover drops can otherwise merge into the
    // tossed stack (vanilla merges within 0.5 blocks), so the walk-back
    // pickup would count 10 instead of 5.
    await rc.cmd(`clear ${NAME}`);
    await rc.cmd('kill @e[type=item]'); // clean slate on vanilla (no-op on ours)
    await rc.cmd(`give ${NAME} minecraft:iron_ingot 5`);
    await H.sleep(900);
    const iron = bot.inventory.items().find((i) => i.name === 'iron_ingot');
    check('re_give_iron_5', count('iron_ingot') === 5, count('iron_ingot'), 5);
    await bot.tossStack(iron);
    await H.sleep(1200);
    check('drop_removed_from_inv', count('iron_ingot') === 0, count('iron_ingot'), 0);
    const drops = Object.values(bot.entities).filter((e) => e.name === 'item' || e.name === 'item_stack');
    check('drop_entity_spawned', drops.length >= 1, drops.length, '>=1');
    metrics.drop_entities = drops.length;

    // --- walk onto drop (tp) and verify pickup ---
    // The 40-tick thrower pickup delay means a single 3s wait can read before
    // the pickup lands; wait for the count with a retry loop. Pick the drop
    // NEAREST the bot (not drops[0]): leftover drops from earlier scenarios
    // share this world and drops[0] may be a stale far-away entity.
    if (drops.length > 0) {
      const nearest = drops.slice().sort((a, b) =>
        a.position.distanceTo(bot.entity.position) - b.position.distanceTo(bot.entity.position))[0];
      const dp = nearest.position;
      await rc.cmd(`tp ${NAME} ${dp.x.toFixed(1)} ${(dp.y + 0.5).toFixed(1)} ${dp.z.toFixed(1)}`);
      let guard = 0;
      while (count('iron_ingot') !== 5 && guard < 8) {
        await H.sleep(1000);
        guard++;
      }
    }
    metrics.pickup_iron = count('iron_ingot');
    check('pickup_back_in_inv', count('iron_ingot') === 5, count('iron_ingot'), 5);

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
