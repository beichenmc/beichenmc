// visit_hold.js — join, wait for the view to fill, hold still so the chunks
// around the player promote (pending post-processing marks replay), then
// exit. usage: node visit_hold.js [host] [port] [holdSeconds]
const H = require('./lib/harness');

(async () => {
  const host = process.argv[2] || '127.0.0.1';
  const port = Number(process.argv[3] || 25800);
  const hold = Number(process.argv[4] || 60);
  const bot = await H.spawnBot({ host, port, username: 'Visitor' });
  await bot.waitForChunksToLoad();
  console.log('chunks loaded; holding', hold, 's');
  await H.sleep(hold * 1000);
  console.log('visit done');
  bot.quit('done');
  process.exit(0);
})().catch((e) => { console.error('FAIL', e); process.exit(1); });
