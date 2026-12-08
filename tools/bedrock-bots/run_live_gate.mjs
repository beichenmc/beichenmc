#!/usr/bin/env node
// Automated Live Native Bedrock Crossplay Gate (`tools/bedrock-bots/run_live_gate.mjs`).
//
// Boots a fresh temp-dir standalone `beichenmc` with `[bedrock] enabled = true`,
// `transport = "both"`, `auth_type = "offline"`, ephemeral Java/Bedrock/RCON ports,
// and `--data-dir ./vanilla-data`, then executes:
//   1. RakNet full 14-scenario suite + `bds_diff` against BDS 1.26.66.1 baseline
//   2. NetherNet WebRTC + built-in HTTP signaling (`ping,join,chunks,movement,chat_cmd`)
//   3. Dual Java + Bedrock simultaneous crossplay E2E (`run_dual_e2e.mjs`)
//
// Prints a clear JSON scorecard and exits non-zero if ANY gate check fails.

import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const rcon = require('../bench/rcon.js');

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');
const BEDROCK_BIN = path.join(
  __dirname,
  process.platform === 'win32' ? 'bedrock-bots.exe' : 'bedrock-bots',
);
const DUAL_E2E_SCRIPT = path.join(__dirname, 'run_dual_e2e.mjs');

function parseArgs(argv) {
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k.startsWith('--')) {
      a[k.slice(2)] = argv[++i];
    } else {
      throw new Error(`unexpected arg: ${k}`);
    }
  }
  const defaultBin = path.join(
    REPO_ROOT,
    'target',
    'debug',
    process.platform === 'win32' ? 'beichenmc.exe' : 'beichenmc',
  );
  return {
    bin: a.bin ? path.resolve(REPO_ROOT, a.bin) : defaultBin,
    dataDir: a['data-dir']
      ? path.resolve(REPO_ROOT, a['data-dir'])
      : path.join(REPO_ROOT, 'vanilla-data'),
    bdsBaseline: a['bds-baseline']
      ? path.resolve(REPO_ROOT, a['bds-baseline'])
      : path.join(__dirname, 'results', 'bds-1.26.66.1.json'),
    out: a.out
      ? path.resolve(REPO_ROOT, a.out)
      : path.join(__dirname, 'results', `live-gate-${Date.now()}.json`),
    rconPass: a['rcon-pass'] || 'beichenlivegate',
  };
}

function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function runCommand(cmd, args, timeoutMs = 45_000) {
  return new Promise((resolve) => {
    const start = Date.now();
    const child = spawn(cmd, args, { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    let timedOut = false;

    const timer = setTimeout(() => {
      timedOut = true;
      try { child.kill('SIGTERM'); } catch (_) {}
    }, timeoutMs);

    child.stdout.on('data', (d) => { stdout += d.toString(); });
    child.stderr.on('data', (d) => { stderr += d.toString(); });
    child.on('error', (err) => {
      clearTimeout(timer);
      resolve({ exit_code: -1, duration_ms: Date.now() - start, error: err.message, stdout, stderr });
    });
    child.on('close', (code) => {
      clearTimeout(timer);
      let json = null;
      try { json = JSON.parse(stdout); } catch (_) {}
      resolve({
        exit_code: timedOut ? -2 : code,
        timed_out: timedOut,
        duration_ms: Date.now() - start,
        report: json,
        stdout_tail: json ? undefined : stdout.slice(-500),
        stderr_tail: stderr.trim().slice(-500),
      });
    });
  });
}

async function main() {
  const cfg = parseArgs(process.argv.slice(2));
  if (!fs.existsSync(cfg.bin)) {
    throw new Error(`beichenmc binary not found at ${cfg.bin}`);
  }
  if (!fs.existsSync(BEDROCK_BIN)) {
    throw new Error(`bedrock-bots binary not found at ${BEDROCK_BIN}`);
  }

  const javaPort = await getFreePort();
  const bedrockPort = await getFreePort();
  const rconPort = await getFreePort();
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'beichen-live-gate-'));

  fs.writeFileSync(path.join(workDir, 'eula.txt'), 'eula=true\n');
  const serverProperties = [
    `server-ip=127.0.0.1`,
    `server-port=${javaPort}`,
    `online-mode=false`,
    `enable-rcon=true`,
    `rcon.port=${rconPort}`,
    `rcon.password=${cfg.rconPass}`,
    `motd=BeichenMC Live Crossplay Gate`,
    `spawn-protection=0`,
    `view-distance=6`,
    ``,
  ].join('\n');
  fs.writeFileSync(path.join(workDir, 'server.properties'), serverProperties);

  const profilesDir = path.join(REPO_ROOT, 'profiles').replace(/\\/g, '/');
  const serverToml = [
    `profile = "vanilla"`,
    `profiles_dir = "${profilesDir}"`,
    ``,
    `[rcon]`,
    `bind = "127.0.0.1"`,
    ``,
    `[bedrock]`,
    `enabled = true`,
    `bind = "127.0.0.1:${bedrockPort}"`,
    `transport = "both"`,
    `auth_type = "offline"`,
    `motd_line1 = "BeichenMC Live Crossplay Gate"`,
    `motd_line2 = "Java + Bedrock Crossplay"`,
    ``,
  ].join('\n');
  const configPath = path.join(workDir, 'server.toml');
  fs.writeFileSync(configPath, serverToml);

  const serverProc = spawn(
    cfg.bin,
    [configPath, '--data-dir', cfg.dataDir],
    {
      cwd: workDir,
      env: { ...process.env, RUST_LOG: process.env.RUST_LOG || 'info,beichen_bedrock=debug,beichen_net=debug' },
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  );
  let serverLogs = '';
  serverProc.stdout.on('data', (d) => { serverLogs += d.toString(); });
  serverProc.stderr.on('data', (d) => { serverLogs += d.toString(); });

  const scorecard = {
    timestamp: new Date().toISOString(),
    binary: cfg.bin,
    ports: { java: javaPort, bedrock: bedrockPort, rcon: rconPort },
    checks: {},
    all_passed: false,
  };

  try {
    // Wait up to 25s for RCON readiness.
    let ready = false;
    for (let i = 0; i < 50; i++) {
      await sleep(500);
      if (serverProc.exitCode !== null) break;
      try {
        const rc = rcon.client('127.0.0.1', rconPort, cfg.rconPass, { timeoutMs: 2000 });
        await rc.ready;
        rc.close();
        ready = true;
        break;
      } catch (_) {}
    }

    if (!ready) {
      scorecard.checks.server_boot = {
        passed: false,
        exit_code: serverProc.exitCode,
        logs_tail: serverLogs.slice(-1200),
      };
    } else {
      scorecard.checks.server_boot = { passed: true };

      // 1. RakNet full 14-scenario suite + bds_diff
      const raknetArgs = [
        '--host', '127.0.0.1',
        '--port', String(bedrockPort),
        '--transport', 'raknet',
        '--name', 'GateRakNet',
        '--scenario', 'all,bds_diff',
        '--timeout', '20',
      ];
      if (fs.existsSync(cfg.bdsBaseline)) {
        raknetArgs.push('--diff', cfg.bdsBaseline);
      }
      const raknetRun = await runCommand(BEDROCK_BIN, raknetArgs, 45_000);
      scorecard.checks.raknet_all14 = {
        passed: raknetRun.exit_code === 0 && !!(raknetRun.report && raknetRun.report.all_passed),
        duration_ms: raknetRun.duration_ms,
        exit_code: raknetRun.exit_code,
        report: raknetRun.report,
        stdout_tail: raknetRun.stdout_tail,
        stderr_tail: raknetRun.stderr_tail,
      };

      // 2. NetherNet WebRTC + built-in HTTP signaling
      const nethernetRun = await runCommand(BEDROCK_BIN, [
        '--host', '127.0.0.1',
        '--port', String(bedrockPort),
        '--transport', 'nethernet',
        '--name', 'GateNetherNet',
        '--scenario', 'ping,join,chunks,movement,chat_cmd',
        '--timeout', '20',
      ], 45_000);
      scorecard.checks.nethernet_webrtc = {
        passed: nethernetRun.exit_code === 0 && !!(nethernetRun.report && nethernetRun.report.all_passed),
        duration_ms: nethernetRun.duration_ms,
        exit_code: nethernetRun.exit_code,
        report: nethernetRun.report,
        stdout_tail: nethernetRun.stdout_tail,
        stderr_tail: nethernetRun.stderr_tail,
      };

      // 3. Dual Java + Bedrock simultaneous E2E
      const dualRun = await runCommand(process.execPath, [
        DUAL_E2E_SCRIPT,
        '--host', '127.0.0.1',
        '--java-port', String(javaPort),
        '--bedrock-port', String(bedrockPort),
        '--rcon-port', String(rconPort),
        '--rcon-pass', cfg.rconPass,
        '--transport', 'raknet',
      ], 60_000);
      scorecard.checks.dual_java_bedrock = {
        passed: dualRun.exit_code === 0 && !!(dualRun.report && dualRun.report.passed),
        duration_ms: dualRun.duration_ms,
        exit_code: dualRun.exit_code,
        report: dualRun.report,
        stdout_tail: dualRun.stdout_tail,
        stderr_tail: dualRun.stderr_tail,
      };
    }

    scorecard.all_passed = Object.values(scorecard.checks).every((c) => c.passed);
    if (!scorecard.all_passed) {
      scorecard.server_logs_tail = serverLogs.slice(-4000);
    }
    fs.mkdirSync(path.dirname(cfg.out), { recursive: true });
    fs.writeFileSync(cfg.out, JSON.stringify(scorecard, null, 2));
    console.log(JSON.stringify(scorecard, null, 2));
    if (!scorecard.all_passed) process.exit(1);
  } finally {
    try { serverProc.kill('SIGTERM'); } catch (_) {}
    await sleep(300);
    try { fs.rmSync(workDir, { recursive: true, force: true }); } catch (_) {}
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
