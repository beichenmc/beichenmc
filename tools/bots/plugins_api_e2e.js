// plugins_api_e2e — Phase 13 WASM API proof (gsit `/sit`, mycommand `/menu`).
//
// Server needs `wasm-plugins` (default features) and a `plugins_dir` with
// gsit.wasm+gsit.toml, mycommand.wasm+mycommand.toml and probe.wasm
// (this run does not need cmhelp/chatfilter, but plugins_e2e.js does).
// Connect DIRECTLY to the backend (no proxy forwarding on this config).
//
// Proves:
//   1. `/sit` (gsit) mounts the player on a plugin-spawned armor stand —
//      the client receives `ClientboundSetPassengers` naming the bot's eid.
//   2. `/sit` again toggles off: the stand disappears from the passenger
//      list (dismount).
//   3. `/menu` (mycommand) opens the ported MyCommand ICON_MENU as a
//      3x9 chest GUI whose slot-0 icon is the configured golden apple.
//   4. Clicking that icon runs the configured command (`give %player%
//      minecraft:golden_apple 1`) as console → the bot receives the apple,
//      and the click itself is suppressed (icon not takeable).
//   5. The barrier icon (`%close%`) closes the menu.
//   6. TPS stays ≈20 with the plugin host active.
//
// Usage: node plugins_api_e2e.js [host] [port] [rconPort] [rconPass]
// Exit 0 + PLUGINS-API-PASS on success, non-zero + PLUGINS-API-FAIL otherwise.
const H = require('./lib/harness');
const args = H.parseArgs();
const { check, rows } = H.checks();
const fail = (m) => {
  H.finish('plugins_api', args, rows, {});
  console.error('PLUGINS-API-FAIL', m);
  process.exit(1);
};
setTimeout(() => fail('timeout after 180s'), 180000);

const NAME = 'BotApiA';

(async () => {
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);

  const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });

  // `set_passengers` records the vehicle + passenger list for every change.
  // (mineflayer/protodef names the vehicle field `entityId`.)
  let lastPassengers = null;
  let mounts = 0;
  const vehicleOf = (p) => (p && (p.entityId ?? p.entity_id ?? p.vehicle));
  bot._client.on('set_passengers', (p) => {
    lastPassengers = p;
    if (Array.isArray(p.passengers) && p.passengers.includes(bot.entity.id)) mounts += 1;
  });

  await H.setupPlatform(rc, [NAME]);
  await H.sleep(1000);
  const eid = bot.entity.id;

  // 1) `/sit` — the bot ends up riding a freshly spawned armor stand.
  bot.chat('/sit');
  await H.waitFor(() => mounts > 0, { timeout: 10000, label: '/sit mount (set_passengers)' });
  check('/sit mounts the player (set_passengers seen)', mounts > 0, mounts);
  const stand = vehicleOf(lastPassengers);
  check(
    'vehicle entity is tracked by the client (spawn seen)',
    !!(stand != null && bot.entities && bot.entities[stand]),
    stand
  );

  // 2) `/sit` again — toggle off (empty passenger list for the same stand).
  bot.chat('/sit');
  await H.waitFor(
    () =>
      lastPassengers &&
      vehicleOf(lastPassengers) === stand &&
      Array.isArray(lastPassengers.passengers) &&
      !lastPassengers.passengers.includes(eid),
    { timeout: 10000, label: '/sit toggle dismount' }
  );
  check('/sit again dismounts', true, true);

  // 3) `/menu` — the ported ICON_MENU opens as a 3x9 chest.
  const openMenu = () => {
    const p = new Promise((resolve, reject) => {
      const t = setTimeout(() => reject(new Error('windowOpen timeout')), 10000);
      bot.once('windowOpen', (win) => {
        clearTimeout(t);
        resolve(win);
      });
    });
    bot.chat('/menu');
    return p;
  };
  const win = await openMenu();
  const topSlots = 27;
  check('/menu opens a 3x9 chest GUI', win.slots.length >= topSlots + 36, win.slots.length);
  const icon = win.slots[0];
  check('slot 0 carries the configured golden apple', !!icon && icon.name === 'golden_apple', icon && icon.name);
  check('slot 8 carries the close icon', !!win.slots[8], win.slots[8] && win.slots[8].name);

  // 4) Click the icon: the click is suppressed and the configured command
  //    runs as console, so the bot RECEIVES the apple. The icon itself is
  //    never picked up (inventory holds exactly the given apple).
  await bot.clickWindow(0, 0, 0);
  const gotApple = await H.waitFor(
    () => bot.inventory.items().some((i) => i.name === 'golden_apple'),
    { timeout: 10000, label: 'give from the menu click' }
  );
  check('menu click runs the configured command (give)', !!gotApple, true);
  await H.sleep(500);
  check(
    'clicked icon was not taken (exactly the given apple)',
    bot.inventory.items().filter((i) => i.name === 'golden_apple').reduce((n, i) => n + i.count, 0) === 1,
    bot.inventory.items().filter((i) => i.name === 'golden_apple').map((i) => i.count)
  );

  // 5) Barrier icon (`%close%`) closes the menu without running anything.
  await openMenu();
  await bot.clickWindow(8, 0, 0);
  await H.waitFor(() => bot.currentWindow === null, { timeout: 10000, label: 'close icon' });
  check('barrier icon closes the menu', bot.currentWindow === null, bot.currentWindow === null);

  // 6) probe immediacy (verification item 3): `set-block` followed by
  // `get-block` in the same guest call must read back the new state
  // (Bukkit semantics — a read after a write sees the write).
  const bx = Math.floor(bot.entity.position.x);
  const by = Math.floor(bot.entity.position.y) + 2;
  const bz = Math.floor(bot.entity.position.z);
  const preply = await rc.cmd(
    `probe setget minecraft:overworld ${bx} ${by} ${bz} minecraft:stone`
  );
  check(
    'probe setget reads its own write (immediate host effect)',
    /set=true block=minecraft:stone/.test(preply),
    preply.trim()
  );

  // 7) Health check on the tick loop.
  const tpsLine = await rc.cmd('tps');
  const m = tpsLine.match(/([\d.]+)\s*\(/);
  const tps = m ? parseFloat(m[1]) : 0;
  check('tps≈20 with the plugin host active', tps >= 19.0, tps, 19.0);

  const ok = H.finish('plugins_api', args, rows, { tps: tpsLine.trim(), mounts });
  bot.quit();
  console.log(ok ? 'PLUGINS-API-PASS' : 'PLUGINS-API-FAIL');
  setTimeout(() => process.exit(ok ? 0 : 1), 500);
})().catch((e) => fail(e.stack || e));
