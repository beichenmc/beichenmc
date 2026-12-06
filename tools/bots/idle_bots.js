// Keep N idle bots online so Meetups rounds have enough players.
// Usage: node tools/bots/idle_bots.js <host> <port> [count=2] [prefix=Bot]
// Bots respawn after death and reconnect 5 s after any disconnect/kick.
// Strict decode gate: the first clientbound packet a bot cannot decode stops the keeper with the
// client_decode_errors FAIL line and exit 1 (its bots no longer mirror the server). On SIGINT/SIGTERM it prints an
// IDLE-SUMMARY line and exits with the same rule.
const H = require('./lib/harness');

const [host, port, count = '2', prefix = 'Bot'] = process.argv.slice(2);
if (!host || !port) {
  console.error('usage: node tools/bots/idle_bots.js <host> <port> [count] [prefix]');
  process.exit(2);
}

const counters = { kicks: 0, reconnects: 0 };
const stamp = () => new Date().toISOString();

function start(name) {
  const bot = H.createBot({ host, port: +port, username: name, version: '26.1', auth: 'offline' });
  bot.once('spawn', () => console.log(`${stamp()} ${name} online`));
  bot.on('death', () => setTimeout(() => { try { bot.respawn(); } catch {} }, 1000));
  bot.on('kicked', (reason) => {
    counters.kicks += 1;
    console.log(`${stamp()} ${name} kicked: ${JSON.stringify(reason)}`);
  });
  bot.on('error', (e) => console.log(`${stamp()} ${name} error: ${e.message}`));
  bot.on('end', (why) => {
    counters.reconnects += 1;
    console.log(`${stamp()} ${name} disconnected (${why}); reconnecting in 5 s`);
    setTimeout(() => start(name), 5000);
  });
}

// Fail fast on a client decode error: the keeper stops with the client_decode_errors line.
setInterval(() => {
  if (H.getDecodeErrors().length > 0) process.exit(H.decodeExitCode(0));
}, 1000);

function shutdown(sig) {
  console.log(`${stamp()} ${sig} received — IDLE-SUMMARY bots=${count} kicks=${counters.kicks} reconnects=${counters.reconnects}`);
  process.exit(H.decodeExitCode(0));
}
process.on('SIGINT', () => shutdown('SIGINT'));
process.on('SIGTERM', () => shutdown('SIGTERM'));

for (let i = 1; i <= +count; i++) start(`${prefix}${i}`);
