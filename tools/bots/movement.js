// movement.js — server-side move validation (vanilla handleMovePlayer port).
// Asserts: (a) normal walking/jumping/ledge-walking/falling is never set back,
// (b) claiming to move into a solid block is set back, (c) falling through a
// server-solid floor the client hasn't received is held server-side.
// "Set back" = the server sends a `position` packet (mineflayer `forcedMove`)
// outside RCON teleports; server truth is read via RCON `data get entity Pos`.
// Usage: node movement.js [host] [port] [rconPort] [rconPass]
const H = require('./lib/harness');

const SCENARIO = 'movement';
const NAME = 'BotMoveA';

function parsePos(s) {
  const m = String(s).match(/\[(-?[\d.]+)d,\s*(-?[\d.]+)d,\s*(-?[\d.]+)d\]/);
  return m ? { x: parseFloat(m[1]), y: parseFloat(m[2]), z: parseFloat(m[3]) } : null;
}

function dist2D(a, b) { return Math.hypot(a.x - b.x, a.z - b.z); }

// Face along (dx, dz) — mineflayer yaw convention (bench.js faceTowards).
function faceDir(bot, dx, dz) {
  const yaw = Math.atan2(-dx, -dz);
  bot.look(yaw, 0, true);
}

// Raw 26.1 `position` write, same shape as mineflayer's physics plugin
// (bot._client.write('position', lastSent)): bypasses client-side prediction
// so the server sees exactly the claimed coordinates.
function rawPos(bot, x, y, z, onGround) {
  bot._client.write('position', {
    x, y, z, yaw: 0, pitch: 0, onGround, time: 0,
    flags: { onGround, hasHorizontalCollision: undefined },
  });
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

    let forcedMoves = 0;
    bot.on('forcedMove', () => { forcedMoves += 1; });

    const serverPos = async () => parsePos(await rc.cmd(`data get entity ${NAME} Pos`));
    const agree = async (tag, hTol, yTol) => {
      await H.sleep(400); // let the last move packet land
      const sp = await serverPos();
      const cp = bot.entity.position;
      const h = sp ? dist2D(sp, cp) : 99;
      const y = sp ? Math.abs(sp.y - cp.y) : 99;
      metrics[`${tag}_server_pos`] = sp ? [sp.x, sp.y, sp.z].map((v) => Math.round(v * 100) / 100) : null;
      metrics[`${tag}_client_pos`] = [cp.x, cp.y, cp.z].map((v) => Math.round(v * 100) / 100);
      check(`${tag}_server_agrees`, sp !== null && h <= hTol && y <= yTol, { h: Math.round(h * 100) / 100, y: Math.round(y * 100) / 100 }, `h<=${hTol} y<=${yTol}`);
    };

    // --- (a1) plain walk: out and back on flat stone, no setbacks ---
    await rc.cmd(`tp ${NAME} -8 201 0`);
    await H.sleep(1000);
    forcedMoves = 0;
    faceDir(bot, 1, 0);
    bot.setControlState('forward', true);
    await H.sleep(3000);
    bot.setControlState('forward', false);
    faceDir(bot, -1, 0);
    bot.setControlState('forward', true);
    await H.sleep(3000);
    bot.setControlState('forward', false);
    check('walk_no_setback', forcedMoves === 0, forcedMoves, 0);
    metrics.walk_forced_moves = forcedMoves;
    await agree('walk', 1.5, 1.0);

    // --- (a2) jump-walk: airborne arcs are never "moved wrongly" ---
    forcedMoves = 0;
    faceDir(bot, 1, 0);
    bot.setControlState('forward', true);
    bot.setControlState('jump', true);
    await H.sleep(2500);
    bot.setControlState('forward', false);
    bot.setControlState('jump', false);
    faceDir(bot, -1, 0);
    bot.setControlState('forward', true);
    bot.setControlState('jump', true);
    await H.sleep(2500);
    bot.setControlState('forward', false);
    bot.setControlState('jump', false);
    check('jump_no_setback', forcedMoves === 0, forcedMoves, 0);
    metrics.jump_forced_moves = forcedMoves;
    await agree('jump', 1.5, 1.5);

    // --- (a3) 10-block fall onto the platform: fast downward deltas pass ---
    await rc.cmd(`tp ${NAME} 8 211 8`);
    await H.sleep(800); // RCON-tp snap settles (its forcedMove is not counted)
    forcedMoves = 0;
    await H.waitFor(() => bot.entity.position.y <= 201.05, { timeout: 12000, interval: 50, label: 'landing' });
    await H.sleep(600);
    check('fall_no_setback', forcedMoves === 0, forcedMoves, 0);
    metrics.fall_forced_moves = forcedMoves;
    await agree('fall', 1.5, 1.5);

    // --- (a4) ledge step-down: 1-block drop mid-walk is not "anything new" ---
    await rc.cmd('fill -15 201 -2 -1 201 2 minecraft:stone');
    await rc.cmd('fill -15 202 -2 -1 203 2 minecraft:air');
    await H.sleep(800);
    await rc.cmd(`tp ${NAME} -10 202 0`);
    await H.sleep(1000);
    forcedMoves = 0;
    faceDir(bot, 1, 0);
    bot.setControlState('forward', true);
    await H.sleep(6000);
    bot.setControlState('forward', false);
    const lx = bot.entity.position.x;
    metrics.ledge_client_x = Math.round(lx * 100) / 100;
    check('ledge_no_setback', forcedMoves === 0, forcedMoves, 0);
    check('ledge_crossed', lx > 5, Math.round(lx * 100) / 100, '>5');
    await agree('ledge', 1.5, 1.5);
    await rc.cmd('fill -15 201 -2 -1 201 2 minecraft:air'); // remove the rig

    // --- (b) into a solid wall: legit steps accepted, wall set back ---
    await rc.cmd('fill 5 201 -2 5 203 2 minecraft:stone');
    await H.sleep(800);
    await rc.cmd(`tp ${NAME} 2 201 0`);
    await H.sleep(1000);
    bot.physicsEnabled = false; // hold the client body still; drive raw claims
    forcedMoves = 0;
    for (const x of [3.0, 4.0, 5.0, 5.5]) {
      rawPos(bot, x, 201, 0, true);
      await H.sleep(250);
    }
    await H.sleep(800);
    const wsp = await serverPos();
    metrics.wall_server_pos = wsp ? [wsp.x, wsp.y, wsp.z] : null;
    metrics.wall_forced_moves = forcedMoves;
    check('wall_set_back', wsp !== null && wsp.x > 2.5 && wsp.x < 4.6, wsp && wsp.x, '2.5<x<4.6');
    check('wall_client_notified', forcedMoves >= 1, forcedMoves, '>=1');
    bot.physicsEnabled = true;
    await rc.cmd('fill 5 201 -2 5 203 2 minecraft:air');
    await rc.cmd(`tp ${NAME} 0 201 0`);
    await H.sleep(1000);

    // --- (c) server-solid box under a stale client: held server-side ---
    // A 2-block pillar is /fill-ed mid-platform AFTER the bot's columns
    // arrived, so the client's local view is stale: its prediction walks
    // into blocks the server knows are solid. The walk runs on solid stone
    // with no holes underfoot, so only the pillar can hold the feet. Vanilla
    // holds the player server-side and notifies with `position`
    // (`forcedMove`); the stale client resolves on its update.
    await rc.cmd('fill -15 200 -15 -1 200 15 minecraft:stone');
    await rc.cmd('fill -15 201 -15 -1 215 15 minecraft:air');
    await H.sleep(800); // let the client see the clean runway
    await rc.cmd('fill -8 201 -1 -8 202 1 minecraft:stone');
    await H.sleep(1200); // server knows the pillar; client view is stale
    await rc.cmd(`tp ${NAME} -13 201 0`);
    await H.sleep(1200); // RCON-tp snap settles (its forcedMove is not counted)
    forcedMoves = 0;
    faceDir(bot, 1, 0);
    bot.setControlState('forward', true);
    await H.sleep(6000);
    bot.setControlState('forward', false);
    const csp = await serverPos();
    const cxp = bot.entity.position;
    metrics.floor_live_server_pos = csp ? [csp.x, csp.y, csp.z].map((v) => Math.round(v * 100) / 100) : null;
    metrics.floor_live_client_pos = [cxp.x, cxp.y, cxp.z].map((v) => Math.round(v * 100) / 100);
    metrics.floor_live_forced_moves = forcedMoves;
    // Server must hold the player ahead of the pillar (west face -8.5 minus
    // the half-width 0.3 → x > -8.9, and short of the pillar → x < -7.5).
    check('floor_live_held', csp !== null && csp.x > -8.9 && csp.x < -7.5 && Math.abs(csp.y - 201) < 1.0, csp && { x: Math.round(csp.x * 100) / 100, y: Math.round(csp.y * 100) / 100 }, 'x in (-8.9,-7.5) y~201');
    // Then through-pillar claims with a frozen client body: every packet must
    // be rejected. The anchor is a fresh tp (-13): vanilla rejects back to
    // the last ACCEPTED position, i.e. where the raw claims started.
    bot.physicsEnabled = false;
    await rc.cmd(`tp ${NAME} -13 201 0`);
    await H.sleep(1200);
    const holdMoves = forcedMoves;
    for (const x of [-7.5, -7.0, -6.5, -6.0]) {
      rawPos(bot, x, 201, 0, true);
      await H.sleep(300);
    }
    await H.sleep(800);
    const fsp = await serverPos();
    metrics.floor_raw_server_pos = fsp ? [fsp.x, fsp.y, fsp.z] : null;
    metrics.floor_raw_forced_moves = forcedMoves - holdMoves;
    check('floor_raw_held', fsp !== null && fsp.x > -13.5 && fsp.x < -11.5, fsp && fsp.x, 'x in (-13.5,-11.5)');
    check('floor_raw_client_notified', forcedMoves - holdMoves >= 1, forcedMoves - holdMoves, '>=1');
    bot.physicsEnabled = true;

    for (const b of bots) b.quit();
    const ok = H.finish(SCENARIO, args, rows, metrics);
    setTimeout(() => process.exit(ok ? 0 : 1), 500);
  } catch (e) { fail(e.stack || e); }
})();
