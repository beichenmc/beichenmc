// death.js — death + respawn behavior: /damage kill, death screen state,
// server-side Health 0.0f, death chat message, respawn to 20hp,
// keep_inventory true/false (item kept vs dropped item entity), fatal fall.
// Auto-respawn is suppressed (bot.respawn overridden) so the dead state is
// observable; respawn is driven manually via the captured respawn fn.
// Usage: node death.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'death';
const NAME = 'BotDthA';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 180000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    bots.push(bot);
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(1500);

    // Suppress mineflayer auto-respawn so the dead state can be observed;
    // realRespawn sends client_command action 0 (PERFORM_RESPAWN).
    const realRespawn = bot.respawn;
    bot.respawn = () => {};
    let totalDeaths = 0;
    const deathMsgs = [];
    let armed = false;
    bot.on('death', () => { totalDeaths += 1; });
    bot.on('messagestr', (m) => { if (armed && m.includes(NAME)) deathMsgs.push(m); });

    const count = (n) => bot.inventory.items().filter((i) => i.name === n).reduce((a, i) => a + i.count, 0);
    const die = async (cmd) => {
      await rc.cmd(cmd);
      await H.waitFor(() => !bot.isAlive, { timeout: 10000, label: 'death' });
    };
    const respawnAndWait = async () => {
      realRespawn();
      await H.waitFor(() => bot.isAlive && bot.health > 0, { timeout: 10000, label: 'respawn' });
    };

    await rc.cmds([
      'gamerule minecraft:natural_health_regeneration false',
      'gamerule minecraft:keep_inventory true'
    ]);
    await rc.cmd(`effect give ${NAME} minecraft:instant_health 1 10`);
    await H.sleep(1200);
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await H.sleep(500);

    // --- 1. /damage 25 generic -> death ---
    armed = true;
    await die(`damage ${NAME} 25 minecraft:generic`);
    metrics.death_health_client = bot.health;
    check('death_event_fired', totalDeaths >= 1, totalDeaths, '>=1');
    check('death_health_zero_client', bot.health === 0, bot.health, 0);
    check('death_screen_state', bot.isAlive === false, bot.isAlive, false);
    const hpDead = await H.serverHealth(rc, NAME);
    metrics.death_health_server = hpDead;
    check('death_health_zero_server', hpDead === 0, hpDead, 0);
    await H.sleep(500);
    metrics.death_messages = deathMsgs.slice();
    check('death_message_broadcast', deathMsgs.length >= 1, deathMsgs.slice(), `>=1 msg containing ${NAME}`);

    // --- 2. manual respawn -> alive at 20hp ---
    await respawnAndWait();
    check('respawn_alive', bot.isAlive === true && bot.health > 0, { alive: bot.isAlive, hp: bot.health }, 'alive hp>0');
    const hpSpawn = await H.serverHealth(rc, NAME);
    metrics.respawn_health_server = hpSpawn;
    check('respawn_health_20_server', hpSpawn === 20, hpSpawn, 20);

    // --- 3. keep_inventory true: item survives death ---
    await rc.cmd(`clear ${NAME}`);
    await rc.cmd(`give ${NAME} minecraft:gold_ingot 7`);
    await H.sleep(900);
    check('keepinv_give_gold_7', count('gold_ingot') === 7, count('gold_ingot'), 7);
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await die(`damage ${NAME} 25 minecraft:generic`);
    await respawnAndWait();
    await H.sleep(300);
    metrics.keepinv_true_gold = count('gold_ingot');
    check('keepinv_true_item_kept', count('gold_ingot') === 7, count('gold_ingot'), 7);

    // --- 4. keep_inventory false: item drops as entity, inv empty ---
    await rc.cmd('gamerule minecraft:keep_inventory false');
    await rc.cmd('kill @e[type=item]'); // clean slate on vanilla; no-op on our
    // server (`/kill` only takes player targets — no entity selectors), so
    // the drop metric below is delta-based (see nearBefore).
    await rc.cmd(`clear ${NAME}`);
    await rc.cmd(`give ${NAME} minecraft:gold_ingot 7`);
    await H.sleep(900);
    check('keepinv_false_give_gold_7', count('gold_ingot') === 7, count('gold_ingot'), 7);
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await H.sleep(400);
    const deathPos = bot.entity.position.clone();
    // Count pre-existing nearby drops BEFORE dying: our `/kill` only takes
    // player targets, so `kill @e[type=item]` is a no-op here (and suite
    // scenarios share one world, so earlier runs can leave drops around).
    // The metric records NEW drops from this death (delta), which is 1 on
    // both vanilla and our server.
    const dropsBefore = Object.values(bot.entities).filter((e) => e.name === 'item' || e.name === 'item_stack');
    const nearBefore = dropsBefore.filter((e) => e.position.distanceTo(deathPos) <= 8).length;
    await die(`damage ${NAME} 25 minecraft:generic`);
    await respawnAndWait();
    // read inv before pickup delay (2s) can refill it; bot respawned away from the drop point
    metrics.keepinv_false_gold = count('gold_ingot');
    check('keepinv_false_inv_empty', count('gold_ingot') === 0, count('gold_ingot'), 0);
    // hover above the death point (out of pickup reach while falling) and scan for the drop.
    // NB: drop visibility is asserted client-side only (tracked item entities near
    // the death point). An RCON cross-check via `/execute ... if entity @e[...]`
    // selectors is deliberately NOT used here: our RCON implements the vanilla
    // command set used by the suite (fill/setblock/tp/give/clear/kill/gamemode/
    // effect/damage/gamerule/time/weather/difficulty/kill/data ...) but not the
    // `/execute` multi-branch + entity-selector evaluator, so that path would
    // couple the death scenario to an unrelated command feature.
    await rc.cmd(`tp ${NAME} ${deathPos.x.toFixed(1)} 205 ${deathPos.z.toFixed(1)}`);
    await H.sleep(350);
    const drops = Object.values(bot.entities).filter((e) => e.name === 'item' || e.name === 'item_stack');
    const nearDrops = drops.filter((e) => e.position.distanceTo(deathPos) <= 8);
    const goldStacks = nearDrops.filter((e) => e.metadata && e.metadata[8] && e.metadata[8].itemCount === 7);
    metrics.drop_entities_near = nearDrops.length - nearBefore;
    metrics.drop_gold_stacks_7 = goldStacks.length;
    const dropSeen = (nearDrops.length - nearBefore) >= 1;
    check('keepinv_false_item_dropped', dropSeen, `near=${nearDrops.length} (was ${nearBefore}) gold7=${goldStacks.length}`, 'drop entity near death point');
    // --- 5. fatal fall: tp +32, dies from fall damage, respawn 20hp ---
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await rc.cmd(`effect give ${NAME} minecraft:instant_health 1 10`);
    await H.sleep(1200);
    const hpPre = await H.serverHealth(rc, NAME);
    metrics.fall_hp_before = hpPre;
    const msgBefore = deathMsgs.length;
    await rc.cmd(`tp ${NAME} 0 233 0`);
    await H.waitFor(() => !bot.isAlive, { timeout: 12000, label: 'fatal fall' });
    metrics.fall_death_pos_y = bot.entity.position.y;
    check('fall_death_event', bot.isAlive === false && bot.health === 0, { alive: bot.isAlive, hp: bot.health }, 'dead hp=0');
    const hpFallDead = await H.serverHealth(rc, NAME);
    check('fall_death_health_zero_server', hpFallDead === 0, hpFallDead, 0);
    await H.sleep(500);
    const fallMsgs = deathMsgs.slice(msgBefore);
    metrics.fall_death_messages = fallMsgs;
    check('fall_death_message', fallMsgs.length >= 1, fallMsgs, `>=1 msg containing ${NAME}`);
    await respawnAndWait();
    const hpFinal = await H.serverHealth(rc, NAME);
    metrics.fall_respawn_health = hpFinal;
    check('fall_respawn_health_20', hpFinal === 20, hpFinal, 20);

    metrics.total_deaths = totalDeaths;
    await rc.cmds([
      'gamerule minecraft:natural_health_regeneration true',
      'gamerule minecraft:keep_inventory false'
    ]);

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
