// bucket_diff.js — bucket placement matrix (S1 bug 4).
//
// For each case: build the target with RCON, teleport the bot to a fixed
// stand-off, aim at a fixed point on the target (the server re-runs
// `getPlayerPOVHitResult`, so only the LOOK matters), use the bucket with a
// `use_item` packet, then read the CLIENT's own view (mineflayer's chunk
// cache = what a real client shows after prediction + any rollback) of the
// clicked cell, its six neighbours and the held item.
//
// Report per case, as offsets relative to the clicked cell (2,201,0):
//   - `src`: the offsets that hold a SOURCE (level=0) water block right after
//     the use (200 ms — before flow spreads),
//   - `block`: the clicked cell's block name+properties,
//   - `nb`: neighbours holding any fluid,
//   - `hand`: held item after the use (water_bucket = the use failed).
//
// Usage: node bucket_diff.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');
const sleep = H.sleep;
const V = H.Vec3;

const NAME = 'BkDiff';
const CLICK = [2, 201, 0];
const OFFSETS = [[0, 0, 0], [0, 1, 0], [1, 0, 0], [-1, 0, 0], [0, 0, 1], [0, 0, -1], [0, -1, 0]];

function props(b) {
  try {
    const p = b.getProperties();
    const keys = Object.keys(p);
    if (!keys.length) return '';
    return '[' + keys.map((k) => `${k}=${p[k]}`).join(',') + ']';
  } catch (_) {
    return '';
  }
}
function hand(bot) {
  const held = bot.heldItem;
  return held ? held.name.replace('minecraft:', '') : 'empty';
}
function snap(bot) {
  const out = { src: [], nb: [], block: null };
  for (const [dx, dy, dz] of OFFSETS) {
    const b = bot.blockAt(new V(CLICK[0] + dx, CLICK[1] + dy, CLICK[2] + dz));
    if (!b) continue;
    const name = b.name.replace('minecraft:', '');
    const pr = props(b);
    const off = `${dx},${dy},${dz}`;
    if (dx === 0 && dy === 0 && dz === 0) out.block = `${name}${pr}`;
    if (name === 'water' || name === 'lava') {
      const lvl = b.getProperties && b.getProperties().level;
      if (String(lvl) === '0') out.src.push(`${off}:${name}`);
      else out.nb.push(`${off}:${name}[${lvl}]`);
    }
  }
  return out;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, [NAME]);
  await rc.cmd('gamerule minecraft:random_tick_speed 0');
  await sleep(800);

  const results = [];
  const cases = [
    { id: 'stone_top', block: 'stone', stand: [0.5, 201, 0.5], aim: [2.5, 202.0, 0.5], item: 'water_bucket' },
    { id: 'stone_side_w', block: 'stone', stand: [0.5, 201, 0.5], aim: [2.0, 201.6, 0.5], item: 'water_bucket' },
    { id: 'grass_top', block: 'grass_block', stand: [0.5, 201, 0.5], aim: [2.5, 202.0, 0.5], item: 'water_bucket' },
    { id: 'dirt_top', block: 'dirt', stand: [0.5, 201, 0.5], aim: [2.5, 202.0, 0.5], item: 'water_bucket' },
    { id: 'sand_top', block: 'sand', stand: [0.5, 201, 0.5], aim: [2.5, 202.0, 0.5], item: 'water_bucket' },
    { id: 'lava_stone_top', block: 'stone', stand: [0.5, 201, 0.5], aim: [2.5, 202.0, 0.5], item: 'lava_bucket' },
    { id: 'slab_top', block: 'stone_slab[type=bottom]', stand: [0.5, 201, 0.5], aim: [2.5, 201.5, 0.5], item: 'water_bucket' },
    { id: 'slab_waterlogged', block: 'stone_slab[type=bottom,waterlogged=true]', stand: [0.5, 201, 0.5], aim: [2.5, 201.5, 0.5], item: 'water_bucket' },
    { id: 'slab_sneak', block: 'stone_slab[type=bottom]', stand: [0.5, 201, 0.5], aim: [2.5, 201.5, 0.5], item: 'water_bucket', sneak: true },
    { id: 'fence_side', block: 'oak_fence', stand: [0.5, 201, 0.5], aim: [2.0, 201.9, 0.5], item: 'water_bucket' },
    { id: 'plant_side', block: 'dirt', pre: ['setblock 2 201 0 minecraft:short_grass'], stand: [0.5, 201, 0.5], aim: [2.13, 201.4, 0.5], item: 'water_bucket' },
    { id: 'torch_top', block: 'stone', pre: ['setblock 2 201 0 minecraft:torch'], stand: [0.5, 201, 0.5], aim: [2.5, 201.7, 0.5], item: 'water_bucket' },
    { id: 'stone_side_empty_bucket', block: 'stone', pre: ['setblock 2 201 1 minecraft:water'], stand: [0.5, 201, 0.5], aim: [2.5, 201.5, 1.5], item: 'bucket' },
  ];

  for (const c of cases) {
    await rc.cmd('fill -1 201 -2 5 204 2 minecraft:air');
    await sleep(700);
    await rc.cmd('fill -1 201 -2 5 204 2 minecraft:air');
    await sleep(300);
    await rc.cmd('setblock 2 200 0 minecraft:stone');
    if (c.block === 'dirt') await rc.cmd('setblock 2 200 0 minecraft:dirt');
    await rc.cmd(`setblock 2 201 0 minecraft:${c.block}`);
    for (const pre of c.pre || []) await rc.cmd(pre);
    await rc.cmd(`tp ${NAME} ${c.stand[0]} ${c.stand[1]} ${c.stand[2]}`);
    await rc.cmd(`clear ${NAME}`);
    await rc.cmd(`give ${NAME} minecraft:${c.item} 1`);
    await sleep(600);
    const it = bot.inventory.items().find((i) => i.name === c.item);
    if (!it) throw new Error(`no ${c.item}`);
    await bot.equip(it, 'hand');
    if (c.sneak) await (async () => { await bot.setControlState('sneak', true); await sleep(400); })();
    await sleep(150);
    await bot.lookAt(new V(c.aim[0], c.aim[1], c.aim[2]));
    await sleep(250);
    const before = snap(bot);
    H.useHeldItem(bot);
    await sleep(200);
    const early = snap(bot);
    await sleep(600);
    const after = snap(bot);
    if (c.sneak) await bot.setControlState('sneak', false);
    // Server-side truth: hop 200 blocks away and back so the client drops
    // its predicted state and re-reads the chunk from the server.
    await rc.cmd(`tp ${NAME} 200.5 201 200.5`);
    await sleep(500);
    await rc.cmd(`tp ${NAME} ${c.stand[0]} ${c.stand[1]} ${c.stand[2]}`);
    await sleep(700);
    const truth = snap(bot);
    results.push({ id: c.id, item: c.item, before, early, after, truth, hand: hand(bot) });
    await sleep(200);
  }
  console.log(JSON.stringify({ host: args.host, port: args.port, results }, null, 1));
  try { bot.quit(); } catch (_) {}
  process.exit(0);
})().catch((e) => { console.error('ERROR', (e && e.stack) || e); process.exit(1); });
