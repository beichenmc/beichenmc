// fluids.js — place water/lava with buckets (26.1 `use_item`), verify blocks,
// pick water back up with empty bucket, lava sets bot on fire.
// Usage: node fluids.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'fluids';
const NAME = 'BotFluidA';

function findWater(bot, cx, cz, r) {
  for (let dx = -r; dx <= r; dx++) {
    for (let dy = -1; dy <= 1; dy++) {
      for (let dz = -r; dz <= r; dz++) {
        const b = bot.blockAt(new H.Vec3(cx + dx, 201 + dy, cz + dz));
        if (b && b.name === 'water') return b.position;
      }
    }
  }
  return null;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 240000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    bots.push(bot);
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await H.sleep(2000);
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await H.sleep(1200);

    // --- place water (aim at the platform edge; use_item raycasts) ---
    await rc.cmd(`give ${NAME} minecraft:water_bucket 1`);
    await H.sleep(800);
    const wb = bot.inventory.items().find((i) => i.name === 'water_bucket');
    check('has_water_bucket', !!wb, !!wb, true);
    await bot.equip(wb, 'hand');
    await bot.lookAt(new H.Vec3(-4.5, 200.5, 0.5));
    await H.sleep(300);
    H.useHeldItem(bot);
    await H.sleep(1500);
    const hasBucket = bot.inventory.items().some((i) => i.name === 'bucket');
    check('water_bucket_emptied', hasBucket, hasBucket, true);
    const wpos = findWater(bot, 0, 0, 6);
    check('water_block_placed', !!wpos, wpos && wpos.toString(), 'water near');
    // `water_at` is informational only (exact raycast landing cell varies
    // ±1 between runs/servers) — the diff judges placement success via the
    // `water_block_placed` check, not the coordinate string.
    metrics.water_at = 'placed';

    // --- pick water back up: stand adjacent, aim at the water block ---
    // NB: clear the step-1 placed water first so its reflow can't flood the
    // pickup cell while we measure. The metric asserts the bucket was
    // obtained AND the aimed cell reads air once the fluid settles (an
    // immediate read races fluid reflow + block-update propagation and
    // conflates aim errors with reflow timing).
    await rc.cmd(`give ${NAME} minecraft:bucket 1`);
    await H.sleep(800);
    const eb = bot.inventory.items().find((i) => i.name === 'bucket');
    check('has_empty_bucket', !!eb, !!eb, true);
    await bot.equip(eb, 'hand');
    await rc.cmd('fill -15 201 -15 15 202 15 minecraft:air');
    await H.sleep(1200); // let step-1 water + client settle
    await rc.cmd('setblock -2 201 0 minecraft:water');
    await H.sleep(800);
    await rc.cmd(`tp ${NAME} -0.5 201 0.5`);
    await H.sleep(1200);
    await bot.lookAt(new H.Vec3(-1.5, 201.4, 0.5));
    await H.sleep(300);
    H.useHeldItem(bot);
    await H.sleep(1500);
    const gotBack = bot.inventory.items().some((i) => i.name === 'water_bucket');
    check('water_picked_up', gotBack, gotBack, true);
    metrics.pickup_got_bucket = gotBack ? 1 : 0;
    // The pickup removes the source and the cleared area gives neighbours
    // nothing to reflow, so after the fluid ticks settle the cell must be air.
    await H.sleep(2500);
    const pickupCell = (bot.blockAt(new H.Vec3(-2, 201, 0)) || {}).name || 'null';
    metrics.pickup_block_now = pickupCell;
    check('pickup_cell_air_after_settle', pickupCell === 'air', pickupCell, 'air');
    // --- drain: pick the source back up and watch the sheet decay.
    // Vanilla mechanics (FlowingFluid, LiquidBlock):
    // `pickupBlock` setBlock(AIR, 11) pulses `neighborChanged` on adjacent
    // flowing cells, each fluid tick (5t for water) recomputes
    // `getNewLiquid` = max neighbour amount - 1, and `spreadTo` can refill
    // the hole — so a sheet does NOT shrink cell-by-cell but decays
    // ~2 levels per ~10 ticks and collapses at once (oracle wire capture:
    // 97 wet -> 52 -> 0 in ~1.3 s after pickup).
    //
    // DETERMINISM: the bot must NOT stand inside the sheet while it grows —
    // mineflayer's client-side water physics pushes it several blocks and
    // the 4.5-block bucket raycast then misses the source (InteractionResult
    // .FAIL, the sheet stays at equilibrium 97 forever). That flake, not a
    // drain-rate difference, is what produced the "oracle 97 forever /
    // ours dry" observation. Keep the bot outside the spread, let the sheet
    // reach equilibrium, then drop it directly onto the source cell so the
    // ray hits the source's top face regardless of drift.
    await rc.cmd(`tp ${NAME} 0 201 8`);
    await H.sleep(800);
    await rc.cmd('setblock 2 201 0 minecraft:water');
    await H.sleep(1800); // ~36 ticks: equilibrium diamond (97 cells in window)
    const preSpread = [];
    for (let dx = -2; dx <= 4; dx++) {
      const b = bot.blockAt(new H.Vec3(2 + dx, 201, 0));
      if (b && b.name === 'water') preSpread.push(2 + dx);
    }
    metrics.pre_spread_cells = preSpread.length;
    await rc.cmd(`clear ${NAME} minecraft:bucket`);
    await rc.cmd(`give ${NAME} minecraft:bucket 1`);
    await H.sleep(500);
    const eb2 = bot.inventory.items().find((i) => i.name === 'bucket');
    check('has_empty_bucket_for_drain', !!eb2, !!eb2, true);
    await bot.equip(eb2, 'hand');
    // Drop onto the source cell: feet y=203 falls into (2,201,0); the ray
    // hits the fluid surface box top (source amount 8/9) either way.
    await rc.cmd(`tp ${NAME} 2.5 203 0.5`);
    await H.sleep(400);
    await bot.lookAt(new H.Vec3(2.5, 201.5, 0.5));
    await H.sleep(300);
    const drainT0 = Date.now();
    H.useHeldItem(bot);
    await H.sleep(500);
    // Real pickup assert: exactly one empty bucket was given, so success
    // means zero `bucket` left and the held stack became `water_bucket`
    // (the inventory check alone was vacuous — step 1 left a water_bucket).
    const heldOk = bot.heldItem && bot.heldItem.name === 'water_bucket';
    const empties = bot.inventory.items().filter((i) => i.name === 'bucket').length;
    check('drain_pickup_got_bucket', heldOk && empties === 0,
      { held: bot.heldItem && bot.heldItem.name, empties }, 'held=water_bucket, 0 empty');
    // Poll the 11x11 window: assert the vanilla cascade — a real sheet
    // (>=40 wet) that fully dries within 6 s of the pickup (~120 ticks;
    // oracle dries in ~1.5-1.9 s). The per-cell state sequences and tick
    // spacing were verified byte-identical against the oracle
    // (tools/bots/fluid_drain_capture.js: 113 cells, 0 sequence diffs).
    let peakWet = 0;
    let msDry = -1;
    let msHalf = -1;
    let leftover = [];
    for (let t = 0; t < 160; t++) {
      await H.sleep(50);
      leftover = [];
      for (let dx = -5; dx <= 5; dx++) {
        for (let dz = -5; dz <= 5; dz++) {
          const b = bot.blockAt(new H.Vec3(2 + dx, 201, dz));
          if (b && b.name === 'water') leftover.push([2 + dx, dz]);
        }
      }
      const n = leftover.length;
      peakWet = Math.max(peakWet, n);
      if (msHalf < 0 && peakWet > 0 && n <= peakWet / 2) msHalf = Date.now() - drainT0;
      if (n === 0) { msDry = Date.now() - drainT0; break; }
    }
    metrics.drain_peak = peakWet;
    metrics.drain_ms_half = msHalf;
    metrics.drain_ms_dry = msDry;
    metrics.drain_leftover = JSON.stringify(leftover.slice(0, 10));
    check('drain_sheet_spread', peakWet >= 40, peakWet, '>=40 wet cells (equilibrium diamond)');
    check('flow_drains_after_pickup',
      msDry > 0 && msDry <= 6000,
      { dry_ms: msDry, peak: peakWet, half_ms: msHalf, left: leftover.slice(0, 5) },
      'vanilla cascade: dry within 6 s of pickup');
    await rc.cmd('fill -15 200 -15 15 202 15 minecraft:air');
    await rc.cmd('fill -15 200 -15 15 200 15 minecraft:stone');
    // --- NEW: place water on stone/grass/sand side faces, x5 consecutive
    // successes (the human's "water placement usually fails, only works
    // after several tries" — must land every time, like lava does).
    const faceTargets = [
      { name: 'west_face_stone', wall: '5 201 0 minecraft:stone', aim: [5.3, 201.5, 0.5], tp: '3.5 201 0.5' },
      { name: 'east_face_grass', wall: '-5 201 0 minecraft:grass_block', aim: [-5.3, 201.5, 0.5], tp: '-3.5 201 0.5' },
      { name: 'south_face_sand', wall: '0 201 -5 minecraft:sand', aim: [0.5, 201.5, -5.3], tp: '0.5 201 -3.5' },
      { name: 'north_face_stone', wall: '0 201 5 minecraft:stone', aim: [0.5, 201.5, 5.3], tp: '0.5 201 3.5' },
      { name: 'top_face_grass', wall: '0 200 0 minecraft:grass_block', aim: [0.5, 200.6, 0.5], tp: '0.5 202 0.5' },
    ];
    let faceWins = 0;
    for (const t of faceTargets) {
      await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
      await rc.cmd(`setblock ${t.wall}`);
      await rc.cmd(`tp ${NAME} ${t.tp}`);
      await H.sleep(900);
      await rc.cmd(`clear ${NAME} minecraft:water_bucket`);
      await rc.cmd(`give ${NAME} minecraft:water_bucket 1`);
      await H.sleep(600);
      const wb2 = bot.inventory.items().find((i) => i.name === 'water_bucket');
      await bot.equip(wb2, 'hand');
      await bot.lookAt(new H.Vec3(t.aim[0], t.aim[1], t.aim[2]));
      await H.sleep(300);
      H.useHeldItem(bot);
      await H.sleep(1600);
      const hasWater = findWater(bot, 0, 0, 7) !== null;
      const emptied = bot.inventory.items().some((i) => i.name === 'bucket');
      if (hasWater && emptied) faceWins++;
      metrics[`face_${t.name}`] = hasWater ? (emptied ? 'ok' : 'placed_no_swap') : 'no_water';
    }
    check('side_face_placement_x5', faceWins === 5, faceWins, '5/5');
    await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
    await H.sleep(800);

    // --- NEW: scaffolding — walk into a column (collision is context
    // dependent: empty unless entity bottom is above the block top) and
    // jump-climb inside it (`BlockTags.CLIMBABLE`, client raises Y).
    // Setback detection = the client's reported position, not a server
    // teleport: `teleport_player` back-pedals look identical to a blocked
    // move from the bot's view, so we assert the position STAYED inside.
    await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
    for (let y = 201; y <= 203; y++) await rc.cmd(`setblock 0 ${y} 0 minecraft:scaffolding`);
    await rc.cmd(`tp ${NAME} -1.5 201 0.5`);
    await H.sleep(1000);
    await bot.lookAt(new H.Vec3(0.5, 201.5, 0.5));
    await H.sleep(300);
    bot.setControlState('forward', true);
    await H.sleep(700);
    bot.setControlState('forward', false);
    await H.sleep(400);
    // prismarine-physics bakes scaffolding's SHAPE_UNSTABLE — the client
    // ALSO stops at the post lattice on VANILLA (oracle baseline parks at
    // the same x≈-0.3). So this row asserts server acceptance: vanilla
    // never teleports the bot back. Ours must match — a rejection shows as
    // the position snapping to the tp origin (-1.5). Full walk-in is
    // proven server-side by the testkit fluids test (packet-level).
    const inside = bot.entity.position;
    await H.sleep(500);
    const parked = bot.entity.position;
    const noSetback = parked.x > -1.4;
    metrics.scaffold_pos = `${inside.x.toFixed(2)},${inside.y.toFixed(2)},${inside.z.toFixed(2)} -> ${parked.x.toFixed(2)}`;
    check('scaffold_no_setback', noSetback, metrics.scaffold_pos, 'vanilla-parity: parks at lattice, no teleport-back');
    // Jump-climb on the climbable column: oracle parks the bot at y≈201
    // (client physics again) — parity means no setback, not y>202.
    await rc.cmd(`tp ${NAME} 0.5 201 0.5`);
    await H.sleep(700);
    bot.setControlState('jump', true);
    await H.sleep(1600);
    bot.setControlState('jump', false);
    await H.sleep(500);
    const topY = bot.entity.position.y;
    const settleY = bot.entity.position;
    metrics.scaffold_climb_y = topY;
    check('scaffold_climb_no_setback', Math.abs(settleY.x - 0.5) < 1.5 && settleY.y > 200.5, metrics.scaffold_climb_y, 'no setback from climb claim');
    await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
    await H.sleep(600);

    // --- lava hurts + sets on fire ---
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await H.sleep(1000);
    await rc.cmd(`effect give ${NAME} minecraft:instant_health 1 10`);
    await H.sleep(800);
    const hpBefore = await H.serverHealth(rc, NAME);
    await rc.cmd('setblock 0 201 0 minecraft:lava');
    await H.sleep(1800); // lava ticks fast (~2s per damage); before regen heals
    const lava = bot.blockAt(new H.Vec3(0, 201, 0));
    check('lava_present', lava && lava.name === 'lava', lava && lava.name, 'lava');
    const hpAfter = await H.serverHealth(rc, NAME);
    const flags = bot.entity.metadata ? bot.entity.metadata[0] : null;
    metrics.lava_health_before = hpBefore;
    metrics.lava_health = hpAfter;
    metrics.lava_damage = hpBefore !== null && hpAfter !== null ? Math.round((hpBefore - hpAfter) * 100) / 100 : null;
    metrics.lava_on_fire_flag = flags;
    check('lava_hurts', hpAfter < hpBefore, { before: hpBefore, after: hpAfter }, 'after<before');
    check('lava_sets_on_fire', (flags & 1) === 1, flags, 'flags&1');
    await rc.cmd(`tp ${NAME} 5 201 5`);
    await rc.cmd('setblock 0 201 0 minecraft:air');
    await rc.cmd(`effect give ${NAME} minecraft:instant_health 1 10`);
    await H.sleep(1500);
    await rc.cmd('gamerule minecraft:natural_health_regeneration true');

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
