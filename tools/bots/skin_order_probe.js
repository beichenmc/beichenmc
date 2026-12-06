// Skin parts / textures across a proxy: join N bots in a given order, then report,
// for every (viewer, subject) pair, the skin-part bitmask the viewer holds for the
// subject's entity plus the textures property the viewer got in `player_info`.
//
// Usage: node skin_order_probe.js <host> <port> [--register <pass>] [--specs a,b]
//   --specs  comma list of <name>:<version>:<skinParts>[:noplay]
//            version is 26.3 (default) or 1.21.11; skinParts is the configuration-phase
//            `modelCustomisation` byte in decimal (127 = every part shown). `noplay`
//            suppresses mineflayer's play-state `settings` re-send, so the reported
//            bitmask is the one the configuration phase delivered.
//   --register <pass>  after each spawn send `/register <pass> <pass>` and then
//                      `/login <pass>`: the LimboAuth stack parks the player on an auth
//                      limbo first, so 'spawn' happens there, not on the backend
//
// Run with BEICHEN_BOT_PROTOCOL=26.3 (the tree that lists 1.21.11 too). Output is one
// JSON line per event plus a final `SUMMARY {…}` line; exit 0 always (this is a probe:
// the caller compares the JSON).
const H = require('./lib/harness');

const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25565);
const argOf = (flag, dflt) => {
  const i = process.argv.indexOf(flag);
  return i > 0 && process.argv[i + 1] ? process.argv[i + 1] : dflt;
};
const password = argOf('--register', null);
const specs = argOf('--specs', 'ProbeA:26.3:127,ProbeB:26.3:127')
  .split(',')
  .map((s) => {
    const [name, version, parts, extra] = s.split(':');
    return { name, version: version || '26.3', parts: parts === undefined ? 127 : Number(parts), noplay: extra === 'noplay' };
  });

// `Avatar.DATA_PLAYER_MODE_CUSTOMISATION`: 16 in 26.x, 17 in 1.21.x (ViaBackwards keeps
// the 1.21 index on the client side of the proxy).
const PART_INDEX = { '26.3': 16, '1.21.11': 17 };

const log = (o) => console.log(JSON.stringify(o));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function spawn(spec) {
  return new Promise((resolve, reject) => {
    const bot = H.createBot({
      host,
      port,
      username: spec.name,
      version: spec.version,
      auth: 'offline',
      clientSettings: { skinParts: spec.parts },
    });
    bot.spec = spec;
    // A vanilla client sends `ClientInformation` once, in the configuration phase.
    // mineflayer re-sends it in play on 'login'; suppress that so the probe reports the
    // configuration value and not a play-state correction.
    if (spec.noplay) {
      const client = bot._client;
      const write = client.write.bind(client);
      const state = () => client.state;
      let suppressed = 0;
      client.write = (name, params) => {
        if (name === 'settings' && state() === 'play') { suppressed++; return; }
        return write(name, params);
      };
      setTimeout(() => log({ event: 'noplay-settings', bot: spec.name, suppressed }), 20000);
    }
    bot.once('spawn', () => {
      log({ event: 'spawn', bot: spec.name, version: spec.version, pos: bot.entity.position.toString(), gamemode: bot.game.gameMode, dimension: bot.game.dimension });
      resolve(bot);
    });
    bot.once('kicked', (r) => log({ event: 'kicked', bot: spec.name, reason: String(r).slice(0, 300) }));
    bot.once('error', (e) => log({ event: 'error', bot: spec.name, error: String(e).slice(0, 300) }));
    setTimeout(() => reject(new Error(`spawn timeout ${spec.name}`)), 60000);
  });
}

function partBits(bot, entity) {
  const idx = PART_INDEX[bot.spec.version] ?? 16;
  const md = entity.metadata || {};
  const v = md[idx];
  return { index: idx, value: v === undefined ? null : v };
}

// Every numeric metadata entry the viewer holds for the entity: index -> value.
// A skin-part byte that Via moved to another index shows up here.
function allBits(bot, entity) {
  const md = entity.metadata || {};
  const out = {};
  for (const k of Object.keys(md)) {
    const v = md[k];
    if (typeof v === 'number' || typeof v === 'boolean') out[k] = v;
  }
  return out;
}

(async () => {
  const bots = [];
  for (const spec of specs) {
    const bot = await spawn(spec).catch((e) => { log({ event: 'spawn-failed', bot: spec.name, error: String(e) }); return null; });
    if (!bot) continue;
    bots.push(bot);
    if (password) {
      await sleep(1500);
      bot.chat(`/register ${password} ${password}`);
      await sleep(3000);
      try { bot.chat(`/login ${password}`); } catch (_) {}
      await sleep(4000);
      log({ event: 'auth-sent', bot: spec.name, pos: bot.entity.position.toString(), dimension: bot.game.dimension });
    }
    await sleep(500);
  }
  // Skin plugins apply asynchronously (an HTTP fetch per player); PROBE_SETTLE_MS
  // widens the window the summary reads.
  await sleep(Number(process.env.PROBE_SETTLE_MS || 3000));

  const summary = { event: 'SUMMARY', bots: {} };
  for (const viewer of bots) {
    const row = { version: viewer.spec.version, dimension: viewer.game.dimension, sees: {} };
    for (const subject of bots) {
      if (subject === viewer) continue;
      const found = Object.values(viewer.entities).find((e) => e.type === 'player' && e.username === subject.spec.name);
      const player = viewer.players[subject.spec.name];
      row.sees[subject.spec.name] = {
        tracked: !!found,
        eid: found ? found.id : null,
        parts: found ? partBits(viewer, found) : null,
        allNumeric: found ? allBits(viewer, found) : null,
        profileSkin: player && player.skinData ? player.skinData : null,
      };
    }
    summary.bots[viewer.spec.name] = row;
  }
  log(summary);
  const errs = H.getDecodeErrors ? H.getDecodeErrors() : [];
  log({ event: 'DECODE-ERRORS', count: errs.length, first: errs.slice(0, 5) });
  for (const b of bots) { try { b.quit(); } catch (_) {} }
  await sleep(300);
  process.exit(0);
})().catch((e) => { log({ event: 'fatal', error: String(e).slice(0, 400) }); process.exit(1); });
