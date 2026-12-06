// bucket_client_diff.js — bucket clicks sent the way the 26.2 client sends them.
//
// bucket_diff.js sends one `use_item` per case. A real client right-clicking a
// BLOCK sends two packets: `block_place` (ServerboundUseItemOnPacket) for the
// crosshair block, then `use_item` (ServerboundUseItemPacket with yaw/pitch),
// because a bucket's `Item.useOn` predicts PASS. This script does exactly that
// and reads the server truth (teleport away and back so the client re-reads
// the chunk) for every case.
//
// Run with the 26.2 native bots against the vanilla oracle (WSL):
//   BEICHEN_BOT_PROTOCOL=26.2 node bucket_client_diff.js 127.0.0.1 25590 25591 oracle
const H = require('./lib/harness');
const sleep = H.sleep;
const V = H.Vec3;

const NAME = 'BkSeq';
const STAND = [0.5, 201, 0.5];
const FLOOR = 'fill -1 200 -2 5 200 2 minecraft:stone';
const CLEAR = 'fill -1 201 -2 5 204 2 minecraft:air';

let useSeq = 30000;
let placeSeq = 30000;

function toNotchYaw(yaw) { return 180 - (yaw * 180) / Math.PI; }
function toNotchPitch(pitch) { return (-pitch * 180) / Math.PI; }

// Vanilla right-click on a block: UseItemOn at the crosshair block (cursor =
// hit point minus block pos), then UseItem with the client's rotation.
function clientClick(bot, pos, face, aim) {
  placeSeq += 1;
  bot._client.write('block_place', {
    hand: 0,
    location: { x: pos[0], y: pos[1], z: pos[2] },
    direction: face,
    cursorX: aim[0] - pos[0],
    cursorY: aim[1] - pos[1],
    cursorZ: aim[2] - pos[2],
    insideBlock: false,
    worldBorderHit: false,
    sequence: placeSeq,
  });
  useSeq += 1;
  bot._client.write('use_item', {
    hand: 0,
    sequence: useSeq,
    rotation: { x: toNotchYaw(bot.entity.yaw), y: toNotchPitch(bot.entity.pitch) },
  });
  bot.swingArm();
}

// Hit-point aim without UseItemOn (pure UseItem, e.g. a MISS on the client).
function useOnly(bot) {
  useSeq += 1;
  bot._client.write('use_item', {
    hand: 0,
    sequence: useSeq,
    rotation: { x: toNotchYaw(bot.entity.yaw), y: toNotchPitch(bot.entity.pitch) },
  });
  bot.swingArm();
}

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

function cell(bot, c) {
  const b = bot.blockAt(new V(c[0], c[1], c[2]));
  if (!b) return '?';
  return `${b.name.replace('minecraft:', '')}${props(b)}`;
}

function held(bot) {
  const h = bot.heldItem;
  return h ? h.name.replace('minecraft:', '') : 'empty';
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, [NAME]);
  await rc.cmd('gamerule minecraft:random_tick_speed 0');
  await sleep(800);

  // id, item, pre-commands, aim (world point), click {pos, face}, watch cells, sneak?, look?
  const cases = [
    ...[1, 2, 3, 4].map((d) => ({
      id: `water_floor_d${d}`, item: 'water_bucket', pre: [FLOOR],
      aim: [d + 0.5, 201.0, 0.5], click: [[d, 200, 0], 1], watch: [[d, 201, 0]],
    })),
    ...[1, 2, 3, 4].map((d) => ({
      id: `lava_floor_d${d}`, item: 'lava_bucket', pre: [FLOOR],
      aim: [d + 0.5, 201.0, 0.5], click: [[d, 200, 0], 1], watch: [[d, 201, 0]],
    })),
    { id: 'wall_west_y201.2', item: 'water_bucket', pre: [FLOOR, 'setblock 2 201 0 minecraft:stone'],
      aim: [2.0, 201.2, 0.5], click: [[2, 201, 0], 4], watch: [[1, 201, 0], [2, 201, 0]] },
    { id: 'wall_west_y201.8', item: 'water_bucket', pre: [FLOOR, 'setblock 2 201 0 minecraft:stone'],
      aim: [2.0, 201.8, 0.5], click: [[2, 201, 0], 4], watch: [[1, 201, 0], [2, 201, 0]] },
    { id: 'slab_top_sneak', item: 'water_bucket', pre: [FLOOR, 'setblock 2 201 0 minecraft:stone_slab[type=bottom]'],
      aim: [2.5, 201.5, 0.5], click: [[2, 201, 0], 1], watch: [[2, 201, 0], [2, 202, 0]], sneak: true,
      look: [-90, 21.06] },
    { id: 'slab_waterlogged_top', item: 'water_bucket',
      pre: [FLOOR, 'setblock 2 201 0 minecraft:stone_slab[type=bottom,waterlogged=true]'],
      aim: [2.5, 201.5, 0.5], click: [[2, 201, 0], 1], watch: [[2, 201, 0], [2, 202, 0]] },
    { id: 'adventure_floor_d1', item: 'water_bucket', pre: [FLOOR], gamemode: 'adventure',
      aim: [1.5, 201.0, 0.5], click: [[1, 200, 0], 1], watch: [[1, 201, 0]] },
    { id: 'slab_top_plain', item: 'water_bucket', pre: [FLOOR, 'setblock 2 201 0 minecraft:stone_slab[type=bottom]'],
      aim: [2.5, 201.5, 0.5], click: [[2, 201, 0], 1], watch: [[2, 201, 0], [2, 202, 0]] },
    { id: 'pickup_water_source', item: 'bucket', pre: [FLOOR, 'setblock 2 201 0 minecraft:water'],
      aim: [2.5, 201.0, 0.5], click: [[2, 200, 0], 1], watch: [[2, 201, 0], [1, 201, 0]] },
    { id: 'miss_no_block_use_only', item: 'water_bucket', pre: [FLOOR],
      aim: [2.5, 205.0, 0.5], click: null, watch: [[2, 201, 0], [2, 202, 0]] },
  ];

  const results = [];
  for (const c of cases) {
    await rc.cmd(CLEAR);
    await sleep(500);
    await rc.cmd(CLEAR);
    await sleep(300);
    for (const pre of c.pre) await rc.cmd(pre);
    await rc.cmd(`tp ${NAME} ${STAND[0]} ${STAND[1]} ${STAND[2]}`);
    await rc.cmd(`clear ${NAME}`);
    await rc.cmd(`gamemode ${c.gamemode || 'survival'} ${NAME}`);
    await rc.cmd(`give ${NAME} minecraft:${c.item} 1`);
    await sleep(600);
    const it = bot.inventory.items().find((i) => i.name === c.item);
    if (!it) throw new Error(`no ${c.item}`);
    await bot.equip(it, 'hand');
    if (c.sneak) { await bot.setControlState('sneak', true); await sleep(400); }
    await sleep(150);
    if (c.look) {
      bot.look((180 - c.look[0]) * Math.PI / 180, -c.look[1] * Math.PI / 180, true);
    } else {
      await bot.lookAt(new V(c.aim[0], c.aim[1], c.aim[2]));
    }
    await sleep(250);
    const before = c.watch.map((w) => cell(bot, w));
    if (c.click) clientClick(bot, c.click[0], c.click[1], c.aim);
    else useOnly(bot);
    await sleep(200);
    const early = c.watch.map((w) => cell(bot, w));
    await sleep(600);
    const after = c.watch.map((w) => cell(bot, w));
    if (c.sneak) await bot.setControlState('sneak', false);
    // Server truth: hop far away and back so the client re-reads the chunk.
    await rc.cmd(`tp ${NAME} 200.5 201 200.5`);
    await sleep(500);
    await rc.cmd(`tp ${NAME} ${STAND[0]} ${STAND[1]} ${STAND[2]}`);
    await sleep(700);
    const truth = c.watch.map((w) => cell(bot, w));
    results.push({
      id: c.id, item: c.item, watch: c.watch.map((w) => w.join(',')),
      before, early, after, truth, hand: held(bot),
    });
    await sleep(200);
  }
  console.log(JSON.stringify({ host: args.host, port: args.port, results }, null, 1));
  try { bot.quit(); } catch (_) {}
  process.exit(0);
})().catch((e) => { console.error('ERROR', (e && e.stack) || e); process.exit(1); });
