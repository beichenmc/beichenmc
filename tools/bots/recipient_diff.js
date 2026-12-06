// recipient_diff.js — which connection receives which velocity, explosion and
// damage packets for a PLAYER victim, per hit source. Three real clients (an
// attacker A, a victim V and a watcher W) stand on the flat platform; each
// scenario makes one hit and records, per client, the packets that name the
// victim (or an explosion's player knockback, or a hook pull). The same script
// runs against the 26.3 vanilla oracle and our server; the two outputs are
// compared with `diff`, so a missing or extra recipient shows up.
//
//   BEICHEN_BOT_PROTOCOL=26.3 node recipient_diff.js <host> <port> <rconPort> <rconPass> > out.json
// Optionally append scenario names (for example `tnt fireball`) to run only those rows.
// BEICHEN_RECIPIENT_TRACE=1 logs damage sources, entity types and explosion centres on stderr.
//
// Scenarios: melee (sword), arrow (full-charge bow), tnt (fuse-30 TNT two blocks from V), rod (cast until the bobber
// catches something, then reel), wind_charge (thrown at V), trident (thrown at V), snowball (thrown at V), sweep (sword
// hit on V with W one block off, so the sweep reaches W), fireball, mace (smash from 2 blocks up), tnt_far (the tnt blast with
// V 6 blocks out, alive), creeper (ignited creeper, V 4 blocks out, alive). `tnt` keeps the lethally hit V dead
// until recording ends, so the respawn request cannot race the explosion's velocity packets.
// Recorded kinds, keyed by the recipient's role:
//   vel:<role>           entity_velocity whose entity is <role> (A, V, W; `other` dropped)
//   explosion:kb=0|1     explosion packet, with or without a player knockback vector
//   damage:<role>        damage_event naming <role>
//   hurt:<role>          hurt_animation naming <role>
//   status<code>:<role>  entity_status (2 = hurt, 31 = hook pull) on <role>
const H = require('./lib/harness');

const A_NAME = 'RcpA';
const V_NAME = 'RcpV';
const W_NAME = 'RcpW';
const WINDOW_MS = 1800;

const TRACE = process.env.BEICHEN_RECIPIENT_TRACE === '1';
const sleep = H.sleep;

function roleOf(id, ids) {
  if (id === ids.A) return 'A';
  if (id === ids.V) return 'V';
  if (id === ids.W) return 'W';
  return 'other';
}

function attachRecorder(bot, role, rec, ids) {
  const bump = (k) => {
    if (!rec.recording) return;
    rec.counts[role][k] = (rec.counts[role][k] || 0) + 1;
  };
  const client = bot._client;
  client.on('packet', (data, meta) => {
    if (meta && rec.recording) rec.names.add(meta.name);
  });
  client.on('entity_velocity', (p) => {
    const r = roleOf(p.entityId, ids);
    if (r !== 'other') bump(`vel:${r}`);
  });
  client.on('explosion', (p) => {
    bump(`explosion:kb=${p.playerKnockback ? 1 : 0}`);
    if (TRACE && rec.recording && role === 'A') console.error(`explosion packet: ${JSON.stringify(p)}`);
  });
  client.on('damage_event', (p) => {
    bump(`damage:${roleOf(p.entityId, ids)}`);
    if (TRACE && rec.recording && role === 'A') {
      const entity = bot.entities[p.entityId];
      console.error(`damage packet: ${JSON.stringify(p)} (${entity?.name}, ${entity?.position})`);
    }
  });
  client.on('hurt_animation', (p) => {
    bump(`hurt:${roleOf(p.entityId, ids)}`);
  });
  client.on('entity_status', (p) => {
    if (p.entityStatus === 31 || p.entityStatus === 2) {
      bump(`status${p.entityStatus}:${roleOf(p.entityId, ids)}`);
    }
  });
}

function lookAtChest(bot, target) {
  return bot.lookAt(target.entity.position.offset(0, 1.2, 0));
}

async function equipGive(rc, bot, item, name) {
  await rc.cmd(`give ${bot.username} minecraft:${item} 1`);
  await sleep(600);
  const it = bot.inventory.items().find((i) => i.name === name);
  if (it) await bot.equip(it, 'hand');
  await sleep(300);
}

async function reset(rc, bots) {
  // A fireball, creeper or TNT blast with mob griefing destroys platform cells and leaves fire where they were: a bot
  // that stands over a hole burns for the rest of the process (its Fire ticks reset every tick in the fire, so the
  // countdown never runs out). setupPlatform builds the platform once per process, so every scenario restores it here.
  await rc.cmd('kill @e[type=!player]');
  await rc.cmd('fill -15 200 -15 15 200 15 minecraft:stone');
  await rc.cmd('fill -15 201 -15 15 215 15 minecraft:air');
  await rc.cmd(`clear ${A_NAME}`);
  await rc.cmd(`clear ${V_NAME}`);
  await rc.cmd(`clear ${W_NAME}`);
  await rc.cmd(`tp ${A_NAME} -5.5 201 0.5`);
  await rc.cmd(`tp ${V_NAME} 2.5 201 0.5`);
  await rc.cmd(`tp ${W_NAME} 4.5 201 -3.5`);
  await sleep(1200);
  // Every scenario starts with the three clients standing on the platform. A client that is not there
  // (the spawn tp raced the bot's join, or it fell in the void) makes the window measure fall damage.
  for (const bot of bots) {
    if (Math.abs(bot.entity.position.y - 201) > 1.5) throw new Error(`${bot.username} not on platform: ${bot.entity.position}`);
  }
  await settle(rc, bots);
}

// A player keeps Health, Fire (remaining burn ticks) and FallDistance across a join, and the previous process's last
// scenario (tnt, creeper, fireball, mace) leaves them hurt, burning or mid-fall. Those hits land in the next
// process's first window (the melee row, a fall or fire damage_event on A, a victim already at 2 HP that dies to the
// hit), so every scenario starts from full health with no burn: heal, wait a second, and repeat until no bot loses
// health (a burning bot loses 1 per second).
async function settle(rc, bots) {
  const deadline = Date.now() + 20000;
  for (;;) {
    // A dead bot respawns by itself (mineflayer's `respawn` option is on); the tp below places it again.
    for (const n of [A_NAME, V_NAME, W_NAME]) await rc.cmd(`effect give ${n} minecraft:instant_health 1 200 true`);
    await sleep(1500);
    if (bots.every((b) => b.health === 20)) break;
    if (Date.now() > deadline) {
      throw new Error(`bots not at full health: ${bots.map((b) => `${b.username}=${b.health}`).join(' ')}`);
    }
  }
  await rc.cmd(`tp ${A_NAME} -5.5 201 0.5`);
  await rc.cmd(`tp ${V_NAME} 2.5 201 0.5`);
  await rc.cmd(`tp ${W_NAME} 4.5 201 -3.5`);
  await sleep(600);
  for (const bot of bots) {
    if (Math.abs(bot.entity.position.y - 201) > 1.5) throw new Error(`${bot.username} not on platform after settle: ${bot.entity.position}`);
  }
}

async function scenarioMelee(rc, [A, V], rec) {
  await rc.cmd(`tp ${A_NAME} 1.5 201 0.5`);
  await sleep(300);
  await equipGive(rc, A, 'diamond_sword', 'diamond_sword');
  await lookAtChest(A, V);
  await sleep(1200);
  rec.recording = true;
  A.attack(V.entity);
  await sleep(WINDOW_MS);
  rec.recording = false;
}

async function scenarioArrow(rc, [A, V], rec) {
  await equipGive(rc, A, 'bow', 'bow');
  await rc.cmd(`give ${A_NAME} minecraft:arrow 4`);
  await sleep(600);
  await lookAtChest(A, V);
  await sleep(400);
  rec.recording = true;
  A.activateItem();
  await sleep(1300);
  A.deactivateItem();
  await sleep(WINDOW_MS);
  rec.recording = false;
}

async function scenarioTnt(rc, bots, rec) {
  // The velocity tail and ClientboundRespawn can otherwise race on the socket, on either server.
  const respawners = bots.map((bot) => bot.respawn);
  for (const bot of bots) bot.respawn = () => {};
  try {
    rec.recording = true;
    await rc.cmd('summon minecraft:tnt 0.5 201 0.5 {fuse:30s}');
    await sleep(WINDOW_MS + 2000);
  } finally {
    rec.recording = false;
    bots.forEach((bot, i) => {
      bot.respawn = respawners[i];
      if (!bot.isAlive) bot.respawn();
    });
  }
  await H.waitFor(() => bots.every((bot) => bot.isAlive), { label: 'TNT victims respawned' });
}

// The same blast with V 6 blocks out: TNT damage falls to about 10 there, so V lives and its push is the living-victim push.
async function scenarioTntFar(rc, bots, rec) {
  await rc.cmd(`tp ${V_NAME} 6.5 201 0.5`);
  await sleep(300);
  await scenarioTnt(rc, bots, rec);
}

// A creeper blast (`Creeper.explodeCreeper`, radius 3): an ignited, stationary creeper with V 4 blocks out, so V lives.
async function scenarioCreeper(rc, _bots, rec) {
  await rc.cmd(`tp ${V_NAME} 4.5 201 0.5`);
  await sleep(300);
  rec.recording = true;
  await rc.cmd('summon minecraft:creeper 0.5 201 0.5 {ignited:1b,Fuse:10s,NoAI:1b}');
  await sleep(WINDOW_MS + 1500);
  rec.recording = false;
}

async function scenarioRod(rc, [A, V], rec) {
  await equipGive(rc, A, 'fishing_rod', 'fishing_rod');
  await rc.cmd(`tp ${A_NAME} -0.5 201 0.5`);
  await sleep(300);
  await lookAtChest(A, V);
  await sleep(400);
  rec.recording = true;
  for (let cast = 0; cast < 3; cast++) {
    H.useHeldItem(A);
    let hooked = false;
    for (let t = 0; t < 30 && !hooked; t++) {
      await sleep(100);
      hooked = (rec.counts.A['status31:other'] || 0) > 0;
    }
    H.useHeldItem(A); // reel in: a caught entity is pulled on status 31
    if (hooked) break;
    await sleep(800);
  }
  await sleep(WINDOW_MS);
  rec.recording = false;
}

async function scenarioWindCharge(rc, [A, V], rec) {
  await rc.cmd(`tp ${A_NAME} -1.5 201 0.5`);
  await sleep(300);
  await equipGive(rc, A, 'wind_charge', 'wind_charge');
  await lookAtChest(A, V);
  await sleep(400);
  rec.recording = true;
  H.useHeldItem(A);
  await sleep(WINDOW_MS);
  rec.recording = false;
}

async function scenarioTrident(rc, [A, V], rec) {
  await rc.cmd(`tp ${A_NAME} -0.5 201 0.5`);
  await sleep(300);
  await equipGive(rc, A, 'trident', 'trident');
  await lookAtChest(A, V);
  await sleep(400);
  rec.recording = true;
  A.activateItem();
  await sleep(1000);
  A.deactivateItem();
  await sleep(WINDOW_MS);
  rec.recording = false;
}

async function scenarioSnowball(rc, [A, V], rec) {
  await equipGive(rc, A, 'snowball', 'snowball');
  await lookAtChest(A, V);
  await sleep(400);
  rec.recording = true;
  H.useHeldItem(A);
  await sleep(WINDOW_MS);
  rec.recording = false;
}

// A sword sweep (`Player.attack`, Player): the attacked victim's neighbour W, one block off, takes the
// sweep damage and its knockback.
async function scenarioSweep(rc, [A, V, W], rec) {
  await rc.cmd(`tp ${A_NAME} 1.5 201 0.5`);
  await rc.cmd(`tp ${W_NAME} 3.5 201 0.5`);
  await sleep(300);
  await equipGive(rc, A, 'diamond_sword', 'diamond_sword');
  await lookAtChest(A, V);
  await sleep(1200);
  rec.recording = true;
  A.attack(V.entity);
  await sleep(WINDOW_MS);
  rec.recording = false;
}
// A mace smash (`MaceItem.hurtEnemy`, MaceItem): A falls onto V from 2 blocks up, so the fall distance is
// past the smash threshold and the hit carries the mace's extra knockback and the player's own motion packet.
async function scenarioMace(rc, [A, V], rec) {
  await equipGive(rc, A, 'mace', 'mace');
  await rc.cmd(`tp ${A_NAME} 1.5 203.5 0.5`);
  await lookAtChest(A, V);
  await sleep(550);
  rec.recording = true;
  A.attack(V.entity);
  await sleep(WINDOW_MS);
  rec.recording = false;
}
// A ghast-style fireball flies at V from two blocks off; its explosion pushes V and the others (`Fireball` NBT: `Motion`,
// `power`; `ServerExplosion`).
async function scenarioFireball(rc, [A, V], rec) {
  await rc.cmd(`tp ${A_NAME} -5.5 201 0.5`);
  // A colliding, indestructible but non-solid-render floor keeps random contact fire off V
  // (Blocks, ServerExplosion). Griefing stays on; the seeded world
  // differential compares actual fire placement separately.
  await rc.cmd('fill 0 200 -2 5 200 2 minecraft:barrier');
  await sleep(300);
  await lookAtChest(A, V);
  await sleep(400);
  rec.recording = true;
  await rc.cmd('summon minecraft:fireball 6.5 201.5 0.5 {Motion:[-0.5d,0.0d,0.0d],power:[-0.1d,0.0d,0.0d]}');
  await sleep(WINDOW_MS + 1500);
  rec.recording = false;
}


(async () => {
  const args = H.parseArgs();
  const selected = process.argv.slice(6);
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  // A tracked mob at ground level can broadcast burn events from well below the blast.
  await rc.cmd('gamerule minecraft:spawn_mobs false');
  await rc.cmd('gamerule minecraft:mob_griefing true');
  const names = [A_NAME, V_NAME, W_NAME];
  const bots = [];
  for (const [role, name] of [['A', A_NAME], ['V', V_NAME], ['W', W_NAME]]) {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: name });
    bot.role = role;
    bots.push(bot);
  }
  // The platform is built only after the clients have joined: `tp` needs online players, so built before the
  // spawn, the bots came up at world spawn and fell.
  await H.setupPlatform(rc, names);
  await sleep(1500);
  const ids = {};
  for (const bot of bots) ids[bot.role] = bot.entity.id;
  const rec = { recording: false, names: new Set(), counts: { A: {}, V: {}, W: {} } };
  for (const bot of bots) attachRecorder(bot, bot.role, rec, ids);

  const scenarios = [
    ['melee', scenarioMelee],
    ['arrow', scenarioArrow],
    ['tnt', scenarioTnt],
    ['tnt_far', scenarioTntFar],
    ['creeper', scenarioCreeper],
    ['rod', scenarioRod],
    ['wind_charge', scenarioWindCharge],
    ['trident', scenarioTrident],
    ['snowball', scenarioSnowball],
    ['sweep', scenarioSweep],
    ['fireball', scenarioFireball],
    ['mace', scenarioMace],
  ];
  const out = {};
  for (const [name, fn] of scenarios) {
    if (selected.length && !selected.includes(name)) continue;
    await reset(rc, bots);
    rec.counts = { A: {}, V: {}, W: {} };
    rec.names = new Set();
    await fn(rc, bots, rec);
    out[name] = {};
    for (const r of ['A', 'V', 'W']) {
      out[name][r] = Object.fromEntries(Object.entries(rec.counts[r]).sort());
    }
    console.error(`${name}: ${JSON.stringify(out[name])}`);
    console.error(`${name} packet names: ${[...rec.names].sort().join(' ')}`);
  }
  for (const name of selected) if (!(name in out)) throw new Error(`unknown recipient scenario: ${name}`);
  console.log(JSON.stringify(out, null, 1));
  for (const b of bots) b.quit();
  process.exit(0);
})().catch((e) => {
  console.error('recipient_diff failed:', (e && e.stack) || e);
  process.exit(1);
});
