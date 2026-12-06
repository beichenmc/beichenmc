#!/usr/bin/env node
'use strict';
// Sharded Mineflayer 26.3 bot worker for purpur_v020_shootout.js.
// Supports scenarios: "walk" (±30m random walk), "pvp-swarm" (move + melee attack nearest
// sibling every 600ms), and "night-patrol" (gentle patrol around scattered anchor).

const path = require('path');

const BOTS_DIR = path.join(__dirname, '..', 'bots');
const STACK_ROOT = path.join(BOTS_DIR, 'node263', 'node_modules');
const mineflayer = require(require.resolve('mineflayer', { paths: [STACK_ROOT] }));

const cfg = JSON.parse(process.argv[2]);
// cfg = { shardId, host, port, names, initialDelayMs, staggerMs, mode }

const slots = cfg.names.map((name, idx) => ({
  name,
  idx,
  bot: null,
  online: false,
  anchor: null,
  target: null,
  targetUntil: 0,
  heading: ((cfg.shardId * 13 + idx * 7) % 360) * (Math.PI / 180),
  headingUntil: 0,
  kicks: 0,
  reconnects: 0,
  decodeErrors: 0,
  chunksLoaded: 0,
  spawnMs: null,
}));

let activeMode = null; // null | 'walk' | 'pvp-swarm' | 'night-patrol'
let stopping = false;

function clearControls(bot) {
  for (const k of ['forward', 'back', 'left', 'right', 'sprint', 'jump']) {
    try { bot.setControlState(k, false); } catch {}
  }
}

function faceTowards(bot, tx, ty, tz) {
  const p = bot.entity.position;
  const dx = tx - p.x;
  const dz = tz - p.z;
  const yaw = Math.atan2(-dx, -dz);
  const dist = Math.hypot(dx, dz);
  const pitch = Math.atan2(-(ty - (p.y + 1.62)), Math.max(dist, 0.01));
  bot.look(yaw, pitch, true);
}

function attachBot(st) {
  if (stopping) return;
  if (st.spawnTimer) { clearTimeout(st.spawnTimer); st.spawnTimer = null; }
  const t0 = Date.now();
  const bot = mineflayer.createBot({
    host: cfg.host,
    port: cfg.port,
    username: st.name,
    version: '26.3',
    auth: 'offline',
    hideErrors: true,
    checkTimeoutInterval: 180000,
  });

  // Drop empty 26.x play-state `settings` packets while keeping config-state settings intact.
  const origWrite = bot._client.write.bind(bot._client);
  bot._client.write = (name, params) =>
    name === 'settings' && bot._client.state === 'play' ? undefined : origWrite(name, params);

  st.bot = bot;

  st.spawnTimer = setTimeout(() => {
    if (!st.online && !stopping && st.bot === bot) {
      try { bot.end('spawn_timeout'); } catch {}
    }
  }, 25000);

  bot.on('chunkColumnLoad', () => { st.chunksLoaded += 1; });

  bot.once('spawn', () => {
    if (st.spawnTimer) { clearTimeout(st.spawnTimer); st.spawnTimer = null; }
    st.online = true;
    if (st.spawnMs === null) st.spawnMs = Date.now() - t0;
    if (bot.entity && bot.entity.position) {
      st.anchor = bot.entity.position.clone();
    }
  });

  bot.on('forcedMove', () => {
    if (bot.entity && bot.entity.position) {
      st.anchor = bot.entity.position.clone();
    }
  });

  bot.on('kicked', (reason) => {
    st.kicks += 1;
    st.online = false;
    const txt = typeof reason === 'string' ? reason : JSON.stringify(reason);
    process.send && process.send({ type: 'log', text: `[shard ${cfg.shardId}] ${st.name} kicked: ${txt.slice(0, 160)}` });
  });

  bot.on('error', (err) => {
    const msg = String((err && err.message) || err);
    if (/partialread|parse error|deserial/i.test(msg)) st.decodeErrors += 1;
  });

  bot.on('end', () => {
    st.online = false;
    if (stopping) return;
    st.reconnects += 1;
    setTimeout(() => attachBot(st), 3000 + Math.floor(Math.random() * 2000));
  });
}

const initialDelay = cfg.initialDelayMs || 0;
slots.forEach((st, i) => {
  setTimeout(() => attachBot(st), initialDelay + i * cfg.staggerMs);
});

// Movement / combat loop
const loopTimer = setInterval(() => {
  if (!activeMode || stopping) return;
  const now = Date.now();

  for (const st of slots) {
    const bot = st.bot;
    if (!st.online || !bot || !bot.entity || !bot.entity.position) continue;
    const pos = bot.entity.position;
    if (!st.anchor) st.anchor = pos.clone();

    try {
      if (activeMode === 'walk') {
        if (!st.target || now > st.targetUntil || Math.hypot(pos.x - st.target.x, pos.z - st.target.z) < 2.0) {
          st.target = {
            x: st.anchor.x + (Math.random() * 2 - 1) * 30,
            z: st.anchor.z + (Math.random() * 2 - 1) * 30,
          };
          st.targetUntil = now + 4000;
        }
        faceTowards(bot, st.target.x, pos.y, st.target.z);
        bot.setControlState('forward', true);
        bot.setControlState('jump', Math.random() < 0.12);
      } else if (activeMode === 'pvp-swarm') {
        // Find nearest other player entity and walk toward + attack every tick slice (~600ms)
        let nearest = null;
        let bestDist = Infinity;
        for (const ent of Object.values(bot.entities)) {
          if (!ent || ent === bot.entity || ent.type !== 'player' || !ent.position) continue;
          const d = ent.position.distanceTo(pos);
          if (d < bestDist) { bestDist = d; nearest = ent; }
        }
        if (nearest) {
          faceTowards(bot, nearest.position.x, nearest.position.y + 1.2, nearest.position.z);
          bot.setControlState('forward', bestDist > 2.4);
          bot.setControlState('sprint', bestDist > 4.0);
          bot.setControlState('jump', bestDist < 4.5 && Math.random() < 0.25);
          if (bestDist <= 3.6) {
            bot.attack(nearest);
          }
        } else {
          // Walk back toward anchor if nobody is nearby
          faceTowards(bot, st.anchor.x, pos.y, st.anchor.z);
          bot.setControlState('forward', pos.distanceTo(st.anchor) > 3);
        }
      } else if (activeMode === 'night-patrol') {
        const dx = pos.x - st.anchor.x;
        const dz = pos.z - st.anchor.z;
        const dist = Math.hypot(dx, dz);
        if (dist > 28) {
          st.heading = Math.atan2(-dx, -dz);
          st.headingUntil = now + 3500;
        } else if (now >= st.headingUntil) {
          st.heading = (st.heading + 0.9 + Math.random() * 1.4) % (2 * Math.PI);
          st.headingUntil = now + 2500 + Math.floor(Math.random() * 2000);
        }
        bot.look(st.heading, 0, true);
        bot.setControlState('forward', true);
        bot.setControlState('jump', Math.random() < 0.15);
      }
    } catch {}
  }
}, 550);

process.on('message', (msg) => {
  if (!msg || typeof msg !== 'object') return;
  if (msg.type === 'mode') {
    activeMode = msg.mode || null;
    if (!activeMode) {
      for (const st of slots) { if (st.bot) clearControls(st.bot); }
    }
  } else if (msg.type === 'status') {
    let online = 0, kicks = 0, reconnects = 0, decodeErrors = 0, chunksLoaded = 0;
    const spawnMsList = [];
    for (const st of slots) {
      if (st.online) online++;
      kicks += st.kicks;
      reconnects += st.reconnects;
      decodeErrors += st.decodeErrors;
      chunksLoaded += st.chunksLoaded;
      if (st.spawnMs !== null) spawnMsList.push(st.spawnMs);
    }
    process.send && process.send({
      type: 'status', reqId: msg.reqId, shardId: cfg.shardId,
      online, kicks, reconnects, decodeErrors, chunksLoaded, spawnMsList,
    });
  } else if (msg.type === 'stop') {
    stopping = true;
    clearInterval(loopTimer);
    for (const st of slots) {
      if (st.spawnTimer) clearTimeout(st.spawnTimer);
      try { if (st.bot) { clearControls(st.bot); st.bot.quit('bench_done'); } } catch {}
    }
    setTimeout(() => process.exit(0), 500);
  }
});
