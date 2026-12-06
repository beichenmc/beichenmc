// arrow_diff.js — bow arrow spawn/rot/damage diff harness (S1 bug 1+2).
//
// Fires arrows with a controlled charge at a standing victim on the flat
// platform and dumps, per scenario:
//   - the arrow `add_entity` payload fields (movement LpVec3 + xRot/yRot/
//     yHeadRot packed bytes),
//   - every follow-up packet about the arrow (move_entity_rot /
//     entity_position_sync / set_entity_motion) with rot bytes + position,
//   - the victim's authoritative health delta (RCON `data get`),
//   - the victim's displacement (knockback) 10 ticks after the hit.
// Run the same script against the vanilla oracle and the slot server and
// diff the JSON.
//
// Usage: node arrow_diff.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const A_NAME = 'ArrDiffA';
const V_NAME = 'ArrDiffV';

// -- raw packet reader ------------------------------------------------------
function varint(buf, off) {
  let v = 0, shift = 0, o = off;
  for (;;) {
    const b = buf[o++];
    v |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) break;
    shift += 7;
  }
  return [v >>> 0, o];
}

// Decode an LpVec3 (`crates/protocol/src/types.rs`) — returns [x, y, z] and
// the end offset.
function decodeLp(buf, off) {
  const lowest = buf[off];
  if (lowest === 0) return [[0, 0, 0], off + 1];
  const middle = buf[off + 1];
  const highest = buf.readUInt32BE(off + 2);
  let o = off + 6;
  let packed = (BigInt(highest) << 16n) | (BigInt(middle) << 8n) | BigInt(lowest);
  let scale = BigInt(lowest & 3);
  if ((lowest & 4) === 4) {
    const [v, o2] = varint(buf, o);
    o = o2;
    scale |= BigInt(v >>> 0) << 2n;
  }
  const unpack = (v) => Number(v & 0x7fffn) * 2.0 / 32766.0 - 1.0;
  return [
    [unpack(packed >> 3n) * Number(scale), unpack(packed >> 18n) * Number(scale), unpack(packed >> 33n) * Number(scale)],
    o,
  ];
}

// Parse an `add_entity` payload (after the packet-id varint).
function parseAddEntity(buf, off) {
  const [id, o1] = varint(buf, off);
  const uuid = buf.slice(o1, o1 + 16).toString('hex');
  const [type, o2] = varint(buf, o1 + 16);
  const x = buf.readDoubleBE(o2);
  const y = buf.readDoubleBE(o2 + 8);
  const z = buf.readDoubleBE(o2 + 16);
  const [movement, o3] = decodeLp(buf, o2 + 24);
  const xRot = buf.readInt8(o3);
  const yRot = buf.readInt8(o3 + 1);
  const yHeadRot = buf.readInt8(o3 + 2);
  const [data, o4] = varint(buf, o3 + 3);
  return { id, uuid, type, x, y, z, movement, xRot, yRot, yHeadRot, data, tail_offsets: o4 };
}

function parseRot(buf, off) {
  // move_entity_rot: varint id, byte yRot, byte xRot, bool onGround
  const [id, o1] = varint(buf, off);
  return { id, yRot: buf.readInt8(o1), xRot: buf.readInt8(o1 + 1), onGround: buf.readUInt8(o1 + 2) };
}

function deg2byte(b) {
  return (b * 360) / 256;
}

const sleep = H.sleep;

async function scenario(ctx, { name, distance, chargeMs, aimYaw = 270, aimPitch = 0 }) {
  const { A, V, rc, arrowPackets, arrows } = ctx;
  const out = { name, distance, chargeMs };
  // Victim along the aim direction (notch yaw: 0 = +z, 270 = +x, 90 = -x).
  const dir = aimYaw === 0 ? [0, 1] : aimYaw === 270 ? [1, 0] : aimYaw === 90 ? [-1, 0] : [0, -1];
  await rc.cmds([
    `tp ${A_NAME} 0.5 201 0.5`,
    `tp ${V_NAME} ${0.5 + dir[0] * distance} 201 ${0.5 + dir[1] * distance}`,
  ]);
  // Deterministic aim through the client look (mineflayer internal yaw is
  // `-(notch - 180)`, see harness `toNotchYaw`).
  const internalYaw = (180 - aimYaw) * Math.PI / 180;
  const internalPitch = -aimPitch * Math.PI / 180;
  await A.look(internalYaw, internalPitch);
  await rc.cmd(`effect give ${V_NAME} minecraft:instant_health 1 10 true`);
  await sleep(400);
  await rc.cmd(`clear ${A_NAME}`);
  await rc.cmd(`give ${A_NAME} minecraft:bow 1`);
  await rc.cmd(`give ${A_NAME} minecraft:arrow 16`);
  await sleep(600);
  const bow = A.inventory.items().find((i) => i.name === 'bow');
  if (!bow) throw new Error('no bow');
  await A.equip(bow, 'hand');
  await sleep(300);
  // Server-side rotation snapshot (the UseItem packet carries the client's
  // rotation too; both must agree for a byte-comparable spawn).
  const rot0 = `notch yaw ${aimYaw} pitch ${aimPitch}`;
  const h0 = await H.serverHealth(rc, V_NAME);
  const v0 = V.entity.position.clone();

  arrowPackets.length = 0;
  const t0 = Date.now();
  A.activateItem(false);
  await sleep(chargeMs);
  A.deactivateItem();
  // wait for the arrow entity + its flight to finish
  await H.waitFor(() => arrows.length > 0, { timeout: 3000, label: 'arrow spawn' }).catch(() => {});
  await sleep(2500);
  const el = Date.now() - t0;
  const h1 = await H.serverHealth(rc, V_NAME);
  const v1 = V.entity.position.clone();
  const arrow = arrows[arrows.length - 1] || null;
  out.aim = rot0;
  out.health = [h0, h1];
  out.damage = h0 != null && h1 != null ? Math.round((h0 - h1) * 100) / 100 : null;
  out.victim_delta = [v1.x - v0.x, v1.y - v0.y, v1.z - v0.z].map((d) => Math.round(d * 1000) / 1000);
  out.shot_ms = el;
  out.add = arrow
    ? {
        movement: arrow.movement,
        xRot: arrow.xRot,
        yRot: arrow.yRot,
        yHeadRot: arrow.yHeadRot,
        xRotDeg: Math.round(deg2byte(arrow.xRot) * 100) / 100,
        yRotDeg: Math.round(deg2byte(arrow.yRot) * 100) / 100,
        spawn: [Math.round(arrow.x * 1000) / 1000, Math.round(arrow.y * 1000) / 1000, Math.round(arrow.z * 1000) / 1000],
      }
    : null;
  out.rot_updates = arrowPackets.slice(0, 40).map((p) => (p.name === 'entity_look' || p.name === 'entity_move_look')
    ? [p.t, 'rot', p.yRot, p.xRot]
    : p.name === 'sync_entity_position'
      ? [p.t, 'sync', Math.round(p.x * 100) / 100, Math.round(p.y * 100) / 100, Math.round(p.z * 100) / 100]
      : [p.t, p.name]);
  return out;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bots = [];
  let done = false;
  setTimeout(() => { if (!done) { console.error('FAIL global timeout'); process.exit(1); } }, 300000);
  try {
    const A = await H.spawnBot({ host: args.host, port: args.port, username: A_NAME });
    bots.push(A);
    const V = await H.spawnBot({ host: args.host, port: args.port, username: V_NAME });
    bots.push(V);
    await A.waitForChunksToLoad();
    await V.waitForChunksToLoad();
    await H.setupPlatform(rc, [A_NAME, V_NAME]);
    await sleep(1000);
    await rc.cmd('gamerule minecraft:keep_inventory true');
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    await rc.cmd('gamerule minecraft:immediate_respawn true');
    await rc.cmd('effect clear ' + V_NAME);
    await sleep(500);

    const arrows = [];
    const arrowPackets = [];
    let arrowEid = null;
    for (const b of bots) {
      b._client.on('packet', (data, meta, buffer) => {
        if (!buffer || !meta) return;
        if (meta.name === 'spawn_entity') {
          // mineflayer name for `add_entity`; resolve the type via the registry.
          // Other entities may carry the long (partial) LpVec3 form — skip
          // anything that does not parse cleanly.
          let parsed;
          try {
            const [, idOff] = varint(buffer, 0);
            parsed = parseAddEntity(buffer, idOff);
          } catch (_) {
            return;
          }
          const ent = b.registry && b.registry.entities && b.registry.entities[parsed.type];
          if (ent && ent.name === 'arrow') {
            arrowEid = parsed.id;
            arrows.push(parsed);
          }
          return;
        }
        if (arrowEid != null && meta.name === 'entity_look') {
          const [, idOff] = varint(buffer, 0);
          const r = parseRot(buffer, idOff);
          if (r.id === arrowEid) arrowPackets.push({ name: meta.name, t: Date.now() % 100000, ...r });
          return;
        }
        if (arrowEid != null && meta.name === 'entity_move_look') {
          const [id, o1] = varint(buffer, 1);
          if (id !== arrowEid) return;
          const xa = buffer.readInt16BE(o1), ya = buffer.readInt16BE(o1 + 2), za = buffer.readInt16BE(o1 + 4);
          arrowPackets.push({ name: meta.name, t: Date.now() % 100000, xa, ya, za, yRot: buffer.readInt8(o1 + 6), xRot: buffer.readInt8(o1 + 7) });
          return;
        }
        if (arrowEid != null && meta.name === 'sync_entity_position') {
          const [id, o1] = varint(buffer, 1);
          if (id !== arrowEid) return;
          // PositionMoveRotation: x,y,z doubles + dx,dy,dz doubles + yaw,pitch floats
          const x = buffer.readDoubleBE(o1);
          const y = buffer.readDoubleBE(o1 + 8);
          const z = buffer.readDoubleBE(o1 + 16);
          const yaw = buffer.readFloatBE(o1 + 40);
          const pitch = buffer.readFloatBE(o1 + 44);
          arrowPackets.push({ name: meta.name, t: Date.now() % 100000, x, y, z, yaw, pitch });
          return;
        }
        if (arrowEid != null && meta.name === 'entity_velocity') {
          const [id] = varint(buffer, 1);
          if (id === arrowEid) arrowPackets.push({ name: meta.name, t: Date.now() % 100000 });
        }
      });
    }

    const ctx = { A, V, rc, arrows, arrowPackets };
    const results = [];
    results.push(await scenario(ctx, { name: 'full_south_10', distance: 10, chargeMs: 1500, aimYaw: 0 }));
    results.push(await scenario(ctx, { name: 'full_east_10', distance: 10, chargeMs: 1500, aimYaw: 270 }));
    results.push(await scenario(ctx, { name: 'full_east_down20', distance: 10, chargeMs: 1500, aimYaw: 270, aimPitch: 20 }));
    results.push(await scenario(ctx, { name: 'partial_east_10', distance: 10, chargeMs: 600, aimYaw: 270 }));
    done = true;
    // Byte self-consistency vs the received spawn velocity (the triangle
    // spread is random, so the two servers cannot be compared run-to-run;
    // what must match is the MAPPING — `Projectile.shoot`'s
    // `atan2(movement.x, movement.z)` / `atan2(y, horiz)` with floor
    // quantization — plus `yHeadRot = 0` for a non-living entity).
    for (const r of results) {
      if (!r.add) { r.rot_check = 'no arrow'; continue; }
      const [vx, vy, vz] = r.add.movement;
      const yaw = Math.atan2(vx, vz) * 180 / Math.PI;
      const pitch = Math.atan2(vy, Math.sqrt(vx * vx + vz * vz)) * 180 / Math.PI;
      const wantY = Math.floor(yaw * 256 / 360);
      const wantX = Math.floor(pitch * 256 / 360);
      r.rot_check = `wantY=${wantY} gotY=${r.add.yRot} wantX=${wantX} gotX=${r.add.xRot} head=${r.add.yHeadRot}`;
      r.rot_ok = r.add.yRot === wantY && r.add.xRot === wantX && r.add.yHeadRot === 0;
    }
    console.log(JSON.stringify({ host: args.host, port: args.port, results }, null, 1));
    for (const b of bots) { try { b.quit(); } catch (_) {} }
    process.exit(0);
  } catch (e) {
    console.error('ERROR', e && e.stack || e);
    for (const b of bots) { try { b.quit(); } catch (_) {} }
    process.exit(1);
  }
})();
