// projectiles.js — bow full-draw shot (10 blocks), ender pearl teleport,
// splash potions (healing on hurt victim, harming on healthy victim).
// Usage: node projectiles.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'projectiles';
const A_NAME = 'BotPrjA';
const V_NAME = 'BotPrjV';

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 240000);
  try {
    const A = await H.spawnBot({ host: args.host, port: args.port, username: A_NAME });
    bots.push(A);
    const V = await H.spawnBot({ host: args.host, port: args.port, username: V_NAME });
    bots.push(V);
    await A.waitForChunksToLoad();
    await V.waitForChunksToLoad();
    await H.setupPlatform(rc, [A_NAME, V_NAME]);
    // A slot's fresh world is a copy of the oracle's world, player saves included, so each bot
    // joins with the health its last oracle run left it (the victim: 8.33). A full-draw arrow
    // does 6 to 10, so the victim sometimes died: it respawned at 20, the health delta came out
    // negative, and the pearl flew past the spot where it had stood. Both start at full health.
    for (const n of [A_NAME, V_NAME]) {
      await rc.cmd(`effect give ${n} minecraft:instant_health 1 10 true`);
    }
    await H.sleep(1500);
    await rc.cmd('gamerule minecraft:keep_inventory true');

    // --- bow: full-draw shot at victim 10 blocks away ---
    await rc.cmd(`give ${A_NAME} minecraft:bow 1`);
    await rc.cmd(`give ${A_NAME} minecraft:arrow 16`);
    await rc.cmd(`tp ${A_NAME} 0 201 0`);
    await rc.cmd(`tp ${V_NAME} 10 201 0`);
    await H.sleep(1800);
    const bow = A.inventory.items().find((i) => i.name === 'bow');
    check('archer_has_bow', !!bow, !!bow, true);
    await A.equip(bow, 'hand');
    await A.lookAt(V.entity.position.offset(0, 1.2, 0));
    const dist = A.entity.position.distanceTo(V.entity.position);
    metrics.bow_distance = Math.round(dist * 100) / 100;
    const h0 = V.health;
    const arrowSpawn = new Promise((res) => {
      const to = setTimeout(() => res(null), 10000);
      A.on('entitySpawn', (e) => { if (e.name === 'arrow') { clearTimeout(to); res(e); } });
    });
    A.activateItem(false);
    await H.sleep(1500); // full draw
    A.deactivateItem();
    const arrow = await arrowSpawn;
    check('arrow_fired', !!arrow, !!arrow, true);
    await H.sleep(3500);
    const dBow = h0 - V.health;
    metrics.bow_damage = Math.round(dBow * 100) / 100;
    check('bow_hit_lands', dBow > 1.0, dBow, '>1.0');

    // --- ender pearl: teleport toward victim ---
    await rc.cmd(`give ${A_NAME} minecraft:ender_pearl 2`);
    await H.sleep(800);
    const pearl = A.inventory.items().find((i) => i.name === 'ender_pearl');
    check('has_pearl', !!pearl, !!pearl, true);
    await A.equip(pearl, 'hand');
    // Re-stand the victim: the bow hit knocked it, and the pearl must meet its body.
    await rc.cmd(`tp ${V_NAME} 10 201 0`);
    await rc.cmd(`tp ${A_NAME} 0 201 0`);
    await H.sleep(1200);
    const p0 = A.entity.position.clone();
    const hp0 = await H.serverHealth(rc, A_NAME);
    // Aim at the victim's body, not at a fixed point past it. The victim stands on the flight path
    // and its head sits only ~0.1-0.3 blocks under the pearl's arc, so a point 12 blocks out let
    // the pearl's throw spread (inaccuracy 1.0) pass over the head in about 3 of 20 runs. A miss
    // flies ~100 blocks and lands after ~6 s, past the 4.5 s window, so the bot read moved=0.
    // Aimed at the body, the pearl meets the victim (ThrownEnderpearl.onHitEntity) and teleports
    // the thrower to it, the same teleport a block hit makes.
    await A.lookAt(V.entity.position.offset(0, 1.0, 0));
    await H.sleep(200);
    H.useHeldItem(A);
    await H.sleep(4500);
    const moved = p0.distanceTo(A.entity.position);
    metrics.pearl_moved_m = Math.round(moved * 100) / 100;
    // Authoritative server health: `bot.health` goes stale around the pearl
    // teleport (same staleness the fall/death suites read around teleports
    // via RCON `data get`).
    const hp1 = await H.serverHealth(rc, A_NAME);
    metrics.pearl_fall_damage = Math.round((hp0 - hp1) * 100) / 100;
    check('pearl_teleports', moved > 4.0, moved, '>4.0');

    // --- splash harming on healthy victim ---
    // Thrower stands 1 block from the victim (not 3): vanilla splash scales
    // as `1 - sqrt(dist)/4` and drops timed effects under 20 ticks, so at
    // 3 blocks (`scale=0.13`) the 22.5-heart instant-harming roll already
    // sits near the miss threshold and roughly 1 in 3 oracle throws whiffs.
    await rc.cmd(`tp ${A_NAME} 2 201 0`);
    await rc.cmd(`tp ${V_NAME} 3 201 0`);
    await H.sleep(1500);
    // Throws can whiff on entity-motion timing (both targets see ~1-in-4
    // zero-delta throws at this range): re-aim and spend another potion,
    // up to 4 attempts, rather than failing the scenario on a miss.
    // `clear` + `give 1` per attempt keeps the held stack unambiguous (both
    // potion kinds are bare `splash_potion` stacks).
    await rc.cmd(`give ${A_NAME} minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:harming"}] 1`);
    await H.sleep(700);
    const harm0 = A.inventory.items().find((i) => i.name === 'splash_potion');
    check('has_harm_potion', !!harm0, !!harm0, true);
    let h1 = V.health;
    let dHarm = 0;
    for (let attempt = 0; attempt < 4 && !(dHarm > 1.0); attempt++) {
      await rc.cmd(`clear ${A_NAME}`);
      await rc.cmd(`give ${A_NAME} minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:harming"}] 1`);
      await H.sleep(700);
      // Re-stand both bots: splash knockback displaces the victim, so the
      // next attempt must re-establish the 1-block stance (same as healing).
      await rc.cmd(`tp ${A_NAME} 2 201 0`);
      await rc.cmd(`tp ${V_NAME} 3 201 0`);
      await H.sleep(800);
      const h = A.inventory.items().find((i) => i.name === 'splash_potion');
      await A.equip(h, 'hand');
      await H.sleep(500);
      await A.lookAt(V.entity.position.offset(0, 1.0, 0));
      await H.sleep(200);
      h1 = V.health;
      H.useHeldItem(A);
      await H.sleep(3000);
      dHarm = h1 - V.health;
    }
    metrics.splash_harm_damage = Math.round(dHarm * 100) / 100;
    check('splash_harm_hurts', dHarm > 1.0, dHarm, '>1.0');
    // --- splash healing on hurt victim ---
    // NB: the harming section above leaves 0-1 harming potions, and both
    // potion kinds are bare `splash_potion` stacks (only a numeric `potionId`
    // in components), so re-finding "a splash potion" could re-throw harming
    // and the heal delta would read ~0. `clear` first: every splash stack in
    // the inventory is then a healing potion by construction.
    await rc.cmd(`clear ${A_NAME}`);
    await rc.cmd(`give ${A_NAME} minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:healing"}] 2`);
    await H.sleep(900);
    // Same 1-block stance as the harming section (see above for the falloff
    // math): at 3 blocks the splash scale puts the heal near the threshold.
    await rc.cmd(`tp ${A_NAME} 2 201 0`);
    await rc.cmd(`tp ${V_NAME} 3 201 0`);
    await H.sleep(1200);
    await rc.cmd(`damage ${V_NAME} 6 minecraft:generic`);
    await H.sleep(800);
    const heal0 = A.inventory.items().find((i) => i.name === 'splash_potion');
    check('has_heal_potion', !!heal0, !!heal0, true);
    let h2 = V.health;
    let dHeal = 0;
    for (let attempt = 0; attempt < 4 && !(dHeal > 1.0); attempt++) {
      await rc.cmd(`clear ${A_NAME}`);
      await rc.cmd(`give ${A_NAME} minecraft:splash_potion[minecraft:potion_contents={potion:"minecraft:healing"}] 1`);
      await H.sleep(700);
      // Re-stand + re-hurt before every attempt: the damage command's hurt
      // knockback flings the victim off the platform, so without
      // re-teleporting the next attempt throws at thin air (delta 0).
      await rc.cmd(`tp ${A_NAME} 2 201 0`);
      await rc.cmd(`tp ${V_NAME} 3 201 0`);
      await H.sleep(800);
      await rc.cmd(`damage ${V_NAME} 6 minecraft:generic`);
      await H.sleep(800);
      const h = A.inventory.items().find((i) => i.name === 'splash_potion');
      await A.equip(h, 'hand');
      await H.sleep(500);
      await A.lookAt(V.entity.position.offset(0, 1.0, 0));
      await H.sleep(200);
      h2 = V.health;
      H.useHeldItem(A);
      await H.sleep(3000);
      dHeal = V.health - h2;
    }
    metrics.splash_heal_amount = Math.round(dHeal * 100) / 100;
    check('splash_heal_heals', dHeal > 1.0, dHeal, '>1.0');

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
