#!/usr/bin/env node
'use strict';
// Apples-to-apples quiet-host benchmark driver: Tuned Purpur 26.3 (build 2655) vs BeichenMC v0.2.0.
//
// 100% MIT-reproducible from the core BeichenMC repository + official Purpur 26.3 jar.
// Zero closed-source plugins, zero private arena worlds, matched survival/Purpur gameplay configs,
// fair modern Java 25 Aikar's G1GC tuning, explicit post-join JIT warmup, CPU pinning (server vs bots),
// and interleaved ABBA replicas (beichen -> purpur -> purpur -> beichen).
//
// Usage:
//   taskset -c 12-19 node tools/bench/purpur_v020_shootout.js \
//     --beichen-bin ./target/dist/beichenmc \
//     --purpur-jar ./run/bench-v020/purpur-26.3-2655.jar \
//     --java java \
//     --world-snap ./run/bench-v020/world-r256 \
//     --night-snap ./run/tier2-bench/snapshots/world1 \
//     --server-cpus 0-7 \
//     --out ./docs/perf/data/v0.2.0/purpur_vs_beichen_v020.json

const fs = require('fs');
const path = require('path');
const os = require('os');
const crypto = require('crypto');
const { spawn, fork, execFileSync } = require('child_process');
const rcon = require('./rcon');

const REPO_ROOT = path.resolve(__dirname, '../..');
const WORKER_SCRIPT = path.join(__dirname, 'purpur_v020_worker.js');

const PURPUR_EXPECTED_SHA256 = '1feff23a8c060b51d8732814a429d0eb1d0cecd4dc8f934cb2b139dfc4e69e57';

const AIKAR_JVM_FLAGS = [
  '-Xms4G', '-Xmx4G',
  '-XX:+UseG1GC',
  '-XX:+ParallelRefProcEnabled',
  '-XX:MaxGCPauseMillis=200',
  '-XX:+UnlockExperimentalVMOptions',
  '-XX:+DisableExplicitGC',
  '-XX:+AlwaysPreTouch',
  '-XX:G1NewSizePercent=30',
  '-XX:G1MaxNewSizePercent=40',
  '-XX:G1HeapRegionSize=8M',
  '-XX:G1ReservePercent=20',
  '-XX:G1HeapWastePercent=5',
  '-XX:G1MixedGCCountTarget=4',
  '-XX:InitiatingHeapOccupancyPercent=15',
  '-XX:G1MixedGCLiveThresholdPercent=90',
  '-XX:G1RSetUpdatingPauseTimePercent=5',
  '-XX:SurvivorRatio=32',
  '-XX:+PerfDisableSharedMem',
  '-XX:MaxTenuringThreshold=1',
];

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function parseArgs(argv) {
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k.startsWith('--')) a[k.slice(2)] = argv[++i];
    else throw new Error('unexpected arg: ' + k);
  }
  return {
    beichenBin: path.resolve(a['beichen-bin'] || path.join(REPO_ROOT, 'target/dist/beichenmc')),
    purpurJar: path.resolve(a['purpur-jar'] || path.join(REPO_ROOT, 'run/bench-v020/purpur-26.3-2655.jar')),
    javaBin: a.java || 'java',
    worldSnap: path.resolve(a['world-snap'] || path.join(REPO_ROOT, 'run/bench-v020/world-r256')),
    nightSnap: a['night-snap'] ? path.resolve(a['night-snap']) : null,
    workRoot: path.resolve(a['work-root'] || path.join(REPO_ROOT, 'run/bench-v020/shootout-runs')),
    outPath: path.resolve(a.out || path.join(REPO_ROOT, 'run/bench-v020/purpur_vs_beichen_v020.json')),
    serverCpus: a['server-cpus'] || '0-7',
    dataDir: path.resolve(a['data-dir'] || path.join(REPO_ROOT, 'vanilla-data')),
    scenarios: (a.scenarios || 'idle,walk50,pvp30,night50').split(',').filter(Boolean),
    seed: String(a.seed || '332303982'),
  };
}

function sha256File(p) {
  const h = crypto.createHash('sha256');
  h.update(fs.readFileSync(p));
  return h.digest('hex');
}

function readCpuTotals() {
  const line = fs.readFileSync('/proc/stat', 'utf8').split('\n')[0];
  const nums = line.trim().split(/\s+/).slice(1).map(Number);
  const idle = nums[3] + (nums[4] || 0);
  const total = nums.reduce((a, b) => a + b, 0);
  return { idle, total };
}

async function sampleHostQuiet(ms = 2000) {
  const a = readCpuTotals();
  await sleep(ms);
  const b = readCpuTotals();
  const dt = b.total - a.total;
  const di = b.idle - a.idle;
  const busyPct = dt > 0 ? ((dt - di) / dt) * 100 : 0;
  const loadavg = fs.readFileSync('/proc/loadavg', 'utf8').trim().split(/\s+/).slice(0, 3).map(Number);
  return { host_busy_pct: Number(busyPct.toFixed(2)), loadavg };
}

function startLinuxProcSampler(pid, intervalMs = 1000) {
  const samples = [];
  let prev = null;
  const readOnce = () => {
    try {
      const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
      const mRss = /^VmRSS:\s+(\d+)\s+kB/m.exec(status);
      const mData = /^VmData:\s+(\d+)\s+kB/m.exec(status);
      const rssMiB = mRss ? Number(mRss[1]) / 1024 : null;
      const dataMiB = mData ? Number(mData[1]) / 1024 : null;
      const stat = fs.readFileSync(`/proc/${pid}/stat`, 'utf8');
      const rp = stat.lastIndexOf(')');
      const f = stat.slice(rp + 2).trim().split(/\s+/);
      const cpuSec = (Number(f[11]) + Number(f[12])) / 100;
      const t = Date.now();
      let cpuPct = null;
      if (prev && t > prev.t) cpuPct = ((cpuSec - prev.cpuSec) / ((t - prev.t) / 1000)) * 100;
      prev = { t, cpuSec };
      if (rssMiB !== null) samples.push({ t, rssMiB, dataMiB, cpuPct });
    } catch {}
  };
  readOnce();
  const id = setInterval(readOnce, intervalMs);
  return { stop() { clearInterval(id); return samples; } };
}

function parseTickQuery(text) {
  const avg = /Average time per tick:\s*([0-9.]+)\s*ms/i.exec(text);
  const pct = /P50:\s*([0-9.]+)\s*ms\s+P95:\s*([0-9.]+)\s*ms\s+P99:\s*([0-9.]+)\s*ms/i.exec(text);
  return {
    avgMs: avg ? Number(avg[1]) : null,
    p50Ms: pct ? Number(pct[1]) : null,
    p95Ms: pct ? Number(pct[2]) : null,
    p99Ms: pct ? Number(pct[3]) : null,
  };
}

function parseEntityCount(text) {
  const m = /count:\s*(\d+)/i.exec(text) || /Test passed,\s*count:\s*(\d+)/i.exec(text) || /(\d+)/.exec(text);
  return m ? Number(m[1]) : null;
}

function scatterCoords(n) {
  const xs = [];
  for (let i = 0; i < 8; i++) xs.push(Math.round(-2350 + (4700 * i) / 7));
  const zs = [];
  for (let j = 0; j < 7; j++) zs.push(Math.round(-2350 + (4700 * j) / 6));
  const pts = [];
  for (let j = 0; j < zs.length; j++) {
    for (let i = 0; i < xs.length; i++) {
      if (j === 6 && (i === 0 || i === 1 || i === 2 || i === 5 || i === 6 || i === 7)) continue;
      pts.push({ x: xs[i], z: zs[j] });
    }
  }
  return pts.slice(0, n);
}

function mean(arr) {
  const v = arr.filter(Number.isFinite);
  return v.length ? v.reduce((a, b) => a + b, 0) / v.length : null;
}
function median(arr) {
  const v = arr.filter(Number.isFinite).sort((a, b) => a - b);
  if (!v.length) return null;
  const m = Math.floor(v.length / 2);
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
}
function maxVal(arr) {
  const v = arr.filter(Number.isFinite);
  return v.length ? Math.max(...v) : null;
}

function writeMatchedConfigs(engine, runDir, worldDir, { port, rconPort, rconPass, seed, isNight50, purpurCacheDir }) {
  fs.mkdirSync(runDir, { recursive: true });
  fs.writeFileSync(path.join(runDir, 'eula.txt'), 'eula=true\n');

  const vd = 8;
  const sd = isNight50 ? 8 : 6;
  const props = [
    'server-ip=127.0.0.1',
    `server-port=${port}`,
    'motd=beichenmc v0.2.0 benchmark',
    'gamemode=survival',
    'difficulty=hard',
    'hardcore=false',
    'allow-flight=true',
    'allow-nether=false',
    'spawn-protection=0',
    `view-distance=${vd}`,
    `simulation-distance=${sd}`,
    'entity-broadcast-range-percentage=100',
    'network-compression-threshold=256',
    `level-name=${engine === 'beichen' ? worldDir : 'world'}`,
    'enable-rcon=true',
    `rcon.port=${rconPort}`,
    `rcon.password=${rconPass}`,
    'online-mode=false',
    'max-players=100',
    `level-seed=${seed}`,
    'white-list=false',
    'pause-when-empty-seconds=-1',
    'max-tick-time=120000',
    '',
  ].join('\n');
  fs.writeFileSync(path.join(runDir, 'server.properties'), props);

  if (engine === 'beichen') {
    fs.mkdirSync(path.join(runDir, 'plugins'), { recursive: true });
    fs.writeFileSync(path.join(runDir, 'ops.toml'), '');
    fs.writeFileSync(path.join(runDir, 'server.toml'), [
      `profile = "${isNight50 ? 'survival' : 'vanilla'}"`,
      `profiles_dir = "${REPO_ROOT}/profiles"`,
      'brand = "beichenmc"',
      `ops_file = "${runDir}/ops.toml"`,
      `server_root = "${runDir}"`,
      `plugins_dir = "${runDir}/plugins"`,
      'forwarding = "none"',
      'max_connections = 0',
      'max_connections_per_ip = 0',
      'join_timeout_ticks = 1200',
      'rng_seed = 20261206',
      '[rcon]',
      'bind = "127.0.0.1"',
      '[spawn]',
      'x = 8.0',
      'y = 100.0',
      'z = 8.0',
      '',
    ].join('\n'));

    const yml = isNight50
      ? [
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
          'beichen:',
          '  threading:',
          '    tier2-enabled: true',
          '    tier2-threads: 8',
          '',
        ].join('\n')
      : [
          'config-version: 1',
          'base: purpur',
          'bukkit:',
          '  spawn-limits:',
          '    monsters: 70',
          '    animals: 10',
          '    water-animals: 5',
          '    water-ambient: 20',
          '    axolotls: 5',
          '    ambient: 15',
          'spigot:',
          '  world-settings:',
          '    default:',
          '      mob-spawn-range: 6',
          '      entity-activation-range:',
          '        animals: 16',
          '        monsters: 24',
          '        raiders: 48',
          '        misc: 8',
          '        water: 12',
          '        villagers: 16',
          '      merge-radius:',
          '        item: 3.5',
          '        exp: 4.0',
          'paper-world:',
          '  entities:',
          '    spawning:',
          '      per-player-mob-spawns: true',
          '  collisions:',
          '    max-entity-collisions: 8',
          'beichen:',
          '  threading:',
          '    tier2-enabled: true',
          '    tier2-threads: 8',
          '',
        ].join('\n');
    fs.writeFileSync(path.join(runDir, 'beichenmc.yml'), yml);
  } else {
    // Purpur 26.3 matched config files
    fs.mkdirSync(path.join(runDir, 'config'), { recursive: true });
    // Symlink unpacked bundler libraries/versions so warm boot doesn't re-extract 58 MB jar every rep
    for (const sub of ['libraries', 'versions', 'cache']) {
      const src = path.join(purpurCacheDir, sub);
      if (fs.existsSync(src)) fs.symlinkSync(src, path.join(runDir, sub));
    }

    fs.writeFileSync(path.join(runDir, 'bukkit.yml'), [
      'settings:',
      '  allow-end: false',
      '  warn-on-overload: false',
      '  connection-throttle: -1',
      'spawn-limits:',
      '  monsters: 70',
      '  animals: 10',
      '  water-animals: 5',
      '  water-ambient: 20',
      '  water-underground-creature: 5',
      '  axolotls: 5',
      '  ambient: 15',
      'ticks-per:',
      '  animal-spawns: 400',
      '  monster-spawns: 1',
      '  autosave: 6000',
      '',
    ].join('\n'));

    fs.writeFileSync(path.join(runDir, 'spigot.yml'), isNight50
      ? [
          'settings:',
          '  timeout-time: 120',
          'world-settings:',
          '  default:',
          '    mob-spawn-range: 8',
          '    entity-activation-range:',
          '      animals: 128',
          '      monsters: 128',
          '      raiders: 128',
          '      misc: 128',
          '      water: 128',
          '      villagers: 128',
          '',
        ].join('\n')
      : [
          'settings:',
          '  timeout-time: 120',
          'world-settings:',
          '  default:',
          '    mob-spawn-range: 6',
          '    entity-activation-range:',
          '      animals: 16',
          '      monsters: 24',
          '      raiders: 48',
          '      misc: 8',
          '      water: 12',
          '      villagers: 16',
          '    merge-radius:',
          '      item: 3.5',
          '      exp: 4.0',
          '',
        ].join('\n'));

    fs.writeFileSync(path.join(runDir, 'config', 'paper-world-defaults.yml'), [
      '_version: 31',
      'entities:',
      '  spawning:',
      `    per-player-mob-spawns: ${isNight50 ? 'false' : 'true'}`,
      'collisions:',
      '  max-entity-collisions: 8',
      '',
    ].join('\n'));
  }
}

async function ensurePurpurUnpacked(opts, cacheDir) {
  if (fs.existsSync(path.join(cacheDir, 'versions'))) return;
  console.log('[setup] Pre-unpacking Purpur 26.3 bundler cache once...');
  fs.rmSync(cacheDir, { recursive: true, force: true });
  fs.mkdirSync(cacheDir, { recursive: true });
  fs.writeFileSync(path.join(cacheDir, 'eula.txt'), 'eula=true\n');
  fs.writeFileSync(path.join(cacheDir, 'server.properties'), 'server-port=25989\nonline-mode=false\nallow-nether=false\n');
  fs.writeFileSync(path.join(cacheDir, 'bukkit.yml'), 'settings:\n  allow-end: false\n');
  const srv = spawn(opts.javaBin, ['-Xms1G', '-Xmx1G', '-jar', opts.purpurJar, 'nogui'], {
    cwd: cacheDir, stdio: ['pipe', 'pipe', 'pipe'],
  });
  let done = false, exited = false;
  srv.stdout.on('data', (b) => { if (/Done \([0-9.]+s\)! For help/i.test(b.toString('utf8'))) done = true; });
  srv.on('exit', () => { exited = true; });
  const dl = Date.now() + 120000;
  while (!done && !exited && Date.now() < dl) await sleep(200);
  try { srv.stdin.write('stop\n'); } catch {}
  while (!exited) await sleep(200);
  fs.rmSync(path.join(cacheDir, 'world'), { recursive: true, force: true });
  console.log('[setup] Purpur bundler cache ready.');
}

async function runScenario({ opts, purpurCacheDir, scenario, engine, rep }) {
  const isNight50 = scenario === 'night50';
  const label = `${scenario}-${engine}-r${rep}`;
  const runDir = path.join(opts.workRoot, label);
  fs.rmSync(runDir, { recursive: true, force: true });
  fs.mkdirSync(runDir, { recursive: true });

  const worldDir = path.join(runDir, 'world');
  const snapSrc = isNight50 ? opts.nightSnap : opts.worldSnap;
  fs.cpSync(snapSrc, worldDir, { recursive: true });
  fs.rmSync(path.join(worldDir, 'playerdata'), { recursive: true, force: true });
  fs.rmSync(path.join(worldDir, 'players'), { recursive: true, force: true });

  const port = engine === 'beichen' ? 25970 : 25975;
  const rconPort = port + 1;
  const rconPass = 'shootout2026';

  writeMatchedConfigs(engine, runDir, worldDir, {
    port, rconPort, rconPass, seed: opts.seed, isNight50, purpurCacheDir,
  });

  const preQuiet = await sampleHostQuiet(2000);
  const tBoot0 = performance.now();

  let srv;
  if (engine === 'beichen') {
    srv = spawn('taskset', ['-c', opts.serverCpus, opts.beichenBin, path.join(runDir, 'server.toml'), '--accept-eula'], {
      cwd: REPO_ROOT,
      env: { ...process.env, BEICHEN_DATA_DIR: opts.dataDir, BEICHEN_AUTOSAVE_TICKS: '120000' },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  } else {
    srv = spawn('taskset', ['-c', opts.serverCpus, opts.javaBin, ...AIKAR_JVM_FLAGS, '-jar', opts.purpurJar, 'nogui'], {
      cwd: runDir,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  }

  let booted = false, exited = false;
  const tailLogs = [];
  const onData = (b) => {
    for (const l of b.toString('utf8').split(/\r?\n/)) {
      if (!l) continue;
      tailLogs.push(l);
      if (tailLogs.length > 100) tailLogs.shift();
      if (/Done \([0-9.]+s\)! For help/i.test(l) || l.includes(')! For help, type')) booted = true;
    }
  };
  srv.stdout.on('data', onData);
  srv.stderr.on('data', onData);
  srv.on('exit', () => { exited = true; });

  const bootDeadline = Date.now() + 120000;
  while (!booted && !exited && Date.now() < bootDeadline) await sleep(150);
  const bootSec = (performance.now() - tBoot0) / 1000;
  if (!booted) {
    console.error(`[${label}] BOOT FAILED:\n` + tailLogs.slice(-40).join('\n'));
    try { srv.kill('SIGKILL'); } catch {}
    throw new Error(`Boot failed for ${label}`);
  }
  const cmdline = fs.readFileSync(`/proc/${srv.pid}/cmdline`, 'utf8').replace(/\0/g, ' ').trim();
  console.log(`[${label}] booted in ${bootSec.toFixed(2)}s (pid=${srv.pid}, pre_busy=${preQuiet.host_busy_pct}%)`);

  const rc = rcon.client('127.0.0.1', rconPort, rconPass, { timeoutMs: 30000 });
  await rc.ready;
  const rcmd = async (c) => (await rc.cmd(c)).text || '';

  await rcmd('gamerule advance_time false');
  await rcmd('gamerule advance_weather false');
  await rcmd('weather clear 100000');

  if (isNight50) {
    await rcmd('worldborder center 0 0');
    await rcmd('worldborder set 5000');
    await rcmd('time set 18000');
    await rcmd('gamerule spawn_mobs false');
    await rcmd('gamerule spawn_monsters false');
  } else {
    await rcmd('time set 6000');
    await rcmd('gamerule spawn_mobs false');
    await rcmd('gamerule spawn_monsters false');
  }

  const botsCount = scenario === 'idle' ? 0 : (scenario === 'pvp30' ? 30 : 50);
  const shardsCount = scenario === 'pvp30' ? 3 : 5;
  const shards = [];
  const allNames = Array.from({ length: botsCount }, (_, i) => `Sb${String(i + 1).padStart(2, '0')}`);

  let reqSeq = 1;
  const pollShards = async () => {
    if (!shards.length) return { online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0, spawnMsList: [] };
    const reqId = reqSeq++;
    const rs = await Promise.all(shards.map((w) => new Promise((res) => {
      const t = setTimeout(() => res({ online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0, spawnMsList: [] }), 5000);
      const h = (m) => {
        if (m && m.type === 'status' && m.reqId === reqId) { clearTimeout(t); w.off('message', h); res(m); }
      };
      w.on('message', h);
      try { w.send({ type: 'status', reqId }); } catch { clearTimeout(t); res({ online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0, spawnMsList: [] }); }
    })));
    return rs.reduce((a, r) => ({
      online: a.online + (r.online || 0),
      kicks: a.kicks + (r.kicks || 0),
      reconnects: a.reconnects + (r.reconnects || 0),
      decodeErrors: a.decodeErrors + (r.decodeErrors || 0),
      chunksLoaded: a.chunksLoaded + (r.chunksLoaded || 0),
      spawnMsList: a.spawnMsList.concat(r.spawnMsList || []),
    }), { online: 0, kicks: 0, reconnects: 0, decodeErrors: 0, chunksLoaded: 0, spawnMsList: [] });
  };

  if (botsCount > 0) {
    const perShard = Math.ceil(botsCount / shardsCount);
    for (let s = 0; s < shardsCount; s++) {
      const slice = allNames.slice(s * perShard, (s + 1) * perShard);
      if (!slice.length) continue;
      const w = fork(WORKER_SCRIPT, [JSON.stringify({
        shardId: s, host: '127.0.0.1', port, names: slice,
        initialDelayMs: s * 160, staggerMs: 650,
      })], { stdio: ['ignore', 'inherit', 'inherit', 'ipc'] });
      w.on('message', (m) => { if (m && m.type === 'log') console.log(`[${label}] ${m.text}`); });
      shards.push(w);
    }

    const joinDeadline = Date.now() + 180000;
    let st = await pollShards();
    while (st.online < botsCount && Date.now() < joinDeadline) {
      await sleep(1000);
      st = await pollShards();
    }
    if (st.online < botsCount) {
      throw new Error(`[${label}] Only ${st.online}/${botsCount} bots joined`);
    }
    console.log(`[${label}] ${st.online}/${botsCount} bots joined (kicks=${st.kicks}, median_spawn=${median(st.spawnMsList)?.toFixed(0)}ms)`);

    await rcmd('effect give @a resistance 99999 4 true');
    await rcmd('effect give @a saturation 99999 4 true');
    await rcmd('effect give @a water_breathing 99999 1 true');

    if (scenario === 'walk50') {
      await rcmd('spreadplayers 8 8 4 35 false @a');
      await sleep(2500);
      for (const w of shards) w.send({ type: 'mode', mode: 'walk' });
    } else if (scenario === 'pvp30') {
      // Compact 18x18 arena cluster so bots constantly melee-engage
      await rcmd('spreadplayers 8 8 2 14 false @a');
      await sleep(2500);
      for (const w of shards) w.send({ type: 'mode', mode: 'pvp-swarm' });
    } else if (scenario === 'night50') {
      const coords = scatterCoords(botsCount);
      for (let i = 0; i < botsCount; i++) {
        const { x, z } = coords[i];
        let resp = await rcmd(`spreadplayers ${x} ${z} 0 80 false ${allNames[i]}`);
        if (!/spread/i.test(resp)) resp = await rcmd(`spreadplayers ${x} ${z} 0 220 false ${allNames[i]}`);
        if (!/spread/i.test(resp)) await rcmd(`tp ${allNames[i]} ${x} 80 ${z}`);
      }
      // Wait for scattered chunks to settle
      let prevC = 0, stable = 0;
      for (let i = 0; i < 60; i++) {
        await sleep(2000);
        const s2 = await pollShards();
        const dc = s2.chunksLoaded - prevC;
        prevC = s2.chunksLoaded;
        if (dc < 25) { stable++; if (stable >= 3) break; } else stable = 0;
      }
      await rcmd('gamerule spawn_mobs true');
      await rcmd('gamerule spawn_monsters true');
      await rcmd('time set 18000');
      for (const w of shards) w.send({ type: 'mode', mode: 'night-patrol' });
    }
  }

  // Warmup window (excluded from measurements so JVM C2 JIT & caches reach steady state)
  const warmupSec = scenario === 'idle' ? 10 : (isNight50 ? 50 : 20);
  const measureSec = scenario === 'idle' ? 30 : (isNight50 ? 65 : 75);
  console.log(`[${label}] warmup ${warmupSec}s -> measure ${measureSec}s...`);
  await sleep(warmupSec * 1000);

  // Measured window
  const sampler = startLinuxProcSampler(srv.pid, 1000);
  const cpuStart = readCpuTotals();
  const tickSamples = [];
  const entitySamples = [];
  const tMeas0 = Date.now();
  let iter = 0;
  while ((Date.now() - tMeas0) / 1000 < measureSec) {
    await sleep(5000);
    iter++;
    const tq = parseTickQuery(await rcmd('tick query'));
    tickSamples.push({ tSec: Number(((Date.now() - tMeas0) / 1000).toFixed(1)), ...tq });
    if (isNight50 && iter % 2 === 1) {
      const ent = parseEntityCount(await rcmd('execute if entity @e[type=!player]'));
      if (ent !== null) entitySamples.push(ent);
    }
  }
  const cpuEnd = readCpuTotals();
  const procSamples = sampler.stop();
  const finalBots = await pollShards();
  const phasesRaw = engine === 'beichen' ? await rcmd('tps phases') : null;
  const hostDuringBusy = cpuEnd.total > cpuStart.total
    ? Number((((cpuEnd.total - cpuStart.total - (cpuEnd.idle - cpuStart.idle)) / (cpuEnd.total - cpuStart.total)) * 100).toFixed(2))
    : null;

  // Teardown
  for (const w of shards) try { w.send({ type: 'stop' }); } catch {}
  await sleep(1000);
  await rcmd('stop').catch(() => {});
  rc.close();
  const sd = Date.now() + 45000;
  while (!exited && Date.now() < sd) await sleep(200);
  if (!exited) try { srv.kill('SIGKILL'); } catch {}
  fs.rmSync(runDir, { recursive: true, force: true });

  const msptAvg = mean(tickSamples.map((s) => s.avgMs));
  const res = {
    label, scenario, engine, rep,
    boot_sec: Number(bootSec.toFixed(3)),
    bots: botsCount,
    mspt_avg_mean: msptAvg !== null ? Number(msptAvg.toFixed(3)) : null,
    mspt_p50_mean: mean(tickSamples.map((s) => s.p50Ms)) !== null ? Number(mean(tickSamples.map((s) => s.p50Ms)).toFixed(3)) : null,
    mspt_p95_mean: mean(tickSamples.map((s) => s.p95Ms)) !== null ? Number(mean(tickSamples.map((s) => s.p95Ms)).toFixed(3)) : null,
    mspt_p99_mean: mean(tickSamples.map((s) => s.p99Ms)) !== null ? Number(mean(tickSamples.map((s) => s.p99Ms)).toFixed(3)) : null,
    mspt_p95_max: maxVal(tickSamples.map((s) => s.p95Ms)),
    tps_est: msptAvg ? Number(Math.min(20.0, 1000.0 / msptAvg).toFixed(2)) : null,
    rss_mib_mean: mean(procSamples.map((s) => s.rssMiB)) !== null ? Number(mean(procSamples.map((s) => s.rssMiB)).toFixed(1)) : null,
    rss_mib_peak: maxVal(procSamples.map((s) => s.rssMiB)) !== null ? Number(maxVal(procSamples.map((s) => s.rssMiB)).toFixed(1)) : null,
    cpu_pct_mean: mean(procSamples.map((s) => s.cpuPct)) !== null ? Number(mean(procSamples.map((s) => s.cpuPct)).toFixed(1)) : null,
    entities_mean: entitySamples.length ? Math.round(mean(entitySamples)) : null,
    bots_online_final: finalBots.online,
    kicks: finalBots.kicks,
    reconnects: finalBots.reconnects,
    decode_errors: finalBots.decodeErrors,
    spawn_ms_median: median(finalBots.spawnMsList),
    pre_quiet: preQuiet,
    host_busy_during_pct: hostDuringBusy,
    cmdline,
    tick_samples: tickSamples,
    phases_raw: phasesRaw,
  };
  console.log(
    `[${label}] DONE: MSPT=${res.mspt_avg_mean}ms (p50=${res.mspt_p50_mean}, p95=${res.mspt_p95_mean}, p99=${res.mspt_p99_mean}) ` +
    `TPS=${res.tps_est} | RSS=${res.rss_mib_mean}/${res.rss_mib_peak}MiB | CPU=${res.cpu_pct_mean}% | ent=${res.entities_mean ?? '-'} | kicks=${res.kicks}`
  );
  return res;
}

(async () => {
  const opts = parseArgs(process.argv.slice(2));
  const purpurSha = sha256File(opts.purpurJar);
  if (purpurSha !== PURPUR_EXPECTED_SHA256) {
    throw new Error(`Purpur SHA256 mismatch: got ${purpurSha}, expected ${PURPUR_EXPECTED_SHA256}`);
  }
  const purpurCacheDir = path.join(opts.workRoot, '_purpur_bundler_cache');
  await ensurePurpurUnpacked(opts, purpurCacheDir);

  let javaVer = '';
  try { javaVer = execFileSync(opts.javaBin, ['-version'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }); }
  catch (e) { javaVer = (e.stderr || e.stdout || '').toString().trim().split('\n')[0]; }
  if (!javaVer) {
    try { javaVer = execFileSync('sh', ['-c', `${opts.javaBin} -version 2>&1 | head -n 1`], { encoding: 'utf8' }).trim(); } catch {}
  }

  const allRuns = [];
  for (const scenario of opts.scenarios) {
    if (scenario === 'night50' && (!opts.nightSnap || !fs.existsSync(opts.nightSnap))) {
      console.log('[skip] night50: no --night-snap provided');
      continue;
    }
    // ABBA interleaved order: beichen r1 -> purpur r1 -> purpur r2 -> beichen r2
    const plan = [
      ['beichen', 1],
      ['purpur', 1],
      ['purpur', 2],
      ['beichen', 2],
    ];
    for (const [engine, rep] of plan) {
      const r = await runScenario({ opts, purpurCacheDir, scenario, engine, rep });
      allRuns.push(r);
      // Persist incrementally after each run
      const payload = {
        meta: {
          date_utc: new Date().toISOString(),
          cpu: os.cpus()[0]?.model,
          kernel: execFileSync('uname', ['-sr'], { encoding: 'utf8' }).trim(),
          server_cpus: opts.serverCpus,
          beichen_bin: opts.beichenBin,
          purpur_jar: path.basename(opts.purpurJar),
          purpur_sha256: purpurSha,
          java_version: javaVer,
          purpur_jvm_flags: AIKAR_JVM_FLAGS,
          seed: opts.seed,
        },
        runs: allRuns,
      };
      fs.mkdirSync(path.dirname(opts.outPath), { recursive: true });
      fs.writeFileSync(opts.outPath, JSON.stringify(payload, null, 2));
    }
  }
  console.log(`\nSHOOTOUT_ALL_DONE -> ${opts.outPath}`);
})();
