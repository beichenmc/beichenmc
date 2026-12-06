// place_diff.js — live BlockItem.useOn / useOn-item behaviour vs the vanilla oracle.
//
// Scripted placements on both servers; the oracle's row IS the expected value.
// Run with both servers up:
//   node place_diff.js
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --name <botName>
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25630:25730:smoke  (slot 3)
// Exit 0 = identical rows on both servers, 1 = any diff/error.
const H = require('./lib/harness');

const argv = process.argv.slice(2);
function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25630, rconPort: 25730, rconPass: 'smoke' };
let BOTNAME = 'PlaceD';
const only = [];
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--name') BOTNAME = argv[++i];
  else only.push(argv[i]);
}

function cell(bot, x, y, z) {
  const b = bot.blockAt(new H.Vec3(x, y, z));
  if (!b || b.name === 'air' || b.type === 0) return 'air';
  let props = {};
  try { props = b.getProperties ? b.getProperties() : (b._properties || {}); } catch (_) { props = {}; }
  const keys = Object.keys(props || {}).sort();
  const body = keys.map((k) => `${k}=${props[k]}`).join(',');
  // Sign lines, when the server pushed a clientbound `update_sign`.
  const text = Array.isArray(b.signText) ? `|text=${JSON.stringify(b.signText)}` : '';
  return body ? `${b.name}[${body}]${text}` : `${b.name}${text}`;
}

function cells(bot, list) {
  const out = {};
  for (const [k, x, y, z] of list) out[k] = cell(bot, x, y, z);
  return out;
}

async function tp(bot, rc, name, x, y, z) {
  await rc.cmd(`tp ${name} ${x} ${y} ${z}`);
  await H.waitFor(
    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(x, y, z)) < 1.6,
    { label: `tp ${x} ${y} ${z}` }
  );
}

async function giveEquip(bot, rc, name, item, n) {
  await rc.cmd(`give ${name} minecraft:${item} ${n || 16}`);
  await H.waitFor(
    () => bot.inventory.items().some((i) => i.name === item),
    { label: `give ${item}` }
  );
  const it = bot.inventory.items().find((i) => i.name === item);
  await bot.equip(it, 'hand');
  await H.sleep(120);
}

async function placeOn(bot, x, y, z, dx, dy, dz) {
  const ref = bot.blockAt(new H.Vec3(x, y, z));
  if (!ref) throw new Error(`no block at ${x},${y},${z}`);
  await bot.placeBlock(ref, new H.Vec3(dx, dy, dz));
  await H.sleep(250);
}

let useOnSeq = 20000;
/// Raw `block_place` (vanilla `ServerboundUseItemOnPacket`) with an explicit
/// hand — mirrors mineflayer's `_genericPlace` payload but lets the offhand
/// (hand=1) and replace-clicked merge cases be exercised.
function writeUseOn(bot, pos, direction, hand, cursor) {
  useOnSeq += 1;
  const c = cursor || {
    x: 0.5,
    y: direction === 1 ? 1 : direction === 0 ? 0 : 0.5,
    z: 0.5,
  };
  bot._client.write('block_place', {
    hand,
    location: { x: pos.x, y: pos.y, z: pos.z },
    direction,
    cursorX: c.x,
    cursorY: c.y,
    cursorZ: c.z,
    insideBlock: false,
    worldBorderHit: false,
    sequence: useOnSeq,
  });
  try { bot.swingArm(); } catch (_) {}
}

/// Server-side sign text via RCON `data get block` (filter-less round trip).
async function signText(rc, x, y, z) {
  let out = '';
  try { out = String(await rc.cmd(`data get block ${x} ${y} ${z}`)); } catch (_) { return 'query-failed'; }
  return ['Hello', 'from', 'place', 'diff'].filter((w) => out.includes(w)).join(',');
}

/// `H.spawnBot` has no timeout: a login that never reaches `spawn` would
/// hang the whole run. Fail loudly instead.
async function spawnOrFail(ep, name, timeoutMs = 25000) {
  return Promise.race([
    H.spawnBot({ host: ep.host, port: ep.port, username: name }),
    H.sleep(timeoutMs).then(() => {
      throw new Error(`spawn timeout after ${timeoutMs}ms for ${name} on ${ep.host}:${ep.port}`);
    }),
  ]);
}

async function prep(ep, name) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await spawnOrFail(ep, name);
  await H.waitFor(() => bot.entity, { label: 'spawned' });
  await rc.cmd(`tp ${name} 0.5 201 0.5`);
  await H.waitFor(
    () => bot.entity && bot.entity.position.distanceTo(new H.Vec3(0.5, 201, 0.5)) < 1.5,
    { label: 'tp landed' }
  );
  await H.setupPlatform(rc, [name]);
  await rc.cmds([
    'gamerule minecraft:keep_inventory true',
    'gamerule minecraft:block_drops true',
    `gamemode survival ${name}`,
    `clear ${name}`,
  ]);
  await H.sleep(400);
  return { rc, bot };
}

async function resetAir(rc, x0, y0, z0, x1, y1, z1) {
  await rc.cmd(`fill ${x0} ${y0} ${z0} ${x1} ${y1} ${z1} minecraft:air`);
}

/// Total count of `item` across the bot's inventory.
function countItem(bot, item) {
  return bot.inventory.items().filter((i) => i.name === item).reduce((n, i) => n + i.count, 0);
}

/// Nearest dropped-item entity (the popped block's stack).
function findItemEntity(bot, maxDist = 8) {
  const p = bot.entity && bot.entity.position;
  if (!p) return null;
  return (
    Object.values(bot.entities).find(
      (e) => e.name === 'item' && e.position && e.position.distanceTo(p) <= maxDist
    ) || null
  );
}

function itemEntityCount(bot, maxDist = 8) {
  const p = bot.entity && bot.entity.position;
  if (!p) return 0;
  return Object.values(bot.entities).filter(
    (e) => e.name === 'item' && e.position && e.position.distanceTo(p) <= maxDist
  ).length;
}

/// Wait (up to 4 s) for a new dropped-item entity to show up.
async function waitForItemDelta(bot, before, timeoutMs = 4000) {
  const t0 = Date.now();
  for (;;) {
    const now = itemEntityCount(bot);
    if (now > before) return now - before;
    if (Date.now() - t0 > timeoutMs) return 0;
    await H.sleep(100);
  }
}

/// Raw `use_item_on` goes through `writeUseOn` (no mineflayer ack): tool use
/// has no destination block change for `placeBlock` to wait on, so the
/// scenarios read after a fixed sleep — a race, since the server applies the
/// tool action on its next tick and the client mirror catches up one
/// broadcast later (measured 2026-10-07: `hoe_till` read the oracle's
/// pre-till `dirt` under load). Snapshot the clicked cell, run the action,
/// then wait until the mirror moves off that snapshot and read whatever the
/// server produced — a wrong replacement still shows up as a value instead
/// of a timeout (the snapshot also keeps property suffixes like
/// `grass_block[snowy=false]` in sync by construction).
async function toolResult(bot, x, y, z, act, timeoutMs = 8000) {
  const before = cell(bot, x, y, z);
  await act();
  await H.waitFor(() => cell(bot, x, y, z) !== before, {
    timeout: timeoutMs,
    interval: 40,
    label: `tool use on ${x},${y},${z} to move off ${before}`,
  });
  return cell(bot, x, y, z);
}

/// Walk to the dropped stack and report the inventory delta. Deltas (not
/// absolute counts) keep runs independent: earlier scenarios on the same
/// server may have left identical stacks lying around.
async function pickupDelta(bot, rc, name, item) {
  const before = countItem(bot, item);
  let moved = 'no-item';
  // Re-read the live item position each attempt: a stale entity entry (or a
  // drop that drifted, e.g. into flowing water) must not lose the pickup.
  for (let attempt = 0; attempt < 3; attempt++) {
    if (countItem(bot, item) > before) break;
    const it = findItemEntity(bot);
    if (!it) break;
    moved = 'tp-to-drop';
    await rc.cmd(`tp ${name} ${it.position.x} ${it.position.y} ${it.position.z}`);
    const t0 = Date.now();
    for (;;) {
      if (countItem(bot, item) > before) break;
      if (Date.now() - t0 > 1500) break;
      await H.sleep(100);
    }
  }
  return { moved, delta: countItem(bot, item) - before };
}

// --- scenarios --------------------------------------------------------------

async function scenStairs(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'oak_stairs', 16);
    const facings = [
      { k: 'south', stand: [4.5, 201, 2.5], look: [4.5, 200.95, 4.5], ref: [4, 200, 4] },
      { k: 'west',  stand: [7.5, 201, 4.5], look: [4.5, 200.95, 4.5], ref: [4, 200, 4] },
      { k: 'north', stand: [4.5, 201, 6.5], look: [4.5, 200.95, 4.5], ref: [4, 200, 4] },
      { k: 'east',  stand: [1.5, 201, 4.5], look: [4.5, 200.95, 4.5], ref: [4, 200, 4] },
    ];
    // four separate cells so each facing is isolated
    const spots = [
      { k: 'south', x: -6, z: -6, sx: -5.5, sz: -8.5 },
      { k: 'west',  x: -3, z: -6, sx: -0.5, sz: -5.5 },
      { k: 'north', x: 0,  z: -6, sx: 0.5,  sz: -3.5 },
      { k: 'east',  x: 3,  z: -6, sx: 0.5,  sz: -5.5 },
    ];
    await resetAir(rc, -8, 201, -8, 8, 203, -4);
    const out = {};
    for (const s of spots) {
      await rc.cmd(`setblock ${s.x} 200 ${s.z} minecraft:stone`);
      await tp(bot, rc, name, s.sx, 201, s.sz);
      await bot.lookAt(new H.Vec3(s.x + 0.5, 200.95, s.z + 0.5), true);
      await H.sleep(80);
      await placeOn(bot, s.x, 200, s.z, 0, 1, 0);
      out[s.k] = cell(bot, s.x, 201, s.z);
    }
    // top half: floating stone at y=202, place on DOWN into (6,201,-6)
    await rc.cmds([
      'setblock 6 200 -6 minecraft:stone',
      'setblock 6 201 -6 minecraft:air',
      'setblock 6 202 -6 minecraft:stone',
    ]);
    await tp(bot, rc, name, 6.5, 201, -3.5);
    await bot.lookAt(new H.Vec3(6.5, 202.0, -5.5), true);
    await H.sleep(80);
    await placeOn(bot, 6, 202, -6, 0, -1, 0);
    out.top = cell(bot, 6, 201, -6);
    return out;
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenLog(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'oak_log', 8);
    await resetAir(rc, 8, 201, -2, 12, 203, 2);
    await rc.cmds([
      'setblock 10 200 0 minecraft:stone',
      'setblock 10 201 2 minecraft:stone',
      'setblock 12 201 0 minecraft:stone',
    ]);
    await tp(bot, rc, name, 8.5, 201, 0.5);
    await placeOn(bot, 10, 200, 0, 0, 1, 0); // axis=y
    const y = cell(bot, 10, 201, 0);
    await tp(bot, rc, name, 10.5, 201, -1.5);
    await placeOn(bot, 10, 201, 2, 0, 0, -1); // north face → axis z
    const z = cell(bot, 10, 201, 1);
    await tp(bot, rc, name, 8.5, 201, 0.5);
    await placeOn(bot, 12, 201, 0, -1, 0, 0); // west face → axis x
    const x = cell(bot, 11, 201, 0);
    return { axis_y: y, axis_z: z, axis_x: x };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenTorch(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'torch', 16);
    await resetAir(rc, -2, 201, 6, 4, 204, 12);
    await rc.cmds([
      'setblock 1 200 8 minecraft:stone',
      'fill 1 201 10 1 203 10 minecraft:stone',
      'fill -1 201 8 -1 203 8 minecraft:stone',
      'fill 3 201 8 3 203 8 minecraft:stone',
      'fill 1 201 6 1 203 6 minecraft:stone',
    ]);
    await tp(bot, rc, name, 1.5, 201, 6.5);
    await placeOn(bot, 1, 200, 8, 0, 1, 0);
    const floor = cell(bot, 1, 201, 8);
    await tp(bot, rc, name, 1.5, 201, 8.5);
    await placeOn(bot, 1, 201, 10, 0, 0, -1); // south wall of north pillar
    const north = cell(bot, 1, 201, 9);
    await placeOn(bot, 1, 201, 6, 0, 0, 1);
    const south = cell(bot, 1, 201, 7);
    await placeOn(bot, -1, 201, 8, 1, 0, 0);
    const west = cell(bot, 0, 201, 8);
    await placeOn(bot, 3, 201, 8, -1, 0, 0);
    const east = cell(bot, 2, 201, 8);
    return { floor, north, south, west, east };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenDoor(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'oak_door', 4);
    await resetAir(rc, 6, 201, 6, 8, 203, 8);
    await rc.cmd('setblock 7 200 7 minecraft:stone');
    await tp(bot, rc, name, 7.5, 201, 5.5);
    await bot.lookAt(new H.Vec3(7.5, 200.95, 7.5), true);
    await H.sleep(80);
    await placeOn(bot, 7, 200, 7, 0, 1, 0);
    return {
      lower: cell(bot, 7, 201, 7),
      upper: cell(bot, 7, 202, 7),
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenSlab(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'oak_slab', 16);
    await resetAir(rc, -8, 201, 6, -4, 203, 10);
    await rc.cmds([
      'setblock -7 200 8 minecraft:stone',
      'setblock -5 200 8 minecraft:stone',
      'setblock -5 202 8 minecraft:stone',
      'setblock -3 200 8 minecraft:stone',
    ]);
    await tp(bot, rc, name, -7.5, 201, 6.5);
    await placeOn(bot, -7, 200, 8, 0, 1, 0);
    const bottom = cell(bot, -7, 201, 8);
    await tp(bot, rc, name, -4.5, 201, 6.5);
    await bot.lookAt(new H.Vec3(-4.5, 202.0, 8.5), true);
    await H.sleep(80);
    await placeOn(bot, -5, 202, 8, 0, -1, 0);
    const top = cell(bot, -5, 201, 8);
    await tp(bot, rc, name, -2.5, 201, 6.5);
    await placeOn(bot, -3, 200, 8, 0, 1, 0);
    // Same-item merge replaces the *clicked* slab, so mineflayer's
    // "destination changed" assertion doesn't apply — send the click raw.
    await bot.lookAt(new H.Vec3(-2.5, 201.5, 8.5), true);
    await H.sleep(80);
    writeUseOn(bot, { x: -3, y: 201, z: 8 }, 1, 0);
    await H.sleep(400);
    const dbl = cell(bot, -3, 201, 8);
    return { bottom, top, dbl };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenReplaceables(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'cobblestone', 16);
    await resetAir(rc, 8, 201, 6, 14, 203, 12);
    await rc.cmds([
      'setblock 9 200 8 minecraft:stone',
      'setblock 9 201 8 minecraft:water',
      'setblock 11 200 8 minecraft:stone',
      'setblock 11 201 8 minecraft:water',
      'setblock 12 200 8 minecraft:stone',
      'setblock 12 201 8 minecraft:air',
      'setblock 13 200 8 minecraft:stone',
      'setblock 13 201 8 minecraft:tall_grass',
      'setblock 13 202 8 minecraft:tall_grass',
    ]);
    // flowing: let water at 11,201,8 spill toward 12 if needed; force flowing with a neighbor air
    await H.sleep(400);
    await tp(bot, rc, name, 9.5, 201, 6.5);
    await placeOn(bot, 9, 200, 8, 0, 1, 0);
    const water_source = cell(bot, 9, 201, 8);
    await tp(bot, rc, name, 12.5, 201, 6.5);
    await placeOn(bot, 12, 200, 8, 0, 1, 0);
    const water_flow = cell(bot, 12, 201, 8);
    await tp(bot, rc, name, 13.5, 201, 6.5);
    await placeOn(bot, 13, 200, 8, 0, 1, 0);
    const tall_grass = cell(bot, 13, 201, 8);
    return { water_source, water_flow, tall_grass };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenWaterloggedSlab(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'oak_slab', 8);
    await resetAir(rc, -12, 201, -2, -8, 202, 2);
    await rc.cmds([
      'setblock -10 200 0 minecraft:stone',
      'setblock -10 201 0 minecraft:water',
    ]);
    await tp(bot, rc, name, -10.5, 201, -2.5);
    await placeOn(bot, -10, 200, 0, 0, 1, 0);
    return { slab: cell(bot, -10, 201, 0) };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenLadder(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'ladder', 4);
    await resetAir(rc, 8, 201, -8, 12, 203, -4);
    await rc.cmd('fill 10 201 -6 10 203 -6 minecraft:stone');
    await tp(bot, rc, name, 10.5, 201, -8.5);
    await placeOn(bot, 10, 201, -6, 0, 0, -1);
    return { ladder: cell(bot, 10, 201, -7) };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenBed(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'red_bed', 2);
    await resetAir(rc, -4, 201, 10, 0, 202, 14);
    await rc.cmds([
      'setblock -2 200 12 minecraft:stone',
      'setblock -2 200 13 minecraft:stone',
    ]);
    await tp(bot, rc, name, -1.5, 201, 10.5);
    await bot.lookAt(new H.Vec3(-1.5, 200.95, 12.5), true);
    await H.sleep(80);
    await placeOn(bot, -2, 200, 12, 0, 1, 0);
    return {
      a: cell(bot, -2, 201, 12),
      b: cell(bot, -2, 201, 13),
      c: cell(bot, -2, 201, 11),
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenLily(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'lily_pad', 4);
    await resetAir(rc, 4, 201, 10, 8, 203, 14);
    await rc.cmds([
      'fill 5 200 11 7 200 13 minecraft:stone',
      'fill 5 201 11 7 201 13 minecraft:water',
    ]);
    await tp(bot, rc, name, 4.5, 201, 12.5);
    await bot.lookAt(new H.Vec3(6.5, 201.2, 12.5), true);
    await H.sleep(150);
    H.useHeldItem(bot);
    await H.sleep(500);
    return {
      lily: cell(bot, 5, 202, 12),
      lily_adjacent: cell(bot, 6, 202, 12),
      water: cell(bot, 5, 201, 12),
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenSign(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'oak_sign', 2);
    await resetAir(rc, -8, 201, 10, -4, 203, 14);
    await rc.cmd('setblock -6 200 12 minecraft:stone');
    let opened = false;
    const onOpen = () => { opened = true; };
    bot._client.on('open_sign_entity', onOpen);
    // Text round trip: vanilla answers an edit with either a clientbound
    // `update_sign` or the block-entity NBT — accept both channels.
    let wire = '';
    const onUpd = (p) => { wire += JSON.stringify([p.text1, p.text2, p.text3, p.text4]); };
    const onBe = (p) => { try { wire += JSON.stringify(p.nbtData); } catch (_) {} };
    bot._client.on('update_sign', onUpd);
    bot._client.on('tile_entity_data', onBe);
    await tp(bot, rc, name, -6.5, 201, 10.5);
    await bot.lookAt(new H.Vec3(-6.5, 200.9, 12.5), true);
    await H.sleep(80);
    await placeOn(bot, -6, 200, 12, 0, 1, 0);
    const sign_state = cell(bot, -6, 201, 12);
    const deadline = Date.now() + 1500;
    while (!opened && Date.now() < deadline) await H.sleep(50);
    const block = bot.blockAt(new H.Vec3(-6, 201, 12));
    const wireBefore = wire.length;
    if (block && bot.updateSign) bot.updateSign(block, 'Hello\nfrom\nplace\ndiff');
    // The edit round trip is asynchronous (`ServerboundSignUpdatePacket` →
    // server → `update_sign`/`tile_entity_data`): wait for the answer
    // instead of a fixed 700 ms, whichever text it carries.
    try {
      await H.waitFor(() => wire.length > wireBefore, {
        timeout: 8000,
        interval: 40,
        label: 'sign edit answer',
      });
    } catch (_) { /* recorded as empty `text` below, like the old read */ }
    await H.sleep(200);
    bot._client.removeListener('open_sign_entity', onOpen);
    bot._client.removeListener('update_sign', onUpd);
    bot._client.removeListener('tile_entity_data', onBe);
    const rcon_text = await signText(rc, -6, 201, 12);
    console.log(`   [sign] wire-text=${['Hello', 'from', 'place', 'diff'].filter((w) => wire.includes(w)).join(',') || '(none)'} rcon=${rcon_text || '(none)'}`);
    return {
      sign: sign_state,
      opened: opened ? 'yes' : 'no',
      text: ['Hello', 'from', 'place', 'diff'].filter((w) => wire.includes(w)).join(','),
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenFlint(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'flint_and_steel', 1);
    await resetAir(rc, 10, 201, 10, 12, 203, 12);
    await rc.cmd('setblock 11 200 11 minecraft:obsidian');
    await tp(bot, rc, name, 11.5, 201, 9.5);
    await placeOn(bot, 11, 200, 11, 0, 1, 0);
    return { fire: cell(bot, 11, 201, 11) };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenAxe(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'iron_axe', 1);
    await resetAir(rc, -14, 201, -2, -12, 202, 2);
    await rc.cmd('setblock -13 201 0 minecraft:oak_log[axis=y]');
    await tp(bot, rc, name, -13.5, 201, -2.5);
    // `Item.useOn` doesn't move the block, so mineflayer's "destination
    // changed" assertion can't be used — click raw.
    await bot.lookAt(new H.Vec3(-12.5, 201.5, 0.5), true);
    await H.sleep(80);
    const stripped = await toolResult(bot, -13, 201, 0, () =>
      writeUseOn(bot, { x: -13, y: 201, z: 0 }, 1, 0)
    );
    return { stripped };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenShovel(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'iron_shovel', 1);
    await resetAir(rc, 0, 201, -14, 2, 202, -12);
    await rc.cmd('setblock 1 200 -13 minecraft:grass_block');
    await tp(bot, rc, name, 1.5, 201, -11.5);
    await bot.lookAt(new H.Vec3(1.5, 200.4, -13.0), true);
    await H.sleep(80);
    const path = await toolResult(bot, 1, 200, -13, () =>
      writeUseOn(bot, { x: 1, y: 200, z: -13 }, 1, 0)
    );
    return { path };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenHoe(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'iron_hoe', 1);
    await resetAir(rc, 4, 201, -14, 6, 202, -12);
    await rc.cmd('setblock 5 200 -13 minecraft:dirt');
    await tp(bot, rc, name, 5.5, 201, -11.5);
    await bot.lookAt(new H.Vec3(5.5, 200.4, -13.0), true);
    await H.sleep(80);
    const tilled = await toolResult(bot, 5, 200, -13, () =>
      writeUseOn(bot, { x: 5, y: 200, z: -13 }, 1, 0)
    );
    return { tilled };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenOccupied(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  let sentinel = null;
  try {
    // A second body in the destination cell: the placer's own client check
    // passes (its AABB is clear), so the packet reaches the server, which
    // must refuse it (`Level.isUnobstructed` / placement-collision context).
    sentinel = await spawnOrFail(ep, `${name}B`);
    await H.waitFor(() => sentinel.entity, { label: 'sentinel spawned' });
    await rc.cmds([
      `gamemode survival ${name}B`,
      'setblock -13 200 7 minecraft:stone',
      'setblock -13 201 7 minecraft:air',
      `tp ${name}B -12.5 201 7.5`,
    ]);
    await H.sleep(500);
    await giveEquip(bot, rc, name, 'cobblestone', 8);
    await tp(bot, rc, name, -12.5, 201, 6.5);
    await H.sleep(150);
    try {
      await placeOn(bot, -13, 200, 7, 0, 1, 0);
    } catch (_) {
      // placeBlock may throw when the server rejects; still snapshot.
    }
    await H.sleep(400);
    return { dest: cell(bot, -13, 201, 7) };
  } finally {
    try { if (sentinel) sentinel.quit(); } catch (_) {}
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

/// Client-visible `minecraft:falling_block` entity near a block (mineflayer
/// names the registry type `falling_block`).
function fallingBlockNear(bot, x, y, z, maxDist = 4) {
  const p = new H.Vec3(x + 0.5, y + 0.5, z + 0.5);
  return Object.values(bot.entities).some(
    (e) => e && e.name === 'falling_block' && e.position && e.position.distanceTo(p) <= maxDist
  );
}

/// Wait for a fall to settle instead of sleeping a fixed time.
/// `FallingBlock.tick` spawns the entity (`FallingBlock` →
/// `FallingBlockEntity.fall`, `FallingBlockEntity`); the entity
/// discards itself right after the landing `setBlock` (`FallingBlockEntity:
/// 171,194,197-198`). The settled client mirror is therefore destination = the
/// block, source = air, no falling entity left. A fixed sleep reads the
/// pre-landing mirror whenever the fall outlasts it (measured 2026-10-07 with
/// `sand_falls`: the 1.4 s read point catches a long/starved fall with the
/// destination still `air`), so poll the settle bits instead.
async function waitForFallingLanding(bot, item, src, dst, timeoutMs = 15000) {
  const [sx, sy, sz] = src;
  const [dx, dy, dz] = dst;
  try {
    await H.waitFor(
      () =>
        cell(bot, dx, dy, dz) === item &&
        cell(bot, sx, sy, sz) === 'air' &&
        !fallingBlockNear(bot, dx, dy, dz),
      { timeout: timeoutMs, interval: 40, label: `falling ${item} landing at ${dx},${dy},${dz}` }
    );
  } catch (e) {
    // Name the mirror state a timeout was stuck on: a foreign fixture writer
    // (concurrent run against the shared oracle) shows up here as a
    // destination that never matches, e.g. the pre-fall `stone`.
    throw new Error(
      `${e && e.message || e} — mirror src=${cell(bot, sx, sy, sz)} dst=${cell(bot, dx, dy, dz)}` +
        ` falling_entity=${fallingBlockNear(bot, dx, dy, dz)}`
    );
  }
}

// Scheduled-tick / falling coverage: `FallingBlock.onPlace` (delay-2 retick)
// and the support-removal retick both land the sand one cell lower.
async function scenSandFalls(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'sand', 8);
    // (a) placed with air directly below (side-face click on a floating
    //     stone anchor): air below → falls onto the bedrock floor at 199.
    await rc.cmds([
      'setblock -6 200 6 minecraft:air',
      'setblock -5 201 6 minecraft:stone',
      'setblock -6 201 6 minecraft:air',
    ]);
    await tp(bot, rc, name, -7.5, 201, 6.5);
    await bot.lookAt(new H.Vec3(-5.0, 200.9, 6.5), true);
    await H.sleep(80);
    await placeOn(bot, -5, 201, 6, -1, 0, 0);
    await waitForFallingLanding(bot, 'sand', [-6, 201, 6], [-6, 200, 6]);
    const into_air_landed = cell(bot, -6, 200, 6);
    const into_air_above = cell(bot, -6, 201, 6);
    // (b) placed on a support, then the support is removed by RCON.
    await rc.cmds([
      'setblock -3 200 3 minecraft:stone',
      'setblock -3 201 3 minecraft:air',
      'setblock -3 199 3 minecraft:bedrock',
    ]);
    await tp(bot, rc, name, -3.5, 201, 1.5);
    await bot.lookAt(new H.Vec3(-2.5, 200.9, 3.5), true);
    await H.sleep(80);
    await placeOn(bot, -3, 200, 3, 0, 1, 0);
    // `supported` is a compared cell: wait for the placement to reach the
    // mirror before removing the support (under load the 250 ms `placeOn`
    // settle was not always enough).
    await H.waitFor(() => cell(bot, -3, 201, 3) === 'sand', {
      timeout: 8000,
      interval: 40,
      label: 'sand placed on support',
    });
    const supported = cell(bot, -3, 201, 3);
    await rc.cmd('setblock -3 200 3 minecraft:air');
    await waitForFallingLanding(bot, 'sand', [-3, 201, 3], [-3, 200, 3]);
    const support_removed_landed = cell(bot, -3, 200, 3);
    const support_removed_above = cell(bot, -3, 201, 3);
    return {
      into_air_landed,
      into_air_above,
      supported,
      support_removed_landed,
      support_removed_above,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

// Torch support removal: `BaseTorchBlock.updateShape` → AIR → the shape
// pass pops it via `updateOrDestroy` **with drops** (`Block`).
async function scenTorchSupport(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await giveEquip(bot, rc, name, 'torch', 1);
    await rc.cmds([
      'setblock -10 200 3 minecraft:stone',
      'setblock -10 201 3 minecraft:air',
    ]);
    await tp(bot, rc, name, -10.5, 201, 1.5);
    await bot.lookAt(new H.Vec3(-10.5, 200.9, 3.5), true);
    await H.sleep(80);
    await placeOn(bot, -10, 200, 3, 0, 1, 0);
    const placed = cell(bot, -10, 201, 3);
    const after_place_count = countItem(bot, 'torch');
    const items_before = itemEntityCount(bot);
    await rc.cmd('setblock -10 200 3 minecraft:air');
    const item_delta = await waitForItemDelta(bot, items_before);
    await H.sleep(200);
    const popped = cell(bot, -10, 201, 3);
    const pickup = await pickupDelta(bot, rc, name, 'torch');
    // Pickup is supplementary evidence (client entity lists can be stale
    // between runs); the compared signal is the dropped stack's existence.
    console.log(`   [torch_support] pickup=${pickup.moved} delta=${pickup.delta}`);
    return { placed, after_place_count, popped, item_delta };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

// `SugarCaneBlock`/`CactusBlock` survival: `updateShape → !canSurvive →
// scheduleTick(1)` → `tick` → `destroyBlock(pos, true)`.
async function scenPlantSupport(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    // Cactus: sand below (`#supports_cactus`), all four horizontal
    // neighbours air (`CactusBlock.canSurvive`).
    await giveEquip(bot, rc, name, 'cactus', 1);
    await rc.cmds([
      'setblock -10 200 10 minecraft:sand',
      'setblock -10 201 10 minecraft:air',
      'setblock -11 201 10 minecraft:air',
      'setblock -9 201 10 minecraft:air',
      'setblock -10 201 9 minecraft:air',
      'setblock -10 201 11 minecraft:air',
    ]);
    await tp(bot, rc, name, -9.5, 201, 8.5);
    await bot.lookAt(new H.Vec3(-9.5, 200.9, 10.5), true);
    await H.sleep(80);
    await placeOn(bot, -10, 200, 10, 0, 1, 0);
    const cactus_placed = cell(bot, -10, 201, 10);
    const cactus_items_before = itemEntityCount(bot);
    await rc.cmd('setblock -10 200 10 minecraft:air');
    const cactus_item_delta = await waitForItemDelta(bot, cactus_items_before);
    await H.sleep(200);
    const cactus_popped = cell(bot, -10, 201, 10);
    const cactus_pickup = await pickupDelta(bot, rc, name, 'cactus');
    console.log(`   [plant_support] cactus pickup=${cactus_pickup.moved} delta=${cactus_pickup.delta}`);
    // Sugar cane: sand below with an adjacent water source, then the soil
    // (a direct neighbour of the cane) is removed.
    await giveEquip(bot, rc, name, 'sugar_cane', 1);
    await rc.cmds([
      'setblock -6 200 10 minecraft:sand',
      'setblock -7 200 10 minecraft:water',
      'setblock -6 201 10 minecraft:air',
    ]);
    await tp(bot, rc, name, -5.5, 201, 8.5);
    await bot.lookAt(new H.Vec3(-5.5, 200.9, 10.5), true);
    await H.sleep(80);
    await placeOn(bot, -6, 200, 10, 0, 1, 0);
    const cane_placed = cell(bot, -6, 201, 10);
    const cane_items_before = itemEntityCount(bot);
    await rc.cmd('setblock -6 200 10 minecraft:air');
    const cane_item_delta = await waitForItemDelta(bot, cane_items_before);
    await H.sleep(200);
    const cane_popped = cell(bot, -6, 201, 10);
    const cane_pickup = await pickupDelta(bot, rc, name, 'sugar_cane');
    console.log(`   [plant_support] cane pickup=${cane_pickup.moved} delta=${cane_pickup.delta}`);
    return {
      cactus_placed,
      cactus_popped,
      cactus_item_delta,
      cane_placed,
      cane_popped,
      cane_item_delta,
    };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

async function scenOffhand(ep) {
  const name = BOTNAME;
  const { rc, bot } = await prep(ep, name);
  try {
    await resetAir(rc, 13, 201, 0, 15, 202, 2);
    await rc.cmd('setblock 15 200 1 minecraft:stone');
    // Put the stack in the off-hand through the client (hand=1 path).
    await giveEquip(bot, rc, name, 'cobblestone', 8);
    const cobble = bot.inventory.items().find((i) => i.name === 'cobblestone');
    await bot.equip(cobble, 'off-hand');
    await H.sleep(300);
    await tp(bot, rc, name, 13.5, 201, 1.5);
    await bot.lookAt(new H.Vec3(15.5, 200.9, 1.5), true);
    await H.sleep(80);
    // mineflayer's own offhand placement path (`hand: 1`, off_hand slot 45).
    const ref = bot.blockAt(new H.Vec3(15, 200, 1));
    const offhand_ok = bot.inventory.slots[45] ? 'yes' : 'no';
    await bot._placeBlockWithOptions(ref, new H.Vec3(0, 1, 0), { offhand: true, swingArm: 'right' });
    await H.sleep(400);
    return { offhand_held: offhand_ok, placed: cell(bot, 15, 201, 1) };
  } finally {
    try { bot.quit(); } catch (_) {}
    await H.sleep(200);
  }
}

const SCENARIOS = {
  oak_stairs: scenStairs,
  oak_log: scenLog,
  torch: scenTorch,
  oak_door: scenDoor,
  oak_slab: scenSlab,
  replaceables: scenReplaceables,
  waterlogged_slab: scenWaterloggedSlab,
  ladder: scenLadder,
  bed: scenBed,
  lily_pad: scenLily,
  sign: scenSign,
  flint_and_steel: scenFlint,
  axe_strip: scenAxe,
  shovel_path: scenShovel,
  hoe_till: scenHoe,
  occupied: scenOccupied,
  offhand: scenOffhand,
  sand_falls: scenSandFalls,
  torch_support: scenTorchSupport,
  plant_support: scenPlantSupport,
};

function rowEqual(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

/// A hung socket must not stall the whole suite (the harness helpers have
/// no global timeout): bound every scenario on both endpoints.
async function withTimeout(promise, ms, label) {
  return Promise.race([
    promise,
    H.sleep(ms).then(() => {
      throw new Error(`timeout after ${ms}ms: ${label}`);
    }),
  ]);
}

async function main() {
  const names = only.length ? only : Object.keys(SCENARIOS);
  let bad = 0;
  const rows = [];
  for (const n of names) {
    const fn = SCENARIOS[n];
    if (!fn) { console.log('unknown scenario', n); bad++; continue; }
    let oracle, ours, err = null;
    try { oracle = await withTimeout(fn(ORACLE), 180000, `${n} oracle`); }
    catch (e) { err = `oracle: ${e && e.stack || e}`; }
    if (!err) {
      try { ours = await withTimeout(fn(OURS), 180000, `${n} ours`); }
      catch (e) { err = `ours: ${e && e.stack || e}`; }
    }
    if (err) {
      bad++;
      rows.push({ scenario: n, identical: false, error: err });
      console.log(` FAIL ${n}: ${err}`);
      continue;
    }
    const same = rowEqual(oracle, ours);
    if (!same) bad++;
    rows.push({ scenario: n, identical: same, oracle, ours });
    console.log(` ${same ? ' OK ' : 'DIFF'} ${n}`);
    console.log(`   oracle ${JSON.stringify(oracle)}`);
    console.log(`   ours   ${JSON.stringify(ours)}`);
  }
  console.log(`\n${names.length - bad}/${names.length} scenarios identical`);
  try {
    const fs = require('fs');
    const path = require('path');
    const dir = path.join(__dirname, 'results');
    fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(
      path.join(dir, `place-diff-${OURS.host}-${OURS.port}-${names[0]}.json`),
      JSON.stringify({ timestamp: new Date().toISOString(), oracle: ORACLE, ours: OURS, rows }, null, 2)
    );
  } catch (_) { /* evidence file is best-effort */ }
  const decode = H.decodeSummary();
  if (decode.count > 0) console.log('client decode errors:', JSON.stringify(decode));
  process.exit(bad === 0 && decode.count === 0 ? 0 : 1);
}

main().catch((e) => {
  console.error(e && e.stack || e);
  process.exit(1);
});
