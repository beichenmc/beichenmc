// Live smoke for the M? decoration/projectile slice: every newly ported
// non-living entity is summoned on a real server and a real mineflayer bot
// must decode the add-entity + metadata packets without a single parse
// error.
//
// Covered: item_frame, glow_item_frame, painting, lightning_bolt,
// llama_spit, fishing_bobber (cast by the bot's own rod), plus the
// charged-creeper acceptance (a lightning strike on a creeper).
//
//   cargo xtask bots <k> miscent_sweep.js
// or: node miscentsweep.js <host> <gamePort> <rconPort> <rconPass>
'use strict';
const path = require('path');
const H = require(path.join(__dirname, 'lib', 'harness.js'));

const SCENARIO = 'miscent_sweep';
const NAME = 'BotSweep';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 300000);

  const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
  H.attachDecodeGuard(bot, NAME);
  H.watchChunks(bot, NAME);
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, [NAME]);
  await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
  await rc.cmd('gamerule minecraft:spawn_mobs false');
  await H.sleep(1200);

  // A small wall so the frames/painting have something to hang on (they
  // are block-attached; the 100-tick survive gate would reap a floating
  // one before the client could draw it for long).
  await rc.cmd('fill 1 201 3 3 204 3 minecraft:stone');
  await H.sleep(400);

  /** Wait until the bot tracks an entity of `name` within `radius`. */
  async function seen(name, radius) {
    const t0 = Date.now();
    while (Date.now() - t0 < 4000) {
      for (const e of Object.values(bot.entities)) {
        if (e && e.name === name && e.position
            && bot.entity.position.distanceTo(e.position) <= radius) {
          return e;
        }
      }
      await H.sleep(100);
    }
    return null;
  }

  /** Summon + assert the client decoded it. */
  async function summonAndSee(label, cmd, name, radius = 12) {
    await rc.cmd(cmd);
    const e = await seen(name, radius);
    check(label, !!e, e ? `at ${e.position}` : `no ${name} within ${radius}`);
    return e;
  }

  await summonAndSee(
    'item_frame decodes',
    'summon minecraft:item_frame 2.5 202 4.5 {Facing:2}',
    'item_frame',
  );
  await summonAndSee(
    'glow_item_frame decodes',
    'summon minecraft:glow_item_frame 2.5 203 4.5 {Facing:2}',
    'glow_item_frame',
  );
  await summonAndSee(
    'painting decodes',
    'summon minecraft:painting 2.5 204 4.5 {facing:"north"}',
    'painting',
  );
  await summonAndSee(
    'lightning_bolt decodes',
    'summon minecraft:lightning_bolt 3.5 202 3.5',
    'lightning_bolt',
  );
  await summonAndSee(
    'llama_spit decodes',
    'summon minecraft:llama_spit 1.5 204 1.5 {Motion:[0.0,0.0,0.0]}',
    'llama_spit',
  );

  // The utility/decoration entities: marker (NEVER sent), the ominous item
  // spawner, the eye of ender, the interaction hitbox and the three display
  // types — every clientbound packet must decode.
  await rc.cmd('summon minecraft:marker 0.5 202 0.5');
  await H.sleep(800);
  const markerSeen = Object.values(bot.entities).filter((e) => e && e.name === 'marker');
  check(
    'marker is never sent',
    markerSeen.length === 0,
    markerSeen.length
      ? markerSeen
          .map((e) => `id=${e.id} type=${e.type} pos=${JSON.stringify(e.position)}`)
          .join('; ')
      : 'no marker in the client entity table',
  );
  await summonAndSee(
    'ominous_item_spawner decodes',
    'summon minecraft:ominous_item_spawner 3.5 203 3.5 ' +
      '{item:{id:"minecraft:diamond",count:1},spawn_item_after_ticks:20L}',
    'ominous_item_spawner',
  );
  await summonAndSee(
    'eye_of_ender decodes',
    'summon minecraft:eye_of_ender 2.5 205 2.5 {Motion:[0.2,0.0,0.0]}',
    'eye_of_ender',
  );
  await summonAndSee(
    'interaction decodes',
    'summon minecraft:interaction 1.5 202 2.5 {width:2.0f,height:3.0f,response:1b}',
    'interaction',
  );
  await summonAndSee(
    'block_display decodes',
    'summon minecraft:block_display 4.5 205 4.5 {block_state:{Name:"minecraft:gold_block"},billboard:"center"}',
    'block_display',
  );
  await summonAndSee(
    'item_display decodes',
    'summon minecraft:item_display 5.5 205 4.5 {item:{id:"minecraft:diamond_sword",count:1},item_display:"head"}',
    'item_display',
  );
  await summonAndSee(
    'text_display decodes',
    'summon minecraft:text_display 6.5 205 4.5 {text:\'{"text":"hello"}\',see_through:1b}',
    'text_display',
  );

  // The charged-creeper acceptance on a live server: summon a creeper,
  // strike it, and read the charge off the CLIENT's parsed metadata
  // (`Creeper.DATA_IS_POWERED`, index 16) — `data get entity <selector>`
  // is not supported by every server under test, but every real client
  // parses the flag.
  await rc.cmd('summon minecraft:creeper 5.5 201 1.5');
  await H.sleep(800);
  const creeper0 = Object.values(bot.entities).find((e) => e && e.name === 'creeper');
  check('creeper spawned', !!creeper0, creeper0 ? `id ${creeper0.id}` : 'none');
  await rc.cmd('summon minecraft:lightning_bolt 5.5 201.5 1.5');
  await H.sleep(1500);
  const creeper = creeper0 && bot.entities[creeper0.id] ? bot.entities[creeper0.id] : null;
  // Index 17 is `Creeper.DATA_IS_POWERED` (`Creeper`; 16 is
  // the swell direction, 18 the ignited flag).
  const poweredFlag = creeper && creeper.metadata ? creeper.metadata[17] : undefined;
  check('lightning charges a creeper', poweredFlag === true || Number(poweredFlag) === 1, `metadata[17]=${JSON.stringify(poweredFlag)}`);

  // The bot casts its own rod: the bobber must appear and then vanish on
  // retrieve (the whole cast/retrieve path over real packets).
  await rc.cmd(`give ${NAME} minecraft:fishing_rod 1`);
  await rc.cmd('gamerule minecraft:fire_spread_radius_around_player 0');
  await H.sleep(600);
  const rod = bot.inventory.items().find((i) => i.name === 'fishing_rod');
  if (rod) {
    await bot.equip(rod, 'hand');
    await H.sleep(300);
    H.useHeldItem(bot);
    const bob = await seen('fishing_bobber', 24);
    check('fishing_bobber decodes (real cast)', !!bob, bob ? `at ${bob.position}` : 'no bobber');
    H.useHeldItem(bot);
    await H.sleep(800);
    const gone = await seen('fishing_bobber', 24);
    check('bobber retrieved', !gone, gone ? 'still present' : 'gone');
  } else {
    check('fishing rod granted', false, 'no rod in inventory');
  }

  const chunkSummary = H.chunkSummary();
  check('no out-of-range chunk packets', chunkSummary.count === 0, JSON.stringify(chunkSummary));
  const dec = H.decodeSummary();
  metrics.decode_errors = dec.count;
  check('zero client decode errors', dec.count === 0, JSON.stringify(dec.byPacket));

  await rc.cmd('kill @e[type=lightning_bolt]');
  await rc.cmd('kill @e[type=creeper]');
  await rc.cmd('kill @e[type=item_frame]');
  await rc.cmd('kill @e[type=glow_item_frame]');
  await rc.cmd('kill @e[type=painting]');
  await rc.cmd('kill @e[type=llama_spit]');
  await rc.cmd('kill @e[type=fishing_bobber]');
  await rc.cmd('kill @e[type=marker]');
  await rc.cmd('kill @e[type=ominous_item_spawner]');
  await rc.cmd('kill @e[type=eye_of_ender]');
  await rc.cmd('kill @e[type=interaction]');
  await rc.cmd('kill @e[type=block_display]');
  await rc.cmd('kill @e[type=item_display]');
  await rc.cmd('kill @e[type=text_display]');
  bot.quit();
  const ok = H.finish(SCENARIO, args, rows, metrics);
  setTimeout(() => process.exit(ok ? 0 : 1), 500);
})().catch((e) => {
  console.error('FAIL', e && e.stack ? e.stack : e);
  process.exit(1);
});
