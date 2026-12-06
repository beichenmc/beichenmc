// villager_brain_smoke.js — live smoke for the villager brain slice: a real
// mineflayer client watches bed claiming + sleeping (the new SLEEPING pose
// metadata), VillagerMakeLove breeding, the panic/golem agreement and the
// bell gather. Any clientbound packet the client cannot parse fails the run
// through the harness decode gate.
//
// Usage: node villager_brain_smoke.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'villager_brain_smoke';
const NAME = 'BotVillage';

const BEDS = [[2, 3], [4, 3], [6, 3]];
const BELL = { x: 4, y: 201, z: 9 };

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  const timer = setTimeout(() => fail('global timeout'), 240000);
  let bot;
  const clear = () => rc.cmd('kill @e[type=minecraft:villager,tag=smoke]').catch(() => {});
  const purge = async () => {
    for (const sel of ['minecraft:villager', 'minecraft:zombie', 'minecraft:iron_golem']) {
      const out = await rc.cmd(`kill @e[type=${sel}]`).catch((e) => `ERR ${e.message}`);
      metrics[`purge_${sel}`] = out;
    }
  };
  const seen = (name) => Object.values(bot.entities).filter(
    (e) => e && e.name === name && e.position && e.id !== bot.entity.id);
  try {
    bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    // The smoke bot must survive the hostile step (`/gamemode creative`).
    await rc.cmd(`gamemode creative ${NAME}`);
    await H.sleep(1200);
    await clear();
    await purge();
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await H.sleep(600);

    // Beds + two fed adults: `AcquirePoi(HOME)` (one each) leaves a third bed
    // free for the child (`VillagerMakeLove.takeVacantBed`).
    for (const [x, z] of BEDS) {
      await rc.cmd(`setblock ${x} 201 ${z} minecraft:red_bed[part=head,facing=north]`);
      await rc.cmd(`setblock ${x} 201 ${z - 1} minecraft:red_bed[part=foot,facing=north]`);
    }
    for (const x of [2, 4]) {
      await rc.cmd(`summon minecraft:villager ${x} 201 6 {Tags:["smoke"],FoodLevel:12,`
        + 'VillagerData:{type:"minecraft:plains",profession:"minecraft:none",level:1}}');
    }
    // The idle window: breeding is the IDLE activity's gate.
    await rc.cmd('time set 11000');
    await H.sleep(3000);
    const initial = seen('villager').length;
    check('villagers.seen', initial === 2, initial, 2);
    metrics.villagers_initial = initial;

    // VillagerMakeLove: `275 + r(50)` ticks of love window, then the birth.
    let bred = false;
    for (let i = 0; i < 12 && !bred; i++) {
      await H.sleep(2500);
      bred = seen('villager').length >= 3;
    }
    check('breed.child_spawned', bred, seen('villager').length, '>= 3 villagers');
    metrics.villagers_bred = seen('villager').length;

    // Night: the schedule switches to REST and `SleepInBed` snaps the bodies
    // onto their claimed beds (feet at bed + 0.6875) — the SLEEPING pose
    // metadata must decode on the client for the run to survive.
    await rc.cmd('time set 13000');
    await H.sleep(9000);
    const sleepers = seen('villager').filter((v) => v.position.y > 201.4);
    check('sleep.on_bed', sleepers.length >= 2, sleepers.length, '>= 2 villagers on beds');
    metrics.sleepers = sleepers.length;

    // Morning: the villagers wake. Bell first — the player right-clicks it
    // with an empty hand (`BellBlockEntity.updateEntities`), the villagers
    // gather at the MEETING_POINT.
    await rc.cmd('time set 6000');
    await H.sleep(2500);
    await rc.cmd(`setblock ${BELL.x} ${BELL.y} ${BELL.z} minecraft:bell`);
    await H.sleep(2000);
    await rc.cmd(`tp ${NAME} ${BELL.x + 0.5} ${BELL.y} ${BELL.z + 1.5}`);
    await H.sleep(1200);
    const bellBlock = bot.blockAt(new (require('vec3').Vec3)(BELL.x, BELL.y, BELL.z));
    await bot.activateBlock(bellBlock);
    let gathered = 0;
    for (let i = 0; i < 8 && gathered < 2; i++) {
      await H.sleep(1500);
      gathered = seen('villager').filter((v) => v.position.distanceTo(
        new (require('vec3').Vec3)(BELL.x + 0.5, BELL.y + 0.5, BELL.z + 0.5)) <= 6.5).length;
    }
    check('bell.gathered', gathered >= 2, gathered, '>= 2 villagers within 6.5 of the bell');
    metrics.gathered = gathered;

    // A hostile: PANIC, then the three-villager golem agreement
    // (`VillagerPanicTrigger.tick` every 100 ticks). The alignment leaves
    // the panic time to reach the next `%100` boundary before the zombie
    // can kill anyone (~7 hits at 3 damage on 20 HP).
    await rc.cmd('kill @e[type=minecraft:zombie]').catch(() => {});
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await H.sleep(1200);
    const gt = await rc.cmd('time query gametime');
    const now = Number((gt.match(/(\d+)/) || [])[1] || 0);
    const toBoundary = ((60 - (now % 100)) + 100) % 100;
    if (toBoundary > 0) await H.sleep(Math.ceil(toBoundary / 20) * 1000);
    await rc.cmd('summon minecraft:zombie 3 201 6');
    let golem = false;
    for (let i = 0; i < 12 && !golem; i++) {
      await H.sleep(1200);
      golem = seen('iron_golem').length > 0;
    }
    check('panic.golem_spawned', golem, seen('iron_golem').length, '>= 1 iron golem');
    metrics.golems = seen('iron_golem').length;
    await rc.cmd('kill @e[type=minecraft:zombie]').catch(() => {});
  } catch (e) {
    check('exception', false, String((e && e.message) || e), 'no exception');
  } finally {
    await clear();
    await purge();
    if (bot) bot.quit();
  }
  clearTimeout(timer);
  H.finish(SCENARIO, args, rows, metrics);
})();
