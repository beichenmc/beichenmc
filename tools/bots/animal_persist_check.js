// animal_persist_check.js — count the entities a client is told about around
// its spawn point, per type, inside a radius. Used to diff entity persistence
// (the `entities/` region set) between beichenmc and the vanilla oracle on
// the same world copy: a world whose stored animals load must show the same
// passive-animal counts as the oracle.
//
// Usage:
//   node animal_persist_check.js <host> <port> [--radius 64] [--seconds 8]
//        [--name AnimalCount] [--tp x y z] [--anchor x z] [--rcon port:pass]
//
// `--tp` teleports the bot to the given coordinates through RCON (so both
// servers measure the same window) and `--anchor` sets the XZ centre of the
// count radius (defaults to the bot's landing position).
//
// Prints one `COUNTS <json>` line: { "<type>": <n>, ... } plus the bot's own
// position, and exits 0 (it is a measurement, not a pass/fail gate — the
// caller compares the two rows).
'use strict';
const H = require('./lib/harness');

const argv = process.argv.slice(2);
function opt(name, def) {
  const i = argv.indexOf('--' + name);
  return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : def;
}

const host = argv[0] || '127.0.0.1';
const port = Number(argv[1] || 25590);
const radius = Number(opt('radius', 64));
const seconds = Number(opt('seconds', 8));
const name = opt('name', 'AnimalCount');
const tp = opt('tp', null);
const anchorArg = opt('anchor', null);
const rconSpec = opt('rcon', null);

(async () => {
  const bot = await H.spawnBot({ host, port, username: name });
  await bot.waitForChunksToLoad();
  if (tp) {
    const [rx, ry, rz] = tp.split(',').map(Number);
    const rcon = rconSpec
      ? H.rconClient(host, Number(rconSpec.split(':')[0]), rconSpec.split(':')[1])
      : null;
    if (!rcon) throw new Error('--tp needs --rcon <port>:<pass>');
    await rcon.cmd(`tp ${name} ${rx} ${ry} ${rz}`);
  }
  // Let the server stream the entity add packets for the whole view.
  await new Promise((r) => setTimeout(r, seconds * 1000));
  const me = bot.entity.position;
  const anchor = anchorArg
    ? { x: Number(anchorArg.split(',')[0]), z: Number(anchorArg.split(',')[1]) }
    : me;
  const counts = {};
  for (const eid of Object.keys(bot.entities)) {
    const e = bot.entities[eid];
    if (!e || !e.position || e === bot.entity) continue;
    const dx = e.position.x - anchor.x;
    const dz = e.position.z - anchor.z;
    if (dx * dx + dz * dz > radius * radius) continue;
    const type = e.name || e.displayName || 'unknown';
    counts[type] = (counts[type] || 0) + 1;
  }
  console.log('COUNTS ' + JSON.stringify({
    server: `${host}:${port}`,
    bot: `x=${me.x.toFixed(1)} y=${me.y.toFixed(1)} z=${me.z.toFixed(1)}`,
    anchor: `x=${anchor.x.toFixed(1)} z=${anchor.z.toFixed(1)}`,
    radius,
    counts,
  }));
  bot.quit();
  setTimeout(() => process.exit(0), 250);
})().catch((e) => {
  console.error('ERROR ' + (e.stack || e));
  process.exit(2);
});
