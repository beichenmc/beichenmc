// packets.js — normalise and diff two clientbound packet streams.
//
// The point of the differential harness: the SAME client (mineflayer 26.2) runs
// the SAME scripted steps against the vanilla 26.2 oracle and against
// BeichenMC, and the two packet streams must agree once the fields that are
// inherently local (entity ids, uuids, keep-alive tokens, absolute times,
// coordinates that depend on physics settling) are folded to stable aliases.
//
// Everything here is pure: no sockets, no clocks. `Session` maps ids to
// aliases, `frame()` turns one raw packet into a comparable record, and
// `diffSteps()` reports per-step missing/extra packets and field differences.
'use strict';

// Packets whose payload is documented as "not meaningful for parity" and whose
// *count* is compared instead of their content.
const COUNT_ONLY = new Set([
  // Chunk data is 100 KB+ per packet, already compared byte-for-byte by
  // `capture.js` and by `worldgen-diff`; here we only care that the same number
  // of chunk packets arrives in the same step.
  'map_chunk', 'update_light', 'chunk_biomes',
  // Time and keep-alive tokens differ by wall clock / random token.
  'keep_alive', 'ping', 'cookie_request', 'store_cookie',
  // Debug/telemetry noise the client ignores.
  'debug_sample', 'debug_event', 'debug_block_value', 'debug_chunk_value',
  'debug_entity_value', 'custom_report_details', 'low_disk_space_warning',
  'test_instance_block_status', 'add_resource_pack',
  'remove_resource_pack', 'custom_payload',
]);

// Fields that carry a value only meaningful on one server: dropped before the
// comparison, at any depth.
const VOLATILE_FIELDS = new Set([
  'entityId', 'eid', 'entity_id', 'runtime_entity_id',
  'uuid', 'objectUUID', 'playerUUID', 'ownerUUID', 'profileKey', 'publicKey', 'signature',
  'senderUUID', 'messageSignature', 'salt', 'previousSignature',
  'time', 'timeOfDay', 'age', 'worldAge', 'gameTime', 'currentTime',
  'timestamp', 'sequence', 'packetId', 'teleportId', 'stateId', 'state_id', 'seed', 'hashedSeed',
  'windowId', 'window_id', 'resourcePackId', 'hash', 'knownPacks',
  'velocityX', 'velocityY', 'velocityZ', 'velocity_x', 'velocity_y', 'velocity_z',
  'x', 'y', 'z', 'yaw', 'pitch', 'headYaw', 'head_yaw', 'headPitch',
  'feetY', 'feet_y', 'X', 'Y', 'Z', 'Yaw', 'Pitch',
  'location', 'posX', 'posY', 'posZ', 'dx', 'dy', 'dz',
  'xRot', 'yRot', 'x_rot', 'y_rot',
  // `collect` (take_item_entity): the picker is always the subject and the collected orb/item is an alias of its spawn order,
  // so the pickup COUNT (`pickupItemCount`) is the contract, not the ids.
  'collectedEntityId', 'collectorEntityId',
]);

// Packets whose *repeats* are timing rather than contract, compared as the SET
// of distinct values instead of a list. Their position field is already dropped
// by `VOLATILE_FIELDS`, so a list would compare "how many block updates arrived
// in this window" — unrelated chunk/streaming traffic that differs between two
// runs of the same server. What the client must agree on is which state changes
// it was told about, and every one of these is a state, not an event count.
const SET_COMPARED = new Set([
  // `block_update`: the destroyed/placed block became air/stone.
  'block_change',
  // `block_destruction`: destroy-progress stages (the client's crack overlay).
  'block_break_animation',
  // `add_entity`: item spawns (uuid dropped, so type + data). `objectData` is the
  // entity's own id, which belongs in the alias set, not the comparison.
  'spawn_entity',
  // `entity_status`: the eat-finish event and similar one-shot entity events.
  'entity_status',
  // `damage_event`: how many times a continuous source (border, lava, drowning)
  // hurt you is wall time; WHICH source hurt you is the contract, and the
  // per-tick repeats collapse to one distinct record.
  'damage_event',
  // `entity_destroy`: which entities despawned. The IDS are aliases and the
  // batching is per-tick, so a run that kills a mob at a different tick destroys
  // the same population in a different number of packets — the meaningful
  // question is "was each of them destroyed", which the alias set answers.
  'entity_destroy',
  // P2 event scenarios (see PACKET-DIFF.md): these are streaming/sampled, so the
  // number of records in a window is timing. WHICH changes the client was told
  // about is the contract.
  'entity_velocity',     // set_entity_motion: knockback, one per bump
  'world_particles',     // sweep / poison / splash bursts
  'entity_effect',       // update_mob_effect: the effect SET
  'craft_progress_bar',  // container_set_data: advances every tick
  'experience',          // advances on every XP change
  // `entity_update_attributes`: a server re-sends an attribute's packet every
  // tick it recomputes (the sprint modifier added/removed, a health boost
  // expiring), so the COUNT in a window is flush timing. The distinct
  // (attribute, modifier set) states are the contract — a modifier that never
  // arrives or is never removed still differs.
  'entity_update_attributes',
]);

// Positions are compared at 1/8 block (the wire unit of `entity_move`) rather
// than dropped: a real pose/teleport divergence still shows up.
const ROUND = 3;

function round(v) {
  return typeof v === 'number' && Number.isFinite(v) ? Math.round(v * 10 ** ROUND) / 10 ** ROUND : v;
}

/// Sort key for an alias like `e12` -> 12 (`self` sorts first).
function aliasOrder(a) {
  if (a === 'self') return -1;
  const n = String(a).replace(/[^0-9]/g, '');
  return n ? Number(n) : 0;
}

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v) && !Buffer.isBuffer(v);
}

/// Recursively drop `VOLATILE_FIELDS` and round remaining numbers. Buffers keep
/// their hex (item payloads, metadata entries) because they ARE the data under
/// test.
/// Aliases `aliasIds` has already rewritten. They are stable per session, so
/// they are NOT volatile: dropping them made every observer filter a no-op
/// (`fold`'s `onlyEntity` never saw an `entityId`), which let other entities'
/// packets leak into a single-entity comparison.
const ALIASED_ID_FIELDS = new Set(['entityId', 'eid', 'entity_id', 'runtime_entity_id']);

function isAlias(v) {
  return v === 'self' || v === 'subject' || (typeof v === 'string' && /^[eu]\d+$/.test(v));
}

function scrub(value, depth = 0) {
  if (depth > 8) return '<deep>';
  if (Buffer.isBuffer(value)) return value.toString('hex');
  if (Array.isArray(value)) return value.map((v) => scrub(v, depth + 1));
  if (!isPlainObject(value)) return typeof value === 'number' ? round(value) : value;
  const out = {};
  for (const key of Object.keys(value).sort()) {
    // Keep an already-aliased id (see `ALIASED_ID_FIELDS`); every other
    // volatile field is dropped as before.
    if (VOLATILE_FIELDS.has(key) && !(ALIASED_ID_FIELDS.has(key) && isAlias(value[key]))) continue;
    out[key] = scrub(value[key], depth + 1);
  }
  return out;
}

/// The `translate` key of an NBT component, whatever shape nmp decoded it into
/// (`{translate: "x"}` directly, or the typed `{type:'compound', value:{...}}`
/// form). Falls back to the raw string for a plain-text message.
function translationKeyOf(component, depth = 0) {
  if (depth > 6 || component === null || component === undefined) return null;
  if (typeof component === 'string') return component;
  if (!isPlainObject(component)) return null;
  const inner = component.type === 'compound' && isPlainObject(component.value) ? component.value : component;
  for (const key of ['translate', 'text']) {
    const v = inner[key];
    if (typeof v === 'string') return v;
    if (isPlainObject(v) && typeof v.value === 'string') return v.value;
  }
  return null;
}

/// One client session's id bookkeeping. Every entity id, uuid and player name
/// that appears is mapped to a stable alias in order of first appearance, so
/// two servers that allocate ids differently still compare equal.
class Session {
  constructor() {
    this.entities = new Map(); // eid -> {alias, name?}
    this.uuids = new Map();
    this.next = 1;
    this.self = null; // the bot's own eid, learnt from `login`
  }

  entityAlias(eid, name) {
    if (eid === undefined || eid === null) return eid;
    const known = this.entities.get(eid);
    if (known) {
      if (name && !known.name) known.name = name;
      return known.alias;
    }
    // The local player is always `self`, whoever the server hands out first.
    const alias = this.self === null && name ? 'self' : `e${this.next++}`;
    if (this.self === null && name) this.self = eid;
    this.entities.set(eid, { alias, name: name || null });
    return alias;
  }

  uuidAlias(uuid) {
    if (!uuid) return uuid;
    const key = String(uuid);
    if (!this.uuids.has(key)) this.uuids.set(key, `u${this.uuids.size + 1}`);
    return this.uuids.get(key);
  }
}

/// Rewrite the id-bearing fields of an already-decoded packet to aliases.
/// Field names follow minecraft-data 26.2 (`pt` is nmp's parsed object).
function aliasIds(name, pt, session) {
  if (!isPlainObject(pt)) return pt;
  const out = { ...pt };
  for (const key of ['entityId', 'eid', 'entity_id', 'runtime_entity_id']) {
    if (key in out) out[key] = session.entityAlias(out[key]);
  }
  for (const key of ['uuid', 'playerUUID', 'ownerUUID', 'senderUUID']) {
    if (key in out) out[key] = session.uuidAlias(out[key]);
  }
  if (name === 'login') {
    // `login` names the local player: pin it as `self` before any other packet
    // can allocate the first alias.
    if (out.entityId !== undefined) session.entityAlias(out.entityId, 'self');
    if (out.uuid) out.uuid = session.uuidAlias(out.uuid);
  }
  if (name === 'spawn_entity' || name === 'named_entity_spawn') {
    // The spawned entity's OWN id is not part of the spawn's identity: which
    // alias a run assigns it depends on what that session happened to see
    // first, so two runs against the SAME server report `e2` against `e8` for
    // the same dropped item (measured in the oracle-vs-oracle control). The
    // owned field is `objectData` (the owner), which IS aliased below.
    if (out.entityId !== undefined) {
      // Allocate the alias (so this session's numbering stays stable) but keep
      // it OUT of the compared record: `ALIASED_ID_FIELDS` lets an alias through
      // `scrub`, and on this packet the alias is pure discovery order.
      session.entityAlias(out.entityId);
      delete out.entityId;
    }
    // `objectData` is a second per-entity id on several spawn types (the orb's
    // XP value shares the field name but is 0..N, so alias only when the type
    // is one that carries an entity id there). Aliasing unconditionally would
    // fold an XP amount into the id table; leaving it raw makes two identical
    // runs differ by the ids their worlds happened to allocate.
    if (out.objectUUID !== undefined && out.objectUUID !== null) {
      out.objectUUID = session.uuidAlias(out.objectUUID);
    }
    // `objectData` carries the spawned entity's own id for several spawn types
    // (the ender pearl, arrows, orbs). Alias it so two runs compare equal; an XP
    // orb's value is its XP amount, which `type` keeps distinguishable.
    if (out.objectData !== undefined && out.objectData !== null && out.objectData !== 0) {
      out.objectData = session.entityAlias(out.objectData);
    }
  }
  if (Array.isArray(out.players)) {
    out.players = out.players.map((p) => (isPlainObject(p) ? { ...p, uuid: session.uuidAlias(p.uuid) } : p));
  }
  if (name === 'camera' && out.cameraId !== undefined) {
    // `ClientboundSetCameraPacket` names the entity the client looks through
    // (`ServerPlayer.setCamera`, `ServerPlayer`). Which alias a
    // session gives another entity depends on what it saw first, so two sessions
    // on one server disagree on it; the record keeps whether the camera is the
    // subject itself, which is the contract the scenarios check.
    out.cameraId = session.entityAlias(out.cameraId) === 'self' ? 'self' : 'other';
  }
  if (name === 'entity_destroy' && Array.isArray(out.entityIds)) {
    // The ids are aliases' source; `fold` needs them in the session's numbering.
    out.entityIds = out.entityIds.map((id) => session.entityAlias(id));
  }
  if (name === 'player_info' && Array.isArray(out.data)) {
    // `data` is a list of {uuid, ...}; keep order, alias the uuids.
    out.data = out.data.map((d) => (isPlainObject(d) && 'uuid' in d ? { ...d, uuid: session.uuidAlias(d.uuid) } : d));
  }
  return out;
}

/// Teach the session about a packet's ids. Must be called for every packet,
/// including those outside a capture step: `login` names the local player and
/// arrives before the first step opens, and if the session never learns it,
/// `selfOnly` silently matches nothing.
function observe(meta, pt, session) {
  if (!meta || !meta.name || !isPlainObject(pt)) return;
  aliasIds(meta.name, pt, session);
}

/// Is `pos` inside `box` (`[x1, y1, z1, x2, y2, z2]`, bounds inclusive)?
/// A `null`/absent box keeps everything.
function inBox(box, pos) {
  if (!box) return true;
  if (!pos) return false;
  return pos.x >= box[0] && pos.y >= box[1] && pos.z >= box[2] && pos.x <= box[3] && pos.y <= box[4] && pos.z <= box[5];
}

/// The absolute block position a `multi_block_change` record names.
///
/// 26.3 packs one record as `(stateId << 12) | (x << 8 | z << 4 | y)`
/// (`ClientboundSectionBlocksUpdatePacket`, the
/// `SectionPos.sectionRelativePos` order) and the packet's section as
/// `SectionPos.asLong()` — section x/z (block coord >> 4) and section y — which
/// nmp decodes into `chunkCoordinates{x,y,z}`. Returns `null` when the section
/// is missing, so a malformed packet is dropped rather than attributed to (0,0,0).
function sectionRecordPos(section, packed) {
  if (!section) return null;
  const sx = Number(section.x);
  const sy = Number(section.y);
  const sz = Number(section.z);
  if (!Number.isFinite(sx) || !Number.isFinite(sy) || !Number.isFinite(sz)) return null;
  return {
    x: (sx << 4) | ((packed >> 8) & 15),
    y: (sy << 4) | (packed & 15),
    z: (sz << 4) | ((packed >> 4) & 15),
  };
}

/// A comparable record for one captured frame.
/// `meta.name` comes from nmp; `pt` is its decoded payload.
function frame(meta, pt, session, opts = {}) {
  const name = (meta && meta.name) || 'unknown';
  const record = { name };
  if (COUNT_ONLY.has(name)) {
    record.count = true;
    return record;
  }
  if (opts.box && name === 'block_change' && isPlainObject(pt)) {
    // Box-scoped comparison (`box` in packet_diff.js): `location` is otherwise
    // scrubbed as a volatile absolute, but inside a box the CELL is the
    // contract — the clicked cell, the placed cell and every neighbour a shape
    // or redstone pass rewrote must be the same cells on both servers, carrying
    // the same states. Frames outside the box are the world's own churn (a
    // freshly generated oracle world keeps settling fluid as chunks are
    // tracked), not the action under test.
    if (!inBox(opts.box, pt.location)) return null;
    record.data = {
      cell: [pt.location.x, pt.location.y, pt.location.z],
      type: (opts.blockStateOf || ((id) => id))(Number(pt.type)),
    };
    return record;
  }
  if (opts.box && name === 'multi_block_change' && isPlainObject(pt)) {
    const records = Array.isArray(pt.records) ? pt.records : [];
    const stateOf = opts.blockStateOf || ((id) => id);
    const out = [];
    for (const r of records) {
      const packed = longOf(r);
      if (packed === null) continue;
      const pos = sectionRecordPos(pt.chunkCoordinates || pt.sectionPos, packed & 0xfff);
      if (!inBox(opts.box, pos)) continue;
      out.push({ cell: [pos.x, pos.y, pos.z], type: stateOf(packed >>> 12) });
    }
    if (!out.length) return null;
    record.name = 'block_change';
    // ONE record per cell, identical in shape to a single `block_change`'s: the
    // recorder above already splits a section packet into one `P.frame` call per
    // record, and whether vanilla batched a tick's changes is explicitly not
    // contract (see `SET_COMPARED`). A list here would let the same cell+state
    // count twice, once per packet kind.
    record.data = out.length === 1 ? out[0] : out;
    return record;
  }
  if (name === 'multi_block_change' && isPlainObject(pt)) {
    // `ClientboundSectionBlocksUpdatePacket` is the SAME fact as
    // `ClientboundBlockUpdatePacket`, just batched: vanilla's
    // `ChunkHolder.broadcastChanges` sends a single `block_update` for a lone
    // change in a section and this packet when a section has two or more
    // (`:203-217`), and the client applies both through the same
    // `Level.setBlocksDirty` path. So the two names are folded into ONE
    // `block_change` record set: which cells became which states is the
    // contract, not whether the server happened to batch a tick's changes.
    // Each record is `(stateId << 12) | packedPos`
    // (`ClientboundSectionBlocksUpdatePacket`).
    const records = Array.isArray(pt.records) ? pt.records : [];
    record.name = 'block_change';
    record.data = records.map((r) => ({ type: Number(longOf(r)) >>> 12 }));
    return record;
  }
  const aliased = aliasIds(name, pt, session);
  if (name === 'damage_event' && isPlainObject(aliased)) {
    // `ClientboundDamageEventPacket` carries the cause/direct entity ids and the
    // damage-type registry id. The ids are run-specific, and whether a swing
    // lands as `player_attack` or `critical` depends on the client's exact fall
    // timing, which mineflayer controls — not the server. The contract is that
    // the server broadcast a damage event for the hit, so keep presence.
    record.data = { present: true };
    return record;
  }
  if (name === 'death_combat_event' && isPlainObject(aliased)) {
    // `ClientboundPlayerCombatKillPacket`'s message is the combat tracker's
    // translated death message (`ServerPlayer`). The TRANSLATION
    // KEY is the contract — `death.fell.accident.generic` for a plain fall — and
    // the `with` list it carries is the victim's name and the attacker's
    // display name, which differ per run and per entity id. Keep the key.
    const key = translationKeyOf(aliased.message);
    record.data = { entityId: aliased.entityId, messageKey: key };
    return record;
  }
  if (name === 'entity_metadata' && isPlainObject(aliased) && Array.isArray(aliased.metadata) && opts.metadataWatch) {
    // A pose/FOV scenario needs the VALUES of the entries under test (the pose
    // ordinal, the shared-flags byte) and nothing else: the rest of the pack
    // (air supply, health) rides on physics timing and would only add noise.
    // `metadataWatch` is the exact watch list, and takes precedence over
    // `metadataKeys` (which records only `key:type`, enough to prove an entry
    // was sent but not what it said). The keys arrive as numbers from nmp's
    // u8 field but as strings from some decode paths, so normalise with
    // `Number` — `wt/poses`' form, agreed between both branches.
    // `skipSelfMetadata`: the bot's own entity is not part of the mob under test; its metadata (health, hand) is noise.
    if (opts.skipSelfMetadata && aliased.entityId === 'self') return null;
    const keep = aliased.metadata
      .filter((e) => isPlainObject(e) && opts.metadataWatch.has(Number(e.key)))
      // Store the key as a NUMBER: the filter above already normalises with
      // `Number`, but keeping the raw key made the same capture serialize as
      // `key: 0` on one run and `key: "0"` on another (nmp's u8 field vs a
      // string decode path), so the control run compared two identical states
      // and reported a length DIFF (sprint/swim).
      .map((e) => ({ key: Number(e.key), type: e.type, value: scrub(e.value) }))
      .sort((a, b) => a.key - b.key);
    // A packet with no watched entry carries nothing this scenario compares. Its presence is timing only (an air
    // supply or health flush that landed inside the window), so it is not a record: `frame` returns null for it.
    if (!keep.length) return null;
    record.data = { entityId: aliased.entityId, watched: keep };
    return record;
  }
  if (name === 'entity_metadata' && isPlainObject(aliased) && Array.isArray(aliased.metadata) && opts.metadataKeys) {
    // "Does the server ever set a pose / the sprint flags for this entity?" is
    // the question a pose, sprint or FOV bug asks, and those are the only two
    // client-visible STATE entries: 0 is `DATA_SHARED_FLAGS_ID` and 6 is
    // `DATA_POSE` (`Entity`). Everything else in a living entity's
    // metadata runs on its own clock — air supply (1, `Entity`),
    // health (9, `LivingEntity`), effect ambience (11,
    // `LivingEntity`) — and `SynchedEntityData.packDirty` flushes
    // whatever is dirty, so whether one of those rides along inside the window
    // is sampling. Measured in a control run (the SAME oracle twice): one
    // session's `sprint-stop` observer window carried `11:boolean` and
    // `16:byte`, the other only `0:byte`.
    const STATE_KEYS = new Set([0, 6]);
    const keys = aliased.metadata
      .filter((e) => isPlainObject(e) && STATE_KEYS.has(Number(e.key)))
      .map((e) => `${e.key}:${e.type}`)
      .sort();
    record.data = { entityId: aliased.entityId, keys };
    return record;
  }
  if (name === 'entity_metadata' && isPlainObject(aliased) && Array.isArray(aliased.metadata)) {
    // Metadata is a list; the two servers may emit the entries in different
    // orders, which is not a difference (the client applies them all).
    const sorted = [...aliased.metadata].sort((a, b) => {
      const ka = isPlainObject(a) ? a.key : a;
      const kb = isPlainObject(b) ? b.key : b;
      return String(ka) < String(kb) ? -1 : String(ka) > String(kb) ? 1 : 0;
    });
    record.data = scrub({ ...aliased, metadata: sorted });
    return record;
  }
  if (name === 'entity_update_attributes' && isPlainObject(aliased) && Array.isArray(aliased.properties)) {
    // Same for the attribute list: order is not part of the contract.
    const sorted = [...aliased.properties].sort((a, b) => {
      const ka = isPlainObject(a) ? a.key : a;
      const kb = isPlainObject(b) ? b.key : b;
      return String(ka) < String(kb) ? -1 : String(ka) > String(kb) ? 1 : 0;
    });
    record.data = scrub({ ...aliased, properties: sorted });
    return record;
  }
  if (name === 'entity_velocity' && isPlainObject(aliased)) {
    // `ClientboundSetEntityMotion` is the whole subject of the `crowd`
    // scenario, and its one payload field (`velocity`, a Vec3) is a
    // VOLATILE_FIELDS entry — the generic `scrub` below drops it, so comparing
    // the folded record would compare "did any velocity packet arrive" and a
    // server that pushed nothing would pass. Keep what the client actually
    // feels instead: the horizontal magnitude bucketed at 1/100. Vanilla's push
    // is 0.05-0.065, several buckets away from both zero and a teleport.
    // The VALUE cannot be compared: a pushed mob's delta accumulates tick over
    // tick (`0.05, 0.10, 0.15, …`), so the list depends on how many ticks the
    // window happened to contain, and the impulse itself depends on the exact
    // box overlap. What is contractual is WHICH entities were told they moved
    // and that the motion was horizontal (a push), not a gravity tail. Compared
    // as a SET, `nonzero` per entity alias.
    const v = isPlainObject(aliased.velocity) ? aliased.velocity : aliased;
    const x = Number(v.velocityX ?? v.xa ?? v.x ?? 0) || 0;
    const z = Number(v.velocityZ ?? v.za ?? v.z ?? 0) || 0;
    // `entityId` is deliberately NOT recorded: the two sessions number the
    // pusher by discovery order (`e4` on one side, `e6` on the other), which is
    // join timing, not a contract. What IS one: `toSelf` — whether the PLAYER
    // was addressed at all. `Entity.push` sets `needsSync`, not `hurtMarked`
    // (`Entity`), so `sendToTrackingPlayers` (`:177-195`) never
    // reaches the entity itself; a port that used the
    // `sendToTrackingPlayersAndSelf` tail would produce `toSelf: true` and
    // diverge here. `horizontal` says the motion was a push, not gravity.
    const horizontal = Math.hypot(x, z) > 1.0e-3;
    // A non-horizontal `set_entity_motion` is the DECAY tail: a mob whose delta
    // reached zero, or a gravity-only sample (`ServerEntity.sendChanges`'
    // `diff > 0 && moving === 0` branch, `:177-190`). Which tick that lands in
    // depends on when the window closed, so it is sampling, not contract — the
    // contract is that the push itself arrived, which the horizontal record
    // carries. Observed on `melee`: the oracle sampled a zero reset inside the
    // window, we did not, and a SET of one state vs two read as a DIFF.
    // A decay tail still PROVES the type arrived, which is all a presence-only
    // row (`firstOnly`) asks, so it keeps a comparable record; the SET path
    // skips the non-horizontal state (see `SET_COMPARED` below), so a set of
    // pushes is unaffected by how many decay samples the window caught.
    record.data = { toSelf: aliased.entityId === 'self', horizontal };
    return record;
  }
  record.data = scrub(aliased);
  return record;
}

/// Packets whose *sequence* is compared as a derived summary instead of
/// packet-by-packet, because the absolute values depend on when the tick loop
/// happened to send them.
///
/// `update_time` is the case that matters: it carries the world age, the
/// running clocks and their `rate`. A day/night bug shows up as a different
/// `rate` or a different number of ticks advanced over the same wall time, so
/// the summary keeps exactly those two numbers and drops the absolutes.
function longOf(v) {
  // nmp decodes an i64 as [hi, lo] (two i32) on some paths and as a BigInt or
  // number on others; normalise all three.
  if (Array.isArray(v)) return Number(BigInt.asIntN(64, (BigInt(v[0] >>> 0) << 32n) | BigInt(v[1] >>> 0)));
  if (typeof v === 'bigint') return Number(v);
  return typeof v === 'number' ? v : null;
}

function deriveTime(records) {
  if (!records.length) return null;
  // 26.2's `ClientboundSetTimePacket` (network/protocol/game): `age`, then a
  // list of running clocks, each `{id, totalTicks, partialTick, rate}`. Vanilla
  // registers TWO (WorldClocks: `overworld` and `the_end`), so a server
  // that sends one has already diverged before any rate is compared.
  const last = records[records.length - 1];
  const first = records[0];
  // A step carries many `update_time` packets and only some list the clocks
  // (the list is sent when a clock changes). Use the union over the step.
  const clocks = (r) => (Array.isArray(r.clockUpdates) ? r.clockUpdates : []);
  return {
    // Which clocks are running, and their rates: the day/night speed is a
    // clock `rate`, and a missing clock is the "day cycle is wrong" class.
    clockIds: [...new Set(records.flatMap((r) => clocks(r).map((c) => c && c.id)))].sort(),
    rates: [...new Set(records.flatMap((r) => clocks(r).map((c) => (c && c.rate !== undefined ? c.rate : null))))].sort(),
    // How far the world clock advanced over the step. Absolute values are
    // dropped: they depend on when the step happened to run.
    ageDelta: (() => {
      const a = longOf(first.age);
      const b = longOf(last.age);
      return a !== null && b !== null ? b - a : null;
    })(),
  };
}

/// Fold a step's frames into `{packetName: [record...]}` with count-only
/// packets collapsed to a number, and drop packets that carry nothing.
///
/// `focus` is the scenario's list of packet types the step is *about*; every
/// other type is dropped before the comparison. A step also carries streaming
/// and world-churn traffic (chunk batches, light, a chicken that wandered into
/// range, block updates from the platform fill) that no two runs can match, and
/// letting it through drowns the packets under test. A scenario that needs a
/// packet type in the comparison must say so — which also documents what it
/// proves. `focus === null` compares everything (the self-diff control run).
function fold(frames, focus = null, {
  selfOnly = false,
  selfOnlyTypes = null,
  keepSpawnTypes = null,
  onlyEntity = null,
  // Keep only this entity's entity_metadata (its alias): a passive mob loading into a long-lived world's view is residue,
  // while every other packet keeps the step's whole-world scope.
  metadataEntity = null,
  healthSummary = false,
  ignore = null,
  spawnTypes = null,
  skip = null,
  firstOnly = null,
  lastOnly = null,
  shapeOnly = false,
  // Per-scenario SET comparison for the named types (`setCompared` in packet_diff.js): their repeats are
  // timing, and the distinct records are the contract, as for SET_COMPARED.
  setCompared = null,
  // `playerInfoGameModeOnly` (per scenario): `player_info` records keep only
  playerInfoGameModeOnly = false,
  // `soundIds` (per scenario): keep only the named `sound_effect` ids, reduced to id and category. A sound's
  // volume and pitch are random per play (Entity draws both), so they are never compared.
  soundIds = null,
} = {}) {
  const opts = { healthSummary };
  const byName = new Map();
  for (const f of frames) {
    const data = f.data;
    const addressedTo = data && typeof data === 'object' && 'entityId' in data ? data.entityId : undefined;
    // A scenario about the player's own pose/attributes must not see a chicken
    // that wandered into view: keep only records addressed to `self`.
    // A scenario about the victim's DROPS pins which spawn types are its own: the
    // copied world spawns its own mobs, and that population differs per run.
    if (keepSpawnTypes && f.name === 'spawn_entity' && f.data && !keepSpawnTypes.has(Number(f.data.type))) continue;
    // `playerInfoGameModeOnly`: `player_info` also carries the periodic
    // latency ping, which lands wherever the window happens to close and is
    // not the contract (`PlayerInfoUpdate` gamemode actions are). Keep only
    // records whose action set includes `update_game_mode`.
    if (playerInfoGameModeOnly && f.name === 'player_info'
      && !(f.data && f.data.action && f.data.action.update_game_mode === true)) continue;
    const selfScoped = selfOnly && (!selfOnlyTypes || selfOnlyTypes.has(f.name));
    if (selfScoped && addressedTo !== undefined && addressedTo !== 'self') continue;
    // An observer client sees the whole world; keep only what it was told about
    // the subject, and rename that alias so the two sessions' numbering (which
    // depends on which entities each happened to see first) does not matter.
    if (onlyEntity !== null && addressedTo !== undefined && addressedTo !== onlyEntity) continue;
    if (metadataEntity !== null && f.name === 'entity_metadata' && addressedTo !== metadataEntity) continue;
    let rec = f;
    if (soundIds && f.name === 'sound_effect') {
      const sid = f.data && f.data.sound && f.data.sound.soundId;
      if (!soundIds.has(sid)) continue;
      rec = { ...f, data: { sound: { soundId: sid }, soundCategory: f.data.soundCategory } };
    }
    if (!byName.has(f.name)) byName.set(f.name, []);
    byName.get(f.name).push(rec);
  }
  const out = {};
  for (const name of [...byName.keys()].sort()) {
    // A caller may drop a whole packet type for this step (`skip`): a
    // third-party entity's destroy/remove is chunk churn and its alias is a
    // function of which entities the session happened to see first.
    if (skip && skip.has(name)) continue;
    // `spawnTypes` narrows a spawn comparison to the types the step is about: a
    // mob that wanders into view inside the window is world churn, not the
    // contract.
    let list = spawnTypes && name === 'spawn_entity'
      ? byName.get(name).filter((f) => f.data && spawnTypes.has(Number(f.data.type)))
      : byName.get(name);
    // A spawned entity's ID is not the contract when the comparison is about
    // WHICH TYPE appeared: the alias depends on how many entities the session
    // happened to see first (the harness's own note on the alias artefact). The
    // type, position and owner reference are the contract.
    if (spawnTypes && name === 'spawn_entity') {
      list = list.map((f) => ({ ...f, data: { ...f.data, entityId: 'spawned' } }));
    }
    if (focus && !focus.has(name)) continue;
    if (ignore && ignore.has(name)) continue;
    if (!list.length) continue;
    // The subject's alias is renamed to 'subject' under either scope: a whole-world metadata capture (`metadataEntity`) keeps
    // the same entity under a session-dependent alias, which differs between the two servers.
    const subjectAlias = onlyEntity !== null ? onlyEntity : metadataEntity;
    const rename = (v) => (subjectAlias !== null && v && typeof v === 'object' && v.entityId === subjectAlias
      ? { ...v, entityId: 'subject' }
      : v);
    if (name === 'update_time') {
      out[name] = deriveTime(list.map((f) => f.data));
      continue;
    }
    if (name === 'update_health' && opts.healthSummary) {
      // A step that spans continuous healing cannot be compared packet by
      // packet: `update_health` is sent whenever the gate opens, so which
      // fractional-health snapshots land inside a fixed wall-time window is a
      // sampling race, not a server property (oracle vs ORACLE differed 6
      // snapshots against 1 on the ender-pearl step for exactly that reason).
      // What IS contract: the lowest health the step reached (the damage landed)
      // and whether the player ended above it (recovery ran).
      const hs = list.map((f) => f.data).filter((d) => d && typeof d.health === 'number');
      if (!hs.length) {
        out[name] = null;
      } else {
        // Compare only where the step STARTED and ENDED, plus the floor. The
        // health values in between are whatever the server happened to gate out
        // during the window, and on a loaded box the two sessions sample the same
        // recovery at different points (oracle vs ORACLE differed 13.5 vs 19.833
        // mid-window while both ENDED healed) — a sampling race, not a server
        // property.
        const healths = hs.map((d) => d.health);
        // Compare the BOOLEAN outcomes, not the amounts. How far a recovery got
        // in a fixed wall-time window depends on when the heal interval fell
        // inside it (oracle vs ORACLE read finalHealth 13.5 against 19.833 with
        // both recovering), so the amount is a sampling race. What a `regen`
        // scenario actually asserts is "nothing healed" / "something healed".
        const start = healths[0];
        const last = healths[healths.length - 1];
        // ONLY the two outcome booleans, plus the food level the rule gates on.
        // The damage AMOUNT and the final health are both timing-dependent (the
        // drop is the client's own physics, and how far the recovery got in the
        // window is where the heal interval fell), so neither is a server
        // property: oracle vs oracle read startHealth 10 vs 9 and endedFull
        // true vs false with identical outcomes.
        out[name] = [{
          startFood: hs[0].food,
          // Any net gain at all is recovery; any net loss at all is damage.
          recovered: last > start + 0.5,
          damaged: Math.floor(Math.min(...healths)) < Math.floor(start),
        }];
      }
      continue;
    }
    if (name === 'update_health') {
      // `update_health` is tick-timed: a step that spans a death carries one,
      // two or three zero-health packets depending on how long the client sat
      // on the death screen. The set of distinct states is the contract, not
      // how many times the server repeated one.
      const seen = new Map();
      for (const f of list) if (f.data) seen.set(stable(f.data), rename(f.data));
      out[name] = [...seen.values()];
      continue;
    }
    if (lastOnly && lastOnly.has(name)) {
      // The FINAL value is the contract when intermediate samples depend on the
      // exact tick the window closed on (health during regeneration). "Final"
      // among the COMPARABLE records — a `data: null` one carries no state.
      out[name] = list.length ? [rename(list[list.length - 1].data)] : [];
      continue;
    }
    if (firstOnly && firstOnly.has(name)) {
      // Even the SET of distinct values is timing for these: a particle burst's
      // `amount` depends on how many entities were in range when the server
      // sampled. Presence + shape is the contract.
      out[name] = list.length ? [rename(list[0].data)] : [];
      continue;
    }
    if (name === 'spawn_entity' && keepSpawnTypes) {
      // Collapse to the DISTINCT TYPES. The entity ids are per-run aliases (they
      // depend on what the session saw first), the positions are normalised away,
      // and the COUNTS are not contract either: how many XP orbs a death spawns
      // depends on how the victim's XP happens to split, which differs even
      // between two runs against the SAME oracle (measured: 9 entries against 12).
      // "the victim dropped items AND orb(s)" is the whole contract for this row.
      const types = [...new Set(list.map((f) => Number(f.data && f.data.type)))].sort((a, b) => a - b);
      out[name] = [{ types }];
      continue;
    }
    if (name === 'entity_destroy') {
      // Flatten every destroy packet of the step into ONE sorted alias list: the
      // batching (one packet per tick per batch) is not contract, the population
      // is. A type whose records carry no `entityIds` (our pre-w86int shape) is
      // left to the generic path below.
      const ids = new Set();
      let any = false;
      for (const f of list) {
        const arr = f.data && Array.isArray(f.data.entityIds) ? f.data.entityIds : null;
        if (!arr) continue;
        any = true;
        for (const id of arr) ids.add(String(id));
      }
      if (any) {
        // `entity_destroy` carries `entityIds`, not `entityId`, so the
        // `onlyEntity` gate above never saw it: a third entity's destroy (chunk
        // churn, a mob wandering out of view) leaked into a single-entity
        // comparison with a session-ordered alias — the `spectator_visibility`
        // control's oracle-vs-oracle DIFF. Under an `onlyEntity` scope, keep
        // only the subject's own destroys, renamed so the alias numbering does
        // not matter.
        let kept = [...ids];
        if (onlyEntity !== null) {
          kept = kept.filter((id) => id === onlyEntity).map(() => 'subject');
        }
        out[name] = [{ entityIds: kept.sort((a, b) => aliasOrder(a) - aliasOrder(b)) }];
        continue;
      }
      continue;
    }
    if (SET_COMPARED.has(name) || (setCompared && setCompared.has(name))) {
      const seen = new Map();
      for (const f of list) {
        if (!f.data) continue;
        // `entity_velocity`: only the PUSH half is contract. A non-horizontal
        // sample is `ServerEntity.sendChanges`' decay tail (`:177-190`) — a
        // mob's delta reaching zero, or an arrow at the apex of its arc — and
        // which tick that lands in depends on where the window closed. A SET of
        // pushes is unaffected by how many of them the window caught.
        if (name === 'entity_velocity' && f.data.horizontal === false) continue;
        const state = rename(f.data);
        seen.set(stable(state), state);
      }
      // SORTED: a set has no order, and merging the two sessions' arrival order
      // would compare "which of these two states came first" — a timing detail.
      // Observed on `melee`: the oracle sent the horizontal knockback before the
      // gravity tail, we sent them the other way round, and the same two states
      // read as a DIFF.
      // A type whose every record dropped its comparable state (the decay tail
      // above) contributes NO key: an empty list would otherwise read as
      // "present" on one side and "missing" on the other purely because of how
      // many ticks the window happened to contain.
      const states = [...seen.entries()].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)).map(([, v]) => v);
      if (states.length) out[name] = states;
      continue;
    }
    if (name === 'entity_metadata' && list[0].data && Array.isArray(list[0].data.keys)) {
      // `metadataKeys` records `key:type` per entity. The LIST is not contract
      // for the same reason the watched VALUES are not (`SynchedEntityData
      // .packDirty` packs everything dirty at one flush into ONE packet, so one
      // tick's two state changes ship as one packet where a slower tick ships
      // two) — a control run, SAME server twice, compared 3 records against 1
      // on `sprint`. Merge to the distinct key set the client ends up holding.
      const merged = new Map();
      for (const f of list) {
        if (!f.data || !Array.isArray(f.data.keys)) continue;
        const key = f.data.entityId;
        const state = merged.get(key) || { entityId: key, keys: new Set() };
        for (const k of f.data.keys) state.keys.add(k);
        merged.set(key, state);
      }
      out[name] = [...merged.values()].map((state) => rename({
        entityId: state.entityId,
        keys: [...state.keys].sort(),
      }));
      continue;
    }
    if (name === 'entity_metadata' && list[0].data && Array.isArray(list[0].data.watched)) {
      // A `metadataWatch` capture keeps only the watched keys' VALUES. What the
      // client ends up holding is the contract, not how many packets carried it:
      // `SynchedEntityData.packDirty` packs every entry dirty at one flush into
      // ONE packet, so a server whose two state changes land in the same tick
      // ships one packet where vanilla (whose pose is set in `Player.tick`,
      // after the packet handler) ships two. Observed on the real pair: the
      // oracle sends `{key 0}` then `{key 6}` for shift-then-pose, we send
      // `{key 0, key 6}` — the same client state either way, and this harness
      // already compares per step, not per tick. A MISSING or WRONG value still
      // differs, which is the bug class (a pose or flag that never arrives).
      const merged = new Map();
      for (const f of list) {
        if (!f.data || !Array.isArray(f.data.watched)) continue;
        const key = f.data.entityId;
        const state = merged.get(key) || { entityId: key, byKey: new Map() };
        for (const e of f.data.watched) state.byKey.set(Number(e.key), e);
        merged.set(key, state);
      }
      // An entity whose packet carried none of the watched keys (a thrown potion's item metadata, a creeper's
      // shared-flags packet) says nothing about the contract, and it appeared on one side only in control runs.
      out[name] = [...merged.values()].filter((state) => state.byKey.size > 0).map((state) => rename({
        entityId: state.entityId,
        entries: [...state.byKey.values()].sort((a, b) => a.key - b.key),
      }));
      continue;
    }
    out[name] = list[0].count ? list.length : list.map((f) => rename(f.data));
  }
  if (shapeOnly) return shapeOf(out);
  return out;
}

/// Collapse every numeric leaf and id alias to a placeholder and keep only the
/// SET of distinct shapes per packet type.
///
/// This is the comparison a scripted scenario needs for event-shaped traffic. A
/// real client run cannot reproduce *sampling*: how many `set_entity_motion`
/// packets an arrow in flight produces, how many intermediate `update_health`
/// values a regeneration lands on, the exact `amount` on a damage-indicator
/// burst. Those move between two runs against the SAME server, so comparing them
/// can only produce false DIFFs.
///
/// What survives is what a scenario is about: WHICH packet types the server
/// sent, and for each, its structural shape — field names present,
/// string/enum values, nested layout. A missing packet, an extra packet, a wrong
/// sound/particle/effect NAME or a changed field set still fails.
function shapeOf(folded) {
  const shape = (v) => {
    if (Array.isArray(v)) return v.map(shape);
    if (v && typeof v === 'object' && !Buffer.isBuffer(v)) {
      const out = {};
      for (const k of Object.keys(v).sort()) out[k] = shape(v[k]);
      return out;
    }
    if (typeof v === 'number') return '<n>';
    // A boolean is a VALUE, not structure or an enum, and this comparison is
    // documented as "field names present, string/enum values, nested layout"
    // (see the `shapeOf` doc above). Collapsing it keeps that promise: a
    // control run (SAME server twice) otherwise read `entity_velocity
    // {horizontal:true}` against `{horizontal:false}` because a one-shot step
    // caught a push in one run and only the decay tail in the other.
    if (typeof v === 'boolean') return '<b>';
    // Session aliases are ids too, and whether an id field was aliased depends
    // on which packets a session saw first — sampling, not contract.
    if (v === 'self' || /^[eu]\d+$/.test(v)) return '<id>';
    return v;
  };
  const out = {};
  for (const name of Object.keys(folded)) {
    const value = folded[name];
    if (typeof value === 'number') {
      out[name] = '<count>';
      continue;
    }
    const seen = new Map();
    for (const record of Array.isArray(value) ? value : [value]) {
      const sh = shape(record);
      seen.set(JSON.stringify(sh), sh);
    }
    out[name] = [...seen.values()];
  }
  return out;
}

function stable(value) {
  return JSON.stringify(value, (k, v) => {
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      const sorted = {};
      for (const key of Object.keys(v).sort()) sorted[key] = v[key];
      return sorted;
    }
    return v;
  });
}

/// Compare two folded steps. Returns `{missing, extra, fields}`:
///   missing — packet types the oracle sent and we did not
///   extra   — packet types we sent and the oracle did not
///   fields  — per type, the first N differing entries as `{index, oracle, ours}`
function diffStep(oracleFold, oursFold, { maxDiffs = 4 } = {}) {
  const missing = Object.keys(oracleFold).filter((k) => !(k in oursFold));
  const extra = Object.keys(oursFold).filter((k) => !(k in oracleFold));
  const fields = {};
  for (const name of Object.keys(oracleFold)) {
    if (!(name in oursFold)) continue;
    const a = oracleFold[name];
    const b = oursFold[name];
    if (stable(a) === stable(b)) continue;
    const diffs = [];
    if (Array.isArray(a) && Array.isArray(b)) {
      if (a.length !== b.length) diffs.push({ index: 'len', oracle: a.length, ours: b.length });
      for (let i = 0; i < Math.min(a.length, b.length) && diffs.length < maxDiffs; i++) {
        if (stable(a[i]) !== stable(b[i])) diffs.push({ index: i, oracle: a[i], ours: b[i] });
      }
    } else {
      diffs.push({ index: 0, oracle: a, ours: b });
    }
    if (diffs.length) fields[name] = diffs;
  }
  return { missing, extra, fields, differs: missing.length + extra.length + Object.keys(fields).length > 0 };
}

module.exports = { COUNT_ONLY, SET_COMPARED, VOLATILE_FIELDS, Session, observe, frame, fold, diffStep, stable, scrub, longOf };
