// consumables.js — golden apple (absorption + regen + health gain),
// cooked beef restores hunger. Hunger is drained via the hunger effect +
// sprint-jumping so bot.consume() is allowed (it refuses at full hunger).
// Usage: node consumables.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'consumables';
const NAME = 'BotEatA';
// Half-extent of the sealed pen built on the harness platform (which is 31x31
// at y=200). The food drain below holds `sprint` + `jump` for seconds and the
// bot drifts while it does: 11 blocks in 5 s, measured 2026-11-26 from an RCON
// `Pos` poll. On a loaded host the client's `set_health` food updates arrive
// late, so `drainFood` keeps jumping (and drifting) after the server-side food
// is already low; an unsealed platform then drops the bot off the edge and the
// golden-apple window opens wherever it landed, inside the world copy's
// leftovers (water, fire, cactus, suffocating blocks). That is the gate's
// race: absorption spends first (`LivingEntity.actuallyHurt`,
// `LivingEntity`) and `AbsorptionMobEffect.applyEffectTick`
// (`AbsorptionMobEffect`) ends the effect the moment the amount
// hits 0, so any damage in the window rejects all three apple checks at once
// (`nextwave35`/`nextwave36`: no effect 21, AbsorptionAmount 0.0f, health
// 11.4 -> 3.4).
const PEN = 6;
const PEN_Y0 = 201;
const PEN_Y1 = 203;

// Sprint-jump in place until bot.food <= target (hunger effect accelerates it).
async function drainFood(bot, rc, target, timeoutMs) {
  bot.setControlState('sprint', true);
  bot.setControlState('jump', true);
  const t0 = Date.now();
  try {
    while (bot.food > target) {
      if (Date.now() - t0 > timeoutMs) throw new Error(`hunger drain timed out (food=${bot.food}, target<=${target})`);
      await H.sleep(250);
    }
  } finally {
    bot.setControlState('sprint', false);
    bot.setControlState('jump', false);
  }
}

/// Walls three blocks high (jump height is 1.25 blocks, and the bot carries no
/// blocks to pillar with) around a 13x13 interior, cleared to air first so the
/// pen is the same whatever an earlier scenario left on this spot.
async function buildPen(rc) {
  const s = `-${PEN}`;
  await rc.cmds([
    `fill ${s} ${PEN_Y0} ${s} ${PEN} ${PEN_Y1} ${PEN} minecraft:air`,
    `fill ${s} ${PEN_Y0} ${s} ${s} ${PEN_Y1} ${PEN} minecraft:stone`,
    `fill ${PEN} ${PEN_Y0} ${s} ${PEN} ${PEN_Y1} ${PEN} minecraft:stone`,
    `fill ${s} ${PEN_Y0} ${s} ${PEN} ${PEN_Y1} ${s} minecraft:stone`,
    `fill ${s} ${PEN_Y0} ${PEN} ${PEN} ${PEN_Y1} ${PEN} minecraft:stone`,
  ]);
}

async function clearPen(rc) {
  const s = `-${PEN}`;
  await rc.cmd(`fill ${s} ${PEN_Y0} ${s} ${PEN} ${PEN_Y1} ${PEN} minecraft:air`);
}

/// Put the bot back on the pen's centre so the measurement window is anchored
/// to the platform, not to where the drain left it.
async function anchor(rc) {
  await rc.cmd(`tp ${NAME} 0.5 ${PEN_Y0} 0.5`);
  await H.sleep(300);
}

/// Server-side float (`data get entity <name> <key>` prints `N.NNf`).
async function serverFloat(rc, key) {
  const s = String(await rc.cmd(`data get entity ${NAME} ${key}`));
  const m = s.match(/: ([-0-9.]+)f?$/);
  return m ? parseFloat(m[1]) : null;
}

/// `data get entity <name> active_effects` — the server's own effect list, the
/// authority the client's map is only a projection of.
async function serverEffects(rc) {
  return String(await rc.cmd(`data get entity ${NAME} active_effects`));
}

/// Poll `fn` until it returns something truthy or `ms` runs out.
async function poll(ms, fn) {
  const t0 = Date.now();
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() - t0 > ms) return null;
    await H.sleep(150);
  }
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 300000);
  let done = false;
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    bots.push(bot);
    await bot.waitForChunksToLoad();
    await H.setupPlatform(rc, [NAME]);
    await buildPen(rc);
    await H.sleep(1500);
    // Natural regeneration stays OFF for the apple window: the check below is
    // the GOLDEN APPLE's Regeneration II, which is independent of this gamerule,
    // and with it on the food-driven heals refill the `damage 6` before the
    // window opens ~half the time (`FoodData.tick`'s saturated branch heals
    // `saturation/6` every 10 ticks, `FoodData`), so a full-health
    // bot has nothing to heal and the check flaked on its own. Restored for the
    // beef phase so the scenario leaves the gamerule as it found it.
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    await rc.cmd(`give ${NAME} minecraft:golden_apple 2`);
    await rc.cmd(`give ${NAME} minecraft:cooked_beef 3`);
    await rc.cmd(`effect give ${NAME} minecraft:hunger 60 30`);
    await rc.cmd(`damage ${NAME} 6 minecraft:generic`);

    // --- golden apple ---
    await drainFood(bot, rc, 19, 60000);
    await anchor(rc);
    const food0 = bot.food;
    const hp0 = await serverFloat(rc, 'Health');
    metrics.pre_food = food0;
    metrics.pre_health = hp0 === null ? null : Math.round(hp0 * 100) / 100;
    const gap = bot.inventory.items().find((i) => i.name === 'golden_apple');
    check('has_gap', !!gap, !!gap, true);
    await bot.equip(gap, 'hand');
    // Let the equip's click-window syncs land BEFORE consume() creates its
    // completion task: mineflayer resolves consume() on any heldItemChanged
    // whose type/count differ from its stale `previousHeldItem`, so trailing
    // equip syncs arriving mid-consume resolve it in ~50ms while the server
    // still runs the 32-tick eat (verified: server sent entity-status 9 at
    // +1.6s and applied the effects, but the script had already read at +1.5s).
    await H.sleep(1500);
    await bot.consume();
    // `consume()` resolves on the entity-status-9 finish packet (vanilla sends
    // it before the effect/consume applies that same tick), and the client's
    // effect map only holds what its own connection delivered. Wait for the
    // SERVER to hold both effects and for the client's map to catch up, instead
    // of reading after a fixed sleep (a loaded host stretched the 1.5 s sleep
    // beyond the effects' arrival and made the client-side row flap).
    const serverFx = await poll(10000, async () => {
      const s = await serverEffects(rc);
      return /minecraft:absorption/.test(s) && /minecraft:regeneration/.test(s) ? s : null;
    });
    // `data get` prints the value inside a sentence ("… entity data: 4.0f");
    // keep the whole line as the metric so the baseline diff compares like
    // with like (it normalizes the `4.0f`/`4f` float suffix).
    const absorbRaw = String(await rc.cmd(`data get entity ${NAME} AbsorptionAmount`));
    const absorbAmt = Number((absorbRaw.match(/: ([-0-9.]+)f?$/) || [])[1] ?? NaN);
    await poll(4000, () => (Object.values(bot.entity.effects).some((e) => e.id === 21) ? true : null));
    const fx = bot.entity.effects;
    const hasAbs = Object.values(fx).some((e) => e.id === 21); // Absorption
    const hasRegen = Object.values(fx).some((e) => e.id === 9); // Regeneration
    check('gap_absorption_effect', hasAbs, JSON.stringify(fx), 'effect 21');
    check('gap_regen_effect', hasRegen, JSON.stringify(fx), 'effect 9');
    metrics.absorption_after_gap = absorbRaw.trim();
    check('gap_absorption_amount', absorbAmt > 0, absorbRaw.trim(), '>0');
    // Health is the server's, not the client's: the client snapshot lags a
    // loaded tick. The pen guarantees nothing hurts the bot in this window, so
    // `RegenerationMobEffect` (`RegenerationMobEffect`) must heal.
    const hpBefore = await serverFloat(rc, 'Health');
    await H.sleep(5000); // let regen tick (Regeneration II: one heal per 25 ticks)
    const hpAfter = await serverFloat(rc, 'Health');
    metrics.health_after_gap = hpAfter === null ? null : Math.round(hpAfter * 100) / 100;
    check(
      'gap_regen_heals',
      hpBefore !== null && hpAfter !== null && hpAfter > hpBefore,
      { after: hpAfter, before: hpBefore },
      'after>before',
    );
    if (!hasAbs && serverFx === null) {
      // Leave a diagnosable trace in the gate log instead of a bare FAIL: the
      // effects never reached the server at all, so this is not a state race.
      metrics.apple_effects_never_applied = true;
    }

    // --- cooked beef restores hunger ---
    await rc.cmd('gamerule minecraft:natural_health_regeneration true');
    await anchor(rc);
    await rc.cmd(`effect give ${NAME} minecraft:hunger 40 30`);
    await drainFood(bot, rc, 16, 60000);
    const f1 = await serverFloat(rc, 'foodLevel');
    const beef = bot.inventory.items().find((i) => i.name === 'cooked_beef');
    check('has_beef', !!beef, !!beef, true);
    await bot.equip(beef, 'hand');
    // Same equip-sync settle as the golden-apple path above (the gap consume
    // + regen wait emit inventory syncs whose type/count deltas would
    // otherwise resolve this consume() immediately).
    await H.sleep(1500);
    await bot.consume();
    // The server consume lands at ~+1600ms (`consume_seconds` 1.6s); wait for
    // the server's own food level to climb instead of sampling a fixed delay.
    const f2 = await poll(8000, async () => {
      const v = await serverFloat(rc, 'foodLevel');
      return v !== null && f1 !== null && v > f1 ? v : null;
    });
    metrics.beef_food_gain = f1 === null || f2 === null ? null : f2 - f1;
    check('beef_restores_hunger', f1 !== null && f2 !== null && f2 > f1, { after: f2, before: f1 }, 'after>before');

    done = true;
    await clearPen(rc);
    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) {
    try {
      if (!done) await clearPen(rc);
    } catch (_) { /* the slot is going away anyway */ }
    fail(e.stack || e);
  }
})();
