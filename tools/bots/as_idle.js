// as_idle.js — autosave-slice idle bots: N bots online, teleportable.
// Usage: node tools/bots/as_idle.js <host> <port> [count=7] [prefix=Bot]
const H = require('./lib/harness');

const [host, port, count = '7', prefix = 'Bot'] = process.argv.slice(2);

function start(name) {
  const bot = H.createBot({ host, port: +port, username: name, auth: 'offline' });
  bot.once('spawn', () => console.log(`${name} online`));
  bot.on('death', () => setTimeout(() => { try { bot.respawn(); } catch {} }, 1000));
  bot.on('kicked', (r) => console.log(`${name} kicked: ${JSON.stringify(r)}`));
  bot.on('error', (e) => console.log(`${name} error: ${e.message}`));
  bot.on('end', () => setTimeout(() => start(name), 5000));
}
for (let i = 1; i <= +count; i++) start(`${prefix}${i}`);
process.on('SIGINT', () => process.exit(0));
process.on('SIGTERM', () => process.exit(0));
