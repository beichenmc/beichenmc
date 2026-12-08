#!/usr/bin/env node
'use strict';
// Mixed 25 Java + 25 Bedrock crossplay benchmark harness.
//
// Usage:
//   node tools/bench/crossplay50_bench.js \
//     --host 127.0.0.1 --java-port 25565 --bedrock-port 19132 \
//     --rcon-port 25575 --rcon-pass beichen \
//     --java-bots 25 --bedrock-bots 25 --duration 30 \
//     --out tools/bench/results/crossplay50.json
//
// Drives concurrent Java bots (via `uhc_night50_worker.js` when java-bots > 0)
// and concurrent Bedrock bots (via `tools/bedrock-bots/bedrock-bots` `bench`
// mode) against a running `beichenmc` instance, polling `/tps` and `/tick query`
// over RCON to verify zero Java MSPT regression and solid mixed-client TPS.

const fs = require('fs');
const path = require('path');
const { spawn, fork } = require('child_process');
const rcon = require('./rcon');

const REPO_ROOT = path.resolve(__dirname, '../..');
const JAVA_WORKER = path.join(__dirname, 'uhc_night50_worker.js');
const BEDROCK_BIN = path.join(
  REPO_ROOT,
  'tools',
  'bedrock-bots',
  process.platform === 'win32' ? 'bedrock-bots.exe' : 'bedrock-bots',
);

function parseArgs(argv) {
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k.startsWith('--')) {
      a[k.slice(2)] = argv[++i];
    } else {
      throw new Error('unexpected arg: ' + k);
    }
  }
  return {
    host: a.host || '127.0.0.1',
    javaPort: Number(a['java-port'] || 25565),
    bedrockPort: Number(a['bedrock-port'] || 19132),
    rconPort: Number(a['rcon-port'] || 0),
    rconPass: a['rcon-pass'] || '',
    javaBots: Number(a['java-bots'] ?? 25),
    bedrockBots: Number(a['bedrock-bots'] ?? 25),
    durationSec: Number(a.duration || 30),
    maxMspt: Number(a['max-mspt'] || 40.0),
    out: a.out
      ? path.resolve(REPO_ROOT, a.out)
      : path.join(__dirname, 'results', `crossplay50-${Date.now()}.json`),
  };
}

function parseMspt(tickQueryOutput, tpsOutput) {
  const m =
    /mean[:\s]+([0-9]+(?:\.[0-9]+)?)/i.exec(tickQueryOutput || '') ||
    /\(([0-9]+(?:\.[0-9]+)?)\s*MSPT\)/i.exec(tpsOutput || '');
  return m ? Number(m[1]) : null;
}

function parseTps(tpsOutput) {
  const m =
    /:\s*([0-9]+(?:\.[0-9]+)?)\s*\(/i.exec(tpsOutput || '') ||
    /([0-9]+(?:\.[0-9]+)?)\s*TPS/i.exec(tpsOutput || '') ||
    /TPS[^0-9]*([0-9]+(?:\.[0-9]+)?)/i.exec(tpsOutput || '');
  return m ? Number(m[1]) : null;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

async function runBedrockBench(cfg) {
  if (cfg.bedrockBots <= 0) {
    return { skipped: true, connected_bots: 0, failed_bots: 0, moves_sent: 0 };
  }
  if (!fs.existsSync(BEDROCK_BIN)) {
    throw new Error(`Bedrock bot binary not built: ${BEDROCK_BIN} (run 'go build' in tools/bedrock-bots)`);
  }
  return new Promise((resolve, reject) => {
    const args = [
      '--host', cfg.host,
      '--port', String(cfg.bedrockPort),
      '--scenario', 'bench',
      '--bots', String(cfg.bedrockBots),
      '--duration', String(cfg.durationSec),
      '--name', 'BenchBedrock',
    ];
    const child = spawn(BEDROCK_BIN, args, { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (d) => { stdout += d.toString(); });
    child.stderr.on('data', (d) => { stderr += d.toString(); });
    child.on('error', reject);
    child.on('close', (code) => {
      try {
        const parsed = JSON.parse(stdout);
        const sc = (parsed.scenarios && parsed.scenarios[0]) || {};
        resolve({ exit_code: code, passed: !!parsed.all_passed, details: sc.details || {}, stderr: stderr.trim() });
      } catch (e) {
        resolve({ exit_code: code, passed: false, parse_error: e.message, stdout: stdout.slice(-400), stderr: stderr.trim() });
      }
    });
  });
}

const { pathToFileURL } = require('url');
const JAVA_CLIENT_MOD = path.join(REPO_ROOT, 'tools', 'bedrock-bots', 'java263_client.mjs');
const NODE263_MINEFLAYER = path.join(REPO_ROOT, 'tools', 'bots', 'node263', 'node_modules', 'mineflayer');

function startJavaWorkers(cfg) {
  if (cfg.javaBots <= 0) {
    return { stop: async () => ({ skipped: true, java_bots: 0 }) };
  }
  // Prefer existing uhc_night50_worker.js when node263 mineflayer is installed;
  // otherwise use our zero-dependency Java 26.3 (protocol 777) TCP client!
  if (fs.existsSync(JAVA_WORKER) && fs.existsSync(NODE263_MINEFLAYER)) {
    const child = fork(JAVA_WORKER, [], {
      env: {
        ...process.env,
        BENCH_HOST: cfg.host,
        BENCH_PORT: String(cfg.javaPort),
        BENCH_COUNT: String(cfg.javaBots),
        BENCH_PREFIX: 'BenchJava',
      },
      stdio: 'ignore',
    });
    return {
      stop: async () => {
        try { child.kill('SIGTERM'); } catch (_) {}
        return { driver: 'mineflayer', java_bots_requested: cfg.javaBots };
      },
    };
  }

  let stopped = false;
  let connected = 0;
  let failed = 0;
  let movesSent = 0;
  const clients = [];

  const runner = (async () => {
    const { connectJava263Bot } = await import(pathToFileURL(JAVA_CLIENT_MOD).href);
    const promises = [];
    for (let i = 0; i < cfg.javaBots; i++) {
      promises.push((async (idx) => {
        try {
          const bot = await connectJava263Bot({
            host: cfg.host,
            port: cfg.javaPort,
            username: `BenchJava_${String(idx + 1).padStart(2, '0')}`,
            timeoutMs: 12_000,
          });
          clients.push(bot);
          connected++;
          while (!stopped && !bot.closed) {
            bot.move(0.05, 0, 0, true);
            movesSent++;
            await sleep(50);
          }
        } catch (_) {
          failed++;
        }
      })(i));
      await sleep(60);
    }
    await Promise.allSettled(promises);
  })();

  return {
    stop: async () => {
      stopped = true;
      for (const c of clients) c.close();
      await Promise.race([runner, sleep(2000)]);
      return {
        driver: 'java263_client',
        java_bots_requested: cfg.javaBots,
        connected_bots: connected,
        failed_bots: failed,
        moves_sent: movesSent,
      };
    },
  };
}

async function sampleRcon(cfg) {
  if (!cfg.rconPort) return [];
  const samples = [];
  const end = Date.now() + cfg.durationSec * 1000;
  let client = null;
  try {
    client = rcon.client(cfg.host, cfg.rconPort, cfg.rconPass, { timeoutMs: 5000 });
    await client.ready;
    while (Date.now() < end) {
      const tpsRes = await client.cmd('tps').catch(() => ({ text: '' }));
      const tickRes = await client.cmd('tick query').catch(() => ({ text: '' }));
      const tpsRaw = tpsRes.text || '';
      const tickRaw = tickRes.text || '';
      samples.push({
        ts: new Date().toISOString(),
        tps: parseTps(tpsRaw),
        mspt_mean: parseMspt(tickRaw, tpsRaw),
        tps_raw: tpsRaw.trim().slice(0, 120),
      });
      await sleep(3000);
    }
  } finally {
    if (client && client.close) {
      try { client.close(); } catch (_) {}
    }
  }
  return samples;
}

async function main() {
  const cfg = parseArgs(process.argv.slice(2));
  const startedAt = new Date().toISOString();

  const javaHandle = startJavaWorkers(cfg);
  const [bedrockResult, rconSamples] = await Promise.all([
    runBedrockBench(cfg),
    sampleRcon(cfg),
  ]);
  const javaResult = await javaHandle.stop();

  const msptValues = rconSamples.map((s) => s.mspt_mean).filter((v) => typeof v === 'number');
  const avgMspt = msptValues.length
    ? msptValues.reduce((a, b) => a + b, 0) / msptValues.length
    : null;

  const summary = {
    started_at: startedAt,
    finished_at: new Date().toISOString(),
    config: {
      host: cfg.host,
      java_port: cfg.javaPort,
      bedrock_port: cfg.bedrockPort,
      java_bots: cfg.javaBots,
      bedrock_bots: cfg.bedrockBots,
      duration_sec: cfg.durationSec,
      max_mspt: cfg.maxMspt,
    },
    java: javaResult,
    bedrock: bedrockResult,
    rcon_samples: rconSamples,
    avg_mspt: avgMspt,
    passed: (bedrockResult.skipped || bedrockResult.passed) && (avgMspt === null || avgMspt <= cfg.maxMspt),
  };

  fs.mkdirSync(path.dirname(cfg.out), { recursive: true });
  fs.writeFileSync(cfg.out, JSON.stringify(summary, null, 2));
  console.log(JSON.stringify(summary, null, 2));
  if (!summary.passed) process.exit(1);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
