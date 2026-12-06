// ghast_smoke.js — live smoke for the ghast slice: a summoned ghast charges
// and shoots `minecraft:fireball` (LargeFireball) entities that the client
// sees, and the bot takes damage.
// Usage: node ghast_smoke.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'ghast_smoke';
const NAME = 'BotGhast';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {
    fireball_spawns: 0,
    fireball_positions: [],
    bot_health_start: 20,
    bot_health_end: 20,
    damage_taken: 0,
  };
  let bot;
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  const bail = setTimeout(() => fail('global timeout'), 120000);
  try {
    bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(1500);

    bot.on('entitySpawn', (e) => {
      if (e && e.name === 'fireball') {
        metrics.fireball_spawns++;
        const p = [+e.position.x.toFixed(2), +e.position.y.toFixed(2), +e.position.z.toFixed(2)];
        metrics.fireball_positions.push(p);
        console.log('SMOKE fireball spawn', JSON.stringify(p));
      }
    });
    bot.on('entityHurt', (e) => {
      if (e === bot.entity) console.log('SMOKE bot hurt, health', bot.health);
    });

    // The ghast needs the bot as its target: within 64 blocks, line of
    // sight, and |dy| <= 4 for the target filter (Ghast).
    await rc.cmd('summon minecraft:ghast 10 203 0');
    console.log('SMOKE ghast summoned at 10 203 0');
    metrics.bot_health_start = bot.health;

    const t0 = Date.now();
    while (Date.now() - t0 < 60000) {
      metrics.bot_health_end = bot.health;
      if (metrics.fireball_spawns > 0 && bot.health < metrics.bot_health_start) break;
      await H.sleep(250);
    }
    metrics.bot_health_end = bot.health;
    metrics.damage_taken = Math.round((metrics.bot_health_start - bot.health) * 100) / 100;

    check('fireball_spawned_by_ghast', metrics.fireball_spawns > 0, metrics.fireball_spawns, '>=1');
    check('bot_took_damage', metrics.damage_taken > 0, metrics.damage_taken, '>0');
    console.log('SMOKE metrics', JSON.stringify(metrics));
    H.finish(SCENARIO, args, rows, metrics);
    clearTimeout(bail);
    bot.quit();
    process.exit(rows.some((r) => !r.pass) ? 1 : 0);
  } catch (e) {
    clearTimeout(bail);
    if (bot) bot.quit();
    fail(e.stack || e.message);
  }
})();
