// Explorer-map item through a proxy: does a 1.21.11 client decode a map whose
// `map_decorations` names a decoration type its registry does not have (26.3 added
// `abandoned_camp`/`ancient_city`/`desert_pyramid`/`mineshaft`/`ocean_ruin_warm`
// as ids 35-39)?
//
// Usage: node map_decoration_probe.js <host> <port> <name>
// Prints the item's components, any client decode error and the kick reason, then exits.
// The caller gives the map over RCON before/while the bot is connected.
const H = require('./lib/harness');
const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25565);
const name = process.argv[4] || 'MapProbe';

const log = (o) => console.log(JSON.stringify(o));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  const bot = H.createBot({ host, port, username: name, version: H.VERSION, auth: 'offline' });
  bot.once('kicked', (r) => log({ event: 'kicked', reason: String(r).slice(0, 400) }));
  bot.once('error', (e) => log({ event: 'error', error: String(e).slice(0, 300) }));
  bot.once('spawn', () => log({ event: 'spawn', pos: bot.entity.position.toString() }));
  // Wait for the caller's /give to land (the driver gives after 4 s).
  await sleep(12000);
  const items = bot.inventory.items().map((it) => ({
    name: it.name,
    count: it.count,
    components: it.components ? Object.keys(it.components) : null,
    mapDecorations: it.components && it.components['minecraft:map_decorations']
      ? it.components['minecraft:map_decorations'] : undefined,
    mapId: it.components && it.components['minecraft:map_id'] ? it.components['minecraft:map_id'] : undefined,
  }));
  log({ event: 'inventory', items });
  const errs = H.getDecodeErrors ? H.getDecodeErrors() : [];
  log({ event: 'DECODE-ERRORS', count: errs.length, first: errs.slice(0, 5) });
  try { bot.quit(); } catch (_) {}
  await sleep(300);
  process.exit(0);
})().catch((e) => { log({ event: 'fatal', error: String(e).slice(0, 400) }); process.exit(1); });
