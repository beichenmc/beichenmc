#!/usr/bin/env node
'use strict';
// Reproducible live 80-bot WASM boundary benchmark:
// Compares no-plugin vs bench_move_legacy.wasm (160 crossings/tick) vs
// bench_tick_batch.wasm (1 batched crossing/tick via beichenmc:tick-batch@0.1.0),
// capturing /tick query, /tps phases, guest BENCH_STATS, and /profiler reports.
//
// Usage:
//   taskset -c 12-19 node tools/bench/tick_batch_live80.js \
//     --bin ./target/dist/beichenmc \
//     --wasm-dir ./crates/plugin-fixtures/target/wasm32-wasip2/release \
//     --world-snap ./run/bench-v020/world-r256 \
//     --server-cpus 0-7 \
//     --out ./run/bench-v020/tick_batch_live80.json

const fs = require('fs');
const path = require('path');
const { spawn, fork } = require('child_process');
const rcon = require('./rcon');

const REPO_ROOT = path.resolve(__dirname, '../..');
const WORKER = path.join(__dirname, 'uhc_night50_worker.js');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function parseArgs(argv) {
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k.startsWith('--')) a[k.slice(2)] = argv[++i];
    else throw new Error('unexpected arg: ' + k);
  }
  return {
    bin: path.resolve(a.bin || path.join(REPO_ROOT, 'target/dist/beichenmc')),
    wasmDir: path.resolve(a['wasm-dir'] || path.join(REPO_ROOT, 'crates/plugin-fixtures/target/wasm32-wasip2/release')),
    worldSnap: a['world-snap'] ? path.resolve(a['world-snap']) : null,
    workRoot: path.resolve(a['work-root'] || path.join(REPO_ROOT, 'run/tickbatch-runs')),
    outPath: path.resolve(a.out || path.join(REPO_ROOT, 'run/tickbatch-runs/tick_batch_live80.json')),
    dataDir: path.resolve(a['data-dir'] || path.join(REPO_ROOT, 'vanilla-data')),
    serverCpus: a['server-cpus'] || '0-7',
    bots: Number(a.bots || 80),
    shards: Number(a.shards || 8),
    warmupSec: Number(a['warmup-sec'] || 20),
    measureSec: Number(a['measure-sec'] || 60),
  };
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

function parseTps(text) {
  const m = /([0-9.]+)\s*\(([0-9.]+)\s*MSPT\)\s*worst 5s\/1m:\s*([0-9.]+)\/([0-9.]+)ms/i.exec(text);
  return {
    tps: m ? Number(m[1]) : null,
    mspt: m ? Number(m[2]) : null,
    worst5sMs: m ? Number(m[3]) : null,
    worst1mMs: m ? Number(m[4]) : null,
  };
}

function parsePhases(text) {
  const phases = {};
  for (const line of text.split('\n')) {
    const m = /^\s*([a-z0-9_-]+)\s+([0-9.]+)\s+avg\s+([0-9.]+)\s+max\s+\(\s*([0-9.]+)%\)\s*\|\s*[a-z0-9_-]+\s+([0-9.]+)\s+avg\s+([0-9.]+)\s+max\s+\(\s*([0-9.]+)%\)/i.exec(line);
    if (m) {
      phases[m[1]] = {
        avg100Ms: Number(m[2]), max100Ms: Number(m[3]), pct100: Number(m[4]),
        avg1200Ms: Number(m[5]), max1200Ms: Number(m[6]), pct1200: Number(m[7]),
      };
    }
  }
  return phases;
}

function startLinuxProcSampler(pid, intervalMs) {
  const samples = [];
  let prev = null;
  const readOnce = () => {
    try {
      const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
      const mRss = /^VmRSS:\s+(\d+)\s+kB/m.exec(status);
      const rssMiB = mRss ? Number(mRss[1]) / 1024 : null;
      const stat = fs.readFileSync(`/proc/${pid}/stat`, 'utf8');
      const rp = stat.lastIndexOf(')');
      const f = stat.slice(rp + 2).trim().split(/\s+/);
      const cpuSec = (Number(f[11]) + Number(f[12])) / 100;
      const t = Date.now();
      let cpuPct = null;
      if (prev && t > prev.t) cpuPct = ((cpuSec - prev.cpuSec) / ((t - prev.t) / 1000)) * 100;
      prev = { t, cpuSec };
      if (rssMiB !== null) samples.push({ t, rssMiB, cpuPct });
    } catch {}
  };
  readOnce();
  const id = setInterval(readOnce, intervalMs);
  return { stop() { clearInterval(id); return samples; } };
}

async function runOne(opts, { label, wasmPath }) {
  const runDir = path.join(opts.workRoot, label);
  fs.rmSync(runDir, { recursive: true, force: true });
  fs.mkdirSync(path.join(runDir, 'plugins'), { recursive: true });
  if (wasmPath) fs.copyFileSync(wasmPath, path.join(runDir, 'plugins', path.basename(wasmPath)));
  fs.writeFileSync(path.join(runDir, 'ops.toml'), '');
  fs.writeFileSync(path.join(runDir, 'eula.txt'), 'eula=true\n');

  const port = 25960;
  const rconPort = 25961;
  const rconPass = 'tbbench';
  const worldDir = path.join(runDir, 'world');

  if (opts.worldSnap && fs.existsSync(opts.worldSnap)) {
    fs.cpSync(opts.worldSnap, worldDir, { recursive: true });
    fs.rmSync(path.join(worldDir, 'playerdata'), { recursive: true, force: true });
  }

  fs.writeFileSync(path.join(runDir, 'server.toml'), [
    `profile = "${opts.worldSnap ? 'vanilla' : 'survival'}"`,
    `profiles_dir = "${REPO_ROOT}/profiles"`,
    'brand = "beichenmc"',
    `ops_file = "${runDir}/ops.toml"`,
    `server_root = "${runDir}"`,
    `plugins_dir = "${runDir}/plugins"`,
    'forwarding = "none"',
    'max_connections = 0',
    'max_connections_per_ip = 0',
    'join_timeout_ticks = 1200',
    '[rcon]',
    'bind = "127.0.0.1"',
    '[spawn]',
    'x = 8.0',
    'y = 100.0',
    'z = 8.0',
    '',
  ].join('\n'));

  fs.writeFileSync(path.join(runDir, 'server.properties'), [
    'server-ip=127.0.0.1',
    `server-port=${port}`,
    'gamemode=survival',
    'difficulty=peaceful',
    'allow-flight=true',
    'allow-nether=false',
    'spawn-protection=0',
    'view-distance=6',
    'simulation-distance=6',
    'network-compression-threshold=256',
    `level-name=${worldDir}`,
    'enable-rcon=true',
    `rcon.port=${rconPort}`,
    `rcon.password=${rconPass}`,
    'online-mode=false',
    `max-players=${opts.bots + 20}`,
    'level-seed=332303982',
    'max-tick-time=120000',
    '',
  ].join('\n'));

  fs.writeFileSync(path.join(runDir, 'beichenmc.yml'), 'config-version: 1\nbase: vanilla\n');

  const env = { ...process.env, BEICHEN_DATA_DIR: opts.dataDir, BEICHEN_AUTOSAVE_TICKS: '120000' };
  const srvCmd = (process.platform === 'linux' && opts.serverCpus) ? 'taskset' : opts.bin;
  const srvArgs = (process.platform === 'linux' && opts.serverCpus)
    ? ['-c', opts.serverCpus, opts.bin, path.join(runDir, 'server.toml'), '--accept-eula']
    : [path.join(runDir, 'server.toml'), '--accept-eula'];

  const srv = spawn(srvCmd, srvArgs, { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] });
  let booted = false, exited = false, statsLine = null;
  const logs = [];
  const onChunk = (c) => {
    for (const l of c.toString('utf8').split(/\r?\n/)) {
      if (!l) continue;
      logs.push(l);
      if (logs.length > 100) logs.shift();
      if (l.includes(')! For help, type')) booted = true;
      if (l.includes('BENCH_STATS')) statsLine = l.trim();
    }
  };
  srv.stdout.on('data', onChunk);
  srv.stderr.on('data', onChunk);
  srv.on('exit', () => { exited = true; });

  const bootDeadline = Date.now() + 90000;
  while (!booted && !exited && Date.now() < bootDeadline) await sleep(200);
  if (!booted) throw new Error(`Server failed to boot for ${label}:\n${logs.join('\n')}`);

  const rc = rcon.client('127.0.0.1', rconPort, rconPass, { timeoutMs: 30000 });
  await rc.ready;
  const rcmd = async (c) => (await rc.cmd(c)).text || '';

  await rcmd('gamerule spawn_mobs false');
  await rcmd('gamerule advance_time false');
  await rcmd('time set 6000');

  const names = Array.from({ length: opts.bots }, (_, i) => `TbBot${String(i + 1).padStart(2, '0')}`);
  const perShard = Math.ceil(opts.bots / opts.shards);
  const shards = [];
  for (let s = 0; s < opts.shards; s++) {
    const slice = names.slice(s * perShard, (s + 1) * perShard);
    if (!slice.length) continue;
    shards.push(fork(WORKER, [JSON.stringify({
      shardId: s, host: '127.0.0.1', port, names: slice,
      initialDelayMs: s * 120, staggerMs: 450,
    })], { stdio: ['ignore', 'inherit', 'inherit', 'ipc'] }));
  }

  let reqSeq = 1;
  const pollShards = async () => {
    const reqId = reqSeq++;
    const rs = await Promise.all(shards.map((w) => new Promise((res) => {
      const t = setTimeout(() => res({ online: 0, kicks: 0, decodeErrors: 0 }), 5000);
      const h = (m) => { if (m && m.type === 'status' && m.reqId === reqId) { clearTimeout(t); w.off('message', h); res(m); } };
      w.on('message', h);
      try { w.send({ type: 'status', reqId }); } catch { clearTimeout(t); res({ online: 0, kicks: 0, decodeErrors: 0 }); }
    })));
    return rs.reduce((a, r) => ({
      online: a.online + (r.online || 0),
      kicks: a.kicks + (r.kicks || 0),
      decodeErrors: a.decodeErrors + (r.decodeErrors || 0),
    }), { online: 0, kicks: 0, decodeErrors: 0 });
  };

  const joinDeadline = Date.now() + 180000;
  let st = await pollShards();
  while (st.online < opts.bots && Date.now() < joinDeadline) {
    await sleep(1000);
    st = await pollShards();
  }
  if (st.online < opts.bots) throw new Error(`Only ${st.online}/${opts.bots} joined for ${label}`);

  await rcmd('effect give @a resistance 99999 4 true');
  await rcmd('effect give @a saturation 99999 4 true');
  await rcmd('spreadplayers 0 0 8 120 false @a');
  await sleep(4000);

  for (const w of shards) try { w.send({ type: 'walk', enabled: true }); } catch {}
  await sleep(opts.warmupSec * 1000);

  await rcmd('profiler start --thread tick --interval 1').catch(() => {});
  const sampler = startLinuxProcSampler(srv.pid, 2000);
  const tickSamples = [];
  const tpsSamples = [];
  const t0 = Date.now();
  while ((Date.now() - t0) / 1000 < opts.measureSec) {
    await sleep(5000);
    tickSamples.push(parseTickQuery(await rcmd('tick query')));
    tpsSamples.push(parseTps(await rcmd('tps')));
  }

  const profStop = await rcmd('profiler stop').catch(() => '');
  const phasesRaw = await rcmd('tps phases');
  const phases = parsePhases(phasesRaw);
  const finalBots = await pollShards();
  const proc = sampler.stop();

  for (const w of shards) try { w.send({ type: 'stop' }); } catch {}
  await sleep(1500);
  await rcmd('stop');
  rc.close();
  const sd = Date.now() + 30000;
  while (!exited && Date.now() < sd) await sleep(200);
  if (!exited) try { srv.kill('SIGKILL'); } catch {}

  const mean = (arr) => { const v = arr.filter(Number.isFinite); return v.length ? v.reduce((a, b) => a + b, 0) / v.length : null; };
  const maxV = (arr) => { const v = arr.filter(Number.isFinite); return v.length ? Math.max(...v) : null; };

  return {
    label, bots: opts.bots, wasm: wasmPath ? path.basename(wasmPath) : null,
    bench_stats: statsLine || (wasmPath ? '(not logged)' : 'mode=none'),
    mspt_avg_mean: mean(tickSamples.map((s) => s.avgMs)),
    mspt_p50_mean: mean(tickSamples.map((s) => s.p50Ms)),
    mspt_p95_mean: mean(tickSamples.map((s) => s.p95Ms)),
    mspt_p99_mean: mean(tickSamples.map((s) => s.p99Ms)),
    tps_mean: mean(tpsSamples.map((s) => s.tps)),
    cpu_pct_mean: mean(proc.map((s) => s.cpuPct)),
    rss_mib_max: maxV(proc.map((s) => s.rssMiB)),
    bots_online_final: finalBots.online,
    kicks: finalBots.kicks,
    decode_errors: finalBots.decodeErrors,
    phases, phases_raw: phasesRaw, profiler_stop_reply: profStop.trim(),
  };
}

(async () => {
  const opts = parseArgs(process.argv.slice(2));
  const runs = [
    await runOne(opts, { label: 'walk80-no-plugin', wasmPath: null }),
    await runOne(opts, { label: 'walk80-legacy-move', wasmPath: path.join(opts.wasmDir, 'bench_move_legacy.wasm') }),
    await runOne(opts, { label: 'walk80-tick-batch', wasmPath: path.join(opts.wasmDir, 'bench_tick_batch.wasm') }),
  ];
  fs.mkdirSync(path.dirname(opts.outPath), { recursive: true });
  fs.writeFileSync(opts.outPath, JSON.stringify({ meta: { date_utc: new Date().toISOString(), bots: opts.bots }, runs }, null, 2));
  console.log(`Saved ${opts.outPath}`);
})();
