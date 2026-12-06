// villager_smoke.js — live smoke for the M6 villager trading path: a real
// mineflayer client opens a librarian's MerchantMenu (OpenScreen +
// ClientboundMerchantOffers), selects the trade (ServerboundSelectTrade) and
// takes the result, and RCON confirms the server-side state: paper consumed,
// emerald received, offer `uses` bumped.
//
// Usage: node villager_smoke.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'villager_smoke';
const NAME = 'BotTrader';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 180000);
  let bot;
  try {
    bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(1000);
    await rc.cmd(`clear ${NAME}`);
    await rc.cmd(`give ${NAME} minecraft:paper 24`);
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    // Leftovers from earlier runs would otherwise share the platform
    // (the tag form is the vanilla cleanup; only smoke villagers match).
    await rc.cmd('kill @e[type=minecraft:villager,tag=smoke]').catch(() => {});
    await H.sleep(200);
    // NoAI keeps the villager in reach; explicit Offers skip trade rolling.
    await rc.cmd('summon minecraft:villager 2.5 201 0.5 {NoAI:1b,Tags:["smoke"],'
      + 'VillagerData:{type:"minecraft:plains",profession:"minecraft:librarian",level:1},'
      + 'Offers:{Recipes:[{buy:{id:"minecraft:paper",count:24},'
      + 'sell:{id:"minecraft:emerald",count:1},maxUses:12,xp:7}]}}');

    const villager = await H.waitFor(() => Object.values(bot.entities).find(
      (e) => e && e.name === 'villager' && e.position
        && e.position.distanceTo(bot.entity.position) < 6), { timeout: 15000, label: 'villager entity' });
    check('villager.seen', !!villager, !!villager, true);

    const win = await bot.openVillager(villager);
    const trades = win.trades || [];
    metrics.trades = trades.length;
    check('menu.offers', trades.length === 1, trades.length, 1);
    const t0 = trades[0] || {};
    const inName = t0.inputItem1 && t0.inputItem1.name;
    const outName = t0.outputItem && t0.outputItem.name;
    check('menu.offer_input', inName === 'paper', inName, 'paper');
    check('menu.offer_output', outName === 'emerald', outName, 'emerald');

    await bot.trade(win, 0, 1);
    await H.sleep(500);
    win.close();
    await H.sleep(800);

    const paper = bot.inventory.items().reduce((n, s) => n + (s && s.name === 'paper' ? s.count : 0), 0);
    const emerald = bot.inventory.items().reduce((n, s) => n + (s && s.name === 'emerald' ? s.count : 0), 0);
    // Server-side readout of the mutated offer + villager XP
    // (`/data get entity <eid> Xp` / `Offers.Recipes[0].uses`).
    const uses = await rc.cmd(`data get entity ${villager.id} Offers.Recipes[0].uses`);
    const xp = await rc.cmd(`data get entity ${villager.id} Xp`);
    metrics.rcon = { paper, emerald, uses, xp };
    check('trade.paper_consumed', paper === 0, paper, '0 paper');
    check('trade.emerald_received', emerald === 1, emerald, '1 emerald');
    check('trade.offer_uses', /: 1$/.test(uses.trim()), uses.trim(), 'uses 1');
    check('trade.villager_xp', /: 7$/.test(xp.trim()), xp.trim(), 'Xp 7');
  } catch (e) {
    check('exception', false, String((e && e.message) || e), 'no exception');
  } finally {
    // `EntitySelectorOptions`' tag option: only the smoke villagers die.
    await rc.cmd('kill @e[type=minecraft:villager,tag=smoke]').catch(() => {});
    if (bot) bot.quit();
  }
  H.finish(SCENARIO, args, rows, metrics);
})();
