// gen_walk.js — W9 acceptance: walk a bot 300 blocks across freshly generated
// terrain while sampling `/tps` (MSPT + worst 5s/1m) before, during and after
// the walk. Prints a JSON summary; exits non-zero if the walk stalls.
//
// Usage: node gen_walk.js [host] [port] [rconPort] [rconPass] [blocks]
const H = require('./lib/harness');

const SCENARIO = 'gen_walk';

(async () => {
  const args = H.parseArgs();
  const target = Number(process.argv[6] || 300);
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: 'GenWalk' });
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 900000);

  await bot.waitForChunksToLoad();
  await H.sleep(1000);

  const tps = async (label) => {
    const out = String(await rc.cmd('tps')).trim();
    const line = out.split('\n')[0];
    console.log(`[${label}] ${line}`);
    return line;
  };
  const before = await tps('before');

  // Walk north (-z) in a straight line; the server generates the strip as the
  // bot moves (view distance 7 → fresh chunks every ~7 blocks of travel).
  bot.setControlState('forward', true);
  bot.setControlState('sprint', true);
  // Hold jump: generated terrain has 1-block ledges that plain "forward"
  // cannot climb (mineflayer has no auto-jump).
  bot.setControlState('jump', true);
  await bot.look(0, 0, true); // yaw 0 → -z
  const start = bot.entity.position.clone();
  const deadline = Date.now() + 600000;
  let last = start.clone();
  let stuck = 0;
  let detours = 0;
  let samples = 0;
  let lastMilestone = 0;
  while (true) {
    await H.sleep(1000);
    samples++;
    const p = bot.entity.position;
    const dist = Math.hypot(p.x - start.x, p.z - start.z);
    const moved = Math.hypot(p.x - last.x, p.z - last.z);
    last = p.clone();
    if (moved < 0.05) { stuck++; } else { stuck = 0; }
    if (stuck === 5) {
      // Terrain obstacle (lake/ravine): detour like a player would — veer
      // off-axis for a few seconds, then resume the heading.
      detours++;
      const side = detours % 2 === 0 ? 1 : -1;
      console.log(`[detour ${detours}] veering at ${p.x.toFixed(1)},${p.y.toFixed(1)},${p.z.toFixed(1)}`);
      await bot.look(side * 0.7, 0, true);
      await H.sleep(5000);
      await bot.look(0, 0, true);
      stuck = 0;
      if (detours > 24) fail(`too many detours at ${dist.toFixed(1)} blocks`);
      continue;
    }
    if (dist >= target) break;
    if (stuck > 60) fail(`stuck at ${dist.toFixed(1)} blocks after ${stuck}s`);
    if (Date.now() > deadline) fail(`walk timed out at ${dist.toFixed(1)} blocks`);
    const milestone = Math.floor(dist / 50) * 50;
    if (milestone > lastMilestone) {
      lastMilestone = milestone;
      await tps(`at ${milestone} blocks`);
    }
  }
  bot.setControlState('forward', false);
  bot.setControlState('sprint', false);
  bot.setControlState('jump', false);
  const after = await tps('after');
  const end = bot.entity.position;
  console.log(JSON.stringify({
    scenario: SCENARIO,
    walked: Math.hypot(end.x - start.x, end.z - start.z),
    samples,
    tps_before: before,
    tps_after: after,
  }));
  process.exit(0);
})();
