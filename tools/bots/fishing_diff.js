// fishing_diff.js — live action diff for the fishing rod (cast → bobber in
// water → retrieve) between the vanilla oracle and our server. Both worlds
// share one staged copy, so the same water body exists on both sides. The
// oracle is treated as READ-ONLY: nothing is built, only the bot is moved.
//
//   node fishing_diff.js <host> <port> <rconPort> <rconPass> > result.json
//   node diff-results.js oracle_fishing.json slot4_fishing.json
//
// Metrics are the deterministic halves of the cast: the bobber's spawn
// offset relative to the caster (the `shootFromRotation` vector), the
// settled height above the water surface, the count of ticks until the
// bobber stops falling, and the retrieve's outcome (bobber gone + rod
// damage).
'use strict';
const H = require('./lib/harness');

const SCENARIO = 'fishing-diff';
const NAME = 'BotFishDiff';

/** Air/water scan for the nearest water source column to `from`. */
function findWater(bot, radius) {
  const base = bot.entity.position.floored();
  let best = null;
  for (let dy = -6; dy <= 4; dy++) {
    for (let dz = -radius; dz <= radius; dz++) {
      for (let dx = -radius; dx <= radius; dx++) {
        const p = new H.Vec3(base.x + dx, base.y + dy, base.z + dz);
        const b = bot.blockAt(p);
        if (b && b.name === 'water') {
          const d = dx * dx + dy * dy + dz * dz;
          if (!best || d < best.d) best = { d, p, y: p.y };
        }
      }
    }
  }
  return best;
}

/** The tracked fishing bobber (nearest to the caster). */
function bobber(bot) {
  let best = null;
  for (const e of Object.values(bot.entities)) {
    if (!e || e.name !== 'fishing_bobber' || !e.position) continue;
    if (!best || bot.entity.position.distanceTo(e.position) < bot.entity.position.distanceTo(best.position)) {
      best = e;
    }
  }
  return best;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 240000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    H.attachDecodeGuard(bot, NAME);
    await bot.waitForChunksToLoad();
    await H.sleep(1500);

    // Both worlds share one seed and one staged copy, so the vanilla
    // oracle's water body is the same cell here; teleport there first and
    // scan locally (the spawn areas differ because the test worlds carry
    // the harness platform near 0,0).
    const SEED_WATER = [-11, 63, 14];
    await rc.cmd(`tp ${NAME} ${SEED_WATER[0]} ${SEED_WATER[1] + 3} ${SEED_WATER[2]}`);
    await H.sleep(1500);
    const water = findWater(bot, 32);
    if (!water) {
      check('water body found', false, 'no water within 32 blocks of the shared seed water cell');
      bot.quit();
      H.finish(SCENARIO, args, rows, metrics);
      return;
    }
    metrics.water = [water.p.x, water.p.y, water.p.z];

    // Stand two blocks above the water's edge so the cast lands in it.
    const stand = new H.Vec3(water.p.x + 0.5, water.p.y + 3, water.p.z + 0.5);
    await rc.cmd(`tp ${NAME} ${stand.x} ${stand.y} ${stand.z}`);
    await H.sleep(1200);
    await rc.cmd(`give ${NAME} minecraft:fishing_rod 1`);
    await H.sleep(500);

    const rod = bot.inventory.items().find((i) => i.name === 'fishing_rod');
    check('rod granted', !!rod, rod && rod.name);
    await bot.equip(rod, 'hand');
    // A fixed look straight down: the cast vector is then a pure function
    // of the spawn maths on both servers.
    await bot.look(0, -Math.PI / 2, true);
    await H.sleep(400);

    // --- cast ---
    const yaw0 = bot.entity.yaw;
    H.useHeldItem(bot);
    let bob = null;
    for (let i = 0; i < 40 && !bob; i++) {
      await H.sleep(50);
      bob = bobber(bot);
    }
    check('bobber spawned', !!bob, bob ? 'seen' : 'no fishing_bobber');
    if (!bob) {
      bot.quit();
      H.finish(SCENARIO, args, rows, metrics);
      return;
    }
    metrics.bobber_offset = [
      Number((bob.position.x - bot.entity.position.x).toFixed(4)),
      Number((bob.position.y - bot.entity.position.y).toFixed(4)),
      Number((bob.position.z - bot.entity.position.z).toFixed(4)),
    ];

    // --- settle: watch the fall + the water stop ---
    const ys = [];
    let settledAt = -1;
    for (let i = 0; i < 40; i++) {
      await H.sleep(50);
      const b = bobber(bot);
      if (!b) break;
      const y = Number(b.position.y.toFixed(4));
      if (ys.length && Math.abs(y - ys[ys.length - 1]) < 0.001 && settledAt < 0) settledAt = i;
      ys.push(y);
    }
    // The raw per-sample track is evidence only (the 50 ms sampling phase
    // differs from the tick phase on each server); the comparison uses the
    // equilibrium mean + the bobbing amplitude.
    metrics.bobber_y_track = ys;
    const tail = ys.slice(-10);
    metrics.bobber_mean_last10 = tail.length
      ? Number((tail.reduce((a, b) => a + b, 0) / tail.length).toFixed(4))
      : null;
    metrics.bobber_amplitude = tail.length
      ? Number((Math.max(...tail) - Math.min(...tail)).toFixed(4))
      : null;
    metrics.bobber_settle_index = settledAt;
    metrics.bobber_final_y = ys.length ? ys[ys.length - 1] : null;
    check('bobber reached water and settled', settledAt >= 0, `index ${settledAt}`);

    // --- retrieve ---
    H.useHeldItem(bot);
    await H.sleep(1200);
    const gone = !bobber(bot);
    check('bobber retrieved', gone, gone ? 'gone' : 'still present');
    // The rod's damage component over RCON (read-only).
    // Rod damage is asserted in-process (`fishing.rs`: the retrieve lands
    // 5 / 1 durability). Over RCON it is only *recorded*: the vanilla oracle
    // answers `data get entity <name> SelectedItem`, while this server's
    // `data get` implements the `<name> <path>` form only
    // ("Only /data get entity <name> <path> is supported"), so the metric
    // may be null on the candidate side and `diff-results.js` skips it.
    const held = await rc.cmd(`data get entity ${NAME} SelectedItem`);
    const dmg = /(?:"minecraft:damage"|damage):\s*(\d+)/.exec(String(held));
    metrics.rod_damage = dmg ? Number(dmg[1]) : null;

    const dec = H.decodeSummary();
    metrics.decode_errors = dec.count;
    check('zero client decode errors', dec.count === 0, JSON.stringify(dec.byPacket));

    bot.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
