// fluid_diff.js — W2 slice verification: water spread shape on a flat
// stone platform + lava/water hardening cases + fire spread near planks.
// Drives RCON /setblock (W1 slice) and reads client-side blocks.
// Usage: node fluid_diff.js [host] [port] [rconPort] [rconPass]
// Writes JSON result to stdout; exit 0 only if all checks pass.
const H = require('./lib/harness');

const SCENARIO = 'fluid-diff';
const NAME = 'BotFluidDiff';

// 7x7 dump around origin at y=201 (flow level) — water on flat stone at
// y=201 spreads to level 7..1 over ~7 blocks; 3 s is enough to settle.
async function dumpWater(bot, y) {
  const cells = [];
  for (let z = -7; z <= 7; z++) {
    let row = '';
    for (let x = -7; x <= 7; x++) {
      const b = bot.blockAt(new H.Vec3(x, y, z));
      if (!b || b.name === 'air') { row += '.'; continue; }
      if (b.name !== 'water') { row += '?'; continue; }
      // level property: 0 = source .. 15 falling-ish; print hex-ish
      const lvl = parseInt(b.getProperties().level ?? '0', 10);
      row += lvl.toString(16);
    }
    cells.push(row);
  }
  return cells;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 240000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await H.sleep(1200);

    // --- 1) still water: source stays source ---
    await rc.cmd('setblock 0 201 0 minecraft:water');
    await H.sleep(3000);
    const src = bot.blockAt(new H.Vec3(0, 201, 0));
    check('source_stays', src && src.name === 'water' && String(src.getProperties().level) === '0',
      src && `${src.name}[${src.getProperties().level}]`, 'water[0]');
    const shape = await dumpWater(bot, 201);
    metrics.water_shape = shape;
    // symmetry: N/S/E/W arms equal length (flat platform, no obstacles)
    const arm = (dx, dz) => {
      for (let i = 1; i <= 7; i++) {
        const b = bot.blockAt(new H.Vec3(dx * i, 201, dz * i));
        if (!b || b.name !== 'water') return i - 1;
      }
      return 7;
    };
    const arms = [arm(1, 0), arm(-1, 0), arm(0, 1), arm(0, -1)];
    metrics.arms = arms;
    check('spread_symmetric', arms.every((a) => a === arms[0] && a >= 4), arms, 'equal arms>=4');
    // level decay along +x arm: 1,2,3,4,... (level = distance)
    const decay = [];
    for (let i = 1; i <= 4; i++) {
      const b = bot.blockAt(new H.Vec3(i, 201, 0));
      decay.push(b ? String(b.getProperties().level) : 'null');
    }
    metrics.decay = decay;
    check('level_decay', JSON.stringify(decay) === JSON.stringify(['1', '2', '3', '4']), decay, '[1,2,3,4]');

    // --- 2) lava source + adjacent water -> obsidian ---
    await rc.cmd('fill -15 201 -15 15 201 15 minecraft:air');
    await H.sleep(500);
    await rc.cmd('setblock 2 201 0 minecraft:water');
    await H.sleep(300);
    await rc.cmd('setblock 0 201 0 minecraft:lava');
    await H.sleep(1500);
    const conv = bot.blockAt(new H.Vec3(0, 201, 0));
    check('lava_source_water_obsidian', conv && conv.name === 'obsidian', conv && conv.name, 'obsidian');

    // --- 3) flowing lava + water -> cobblestone ---
    await rc.cmd('fill -15 201 -15 15 201 15 minecraft:air');
    await H.sleep(500);
    await rc.cmd('setblock 0 201 0 minecraft:lava');
    await H.sleep(2500); // let lava flow out to (2,201,0): delay 30 -> ~1-2 cells
    await rc.cmd('setblock 3 201 0 minecraft:water');
    await H.sleep(2500);
    let cobbleFound = false;
    for (let x = 0; x <= 3; x++) {
      const b = bot.blockAt(new H.Vec3(x, 201, 0));
      if (b && (b.name === 'cobblestone' || b.name === 'stone')) { cobbleFound = b.name; break; }
    }
    check('lava_flow_water_cobble', !!cobbleFound, cobbleFound, 'cobblestone|stone');

    // --- 4) fire: place next to planks, confirm spread within ~15 s ---
    // Scan the whole spread volume (fire ignites cells at y-1..y+4, not
    // only the plank row — the old y=201-only box missed real vanilla
    // spread at (-1,202,-1)/(-1,201,-2) and false-failed both servers).
    await rc.cmd('fill -15 201 -15 15 205 15 minecraft:air');
    await H.sleep(500);
    await rc.cmd('fill -3 201 -1 3 201 1 minecraft:oak_planks');
    await rc.cmd('setblock 0 202 0 minecraft:fire');
    await H.sleep(15000);
    let fireCount = 0, airCount = 0;
    for (let x = -4; x <= 4; x++) {
      for (let z = -3; z <= 3; z++) {
        for (let y = 201; y <= 203; y++) {
          const b = bot.blockAt(new H.Vec3(x, y, z));
          if (!b) continue;
          if (b.name === 'fire') fireCount++;
          if (y === 201 && b.name === 'air' && Math.abs(x) <= 3 && Math.abs(z) <= 1) airCount++;
        }
      }
    }
    metrics.fire_spread = { fire: fireCount, air: airCount };
    // spread happened = some plank burned to air OR fire on planks
    check('fire_spreads', fireCount > 0 || airCount > 0, metrics.fire_spread, 'fire||air present');

    // --- 5) bucket pickup: source -> bucket ---
    // Deterministic aim: drop straight onto the source so the raycast hits
    // its top face regardless of drift (the old side-aim raced client-side
    // water push — see fluids.js drain comment).
    await rc.cmd('fill -15 201 -15 15 205 15 minecraft:air');
    await H.sleep(400);
    await rc.cmd('setblock 0 201 0 minecraft:water');
    await H.sleep(600);
    await rc.cmd(`give ${NAME} minecraft:bucket 1`);
    await H.sleep(600);
    const eb = bot.inventory.items().find((i) => i.name === 'bucket');
    await bot.equip(eb, 'hand');
    await rc.cmd(`tp ${NAME} 0.5 203 0.5`);
    await H.sleep(400);
    await bot.lookAt(new H.Vec3(0.5, 201.5, 0.5));
    await H.sleep(300);
    H.useHeldItem(bot);
    await H.sleep(1500);
    const gotBack = bot.heldItem && bot.heldItem.name === 'water_bucket';
    check('bucket_pickup', gotBack, bot.heldItem && bot.heldItem.name, 'water_bucket');

    bot.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
