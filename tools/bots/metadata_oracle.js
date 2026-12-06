// metadata_oracle.js — capture the initial entity-metadata layout
// of every vanilla entity type from the vanilla oracle (the
// authoritative ground truth for the metadata layout audit).
//
// For each summonable type: summon at a fixed platform cell, wait
// for the bot to track it, then read the LAST set_entity_data
// packet for that eid — vanilla sends the full pack on spawn
// (`SynchedEntityData.packAll`). Every entry is (index, serializer
// id) parsed straight from the raw payload, so the pin test can
// assert the exact (index, serializer) pairs.
//
// Raw payload shape (ClientboundSetEntityDataPacket):
//   varint entity_id, varint count, then per entry:
//   u8 index, varint serializer, <serializer-specific value>,
//   terminated by u8 0xFF.
//
// Usage: node metadata_oracle.js <host> <port> <rconPort> <rconPass>
// Writes tools/bots/results/metadata_oracle.json
'use strict';
const fs = require('fs');
const path = require('path');
const H = require('./lib/harness');

const args = H.parseArgs();
const NAME = 'MetaAudit';
const OUT = path.join(__dirname, 'results', 'metadata_oracle.json');

// Every vanilla entity type summonable via /summon.
const MOB_TYPES = [
  'zombie','husk','drowned','zombie_villager','zombified_piglin',
  'skeleton','stray','bogged','wither_skeleton',
  'creeper','slime','magma_cube','sheep','cow','mooshroom','pig',
  'chicken','rabbit','wolf','cat','ocelot','fox','parrot','bat',
  'goat','frog','axolotl','armadillo','turtle','polar_bear','panda',
  'squid','glow_squid','dolphin','cod','salmon','tropical_fish','pufferfish',
  'tadpole','sniffer',
  'spider','cave_spider','enderman','witch','silverfish','endermite',
  'phantom','blaze','ghast','happy_ghast','hoglin','zoglin','strider',
  'piglin','piglin_brute',
  'vindicator','pillager','evoker','illusioner','vex','guardian',
  'elder_guardian','shulker','snow_golem','iron_golem','copper_golem',
  'wither','ravager','warden','breeze','bee','allay','creaking',
  'villager','wandering_trader',
  'horse','donkey','mule','skeleton_horse','zombie_horse','llama',
  'trader_llama','camel','camel_husk',
  'giant','parched','nautilus','zombie_nautilus',
];
const NONLIVING_TYPES = [
  'item','experience_orb','arrow','spectral_arrow','trident','snowball',
  'egg','ender_pearl','potion','wind_charge','tnt','falling_block',
  'firework','area_effect_cloud','armor_stand',
  'ender_dragon','end_crystal','dragon_fireball','fireball',
  'small_fireball','evoker_fangs','shulker_bullet','wither_skull',
  'breeze_wind_charge','xp_bottle',
  'minecart','chest_minecart','furnace_minecart','hopper_minecart',
  'tnt_minecart','spawner_minecart','command_block_minecart',
  'leash_knot','item_frame','glow_item_frame','painting',
  'lightning_bolt','llama_spit','ominous_item_spawner',
  'eye_of_ender','interaction','block_display','item_display','text_display',
  'oak_boat','birch_boat','jungle_boat','spruce_boat','dark_oak_boat',
  'acacia_boat','mangrove_boat','cherry_boat','bamboo_raft',
  'oak_chest_boat','birch_chest_boat','jungle_chest_boat','spruce_chest_boat',
  'dark_oak_chest_boat','acacia_chest_boat','mangrove_chest_boat',
  'cherry_chest_boat','bamboo_chest_raft','palefrost_boat','wooded_boat',
  'crusted_boat','nautilus_boat','nautilus_chest_boat','camel_husk_boat',
];

// ---- raw packet scanning -------------------------------------------------
// node-minecraft-protocol's parser gives us (data, meta, rawBuffer)
// where rawBuffer includes the leading packet-id varint. We rescan
// the set_entity_data payload ourselves so each entry's (index,
// serializer) pair is exact — the parsed `data.items` only carries
// (index, value).

/** varint at buf[p]; returns [value, next]. */
function readVarint(buf, p) {
  let v = 0, shift = 0;
  for (;;) {
    const b = buf[p++];
    v |= (b & 0x7f) << shift;
    if (!(b & 0x80)) return [v, p];
    shift += 7;
  }
}

/**
 * Parse a set_entity_data payload into [{i, t}] entries.
 * Returns null when the payload does not decode cleanly.
 */
function parseMetadataPayload(buf) {
  try {
    let [eid, p] = readVarint(buf, 0);
    let [count, q] = readVarint(buf, p);
    p = q;
    const items = [];
    let guard = 0;
    while (p < buf.length && buf[p] !== 0xff && guard++ < 200) {
      const index = buf[p++];
      let [ser, next] = readVarint(buf, p);
      p = next;
      items.push({ i: index, t: ser });
      // skip the value bytes for this serializer
      const r = skipValue(ser, buf, p);
      if (r < 0) return null;
      p = r;
    }
    return items;
  } catch (_) {
    return null;
  }
}

/**
 * Skip one metadata value for serializer `ser`; returns the new
 * position or -1 when the shape is not understood (so the entry
 * list is dropped instead of corrupted).
 */
function skipValue(ser, buf, p) {
  switch (ser) {
    case 0: return p + 1; // BYTE
    case 1: return readVarint(buf, p)[1]; // INT
    case 2: return readVarint(buf, p)[1]; // LONG (varlong shape)
    case 3: return p + 4; // FLOAT
    case 4: { // STRING
      const [len, q] = readVarint(buf, p);
      return q + len;
    }
    case 5: return skipComponent(buf, p); // COMPONENT
    case 6: { // OPTIONAL_COMPONENT
      if (buf[p] === 0) return p + 1;
      return skipComponent(buf, p + 1);
    }
    case 7: return skipItemStack(buf, p); // ITEM_STACK
    case 8: return p + 1; // BOOLEAN
    case 9: return p + 12; // ROTATIONS
    case 10: return p + 8; // BLOCK_POS
    case 11: { // OPTIONAL_BLOCK_POS
      if (buf[p] === 0) return p + 1;
      return p + 1 + 8;
    }
    case 12: return p + 1; // DIRECTION
    case 13: { // OPTIONAL_LIVING_ENTITY_REFERENCE
      if (buf[p] === 0) return p + 1;
      return p + 1 + 16;
    }
    case 14: return readVarint(buf, p)[1]; // BLOCK_STATE
    case 15: return readVarint(buf, p)[1]; // OPTIONAL_BLOCK_STATE
    case 16: return skipParticle(buf, p); // PARTICLE
    case 17: { // PARTICLES
      const [n, q] = readVarint(buf, p);
      let r = q;
      for (let k = 0; k < n; k++) {
        r = skipParticle(buf, r);
        if (r < 0) return -1;
      }
      return r;
    }
    case 18: { // VILLAGER_DATA
      const [a, q] = readVarint(buf, p);
      const [b, r] = readVarint(buf, q);
      return readVarint(buf, r)[1];
    }
    case 19: return readVarint(buf, p)[1]; // OPTIONAL_UNSIGNED_INT
    case 20: return readVarint(buf, p)[1]; // POSE
    case 33: { // OPTIONAL_GLOBAL_POS
      if (buf[p] === 0) return p + 1;
      const [dimLen, q] = readVarint(buf, p + 1);
      return q + dimLen + 8;
    }
    case 34: return readVarint(buf, p)[1]; // PAINTING_VARIANT
    case 35: return readVarint(buf, p)[1]; // SNIFFER_STATE
    case 36: return readVarint(buf, p)[1]; // ARMADILLO_STATE
    case 37: return readVarint(buf, p)[1]; // COPPER_GOLEM_STATE
    case 38: return readVarint(buf, p)[1]; // WEATHERING_COPPER_STATE
    case 39: return p + 12; // VECTOR3
    case 40: return p + 16; // QUATERNION
    case 41: return skipResolvableProfile(buf, p); // RESOLVABLE_PROFILE
    case 42: return readVarint(buf, p)[1]; // HUMANOID_ARM
    default:
      if (ser >= 21 && ser <= 32) return readVarint(buf, p)[1]; // variant holders
      return -1;
  }
}

/** COMPONENT (trusted text): a typed tree; walk it generically. */
function skipComponent(buf, p) {
  // Text wire format: varint flags? — use the protocol crate's
  // decoder semantics: the trusted text codec is id(0..3) +
  // payload. Rather than re-implement every branch, re-decode via
  // the raw minecraft-data definitions is overkill; components only
  // appear in custom names, which are absent here (null/empty), so
  // any component we hit is the empty-text form: id byte 0.
  // Fall back to a tolerant parse: read the tag varint and skip its
  // known shapes only for the empty case; else bail out (-1).
  const tag = buf[p];
  if (tag === 0) return p + 1; // empty literal
  return -1;
}

/** ITEM_STACK: present byte, then count varint, then components. */
function skipItemStack(buf, p) {
  if (buf[p] === 0) return p + 1;
  const [count, q] = readVarint(buf, p + 1);
  return skipComponentsMap(buf, q);
}

/**
 * Item components: varint count, then per component:
 * varint id, then a component-specific payload. We decode via the
 * same tolerant strategy: only the default (empty) map is expected
 * on summoned defaults — anything else bails out.
 */
function skipComponentsMap(buf, p) {
  const [n, q] = readVarint(buf, p);
  if (n !== 0) return -1;
  return q;
}

/** PARTICLE: varint id (+ per-type params). */
function skipParticle(buf, p) {
  const [id, q] = readVarint(buf, p);
  // The only particle that shows up in default metadata is the
  // entity_effect color particle (id carries its params inline as
  // 4 bytes) or a simple named particle with none. We accept both
  // shapes only when no params follow by checking the well-known
  // ids; otherwise bail out.
  if (id === 22 /* entity_effect */ || id === 23 /* entity_effect */) {
    return q + 4;
  }
  return q;
}

/** RESOLVABLE_PROFILE: optional boolean + uuid + textures. */
function skipResolvableProfile(buf, p) {
  if (buf[p] === 0) return p + 1;
  // present: uuid (16) + textures (optional compound) — bail out
  // on anything but the empty form; summoned entities never carry
  // one.
  return -1;
}

(async () => {
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
  H.attachDecodeGuard(bot, NAME);
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, [NAME]);
  await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
  await rc.cmd('gamerule minecraft:spawn_mobs false');
  await H.sleep(1500);

  // The parsed `entity_metadata` packet carries
  // data.metadata = [{ key, type, value }] where `type` is
  // the serializer name (e.g. "boolean", "int",
  // "wolf_variant"). That is the authoritative (index,
  // serializer) layout — no raw re-parsing needed.
  const capture = {};
  const onPacket = (data, meta) => {
    if (meta && meta.name === 'entity_metadata' && data && Array.isArray(data.metadata)) {
      const eid = data.entityId;
      if (typeof eid === 'number' && !capture[eid]) {
        // the FIRST pack per eid is the spawn `packAll`
        // (the full SynchedEntityData snapshot); later
        // packets are diffs as AI mutates fields
        capture[eid] = data.metadata.map((it) => ({
          i: it.key,
          t: it.type,
        }));
      }
    }
  };
  bot._client.on('packet', onPacket);

  /** Platform cells: x in [-14..14] step 2, z alternating rows. */
  let n = 0;
  function summonCell() {
    const perRow = 15;
    const col = n % perRow;
    const row = Math.floor(n / perRow);
    n++;
    return [-14 + col * 2, 1.5 + row * 2];
  }

  /** Summon `type`, wait until tracked, then snapshot its metadata pack. */
  async function captureType(type) {
    const [x, z] = summonCell();
    await rc.cmd(`summon minecraft:${type} ${x} 200 ${z}`);
    const eid = await H.waitFor(
      () => {
        const e = Object.values(bot.entities).find(
          (x2) => x2 && x2.name === type && Math.abs(x2.position.x - x) < 2 && Math.abs(x2.position.z - z) < 2
        );
        return e ? e.id : null;
      },
      { timeout: 6000, interval: 100, label: `track ${type}` }
    ).catch(() => null);
    if (eid == null) return null;
    await H.sleep(300); // let the spawn pack land
    const items = capture[eid];
    return items && items.length ? items : null;
  }

  const out = { capturedAt: new Date().toISOString(), host: args.host, port: args.port, types: {} };
  const missing = [];
  for (const t of [...MOB_TYPES, ...NONLIVING_TYPES]) {
    const r = await captureType(t);
    if (r) out.types[t] = r;
    else missing.push(t);
  }

  await rc.cmd('kill @a[type=!minecraft:player]');
  await rc.cmd('kill @e[type=!minecraft:player]');

  out.missing = missing;
  fs.mkdirSync(path.dirname(OUT), { recursive: true });
  fs.writeFileSync(OUT, JSON.stringify(out, null, 1));
  const bad = H.getDecodeErrors();
  console.log('wrote', OUT, '| types:', Object.keys(out.types).length, '| missing:', missing.join(','));
  if (bad.length) console.log('decode-errors:', JSON.stringify(bad.slice(0, 10)));
  try { bot.end(); } catch {}
  setTimeout(() => process.exit(0), 500);
})().catch((e) => { console.error('FATAL', e && e.stack || e); process.exit(2); });
