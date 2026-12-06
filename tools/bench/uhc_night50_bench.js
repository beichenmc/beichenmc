#!/usr/bin/env node
'use strict';
// Local 50-bot 5000x5000 night UHC benchmark harness (vanilla mobcap).
//
// Usage:
//   node tools/bench/uhc_night50_bench.js --mode prepare --world world1 --seed 332303982 --bin run/tier2-bench/beichenmc-baseline.exe
//   node tools/bench/uhc_night50_bench.js --mode bench --world world1 --seed 332303982 --label w1-base --bin run/tier2-bench/beichenmc-baseline.exe [--env KEY=VAL ...]
//
// Pre-generates or copies a deterministic 5000x5000 UHC world snapshot, boots
// beichenmc with vanilla mobcap (monsters=70, mob-spawn-range=8, base=vanilla,
// simulation-distance=8, view-distance=8, hard, midnight locked), scatters 50
// bots across [-2350, +2350] (min spacing >= 671 blocks -> 50 disjoint 17x17
// spawning zones), warms up until night mobs reach steady state, and measures
// MSPT (/tick query, /tps, /tps phases), entity counts, CPU%, and RSS.

const fs = require('fs');
const path = require('path');
const { spawn, fork } = require('child_process');
const rcon = require('./rcon');

const REPO_ROOT = path.resolve(__dirname, '../..');
const BENCH_ROOT = path.join(REPO_ROOT, 'run', 'tier2-bench');
const WORKER_SCRIPT = path.join(__dirname, 'uhc_night50_worker.js');

function parseArgs(argv) {
  const a = { envs: {} };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k === '--env') {
      const kv = argv[++i];
      const eq = kv.indexOf('=');
      if (eq < 0) throw new Error('bad --env: ' + kv);
      a.envs[kv.slice(0, eq)] = kv.slice(eq + 1);
    } else if (k.startsWith('--')) {
      a[k.slice(2)] = argv[++i];
    } else {
      throw new Error('unexpected arg: ' + k);
    }
  }
  return {
    mode: a.mode || 'bench',
    world: a.world || 'world1',
    seed: String(a.seed || '332303982'),
    label: a.label || `${a.world || 'world1'}-${Date.now()}`,
    bin: path.resolve(REPO_ROOT, a.bin || (process.platform === 'win32' ? 'target/release/beichenmc.exe' : 'target/release/beichenmc')),
    bots: Number(a.bots || 50),
    shards: Number(a.shards || 5),
    port: Number(a.port || 25970),
    rconPort: Number(a['rcon-port'] || 25971),
    rconPass: a['rcon-pass'] || 'tier2bench',
    warmupSec: Number(a['warmup-sec'] || 50),
    measureSec: Number(a['measure-sec'] || 65),
    prepWaitSec: Number(a['prep-wait-sec'] || 45),
    viewDist: Number(a['view-distance'] || 8),
    simDist: Number(a['simulation-distance'] || 8),
    tier2Threads: a['tier2-threads'] !== undefined ? Number(a['tier2-threads']) : null,
    tier2Enabled: a['tier2-enabled'] !== undefined ? a['tier2-enabled'] === 'true' : null,
    serverCpus: a['server-cpus'] || null,
    workerCpus: a['worker-cpus'] || null,
    profileTick: a['profile-tick'] === 'true',
    envs: a.envs,
  };
}

// 50 deterministic scatter targets across [-2350, +2350] (5000x5000 world).
// 8 columns x 7 rows = 56 cells; pick 50 cells with spacing >= 671 blocks
// (>> 256-block diameter of a 128-block mob spawn/view circle, so zero overlap).
function scatterCoords(n) {
  const xs = [];
  for (let i = 0; i < 8; i++) xs.push(Math.round(-2350 + (4700 * i) / 7));
  const zs = [];
  for (let j = 0; j < 7; j++) zs.push(Math.round(-2350 + (4700 * j) / 6));
  const pts = [];
  for (let j = 0; j < zs.length; j++) {
    for (let i = 0; i < xs.length; i++) {
      // Skip 6 outer corners/edges symmetrically to get 50 well-distributed points.
      if (j === 6 && (i === 0 || i === 1 || i === 2 || i === 5 || i === 6 || i === 7)) continue;
      pts.push({ x: xs[i], z: zs[j] });
    }
  }
  return pts.slice(0, n);
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function rmSyncSafe(p) {
  if (fs.existsSync(p)) {
    fs.rmSync(p, { recursive: true, force: true });
  }
}

function copyDirSync(src, dst) {
  fs.mkdirSync(dst, { recursive: true });
  for (const ent of fs.readdirSync(src, { withFileTypes: true })) {
    const s = path.join(src, ent.name);
    const d = path.join(dst, ent.name);
    if (ent.isDirectory()) copyDirSync(s, d);
    else fs.copyFileSync(s, d);
  }
}

function writeServerConfigs(runDir, worldDir, opts) {
  fs.mkdirSync(runDir, { recursive: true });
  fs.mkdirSync(path.join(runDir, 'plugins'), { recursive: true });
  fs.writeFileSync(path.join(runDir, 'ops.toml'), '');

  const norm = (p) => p.replace(/\\/g, '/');

  const serverToml = [
    'profile = "survival"',
    `profiles_dir = "${norm(path.join(REPO_ROOT, 'profiles'))}"`,
    'brand = "beichenmc"',
    `ops_file = "${norm(path.join(runDir, 'ops.toml'))}"`,
    `server_root = "${norm(runDir)}"`,
    `plugins_dir = "${norm(path.join(runDir, 'plugins'))}"`,
    'forwarding = "none"',
    'max_connections = 0',
    'max_connections_per_ip = 0',
    'join_timeout_ticks = 1200',
    'rng_seed = 20261204',
    '',
    '[rcon]',
    'bind = "127.0.0.1"',
    '',
    '[spawn]',
    'x = 8.0',
    'y = 100.0',
    'z = 8.0',
    '',
  ].join('\n');
  fs.writeFileSync(path.join(runDir, 'server.toml'), serverToml);
  fs.writeFileSync(path.join(runDir, 'eula.txt'), 'eula=true\n');

  const serverProps = [
    'server-ip=127.0.0.1',
    `server-port=${opts.port}`,
    'motd=beichenmc tier2 benchmark',
    'gamemode=survival',
    'difficulty=hard',
    'hardcore=false',
    'allow-flight=true',
    'allow-nether=true',
    'spawn-protection=0',
    `view-distance=${opts.viewDist}`,
    `simulation-distance=${opts.simDist}`,
    'entity-broadcast-range-percentage=100',
    'network-compression-threshold=256',
    `level-name=${norm(worldDir)}`,
    'enable-rcon=true',
    `rcon.port=${opts.rconPort}`,
    `rcon.password=${opts.rconPass}`,
    'online-mode=false',
    `max-players=${Math.max(60, opts.bots + 10)}`,
    `level-seed=${opts.seed}`,
    'white-list=false',
    'max-tick-time=120000',
    '',
  ].join('\n');
  fs.writeFileSync(path.join(runDir, 'server.properties'), serverProps);

  // Vanilla mobcap + no EAR throttling (base: vanilla) so every mob ticks at full vanilla rate!
  const tier2Block = [];
  if (opts.tier2Enabled !== null || opts.tier2Threads !== null) {
    tier2Block.push('beichen:');
    tier2Block.push('  threading:');
    if (opts.tier2Enabled !== null) tier2Block.push(`    tier2-enabled: ${opts.tier2Enabled}`);
    if (opts.tier2Threads !== null) tier2Block.push(`    tier2-threads: ${opts.tier2Threads}`);
  }
  const yml = [
    'config-version: 1',
    'base: vanilla',
    'bukkit:',
    '  spawn-limits:',
    '    monsters: 70',
    '    animals: 10',
    '    water-animals: 5',
    '    water-ambient: 20',
    '    water-underground-creature: 5',
    '    axolotls: 5',
    '    ambient: 15',
    '  ticks-per:',
    '    animal-spawns: 400',
    '    monster-spawns: 1',
    'spigot:',
    '  world-settings:',
    '    default:',
    '      mob-spawn-range: 8',
    'paper-world:',
    '  entities:',
    '    spawning:',
    '      per-player-mob-spawns: false',
    ...tier2Block,
    '',
  ].join('\n');
  fs.writeFileSync(path.join(runDir, 'beichenmc.yml'), yml);
}

function startLinuxProcSampler(pid, intervalMs) {
  const samples = [];
  const clkTck = 100;
  let prev = null;
  const readOnce = () => {
    try {
      const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
      const mRss = /^VmRSS:\s+(\d+)\s+kB/m.exec(status);
      const rssMiB = mRss ? Number(mRss[1]) / 1024 : null;
      const stat = fs.readFileSync(`/proc/${pid}/stat`, 'utf8');
      const rparen = stat.lastIndexOf(')');
      const fields = stat.slice(rparen + 2).trim().split(/\s+/);
      const cpuSec = (Number(fields[11]) + Number(fields[12])) / clkTck;
      const t = Date.now();
      let cpuPct = null;
      if (prev && Number.isFinite(cpuSec) && t > prev.t) {
        cpuPct = ((cpuSec - prev.cpuSec) / ((t - prev.t) / 1000)) * 100;
      }
      prev = { t, cpuSec };
      if (rssMiB !== null) samples.push({ t, rssMiB, cpuPct });
    } catch {}
  };
  readOnce();
  const timer = setInterval(readOnce, intervalMs);
  return {
    stop() {
      clearInterval(timer);
      return samples;
    },
    samples,
  };
}

function startProcSampler(pid, intervalMs) {
  if (process.platform === 'linux') return startLinuxProcSampler(pid, intervalMs);
  return startWinProcSampler(pid, intervalMs);
}

function startWinProcSampler(pid, intervalMs) {
  const samples = [];
  const ps = spawn('powershell', [
    '-NoProfile', '-NonInteractive', '-Command',
    `$tp=${pid}; while ($true) { $p = Get-Process -Id $tp -ErrorAction SilentlyContinue; if ($p -eq $null) { break }; Write-Output ("{0},{1},{2}" -f [DateTimeOffset]::Now.ToUnixTimeMilliseconds(), $p.WorkingSet64, $p.CPU); Start-Sleep -Milliseconds ${intervalMs} }`,
  ], { stdio: ['ignore', 'pipe', 'ignore'] });

  let buf = '';
  let prev = null;
  ps.stdout.on('data', (d) => {
    buf += d.toString('utf8');
    let nl;
    while ((nl = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (!line) continue;
      const [t, ws, cpu] = line.split(',').map(Number);
      if (!Number.isFinite(t) || !Number.isFinite(ws)) continue;
      let cpuPct = null;
      if (prev && Number.isFinite(cpu) && Number.isFinite(prev.cpu) && t > prev.t) {
        cpuPct = ((cpu - prev.cpu) / ((t - prev.t) / 1000)) * 100;
      }
      prev = { t, cpu };
      samples.push({ t, rssMiB: ws / (1024 * 1024), cpuPct });
    }
  });

  return {
    stop() {
      try { ps.kill(); } catch {}
      return samples;
    },
    samples,
  };
}

function parseTickQuery(text) {
  // Vanilla /tick query output:
  // "Average time per tick: 12.3ms (Target: 50.0ms)"
  // "Percentiles: P50: 11.8ms P95: 15.2ms P99: 18.4ms, sample: 100"
  const avg = /Average time per tick:\s*([0-9.]+)\s*ms/i.exec(text);
  const pct = /P50:\s*([0-9.]+)\s*ms\s+P95:\s*([0-9.]+)\s*ms\s+P99:\s*([0-9.]+)\s*ms/i.exec(text);
  return {
    avgMs: avg ? Number(avg[1]) : null,
    p50Ms: pct ? Number(pct[1]) : null,
    p95Ms: pct ? Number(pct[2]) : null,
    p99Ms: pct ? Number(pct[3]) : null,
    raw: text.trim(),
  };
}

function parseTps(text) {
  // "TPS from last 1m, 5s, 1s: 20.0 (12.3 MSPT) worst 5s/1m: 18.4/25.1ms"
  const m = /([0-9.]+)\s*\(([0-9.]+)\s*MSPT\)\s*worst 5s\/1m:\s*([0-9.]+)\/([0-9.]+)ms/i.exec(text);
  return {
    tps: m ? Number(m[1]) : null,
    mspt: m ? Number(m[2]) : null,
    worst5sMs: m ? Number(m[3]) : null,
    worst1mMs: m ? Number(m[4]) : null,
    raw: text.trim(),
  };
}

function parseEntityCount(text) {
  // "Test passed, count: 3241" or "Test passed" or number
  const m = /count:\s*(\d+)/i.exec(text) || /(\d+)/.exec(text);
  return m ? Number(m[1]) : null;
}

function parsePhasesTable(text) {
  // Format in crates/server/src/profile.rs:
  //   entities            117.356 avg  204.155 max ( 46.7%) | entities             50.708 avg  204.155 max ( 37.9%)
  const phases = {};
  for (const line of text.split('\n')) {
    const m = /^\s*([a-z0-9_-]+)\s+([0-9.]+)\s+avg\s+([0-9.]+)\s+max\s+\(\s*([0-9.]+)%\)\s*\|\s*[a-z0-9_-]+\s+([0-9.]+)\s+avg\s+([0-9.]+)\s+max\s+\(\s*([0-9.]+)%\)/i.exec(line);
    if (m) {
      phases[m[1]] = {
        avg100Ms: Number(m[2]),
        max100Ms: Number(m[3]),
        pct100: Number(m[4]),
        avg1200Ms: Number(m[5]),
        max1200Ms: Number(m[6]),
        pct1200: Number(m[7]),
      };
    }
  }
  return phases;
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const t0 = Date.now();
  const log = (m) => console.log(`[+${((Date.now() - t0) / 1000).toFixed(1)}s] ${m}`);

  const snapDir = path.join(BENCH_ROOT, 'snapshots', opts.world);
  const runDir = path.join(BENCH_ROOT, opts.mode === 'prepare' ? `prep-${opts.world}` : `run-${opts.label}`);
  const worldDir = path.join(runDir, 'world');

  rmSyncSafe(runDir);
  fs.mkdirSync(runDir, { recursive: true });

  if (opts.mode === 'bench' && fs.existsSync(snapDir)) {
    log(`Copying pre-generated snapshot ${snapDir} -> ${worldDir}`);
    copyDirSync(snapDir, worldDir);
  }

  writeServerConfigs(runDir, worldDir, opts);

  const serverLogPath = path.join(runDir, 'server.log');
  const logStream = fs.createWriteStream(serverLogPath, { flags: 'w' });
  const env = {
    ...process.env,
    BEICHEN_AUTOSAVE_TICKS: '120000', // don't trigger mid-benchmark 6000-tick autosave spikes
    ...opts.envs,
  };

  log(`Booting ${path.basename(opts.bin)} (world=${opts.world}, seed=${opts.seed}, label=${opts.label})`);
  const srvCmd = (process.platform === 'linux' && opts.serverCpus) ? 'taskset' : opts.bin;
  const srvArgs = (process.platform === 'linux' && opts.serverCpus)
    ? ['-c', opts.serverCpus, opts.bin, path.join(runDir, 'server.toml'), '--accept-eula']
    : [path.join(runDir, 'server.toml'), '--accept-eula'];
  const srv = spawn(srvCmd, srvArgs, {
    cwd: REPO_ROOT,
    env,
    stdio: ['pipe', 'pipe', 'pipe'],
  });

  let booted = false;
  let srvExited = false;
  const recentLogs = [];
  const onChunk = (chunk) => {
    logStream.write(chunk);
    const s = chunk.toString('utf8');
    for (const line of s.split(/\r?\n/)) {
      if (!line) continue;
      recentLogs.push(line);
      if (recentLogs.length > 80) recentLogs.shift();
      if (line.includes(')! For help, type')) booted = true;
    }
  };
  srv.stdout.on('data', onChunk);
  srv.stderr.on('data', onChunk);
  srv.on('exit', (code, sig) => {
    srvExited = true;
    log(`Server exited (code=${code}, sig=${sig})`);
  });

  // Wait up to 180s for boot.
  const bootDeadline = Date.now() + 180000;
  while (!booted && !srvExited && Date.now() < bootDeadline) {
    await sleep(250);
  }
  if (!booted) {
    console.error('Server failed to boot. Recent logs:\n' + recentLogs.join('\n'));
    try { srv.kill(); } catch {}
    process.exit(1);
  }
  log(`Server booted (pid=${srv.pid})`);

  const rc = rcon.client('127.0.0.1', opts.rconPort, opts.rconPass, { timeoutMs: 30000 });
  await rc.ready;
  const rcmd = async (c) => {
    const r = await rc.cmd(c);
    return r.text || '';
  };

  // Configure world rules: 5000x5000 border, locked midnight, no weather drift.
  await rcmd('worldborder center 0 0');
  await rcmd('worldborder set 5000');
  await rcmd('gamerule advance_time false');
  await rcmd('gamerule advance_weather false');
  await rcmd('time set 18000');
  await rcmd('weather clear 100000');
  // During prepare AND during initial bot scatter, hold mob spawning off so
  // terrain settles cleanly and mobs start spawning only once all 50 bots are scattered!
  await rcmd('gamerule spawn_mobs false');
  await rcmd('gamerule spawn_monsters false');
  log('Configured 5000x5000 border + midnight + initial spawn pause');

  // Spawn 50 bots across shard worker processes.
  const coords = scatterCoords(opts.bots);
  const allNames = [];
  for (let i = 0; i < opts.bots; i++) {
    allNames.push(`UhcB${String(i + 1).padStart(2, '0')}`);
  }
  const shards = [];
  const perShard = Math.ceil(opts.bots / opts.shards);
  for (let s = 0; s < opts.shards; s++) {
    const slice = allNames.slice(s * perShard, (s + 1) * perShard);
    if (slice.length === 0) continue;
    const worker = fork(WORKER_SCRIPT, [JSON.stringify({
      shardId: s,
      host: '127.0.0.1',
      port: opts.port,
      names: slice,
      initialDelayMs: s * 160,
      staggerMs: 800,
    })], { stdio: ['ignore', 'inherit', 'inherit', 'ipc'] });
    worker.on('message', (m) => {
      if (m && m.type === 'log') log(m.text);
    });
    shards.push(worker);
  }

  let nextReq = 1;
  async function pollShards() {
    const reqId = nextReq++;
    const replies = await Promise.all(shards.map((w) => new Promise((res) => {
      const timer = setTimeout(() => res({ online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0 }), 5000);
      const handler = (m) => {
        if (m && m.type === 'status' && m.reqId === reqId) {
          clearTimeout(timer);
          w.off('message', handler);
          res(m);
        }
      };
      w.on('message', handler);
      try { w.send({ type: 'status', reqId }); } catch { clearTimeout(timer); res({ online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0 }); }
    })));
    return replies.reduce((acc, r) => ({
      online: acc.online + (r.online || 0),
      kicks: acc.kicks + (r.kicks || 0),
      reconnects: acc.reconnects + (r.reconnects || 0),
      decodeErrors: acc.decodeErrors + (r.decodeErrors || 0),
      chunksLoaded: acc.chunksLoaded + (r.chunksLoaded || 0),
    }), { online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0 });
  }

  // Wait for all 50 bots to spawn.
  const joinDeadline = Date.now() + 180000;
  let st = await pollShards();
  while (st.online < opts.bots && Date.now() < joinDeadline) {
    await sleep(1000);
    st = await pollShards();
    log(`Joining bots: ${st.online}/${opts.bots} online (chunks=${st.chunksLoaded}, kicks=${st.kicks})`);
  }
  if (st.online < opts.bots) {
    throw new Error(`Only ${st.online}/${opts.bots} bots joined within timeout`);
  }

  // Protect bots so they survive night mobs and remain scattered across 5000x5000.
  await rcmd('effect give @a resistance 99999 4 true');
  await rcmd('effect give @a saturation 99999 4 true');
  await rcmd('effect give @a water_breathing 99999 1 true');

  // Scatter all 50 bots across the 5000x5000 world.
  const preScatterChunks = (await pollShards()).chunksLoaded;
  log(`Scattering ${opts.bots} bots across 5000x5000 ([-2350, +2350])... (preScatterChunks=${preScatterChunks})`);
  let spreadOk = 0;
  let fallbackTp = 0;
  for (let i = 0; i < opts.bots; i++) {
    const name = allNames[i];
    const { x, z } = coords[i];
    let resp = await rcmd(`spreadplayers ${x} ${z} 0 80 false ${name}`);
    if (!/spread/i.test(resp)) {
      resp = await rcmd(`spreadplayers ${x} ${z} 0 220 false ${name}`);
    }
    if (/spread/i.test(resp)) {
      spreadOk++;
    } else {
      fallbackTp++;
      await rcmd(`tp ${name} ${x} 80 ${z}`);
    }
    if ((i + 1) % 10 === 0) {
      log(`Scattered ${i + 1}/${opts.bots} (spreadOk=${spreadOk}, oceanFallback=${fallbackTp})`);
    }
  }
  log(`Scatter done: spreadOk=${spreadOk}, oceanFallback=${fallbackTp}`);

  // Wait for view chunks around all 50 scattered bots to finish loading/generating.
  const targetChunksPerBot = Math.pow(Math.min(opts.viewDist, 10) * 2 + 1, 2);
  const minChunksTotal = Math.floor(opts.bots * targetChunksPerBot * 0.85);
  log(`Waiting for scattered chunks to load across all ${opts.bots} bots (target ~${opts.bots * targetChunksPerBot}, gate >= ${minChunksTotal})...`);
  let prevChunks = 0;
  let stableTicks = 0;
  const maxChunkWait = opts.mode === 'prepare' ? 300 : 120;
  for (let sec = 0; sec < maxChunkWait; sec++) {
    await sleep(2000);
    st = await pollShards();
    const postScatter = st.chunksLoaded - preScatterChunks;
    const delta = st.chunksLoaded - prevChunks;
    if (sec % 3 === 0 || delta === 0) {
      log(`Chunk load settle: postScatter=${postScatter} (total=${st.chunksLoaded}, +${delta}/2s), online=${st.online}/${opts.bots}, kicks=${st.kicks}`);
    }
    const settled =
      opts.mode === 'prepare'
        ? (postScatter >= minChunksTotal && delta < 25)
        : (postScatter > 1000 && delta < 25);
    if (settled) {
      stableTicks++;
      if (stableTicks >= 4) break;
    } else {
      stableTicks = 0;
    }
    prevChunks = st.chunksLoaded;
  }

  if (opts.mode === 'prepare') {
    log(`Preparing snapshot: waiting ${opts.prepWaitSec}s for background saves/lighting to finish...`);
    await sleep(opts.prepWaitSec * 1000);
    // Disconnect bots first so playerdata/chunks flush cleanly without players online.
    for (const w of shards) { try { w.send({ type: 'stop' }); } catch {} }
    await sleep(2000);
    await rcmd('save-all');
    await sleep(3000);
    await rcmd('stop');
    rc.close();
    const stopDeadline = Date.now() + 60000;
    while (!srvExited && Date.now() < stopDeadline) await sleep(250);
    if (!srvExited) { try { srv.kill(); } catch {} }
    logStream.end();

    // Save clean terrain snapshot (remove playerdata so every bench run starts fresh).
    rmSyncSafe(snapDir);
    copyDirSync(worldDir, snapDir);
    rmSyncSafe(path.join(snapDir, 'playerdata'));
    log(`Saved pre-generated 5000x5000 world snapshot to ${snapDir}`);
    return;
  }

  // ---- BENCHMARK MODE ----
  // Enable vanilla night mob spawning + gentle bot movement!
  await rcmd('gamerule spawn_mobs true');
  await rcmd('gamerule spawn_monsters true');
  await rcmd('time set 18000');
  for (const w of shards) { try { w.send({ type: 'walk', enabled: true }); } catch {} }

  log(`Warmup started (${opts.warmupSec}s): letting night mobs fill vanilla mobcap...`);
  const warmupStart = Date.now();
  while ((Date.now() - warmupStart) / 1000 < opts.warmupSec) {
    await sleep(10000);
    const tq = parseTickQuery(await rcmd('tick query'));
    const ent = parseEntityCount(await rcmd('execute if entity @e[type=!player]'));
    st = await pollShards();
    log(`[warmup ${((Date.now() - warmupStart) / 1000).toFixed(0)}s] MSPT avg=${tq.avgMs} p50=${tq.p50Ms} p95=${tq.p95Ms} | non-player entities=${ent} | online=${st.online}/${opts.bots} kicks=${st.kicks}`);
  }

  // Measured window!
  log(`=== MEASURED WINDOW STARTED (${opts.measureSec}s) ===`);
  if (opts.profileTick) {
    const pResp = await rcmd('profiler start --thread tick --interval 1');
    log(`Profiler started: ${pResp.trim()}`);
  }
  const sampler = startProcSampler(srv.pid, 2000);
  const tickSamples = [];
  const tpsSamples = [];
  const entitySamples = [];

  const measStart = Date.now();
  let iter = 0;
  while ((Date.now() - measStart) / 1000 < opts.measureSec) {
    await sleep(5000);
    iter++;
    const tq = parseTickQuery(await rcmd('tick query'));
    const tp = parseTps(await rcmd('tps'));
    tickSamples.push({ tSec: Number(((Date.now() - measStart) / 1000).toFixed(1)), ...tq });
    tpsSamples.push({ tSec: Number(((Date.now() - measStart) / 1000).toFixed(1)), ...tp });
    let ent = null;
    if (iter % 2 === 1) {
      ent = parseEntityCount(await rcmd('execute if entity @e[type=!player]'));
      entitySamples.push(ent);
    }
    st = await pollShards();
    log(`[meas ${((Date.now() - measStart) / 1000).toFixed(0)}s] MSPT avg=${tq.avgMs} p50=${tq.p50Ms} p95=${tq.p95Ms} p99=${tq.p99Ms} | tps=${tp.tps} | ent=${ent ?? '-'} | online=${st.online}/${opts.bots} kicks=${st.kicks}`);
  }

  if (opts.profileTick) {
    const pStop = await rcmd('profiler stop');
    log(`Profiler stopped: ${pStop.trim()}`);
  }
  const phasesRaw = await rcmd('tps phases');
  const phases = parsePhasesTable(phasesRaw);
  const finalEnt = parseEntityCount(await rcmd('execute if entity @e[type=!player]'));
  const finalBotStatus = await pollShards();
  const procSamples = sampler.stop();

  // Clean shutdown.
  for (const w of shards) { try { w.send({ type: 'stop' }); } catch {} }
  await sleep(1500);
  await rcmd('stop');
  rc.close();
  const stopDeadline = Date.now() + 60000;
  while (!srvExited && Date.now() < stopDeadline) await sleep(250);
  if (!srvExited) { try { srv.kill(); } catch {} }
  logStream.end();

  const mean = (arr) => {
    const v = arr.filter((x) => Number.isFinite(x));
    return v.length ? v.reduce((a, b) => a + b, 0) / v.length : null;
  };
  const maxVal = (arr) => {
    const v = arr.filter((x) => Number.isFinite(x));
    return v.length ? Math.max(...v) : null;
  };

  const summary = {
    label: opts.label,
    world: opts.world,
    seed: opts.seed,
    bin: opts.bin,
    bots: opts.bots,
    viewDistance: opts.viewDist,
    simulationDistance: opts.simDist,
    tier2Enabled: opts.tier2Enabled,
    tier2Threads: opts.tier2Threads,
    envs: opts.envs,
    msptAvgMean: mean(tickSamples.map((s) => s.avgMs)),
    msptP50Mean: mean(tickSamples.map((s) => s.p50Ms)),
    msptP95Mean: mean(tickSamples.map((s) => s.p95Ms)),
    msptP99Mean: mean(tickSamples.map((s) => s.p99Ms)),
    msptP95Max: maxVal(tickSamples.map((s) => s.p95Ms)),
    msptWorst5sMax: maxVal(tpsSamples.map((s) => s.worst5sMs)),
    msptWorst1mMax: maxVal(tpsSamples.map((s) => s.worst1mMs)),
    tpsMean: mean(tpsSamples.map((s) => s.tps)),
    entitiesMean: mean(entitySamples),
    entitiesFinal: finalEnt,
    cpuPctMean: mean(procSamples.map((s) => s.cpuPct)),
    rssMiBMax: maxVal(procSamples.map((s) => s.rssMiB)),
    botsOnlineFinal: finalBotStatus.online,
    kicks: finalBotStatus.kicks,
    reconnects: finalBotStatus.reconnects,
    decodeErrors: finalBotStatus.decodeErrors,
    phases1m: phases,
    phasesRaw,
    tickSamples,
    tpsSamples,
  };

  const outJson = path.join(runDir, 'summary.json');
  fs.writeFileSync(outJson, JSON.stringify(summary, null, 2));
  fs.writeFileSync(path.join(runDir, 'tps_phases.txt'), phasesRaw);

  console.log('\n================ BENCHMARK SUMMARY ================');
  console.log(`Label:         ${summary.label} (world=${summary.world}, seed=${summary.seed})`);
  console.log(`MSPT mean:     ${summary.msptAvgMean?.toFixed(2)} ms  (p50=${summary.msptP50Mean?.toFixed(2)}, p95=${summary.msptP95Mean?.toFixed(2)}, p99=${summary.msptP99Mean?.toFixed(2)}, worst1m=${summary.msptWorst1mMax?.toFixed(1)})`);
  console.log(`TPS mean:      ${summary.tpsMean?.toFixed(2)}`);
  console.log(`Entities:      mean=${summary.entitiesMean?.toFixed(0)} final=${summary.entitiesFinal}`);
  console.log(`Server CPU/MB: cpu=${summary.cpuPctMean?.toFixed(1)}%  rssMax=${summary.rssMiBMax?.toFixed(0)} MiB`);
  console.log(`Bots health:   online=${summary.botsOnlineFinal}/${opts.bots} kicks=${summary.kicks} decodeErrors=${summary.decodeErrors}`);
  console.log('--- Top trailing-100 / trailing-1200 phases ---');
  const sortedPhases = Object.entries(phases).sort((a, b) => b[1].avg100Ms - a[1].avg100Ms);
  for (const [name, p] of sortedPhases.slice(0, 12)) {
    if (p.avg100Ms > 0.01 || p.avg1200Ms > 0.01) {
      console.log(`  ${name.padEnd(20)} t100=${p.avg100Ms.toFixed(2)}ms (max ${p.max100Ms.toFixed(1)}, ${p.pct100.toFixed(1)}%) | t1200=${p.avg1200Ms.toFixed(2)}ms (${p.pct1200.toFixed(1)}%)`);
    }
  }
  console.log(`Saved: ${outJson}`);
}

main().catch((err) => {
  console.error('BENCH ERROR:', err);
  process.exit(1);
});
