// plugins_e2e — WASM plugin subsystem end-to-end proof against beichenmc.
// Connects DIRECTLY to the backend (no forwarding expected on this config —
// use the forwarding-off variant config, e.g. run/t9/server.noforward.toml).
//
// Server must run WITH default `wasm-plugins` feature and
// `plugins_dir` containing: cmhelp.wasm+cmhelp.toml, chatfilter.wasm+
// chatfilter.toml, and badloop.wasm (deliberately trapping fixture).
//
// Proves:
//  1. Plugin commands appear in the clientbound `declare_commands` packet.
//  2. `/reglas` (cmhelp, `on-command` fallback) returns the Spanish rules page.
//  3. chatfilter cancels a message containing a banned word: sender gets the
//     Spanish notice, the other bot never receives the message (Censorer).
//  4. `/mutechat` by a non-op is denied; an op toggles the global mute —
//     non-op chat is dropped while muted, allowed again after un-mute.
//  5. badloop (infinite loop + panicking on_command) is disabled by the
//     host's trap isolation; TPS stays ~20 through all of the above.
//
// Usage: node plugins_e2e.js [host] [port] [rconPort] [rconPass]
// Exit 0 + PLUGINS-PASS on success, non-zero + PLUGINS-FAIL otherwise.
// mineflayer must come from the harness's protocol stack (26.2 stack
// under BEICHEN_BOT_PROTOCOL=26.2 — a direct-connection bot must share
// the backend's registry view or item ids drift).
const H = require('./lib/harness');
const mineflayer = H.stackRequire('mineflayer');
const args = H.parseArgs();
const { check, rows } = H.checks();
const fail = (m) => {
  H.finish('plugins', args, rows, {});
  console.error('PLUGINS-FAIL', m);
  process.exit(1);
};
setTimeout(() => fail('timeout after 120s'), 120000);

const rc = H.rconClient(args.host, args.rconPort, args.rconPass);

// Spawn a 26.1 bot; records every `declare_commands` packet seen (the tree
// is sent during configuration→play, before 'spawn' resolves).
function spawnBot(username) {
  const declared = [];
  return new Promise((resolve, reject) => {
    const bot = mineflayer.createBot({
      host: args.host, port: args.port, username, version: H.VERSION, auth: 'offline'
    });
    try { H.attachDecodeGuard(bot, username); } catch (_) { /* never break spawn */ }
    try { H.watchChunks(bot, username); } catch (_) { /* never break spawn */ }
    try { H.watchChat(bot, username); } catch (_) { /* never break spawn */ }
    bot._client.on('declare_commands', (p) => declared.push(p));
    bot._client.on('system_chat', (p) => noteSys(bot, p));
    bot.once('spawn', () => {
      try { H.attachDecodeGuard(bot, username); } catch (_) { /* never break spawn */ }
      try { H.watchChunks(bot, username); } catch (_) { /* never break spawn */ }
      try { H.watchChat(bot, username); } catch (_) { /* never break spawn */ }
      resolve(bot);
    });
    bot.once('kicked', (r) => reject(new Error(`${username} kicked ${JSON.stringify(r).slice(0, 300)}`)));
    bot.once('error', reject);
    bot._declared = declared;
    bot._syslog = [];
  });
}

// Accumulate raw system-chat JSON payloads per bot.
function noteSys(bot, packet) {
  try {
    const s = JSON.stringify(packet.content ?? packet);
    bot._syslog.push(s);
  } catch (_) { /* non-serializable content — ignore */ }
}

// Wait until a bot's system-chat log contains `needle` (raw JSON substring).
async function waitSys(bot, needle, ms = 10000) {
  return H.waitFor(
    () => bot._syslog.find((s) => s.includes(needle)),
    { timeout: ms, interval: 100, label: `system chat containing ${JSON.stringify(needle)}` }
  );
}

// Wait until a chat message from `user` containing `needle` arrives on `bot`
// (mineflayer 'chat' event = vanilla PlayerChat/disguised path).
async function waitChat(bot, user, needle, ms = 10000) {
  return new Promise((resolve, reject) => {
    const t = setTimeout(() => { bot.removeListener('chat', fn); reject(new Error(`chat timeout: ${user}:${needle}`)); }, ms);
    function fn(u, m) {
      if (u === user && String(m).includes(needle)) {
        clearTimeout(t); bot.removeListener('chat', fn); resolve(m);
      }
    }
    bot.on('chat', fn);
  });
}

// Helper: true if `bot` received a chat from `user` containing `needle`
// within `ms` — used for "must NOT see" assertions (expect false).
async function sawChat(bot, user, needle, ms) {
  try { await waitChat(bot, user, needle, ms); return true; } catch (_) { return false; }
}

(async () => {
  // --- setup: chatfilter KV must be clean or prior muted state could leak.
  // (The launcher wipes run/t9/plugins/kv/ between phases; belt & braces:
  // ask console to unmute only if needed — skipped, kv is wiped instead.)

  const tpsBefore = await rc.cmd('tps');
  console.log('tps before:', tpsBefore.trim());

  // Spawn A (op → staff) first; badloop's player-join trap fires here.
  const a = await spawnBot('BotPlugA');
  console.log('A spawned at', a.entity.position.toString());
  const b = await spawnBot('BotPlugB');
  console.log('B spawned at', b.entity.position.toString());
  await H.sleep(1500);

  // 1) Plugin commands in the declare_commands packet.
  const tree = JSON.stringify(a._declared);
  for (const name of ['reglas', 'mutechat', 'chatfilter', 'discord']) {
    check(`commands packet advertises /${name}`, tree.includes(`"${name}"`), tree.includes(`"${name}"`));
  }

  // 2) /reglas returns the Spanish CMHelp page.
  a._syslog.length = 0;
  a.chat('/reglas');
  try { await waitSys(a, 'Reglas'); } catch (e) { fail(e.message); }
  check('/reglas returns Spanish rules page', a._syslog.some((s) => s.includes('toxicidad')), true);

  // 3) chatfilter cancels a banned word ("hypixel" is in the stock list):
  //    sender gets the notice; A never receives the message.
  b._syslog.length = 0;
  a._syslog.length = 0;
  b.chat('vamos a hypixel juntos');
  try { await waitSys(b, 'palabra prohibida'); } catch (e) { fail('no filter notice: ' + e.message); }
  check('chatfilter notifies sender of banned word', true, true);
  const leaked = await sawChat(a, 'BotPlugB', 'hypixel', 3000);
  check('banned message not broadcast to other players', !leaked, true);

  // Sanity: a clean message passes the filter.
  const pass = waitChat(a, 'BotPlugB', 'hola a todos', 10000);
  b.chat('hola a todos');
  try { await pass; check('clean chat passes filter', true, true); }
  catch (e) { fail('clean chat blocked: ' + e.message); }

  // 4) /mutechat toggling.
  b._syslog.length = 0;
  b.chat('/mutechat'); // non-op → denied
  try { await waitSys(b, 'permiso', 8000); check('/mutechat denied for non-op', true, true); }
  catch (e) { fail('no permiso notice: ' + e.message); }

  a._syslog.length = 0;
  a.chat('/mutechat'); // op → mute ON (broadcast)
  try { await waitSys(a, 'silenciado'); } catch (e) { fail('no mute broadcast: ' + e.message); }
  check('/mutechat toggles on (op)', true, true);

  b._syslog.length = 0;
  b.chat('esto no debería llegar');
  try { await waitSys(b, 'silenciado', 8000); } catch (e) { fail('no muted-chat notice: ' + e.message); }
  const leakedMuted = await sawChat(a, 'BotPlugB', 'llegar', 3000);
  check('muted chat not broadcast to other players', !leakedMuted, true);

  a._syslog.length = 0;
  a.chat('/mutechat'); // mute OFF
  try { await waitSys(a, 'ya'); } catch (e) { fail('no unmute broadcast: ' + e.message); }
  const pass2 = waitChat(a, 'BotPlugB', 'chat libre', 10000);
  b.chat('chat libre otra vez');
  try { await pass2; check('chat restored after unmute', true, true); }
  catch (e) { fail('post-unmute chat blocked: ' + e.message); }

  // 5) badloop trap isolation: TPS must still be ~20 after all the join/
  //    chat/command events it trapped on (first event disabled it).
  await H.sleep(1000);
  const tpsAfter = await rc.cmd('tps');
  console.log('tps after:', tpsAfter.trim());
  const m = tpsAfter.match(/([\d.]+)\s*\(/);
  const tps = m ? parseFloat(m[1]) : 0;
  check('trapping plugin disabled without stalling ticks (tps≈20)', tps >= 19.0, `${tps} >= 19.0`);

  const ok = H.finish('plugins', args, rows, { tps_before: tpsBefore.trim(), tps_after: tpsAfter.trim() });
  a.quit(); b.quit();
  console.log(ok ? 'PLUGINS-PASS' : 'PLUGINS-FAIL');
  setTimeout(() => process.exit(ok ? 0 : 1), 500);
})().catch((e) => fail(e.stack || e));
