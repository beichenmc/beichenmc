#!/usr/bin/env node
// Dual Java 26.3 (protocol 777) + Bedrock (gophertunnel) End-to-End Crossplay Orchestrator.
//
// Usage:
//   node tools/bedrock-bots/run_dual_e2e.mjs \
//     --bin target/debug/beichenmc.exe \
//     --transport raknet \
//     --bds-baseline tools/bedrock-bots/results/bds-1.26.66.1.json \
//     --out tools/bedrock-bots/results/dual-e2e.json
//
// Or attach to an already-running server:
//   node tools/bedrock-bots/run_dual_e2e.mjs \
//     --host 127.0.0.1 --java-port 25565 --bedrock-port 19132 --rcon-port 25575 --rcon-pass beichen

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';
import { connectJava263Bot } from './java263_client.mjs';

const require = createRequire(import.meta.url);
const rcon = require('../bench/rcon.js');

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '../..');
const BEDROCK_BIN = path.join(
  __dirname,
  process.platform === 'win32' ? 'bedrock-bots.exe' : 'bedrock-bots',
);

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
  return {
    bin: a.bin ? path.resolve(REPO_ROOT, a.bin) : null,
    dataDir: a['data-dir']
      ? path.resolve(REPO_ROOT, a['data-dir'])
      : path.join(REPO_ROOT, 'vanilla-data'),
    host: a.host || '127.0.0.1',
    javaPort: Number(a['java-port'] || 25665),
    bedrockPort: Number(a['bedrock-port'] || 19232),
    rconPort: Number(a['rcon-port'] || 25675),
    rconPass: a['rcon-pass'] || 'crossplayqa',
    transport: a.transport || 'raknet',
    bdsBaseline: a['bds-baseline'] ? path.resolve(REPO_ROOT, a['bds-baseline']) : null,
    out: a.out
      ? path.resolve(REPO_ROOT, a.out)
      : path.join(__dirname, 'results', `dual-e2e-${Date.now()}.json`),
  };
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

// Connects a real zero-dependency Java 26.3 (protocol 777) TCP client alongside
// the Bedrock bot to verify mutual player visibility, chat exchange, block
// updates, and PvP swing.
async function startLiveJavaBot(cfg) {
  const state = {
    available: true,
    protocol: 777,
    spawned: false,
    entityId: -1,
    sawBedrockPeer: false,
    bedrockPeerName: null,
    chatReceived: [],
    blockUpdates: 0,
    pvpSwingSent: false,
    errors: [],
  };

  let bot = null;
  try {
    bot = await connectJava263Bot({
      host: cfg.host,
      port: cfg.javaPort,
      username: 'DualJava',
      timeoutMs: 12_000,
    });
    state.spawned = bot.spawned;
    state.entityId = bot.entityId;
  } catch (err) {
    state.errors.push(String(err.message || err));
  }

  return {
    available: true,
    getPosition: () => (bot ? { ...bot.pos } : { x: 0, y: 64, z: 0 }),
    waitForPosition: async (ms = 4000) => {
      if (!bot || bot.gotPosition) return bot ? { ...bot.pos } : { x: 0, y: 64, z: 0 };
      await new Promise((resolve) => {
        const t = setTimeout(resolve, ms);
        bot.once('position', () => { clearTimeout(t); resolve(); });
      });
      return { ...bot.pos };
    },
    async interactWithBedrockPeer() {
      if (!bot || !state.spawned) return;
      bot.chat('hello from java 26.3');
      for (let i = 0; i < 16; i++) {
        bot.move(0.05, 0, 0, true);
        await sleep(250);
        const peer = bot.findPlayerBySubstring('dualbedrock');
        if (peer) {
          state.sawBedrockPeer = true;
          state.bedrockPeerName = peer.name;
          if (peer.entityId !== null && !state.pvpSwingSent) {
            bot.attack(peer.entityId);
            state.pvpSwingSent = true;
          }
        }
        if (state.sawBedrockPeer && bot.blockUpdates >= 1 && bot.chatMessages.length >= 1) {
          break;
        }
      }
    },
    summary: () => {
      if (bot) {
        state.blockUpdates = bot.blockUpdates;
        state.chatReceived = bot.chatMessages.slice(-10);
        state.errors.push(...bot.errors);
      }
      return state;
    },
    close: () => {
      if (bot) bot.close();
    },
  };
}

function runBedrockSuite(cfg, scenarios) {
  return new Promise((resolve, reject) => {
    if (!fs.existsSync(BEDROCK_BIN)) {
      reject(new Error(`Missing ${BEDROCK_BIN}; run 'go build -o bedrock-bots.exe .' in tools/bedrock-bots`));
      return;
    }
    const args = [
      '--host', cfg.host,
      '--port', String(cfg.bedrockPort),
      '--transport', cfg.transport,
      '--name', 'DualBedrock',
      '--scenario', scenarios.join(','),
      '--timeout', '20',
    ];
    if (cfg.bdsBaseline && scenarios.includes('bds_diff') && fs.existsSync(cfg.bdsBaseline)) {
      args.push('--diff', cfg.bdsBaseline);
    }
    const child = spawn(BEDROCK_BIN, args, { stdio: ['ignore', 'pipe', 'pipe'] });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', (d) => { stdout += d.toString(); });
    child.stderr.on('data', (d) => { stderr += d.toString(); });
    child.on('error', reject);
    child.on('close', (code) => {
      try {
        resolve({ exit_code: code, report: JSON.parse(stdout), stderr: stderr.trim() });
      } catch (e) {
        resolve({ exit_code: code, parse_error: e.message, stdout: stdout.slice(-500), stderr: stderr.trim() });
      }
    });
  });
}

async function bootServer(cfg) {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'beichen-dual-e2e-'));
  fs.writeFileSync(path.join(workDir, 'eula.txt'), 'eula=true\n');
  fs.writeFileSync(
    path.join(workDir, 'server.properties'),
    [
      `server-ip=127.0.0.1`,
      `server-port=${cfg.javaPort}`,
      `online-mode=false`,
      `enable-rcon=true`,
      `rcon.port=${cfg.rconPort}`,
      `rcon.password=${cfg.rconPass}`,
      `motd=BeichenMC Dual E2E`,
      `spawn-protection=0`,
      `view-distance=6`,
      ``,
    ].join('\n'),
  );
  const profilesDir = path.join(REPO_ROOT, 'profiles').replace(/\\/g, '/');
  const configPath = path.join(workDir, 'server.toml');
  fs.writeFileSync(
    configPath,
    [
      `profile = "vanilla"`,
      `profiles_dir = "${profilesDir}"`,
      ``,
      `[rcon]`,
      `bind = "127.0.0.1"`,
      ``,
      `[bedrock]`,
      `enabled = true`,
      `bind = "127.0.0.1:${cfg.bedrockPort}"`,
      `transport = "${cfg.transport}"`,
      `auth_type = "offline"`,
      `motd_line1 = "BeichenMC Dual E2E"`,
      `motd_line2 = "Java + Bedrock Crossplay"`,
      ``,
    ].join('\n'),
  );

  const proc = spawn(cfg.bin, [configPath, '--data-dir', cfg.dataDir], {
    cwd: workDir,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let logs = '';
  proc.stdout.on('data', (d) => { logs += d.toString(); });
  proc.stderr.on('data', (d) => { logs += d.toString(); });

  let ready = false;
  for (let i = 0; i < 40; i++) {
    await sleep(500);
    try {
      const rc = rcon.client(cfg.host, cfg.rconPort, cfg.rconPass, { timeoutMs: 2000 });
      await rc.ready;
      rc.close();
      ready = true;
      break;
    } catch (_) {}
  }
  return { proc, workDir, ready, getLogs: () => logs };
}

async function runRconCrossplayMutations(cfg, anchorPos) {
  const bx = Math.floor(anchorPos?.x ?? 0);
  const by = Math.floor(anchorPos?.y ?? 64);
  const bz = Math.floor(anchorPos?.z ?? 0);
  const results = {};
  let rc = null;
  try {
    rc = rcon.client(cfg.host, cfg.rconPort, cfg.rconPass, { timeoutMs: 5000 });
    await rc.ready;
    const cmds = [
      ['list', 'list'],
      ['setblock_waterlogged', `setblock ${bx + 1} ${by} ${bz} minecraft:oak_stairs[facing=north,half=bottom,waterlogged=true]`],
      ['setblock_chest', `setblock ${bx + 2} ${by} ${bz} minecraft:chest`],
      ['scoreboard_add', 'scoreboard objectives add qa dummy "Crossplay QA"'],
      ['scoreboard_display', 'scoreboard objectives setdisplay sidebar qa'],
      ['bossbar_add', 'bossbar add qa:bar "Crossplay Bossbar"'],
      ['bossbar_players', 'bossbar set qa:bar players @a'],
      ['worldborder', 'worldborder set 250'],
      ['say', 'say crossplay dual e2e active'],
    ];
    for (const [label, cmd] of cmds) {
      const res = await rc.cmd(cmd).catch((e) => ({ ok: false, text: `ERR: ${e.message}` }));
      results[label] = String(res.text || '').trim();
    }
  } finally {
    if (rc && rc.close) {
      try { rc.close(); } catch (_) {}
    }
  }
  return results;
}

async function main() {
  const cfg = parseArgs(process.argv.slice(2));
  let booted = null;
  let javaBot = null;

  try {
    if (cfg.bin) {
      booted = await bootServer(cfg);
      if (!booted.ready) {
        throw new Error(`beichenmc failed to become ready on RCON ${cfg.rconPort}:\n${booted.getLogs().slice(-800)}`);
      }
    }

    // 1. Connect DualJava first and wait for its real spawned position (loaded chunk!).
    javaBot = await startLiveJavaBot(cfg);
    const anchorPos = await javaBot.waitForPosition(4000);

    // 2. Launch DualBedrock alongside DualJava, and fire RCON crossplay mutations
    //    while BOTH clients are live and in the loaded chunk!
    const scenarios = [
      'ping', 'join', 'chunks', 'movement', 'chat_cmd', 'blocks',
      'inventory', 'combat', 'forms', 'skins', 'hud', 'dimension',
      'worldborder', 'bds_diff',
    ];
    const [bedrockRun, rconResults] = await Promise.all([
      runBedrockSuite(cfg, scenarios),
      (async () => {
        await sleep(1800);
        return runRconCrossplayMutations(cfg, anchorPos);
      })(),
      javaBot.interactWithBedrockPeer(),
    ]);

    const javaSummary = javaBot.summary();
    const summary = {
      timestamp: new Date().toISOString(),
      target: `${cfg.host}:${cfg.bedrockPort}`,
      transport: cfg.transport,
      anchor_pos: anchorPos,
      rcon_mutations: rconResults,
      java_bot: javaSummary,
      bedrock_suite: bedrockRun,
      passed:
        bedrockRun.exit_code === 0 &&
        !!(bedrockRun.report && bedrockRun.report.all_passed) &&
        javaSummary.spawned &&
        javaSummary.errors.length === 0 &&
        javaSummary.sawBedrockPeer &&
        javaSummary.blockUpdates >= 1 &&
        javaSummary.chatReceived.length >= 1,
    };

    fs.mkdirSync(path.dirname(cfg.out), { recursive: true });
    fs.writeFileSync(cfg.out, JSON.stringify(summary, null, 2));
    console.log(JSON.stringify(summary, null, 2));
    if (!summary.passed) process.exit(1);
  } finally {
    if (javaBot) javaBot.close();
    if (booted) {
      try { booted.proc.kill('SIGTERM'); } catch (_) {}
      try { fs.rmSync(booted.workDir, { recursive: true, force: true }); } catch (_) {}
    }
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
