// Region-source nether/end generation smoke.
//
// Verifies the `[world] generate_missing` fallthrough end to end: on a
// `source = "region"` server whose nether/end have no region files, a bot
// teleported into each dimension must receive real generated terrain
// (non-empty columns of that dimension's rock) with 0 client decode errors
// and 0 out-of-range chunk sends. Run against the vanilla oracle with the
// same script to compare (ports 25590/25591, password `oracle`).
//
// Diagnostics also go to tools/bots/results/nether_end_gen.log (the
// decode-error flood would otherwise bury them in a piped tail).
//
// Usage: node nether_end_gen.js [host] [port] [rconPort] [rconPass]
const mineflayer = require('mineflayer');
const Vec3 = require('vec3').Vec3;
const H = require('./lib/harness');
const fs = require('fs');
const path = require('path');

const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25670);
const rconPort = Number(process.argv[4] || 25770);
const rconPass = process.argv[5] || 'smoke';
const USER = 'GenB';
const LOG = path.join(__dirname, 'results', 'nether_end_gen.log');
try { fs.mkdirSync(path.dirname(LOG), { recursive: true }); fs.writeFileSync(LOG, ''); } catch (_) {}
const note = (m) => {
  const line = `${new Date().toISOString()} ${m}`;
  try { fs.appendFileSync(LOG, line + '\n'); } catch (_) {}
  console.log(line);
};
const TIMEOUT_MS = Number(process.env.BOT_TIMEOUT_MS || 90000);
setTimeout(() => { note('FAIL timeout'); process.exit(1); }, TIMEOUT_MS);

// Per-dimension evidence: block names the generated rock must contain. The
// sample scans *below* the nether roof (y=127) and below the End's exit
// portal, so bedrock is not what these lists are looking for.
const EXPECT = {
  'minecraft:the_nether': ['netherrack', 'basalt', 'blackstone', 'soul_sand', 'soul_soil', 'magma_block', 'lava', 'gravel', 'quartz', 'gold_ore'],
  'minecraft:the_end': ['end_stone', 'obsidian', 'purpur_block'],
};

function spawnBot(username) {
  return new Promise((resolve, reject) => {
    const bot = mineflayer.createBot({ host, port, username, version: '26.1', auth: 'offline' });
    try { H.attachDecodeGuard(bot, username); } catch (_) {}
    try { H.watchChunks(bot, username); } catch (_) {}
    bot.once('spawn', () => resolve(bot));
    bot.once('kicked', (r) => reject(new Error('kicked ' + JSON.stringify(r))));
    bot.once('error', reject);
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
/** Bounded RCON: a command the server never answers must not hang the run. */
const rconGuarded = (rc, cmd, ms = 5000) =>
  Promise.race([rc.cmd(cmd), sleep(ms).then(() => `(no rcon reply in ${ms}ms)`)]);

/** Highest non-air block at (x, z), scanning below `top`. */
function surfaceColumn(bot, x, z, top) {
  for (let y = top; y >= -64; y--) {
    const b = bot.blockAt(new Vec3(x, y, z));
    if (b && b.type !== 0) return { y, name: b.name };
  }
  return null;
}

/** First block below `top` in a 3x3 grid of columns `step` blocks apart. */
function sampleGrid(bot, x, z, top, step = 8) {
  const out = [];
  for (let dx = -step; dx <= step; dx += step) {
    for (let dz = -step; dz <= step; dz += step) {
      const col = surfaceColumn(bot, x + dx, z + dz, top);
      if (col) out.push(`${col.name}@${col.y}`);
    }
  }
  return out;
}

async function probe(bot, counters, label, rows, checks, dim, tp) {
  const before = counters.loaded;
  const dimBefore = bot.game && bot.game.dimension;
  const greeted = await tp();
  note(`${label}: tp reply ${JSON.stringify(greeted)} (was ${dimBefore})`);
  await sleep(5000);
  const gotDim = bot.game && bot.game.dimension;
  const pos = bot.entity.position;
  const top = dim === 'minecraft:the_nether' ? 120 : 70;
  const cols = sampleGrid(bot, Math.floor(pos.x), Math.floor(pos.z), top);
  const hit = cols.find((c) => EXPECT[dim].some((n) => c.split('@')[0].includes(n)));
  note(`${label}: dimension=${gotDim} minY=${bot.game.minY} height=${bot.game.height} ` +
    `pos=${pos.toString()} columns+${counters.loaded - before} ` +
    `resp=${counters.respawn} map_chunk=${counters.chunks} columns=[${cols.join(' ')}]`);
  checks.check(`${label}_dimension`, gotDim === dim.replace('minecraft:', ''), gotDim, dim);
  checks.check(`${label}_columns_loaded`, counters.loaded - before > 0, counters.loaded - before, '>0');
  checks.check(`${label}_generated_terrain`, !!hit, hit || cols.join(' ') || 'all air', EXPECT[dim]);
}

(async () => {
  const { rows, check } = H.checks();
  const checks = { check };
  const bot = await spawnBot(USER);
  const client = bot._client;
  const counters = { chunks: 0, loaded: 0, respawn: 0 };
  client.on('map_chunk', () => { counters.chunks += 1; });
  client.on('respawn', () => { counters.respawn += 1; });
  bot.on('chunkColumnLoad', () => { counters.loaded += 1; });
  note(`spawned at ${bot.entity.position.toString()} dim=${bot.game.dimension} ` +
    `minY=${bot.game.minY} height=${bot.game.height}`);
  await bot.waitForChunksToLoad();
  note(`overworld chunks loaded: ${counters.loaded} columns, ${counters.chunks} map_chunk`);

  const rc = H.rconClient(host, rconPort, rconPass);
  note(`gamemode: ${await rconGuarded(rc, `gamemode creative ${USER}`)}`);

  await probe(bot, counters, 'nether', rows, checks, 'minecraft:the_nether',
    () => rconGuarded(rc, `execute in minecraft:the_nether run tp ${USER} 0 80 0`));
  try { await bot.creative.startFlying(); } catch (_) {}

  await probe(bot, counters, 'end', rows, checks, 'minecraft:the_end',
    () => rconGuarded(rc, `execute in minecraft:the_end run tp ${USER} 0 80 0`));

  await rconGuarded(rc, `gamemode survival ${USER}`);
  note(`decode errors: ${H.getDecodeErrors().length}`);
  H.finish('nether_end_gen', { host, port, rconPort }, rows, {
    map_chunk_frames: counters.chunks,
    columns_loaded: counters.loaded,
    respawn_packets: counters.respawn,
  });
  try { bot.quit(); } catch (_) {}
  process.exit(rows.some((r) => !r.pass) ? 1 : 0);
})().catch((e) => { note('FAIL ' + (e && e.stack || e)); process.exit(1); });
