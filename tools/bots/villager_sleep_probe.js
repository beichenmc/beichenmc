// villager_sleep_probe.js — live probe: does the villager claim the bed and
// actually sleep? Reads the bed's `occupied` property + the body's y (the
// `setPosToBed` snap at bed + 0.6875) through a real client.
// Usage: node villager_sleep_probe.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'villager_sleep_probe';
const NAME = 'BotSleep';
const BED = { x: 2, y: 201, z: 3 };

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const timer = setTimeout(() => { console.error('FAIL global timeout'); process.exit(1); }, 180000);
  let bot;
  const cmd = (c) => rc.cmd(c).catch((e) => `ERR ${e.message}`);
  const seen = (name) => Object.values(bot.entities).filter(
    (e) => e && e.name === name && e.position && e.id !== bot.entity.id);
  try {
    bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await rc.cmd(`gamemode creative ${NAME}`);
    await H.sleep(1000);
    await cmd('kill @e[type=minecraft:villager]');
    // The bed row of the earlier probes is reused: only (re)place when the
    // head half is not already a bed.
    const head = bot.blockAt(new (require('vec3').Vec3)(BED.x, BED.y, BED.z));
    if (!head || !String(head.name).endsWith('_bed')) {
      await cmd(`setblock ${BED.x} ${BED.y} ${BED.z} minecraft:red_bed[part=head,facing=north]`);
      await cmd(`setblock ${BED.x} ${BED.y} ${BED.z - 1} minecraft:red_bed[part=foot,facing=north]`);
      await H.sleep(500);
    }
    await cmd(`summon minecraft:villager 0 201 3 {Tags:["smoke"],`
      + 'VillagerData:{type:"minecraft:plains",profession:"minecraft:none",level:1}}');
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await cmd('time set 13000');
    await H.sleep(12000);
    const v = seen('villager')[0];
    const bed = bot.blockAt(new (require('vec3').Vec3)(BED.x, BED.y, BED.z));
    const props = bed && bed.getProperties ? bed.getProperties() : {};
    metrics.bed = { name: bed && bed.name, props };
    metrics.villager = v ? { x: v.position.x, y: v.position.y, z: v.position.z, pose: v.pose } : null;
    check('bed.occupied', props.occupied === true, props.occupied, true);
    check('villager.sleeping_y', !!v && v.position.y > 201.6, v && v.position.y, '> 201.6');
    // Morning: WakeUp releases the bed.
    await cmd('time set 6000');
    let freed = false;
    for (let i = 0; i < 12 && !freed; i++) {
      await H.sleep(1000);
      const b = bot.blockAt(new (require('vec3').Vec3)(BED.x, BED.y, BED.z));
      const p = b && b.getProperties ? b.getProperties() : {};
      freed = p.occupied !== true;
    }
    check('bed.released_on_wake', freed, freed, true);
  } catch (e) {
    check('exception', false, String((e && e.message) || e), 'no exception');
  } finally {
    await cmd('kill @e[type=minecraft:villager]');
    if (bot) bot.quit();
  }
  clearTimeout(timer);
  H.finish(SCENARIO, args, rows, metrics);
})();
