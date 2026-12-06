// portal_diff.js — D3/D4 acceptance: nether-portal travel (arrival dimension,
// position and the server-created destination portal), the return trip through
// the linked portal, and the end-portal obsidian platform.
// Usage: node portal_diff.js [host] [port] [rconPort] [rconPass]
// Defaults target the vanilla oracle (127.0.0.1:25590 / RCON 25591 / oracle);
// run it against a slot server and diff with diff-results.js.
//
// The scenario normalises terrain first (like every other diff bot): an
// overworld stone platform at y=200 with a lit 4x5 obsidian frame, and a
// clear pocket + stone floor in the nether at y=99..127 around the arrival
// point, so the server-side `PortalForcer.createPortal` search is
// deterministic on both servers.
//
// Dimension + position probes are server-authoritative
// (`data get entity <name> Dimension|Pos` over RCON). The mineflayer
// `bot.game.dimension` field strips the `minecraft:` prefix (so it never
// equals `minecraft:the_nether` by itself) and a numeric respawn dimension
// the registry has not mapped yet leaves it stale, so it is NOT the wait
// condition; it IS sampled as the metric's client side, but only after the
// bounded wait in `settledClientDim` lets the client's respawn land (the
// RCON flip and the client's packet are independent streams — sampling at
// the flip raced the client). An `execute in <dim> run data get entity
// @e[...]` probe is also NOT level-scoped on vanilla (`EntitySelector`
// iterates every level unless a distance predicate is present — verified
// against 26.1). Destination chunks are pre-loaded with `execute in <dim>
// run forceload add` (vanilla refuses `fill` in unloaded chunks); servers
// without forceload fall back to a bot visit which pulls the same chunks
// through its tracking view.
//
// Creative delay is set to 100 ticks (not 0) for the measured legs: with a
// ~1-tick delay a player standing still inside the arrival portal bounces
// straight back as soon as the 10-tick travel cooldown decays, so arrival
// positions cannot be measured (and a tp into a portal cell while
// `portalCooldown > 0` only REFRESHES the cooldown — `Entity.
// setAsInsidePortal` — which is exactly how a delay-0 bot falls through an
// end portal pad). 100 ticks leaves a 5 s probe window before the bounce.
const H = require('./lib/harness');

const SCENARIO = 'portal-diff';
const NAME = 'BotPortalA';
const OW = 'minecraft:overworld';
const NETHER = 'minecraft:the_nether';
const END = 'minecraft:the_end';

// Frame bottom-left corner (interior x0+1..x0+2, y0+1..y0+3). Far from the
// [-15,15] area the other diff bots share (their fills clear our frame).
const FX = 1000;
const FY = 201;
const FZ = 1000;
// Nether pocket around the scaled arrival (x,z)/8, y <= 127.
const NX = Math.floor((FX + 1.5) / 8);
const NZ = Math.floor((FZ + 0.5) / 8);

const exec = (rc, dim, cmd) => rc.cmd(`execute in ${dim} run ${cmd}`);

// Build a 4x5 obsidian nether-portal frame in `dim` (plane z = z0, opening
// along x) with a cleared interior.
async function buildFrame(rc, dim, x0, y0, z0) {
  await rc.cmds([
    `fill ${x0} ${y0} ${z0} ${x0 + 3} ${y0} ${z0} minecraft:obsidian`,
    `fill ${x0} ${y0 + 4} ${z0} ${x0 + 3} ${y0 + 4} ${z0} minecraft:obsidian`,
    `fill ${x0} ${y0 + 1} ${z0} ${x0} ${y0 + 3} ${z0} minecraft:obsidian`,
    `fill ${x0 + 3} ${y0 + 1} ${z0} ${x0 + 3} ${y0 + 3} ${z0} minecraft:obsidian`,
    `fill ${x0 + 1} ${y0 + 1} ${z0} ${x0 + 2} ${y0 + 3} ${z0} minecraft:air`,
  ].map((c) => `execute in ${dim} run ${c}`));
}

// `/setblock <cell> fire` runs the same set-block path as flint-and-steel
// (`BaseFireBlock.onPlace` → PortalShape.findEmptyPortalShape → portal).
async function lightFrame(rc, dim, x, y, z) {
  await exec(rc, dim, `setblock ${x} ${y} ${z} minecraft:fire`);
}

// Normalize a dimension name to the `minecraft:path` form used by the
// probes (`bot.game.dimension` comes back prefix-stripped).
function normalizeDim(d) {
  if (!d) return d;
  return d.includes(':') ? d : `minecraft:${d}`;
}

// Server-authoritative dimension: `Entity.Dimension` is saved/read as the
// level key (`"minecraft:the_nether"`). A bare name is a player lookup — it
// resolves across levels on vanilla AND our server, which is exactly what a
// dimension probe wants. null while the player is offline/unreadable.
async function probeDim(rc, name) {
  const out = String(await rc.cmd(`data get entity ${name} Dimension`));
  const m = out.match(/"((?:[a-z0-9_.-]+:)?[a-z0-9_./-]+)"/);
  return m ? m[1] : null;
}

// Server-authoritative position: `Entity.position()` → `[x, y, z]d`.
async function probePlayer(rc, name) {
  const out = String(await rc.cmd(`data get entity ${name} Pos`));
  const m = out.match(/\[\s*(-?[\d.eE+\-]+)d?,\s*(-?[\d.eE+\-]+)d?,\s*(-?[\d.eE+\-]+)d?\s*\]/);
  if (!m) return null;
  return { x: parseFloat(m[1]), y: parseFloat(m[2]), z: parseFloat(m[3]) };
}

// Wait until the SERVER reports the player in `dim` (`Entity.Dimension`),
// then report what the client saw. The client field is informational only —
// see the header comment.
//
// The RCON probe and the client's respawn are independent streams: the
// server writes the new `Dimension` and queues `ClientboundRespawnPacket`
// in the same tick, but the RCON reply can be observed BEFORE the bot has
// read and applied that packet, so sampling `bot.game.dimension` at the
// flip is a race — it reads the source dimension on a correct server. Wait,
// bounded, for the client's respawn to land (its dimension becomes the
// target) and sample the settled value; on timeout report what the client
// holds, which is exactly what the metric must catch (a client that never
// switches). The bound is well under the 5 s portal bounce window so the
// arrival position probes still run inside it.
async function waitDim(rc, bot, name, dim, timeout = 30000) {
  const t0 = Date.now();
  let probe = null;
  for (;;) {
    probe = await probeDim(rc, name);
    if (probe === dim) break;
    if (Date.now() - t0 > timeout) {
      throw new Error(
        `timeout waiting for server dimension ${dim} (server=${probe}, client=${normalizeDim(await dimOf(bot))})`);
    }
    await H.sleep(300);
  }
  return { server: probe, client: await settledClientDim(bot, dim) };
}

// Bounded wait for the client's respawn processing of the dimension change.
async function settledClientDim(bot, dim, timeout = 2000) {
  const t0 = Date.now();
  let seen = normalizeDim(await dimOf(bot));
  while (seen !== dim && Date.now() - t0 < timeout) {
    await H.sleep(50);
    seen = normalizeDim(await dimOf(bot));
  }
  return seen;
}

// Atomic dim+position sample: the position is only returned while the
// server dimension matches, so a mid-bounce reading can never poison the
// arrival metrics.
async function probeInDim(rc, name, dim, timeout = 15000) {
  return H.waitFor(async () => {
    if ((await probeDim(rc, name)) !== dim) return null;
    return await probePlayer(rc, name);
  }, { timeout, interval: 250, label: `pos probe in ${dim}` });
}

async function dimOf(bot) {
  return bot.game && bot.game.dimension;
}

// Teleport into a portal cell and wait for the transit. Retries the
// out/in pattern: standing inside a portal while portalCooldown > 0 only
// REFRESHES the cooldown (`Entity.setAsInsidePortal`), so a bot that
// carried a cooldown into the cell (e.g. a previous run ended mid-portal,
// the cooldown rides player NBT) can never trigger — leaving the cell for
// ~12 ticks lets the cooldown reach 0, then the re-entry arms a process.
async function enterPortal(rc, bot, name, sourceDim, targetDim, inCmd, outCmd, timeout = 15000) {
  let lastErr = null;
  for (let attempt = 0; attempt < 3; attempt++) {
    if (attempt > 0) {
      await exec(rc, sourceDim, outCmd);
      await H.sleep(1200);
    }
    await exec(rc, sourceDim, inCmd);
    try {
      return await waitDim(rc, bot, name, targetDim, timeout);
    } catch (e) {
      lastErr = e;
    }
  }
  throw lastErr;
}

// `bot.waitForChunksToLoad` has no timeout and the chunk counter is reset by
// the respawn packet; bound it so a wedged client world cannot hang the run.
async function settleChunks(bot, ms = 9000) {
  await Promise.race([
    bot.waitForChunksToLoad().catch(() => {}),
    H.sleep(ms),
  ]);
}

// Fill in `dim`, retrying while the server reports unloaded positions
// (vanilla: "That position is not loaded"). forceload loads are async on
// vanilla's chunk queue too, so a short retry window is the correct wait.
// "No blocks were filled" is terminal (fill ran; nothing changed — rerun).
async function fillLoaded(rc, dim, cmd, timeout = 45000) {
  const t0 = Date.now();
  let out = '';
  for (;;) {
    out = String(await exec(rc, dim, cmd));
    if (!/not loaded/i.test(out)) return out;
    if (Date.now() - t0 > timeout) return out;
    await H.sleep(750);
  }
}

// `/data get block` reads the block's registry name server-side — the
// deterministic alternative to `bot.blockAt` for cells whose chunk frame
// may lag the write (the client keeps its first chunk copy until a block
// update lands; a stale mid-fill frame is indistinguishable client-side).
// Output envelope matches `data get entity`: `... has the following block
// data: minecraft:nether_portal` (vanilla's own `data get block` only
// serves block entities, so this is a harness extension on our server;
// on the oracle the lookup path falls back to the client read).
async function serverBlock(rc, dim, x, y, z) {
  const out = String(await exec(rc, dim, `data get block ${x} ${y} ${z}`));
  const m = out.match(/block data: ([a-z0-9_:\[\]=,.-]+)/i);
  // Strip the `minecraft:` namespace so server-side names compare equal
  // to the mineflayer fallback names (bare `obsidian` etc.).
  return m ? m[1].replace(/\[[^\]]*\]$/, '').replace(/^minecraft:/, '') : null;
}
// Name probe that works on both servers: our `data get block` extension
// first, then the client world as a fallback (oracle has no extension;
// chunk data there is trustworthy because the pocket is forceloaded and
// every fill is verified before travel).
async function blockName(rc, bot, dim, x, y, z) {
  const s = await serverBlock(rc, dim, x, y, z);
  if (s) return s;
  const b = bot.blockAt(new H.Vec3(x, y, z));
  return b && b.name;
}

// `forceload add` in `dim` over the inclusive block-column box. Returns true
// when the server accepted the command; "already force loaded" also counts.
async function forceloadArea(rc, dim, x0, z0, x1, z1) {
  const out = String(await exec(rc, dim, `forceload add ${x0} ${z0} ${x1} ${z1}`));
  return !/unknown|error|usage/i.test(out);
}

(async () => {
  const args = H.parseArgs();
  const rc = H.rconClient(args.host, args.rconPort, args.rconPass);
  const { rows, check } = H.checks();
  const metrics = {};
  const fail = (m) => { console.error('FAIL', m); process.exit(1); };
  setTimeout(() => fail('global timeout'), 420000);
  try {
    const bot = await H.spawnBot({ host: args.host, port: args.port, username: NAME });
    await settleChunks(bot);
    await H.setupPlatform(rc, [NAME]);
    await rc.cmds([
      `gamemode creative ${NAME}`,
      // Creative + a 100-tick delay: the measured legs get a 5 s probe
      // window inside the arrival portal before the bounce (see header).
      'gamerule players_nether_portal_creative_delay 100',
      'gamerule players_nether_portal_default_delay 80',
      // standing platform around the frame (natural terrain at 1000,1000 is
      // unknown and other agents own the 0,200 area)
      `execute in ${OW} run fill ${FX - 3} 200 ${FZ - 3} ${FX + 6} 200 ${FZ + 6} minecraft:stone`,
      `execute in ${OW} run fill ${FX - 3} 201 ${FZ - 3} ${FX + 6} 215 ${FZ + 6} minecraft:air`,
      `execute in ${OW} run tp ${NAME} ${FX + 5} 201 ${FZ + 5}`,
    ]);
    await H.sleep(2500);
    await settleChunks(bot);

    // --- terrain: overworld frame (lit) + nether pocket (no portal yet) ---
    await buildFrame(rc, OW, FX, FY, FZ);
    await lightFrame(rc, OW, FX + 1, FY + 1, FZ);

    // Pre-load the destination chunks on both servers. Vanilla rejects
    // `fill` with "That position is not loaded" while the pocket chunks are
    // not resident; `forceload add` queues the loads (the set persists, so
    // the later creation trip can also read them). The end platform spawn
    // chunk is pinned here too so it is warm by the last leg.
    metrics.nether_forceload = await forceloadArea(rc, NETHER, NX - 24, NZ - 24, NX + 24, NZ + 24);
    metrics.end_forceload = await forceloadArea(rc, END, 80, -16, 127, 16);
    // Residency probe per pocket chunk (fill only reports "not loaded" for
    // the probed position): a fill whose corner is loaded can still
    // silently skip cells in a not-yet-loaded interior chunk, so every
    // chunk inside the box must answer before the real fills run. y=200 is
    // always air — the probe writes nothing.
    const pocketChunks = [];
    for (let cx = (NX - 16) >> 4; cx <= (NX + 16) >> 4; cx++) {
      for (let cz = (NZ - 16) >> 4; cz <= (NZ + 16) >> 4; cz++) {
        pocketChunks.push([(cx << 4) + 8, (cz << 4) + 8]);
      }
    }
    const waitResident = async () => {
      for (const [x, z] of pocketChunks) {
        const out = await fillLoaded(rc, NETHER, `fill ${x} 200 ${z} ${x} 200 ${z} minecraft:air`, 30000);
        if (/not loaded/i.test(out)) return false;
      }
      return true;
    };
    if (!(await waitResident())) {
      // Server has no forceload (or its loader is stuck): a player visit
      // loads the pocket through the bot's tracking view instead.
      await exec(rc, NETHER, `tp ${NAME} ${NX} 101 ${NZ + 8}`);
      await waitDim(rc, bot, NAME, NETHER, 30000);
      await settleChunks(bot);
      await H.sleep(1500);
      if (!(await waitResident())) {
        fail('nether pocket chunks never loaded');
      }
    }
    // Deterministic portal-forcer terrain: a solid column below the pocket
    // (overwrites stale portals — vanilla POI search ignores Y — and any
    // natural cavity that could out-compete the pocket), stone floor,
    // cleared pocket, bedrock cap. Column x/z matches the ±16 find radius.
    const terrain = [
      `fill ${NX - 16} 1 ${NZ - 16} ${NX + 16} 29 ${NZ + 16} minecraft:stone`,
      `fill ${NX - 16} 30 ${NZ - 16} ${NX + 16} 54 ${NZ + 16} minecraft:stone`,
      `fill ${NX - 16} 55 ${NZ - 16} ${NX + 16} 79 ${NZ + 16} minecraft:stone`,
      `fill ${NX - 16} 80 ${NZ - 16} ${NX + 16} 98 ${NZ + 16} minecraft:stone`,
      `fill ${NX - 16} 99 ${NZ - 16} ${NX + 16} 99 ${NZ + 16} minecraft:stone`,
      `fill ${NX - 16} 100 ${NZ - 16} ${NX + 16} 113 ${NZ + 16} minecraft:air`,
      `fill ${NX - 16} 114 ${NZ - 16} ${NX + 16} 126 ${NZ + 16} minecraft:air`,
      `fill ${NX - 16} 127 ${NZ - 16} ${NX + 16} 127 ${NZ + 16} minecraft:bedrock`,
    ];
    for (const c of terrain) {
      const out = await fillLoaded(rc, NETHER, c, 45000);
      if (/not loaded/i.test(out)) fail(`nether terrain fill failed: ${out}`);
      if (!/filled/i.test(out)) console.error(`note: terrain fill said: ${out.trim()}`);
    }

    // Verify the pocket post-fill SERVER-SIDE: a stale region-file frame
    // can leave disk residue that survived the fills (seen live: a solid
    // `stone` pocket where the client AND server both read pre-fill rows
    // after a world restage). `data get block` is authoritative; on the
    // oracle (no extension) `serverBlock` returns null and the pass is
    // skipped.
    {
      const bad = [];
      for (const [x, y, z, want] of [
        [NX, 100, NZ, 'air'], [NX, 99, NZ, 'stone'],
        [NX, 127, NZ, 'bedrock'], [NX + 10, 105, NZ - 10, 'air'],
      ]) {
        const got = await serverBlock(rc, NETHER, x, y, z);
        if (got && got !== want) bad.push(`${x},${y},${z}=${got} want ${want}`);
      }
      if (bad.length) fail(`nether pocket verification failed: ${bad.join('; ')}`);
    }

    // Back to the overworld platform next to the frame.
    await exec(rc, OW, `tp ${NAME} ${FX + 5} 201 ${FZ + 5}`);
    await waitDim(rc, bot, NAME, OW, 30000);
    await settleChunks(bot);
    await H.sleep(1500);
    const owLit = await blockName(rc, bot, OW, FX + 1, FY + 1, FZ);
    if (owLit !== 'nether_portal') {
      const diag = [];
      for (let x = -1; x <= 4; x++) {
        const lo = await blockName(rc, bot, OW, x, FY, FZ);
        const hi = await blockName(rc, bot, OW, x, FY + 1, FZ);
        diag.push([x, lo, hi]);
      }
      fail(`overworld portal not lit: cell=${owLit} rows=${JSON.stringify(diag)}`);
    }
    check('ow_portal_lit', true, 'nether_portal', 'nether_portal');

    // --- trip 1: overworld → nether (server must CREATE the exit portal) ---
    const dimNether = await enterPortal(
      rc, bot, NAME, OW, NETHER,
      `tp ${NAME} ${FX + 1.5} ${FY + 1} ${FZ + 0.5}`,
      `tp ${NAME} ${FX + 5} 201 ${FZ + 5}`);
    metrics.client_dim_at_nether = dimNether.client;
    const netherPos = await probeInDim(rc, NAME, NETHER);
    if (!netherPos) fail('nether arrival: Pos probe returned nothing');
    metrics.arrival_nether_x = netherPos.x;
    metrics.arrival_nether_y = netherPos.y;
    metrics.arrival_nether_z = netherPos.z;
    check('arrival_dim_nether', true, dimNether.server, NETHER);
    await settleChunks(bot);
    // Step off the created portal before the probe window expires (the
    // bounce would start ~5 s after arrival at delay 100). The pocket is
    // floored/cleared, so a 5-block nudge is safe.
    await exec(rc, NETHER, `tp ${NAME} ${NX} 101 ${NZ + 8}`);
    await H.sleep(800);
    await H.sleep(1500);
    // The created portal: scan the arrival column SERVER-SIDE (`data get
    // block` extension; client `blockAt` fallback on the oracle) — the
    // wire chunk the client holds can predate the forcer's writes while
    // server memory is already correct.
    const portalCells = [];
    for (let x = -3; x <= 3; x++) {
      for (let y = 0; y <= 4; y++) {
        for (let z = -3; z <= 3; z++) {
          const bx = Math.floor(netherPos.x) + x;
          const by = Math.floor(netherPos.y) + y;
          const bz = Math.floor(netherPos.z) + z;
          const name = await blockName(rc, bot, NETHER, bx, by, bz);
          if (name === 'nether_portal') portalCells.push([bx, by, bz]);
        }
      }
    }
    portalCells.sort((a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2]);
    metrics.created_portal_cells = portalCells;
    metrics.created_portal_count = portalCells.length;
    check('created_portal', portalCells.length >= 6, portalCells.length, '>=6 cells');
    metrics.created_portal_corner = portalCells.length ? portalCells[0] : null;

    // --- return: stand in the created portal (cooldown already elapsed) ---
    await H.sleep(800); // > 10-tick cooldown since the arrival-portal overlap
    const dimReturn = await enterPortal(
      rc, bot, NAME, NETHER, OW,
      `tp ${NAME} ${netherPos.x.toFixed(2)} ${netherPos.y.toFixed(2)} ${netherPos.z.toFixed(2)}`,
      `tp ${NAME} ${NX} 101 ${NZ + 8}`);
    metrics.client_dim_at_return = dimReturn.client;
    const returnPos = await probeInDim(rc, NAME, OW);
    if (!returnPos) fail('overworld return: Pos probe returned nothing');
    metrics.return_overworld_x = returnPos.x;
    metrics.return_overworld_y = returnPos.y;
    metrics.return_overworld_z = returnPos.z;
    check('return_dim_overworld', true, dimReturn.server, OW);
    metrics.return_within_3_of_portal =
      Math.abs(returnPos.x - (FX + 1.5)) <= 3 &&
      Math.abs(returnPos.y - (FY + 2)) <= 4 &&
      Math.abs(returnPos.z - (FZ + 0.5)) <= 3;
    check('return_linked_portal', metrics.return_within_3_of_portal, returnPos, `near ${FX + 1.5},${FY + 2},${FZ + 0.5}`);

    // --- end portal: obsidian platform + arrival at (100.5, 49, 0.5) ---
    // Step OUT of the lit nether frame before entering the end pad: a tp
    // into a portal cell while portalCooldown > 0 only refreshes the
    // cooldown (the end leg can never fire and the bot falls through).
    // Delay-100 still leaves ~4 s of grace; the pad tp comes right after.
    await exec(rc, OW, `tp ${NAME} ${FX + 5} 201 ${FZ + 5}`);
    await H.sleep(1200);
    await exec(rc, OW, `fill ${FX + 16} 201 ${FZ + 16} ${FX + 18} 201 ${FZ + 18} minecraft:end_portal`);
    // Warm the end-spawn chunks (forceload lands them async, like the
    // pocket) so the platform blocks are actually writable on arrival.
    {
      const out = await fillLoaded(rc, END, `fill 104 200 0 104 200 0 minecraft:air`, 30000);
      if (/not loaded/i.test(out)) console.error(`note: end chunk probe: ${out.trim()}`);
    }

    const dimEnd = await enterPortal(
      rc, bot, NAME, OW, END,
      `tp ${NAME} ${FX + 17.5} 201.5 ${FZ + 17.5}`,
      `tp ${NAME} ${FX + 5} 201 ${FZ + 5}`,
      90000);
    metrics.client_dim_at_end = dimEnd.client;
    const endPos = await probeInDim(rc, NAME, END);
    if (!endPos) fail('end arrival: Pos probe returned nothing');
    metrics.arrival_end_x = endPos.x;
    metrics.arrival_end_y = endPos.y;
    metrics.arrival_end_z = endPos.z;
    check('arrival_dim_end', true, dimEnd.server, END);
    await settleChunks(bot);
    await H.sleep(1500);
    check('arrival_end_platform_pos',
      Math.abs(endPos.x - 100.5) < 0.1 && Math.abs(endPos.y - 49.0) < 0.5 && Math.abs(endPos.z - 0.5) < 0.1,
      endPos, { x: 100.5, y: 49.0, z: 0.5 });
    const floor = await blockName(rc, bot, END, 100, 48, 0);
    const above = await blockName(rc, bot, END, 100, 49, 0);
    metrics.end_platform_floor = floor;
    metrics.end_platform_above = above;
    check('end_platform_obsidian', floor === 'obsidian', floor, 'obsidian');
    check('end_platform_cleared', above === 'air', above, 'air');

    process.exitCode = H.finish(SCENARIO, args, rows, metrics) ? 0 : 1;
    bot.quit();
    process.exit(process.exitCode);
  } catch (e) {
    console.error('ERROR', e && e.stack || e);
    process.exit(1);
  }
})();
