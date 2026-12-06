// M7 live smoke: mineflayer bots mount a boat and a horse and receive
// `set_passengers`. Two bots: mineflayer's `set_passengers` handler only
// updates `bot.vehicle` when the bot's own id is in the list, so a fresh bot
// per mount avoids relying on the empty-list dismount.
//   cargo xtask bots <k> vehicles_smoke.js
// or: node tools/bots/vehicles_smoke.js <host> <gamePort> <rconPort> <rconPass>
'use strict';
const path = require('path');
const H = require(path.join(process.cwd(), 'tools/bots/lib/harness.js'));

const host = process.argv[2] || '127.0.0.1';
const port = Number(process.argv[3] || 25630);
const rconPort = Number(process.argv[4] || 25730);
const rconPass = process.argv[5] || 'smoke';

const results = [];
function log(line) { console.log(line); results.push(line); }

async function waitFor(pred, ms, what) {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) {
    if (pred()) return true;
    await H.sleep(100);
  }
  throw new Error(`timeout waiting for ${what}`);
}

function nearestByName(bot, name) {
  let best = null;
  for (const e of Object.values(bot.entities)) {
    if (!e || e.name !== name || !e.position) continue;
    if (!best || bot.entity.position.distanceTo(e.position) < bot.entity.position.distanceTo(best.position)) best = e;
  }
  return best;
}

async function main() {
  const rcon = H.rconClient(host, rconPort, rconPass);
  await rcon.cmd('kill @e[type=oak_boat]');
  await rcon.cmd('kill @e[type=horse]');

  const boatBot = await H.spawnBot({ host, port, username: 'VehSmoke1' });
  await boatBot.waitForChunksToLoad();
  const s = boatBot.entity.position;
  const bx = Math.floor(s.x) + 6, bz = Math.floor(s.z), y = Math.floor(s.y);
  await rcon.cmd(`fill ${bx - 3} ${y} ${bz - 3} ${bx + 3} ${y} ${bz + 3} minecraft:stone`);
  await rcon.cmd(`fill ${bx - 2} ${y} ${bz - 2} ${bx + 2} ${y} ${bz + 2} minecraft:water`);
  await rcon.cmd(`fill ${bx - 3} ${y + 1} ${bz - 3} ${bx + 3} ${y + 1} ${bz + 3} minecraft:air`);
  await rcon.cmd(`tp VehSmoke1 ${bx + 0.5} ${y + 2} ${bz + 3.5}`);
  log(`summon boat: ${await rcon.cmd(`summon minecraft:oak_boat ${bx + 0.5} ${y + 1} ${bz + 0.5} {}`)}`);
  await waitFor(() => nearestByName(boatBot, 'oak_boat') != null, 5000, 'oak_boat entity');
  // `AbstractBoat.canAddPassenger` denies mounts while the eye is in water;
  // ~2s of `floatBoat` surfaces the freshly spawned boat.
  await H.sleep(3000);
  const boat = nearestByName(boatBot, 'oak_boat');
  boatBot.mount(boat);
  await waitFor(() => boatBot.vehicle != null, 8000, 'boat mount');
  log(`boat mount: vehicle=${boatBot.vehicle.name} id=${boatBot.vehicle.id}`);

  const horseBot = await H.spawnBot({ host, port, username: 'VehSmoke2' });
  await horseBot.waitForChunksToLoad();
  await rcon.cmd(`tp VehSmoke2 ${bx + 0.5} ${y + 2} ${bz + 3.5}`);
  log(`summon horse: ${await rcon.cmd(
    `summon minecraft:horse ${bx + 0.5} ${y + 1} ${bz + 0.5} {Tame:1b,equipment:{saddle:{id:"minecraft:saddle",count:1}}}`)}`);
  await waitFor(() => nearestByName(horseBot, 'horse') != null, 5000, 'horse entity');
  const horse = nearestByName(horseBot, 'horse');
  horseBot.mount(horse);
  await waitFor(() => horseBot.vehicle != null, 8000, 'horse mount');
  log(`horse mount: vehicle=${horseBot.vehicle.name} id=${horseBot.vehicle.id}`);

  boatBot.quit();
  horseBot.quit();
  log('SMOKE OK');
  process.exit(0);
}

main().catch((e) => { console.error('SMOKE FAIL', e); process.exit(1); });
