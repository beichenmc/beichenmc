// immediate_respawn_check.js — does a killed player receive the health-0 update (and mineflayer's `death`)
// when the immediate_respawn gamerule is on or off? One bot, one `kill`, one JSON line on stdout.
//
// usage: node immediate_respawn_check.js <host> <port> <rconPort> <rconPass> <true|false> [name]
// Run it against the BeichenMC backend and against the vanilla/Purpur reference under the same soak stage; compare.
// `health` lists every health value the bot's update_health packets carried after the kill, `deaths` counts
// mineflayer's `death` event (fired by the health plugin on a health <= 0 update while the bot thinks it is alive),
// `respawns` counts `respawn` events, `combatKill` counts `player_combat_kill` packets (the death screen).
'use strict';
const H = require('./lib/harness');

const [host, port, rconPort, rconPass, immediate, nameArg] = process.argv.slice(2);
if (!host || !port || !rconPort || !immediate) {
  console.error('usage: immediate_respawn_check.js <host> <port> <rconPort> <rconPass> <true|false> [name]');
  process.exit(2);
}
const name = nameArg || 'RespawnChk';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  const rc = H.rconClient(host, Number(rconPort), rconPass);
  const out = { name, immediate, health: [], deaths: 0, respawns: 0, combatKill: 0, kicked: null, ended: false, error: null };
  const bot = H.createBot({ host, port: Number(port), username: name, version: H.VERSION, auth: 'offline' });
  // Same workaround as uhc_load.js: the 26.x stacks define no play `settings` packet.
  const origWrite = bot._client.write.bind(bot._client);
  bot._client.write = (n, p) => (n === 'settings' ? undefined : origWrite(n, p));
  let armed = false;
  bot._client.on('player_combat_kill', () => { if (armed) out.combatKill += 1; });
  bot.on('health', () => { if (armed) out.health.push(bot.health); });
  bot.on('death', () => { if (armed) out.deaths += 1; });
  bot.on('respawn', () => { if (armed) out.respawns += 1; });
  bot.on('kicked', (reason) => { out.kicked = typeof reason === 'string' ? reason : JSON.stringify(reason); });
  bot.on('end', () => { out.ended = true; });
  bot.on('error', (e) => { out.error = e.message; });
  try {
    await new Promise((resolve, reject) => {
      const t = setTimeout(() => reject(new Error('no spawn in 30 s')), 30000);
      bot.once('spawn', () => { clearTimeout(t); resolve(); });
    });
    await sleep(1500);
    await rc.cmd(`gamerule immediate_respawn ${immediate}`);
    await sleep(500);
    armed = true;
    await rc.cmd(`kill ${name}`);
    await sleep(4000);
    out.alive = bot.isAlive;
    out.hp = bot.health;
  } catch (e) {
    out.error = e.message;
  } finally {
    bot.quit();
  }
  console.log(JSON.stringify(out));
  process.exit(out.error ? 1 : 0);
})();
