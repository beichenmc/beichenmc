// Summon-sweep metadata decode audit.
//
// Spawns one mineflayer client near the player, then RCON-summons every
// ported mob type in front of it. The strict decode guard in
// `lib/harness` turns any clientbound entity_metadata the client's
// protocol layer cannot decode (the S1 "Invalid entity data item type"
// disconnect class) into a recorded error; we assert the count is 0.
//
//   node tools/bots/metadata_sweep.js [host] [port] [rconPort] [rconPass]
// Slot 3: node tools/bots/metadata_sweep.js 127.0.0.1 25630 25730 smoke
const H = require('./lib/harness');

// Every mob type the server can `summon` (MobData::new covers these).
// Grouped so the previously-broken arms (wolf/cat/bee/fox/glow_squid/
// nautilus/panda/sniffer/zombie_nautilus) run first for a fast fail.
const TYPES = [
  // S1-reported + same-class fixes
  'wolf', 'cat', 'bee', 'fox', 'glow_squid', 'nautilus', 'panda',
  'sniffer', 'zombie_nautilus',
  // TamableAnimal class
  'parrot', 'ocelot', 'horse', 'donkey', 'mule', 'llama', 'wolf',
  'camel', 'trader_llama', 'skeleton_horse', 'zombie_horse',
  // variant-holder classes
  'cow', 'pig', 'chicken', 'frog', 'mooshroom', 'rabbit', 'axolotl',
  'tropical_fish', 'villager', 'zombie_villager', 'painting',
  // AgeableMob + others
  'allay', 'armadillo', 'bat', 'blaze', 'bogged', 'breeze', 'camel_husk',
  'cave_spider', 'cod', 'copper_golem', 'creeper', 'dolphin', 'drowned',
  'elder_guardian', 'endermite', 'evoker', 'ghast', 'giant', 'goat',
  'guardian', 'happy_ghast', 'hoglin', 'husk', 'illusioner', 'iron_golem',
  'magma_cube', 'parched', 'phantom', 'piglin', 'piglin_brute', 'pillager',
  'polar_bear', 'pufferfish', 'ravager', 'salmon', 'shulker', 'silverfish',
  'skeleton', 'slime', 'spider', 'squid', 'stray', 'strider', 'tadpole',
  'turtle', 'vex', 'vindicator', 'wandering_trader', 'warden', 'witch',
  'wither', 'wither_skeleton', 'zoglin', 'zombie', 'zombified_piglin',
  'creaking', 'tadpole', 'enderman', 'snow_golem',
];

function uniq(a) { return [...new Set(a)]; }

async function main() {
  const { host, port, rconPort, rconPass } = H.parseArgs();
  const user = 'metasweep';
  const rc = H.rconClient(host, rconPort, rconPass);
  const bot = await H.spawnBot({ host, port, username: user });
  await bot.waitForTicks(10);

  const me = bot.entity;
  if (!me) { console.error('no player entity'); process.exit(2); }
  const p = me.position;
  // Summon line: a row 3 blocks in front, spread along X.
  const types = uniq(TYPES);
  const res = { types: [], decodeErrors: null };

  let x = Math.floor(p.x) - Math.floor(types.length / 2);
  const z = Math.floor(p.z) + 3;
  const y = Math.floor(p.y);
  for (const t of types) {
    try {
      await rc.cmd(`summon minecraft:${t} ${x} ${y} ${z}`);
    } catch (e) {
      res.types.push({ t, summon: 'err', e: String(e && e.message || e) });
    }
    res.types.push({ t, summon: 'ok' });
    x += 1;
    await H.sleep(30);
  }
  // Let all entity_metadata packets land.
  await bot.waitForTicks(30);
  await H.sleep(300);

  const errs = H.getDecodeErrors();
  res.decodeErrors = errs;
  const counts = {};
  for (const e of errs) {
    const k = e.packet || '?';
    counts[k] = (counts[k] || 0) + 1;
  }
  console.log(`summoned=${types.length} decodeErrors=${errs.length}`);
  if (errs.length) {
    console.log('decode error packets:', JSON.stringify(counts));
    for (const e of errs.slice(0, 12)) {
      console.log(`  [${e.packet}] ${e.error}`);
    }
  }
  require('fs').writeFileSync(
    require('path').join(__dirname, 'results', 'metadata_sweep.json'),
    JSON.stringify(res, null, 1)
  );
  try { bot.quit(); } catch (_) {}
  process.exit(errs.length ? 1 : 0);
}

main().catch((e) => { console.error(e && e.stack || e); process.exit(2); });
