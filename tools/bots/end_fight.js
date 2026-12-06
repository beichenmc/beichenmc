// end_fight.js — the End dragon fight end to end: bots with an RCON kit
// clear the ten spike crystals, kill the EnderDragon with bows, then the
// exit portal + dragon egg appear. Records the podium geometry (rim layer,
// portal layer, bedrock ring, egg) before and after the kill and, with
// `--oracle host:port:rcon:pass`, compares the inactive podium and the exit
// portal layer against the vanilla oracle's End.
//
// Usage: node end_fight.js [host] [port] [rconPort] [rconPass] [--oracle host:port:rcon:pass]
const fs = require('fs');
const path = require('path');
const zlib = require('zlib');
const H = require('./lib/harness');

const SCENARIO = 'end-fight';
const NAMES = ['BotEndA', 'BotEndB', 'BotEndC'];

function parseOracle() {
  const i = process.argv.indexOf('--oracle');
  if (i < 0) return null;
  const [host, port, rconPort, rconPass] = String(process.argv[i + 1] || '').split(':');
  if (!host || !port || !rconPort) return null;
  return { host, port: Number(port), rconPort: Number(rconPort), rconPass: rconPass || 'oracle' };
}

function findEntity(bot, name) {
  return Object.values(bot.entities).find((e) => e && e.name === name);
}

function entitiesByName(bot, name) {
  return Object.values(bot.entities).filter((e) => e && e.name === name);
}

// Full-draw bow shot at a position, then a short settle so the arrow flies.
async function shootAt(bot, pos) {
  if (!bot.heldItem || bot.heldItem.name !== 'bow') return false;
  await bot.lookAt(pos);
  await H.sleep(120);
  bot.activateItem(false);
  await H.sleep(1500); // full draw (>= 20 ticks)
  bot.deactivateItem();
  return true;
}

// Scan the exit-podium area around (0,*,0):
//  - `rim_y`: the podium layer (any bedrock at (3,0) — the 7x7 ring),
//  - `portal_blocks`: END_PORTAL blocks in the 7x7x(rim_y) footprint (20 on
//    an active portal),
//  - `rim_bedrock`/`base_bedrock`: the rounded 7x7 ring at `rim_y` and the
//    rounded 5x5 base at `rim_y-1`,
//  - `egg`: DRAGON_EGG position (first kill only).
function scanPodium(bot) {
  const out = { rim_y: null, portal_y: null, portal_blocks: 0, rim_bedrock: 0, base_bedrock: 0, egg: null };
  for (let y = 90; y >= 55; y--) {
    const b = bot.blockAt(new H.Vec3(3, y, 0));
    if (b && b.name === 'bedrock') { out.rim_y = y; break; }
  }
  for (let y = 55; y <= 90; y++) {
    for (let x = -3; x <= 3; x++) {
      for (let z = -3; z <= 3; z++) {
        const b = bot.blockAt(new H.Vec3(x, y, z));
        if (!b) continue;
        if (b.name === 'end_portal') {
          out.portal_blocks++;
          if (out.portal_y === null || y < out.portal_y) out.portal_y = y;
        }
        if (b.name === 'dragon_egg') out.egg = { x, y, z };
      }
    }
  }
  if (out.rim_y !== null) {
    for (let x = -3; x <= 3; x++) {
      for (let z = -3; z <= 3; z++) {
        const b = bot.blockAt(new H.Vec3(x, out.rim_y, z));
        const below = bot.blockAt(new H.Vec3(x, out.rim_y - 1, z));
        if (b && b.name === 'bedrock') out.rim_bedrock++;
        if (below && below.name === 'bedrock') out.base_bedrock++;
      }
    }
  }
  return out;
}

// The fresh-world copy may carry a fight .dat that already recorded a kill
// (then vanilla correctly lays no egg). Detect that from the gzip NBT.
function worldHadPreviousKill(rconPort) {
  const slot = Math.round((rconPort - 25700) / 10);
  const p = path.join(__dirname, '..', '..', 'run', 'worlds', `t${slot}`, 'dimensions', 'minecraft', 'the_end', 'data', 'minecraft', 'ender_dragon_fight.dat');
  try {
    const raw = zlib.gunzipSync(fs.readFileSync(p));
    const key = raw.indexOf('previously_killed');
    if (key >= 0 && raw[key + 'previously_killed'.length] === 1) {
      return raw[key + 'previously_killed'.length + 1] === 1;
    }
  } catch (_) { /* no file / not gzip */ }
  return false;
}

async function teleportAndScan(rc, bot, name) {
  await rc.cmd(`execute in minecraft:the_end run tp ${name} 0 80 6`);
  await H.sleep(1500);
  await bot.waitForChunksToLoad();
  // Give the fight tick a moment to build the inactive podium (scanState).
  let scan = null;
  for (let i = 0; i < 20; i++) {
    scan = scanPodium(bot);
    if (scan.rim_y !== null) break;
    await H.sleep(500);
  }
  return scan;
}

(async () => {
  const args = H.parseArgs();
  const oracle = parseOracle();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 900000);
  try {
    for (const n of NAMES) {
      const b = await H.spawnBot({ host: args.host, port: args.port, username: n });
      bots.push(b);
    }
    for (const b of bots) await b.waitForChunksToLoad();
    await rc.cmd('gamerule minecraft:keep_inventory true');
    // The arena spots sit ~30 blocks above the island surface (y≈63) and
    // the dragon-chasing teleports drop bots from higher still; a vanilla
    // fall from there is lethal, so the fight runs without fall damage.
    await rc.cmd('gamerule minecraft:fall_damage false');
    // RCON kit: bows + two stacks of arrows each.
    for (const n of NAMES) {
      await rc.cmd(`give ${n} minecraft:bow 1`);
      await rc.cmd(`give ${n} minecraft:arrow 64`);
      await rc.cmd(`give ${n} minecraft:arrow 64`);
    }
    await H.sleep(1500);
    for (const b of bots) {
      const bow = b.inventory.items().find((i) => i.name === 'bow');
      if (bow) await b.equip(bow, 'hand');
    }
    check('kit_bows', bots.every((b) => b.inventory.items().some((i) => i.name === 'bow')), bots.map((b) => !!b.inventory.items().find((i) => i.name === 'bow')), true);

    // Into the End around the arena.
    const spots = [[0, 92, 8], [8, 92, -8], [-8, 92, -8]];
    for (let i = 0; i < bots.length; i++) {
      await rc.cmd(`execute in minecraft:the_end run tp ${NAMES[i]} ${spots[i][0]} ${spots[i][1]} ${spots[i][2]}`);
    }
    await H.sleep(4000);
    for (const b of bots) await b.waitForChunksToLoad();
    check('in_the_end', bots.every((b) => String(b.game.dimension).includes('the_end')), bots.map((b) => b.game.dimension), 'minecraft:the_end');
    // The bots must survive the fight (dragon charges, breath, fireballs and
    // crystal blasts are lethal to an unarmoured player); a death respawns
    // the bot in the overworld, which would read as "no dragon" below.
    // Resistance V (`amplifier` 4) cancels all non-bypassing damage; the
    // Strength level makes a melee hit on the dragon decisive.
    for (const n of NAMES) {
      await rc.cmd(`effect give ${n} minecraft:resistance infinite 4 true`);
      await rc.cmd(`effect give ${n} minecraft:strength infinite 60 true`);
    }
    const inEnd = (b) => String(b.game.dimension).includes('the_end');

    // The fight creates the dragon once a player is near the arena; scan the
    // inactive podium before touching anything.
    let dragon = null;
    for (let i = 0; i < 60 && !dragon; i++) {
      await H.sleep(500);
      dragon = findEntity(bots[0], 'ender_dragon');
    }
    check('dragon_spawned', !!dragon, dragon ? { x: Math.round(dragon.position.x), y: Math.round(dragon.position.y), z: Math.round(dragon.position.z) } : null, 'entity present');
    const before = await teleportAndScan(rc, bots[0], NAMES[0]);
    metrics.podium_before_kill = before;
    check('inactive_podium_built', !!(before && before.rim_y !== null && before.portal_blocks === 0), before, 'rim bedrock, no END_PORTAL');
    check('inactive_rim_bedrock', !!(before && before.rim_bedrock >= 16), before && before.rim_bedrock, '>=16');
    check('inactive_base_bedrock', !!(before && before.base_bedrock >= 21), before && before.base_bedrock, '>=21');

    // --- crystals first: any crystal heals the dragon 1 HP / 10 ticks ---
    // Each crystal is struck in melee from the top of its spike (inside the
    // iron-bar cage on the caged spikes) — any damage destroys a crystal
    // (`EndCrystal.hurtServer`).
    const crystalsSeen = entitiesByName(bots[0], 'end_crystal').length;
    metrics.crystals_seen = crystalsSeen;
    check('crystals_worldgen', crystalsSeen >= 10, crystalsSeen, '>=10');
    const crystalSpots = entitiesByName(bots[0], 'end_crystal').map((c) => c.position.clone());
    let crystalHits = 0;
    for (const spot of crystalSpots) {
      const bot = bots[crystalHits % bots.length];
      const name = NAMES[crystalHits % bots.length];
      await rc.cmd(`execute in minecraft:the_end run tp ${name} ${(spot.x + 1).toFixed(2)} ${spot.y.toFixed(2)} ${spot.z.toFixed(2)}`);
      let target = null;
      for (let i = 0; i < 20 && !target; i++) {
        await H.sleep(150);
        target = Object.values(bot.entities).find((e) => e && e.name === 'end_crystal' && e.position.distanceTo(spot) < 1.5);
      }
      if (target) {
        await bot.lookAt(target.position.offset(0, 0.5, 0));
        bot.attack(target);
        crystalHits++;
        await H.sleep(400);
      }
    }
    for (const n of NAMES) await rc.cmd(`execute in minecraft:the_end run tp ${n} 0 90 6`);
    await H.sleep(3000);
    const remaining = entitiesByName(bots[0], 'end_crystal').length;
    metrics.crystals_left = remaining;
    metrics.crystal_hits = crystalHits;
    check('crystals_cleared', remaining === 0 && inEnd(bots[0]), { remaining, in_end: inEnd(bots[0]) }, 0);

    // --- the dragon ---
    // Liveness comes from the fight's boss bar (`EnderDragonFight.dragonEvent`,
    // shown to every arena player while the dragon lives, progress =
    // health / 200): the dragon entity itself drops out of a bot's view
    // whenever its flight leaves the tracking range, which must not read as
    // a kill. Every bot must still be in the End for "bar gone" to count.
    const dragonBar = (b) => (b.bossBars || []).find((bar) => /dragon/i.test(String(bar.title)) || /dragon/i.test(JSON.stringify(bar.title)));
    metrics.boss_bar_before_kill = bots.map((b) => !!dragonBar(b));
    check('dragon_boss_bar_shown', bots.some((b) => dragonBar(b)), metrics.boss_bar_before_kill, 'boss bar on an arena player');
    const barHealth = () => {
      for (const b of bots) {
        const bar = dragonBar(b);
        if (bar) return bar.health;
      }
      return null;
    };
    metrics.dragon_bar_start = barHealth();
    // Melee the dragon whenever it comes within reach (perched on the
    // podium or on a strafing pass); arrows otherwise. Bots that drift out
    // of range are regrouped over the podium.
    let hits = 0;
    let shots = 0;
    const killDeadline = Date.now() + 420000;
    let lastRegroup = 0;
    while (Date.now() < killDeadline) {
      if (!bots.every(inEnd)) fail('a bot left the End mid-fight (died?)');
      if (barHealth() === null) break; // boss bar removed: dragon killed
      let acted = false;
      for (const bot of bots) {
        const d = findEntity(bot, 'ender_dragon');
        if (!d) continue;
        if (bot.entity.position.distanceTo(d.position) < 6) {
          bot.attack(d);
          hits++;
          acted = true;
        }
      }
      if (!acted) {
        const shooter = bots[shots % bots.length];
        const d = findEntity(shooter, 'ender_dragon');
        if (d) {
          // Close in above its path, then shoot.
          await rc.cmd(`execute in minecraft:the_end run tp ${NAMES[shots % bots.length]} ${d.position.x.toFixed(1)} ${(d.position.y + 2).toFixed(1)} ${(d.position.z + 3).toFixed(1)}`);
          await H.sleep(120);
          const d2 = findEntity(shooter, 'ender_dragon');
          if (d2 && shooter.entity.position.distanceTo(d2.position) < 6) {
            shooter.attack(d2);
            hits++;
          } else if (d2) {
            await shootAt(shooter, d2.position.offset(0, 0.5, 0));
          }
          shots++;
        } else if (Date.now() - lastRegroup > 5000) {
          for (const n of NAMES) await rc.cmd(`execute in minecraft:the_end run tp ${n} 0 90 6`);
          lastRegroup = Date.now();
        }
      }
      await H.sleep(250);
    }
    metrics.dragon_melee_hits = hits;
    metrics.dragon_shots = shots;
    check('dragon_engaged', hits + shots > 0, { hits, shots }, '>0');

    // setDragonKilled lands after the 200-tick death animation; the boss
    // bar goes with it. All bots must be alive in the End.
    let gone = false;
    for (let i = 0; i < 40 && !gone; i++) {
      await H.sleep(500);
      gone = bots.every(inEnd) && barHealth() === null;
    }
    check('dragon_died', gone, { bar: barHealth(), in_end: bots.map(inEnd) }, true);

    // --- exit portal + egg ---
    let podium = null;
    for (let i = 0; i < 20; i++) {
      podium = await teleportAndScan(rc, bots[0], NAMES[0]);
      if (podium.portal_blocks > 0) break;
    }
    metrics.podium = podium;
    check('exit_portal_blocks', podium && podium.portal_blocks === 20, podium && podium.portal_blocks, 20);
    check('exit_portal_layer_matches_podium', !!(podium && podium.portal_y !== null && before && podium.portal_y === before.rim_y), { portal_y: podium && podium.portal_y, rim_y: before && before.rim_y }, 'equal');
    check('exit_rim_bedrock', podium && podium.rim_bedrock >= 16, podium && podium.rim_bedrock, '>=16');
    check('exit_base_bedrock', podium && podium.base_bedrock >= 21, podium && podium.base_bedrock, '>=21');
    const hadPreviousKill = worldHadPreviousKill(args.rconPort);
    if (!hadPreviousKill) {
      check('dragon_egg_at_pillar_top', !!(podium && podium.egg && podium.egg.x === 0 && podium.egg.z === 0 && podium.portal_y !== null && podium.egg.y === podium.portal_y + 4),
        podium && podium.egg, 'egg at (0, portal_y+4, 0)');
    } else {
      check('dragon_egg_absent_after_previous_kill', !(podium && podium.egg), podium && podium.egg, null);
    }

    // --- oracle diff: the oracle End opens the same fight on first visit
    // (its saved dat has needs_state_scanning=1, previously_killed=0), so it
    // builds the same inactive podium. Compare the geometry. ---
    if (oracle) {
      let obot = null;
      try {
        const orc = H.rconClient(oracle.host, oracle.rconPort, oracle.rconPass);
        obot = await H.spawnBot({ host: oracle.host, port: oracle.port, username: 'BotEndO' });
        await obot.waitForChunksToLoad();
        const op = await teleportAndScan(orc, obot, 'BotEndO');
        metrics.oracle_podium = op;
        if (op && op.rim_y !== null) {
          check('oracle_podium_layer_parity', op.rim_y === before.rim_y, { ours: before.rim_y, oracle: op.rim_y }, 'equal');
          check('oracle_rim_bedrock_parity', op.rim_bedrock === before.rim_bedrock, { ours: before.rim_bedrock, oracle: op.rim_bedrock }, 'equal');
          check('oracle_base_bedrock_parity', op.base_bedrock === before.base_bedrock, { ours: before.base_bedrock, oracle: op.base_bedrock }, 'equal');
          // Active-portal layer: the oracle has no kill, so only the layer is
          // comparable (the portal blocks replace air inside the same ring).
          check('oracle_portal_layer_parity', op.portal_blocks === 0 && podium.portal_y === op.rim_y, { ours_portal_y: podium.portal_y, oracle_rim_y: op.rim_y, oracle_portal_blocks: op.portal_blocks }, 'same layer');
        } else {
          console.log('SKIP oracle_podium_parity (oracle End not reachable/loaded)');
        }
      } catch (e) {
        console.log(`SKIP oracle_podium_parity (oracle unreachable: ${e.message})`);
      } finally {
        if (obot) obot.quit();
      }
    }

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
