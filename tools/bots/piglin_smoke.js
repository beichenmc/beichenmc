// piglin_smoke.js — live-wire acceptance smoke for the piglin slice.
//
// Real-client checks against a running beichenmc (slot 5):
//   1. a summoned piglin targets and hits a bot without golden armor
//      (`PiglinAi.findNearestValidAttackTarget` → melee);
//   2. a bot wearing a golden helmet is not attacked by a piglin
//      (`#piglin_safe_armor` guard);
//   3. right-clicking a piglin while holding a gold ingot makes the piglin
//      hold it and, 119 ticks later, throw barter loot
//      (`PiglinAi.mobInteract` → `StopHoldingItemIfNoLongerAdmiring`).
//
// Usage: node piglin_smoke.js <host> <port> <rcon-port> <rcon-pass>
'use strict';
const H = require('./lib/harness');

const args = H.parseArgs();
const NAME = 'BotPiglinA';

function itemIds(bot) {
  return Object.values(bot.entities)
    .filter((e) => e && e.name === 'item')
    .map((e) => e.id);
}

/// Poll the authoritative server-side health until it drops below `below`.
async function waitHurt(rc, below, timeoutMs) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeoutMs) {
    const hp = await H.serverHealth(rc, NAME);
    if (hp !== null && hp < below) return hp;
    await H.sleep(250);
  }
  return null;
}

(async () => {
  const rows = H.checks();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, [NAME]);
  await H.sleep(1000);

  // --- 1. an unarmored bot is attacked ---------------------------------
  const hp0 = await H.serverHealth(rc, NAME);
  await rc.cmds(['kill @e[type=minecraft:piglin]', 'summon minecraft:piglin 6.5 201 0.5']);
  const hp1 = await waitHurt(rc, hp0, 15000);
  rows.check('piglin_attacks_unarmored_bot', hp1 !== null, hp1, `< ${hp0}`);

  // --- 2. a golden helmet keeps the piglin away ------------------------
  await rc.cmds(['kill @e[type=minecraft:piglin]', 'give ' + NAME + ' minecraft:golden_helmet 1']);
  await H.sleep(500);
  const helmet = bot.inventory.items().find((i) => i.name === 'golden_helmet');
  if (helmet) await bot.equip(helmet, 'head');
  await H.sleep(500);
  const hp2 = await H.serverHealth(rc, NAME);
  await rc.cmds(['gamerule natural_health_regeneration false', 'summon minecraft:piglin 6.5 201 0.5']);
  await H.sleep(6000);
  const hp3 = await H.serverHealth(rc, NAME);
  rows.check('golden_helmet_blocks_attack', hp3 >= hp2, hp3, `>= ${hp2}`);

  // --- 3. barter: right-click with a gold ingot ------------------------
  await rc.cmds(['kill @e[type=minecraft:piglin]', 'give ' + NAME + ' minecraft:gold_ingot 1']);
  await H.sleep(500);
  const ingot = bot.inventory.items().find((i) => i.name === 'gold_ingot');
  if (ingot) await bot.equip(ingot, 'hand');
  await H.sleep(500);
  await rc.cmds(['summon minecraft:piglin 2.5 201 0.5']);
  await H.sleep(500);
  const piglins = Object.values(bot.entities).filter((e) => e && e.name === 'piglin');
  const itemsBefore = itemIds(bot);
  if (piglins.length > 0) await bot.activateEntity(piglins[0]);
  let barter = null;
  try {
    barter = await H.waitFor(
      () => itemIds(bot).find((id) => !itemsBefore.includes(id)) || null,
      { timeout: 12000, interval: 250, label: 'barter loot' }
    );
  } catch (e) {
    barter = null;
  }
  rows.check('barter_loot_thrown', !!barter, barter, 'new item entity');

  const ok = H.finish('piglin-smoke', args, rows.rows, {
    healthAfterAttack: hp1,
    healthAfterHelmet: hp3,
    barterItem: barter
  });
  bot.quit();
  await H.sleep(200);
  process.exit(ok ? 0 : 1);
})().catch((e) => {
  console.error('ERROR', e && e.stack ? e.stack : e);
  process.exit(1);
});
