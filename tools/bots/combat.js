// combat.js — melee: full-cooldown hit, spam, crit (jump attack), knockback
// impulse (victim's own entity_velocity), armor, shield block, axe disable.
// Usage: node combat.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'combat';
const A_NAME = 'BotCbtA';
const V_NAME = 'BotCbtV';

async function face(att, victim) {
  await att.lookAt(victim.entity.position.offset(0, 1.2, 0));
}

function see(att, name) {
  return Object.values(att.entities).find((e) => e.username === name);
}

// Server-side `isUsingItem` as the client sees it: `LIVING_FLAGS` metadata
// index 8 (`DATA_LIVING_ENTITY_FLAGS`, `LivingEntity`) bit 0
// handActive / bit 1 usingOffhand, pushed by `SynchedEntityData.set`
// (`LivingEntity`). mineflayer's `bot.usingHeldItem` is NOT a
// usable witness: `inventory.js:74-80` clears it on ANY `entity_status`
// packet — for any entity id — so a nearby mob's status byte inside the
// observation window reads as a dropped block (docs/plan/notes/
// shield-blocking-flake.md). The metadata byte is only rewritten by our own
// raise/stop, so it is the server's state. `null` when the client has not
// seen the entry yet.
function livingFlags(bot) {
  const meta = bot.entity && bot.entity.metadata;
  const flags = meta ? meta[8] : undefined;
  return typeof flags === 'number' ? flags : null;
}

function blockingNow(bot) {
  const flags = livingFlags(bot);
  return flags === null ? null : (flags & 1) === 1;
}

async function resetPositions(rc) {
  await rc.cmd(`tp ${A_NAME} 0 201 0`);
  await rc.cmd(`tp ${V_NAME} 2 201 0`);
  await H.sleep(1200);
}

// Single full-cooldown hit; the sword needs ~625ms between attacks.
async function swingHit(A, V, rc) {
  await face(A, V);
  await H.sleep(1600);
  const h = V.health;
  A.attack(see(A, V_NAME));
  await H.sleep(900);
  return h - V.health;
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const bots = [];
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 300000);
  try {
    const A = await H.spawnBot({ host: args.host, port: args.port, username: A_NAME });
    bots.push(A);
    const V = await H.spawnBot({ host: args.host, port: args.port, username: V_NAME });
    bots.push(V);
    await A.waitForChunksToLoad();
    await V.waitForChunksToLoad();
    await H.setupPlatform(rc, [A_NAME, V_NAME]);
    await H.sleep(1500);
    await rc.cmd('gamerule minecraft:keep_inventory true');
    await rc.cmd('gamerule minecraft:natural_health_regeneration false');
    await rc.cmd(`give ${A_NAME} minecraft:diamond_sword 1`);
    await H.sleep(1000);
    const sword = A.inventory.items().find((i) => i.name.includes('sword'));
    check('attacker_has_sword', !!sword, sword && sword.name, 'diamond_sword');
    await A.equip(sword, 'hand');

    const heal = async () => {
      await rc.cmd(`effect give ${V_NAME} minecraft:instant_health 1 10`);
      await H.sleep(1000);
    };

    // --- full-cooldown diamond sword hit (bare), 3 samples for variance ---
    await resetPositions(rc);
    const plains = [];
    for (let i = 0; i < 3; i++) {
      await heal();
      await resetPositions(rc);
      plains.push(await swingHit(A, V, rc));
    }
    const dFull = Math.max(...plains);
    metrics.plain_hits = plains.map((d) => Math.round(d * 100) / 100);
    metrics.full_damage = Math.round(dFull * 100) / 100;
    check('full_hit_lands', dFull > 1.0, plains.map((d) => d.toFixed(2)), '>1.0');

    // --- spam clicking: 5 fast hits ---
    await heal();
    await resetPositions(rc);
    await face(A, V);
    const h1 = V.health;
    for (let i = 0; i < 5; i++) {
      A.attack(see(A, V_NAME));
      await H.sleep(120);
    }
    await H.sleep(1000);
    const dSpam = h1 - V.health;
    metrics.spam_damage = Math.round(dSpam * 100) / 100;
    check('spam_deals_damage', dSpam >= dFull - 2.5, dSpam, `>=${(dFull - 2.5).toFixed(2)}`);

    // --- crit: tp attacker +0.5 up, strike mid-fall ---
    // vanilla canCriticalAttack: fallDistance>0, not on ground, not sprinting,
    // cooldown full. tp resets fall distance; a 0.5 hop gives ~5 falling ticks.
    await resetPositions(rc);
    const crits = [];
    for (let i = 0; i < 4; i++) {
      await heal();
      await resetPositions(rc);
      await face(A, V);
      await H.sleep(1600); // full cooldown before the hop
      const h = V.health;
      await rc.cmd(`tp ${A_NAME} 0 201.5 0`);
      await H.sleep(180); // now falling (fallDistance>0, off ground)
      A.attack(see(A, V_NAME));
      await H.sleep(900);
      crits.push(h - V.health);
    }
    const dCrit = Math.max(...crits);
    metrics.crit_hits = crits.map((d) => Math.round(d * 100) / 100);
    metrics.crit_damage = Math.round(dCrit * 100) / 100;
    check('crit_beats_normal', dCrit > dFull, { critMax: dCrit, plainMax: dFull, hits: crits.map((d) => d.toFixed(2)) }, 'critMax>plainMax');

    // --- knockback: victim's own entity_velocity impulse ---
    await heal();
    await resetPositions(rc);
    await face(A, V);
    await H.sleep(1800);
    const kbP = new Promise((res) => {
      const to = setTimeout(() => res(null), 3000);
      const onV = (p) => {
        if (p.entityId === V.entity.id) { clearTimeout(to); V._client.off('entity_velocity', onV); res(p.velocity); }
      };
      V._client.on('entity_velocity', onV);
    });
    A.attack(see(A, V_NAME));
    const kbVel = await kbP;
    const kbSpeed = kbVel ? Math.sqrt(kbVel.x ** 2 + kbVel.y ** 2 + kbVel.z ** 2) : 0;
    metrics.knockback_impulse = kbVel ? Math.round(kbSpeed * 1000) / 1000 : null;
    metrics.knockback_bps = kbVel ? Math.round(kbSpeed * 20 * 100) / 100 : null;
    // Melee vector at 4 dp for the slot↔oracle 1e-4 comparison; vanilla's
    // `LivingEntity.knockback` y-fold is `min(0.4, dy/2 + 0.4)` over the
    // standing delta -0.0784 → 0.3608 (kb_diff.js baseline).
    metrics.knockback_y = kbVel ? Math.round(kbVel.y * 10000) / 10000 : null;
    metrics.knockback_z = kbVel ? Math.round(kbVel.z * 10000) / 10000 : null;
    check('knockback_impulse', kbVel !== null && kbSpeed > 0.2, kbVel && kbSpeed.toFixed(3), 'speed>0.2 (blocks/tick)');
    check('melee_knockback_y', kbVel !== null && Math.abs(kbVel.y - 0.3608) < 1e-3,
      kbVel && Math.round(kbVel.y * 10000) / 10000, '0.3608 (vanilla y-fold)');

    // --- arrow knockback: full-charge shot, victim's entity_velocity ---
    // Vanilla leaves projectile `hurtMarked` set at hit time (no
    // `Player.causeExtraKnockback`) and `ServerEntity.sendChanges`
    // (ServerEntity) flushes it at the NEXT entity sync after
    // ONE `travelInAir` decay: oracle kb_diff sends (0, 0.2752, 0.2184) —
    // y = (0.3608 - 0.08) * 0.98, z = 0.4 * 0.6 * 0.91. The arrow's own
    // shot spread (Projectile `random.triangle`) makes x noise on
    // both servers, so the speed (magnitude) is the stable 1e-4 compare.
    await heal();
    await resetPositions(rc);
    await rc.cmd(`tp ${A_NAME} 0.5 201 0.5`);
    await rc.cmd(`tp ${V_NAME} 0.5 201 8.5`);
    await H.sleep(1400);
    await rc.cmd(`give ${A_NAME} minecraft:bow 1`);
    await rc.cmd(`give ${A_NAME} minecraft:arrow 4`);
    await H.sleep(800);
    const bow = A.inventory.items().find((i) => i.name === 'bow');
    check('attacker_has_bow', !!bow, bow && bow.name, 'bow');
    await A.equip(bow, 'hand');
    await A.lookAt(V.entity.position.offset(0, 1.4, 0));
    await H.sleep(300);
    const akbP = new Promise((res) => {
      const to = setTimeout(() => res(null), 5000);
      const onV = (p) => {
        if (p.entityId === V.entity.id) { clearTimeout(to); V._client.off('entity_velocity', onV); res(p.velocity); }
      };
      V._client.on('entity_velocity', onV);
    });
    A.activateItem(false);
    await H.sleep(1500);
    A.deactivateItem();
    const akbVel = await akbP;
    await H.sleep(500);
    const akbSpeed = akbVel ? Math.sqrt(akbVel.x ** 2 + akbVel.y ** 2 + akbVel.z ** 2) : 0;
    const r4 = (v) => Math.round(v * 10000) / 10000;
    metrics.arrow_knockback_impulse = akbVel ? r4(akbSpeed) : null;
    metrics.arrow_knockback_y = akbVel ? r4(akbVel.y) : null;
    metrics.arrow_knockback_z = akbVel ? r4(akbVel.z) : null;
    check('arrow_knockback_lands', akbVel !== null && akbSpeed > 0.2, akbVel && akbSpeed.toFixed(4), 'speed>0.2 (blocks/tick)');
    check('arrow_knockback_y', akbVel !== null && Math.abs(akbVel.y - 0.2752) < 1e-3,
      akbVel && r4(akbVel.y), '0.2752 (vanilla once-decayed y)');
    check('arrow_knockback_pushes_along_flight', akbVel !== null && akbVel.z > 0.2,
      akbVel && r4(akbVel.z), '>0.2 (+z flight)');
    // Back to the sword for the armor/shield sections.
    const sword2 = A.inventory.items().find((i) => i.name.includes('sword'));
    await A.equip(sword2, 'hand');

    // --- armor reduces damage ---
    await rc.cmd(`give ${V_NAME} minecraft:diamond_helmet 1`);
    await rc.cmd(`give ${V_NAME} minecraft:diamond_chestplate 1`);
    await rc.cmd(`give ${V_NAME} minecraft:diamond_leggings 1`);
    await rc.cmd(`give ${V_NAME} minecraft:diamond_boots 1`);
    await H.sleep(1000);
    for (const [item, dest] of [
      [V.inventory.items().find((i) => i.name === 'diamond_helmet'), 'head'],
      [V.inventory.items().find((i) => i.name === 'diamond_chestplate'), 'torso'],
      [V.inventory.items().find((i) => i.name === 'diamond_leggings'), 'legs'],
      [V.inventory.items().find((i) => i.name === 'diamond_boots'), 'feet']
    ]) await V.equip(item, dest);
    await H.sleep(500);
    await heal();
    await resetPositions(rc);
    const dArm = await swingHit(A, V, rc);
    metrics.armored_damage = Math.round(dArm * 100) / 100;
    check('armor_reduces_damage', dArm < dFull, { armored: dArm, bare: dFull }, 'armored<bare');

    // --- shield blocks sword hit ---
    await rc.cmd(`give ${V_NAME} minecraft:shield 1`);
    await H.sleep(800);
    const shield = V.inventory.items().find((i) => i.name === 'shield');
    await V.equip(shield, 'off-hand');
    await heal();
    await resetPositions(rc);
    await face(A, V);
    await V.lookAt(A.entity.position.offset(0, 1.2, 0));
    V.activateItem(true);
    // Read the raise off the server's own `LIVING_FLAGS` byte instead of the
    // bot's `usingHeldItem` (see `blockingNow`): the flag lands in the same
    // tick's `set_entity_data`, so poll rather than assume one frame.
    let blocking = null;
    try {
      blocking = await H.waitFor(() => blockingNow(V), { timeout: 4000, interval: 50, label: 'shield raise' });
    } catch (_) { blocking = null; }
    metrics.victim_blocking_flags = livingFlags(V);
    check('victim_blocking', blocking === true, blocking === null ? livingFlags(V) : blocking, true);
    await H.sleep(1400);
    const h4 = V.health;
    A.attack(see(A, V_NAME));
    await H.sleep(900);
    const dShield = h4 - V.health;
    metrics.shielded_damage = Math.round(dShield * 100) / 100;
    check('shield_blocks_damage', dShield < 1.0, dShield, '<1.0');
    V.deactivateItem();

    // --- axe disables shield ---
    await rc.cmd(`give ${A_NAME} minecraft:diamond_axe 1`);
    await H.sleep(800);
    const axe = A.inventory.items().find((i) => i.name.includes('axe'));
    await A.equip(axe, 'hand');
    await heal();
    await resetPositions(rc);
    await face(A, V);
    await V.lookAt(A.entity.position.offset(0, 1.2, 0));
    V.activateItem(true);
    await H.sleep(1500);
    const h5 = V.health;
    A.attack(see(A, V_NAME));
    await H.sleep(900);
    metrics.axe_vs_shield_damage = Math.round((h5 - V.health) * 100) / 100;
    // `BlocksAttacks.disable` → `stopUsingItem`, so the server clears
    // handActive (`BlocksAttacks`). Same server-state read as the
    // raise: `usingHeldItem` only ever lies in the "false" direction.
    const stillBlocking = blockingNow(V);
    metrics.axe_shield_flags = livingFlags(V);
    metrics.shield_disabled = stillBlocking === false ? 1 : 0;
    check('axe_disables_shield', stillBlocking === false, stillBlocking, false);
    V.deactivateItem();

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
