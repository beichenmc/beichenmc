'use strict';
const H = require('./lib/harness');
(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const bot = await H.spawnBot({ host: args.host, port: args.port, username: 'PaintProbe' });
  H.attachDecodeGuard(bot, 'PaintProbe');
  await bot.waitForChunksToLoad();
  await H.setupPlatform(rc, ['PaintProbe']);
  await rc.cmd('tp PaintProbe 0.5 201 0.5');
  await H.sleep(1000);
  await rc.cmd('summon minecraft:painting 1.5 202 1.5 {facing:"south"}');
  await H.sleep(2500);
  const dec = H.decodeSummary();
  console.log('PROBE decode=', JSON.stringify(dec));
  console.log('PROBE bot seeing painting:', Object.values(bot.entities).some((e) => e.name === 'painting'));
  bot.quit();
  setTimeout(() => process.exit(0), 300);
})();
