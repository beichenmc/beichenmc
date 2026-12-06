// gen_tpwalk.js — W9 acceptance, long-advance variant: advance a bot 300
// blocks over a fresh `source = "generate"` world in 8-block steps (`/tp`,
// the same chunk-request path a walking player exercises: the tracking view
// moves, the server requests the new strip, generation runs off-thread) while
// sampling `/tps` (MSPT + worst 5s/1m) throughout.
//
// The plain walker (`gen_walk.js`) stalls in shallow water (mineflayer cannot
// swim out of a 1-block puddle; both stall sites are water blocks), so this
// variant guarantees the distance while keeping the same server-side load.
//
// Usage: node gen_tpwalk.js [host] [port] [rconPort] [rconPass] [blocks]
const H = require('./lib/harness');

const SCENARIO = 'gen_tpwalk';

(async () => {
  const args = H.parseArgs();
  const target = Number(process.argv[6] || 300);
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: 'GenTpWalk' });
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 900000);

  await bot.waitForChunksToLoad();
  await H.sleep(1000);

  const tps = async (label) => {
    const line = String(await rc.cmd('tps')).trim().split('\n')[0];
    console.log(`[${label}] ${line}`);
    return line;
  };
  const before = await tps('before');

  const start = bot.entity.position.clone();
  const x = Math.round(start.x);
  let z = start.z;
  let lastMilestone = 0;
  const step = 8;
  while (Math.abs(z - start.z) < target) {
    z += step;
    // Land above the terrain so the bot falls onto the freshly generated
    // strip (and the chunk under it is requested by the view move).
    let resp = String(await rc.cmd(`tp GenTpWalk ${x} 80 ${z.toFixed(2)}`)).trim();
    await H.sleep(2500);
    let p = bot.entity.position;
    if (Math.abs(p.z - z) > 4) {
      // The first teleport after a join can be dropped (client still
      // acknowledging the join); retry once.
      resp = String(await rc.cmd(`tp GenTpWalk ${x} 80 ${z.toFixed(2)}`)).trim();
      await H.sleep(2500);
      p = bot.entity.position;
      if (Math.abs(p.z - z) > 4) fail(`teleport to z=${z} not applied (${resp})`);
    }
    const dist = Math.abs(p.z - start.z);
    const milestone = Math.floor(dist / 50) * 50;
    if (milestone > lastMilestone) {
      lastMilestone = milestone;
      await tps(`at ${milestone} blocks`);
    }
  }
  const after = await tps('after');
  const end = bot.entity.position;
  console.log(JSON.stringify({
    scenario: SCENARIO,
    walked: Math.abs(end.z - start.z),
    tps_before: before,
    tps_after: after,
  }));
  process.exit(0);
})();
