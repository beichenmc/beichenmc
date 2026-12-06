// playtest_checklist.js — automated checks for the survival items of docs/playtest-2026-11-06.md §2 that no packet diff covers:
//   brand     the server brand on the `minecraft:brand` channel (configuration) reads "beichenmc"
//   firstjoin a fresh account lands on the ground: onGround, a solid block below, feet outside any block
//   relog     a player who logs out and back in stands where they were (within 0.6 blocks, on the ground)
//   sleep     a player can lie down in a bed at night (`bot.isSleeping`)
// Runs the same four checks on one server; run it once per server and compare the lines.
// Usage: BEICHEN_BOT_PROTOCOL=26.3 node playtest_checklist.js host port rconPort rconPass
// Exit 0 when every check passes and no bot recorded a client decode error; each check prints PASS or FAIL with its
// observed values.
'use strict';
const H = require('./lib/harness');

const [host = '127.0.0.1', portArg = '25640', rconArg = '25740', rconPass = 'smoke'] = process.argv.slice(2);
const port = Number(portArg);
const version = H.VERSION;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
let kicks = 0;
const record = (name, ok, detail) => {
  results.push({ name, ok });
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}  ${detail}`);
};

function join(username, onBrand) {
  return new Promise((resolve, reject) => {
    const bot = H.createBot({ host, port, username, version, auth: 'offline' });
    // The brand arrives in configuration, before `spawn`: listen on the protocol client from the start.
    if (onBrand && bot._client) {
      bot._client.on('custom_payload', (p) => {
        if (p.channel === 'minecraft:brand') onBrand(String(p.data).replace(/^\W+/, '').replace(/[\x00-\x1f]/g, ''));
      });
    }
    bot.once('spawn', () => resolve(bot));
    bot.once('kicked', (r) => reject(new Error('kicked ' + JSON.stringify(r))));
    bot.on('kicked', (r) => { kicks += 1; console.log(`KICKED ${username}: ${JSON.stringify(r)}`); });
    bot.once('error', reject);
  });
}

(async () => {
  const rc = H.rconClient(host, rconPort(), rconPass);
  function rconPort() { return Number(rconArg); }
  const cmd = (c) => rc.cmd(c);

  // ---- brand -----------------------------------------------------------------------------------
  let brand = null;
  const first = await join('PtBrand', (b) => { brand = b; });
  await sleep(1500);
  record('brand', brand === 'beichenmc', `brand=${JSON.stringify(brand)} (expected "beichenmc")`);

  // ---- firstjoin: a fresh account, on the ground -------------------------------------------------
  const fresh = 'PtFresh' + Math.floor(Math.random() * 1e6).toString(36).slice(0, 4);
  const f = await join(fresh);
  await f.waitForChunksToLoad();
  await sleep(2000);
  const p = f.entity.position;
  const below = f.blockAt(p.offset(0, -1, 0));
  const feet = f.blockAt(p.floored());
  const solidBelow = !!below && below.boundingBox === 'block';
  const feetClear = !feet || feet.boundingBox !== 'block';
  record('firstjoin', !!f.entity.onGround && solidBelow && feetClear,
    `pos=${p.toString()} onGround=${f.entity.onGround} below=${below && below.name} feetClear=${feetClear}`);
  f.quit();

  // ---- relog: stand on the platform, quit, come back, same place ----------------------------------
  await cmd('fill -15 200 -15 15 200 15 minecraft:stone');
  await cmd('fill -15 201 -15 15 215 15 minecraft:air');
  const pl = await join('PtRelog');
  await pl.waitForChunksToLoad();
  await cmd('tp PtRelog 5.5 201 5.5');
  await sleep(2000);
  const before = pl.entity.position.clone();
  pl.quit();
  await sleep(2500);
  const back = await join('PtRelog');
  await back.waitForChunksToLoad();
  await sleep(2000);
  const after = back.entity.position;
  const dist = before.distanceTo(after);
  record('relog', dist <= 0.6 && !!back.entity.onGround,
    `before=${before.toString()} after=${after.toString()} dist=${dist.toFixed(2)} onGround=${back.entity.onGround}`);

  // ---- sleep: a bed at night --------------------------------------------------------------------
  await cmd('time set 13000');
  await cmd('setblock 2 201 2 minecraft:red_bed[part=foot,facing=north]');
  await cmd('setblock 2 201 1 minecraft:red_bed[part=head,facing=north]');
  await cmd('tp PtRelog 2.5 201 3.5');
  await sleep(1500);
  const Vec3 = back.entity.position.constructor;
  const bed = back.blockAt(new Vec3(2, 201, 2));
  let sleeping = false;
  let sleepErr = null;
  try {
    await back.sleep(bed);
    await sleep(2500);
    sleeping = !!back.isSleeping;
  } catch (e) {
    sleepErr = String(e && e.message || e).slice(0, 120);
  }
  record('sleep', sleeping, `isSleeping=${sleeping}${sleepErr ? ' error=' + sleepErr : ''}`);

  back.quit();
  first.quit();
  await sleep(500);
  // Decode gate: a bot that recorded a client decode error fails the run (decodeExitCode prints the FAIL line).
  if (H.decodeExitCode(0) !== 0) results.push({ name: 'client_decode_errors', ok: false });
  const failed = results.filter((r) => !r.ok).map((r) => r.name);
  console.log(`kicks=${kicks}`);
  console.log(failed.length === 0 ? 'PASS playtest_checklist' : `FAIL playtest_checklist: ${failed.join(', ')}`);
  process.exit(failed.length === 0 ? 0 : 1);
})().catch((e) => {
  console.error('FAIL playtest_checklist', e && e.stack || e);
  process.exit(1);
});
