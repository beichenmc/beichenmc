// villager_golem_probe.js — live probe: three villagers that slept at night,
// a single zombie at their beds, a real client for Paper's activation range.
// Usage: node villager_golem_probe.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'villager_golem_probe';
const NAME = 'BotGolem';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const timer = setTimeout(() => { console.error('FAIL global timeout'); process.exit(1); }, 180000);
  let bot;
  const seen = (name) => Object.values(bot.entities).filter(
    (e) => e && e.name === name && e.position && e.id !== bot.entity.id);
  const cmd = (c) => rc.cmd(c).catch((e) => `ERR ${e.message}`);
  try {
    bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await rc.cmd(`gamemode creative ${NAME}`);
    await H.sleep(1000);
    for (const sel of ['minecraft:villager', 'minecraft:zombie', 'minecraft:iron_golem']) {
      metrics[`purge_${sel}`] = await cmd(`kill @e[type=${sel}]`);
    }
    for (const [x, z] of [[2, 3], [4, 3], [6, 3]]) {
      await cmd(`setblock ${x} 201 ${z} minecraft:red_bed[part=head,facing=north]`);
      await cmd(`setblock ${x} 201 ${z - 1} minecraft:red_bed[part=foot,facing=north]`);
    }
    for (const x of [2, 4, 6]) {
      await cmd(`summon minecraft:villager ${x} 201 6 {Tags:["smoke"],`
        + 'VillagerData:{type:"minecraft:plains",profession:"minecraft:none",level:1}}');
    }
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await cmd('time set 13000');
    await H.sleep(9000);
    const asleep = seen('villager').filter((v) => v.position.y > 201.4).length;
    check('sleep.on_bed', asleep === 3, asleep, 3);
    await cmd('time set 6000');
    await H.sleep(2500);
    const awake = seen('villager').filter((v) => v.position.y < 201.4).length;
    check('wake.woke_up', awake === 3, awake, 3);

    // The zombie lands at the bed row so all three are inside the 8-block
    // sensor radius and stay clustered (the 10-block golem box).
    await cmd('summon minecraft:zombie 4 201 9');
    let golem = false;
    for (let i = 0; i < 16 && !golem; i++) {
      await H.sleep(1200);
      golem = seen('iron_golem').length > 0;
    }
    const nearby = seen('villager').map((v) => `${v.position.x.toFixed(1)},${v.position.y.toFixed(1)},${v.position.z.toFixed(1)}`);
    check('panic.golem_spawned', golem, seen('iron_golem').length, '>= 1 iron golem');
    metrics.villagers = nearby;
    metrics.golems = seen('iron_golem').length;
  } catch (e) {
    check('exception', false, String((e && e.message) || e), 'no exception');
  } finally {
    await cmd('kill @e[type=minecraft:villager]');
    await cmd('kill @e[type=minecraft:zombie]');
    await cmd('kill @e[type=minecraft:iron_golem]');
    if (bot) bot.quit();
  }
  clearTimeout(timer);
  H.finish(SCENARIO, args, rows, metrics);
})();
