// Cheap lava-item removal timing vs vanilla. Join a bot so chunks load and
// vanilla pause-when-empty actually ticks. Usage:
//   node tools/bots/lava_item_diff.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

function parseGametime(s) {
  const m = String(s).match(/(\d+)/);
  return m ? Number(m[1]) : null;
}

function itemAliveRcon(body) {
  return /Test passed/i.test(String(body));
}

function parseSummonEid(body) {
  const m = String(body).match(/eid\s+(\d+)/i);
  return m ? Number(m[1]) : null;
}

function entityFound(body) {
  const s = String(body);
  if (/No entity was found/i.test(s)) return false;
  if (/has the following entity data/i.test(s)) return true;
  return null;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const name = 'BotLava';
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: name });
  try {
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [name]);
    await rc.cmds([
      'fill 1 199 1 3 200 3 minecraft:stone',
      'fill 1 201 1 3 203 3 minecraft:air',
      'fill 1 201 1 3 201 3 minecraft:lava',
    ]);
    const cap = await rc.cmd('execute if entity @e[type=item]').catch((e) => String(e.message || e));
    const vanillaServer = itemAliveRcon(cap) || /Test failed/i.test(String(cap));
    if (vanillaServer) await rc.cmd('kill @e[type=item]');
    await H.sleep(200);

    const nbtSummon = await rc.cmd(
      'summon item 2.5 201.2 2.5 {Item:{id:"minecraft:stone",count:1}}',
    );
    const debugSummon = /unknown|command\.unknown/i.test(String(nbtSummon))
      ? await rc.cmd('summon item 2.5 201.2 2.5')
      : nbtSummon;
    const eid = parseSummonEid(debugSummon);
    const t0 = parseGametime(await rc.cmd('time query gametime'));

    let goneAt = null;
    for (let i = 0; i < 80; i++) {
      let alive;
      if (vanillaServer) {
        alive = itemAliveRcon(
          await rc.cmd('execute if entity @e[type=item,x=2.5,y=201.2,z=2.5,distance=..3]'),
        );
      } else if (eid != null) {
        const body = await rc.cmd(`data get entity ${eid} Health`);
        const found = entityFound(body);
        alive = found !== false;
      } else {
        alive = true;
      }
      if (!alive) {
        goneAt = parseGametime(await rc.cmd('time query gametime'));
        break;
      }
      await H.sleep(20);
    }
    if (vanillaServer) await rc.cmd('kill @e[type=item]').catch(() => {});
    const ticks = goneAt == null || t0 == null ? null : goneAt - t0;
    console.log(JSON.stringify({
      host: args.host,
      port: args.port,
      t0,
      goneAt,
      ticks,
      eid,
      probe: vanillaServer ? 'item-in-lava-execute' : 'item-in-lava-health',
      summonOut: String(debugSummon).slice(0, 120),
    }));
    if (ticks == null) process.exit(2);
  } finally {
    try { bot.quit(); } catch (_) { /* ignore */ }
  }
})().catch((e) => {
  console.error(e);
  process.exit(1);
});
