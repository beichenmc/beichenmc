// Proxy smoke: join THROUGH the Velocity proxy (default 127.0.0.1:25577).
// (a) 26.1 client joins natively; (b) 1.21.11 client joins via ViaBackwards.
// Usage: node proxy-smoke.js [proxyHost] [proxyPort]
// Exit 0 + "PROXY-PASS" on success; non-zero + "PROXY-FAIL" otherwise.
const H = require('./lib/harness');
const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25577);
const fail = (m) => { console.error('PROXY-FAIL', m); process.exit(1); };
setTimeout(() => fail('timeout after 90s'), 90000);
let kicks = 0;

function spawnBot(username, version) {
  return new Promise((resolve, reject) => {
    const bot = H.createBot({ host, port, username, version, auth: 'offline' });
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
    bot.on('kicked', (r) => { kicks += 1; console.log(`KICKED ${username}: ${JSON.stringify(r)}`); });
    bot.once('error', reject);
  });
}

(async () => {
  console.log(`joining proxy ${host}:${port} as 26.1...`);
  const a = await spawnBot('ProxyA', '26.1');
  console.log('A(26.1) spawned at', a.entity.position.toString(), 'gamemode', a.game.gameMode);
  await a.waitForChunksToLoad();
  const below = a.blockAt(a.entity.position.offset(0, -1, 0));
  console.log('A block below:', below && below.name);

  console.log(`joining proxy as ${H.OLD_CLIENT_VERSION} (ViaBackwards path)...`);
  const b = await spawnBot('ProxyB', H.OLD_CLIENT_VERSION);
  console.log(`B(${H.OLD_CLIENT_VERSION}) spawned at`, b.entity.position.toString(), 'gamemode', b.game.gameMode);
  await b.waitForChunksToLoad();

  await new Promise((r) => setTimeout(r, 2000));
  const seen = Object.values(a.entities).find((e) => e.type === 'player' && e.username === 'ProxyB');
  console.log('A sees B:', !!seen, '| B protocol:', b.protocolVersion, '| A protocol:', a.protocolVersion);

  const start = a.entity.position.clone();
  a.setControlState('forward', true);
  await new Promise((r) => setTimeout(r, 1500));
  a.setControlState('forward', false);
  console.log('A moved', start.distanceTo(a.entity.position).toFixed(2), 'blocks');

  const chat = new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('chat timeout')), 15000);
    b.on('chat', (u, m) => { if (u === 'ProxyA') { clearTimeout(t); resolve(m); } });
  });
  a.chat('hola via proxy');
  console.log('B got chat:', await chat);
  if (!seen) fail('B not visible to A');
  const bad = H.getDecodeErrors();
  if (bad.length > 0) {
    for (const e of bad.slice(0, 20)) console.log(`DECODE-ERROR  bot=${e.bot} state=${e.state} packet=${e.packet}  ${e.error}`);
    if (bad.length > 20) console.log(`DECODE-ERROR  ... +${bad.length - 20} more`);
    fail(`client_decode_errors: ${bad.length} client decode error(s)`);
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
  console.log(`kicks=${kicks}`);
  console.log('PROXY-PASS');
  a.quit(); b.quit();
  setTimeout(() => process.exit(0), 500);
})().catch((e) => fail(e.stack || e));
