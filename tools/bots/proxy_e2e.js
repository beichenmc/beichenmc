// proxy_e2e — Velocity modern-forwarding end-to-end proof against
// beichenmc. Connects through the proxy (default 127.0.0.1:25697, the
// modern-forwarding front of slot 9: `cargo xtask serve 9 --profile vanilla
// --fresh --front-modern`), which fronts the backend with `forwarding =
// { velocity_secret_file = ... }` enabled.
//
// Proves:
//  1. A 26.1 (proto 775) bot joins through Velocity.
//  2. A 1.21.11 (proto 774) bot joins through Velocity via ViaBackwards.
//  3. Mutual visibility + cross-version chat between the two clients.
//  4. The backend log shows the HMAC-verified forwarded identity for both
//     players ("velocity: forwarded identity for ..." — uuid + address).
//  5. A direct backend connection (port arg `directPort`) is rejected:
//     the client answers the `velocity:player_info` login query with
//     "not understood" like a Notchian client → backend aborts login.
//  6. Book and recipe through ViaBackwards: over RCON the 1.21.11 bot is given
//     a written book (its pages must arrive as text, and using it must open the
//     book) and a recipe unlock (its recipe_book_add packet must decode). A
//     native 26.3 bot runs the same two steps through the same front, and both
//     results are printed side by side.
//
// Usage: node proxy_e2e.js [proxyHost] [proxyPort] [serverLogFile] [directHost] [directPort] [rconPort] [rconPass]
//   serverLogFile defaults to run/t9/server.log, the backend stdout/stderr that
//   `cargo xtask serve 9 --front-modern` writes. rconPort defaults to directPort + 100
//   (slot 9: 25790) and rconPass to `smoke` (xtask RCON_PASS): the backend RCON for the give and recipe commands.
// The old client is H.OLD_CLIENT_VERSION (1.21.11; BEICHEN_OLD_CLIENT_PROTOCOL overrides it).
// Exit 0 + PROXY-E2E-PASS on success, non-zero + PROXY-E2E-FAIL otherwise.
const fs = require('fs');
const path = require('path');
const H = require('./lib/harness');

const proxyHost = process.argv[2] || '127.0.0.1';
const proxyPort = Number(process.argv[3] || 25697);
const serverLog = process.argv[4]
  || path.join(__dirname, '..', '..', 'run', 't9', 'server.log');
const directHost = process.argv[5] || '127.0.0.1';
const directPort = Number(process.argv[6] || 25690);
const rconPort = Number(process.argv[7] || directPort + 100);
const rconPass = process.argv[8] || 'smoke';
const rc = H.rconClient(directHost, rconPort, rconPass);
const OLD = H.OLD_CLIENT_VERSION;
const NATIVE = '26.3';
const BOOK_PAGES = ['hola mundo', 'segunda'];

const { check, rows } = H.checks();
let kicks = 0;
const fail = (m) => {
  H.finish('proxy-e2e', { host: proxyHost, port: proxyPort }, rows, { kicks });
  console.error('PROXY-E2E-FAIL', m);
  process.exit(1);
};
setTimeout(() => fail('timeout after 240s'), 240000);

function spawnViaProxy(username, version) {
  return new Promise((resolve, reject) => {
    const bot = H.createBot({
      host: proxyHost, port: proxyPort, username, version, auth: 'offline'
    });
    try { H.watchChunks(bot, username); } catch (_) { /* never break spawn */ }
    try { H.watchChat(bot, username); } catch (_) { /* never break spawn */ }
    let spawned = false;
    bot.once('spawn', () => {
      spawned = true;
      resolve(bot);
    });
    // Before spawn a kick fails the join; after it the kick is logged in full and counted in the summary.
    bot.on('kicked', (r) => {
      if (!spawned) { reject(new Error(`${username} kicked ${JSON.stringify(r).slice(0, 300)}`)); return; }
      kicks += 1;
      console.log(`KICKED ${username} after spawn: ${JSON.stringify(r)}`);
    });
    bot.once('error', reject);
  });
}

// A direct (no-proxy) connection attempt must never reach 'spawn'; it ends
// via kick/end/error when the backend aborts the forwarding handshake.
function tryDirect(username, ms) {
  return new Promise((resolve) => {
    const bot = H.createBot({
      host: directHost, port: directPort, username, version: H.VERSION, auth: 'offline'
    });
    try { H.watchChunks(bot, username); } catch (_) { /* never break spawn */ }
    try { H.watchChat(bot, username); } catch (_) { /* never break spawn */ }
    let done = false;
    const finish = (why) => { if (!done) { done = true; clearTimeout(t); resolve(why); } };
    const t = setTimeout(() => finish('timeout-still-connected'), ms);
    bot.once('spawn', () => finish('SPAWNED')); // never OK here
    bot.once('kicked', (r) => finish(`kicked ${JSON.stringify(r).slice(0, 200)}`));
    bot.once('error', (e) => finish(`error ${e}`));
    bot.once('end', () => finish('end (disconnected before spawn)'));
  });
}

async function readLogLines() {
  try {
    return fs.readFileSync(serverLog, 'utf8').split('\n');
  } catch (e) {
    fail(`cannot read server log ${serverLog}: ${e.message}`);
  }
}

// Waits until cond() holds, up to ms. Unlike H.waitFor it reports instead of throwing, so a probe keeps its partial result.
async function until(cond, ms) {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) {
    if (cond()) return true;
    await H.sleep(100);
  }
  return !!cond();
}

// Text of a decoded NBT text component: a string, a `value` or `text` (with `extra`) field. Anything else is kept as
// JSON, so a raw placeholder shows up in the text and fails the page check.
function componentText(node) {
  if (typeof node === 'string') return node;
  if (Array.isArray(node)) return node.map(componentText).join('');
  if (node && typeof node === 'object') {
    if ('value' in node) return componentText(node.value);
    if ('text' in node) return componentText(node.text) + (node.extra ? componentText(node.extra) : '');
  }
  return JSON.stringify(node);
}

// Page texts of a written book as the client decoded them (`written_book_content`: pages[].content is NBT text).
function bookPages(item) {
  const comp = (item.components || []).find((c) => String(c.type).replace(/^minecraft:/, '') === 'written_book_content');
  if (!comp || !comp.data || !Array.isArray(comp.data.pages)) return null;
  return comp.data.pages.map((p) => componentText(p.content));
}

// Book step: RCON gives the written book, the bot holds it in its hotbar and uses it (the server answers with
// open_book), then the pages are read from the item the bot received.
async function bookStep(bot) {
  const name = bot.username;
  let opened = false;
  bot._client.on('open_book', () => { opened = true; });
  await rc.cmd(`give ${name} written_book[written_book_content={title:"t",author:"a",pages:["${BOOK_PAGES[0]}","${BOOK_PAGES[1]}"]}]`);
  const hotbarSlot = () => {
    for (let i = 0; i < 9; i++) {
      const it = bot.inventory.slots[36 + i];
      if (it && it.name === 'written_book') return i;
    }
    return -1;
  };
  const got = await until(() => hotbarSlot() >= 0, 15000);
  if (!got) return { inHotbar: false, opened: false, pages: null };
  const slot = hotbarSlot();
  bot.setQuickBarSlot(slot);
  await H.sleep(300);
  bot.activateItem();
  const openedNow = await until(() => opened, 10000);
  return { inHotbar: true, opened: openedNow, pages: bookPages(bot.inventory.slots[36 + slot]) };
}

// Recipe step: the recipe is unlocked over RCON, and the recipe_book_add packet the client gets back must decode.
async function recipeStep(bot) {
  const name = bot.username;
  let events = 0;
  let entries = 0;
  bot._client.on('recipe_book_add', (p) => { events += 1; entries += (p.entries || []).length; });
  await rc.cmd(`recipe give ${name} minecraft:crafting_table`);
  await until(() => events > 0, 10000);
  return { events, entries };
}

// Runs both steps on one bot and records its checks. Returns what the client saw, for the comparison.
async function probe(bot, label) {
  const book = await bookStep(bot).catch((e) => ({ inHotbar: false, opened: false, pages: null, error: e.message }));
  const recipe = await recipeStep(bot).catch((e) => ({ events: 0, entries: 0, error: e.message }));
  const pagesOk = Array.isArray(book.pages) && book.pages.length === BOOK_PAGES.length
    && book.pages.every((t, i) => t === BOOK_PAGES[i]);
  check(`${label} book: pages arrive as text`, pagesOk, book.pages);
  check(`${label} book: use opens it (open_book)`, !!book.opened, book.opened);
  check(`${label} recipe: recipe_book_add decodes`, recipe.events > 0 && recipe.entries > 0, recipe);
  return { book, recipe };
}

const summarizeProbe = (r) => `book pages=${JSON.stringify(r.book.pages)} opened=${r.book.opened} | ` +
  `recipe events=${r.recipe.events} entries=${r.recipe.entries}`;

(async () => {
  console.log(`proxy ${proxyHost}:${proxyPort} -> backend ${directHost}:${directPort}; log ${serverLog}; rcon ${rconPort}`);

  const a = await spawnViaProxy('ProxyA', '26.1');
  console.log('A(26.1) spawned at', a.entity.position.toString(), 'protocol', a.protocolVersion);
  check('26.1 bot joins through proxy (proto 775)', a.protocolVersion === 775, a.protocolVersion);
  await a.waitForChunksToLoad();
  const below = a.blockAt(a.entity.position.offset(0, -1, 0));
  check('26.1 bot receives chunks', !!below, below && below.name);

  const b = await spawnViaProxy('ProxyB', OLD);
  console.log(`B(${OLD}) spawned at`, b.entity.position.toString(), 'protocol', b.protocolVersion);
  check(`${OLD} bot joins through proxy via ViaBackwards (proto ${H.PROTOCOL[OLD]})`,
    b.protocolVersion === H.PROTOCOL[OLD], b.protocolVersion);
  await b.waitForChunksToLoad();

  await H.sleep(2000);
  const seenB = Object.values(a.entities).find((e) => e.type === 'player' && e.username === 'ProxyB');
  const seenA = Object.values(b.entities).find((e) => e.type === 'player' && e.username === 'ProxyA');
  check(`26.1 bot sees ${OLD} bot`, !!seenB, true);
  check(`${OLD} bot sees 26.1 bot`, !!seenA, true);

  const chatWait = new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('chat timeout')), 15000);
    b.on('chat', (u, m) => { if (u === 'ProxyA') { clearTimeout(t); resolve(m); } });
  });
  a.chat('hola via proxy');
  try {
    const m = await chatWait;
    check(`cross-version chat A(775) → B(${H.PROTOCOL[OLD]})`, String(m).includes('hola via proxy'), m);
  } catch (e) { check(`cross-version chat A(775) → B(${H.PROTOCOL[OLD]})`, false, 'hola via proxy'); }

  // Give the backend a moment to flush its join/forwarding log lines.
  await H.sleep(1000);
  const lines = await readLogLines();
  const fwd = lines.filter((l) => l.includes('forwarded identity'));
  const fwdA = fwd.find((l) => l.includes('"ProxyA"'));
  const fwdB = fwd.find((l) => l.includes('"ProxyB"'));
  for (const [name, line] of [['ProxyA', fwdA], ['ProxyB', fwdB]]) {
    check(`server log shows forwarded identity for ${name} (uuid+ip)`,
      !!line && /uuid [0-9a-f-]{36}/.test(line) && /127\.0\.0\.1:\d+/.test(line),
      line && line.trim().slice(0, 160));
  }

  // Direct connection: the backend MUST reject it (client can't answer the
  // velocity:player_info query → login aborts before spawn).
  const why = await tryDirect('DirectBot', 25000);
  console.log('direct connect result:', why);
  check('direct backend connection without forwarding rejected', why !== 'SPAWNED' && !why.startsWith('timeout'), why);

  // Book and recipe through ViaBackwards, then the same two steps on a native 26.3 bot through the same front.
  const oldRes = await probe(b, `${OLD} (ViaBackwards)`);
  let nativeRes = null;
  try {
    const c = await spawnViaProxy('ProxyC', NATIVE);
    check(`${NATIVE} native bot joins through proxy (proto ${H.PROTOCOL[NATIVE]})`,
      c.protocolVersion === H.PROTOCOL[NATIVE], c.protocolVersion);
    nativeRes = await probe(c, `${NATIVE} (native)`);
    c.quit();
  } catch (e) {
    check(`${NATIVE} native bot joins through proxy`, false, String(e.message).slice(0, 200));
  }
  console.log(`COMPARE ${OLD} (ViaBackwards): ${summarizeProbe(oldRes)}`);
  console.log(`COMPARE ${NATIVE} (native): ${nativeRes ? summarizeProbe(nativeRes) : 'not run (join failed)'}`);

  const ok = H.finish('proxy-e2e', { host: proxyHost, port: proxyPort }, rows, {
    kicks,
    book_recipe: { [OLD]: oldRes, [NATIVE]: nativeRes },
  });
  try { a.quit(); b.quit(); } catch (_) {}
  console.log(ok ? 'PROXY-E2E-PASS' : 'PROXY-E2E-FAIL');
  setTimeout(() => process.exit(ok ? 0 : 1), 500);
})().catch((e) => fail(e.stack || e));
