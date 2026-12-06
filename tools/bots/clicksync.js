// clicksync.js — P4 scripted click sequences: pickup/place, shift-click tool,
// shift-click armor, offhand SWAP roundtrip, number-key SWAP. Prints final
// window-0 contents (slot->name x count) for oracle-vs-ours comparison.
// Usage: node clicksync.js [host] [port] [rconPort] [rconPass] [botName]
const H = require('./lib/harness');

(async () => {
  const args = H.parseArgs();
  const NAME = process.argv[6] || 'ClickSync';
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 120000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(1200);
    await rc.cmd(`clear ${NAME}`);
    await H.sleep(400);
    // Fill the hotbar (slots 36..44) with cobble so shift-click targets the
    // SAME source slot on both servers (give order → first free slot would
    // otherwise differ after the first divergence).
    for (let i = 0; i < 9; i++) await rc.cmd(`give ${NAME} minecraft:cobblestone 1`);
    await H.sleep(700);
    const dump = (label) => {
      const slots = {};
      for (const it of bot.inventory.items()) slots[it.slot] = `${it.name}x${it.count}`;
      console.log(label, JSON.stringify(slots));
    };
    // 1. pickup + place: gold to slot 20
    await rc.cmd(`give ${NAME} minecraft:gold_ingot 3`);
    await H.sleep(700);
    let gold = bot.inventory.items().find((i) => i.name === 'gold_ingot');
    await bot.clickWindow(gold.slot, 0, 0);
    await H.sleep(300);
    await bot.clickWindow(20, 0, 0);
    await H.sleep(400);
    dump('after-pickup-place');
    // 2. shift-click pickaxe from hotbar
    await rc.cmd(`give ${NAME} minecraft:diamond_pickaxe 1`);
    await H.sleep(700);
    let pick = bot.inventory.items().find((i) => i.name === 'diamond_pickaxe');
    await bot.clickWindow(pick.slot, 0, 1);
    await H.sleep(400);
    dump('after-shift-pickaxe');
    // 3. shift-click helmet + chestplate
    await rc.cmd(`give ${NAME} minecraft:diamond_helmet 1`);
    await rc.cmd(`give ${NAME} minecraft:diamond_chestplate 1`);
    await H.sleep(700);
    let helm = bot.inventory.items().find((i) => i.name === 'diamond_helmet');
    await bot.clickWindow(helm.slot, 0, 1);
    await H.sleep(400);
    let chest = bot.inventory.items().find((i) => i.name === 'diamond_chestplate');
    await bot.clickWindow(chest.slot, 0, 1);
    await H.sleep(400);
    dump('after-shift-armor');
    // 4. offhand swap roundtrip (shield): mineflayer's Window model doesn't
    // know button 40, so send the raw container_click (mode 2, button 40).
    await rc.cmd(`give ${NAME} minecraft:shield 1`);
    await H.sleep(700);
    let shield = bot.inventory.items().find((i) => i.name === 'shield');
    bot._client.write('container_click', {
      windowId: 0, stateId: bot.inventory.stateId ?? 1, slot: shield.slot,
      mouseButton: 40, mode: 2, changedSlots: {}, carriedItem: null,
    });
    await H.sleep(400);
    dump('after-swap-offhand');
    bot._client.write('container_click', {
      windowId: 0, stateId: bot.inventory.stateId ?? 1, slot: shield.slot,
      mouseButton: 40, mode: 2, changedSlots: {}, carriedItem: null,
    });
    await H.sleep(400);
    dump('after-swap-back');
    // 5. number-key swap: sword <-> hotbar 0
    await rc.cmd(`give ${NAME} minecraft:diamond_sword 1`);
    await H.sleep(700);
    let sword = bot.inventory.items().find((i) => i.name === 'diamond_sword');
    await bot.clickWindow(sword.slot, 0, 2);
    await H.sleep(400);
    dump('after-number-swap');
    console.log('DONE clicksync');
    bot.end();
    process.exit(0);
  } catch (e) { console.error('FATAL', e); process.exit(2); }
})();
