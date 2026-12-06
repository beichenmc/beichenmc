// spawner_smoke.js — M5 spawner acceptance smoke on a slot server:
//   RCON: `/time set 18000` (night), `/setblock 0 201 0 minecraft:spawner`,
//   tp the bot next to it and `/give` a blaze spawn egg.
//   Bot: right-click the spawner with the egg (`SpawnEggItem.useOn` →
//   `Spawner.setEntityId`), then wait until the server spawns a blaze inside
//   the bot's view (`BaseSpawner.serverTick`).
//
// Usage: node spawner_smoke.js <host> <port> <rconPort>:<pass> [--name Bot]
//        [--timeout 30000]
'use strict';
const H = require('./lib/harness');

const argv = process.argv.slice(2);
function opt(name, def) {
  const i = argv.indexOf('--' + name);
  return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : def;
}

const host = argv[0] || '127.0.0.1';
const port = Number(argv[1] || 25660);
const rconSpec = argv[2] || '25760:smoke';
const name = opt('name', 'SpawnerBot');
const timeout = Number(opt('timeout', 30000));
const base = { x: 0, y: 201, z: 0 };

(async () => {
  // `cargo xtask bots` passes <host> <port> <rconPort> <rconPass>; allow the
  // combined `<rconPort>:<pass>` form too.
  const [rconPort, rconPass] = rconSpec.includes(':')
    ? rconSpec.split(':')
    : [rconSpec, argv[3] || 'smoke'];
  const rcon = H.rconClient(host, Number(rconPort), rconPass);
  const bot = await H.spawnBot({ host, port, username: name });
  await bot.waitForChunksToLoad();
  await H.sleep(1000);

  await rcon.cmd('time set 18000');
  await rcon.cmd(`setblock ${base.x} ${base.y} ${base.z} minecraft:spawner`);
  await rcon.cmd(`tp ${name} 0.5 202 0.5`);
  await rcon.cmd(`give ${name} minecraft:blaze_spawn_egg 1`);
  await H.sleep(1500);

  const egg = bot.inventory.items().find((i) => i.name.includes('blaze_spawn_egg'));
  if (!egg) throw new Error('no blaze spawn egg in the inventory (give failed)');
  await bot.equip(egg, 'hand');
  await H.sleep(500);

  const block = bot.blockAt(new H.Vec3(base.x, base.y, base.z));
  if (!block || block.name !== 'spawner') {
    throw new Error(`spawner block not in view: ${block && block.name}`);
  }
  await bot.activateBlock(block);

  const blazes = () =>
    Object.keys(bot.entities).filter((eid) => {
      const e = bot.entities[eid];
      return e && e !== bot.entity && e.name === 'blaze';
    });
  let count = 0;
  try {
    await H.waitFor(() => blazes().length > 0, {
      timeout,
      interval: 500,
      label: 'a blaze to spawn from the retargeted spawner',
    });
  } finally {
    count = blazes().length;
  }
  const me = bot.entity.position;
  console.log(
    `SPAWNER_SMOKE ${JSON.stringify({
      blazes: count,
      bot: [me.x, me.y, me.z],
      spawner: [base.x, base.y, base.z],
    })}`
  );
  process.exit(count > 0 ? 0 : 1);
})().catch((e) => {
  console.error('SPAWNER_SMOKE_FAIL', (e && e.stack) || e);
  process.exit(2);
});
