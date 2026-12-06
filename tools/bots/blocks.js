// blocks.js — dig / place / tool-timing behavior.
// Bot digs a dirt block (item must drop & be picked up), places cobblestone
// (blockAt must show it), and breaks dirt with shovel vs hand (timing).
// Usage: node blocks.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'blocks';
const NAME = 'BotBlocksA';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check, approx } = H.checks();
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
    await rc.cmd('gamerule minecraft:keep_inventory true');

    // --- 1. dig dirt with hand, verify drop + pickup ---
    await rc.cmd('setblock 1 200 1 minecraft:dirt');
    await H.sleep(900);
    const target = bot.blockAt(new H.Vec3(1, 200, 1));
    check('dig_target_is_dirt', target && target.name === 'dirt', target && target.name, 'dirt');
    const expectedMs = bot.digTime(target);
    metrics.dig_hand_expected_ms = Math.round(expectedMs);
    const t0 = Date.now();
    await bot.dig(target);
    const digMs = Date.now() - t0;
    metrics.dig_hand_ms = digMs;
    await H.sleep(400);
    const dug = bot.blockAt(new H.Vec3(1, 200, 1));
    check('dig_hand_removed_block', !dug || dug.name === 'air', dug && dug.name, 'air');
    approx('dig_hand_time', digMs, expectedMs, Math.max(1500, expectedMs * 0.75));
    // walk onto the drop so pickup happens, then verify inventory
    await rc.cmd(`tp ${NAME} 1 201 1`);
    await H.sleep(2500);
    const dirtCount = bot.inventory.items()
      .filter((i) => i.name === 'dirt').reduce((n, i) => n + i.count, 0);
    metrics.dig_hand_picked_up = dirtCount;
    check('dig_hand_item_picked_up', dirtCount >= 1, dirtCount, '>=1');

    // --- 2. place cobblestone, verify via blockAt ---
    await rc.cmd(`give ${NAME} minecraft:cobblestone 8`);
    await H.sleep(900);
    const cob = bot.inventory.items().find((i) => i.name === 'cobblestone');
    check('place_have_cobble', !!cob, !!cob, true);
    await bot.equip(cob, 'hand');
    const ref = bot.blockAt(new H.Vec3(2, 200, 0));
    await bot.placeBlock(ref, new H.Vec3(0, 1, 0));
    await H.sleep(800);
    const placed = bot.blockAt(new H.Vec3(2, 201, 0));
    check('place_cobble_present', placed && placed.name === 'cobblestone', placed && placed.name, 'cobblestone');
    metrics.place_dest = placed ? placed.name : 'null';

    // --- 3. correct tool (shovel) vs hand on dirt ---
    await rc.cmd(`give ${NAME} minecraft:diamond_shovel 1`);
    await H.sleep(900);
    await rc.cmd('setblock 3 200 3 minecraft:dirt');
    await H.sleep(900);
    const shovel = bot.inventory.items().find((i) => i.name === 'diamond_shovel');
    await bot.equip(shovel, 'hand');
    const tShovel = bot.blockAt(new H.Vec3(3, 200, 3));
    const expShovel = bot.digTime(tShovel);
    metrics.dig_shovel_expected_ms = Math.round(expShovel);
    const s0 = Date.now();
    await bot.dig(tShovel);
    const shovelMs = Date.now() - s0;
    metrics.dig_shovel_ms = shovelMs;
    approx('dig_shovel_time', shovelMs, expShovel, Math.max(1500, expShovel * 0.75));
    check('shovel_faster_than_hand', shovelMs < digMs, { shovelMs, handMs: digMs }, 'shovelMs<handMs');

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
