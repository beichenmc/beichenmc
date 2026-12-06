// fall.js — fall damage from a 10-block drop; optional water-bucket clutch.
// Health is read via RCON `data get entity <name> Health` (authoritative
// server NBT — bot.health can be stale around teleports).
// Usage: node fall.js [host] [port] [rconPort] [rconPass] [clutch(0|1, default 1)]
const H = require('./lib/harness');

const SCENARIO = 'fall';
const NAME = 'BotFallA';

(async () => {
  const args = H.parseArgs();
  const wantClutch = process.argv[6] !== '0';
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check, approx } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 240000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    bots.push(bot);
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(2000);
    await rc.cmd('gamerule minecraft:keep_inventory true');
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    await rc.cmd(`effect give ${NAME} minecraft:instant_health 1 10`); // heal stale damage
    await H.sleep(1500);

    // --- 10-block fall ---
    // tp resets fall distance: feet leave y=211, land on y=200 top at y=201,
    // i.e. fallHeight=10 -> vanilla damage = 10 - 3 = 7.
    const hpBefore = await H.serverHealth(rc, NAME);
    metrics.fall_hp_before = hpBefore;
    await rc.cmd(`tp ${NAME} 8 211 8`);
    await H.waitFor(() => bot.entity.position.y <= 201.05, { timeout: 12000, interval: 50, label: 'landing' });
    await H.sleep(1200); // let the damage packet land
    const hpAfter = await H.serverHealth(rc, NAME);
    metrics.fall_hp_after = hpAfter;
    const dFall = hpBefore - hpAfter;
    metrics.fall_10_damage = Math.round(dFall * 100) / 100;
    metrics.fall_10_health_after = Math.round(hpAfter * 100) / 100;
    approx('fall_10_damage', dFall, 7, 2.5);

    // --- water bucket clutch (timing-sensitive; informational) ---
    if (wantClutch) {
      await rc.cmd(`effect give ${NAME} minecraft:instant_health 1 10`);
      await rc.cmd(`give ${NAME} minecraft:water_bucket 1`);
      await H.sleep(1200);
      const wb = bot.inventory.items().find((i) => i.name === 'water_bucket');
      check('clutch_has_bucket', !!wb, !!wb, true);
      if (wb) await bot.equip(wb, 'hand');
      await rc.cmd(`tp ${NAME} 10 220 10`);
      const tFall0 = Date.now();
      let placed = false;
      while (bot.entity.position.y > 203 && Date.now() - tFall0 < 6000) {
        if (bot.entity.position.y < 207 && !placed) {
          const feet = bot.entity.position.clone();
          try {
            await bot.lookAt(new H.Vec3(feet.x, 200.4, feet.z));
            H.useHeldItem(bot);
            placed = true;
          } catch {}
        }
        await H.sleep(60);
      }
      await H.sleep(2500);
      const hpC = await H.serverHealth(rc, NAME);
      metrics.clutch_health = Math.round(hpC * 100) / 100;
      const feetBlock = (bot.blockAt(new H.Vec3(Math.floor(bot.entity.position.x), Math.floor(bot.entity.position.y), Math.floor(bot.entity.position.z))) || {}).name;
      metrics.clutch_in_water = feetBlock === 'water' ? 1 : 0;
      check('clutch_survives_or_lands', bot.isAlive, bot.isAlive, true);
      await rc.cmd('fill 5 201 5 15 201 15 minecraft:air');
      await H.sleep(800);
    }
    await rc.cmd('gamerule minecraft:natural_health_regeneration true');

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
