// world_diff.js — W1 slice verification: run /fill + /setblock via RCON,
// then dump block state names + block/sky light over a probe region and
// write JSON to stdout. Run once against the oracle and once against our
// server with the same region, then diff the two files.
// Usage: node world_diff.js [host] [port] [rconPort] [rconPass]
//   host/port default 127.0.0.1 25590; rcon 25591/oracle (same as harness).
const H = require('./lib/harness');

const SCENARIO = 'world-diff';
const NAME = 'BotWorldDiff';

// Probe region: the slab field + torch (5x1x5 under test plus box for keep/hollow).
const REGION = { x0: -7, y0: 203, z0: -7, x1: 7, y1: 215, z1: 7 };

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 170000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();

    // Normalize the region first (oracle worlds drift between runs).
    await rc.cmds([
      `fill ${REGION.x0} ${REGION.y0} ${REGION.z0} ${REGION.x1} ${REGION.y1} ${REGION.z1} minecraft:air`,
      'time set 6000',
      'weather clear',
    ]);
    await rc.cmd(`tp ${NAME} 0 ${REGION.y0 - 1} 0`);
    await H.sleep(1200);

    // The scenario under test: 5x1x5 stone slab field + torch on top.
    const rconOut = await rc.cmds([
      'fill -2 210 -2 2 210 2 minecraft:stone_slab',
      'setblock 0 211 0 minecraft:torch',
      'fill 4 210 4 6 212 6 minecraft:stone',
      'fill 4 210 4 6 212 6 minecraft:glass hollow',
      'fill -6 210 -6 -4 210 -4 minecraft:stone keep',
      'setblock -6 211 -6 minecraft:lantern',
      'setblock 2 210 2 minecraft:oak_stairs[facing=east]',
      'fill -2 210 2 2 210 2 minecraft:cobblestone destroy',
    ]);
    await H.sleep(1500); // let block updates + light settle

    const cells = [];
    for (let y = REGION.y0; y <= REGION.y1; y++) {
      for (let z = REGION.z0; z <= REGION.z1; z++) {
        for (let x = REGION.x0; x <= REGION.x1; x++) {
          const b = bot.blockAt(new H.Vec3(x, y, z));
          if (b === null) {
            cells.push({ x, y, z, n: 'unloaded' });
          } else {
            cells.push({ x, y, z, n: b.name, l: b.light, s: b.skyLight });
          }
        }
      }
    }
    // RCON replies (command text parity is informational only).
    const result = {
      scenario: SCENARIO,
      target: `${args.host}:${args.port}`,
      version: '26.1',
      timestamp: new Date().toISOString(),
      rcon: rconOut,
      region: REGION,
      cells,
    };
    bot.quit();
    console.log(JSON.stringify(result));
    process.exit(0);
  } catch (e) {
    fail(String(e && e.stack || e));
  }
})();
