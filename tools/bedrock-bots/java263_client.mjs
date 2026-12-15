// Zero-dependency Node.js Minecraft Java Edition 26.4 (protocol 778) TCP client.
//
// Uses only built-in `node:net`, `node:zlib`, `node:crypto`, and `node:events`.
// Implements Handshake (778) -> Login (26.4 SetupCompression/ApplyOptions/LoginFinished
// deferred zlib compression) -> Configuration (SelectKnownPacks, KeepAlive,
// FinishConfiguration) -> Play (Login, KeepAlive, ChunkBatch, PlayerPosition/
// AcceptTeleportation, MovePlayerPos, ClientTickEnd, Chat, Attack, and decoding
// PlayerInfoUpdate, AddEntity, BlockUpdate, SystemChat/PlayerChat).

import net from 'node:net';
import zlib from 'node:zlib';
import crypto from 'node:crypto';
import { EventEmitter } from 'node:events';

export const JAVA_PROTOCOL_778 = 778;
export const JAVA_PROTOCOL_777 = JAVA_PROTOCOL_778;

const CFG_CB = {
  DISCONNECT: 2,
  FINISH_CONFIGURATION: 3,
  KEEP_ALIVE: 4,
  SELECT_KNOWN_PACKS: 15,
};
const CFG_SB = {
  CLIENT_INFORMATION: 0,
  FINISH_CONFIGURATION: 3,
  KEEP_ALIVE: 4,
  SELECT_KNOWN_PACKS: 7,
};
const LOGIN_CB = {
  DISCONNECT: 0,
  KEY: 1,
  LOGIN_FINISHED: 2,
  SETUP_COMPRESSION: 3,
  APPLY_OPTIONS: 6,
};
const LOGIN_SB = {
  HELLO: 0,
  LOGIN_ACKNOWLEDGED: 3,
  OPTIONS_APPLIED: 5,
};
const FLAG_COMPRESSION = 2;
const PLAY_CB = {
  ADD_ENTITY: 1,
  ADD_ENTITY_MOTION: 2,
  BLOCK_CHANGED_ACK: 5,
  BLOCK_UPDATE: 9,
  CHUNK_BATCH_FINISHED: 12,
  DAMAGE_EVENT: 26,
  DISCONNECT: 33,
  DISGUISED_CHAT: 34,
  ENTITY_POSITION_SYNC: 36,
  HURT_ANIMATION: 44,
  KEEP_ALIVE: 46,
  LOGIN: 51,
  MOVE_ENTITY_POS: 55,
  MOVE_ENTITY_POS_ROT: 56,
  REMOVE_ENTITIES: 79,
  PLAYER_CHAT: 67,
  PLAYER_INFO_UPDATE: 72,
  PLAYER_POSITION: 74,
  SECTION_BLOCKS_UPDATE: 87,
  SET_EQUIPMENT: 105,
  SET_HEALTH: 107,
  SWING_ANIMATION: 124,
  SYSTEM_CHAT: 125,
};
const PLAY_SB = {
  ACCEPT_TELEPORTATION: 0,
  ATTACK: 1,
  CHAT: 9,
  CHUNK_BATCH_RECEIVED: 11,
  CLIENT_TICK_END: 13,
  KEEP_ALIVE: 28,
  MOVE_PLAYER_POS: 30,
  MOVE_PLAYER_ROT: 32,
  PLAYER_ACTION: 41,
  PLAYER_LOADED: 44,
  SET_CARRIED_ITEM: 54,
  USE_ITEM_ON: 66,
  USE_ITEM: 67,
};

export function encodeVarInt(val) {
  let v = val >>> 0;
  const out = [];
  while (true) {
    if ((v & ~0x7f) === 0) {
      out.push(v);
      return Buffer.from(out);
    }
    out.push((v & 0x7f) | 0x80);
    v >>>= 7;
  }
}

export function decodeVarInt(buf, offset = 0) {
  let num = 0;
  let shift = 0;
  while (offset < buf.length) {
    const b = buf[offset++];
    num |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) {
      return { value: num | 0, nextOffset: offset };
    }
    shift += 7;
    if (shift > 35) throw new Error('VarInt too big');
  }
  return null;
}

export function encodeString(str) {
  const bytes = Buffer.from(str, 'utf8');
  return Buffer.concat([encodeVarInt(bytes.length), bytes]);
}

export function decodeString(buf, offset = 0) {
  const len = decodeVarInt(buf, offset);
  if (!len) return null;
  const end = len.nextOffset + len.value;
  if (end > buf.length) return null;
  return { value: buf.toString('utf8', len.nextOffset, end), nextOffset: end };
}

export function offlineUuidBytes(username) {
  const hash = crypto.createHash('md5').update(`OfflinePlayer:${username}`).digest();
  hash[6] = (hash[6] & 0x0f) | 0x30;
  hash[8] = (hash[8] & 0x3f) | 0x80;
  return hash;
}

function formatUuid(buf, offset = 0) {
  const h = buf.subarray(offset, offset + 16).toString('hex');
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20, 32)}`;
}

export function encodeBlockPos(x, y, z) {
  const bx = BigInt(x) & 0x3ffffffn;
  const bz = BigInt(z) & 0x3ffffffn;
  const by = BigInt(y) & 0xfffn;
  const packed = (bx << 38n) | (bz << 12n) | by;
  const buf = Buffer.alloc(8);
  buf.writeBigUInt64BE(packed, 0);
  return buf;
}

export function decodeBlockPos(buf, offset = 0) {
  const p = buf.readBigUInt64BE(offset);
  const x = Number(BigInt.asIntN(26, p >> 38n));
  const y = Number(BigInt.asIntN(12, p));
  const z = Number(BigInt.asIntN(26, p >> 12n));
  return { x, y, z };
}

// VecDeltaCodec.decode against the known base (mirrors the Rust testkit
// client): a zero axis keeps the base exactly; a non-zero axis steps from
// the base's 1/4096 quantization.
function applyVecDelta(ent, xa, ya, za) {
  const axes = ['x', 'y', 'z'];
  const deltas = [xa, ya, za];
  for (let i = 0; i < 3; i++) {
    if (deltas[i] !== 0) {
      ent[axes[i]] = (Math.round(ent[axes[i]] * 4096.0) + deltas[i]) / 4096.0;
    }
  }
}

export class Java263Client extends EventEmitter {
  constructor({ host = '127.0.0.1', port = 25565, username = 'DualJava' } = {}) {
    super();
    this.host = host;
    this.port = port;
    this.username = username;
    this.uuid = offlineUuidBytes(username);
    this.state = 'handshake';
    this.compressionThreshold = -1;
    this.pendingCompressionThreshold = -1;
    this.recvBuf = Buffer.alloc(0);
    this.socket = null;
    this.spawned = false;
    this.gotPosition = false;
    this.entityId = -1;
    this.pos = { x: 0.5, y: 64.0, z: 0.5 };
    this.yaw = 0.0;
    this.pitch = 0.0;
    this.players = new Map(); // uuid -> name
    this.entities = new Map(); // eid -> { uuid, entityType, x, y, z }
    this.blockUpdates = 0;
    this.blockUpdateList = [];
    this.chatMessages = [];
    this.hurtEvents = [];
    this.equipmentUpdates = [];
    this.health = 20.0;
    this.actionSeq = 1;
    this.ackedActionSeq = -1;
    this.errors = [];
    this.closed = false;
  }

  connect(timeoutMs = 12_000) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.close();
        reject(new Error(`Java263Client ${this.username} timed out reaching Play state (state=${this.state})`));
      }, timeoutMs);

      const sock = net.createConnection({ host: this.host, port: this.port });
      this.socket = sock;

      sock.on('connect', () => {
        // 1. Handshake (id 0): protocol 778 (26.4), host, port, intent=2 (Login)
        const portBuf = Buffer.alloc(2);
        portBuf.writeUInt16BE(this.port, 0);
        this.sendPacket(0, Buffer.concat([
          encodeVarInt(JAVA_PROTOCOL_778),
          encodeString(this.host),
          portBuf,
          encodeVarInt(2),
        ]));
        this.state = 'login';

        // 2. Login Hello (id 0): username + offline UUID
        this.sendPacket(LOGIN_SB.HELLO, Buffer.concat([
          encodeString(this.username),
          this.uuid,
        ]));
      });

      sock.on('data', (chunk) => {
        this.recvBuf = Buffer.concat([this.recvBuf, chunk]);
        try {
          this.drainFrames();
        } catch (err) {
          this.errors.push(String(err.message || err));
        }
      });

      sock.on('error', (err) => {
        this.errors.push(String(err.message || err));
        if (!this.spawned) {
          clearTimeout(timer);
          reject(err);
        }
      });

      sock.on('close', () => {
        this.closed = true;
        this.emit('close');
      });

      this.once('spawn', () => {
        clearTimeout(timer);
        resolve(this);
      });
    });
  }

  sendPacket(id, body = Buffer.alloc(0)) {
    if (!this.socket || this.closed) return;
    const inner = Buffer.concat([encodeVarInt(id), body]);
    let frame;
    if (this.compressionThreshold >= 0) {
      if (inner.length >= this.compressionThreshold) {
        const compressed = zlib.deflateSync(inner);
        frame = Buffer.concat([encodeVarInt(inner.length), compressed]);
      } else {
        frame = Buffer.concat([encodeVarInt(0), inner]);
      }
    } else {
      frame = inner;
    }
    const packet = Buffer.concat([encodeVarInt(frame.length), frame]);
    this.socket.write(packet);
  }

  drainFrames() {
    while (this.recvBuf.length > 0) {
      const lenDec = decodeVarInt(this.recvBuf, 0);
      if (!lenDec) break;
      const frameEnd = lenDec.nextOffset + lenDec.value;
      if (frameEnd > this.recvBuf.length) break;
      const rawFrame = this.recvBuf.subarray(lenDec.nextOffset, frameEnd);
      this.recvBuf = this.recvBuf.subarray(frameEnd);

      let payload = rawFrame;
      if (this.compressionThreshold >= 0) {
        const dlen = decodeVarInt(rawFrame, 0);
        if (!dlen) continue;
        const rest = rawFrame.subarray(dlen.nextOffset);
        payload = dlen.value === 0 ? rest : zlib.inflateSync(rest);
      }

      const idDec = decodeVarInt(payload, 0);
      if (!idDec) continue;
      const body = payload.subarray(idDec.nextOffset);
      this.handlePacket(idDec.value, body);
    }
  }

  handlePacket(id, body) {
    if (this.state === 'login') {
      if (id === LOGIN_CB.SETUP_COMPRESSION) {
        const t = decodeVarInt(body, 0);
        if (t) this.pendingCompressionThreshold = t.value;
      } else if (id === LOGIN_CB.APPLY_OPTIONS) {
        const options = body.length > 0 ? body[0] : 0;
        this.sendPacket(LOGIN_SB.OPTIONS_APPLIED);
        if ((options & FLAG_COMPRESSION) !== 0 && this.pendingCompressionThreshold >= 0) {
          this.compressionThreshold = this.pendingCompressionThreshold;
          this.pendingCompressionThreshold = -1;
        }
      } else if (id === LOGIN_CB.LOGIN_FINISHED) {
        const finOptions = body.length > 0 ? body[body.length - 1] : 0;
        this.sendPacket(LOGIN_SB.LOGIN_ACKNOWLEDGED);
        if ((finOptions & FLAG_COMPRESSION) !== 0 && this.pendingCompressionThreshold >= 0) {
          this.compressionThreshold = this.pendingCompressionThreshold;
          this.pendingCompressionThreshold = -1;
        }
        this.state = 'configuration';
        // Send ClientInformation (locale, viewDist, chatMode, chatColors, skinParts, mainHand, textFilter, allowListing, particleStatus)
        this.sendPacket(CFG_SB.CLIENT_INFORMATION, Buffer.concat([
          encodeString('en_US'),
          Buffer.from([6, 0, 1, 0x7f, 1, 0, 1, 0]),
        ]));
      } else if (id === LOGIN_CB.DISCONNECT) {
        const reason = decodeString(body, 0);
        this.errors.push(`login disconnect: ${reason ? reason.value : 'unknown'}`);
      }
      return;
    }

    if (this.state === 'configuration') {
      if (id === CFG_CB.KEEP_ALIVE) {
        this.sendPacket(CFG_SB.KEEP_ALIVE, body);
      } else if (id === CFG_CB.SELECT_KNOWN_PACKS) {
        // Reply with empty known packs list (VarInt 0)
        this.sendPacket(CFG_SB.SELECT_KNOWN_PACKS, encodeVarInt(0));
      } else if (id === CFG_CB.FINISH_CONFIGURATION) {
        this.sendPacket(CFG_SB.FINISH_CONFIGURATION);
        this.state = 'play';
      } else if (id === CFG_CB.DISCONNECT) {
        this.errors.push('config disconnect');
      }
      return;
    }

    // Play state
    if (id === PLAY_CB.KEEP_ALIVE) {
      this.sendPacket(PLAY_SB.KEEP_ALIVE, body);
    } else if (id === PLAY_CB.CHUNK_BATCH_FINISHED) {
      const f = Buffer.alloc(4);
      f.writeFloatBE(20.0, 0);
      this.sendPacket(PLAY_SB.CHUNK_BATCH_RECEIVED, f);
    } else if (id === PLAY_CB.LOGIN) {
      if (body.length >= 4) {
        this.entityId = body.readInt32BE(0);
      }
      if (!this.spawned) {
        this.spawned = true;
        this.emit('spawn');
      }
    } else if (id === PLAY_CB.PLAYER_POSITION) {
      const tp = decodeVarInt(body, 0);
      if (tp) {
        const o = tp.nextOffset;
        if (o + 56 <= body.length) {
          this.pos.x = body.readDoubleBE(o);
          this.pos.y = body.readDoubleBE(o + 8);
          this.pos.z = body.readDoubleBE(o + 16);
          // o+24..o+48 is delta (dx, dy, dz)
          this.yaw = body.readFloatBE(o + 48);
          this.pitch = body.readFloatBE(o + 52);
        } else if (o + 24 <= body.length) {
          this.pos.x = body.readDoubleBE(o);
          this.pos.y = body.readDoubleBE(o + 8);
          this.pos.z = body.readDoubleBE(o + 16);
        }
        // Protocol 777 AcceptTeleportation: VarInt id + f64 x + f64 y + f64 z + f32 y_rot + f32 x_rot
        const ackTail = Buffer.alloc(32);
        ackTail.writeDoubleBE(this.pos.x, 0);
        ackTail.writeDoubleBE(this.pos.y, 8);
        ackTail.writeDoubleBE(this.pos.z, 16);
        ackTail.writeFloatBE(this.yaw, 24);
        ackTail.writeFloatBE(this.pitch, 28);
        this.sendPacket(PLAY_SB.ACCEPT_TELEPORTATION, Buffer.concat([encodeVarInt(tp.value), ackTail]));
        if (!this.gotPosition) {
          this.gotPosition = true;
          this.sendPacket(PLAY_SB.PLAYER_LOADED);
          this.emit('position', this.pos);
        }
      }
    } else if (id === PLAY_CB.PLAYER_INFO_UPDATE) {
      this.parsePlayerInfoUpdate(body);
    } else if (id === PLAY_CB.ADD_ENTITY) {
      this.parseAddEntity(body);
    } else if (id === PLAY_CB.BLOCK_CHANGED_ACK) {
      const seq = decodeVarInt(body, 0);
      if (!seq || seq.nextOffset !== body.length) throw new Error('invalid block action acknowledgement');
      this.ackedActionSeq = seq.value;
    } else if (id === PLAY_CB.BLOCK_UPDATE) {
      this.blockUpdates++;
      if (body.length >= 9) {
        const bpos = decodeBlockPos(body, 0);
        const st = decodeVarInt(body, 8);
        this.blockUpdateList.push({ x: bpos.x, y: bpos.y, z: bpos.z, state: st ? st.value : -1 });
      }
    } else if (id === PLAY_CB.SECTION_BLOCKS_UPDATE) {
      this.blockUpdates++;
      // Multiple edits in a section arrive together, not as BLOCK_UPDATEs.
      const section = body.readBigUInt64BE(0);
      const x = Number(BigInt.asIntN(22, section >> 42n)) * 16;
      const z = Number(BigInt.asIntN(22, section >> 20n)) * 16;
      const y = Number(BigInt.asIntN(20, section)) * 16;
      const count = decodeVarInt(body, 8);
      if (!count || count.value < 0 || count.value > 4096) throw new Error('invalid section update count');
      let offset = count.nextOffset;
      for (let i = 0; i < count.value; i++) {
        // The wire VarLong holds a u16 block-state id and 12 local bits.
        const entry = decodeVarInt(body, offset);
        if (!entry || entry.value < 0) throw new Error('invalid section block update');
        offset = entry.nextOffset;
        const packed = entry.value;
        this.blockUpdateList.push({
          x: x + ((packed >>> 8) & 15), y: y + (packed & 15),
          z: z + ((packed >>> 4) & 15), state: packed >>> 12,
        });
      }
    } else if (id === PLAY_CB.HURT_ANIMATION || id === PLAY_CB.DAMAGE_EVENT) {
      const eid = decodeVarInt(body, 0);
      if (eid) {
        this.hurtEvents.push({ packetId: id, entityId: eid.value, ts: Date.now() });
      }
    } else if (id === PLAY_CB.SET_HEALTH) {
      if (body.length >= 4) {
        this.health = body.readFloatBE(0);
      }
    } else if (id === PLAY_CB.SET_EQUIPMENT) {
      const eid = decodeVarInt(body, 0);
      if (eid) {
        this.equipmentUpdates.push({ entityId: eid.value, ts: Date.now() });
      }
    } else if (id === PLAY_CB.MOVE_ENTITY_POS || id === PLAY_CB.MOVE_ENTITY_POS_ROT) {
      // 26.4 ClientboundMoveEntityPacket: VarInt id | VarInt properties
      // (onGround | stepCount<<1) | VecDelta. Linear VecDelta is 3x i16;
      // stepped is bool startImmediately + per-step (VarInt ticks, 3x i16),
      // each step relative to the previous position (VecDeltaCodec base).
      const eid = decodeVarInt(body, 0);
      const props = eid ? decodeVarInt(body, eid.nextOffset) : null;
      if (eid && props) {
        const ent = this.entities.get(eid.value);
        if (ent) {
          const stepCount = props.value >>> 1;
          let off = props.nextOffset;
          const deltas = [];
          let ok = true;
          if (stepCount === 0) {
            if (off + 6 > body.length) ok = false;
            else deltas.push([body.readInt16BE(off), body.readInt16BE(off + 2), body.readInt16BE(off + 4)]);
          } else {
            if (off >= body.length) ok = false;
            else {
              off += 1; // startImmediately bool
              for (let i = 0; i < stepCount && ok; i++) {
                const ticks = decodeVarInt(body, off);
                if (!ticks || ticks.nextOffset + 6 > body.length) ok = false;
                else {
                  off = ticks.nextOffset;
                  deltas.push([body.readInt16BE(off), body.readInt16BE(off + 2), body.readInt16BE(off + 4)]);
                  off += 6;
                }
              }
            }
          }
          if (ok) {
            for (const [xa, ya, za] of deltas) {
              applyVecDelta(ent, xa, ya, za);
            }
          }
        }
      }
    } else if (id === PLAY_CB.ENTITY_POSITION_SYNC) {
      // 26.4: VarInt id | PositionPath | f32 yRot | f32 xRot | f32 yHeadRot | bool.
      // PositionPath: VarInt type (0 linear: Vec3 end | 1 stepped: VarInt count,
      // steps of Vec3+VarInt tickOffset, trailing bool startImmediately).
      const eid = decodeVarInt(body, 0);
      const ent = eid ? this.entities.get(eid.value) : null;
      const type = eid ? decodeVarInt(body, eid.nextOffset) : null;
      if (ent && type) {
        let off = type.nextOffset;
        if (type.value === 1) {
          const count = decodeVarInt(body, off);
          if (count && count.value > 0) {
            off = count.nextOffset;
            let end = null;
            let ok = true;
            for (let i = 0; i < count.value && ok; i++) {
              if (off + 24 > body.length) { ok = false; break; }
              end = { x: body.readDoubleBE(off), y: body.readDoubleBE(off + 8), z: body.readDoubleBE(off + 16) };
              off += 24;
              const tickOffset = decodeVarInt(body, off);
              if (!tickOffset) ok = false;
              else off = tickOffset.nextOffset;
            }
            if (ok && end) { ent.x = end.x; ent.y = end.y; ent.z = end.z; }
          }
        } else if (off + 24 <= body.length) {
          ent.x = body.readDoubleBE(off);
          ent.y = body.readDoubleBE(off + 8);
          ent.z = body.readDoubleBE(off + 16);
        }
      }
    } else if (id === PLAY_CB.REMOVE_ENTITIES) {
      const count = decodeVarInt(body, 0);
      if (count) {
        let off = count.nextOffset;
        for (let i = 0; i < count.value; i++) {
          const rid = decodeVarInt(body, off);
          if (!rid) break;
          this.entities.delete(rid.value);
          off = rid.nextOffset;
        }
      }
    } else if (id === PLAY_CB.SYSTEM_CHAT || id === PLAY_CB.PLAYER_CHAT || id === PLAY_CB.DISGUISED_CHAT) {
      const text = body.toString('utf8').replace(/[^\x20-\x7e]+/g, ' ').trim();
      if (text) this.chatMessages.push(text.slice(0, 200));
    } else if (id === PLAY_CB.DISCONNECT) {
      const reason = body.toString('utf8').replace(/[^\x20-\x7e]+/g, ' ').trim();
      this.errors.push(`play disconnect: ${reason || 'empty'}`);
    }
  }

  parsePlayerInfoUpdate(body) {
    if (body.length < 2) return;
    const actions = body[0];
    if ((actions & 0x01) === 0) return; // ADD_PLAYER bit
    const count = decodeVarInt(body, 1);
    if (!count) return;
    let off = count.nextOffset;
    for (let i = 0; i < count.value && off + 16 <= body.length; i++) {
      const uuid = formatUuid(body, off);
      off += 16;
      const name = decodeString(body, off);
      if (!name) break;
      off = name.nextOffset;
      this.players.set(uuid, name.value);
      // Skip remaining properties for subsequent entries (best-effort)
      const props = decodeVarInt(body, off);
      if (!props) break;
      off = props.nextOffset;
      for (let p = 0; p < props.value; p++) {
        const k = decodeString(body, off);
        if (!k) return;
        const v = decodeString(body, k.nextOffset);
        if (!v) return;
        off = v.nextOffset;
        if (off >= body.length) return;
        const hasSig = body[off++] !== 0;
        if (hasSig) {
          const sig = decodeString(body, off);
          if (!sig) return;
          off = sig.nextOffset;
        }
      }
      // If more action bits were set beyond ADD_PLAYER, stop safely after recording name.
      if (actions !== 0x01) break;
    }
  }

  parseAddEntity(body) {
    const eid = decodeVarInt(body, 0);
    if (!eid || eid.nextOffset + 16 > body.length) return;
    const uuid = formatUuid(body, eid.nextOffset);
    const etype = decodeVarInt(body, eid.nextOffset + 16);
    if (!etype || etype.nextOffset + 24 > body.length) return;
    const o = etype.nextOffset;
    this.entities.set(eid.value, {
      uuid,
      entityType: etype.value,
      x: body.readDoubleBE(o),
      y: body.readDoubleBE(o + 8),
      z: body.readDoubleBE(o + 16),
    });
  }

  rotate(yaw, pitch, onGround = true) {
    // Both flags share one byte. Vanilla rejects even a single extra byte.
    const body = Buffer.alloc(9);
    body.writeFloatBE(yaw, 0);
    body.writeFloatBE(pitch, 4);
    body[8] = onGround ? 1 : 0;
    this.sendPacket(PLAY_SB.MOVE_PLAYER_ROT, body);
    this.yaw = yaw;
    this.pitch = pitch;
  }

  move(dx, dy, dz, onGround = true) {
    this.pos.x += dx;
    this.pos.y += dy;
    this.pos.z += dz;
    const b = Buffer.alloc(25);
    b.writeDoubleBE(this.pos.x, 0);
    b.writeDoubleBE(this.pos.y, 8);
    b.writeDoubleBE(this.pos.z, 16);
    b.writeUInt8(onGround ? 1 : 0, 24);
    this.sendPacket(PLAY_SB.MOVE_PLAYER_POS, b);
    this.sendPacket(PLAY_SB.CLIENT_TICK_END);
  }

  chat(message) {
    const ts = Buffer.alloc(8);
    ts.writeBigInt64BE(BigInt(Date.now()), 0);
    const salt = Buffer.alloc(8);
    const tail = Buffer.from([0, 0, 0, 0, 0, 0]); // hasSig=false, offset=0, bitset(3B)=0, checksum=0
    this.sendPacket(PLAY_SB.CHAT, Buffer.concat([
      encodeString(message),
      ts,
      salt,
      tail,
    ]));
  }

  attack(entityId) {
    this.sendPacket(PLAY_SB.ATTACK, encodeVarInt(entityId));
  }

  useItem(hand = 0) {
    const rotation = Buffer.allocUnsafe(8);
    rotation.writeFloatBE(this.yaw, 0);
    rotation.writeFloatBE(this.pitch, 4);
    this.sendPacket(PLAY_SB.USE_ITEM, Buffer.concat([
      encodeVarInt(hand), encodeVarInt(this.actionSeq++), rotation,
    ]));
  }

  placeBlock(x, y, z, face = 1, hand = 0) {
    const seq = this.actionSeq++;
    const cursor = Buffer.alloc(12);
    cursor.writeFloatBE(0.5, 0);
    cursor.writeFloatBE(1.0, 4);
    cursor.writeFloatBE(0.5, 8);
    this.sendPacket(
      PLAY_SB.USE_ITEM_ON,
      Buffer.concat([
        encodeVarInt(hand),
        encodeBlockPos(x, y, z),
        encodeVarInt(face),
        cursor,
        Buffer.from([0, 0]), // inside=false, world_border_hit=false
        encodeVarInt(seq),
      ]),
    );
  }

  breakBlock(x, y, z, face = 1) {
    const posBuf = encodeBlockPos(x, y, z);
    const seq1 = this.actionSeq++;
    this.sendPacket(
      PLAY_SB.PLAYER_ACTION,
      Buffer.concat([encodeVarInt(0), posBuf, Buffer.from([face & 0xff]), encodeVarInt(seq1)]),
    );
    const seq2 = this.actionSeq++;
    this.sendPacket(
      PLAY_SB.PLAYER_ACTION,
      Buffer.concat([encodeVarInt(3), posBuf, Buffer.from([face & 0xff]), encodeVarInt(seq2)]),
    );
  }

  snapshotPlayers() {
    const out = [];
    for (const [uuid, name] of this.players.entries()) {
      let entityId = null;
      let x = 0;
      let y = 0;
      let z = 0;
      for (const [eid, ent] of this.entities.entries()) {
        if (ent.uuid === uuid) {
          entityId = eid;
          x = ent.x;
          y = ent.y;
          z = ent.z;
          break;
        }
      }
      out.push({ uuid, name, entityId, x, y, z });
    }
    return out;
  }

  findPlayerBySubstring(sub) {
    const needle = sub.toLowerCase();
    for (const [uuid, name] of this.players.entries()) {
      if (name.toLowerCase().includes(needle)) {
        let entityId = null;
        for (const [eid, ent] of this.entities.entries()) {
          if (ent.uuid === uuid) {
            entityId = eid;
            break;
          }
        }
        return { uuid, name, entityId };
      }
    }
    return null;
  }

  close() {
    if (!this.closed) {
      this.closed = true;
      if (this.socket) {
        try { this.socket.destroy(); } catch (_) {}
      }
    }
  }
}

export async function connectJava263Bot(opts) {
  const client = new Java263Client(opts);
  await client.connect(opts?.timeoutMs || 12_000);
  return client;
}
