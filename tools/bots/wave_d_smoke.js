// wave_d_smoke.js — live smoke for the wave-D bosses near a mineflayer bot:
// an iron golem, a wither (boss bar + wither-skull shots) and a warden
// (anger ramp + sonic boom) are summoned on the flat platform; the bot tracks
// every entity name it sees and the strict decode guard fails the run on any
// clientbound packet the client could not parse.
//
// Usage: node wave_d_smoke.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'wave_d_smoke';
const NAME = 'BotWaveD';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 300000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    bots.push(bot);
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(1500);
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await H.sleep(800);

    let bossBarSeen = false;
    if (typeof bot.on === 'function') {
      // mineflayer 4.x boss-bar events (`bossBarCreated`), best-effort: the
      // strict check is the decode guard.
      try { bot.on('bossBarCreated', () => { bossBarSeen = true; }); } catch (_) {}
    }

    // The golem walks by the bot; the wither spawns 18 blocks out (outside its
    // invulnerability-end explosion radius) and the warden 12 blocks out.
    await rc.cmd('summon minecraft:iron_golem 4.5 201 0.5 {Tags:["smoke"]}');
    await H.sleep(500);
    await rc.cmd('summon minecraft:wither 18.5 201 0.5 {Tags:["smoke"],Invul:40}');
    await H.sleep(500);
    await rc.cmd('summon minecraft:warden 12.5 201 0.5 {Tags:["smoke"]}');

    const seen = new Set();
    let skullAt = null;
    const nearby = (e) => {
      const p = e && e.position;
      if (!p || !bot.entity) return false;
      const dx = p.x - bot.entity.position.x;
      const dy = p.y - bot.entity.position.y;
      const dz = p.z - bot.entity.position.z;
      return dx * dx + dy * dy + dz * dz < 64 * 64;
    };
    const t0 = Date.now();
    while (Date.now() - t0 < 90000) {
      for (const e of Object.values(bot.entities)) {
        if (!e || !e.name || !nearby(e)) continue;
        seen.add(e.name);
        if (e.name === 'wither_skull' && skullAt === null) skullAt = Date.now() - t0;
      }
      const names = ['iron_golem', 'wither', 'warden'];
      const haveAll = names.every((n) => seen.has(n));
      if (haveAll && (skullAt !== null || Date.now() - t0 > 45000)) break;
      await H.sleep(200);
    }
    metrics.entity_names = [...seen].sort().slice(0, 40);
    metrics.skull_seen_ms = skullAt;
    metrics.boss_bar_seen = bossBarSeen;
    metrics.decode_errors = H.getDecodeErrors().length;

    check('iron_golem_seen', seen.has('iron_golem'), [...seen].includes('iron_golem'), 'true');
    check('wither_seen', seen.has('wither'), [...seen].includes('wither'), 'true');
    check('warden_seen', seen.has('warden'), [...seen].includes('warden'), 'true');
    check('wither_skull_seen', skullAt !== null, skullAt, 'a tick count');
    // The strict decode gate in `finish()` also fails on any dropped packet;
    // this row makes the count visible in the report.
    check('decode_errors_zero', H.getDecodeErrors().length === 0, H.getDecodeErrors().length, '0');

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
