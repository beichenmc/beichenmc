#!/usr/bin/env node
'use strict';
// Worker shard for uhc_night50_bench.js: runs a small slice of real Mineflayer
// 26.3 bots (typically 10 bots/process) so 50 bots never bottleneck a single V8
// event loop on Windows.

const path = require('path');

const BOTS_DIR = path.join(__dirname, '..', 'bots');
const STACK_ROOT = path.join(BOTS_DIR, 'node263', 'node_modules');
const mineflayer = require(require.resolve('mineflayer', { paths: [STACK_ROOT] }));

const cfg = JSON.parse(process.argv[2]);
// cfg = { shardId, host, port, names: string[], staggerMs: number }

const slots = cfg.names.map((name, idx) => ({
  name,
  idx,
  bot: null,
  online: false,
  anchor: null,
  heading: ((cfg.shardId * 13 + idx * 7) % 360) * (Math.PI / 180),
  headingUntil: 0,
  lastPos: null,
  lastMoveAt: 0,
  kicks: 0,
  reconnects: 0,
  decodeErrors: 0,
  chunksLoaded: 0,
}));

let walking = false;
let stopping = false;

function clearControls(bot) {
  for (const k of ['forward', 'back', 'left', 'right', 'sprint', 'jump']) {
    try { bot.setControlState(k, false); } catch {}
  }
}

function attachBot(st) {
  if (stopping) return;
  if (st.spawnTimer) { clearTimeout(st.spawnTimer); st.spawnTimer = null; }
  const bot = mineflayer.createBot({
    host: cfg.host,
    port: cfg.port,
    username: st.name,
    version: '26.3',
    auth: 'offline',
    hideErrors: true,
    checkTimeoutInterval: 180000,
  });
  // Match uhc_load.js: 26.x mineflayer stack defines no play `settings` packet
  // (0-byte frame), ONLY drop it in `play` state — keep `configuration` state
  // `settings` intact so the server receives our real viewDistance (10 -> server 8)!
  const origWrite = bot._client.write.bind(bot._client);
  bot._client.write = (name, params) =>
    name === 'settings' && bot._client.state === 'play' ? undefined : origWrite(name, params);

  st.bot = bot;

  // Retry cleanly if a bot stalls before emitting 'spawn'.
  st.spawnTimer = setTimeout(() => {
    if (!st.online && !stopping && st.bot === bot) {
      process.send && process.send({ type: 'log', text: `[shard ${cfg.shardId}] ${st.name} spawn timeout; reconnecting` });
      try { bot.end('spawn_timeout'); } catch {}
    }
  }, 20000);

  bot.on('chunkColumnLoad', () => {
    st.chunksLoaded += 1;
  });

  bot.once('spawn', () => {
    if (st.spawnTimer) { clearTimeout(st.spawnTimer); st.spawnTimer = null; }
    st.online = true;
    st.lastMoveAt = Date.now();
  });

  bot.on('forcedMove', () => {
    if (bot.entity && bot.entity.position) {
      st.anchor = bot.entity.position.clone();
      st.lastPos = bot.entity.position.clone();
      st.lastMoveAt = Date.now();
    }
  });

  bot.on('kicked', (reason) => {
    st.kicks += 1;
    st.online = false;
    const txt = typeof reason === 'string' ? reason : JSON.stringify(reason);
    process.send && process.send({ type: 'log', text: `[shard ${cfg.shardId}] ${st.name} kicked: ${txt.slice(0, 180)}` });
  });

  bot.on('error', (err) => {
    const msg = String((err && err.message) || err);
    if (/partialread|parse error|deserial/i.test(msg)) {
      st.decodeErrors += 1;
    }
  });

  bot.on('end', () => {
    st.online = false;
    if (stopping) return;
    st.reconnects += 1;
    setTimeout(() => attachBot(st), 3000 + Math.floor(Math.random() * 2000));
  });
}

// Stagger connections inside this shard (with cross-shard initial offset).
const initialDelay = cfg.initialDelayMs || 0;
slots.forEach((st, i) => {
  setTimeout(() => attachBot(st), initialDelay + i * cfg.staggerMs);
});

// Gentle deterministic patrol around each bot's scattered landing anchor so
// bots stay spread across the 5000x5000 world while keeping movement packets,
// chunk streaming, and mob A* repathing active.
const patrolTimer = setInterval(() => {
  if (!walking || stopping) return;
  const now = Date.now();
  for (const st of slots) {
    const bot = st.bot;
    if (!st.online || !bot || !bot.entity) continue;
    const pos = bot.entity.position;
    if (!st.anchor) st.anchor = pos.clone();

    const dx = pos.x - st.anchor.x;
    const dz = pos.z - st.anchor.z;
    const dist = Math.hypot(dx, dz);

    if (dist > 24) {
      // Turn back toward our scattered anchor.
      st.heading = Math.atan2(-(st.anchor.x - pos.x), -(st.anchor.z - pos.z));
      st.headingUntil = now + 4000;
    } else if (now >= st.headingUntil) {
      // Deterministic pseudo-random turn using bot index + time bucket.
      st.heading = (st.heading + 1.1 + ((st.idx * 0.37) % 1.4)) % (Math.PI * 2);
      st.headingUntil = now + 3500 + (st.idx % 5) * 400;
    }

    try {
      bot.look(st.heading, 0, true);
      bot.setControlState('forward', true);
      bot.setControlState('sprint', false);
      if (!st.lastPos || pos.distanceTo(st.lastPos) > 0.4) {
        st.lastPos = pos.clone();
        st.lastMoveAt = now;
        bot.setControlState('jump', !!bot.entity.isInWater);
      } else if (now - st.lastMoveAt > 1200) {
        bot.setControlState('jump', true);
        if (now - st.lastMoveAt > 3000) {
          st.heading = (st.heading + Math.PI * 0.75) % (Math.PI * 2);
          st.headingUntil = now + 3000;
          st.lastMoveAt = now;
        }
      }
    } catch {}
  }
}, 250);

process.on('message', (msg) => {
  if (!msg || typeof msg !== 'object') return;
  if (msg.type === 'walk') {
    walking = !!msg.enabled;
    if (walking) {
      for (const st of slots) {
        if (st.bot && st.bot.entity) {
          st.anchor = st.bot.entity.position.clone();
          st.lastPos = st.bot.entity.position.clone();
          st.lastMoveAt = Date.now();
        }
      }
    } else {
      for (const st of slots) {
        if (st.bot) clearControls(st.bot);
      }
    }
  } else if (msg.type === 'status') {
    let online = 0, kicks = 0, reconnects = 0, decodeErrors = 0, chunksLoaded = 0;
    for (const st of slots) {
      if (st.online) online++;
      kicks += st.kicks;
      reconnects += st.reconnects;
      decodeErrors += st.decodeErrors;
      chunksLoaded += st.chunksLoaded;
    }
    process.send && process.send({
      type: 'status',
      reqId: msg.reqId,
      shardId: cfg.shardId,
      online,
      total: slots.length,
      kicks,
      reconnects,
      decodeErrors,
      chunksLoaded,
    });
  } else if (msg.type === 'stop') {
    stopping = true;
    walking = false;
    clearInterval(patrolTimer);
    for (const st of slots) {
      if (st.bot) {
        clearControls(st.bot);
        try { st.bot.quit(); } catch {}
      }
    }
    setTimeout(() => process.exit(0), 500);
  }
});
