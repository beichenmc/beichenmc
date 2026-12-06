// illager_smoke.js — live smoke for the M5 illager family: an evoker summons
// `evoker_fangs` (spawn + damage) and `vex` near a mineflayer bot.
//
// The evoker is summoned via RCON on the flat platform; the bot tracks every
// entity name it sees (fangs live ~31 ticks, so the poll is fast) and the
// authoritative health comes from RCON `data get entity <name> Health`.
//
// Usage: node illager_smoke.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'illager_smoke';
const NAME = 'BotIllager';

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
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    await rc.cmd(`effect clear ${NAME}`);
    // The in-process test's reference position: the fang line lands on a
    // 1.25-block step from the evoker, so the player must sit at the exact
    // half-block centre.
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await H.sleep(800);

    // 11.25 blocks out = an exact fang-line step (`EvokerAttackSpellGoal`
    // places fangs at `1.25 * (i + 1)`), inside the 12-block follow range.
    await rc.cmd('summon minecraft:evoker 11.75 201 0.5 {Tags:["smoke"]}');

    const hp0 = await H.serverHealth(rc, NAME);
    metrics.health_before = hp0;
    let hpMin = hp0;
    const seen = new Set();
    let fangsAt = null;
    let vexAt = null;
    let vexProbe = null;
    // A pre-seeded/foreign `bot.entities` entry has no live position; only
    // entities the server actually spawned near the bot count.
    const nearby = (e) => {
      const p = e && e.position;
      if (!p || !bot.entity) return false;
      const dx = p.x - bot.entity.position.x;
      const dy = p.y - bot.entity.position.y;
      const dz = p.z - bot.entity.position.z;
      return dx * dx + dy * dy + dz * dz < 40 * 40;
    };
    const t0 = Date.now();
    while (Date.now() - t0 < 150000) {
      for (const e of Object.values(bot.entities)) {
        if (!e || !e.name || !nearby(e)) continue;
        seen.add(e.name);
        if (e.name === 'evoker_fangs' && fangsAt === null) fangsAt = Date.now() - t0;
        if (e.name === 'vex' && vexAt === null) {
          vexAt = Date.now() - t0;
          vexProbe = { id: e.id, x: Math.round(e.position.x * 100) / 100, y: Math.round(e.position.y * 100) / 100, z: Math.round(e.position.z * 100) / 100 };
        }
      }
      if ((Date.now() - t0) % 3000 < 400) {
        const hp = await H.serverHealth(rc, NAME);
        if (hp !== null && hp < hpMin) hpMin = hp;
      }
      if (fangsAt !== null && vexAt !== null && hpMin < hp0) break;
      await H.sleep(200);
    }
    metrics.entity_names = [...seen].sort().slice(0, 40);
    metrics.fangs_seen_ms = fangsAt;
    metrics.vex_seen_ms = vexAt;
    metrics.vex_probe = vexProbe;
    metrics.health_min = hpMin;
    metrics.damage_taken = Math.round((hp0 - hpMin) * 100) / 100;

    check('fangs_seen', fangsAt !== null, fangsAt, 'a tick count');
    check('vex_seen', vexAt !== null, vexAt, 'a tick count');
    check('damage_taken', hpMin < hp0, metrics.damage_taken, '> 0');

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
