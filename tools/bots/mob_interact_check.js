// mob_interact_check.js — real-client `ServerboundInteractPacket` check.
//
// Drives the entity right-click path (`Player.interactOn` → `Mob.mobInteract`)
// with a mineflayer client instead of the in-process testkit: the wire packet
// is the thing under test, so this must not be faked with a raw hand-written
// frame. Vanilla 26.1 `ServerboundInteractPacket`
// (`ServerboundInteractPacket`) is
// `VarInt entityId | InteractionHand (VarInt) | Vec3.LP_STREAM_CODEC |
// bool usingSecondaryAction`; mineflayer's `bot.activateEntity` writes
// `use_entity {target, hand, location, sneaking}` (minecraft-data 26.1
// `packet_use_entity`), i.e. the same bytes.
//
// Scenarios:
//   1. wheat on two adult cows → both enter love, `BreedGoal` breeds, the
//      baby cow shows up in the client's entity list;
//   2. shears on a sheep → the shearing loot table drops wool, visible as a
//      fresh item entity.
//
// Usage: node mob_interact_check.js <host> <port> <rcon-port> <rcon-pass>
'use strict';
const H = require('./lib/harness');

const args = H.parseArgs();

function cowIds(bot) {
  return Object.values(bot.entities).filter((e) => e && e.name === 'cow').map((e) => e.id);
}
function itemIds(bot) {
  return Object.values(bot.entities).filter((e) => e && e.name === 'item').map((e) => e.id);
}
function sheepIds(bot) {
  return Object.values(bot.entities).filter((e) => e && e.name === 'sheep').map((e) => e.id);
}

(async () => {
  const rows = H.checks();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: 'MobInteract' });
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, ['MobInteract']);
  await H.sleep(1000);

  // --- 1. breed two cows with wheat ------------------------------------
  await rc.cmds([
    'summon minecraft:cow 2.5 201 0.5',
    'summon minecraft:cow 4.5 201 0.5',
    'give MobInteract minecraft:wheat 2'
  ]);
  await H.sleep(1000);
  const before = cowIds(bot);
  rows.check('cows_summoned', before.length === 2, before.length, 2);

  const wheat = bot.inventory.items().find((i) => i.name === 'wheat');
  if (!wheat) throw new Error('wheat missing from the inventory mirror');
  await bot.equip(wheat, 'hand');

  for (const id of before) {
    const cow = bot.entities[id];
    await bot.activateEntity(cow);
    await H.sleep(250);
  }
  // `Animal.mobInteract` consumes one wheat per cow (the client mirror
  // resyncs via the server's slot update).
  await H.sleep(1000);
  rows.check(
    'wheat_consumed',
    bot.inventory.items().filter((i) => i.name === 'wheat').length === 0,
    bot.inventory.items().map((i) => `${i.name}x${i.count}`),
    []
  );

  let baby = null;
  try {
    baby = await H.waitFor(
      () => {
        const now = cowIds(bot).filter((id) => !before.includes(id));
        return now.length > 0 ? now[0] : null;
      },
      { timeout: 15000, interval: 250, label: 'a baby cow to spawn' }
    );
  } catch (e) {
    rows.check('baby_cow_spawned', false, cowIds(bot), '3rd cow eid');
    throw e;
  }
  const babyEnt = bot.entities[baby];
  rows.check('baby_cow_spawned', !!babyEnt, baby, 'new eid');
  // `AgeableMob.DATA_BABY_ID` = metadata 16 (boolean; minecraft-data 26.1
  // `entitiesByName.cow.metadataKeys[16] === 'baby'`).
  const meta = (babyEnt && babyEnt.metadata) || {};
  rows.check('baby_flag_set', meta[16] === true, meta[16] === undefined ? null : meta[16], true);

  // --- 2. shear a sheep -------------------------------------------------
  await rc.cmds(['summon minecraft:sheep 2.5 201 -1.5', 'give MobInteract minecraft:shears 1']);
  await H.sleep(1000);
  const sheeps = sheepIds(bot);
  const itemsBefore = itemIds(bot);
  rows.check('sheep_summoned', sheeps.length === 1, sheeps.length, 1);

  const shears = bot.inventory.items().find((i) => i.name === 'shears');
  if (!shears) throw new Error('shears missing from the inventory mirror');
  await bot.equip(shears, 'hand');
  if (sheeps.length > 0) await bot.activateEntity(bot.entities[sheeps[0]]);

  let wool = null;
  try {
    wool = await H.waitFor(
      () => itemIds(bot).find((id) => !itemsBefore.includes(id)) || null,
      { timeout: 5000, interval: 200, label: 'wool to drop' }
    );
  } catch (e) {
    rows.check('wool_item_entity_dropped', false, itemIds(bot), '>=1 new item entity');
    throw e;
  }
  rows.check('wool_item_entity_dropped', !!wool, wool, 'new item eid');

  const ok = H.finish('mob-interact', args, rows.rows, {
    cowsBefore: before,
    baby,
    woolItem: wool
  });
  bot.quit();
  await H.sleep(200);
  process.exit(ok ? 0 : 1);
})().catch((e) => {
  console.error('ERROR', e && e.stack ? e.stack : e);
  process.exit(1);
});
