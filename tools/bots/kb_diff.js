// kb_diff.js — knockback motion-packet diff (melee + arrow) against a fixed
// geometry so the LpVec3 payloads are directly comparable between the vanilla
// oracle and the slot server.
//
// Usage: node kb_diff.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');
const sleep = H.sleep;

const A_NAME = 'KbDiffA';
const V_NAME = 'KbDiffV';

function varint(buf, off) {
  let v = 0, shift = 0, o = off;
  for (;;) { const b = buf[o++]; v |= (b & 0x7f) << shift; if ((b & 0x80) === 0) break; shift += 7; }
  return [v >>> 0, o];
}
// LpVec3 decode (matches crates/protocol/src/types.rs).
function decodeLp(buf, off) {
  const lowest = buf[off];
  if (lowest === 0) return [[0, 0, 0], off + 1];
  const middle = buf[off + 1];
  const highest = buf.readUInt32BE(off + 2);
  let o = off + 6;
  let buffer = (BigInt(highest) << 16n) | (BigInt(middle) << 8n) | BigInt(lowest);
  let scale = BigInt(lowest & 3);
  if ((lowest & 4) === 4) { const [v, o2] = varint(buf, o); o = o2; scale |= BigInt(v >>> 0) << 2n; }
  const unpack = (v) => Number(v & 0x7fffn) * 2.0 / 32766.0 - 1.0;
  const x = unpack(buffer >> 3n) * Number(scale);
  const y = unpack(buffer >> 18n) * Number(scale);
  const z = unpack(buffer >> 33n) * Number(scale);
  return [[x, y, z], o];
}

function watchVelocity(bot, name, out) {
  bot._client.on('packet', (data, meta, buffer) => {
    if (!meta || meta.name !== 'entity_velocity' || !buffer) return;
    const [id, o1] = varint(buffer, 1);
    const [v] = decodeLp(buffer, o1);
    out.push({ who: name, id, v: v.map((n) => Math.round(n * 10000) / 10000) });
  });
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const out = [];
  const bots = [];
  setTimeout(() => { console.error('FAIL global timeout'); process.exit(1); }, 240000);
  try {
    const A = await H.spawnBot({ host: args.host, port: args.port, username: A_NAME });
    bots.push(A);
    const V = await H.spawnBot({ host: args.host, port: args.port, username: V_NAME });
    bots.push(V);
    await A.waitForChunksToLoad();
    await V.waitForChunksToLoad();
    await H.setupPlatform(rc, [A_NAME, V_NAME]);
    await sleep(1000);
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    const vMotions = [];
    const aMotions = [];
    watchVelocity(V, 'victim', vMotions);
    watchVelocity(A, 'attacker', aMotions);
    let vEid = V.entity.id;

    const heal = async () => {
      await rc.cmd(`effect give ${V_NAME} minecraft:instant_health 1 10 true`);
      await sleep(400);
    };

    // --- melee: attacker south of the victim, no sprint, full cooldown ---
    await rc.cmd(`clear ${A_NAME}`);
    await rc.cmd(`give ${A_NAME} minecraft:diamond_sword 1`);
    await sleep(600);
    const sword = A.inventory.items().find((i) => i.name.includes('sword'));
    await A.equip(sword, 'hand');
    await rc.cmd(`tp ${A_NAME} 0.5 201 0.5`);
    await rc.cmd(`tp ${V_NAME} 0.5 201 3.5`);
    await sleep(1200);
    await heal();
    vEid = V.entity.id;
    const p0 = V.entity.position.clone();
    vMotions.length = 0;
    A.attack(V.entity);
    await sleep(700);
    out.push({
      kind: 'melee',
      victim_eid: vEid,
      motions: vMotions.filter((m) => m.id === vEid).slice(),
      victim_moved: [V.entity.position.x - p0.x, V.entity.position.y - p0.y, V.entity.position.z - p0.z].map((d) => Math.round(d * 1000) / 1000),
      health: V.health,
    });

    // --- arrow: full charge shot from 8 blocks ---
    await rc.cmd(`clear ${A_NAME}`);
    await rc.cmd(`give ${A_NAME} minecraft:bow 1`);
    await rc.cmd(`give ${A_NAME} minecraft:arrow 8`);
    await sleep(600);
    const bow = A.inventory.items().find((i) => i.name === 'bow');
    await A.equip(bow, 'hand');
    await rc.cmd(`tp ${A_NAME} 0.5 201 0.5`);
    await rc.cmd(`tp ${V_NAME} 0.5 201 8.5`);
    await sleep(1000);
    await heal();
    vEid = V.entity.id;
    await A.lookAt(V.entity.position.offset(0, 1.4, 0));
    await sleep(200);
    const p1 = V.entity.position.clone();
    vMotions.length = 0;
    A.activateItem(false);
    await sleep(1500);
    A.deactivateItem();
    await sleep(2000);
    out.push({
      kind: 'arrow',
      victim_eid: vEid,
      motions: vMotions.filter((m) => m.id === vEid).slice(),
      victim_moved: [V.entity.position.x - p1.x, V.entity.position.y - p1.y, V.entity.position.z - p1.z].map((d) => Math.round(d * 1000) / 1000),
      health: V.health,
    });
    console.log(JSON.stringify({ host: args.host, port: args.port, out }, null, 1));
    for (const b of bots) { try { b.quit(); } catch (_) {} }
    process.exit(0);
  } catch (e) {
    console.error('ERROR', (e && e.stack) || e);
    for (const b of bots) { try { b.quit(); } catch (_) {} }
    process.exit(1);
  }
})();
