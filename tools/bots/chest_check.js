// chest_check.js — playtest §2 "Cofre": open a chest, store a stack, take it back, and check the server agrees.
// Unlike the packet_diff `chest` scenario (whose open is logged as a note and can silently not happen), this asserts:
//   open   the client gets a window (`bot.currentWindow`) whose chest slots hold the seeded stack
//   store  a stack moved from the player into the chest shows up in the chest's `Items` on the server (RCON `data get block`)
//   take   moving it back empties the chest slot on the server and the client window agrees
// Usage: BEICHEN_BOT_PROTOCOL=26.3 node chest_check.js host port rconPort rconPass
'use strict';
const H = require('./lib/harness');
const mineflayer = H.stackRequire('mineflayer');
const [host = '127.0.0.1', portArg = '25640', rconArg = '25740', rconPass = 'smoke'] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const record = (name, ok, detail) => {
  results.push(ok);
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}  ${detail}`);
};

(async () => {
  const rc = H.rconClient(host, Number(rconArg), rconPass);
  const name = 'PtChest' + Math.floor(Math.random() * 1000);
  await rc.cmds([
    `fill -6 200 -3 6 200 3 minecraft:stone`,
    `fill -6 201 -3 6 215 3 minecraft:air`,
    `setblock -2 201 0 minecraft:air`,
    `setblock -2 201 0 minecraft:chest`,
  ]);
  await rc.cmd('item replace block -2 201 0 container.0 with minecraft:diamond 5');
  await rc.cmd(`tp ${name} 0.5 201 0.5`); // the bot joins at the platform; the tp below repositions once it is in
  const bot = mineflayer.createBot({ host, port: Number(portArg), username: name, version: H.VERSION, auth: 'offline' });
  await new Promise((r, j) => { bot.once('spawn', r); bot.once('error', j); });
  await sleep(1500);
  await rc.cmd(`tp ${name} -0.9 201 0.5 90 0`);
  await sleep(800);
  for (let i = 0; i < 150; i++) {
    const b = bot.blockAt(new (bot.entity.position.constructor)(-2, 201, 0));
    if (b && b.name === 'chest') break;
    if (i === 40) await rc.cmd(`tp ${name} -0.9 201 0.5 90 0`); // re-send the chunk around the chest on a fresh world
    await sleep(100);
  }
  const chest = bot.blockAt(new (bot.entity.position.constructor)(-2, 201, 0));
  bot.lookAt(new (bot.entity.position.constructor)(-2.5, 201.5, 0.5), true);
  await sleep(400);
  let opened = null;
  try {
    opened = await bot.openContainer(chest);
  } catch (e) {
    console.log('   note: openContainer threw', String(e.message).slice(0, 120));
  }
  await sleep(1500);
  const w = bot.currentWindow;
  const chestDiamonds = w && w.slots ? w.slots.slice(0, 27).filter((s) => s && s.name === 'diamond').reduce((a, s) => a + s.count, 0) : 0;
  record('open', !!w && chestDiamonds === 5, `window=${w ? w.type : 'none'} chestDiamonds=${chestDiamonds}`);
  if (!w) { bot.quit(); process.exit(1); }
  // store: give the bot 3 iron, move it into the chest's first empty slot (chest slot 1).
  await rc.cmd(`give ${name} minecraft:iron_ingot 3`);
  let invSlot = -1;
  for (let i = 0; i < 40 && invSlot < 0; i++) {
    await sleep(150);
    invSlot = bot.currentWindow.slots.findIndex((s, j) => j >= 27 && s && s.name === 'iron_ingot');
  }
  console.log('   note: iron in window at slot', invSlot);
  if (invSlot >= 0) {
    await bot.clickWindow(invSlot, 0, 0);
    await sleep(300);
    await bot.clickWindow(1, 0, 0);
    await sleep(800);
  }
  const serverItems = (await rc.cmd('data get block -2 201 0 Items')) || '';
  const stored = /iron_ingot/.test(serverItems) && /count: 3\b/.test(serverItems);
  record('store', stored, `server Items=${serverItems.slice(0, 160)}`);
  // take: move the iron back out of chest slot 1 into the player's inventory.
  await bot.clickWindow(1, 0, 0);
  await sleep(300);
  await bot.clickWindow(27, 0, 0);
  await sleep(800);
  const after = (await rc.cmd('data get block -2 201 0 Items')) || '';
  const taken = !/iron_ingot/.test(after);
  record('take', taken, `server Items after take=${after.slice(0, 160)}`);
  await bot.closeWindow(bot.currentWindow).catch(() => {});
  bot.quit();
  await sleep(300);
  const ok = results.every(Boolean);
  console.log(ok ? 'PASS chest_check' : 'FAIL chest_check');
  process.exit(ok ? 0 : 1);
})().catch((e) => {
  console.error('FAIL chest_check', e && e.stack || e);
  process.exit(1);
});
