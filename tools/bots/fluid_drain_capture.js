// fluid_drain_capture.js — replicate the fluids.js drain scenario while
// recording every block_update / section_blocks_update packet for the y=201
// plane around the source. Answers: did the pickup remove the source
// server-side, and does the client see the drain?
//
// Usage: node fluid_drain_capture.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');
const NAME = 'BotFluidCap';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 120000);

  const updates = []; // {t, kind:'single'|'section', pos:[x,y,z], state}
  let t0 = null;
  const rel = () => (t0 === null ? -1 : Date.now() - t0);

  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    // Raw packet taps: mineflayer applies them to bot.blockAt the same way,
    // so the tap == client world view (26.1: block_change/multi_block_change).
    bot._client.on('block_change', (p) => {
      const pos = p.location ? [p.location.x, p.location.y, p.location.z] : null;
      updates.push({ t: rel(), kind: 'single', pos, state: p.type });
    });
    bot._client.on('multi_block_change', (p) => {
      // records = varlong-packed (stateId<<12 | x<<8 | z<<4 | y); section in
      // p.chunkCoordinates.
      const cc = p.chunkCoordinates || {};
      const sx = cc.x, sy = cc.y, sz = cc.z;
      for (const rec of p.records || []) {
        const v = typeof rec === 'bigint' ? rec : (rec.value ?? rec);
        const n = BigInt(v);
        updates.push({
          t: rel(), kind: 'section',
          pos: [(sx << 4) + Number((n >> 8n) & 15n), (sy << 4) + Number(n & 15n), (sz << 4) + Number((n >> 4n) & 15n)],
          state: Number(n >> 12n),
        });
      }
    });
    await H.sleep(800);
    await rc.cmd('fill -15 201 -15 15 202 15 minecraft:air');
    await H.sleep(600);

    t0 = Date.now();
    await rc.cmd('setblock 2 201 0 minecraft:water');
    await H.sleep(250);

    // snapshot pre-spread row like fluids.js
    const pre = [];
    for (let dx = -2; dx <= 4; dx++) {
      const b = bot.blockAt(new H.Vec3(2 + dx, 201, 0));
      if (b && b.name === 'water') pre.push(2 + dx);
    }

    await rc.cmd(`clear ${NAME} minecraft:bucket`);
    await rc.cmd(`give ${NAME} minecraft:bucket 1`);
    await H.sleep(1500); // let the sheet reach equilibrium
    const eb = bot.inventory.items().find((i) => i.name === 'bucket');
    await bot.equip(eb, 'hand');
    // Deterministic pickup: drop directly over the source so the ray hits
    // its top face regardless of spread state (the fluids.js drift flake
    // came from standing inside the growing sheet — client water physics
    // pushed the bot out of the 4.5-block reach before use_item).
    await rc.cmd(`tp ${NAME} 2.5 203 0.5`);
    await H.sleep(350);
    await bot.lookAt(new H.Vec3(2.5, 201.5, 0.5));
    await H.sleep(300);
    const tPick = Date.now() - t0;
    const aim = {
      pos: bot.entity.position.toString(),
      yaw: bot.entity.yaw.toFixed(6), pitch: bot.entity.pitch.toFixed(6),
      heldBefore: bot.heldItem && bot.heldItem.name,
    };
    H.useHeldItem(bot);
    await H.sleep(400);
    const srcNow = bot.blockAt(new H.Vec3(2, 201, 0));
    const held = bot.heldItem ? bot.heldItem.name : 'none';

    // poll wet cells for 8 s
    const series = [];
    for (let t = 0; t < 160; t++) {
      await H.sleep(50);
      let n = 0;
      for (let dx = -5; dx <= 5; dx++) {
        for (let dz = -5; dz <= 5; dz++) {
          const b = bot.blockAt(new H.Vec3(2 + dx, 201, dz));
          if (b && b.name === 'water') n++;
        }
      }
      series.push(n);
    }

    // compress series
    const comp = [];
    let prev = null;
    for (let i = 0; i < series.length; i++) {
      if (series[i] !== prev) { comp.push([i * 50 + 400, series[i]]); prev = series[i]; }
    }
    const srcEnd = bot.blockAt(new H.Vec3(2, 201, 0));
    const upd = updates.filter(u => u.t >= 0);
    const out = {
      target: `${args.host}:${args.port}`,
      preSpread: pre,
      pickAt: tPick,
      aim,
      srcAt400: srcNow && `${srcNow.name}[${srcNow.getProperties().level}]`,
      heldAfter: held,
      srcAtEnd: srcEnd && `${srcEnd.name}[${srcEnd.getProperties().level}]`,
      wetSeries: comp,
      updateCounts: {
        total: upd.length,
        single: upd.filter(u => u.kind === 'single').length,
        section: upd.filter(u => u.kind === 'section').length,
      },
      updates: upd,
    };
    console.log(JSON.stringify(out, null, 1));
    require('fs').writeFileSync(
      `results/drain-capture-${args.host.replace(/\./g, '_')}-${args.port}.json`,
      JSON.stringify(out),
    );
    bot.quit();
    process.exit(0);
  } catch (e) { fail(e.stack || e); }
})();
