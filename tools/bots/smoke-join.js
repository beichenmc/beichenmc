// Join smoke: two bots join, walk, see each other, chat. Exit 0 on success.
// Usage: BEICHEN_BOT_PROTOCOL=<26.1|26.2|26.3> node smoke-join.js [host] [port]
// The stack comes from BEICHEN_BOT_PROTOCOL through the harness (26.2/26.3 are the native stacks in
// tools/bots/node262 and tools/bots/node263), so the same script reaches a 26.1/26.2/26.3 backend.
const H = require('./lib/harness');
const mineflayer = H.stackRequire('mineflayer');
const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25565);
const version = H.VERSION;
const fail = (m) => { console.error('FAIL', m); process.exit(1); };
setTimeout(() => fail('timeout'), 60000);

function spawnBot(username) {
  return new Promise((resolve, reject) => {
    const bot = mineflayer.createBot({ host, port, username, version, auth: 'offline' });
    try { H.attachDecodeGuard(bot, username); } catch (_) { /* never break spawn */ }
    try { H.watchChunks(bot, username); } catch (_) { /* never break spawn */ }
    try { H.watchChat(bot, username); } catch (_) { /* never break spawn */ }
    bot.once('spawn', () => {
      try { H.attachDecodeGuard(bot, username); } catch (_) { /* never break spawn */ }
      try { H.watchChunks(bot, username); } catch (_) { /* never break spawn */ }
      try { H.watchChat(bot, username); } catch (_) { /* never break spawn */ }
      resolve(bot);
    });
    bot.once('kicked', (r) => reject(new Error('kicked ' + JSON.stringify(r))));
    bot.once('error', reject);
  });
}

(async () => {
  const a = await spawnBot('SmokeA');
  console.log('A spawned at', a.entity.position.toString(), 'gamemode', a.game.gameMode);
  await a.waitForChunksToLoad();
  const below = a.blockAt(a.entity.position.offset(0, -1, 0));
  console.log('A block below:', below && below.name);
  const b = await spawnBot('SmokeB');
  console.log('B spawned at', b.entity.position.toString());
  await new Promise((r) => setTimeout(r, 1500));
  const seen = Object.values(a.entities).find((e) => e.type === 'player' && e.username === 'SmokeB');
  console.log('A sees B:', !!seen);
  const start = a.entity.position.clone();
  a.setControlState('forward', true);
  await new Promise((r) => setTimeout(r, 1500));
  a.setControlState('forward', false);
  console.log('A moved', start.distanceTo(a.entity.position).toFixed(2), 'blocks');
  const chat = new Promise((r) => b.on('chat', (u, m) => { if (u === 'SmokeA') r(m); }));
  a.chat('hola desde A');
  console.log('B got chat:', await chat);
  if (!seen) fail('B not visible to A');
  const bad = H.getDecodeErrors();
  if (bad.length > 0) {
    for (const e of bad.slice(0, 20)) console.log(`DECODE-ERROR  bot=${e.bot} state=${e.state} packet=${e.packet}  ${e.error}`);
    if (bad.length > 20) console.log(`DECODE-ERROR  ... +${bad.length - 20} more`);
    fail(`${bad.length} client decode error(s)`);
  }
  const cv = H.getChunkViolations();
  if (cv.length > 0) {
    for (const v of cv.slice(0, 20)) console.log(`CHUNK-RANGE  bot=${v.bot} ${v.kind} ${v.x},${v.z} outside center ${v.center} view=${v.view}${v.hasCenter ? '' : ' (NO CENTER YET)'}`);
    fail(`${cv.length} out-of-range chunk(s)`);
  }
  const cg = H.getChatGaps();
  if (cg.length > 0) {
    for (const g of cg.slice(0, 20)) console.log(`CHAT-GAP  bot=${g.bot} globalIndex ${g.prev} -> ${g.got}`);
    fail(`${cg.length} chat index gap(s)`);
  }
  console.log('PASS');
  a.quit(); b.quit();
  setTimeout(() => process.exit(0), 300);
})().catch((e) => fail(e.stack || e));
