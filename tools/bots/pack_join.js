// Terrain-pack (W11) live-join check: a client joins a world generated with a
// datapack overlay, is teleported into the pack's dimension via RCON, loads
// chunks there and the run reports clientbound decode failures (the overlay's
// biome registry + dimension_type are sent in the configuration phase, so any
// codec drift shows up as a decode error or a kick, not as silent tolerance).
//
// Usage: node pack_join.js [host] [port] [rconPort] [rconPass] [dimension] [x] [y] [z]
//   e.g.  node pack_join.js 127.0.0.1 25680 25780 smoke minecraft:the_end 0 128 0
const H = require('./lib/harness');

const args = H.parseArgs();
const dimension = process.argv[6] || 'minecraft:overworld';
const [x, y, z] = [process.argv[7], process.argv[8], process.argv[9]].map((v) =>
  v === undefined ? null : Number(v)
);
const coords = x === null ? [0, 128, 0] : [x, y, z];
const username = 'PackJoin';

const fail = (m) => {
  console.error('FAIL', m);
  process.exit(1);
};
setTimeout(() => fail('timeout'), 120000);

(async () => {
  const bot = await H.spawnBot({ host: args.host, port: args.port, username });
  console.log(`${username} spawned at ${bot.entity.position} (${bot.game.dimension})`);
  let mapChunks = 0;
  try {
    bot._client.on('map_chunk', () => mapChunks++);
  } catch (_) { /* best effort */ }
  const rcon = await H.rconClient(args.host, args.rconPort, args.rconPass);
  const r = await rcon.cmd(
    `execute in ${dimension} run tp ${username} ${coords[0]} ${coords[1]} ${coords[2]}`
  );
  console.log(`tp -> ${dimension} ${coords.join(' ')}:`, String(r).trim().slice(0, 160));
  // Give the server time to send the destination chunks (the client asks for
  // its cache center right after the teleport).
  await new Promise((res) => setTimeout(res, 15000));
  const dim = bot.game && bot.game.dimension;
  const world = bot.world || {};
  const chunks =
    (world.async && world.async.chunks && world.async.chunks.size) ||
    Object.keys(world.columns || {}).length ||
    Object.keys(world.chunks || {}).length;
  console.log(`dimension=${dim} map_chunk packets=${mapChunks} (mineflayer columns=${chunks})`);
  const decoded = H.decodeSummary();
  const chunkV = H.chunkSummary();
  console.log(`decode errors: ${JSON.stringify(decoded)}`);
  console.log(`chunk-range violations: ${JSON.stringify(chunkV)}`);
  if (dim !== dimension) {
    console.log(`NOTE client reports dimension ${dim} (server-side tp only)`);
  }
  bot.quit();
  const ok = decoded.count === 0 && chunkV.count === 0 && mapChunks > 0;
  console.log(ok ? 'PASS' : 'FAIL');
  process.exit(ok ? 0 : 1);
})().catch((e) => fail(e && e.message ? e.message : String(e)));
