#!/usr/bin/env node
// Automated Real-Server Bedrock 1.26.65 (2225) + Java 26.3 Semantic E2E Gameplay Harness.
//
// Starts `beichenmc` against a clean temporary world with RCON enabled and
// `[bedrock] transport = "both"`, connects a live Java 26.3 (`protocol 777`)
// peer bot alongside `bedrock-bots.exe --gameplay-suite` (gophertunnel@v1.63.1
// over NetherNet WebRTC by default), executes semantic invariants T1..T7 and
// T9..T11, runs live NetherNet edge signaling fault checks (T12), and runs T8
// Log & Protocol Cleanliness Gate asserting:
//   - 0 PacketViolationWarning lines
//   - 0 decode failed lines
//   - 0 Rust panics
//
// Usage:
//   node tools/bedrock-bots/run_gameplay_harness.mjs
//   node tools/bedrock-bots/run_gameplay_harness.mjs --bin F:\cargo-target\debug\beichenmc.exe --transport nethernet
//   node tools/bedrock-bots/run_gameplay_harness.mjs --tests T1,T4,T5 --out tools/bedrock-bots/results/gameplay.json

import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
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

function resolveDefaultServerBin() {
  const exe = process.platform === 'win32' ? 'beichenmc.exe' : 'beichenmc';
  const candidates = [
    path.join('F:\\cargo-target\\debug', exe),
    path.join(REPO_ROOT, 'target', 'debug', exe),
    path.join('F:\\cargo-target\\release', exe),
    path.join(REPO_ROOT, 'target', 'release', exe),
  ];
  for (const c of candidates) {
    if (fs.existsSync(c)) return c;
  }
  return candidates[0];
}

function parseArgs(argv) {
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (k.startsWith('--')) {
      const key = k.slice(2);
      const next = argv[i + 1];
      if (next !== undefined && !next.startsWith('--')) {
        a[key] = argv[++i];
      } else {
        a[key] = 'true';
      }
    } else {
      throw new Error(`unexpected arg: ${k}`);
    }
  }
  return {
    bin: a.bin ? path.resolve(REPO_ROOT, a.bin) : resolveDefaultServerBin(),
    dataDir: a['data-dir']
      ? path.resolve(REPO_ROOT, a['data-dir'])
      : path.join(REPO_ROOT, 'vanilla-data'),
    transport: (a.transport || 'nethernet').toLowerCase(),
    tests: a.tests || '',
    rconPass: a['rcon-pass'] || 'beichenharness',
    peerName: a['peer-name'] || 'DualJava',
    botName: a['bot-name'] || 'BedrockBot',
    timeoutSec: Number(a.timeout || 120),
    out: a.out
      ? path.resolve(REPO_ROOT, a.out)
      : path.join(__dirname, 'results', `gameplay-harness-${Date.now()}.json`),
    logOut: a['log-out'] ? path.resolve(REPO_ROOT, a['log-out']) : null,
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

// Exposes a tiny local HTTP control bridge for the live Java 26.3 bot so
// bedrock-bots --gameplay-suite (T7) can drive and inspect the Java client synchronously.
function startJavaControlServer(javaBot) {
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      const sendJSON = (code, obj) => {
        res.writeHead(code, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify(obj));
      };

      if (req.method === 'GET' && req.url === '/state') {
        sendJSON(200, {
          spawned: javaBot.spawned,
          username: javaBot.username,
          entityId: javaBot.entityId,
          pos: { ...javaBot.pos },
          players: javaBot.snapshotPlayers(),
          blockUpdates: javaBot.blockUpdates,
          blockUpdateList: javaBot.blockUpdateList.slice(-100),
          chatMessages: javaBot.chatMessages.slice(-50),
          hurtEvents: javaBot.hurtEvents.slice(-50),
          equipmentUpdates: javaBot.equipmentUpdates.slice(-50),
          health: javaBot.health,
          errors: javaBot.errors.slice(-20),
        });
        return;
      }

      if (req.method === 'POST') {
        let body = '';
        req.on('data', (chunk) => { body += chunk.toString(); });
        req.on('end', () => {
          let data = {};
          try {
            data = body ? JSON.parse(body) : {};
          } catch (e) {
            sendJSON(400, { error: 'invalid JSON: ' + e.message });
            return;
          }
          try {
            if (req.url === '/chat') {
              javaBot.chat(String(data.message || ''));
              sendJSON(200, { ok: true });
            } else if (req.url === '/move') {
              javaBot.move(Number(data.dx || 0), Number(data.dy || 0), Number(data.dz || 0), data.onGround !== false);
              sendJSON(200, { ok: true, pos: { ...javaBot.pos } });
            } else if (req.url === '/attack') {
              let targetId = data.entityId;
              if (targetId === undefined && data.targetName) {
                const peer = javaBot.findPlayerBySubstring(String(data.targetName));
                if (peer && peer.entityId !== null) targetId = peer.entityId;
              }
              if (targetId === undefined || targetId === null) {
                sendJSON(404, { error: 'target entity not found' });
                return;
              }
              javaBot.attack(Number(targetId));
              sendJSON(200, { ok: true, entityId: Number(targetId) });
            } else if (req.url === '/place') {
              javaBot.placeBlock(
                Number(data.x || 0),
                Number(data.y || 0),
                Number(data.z || 0),
                data.face === undefined ? 1 : Number(data.face),
              );
              sendJSON(200, { ok: true });
            } else if (req.url === '/break') {
              javaBot.breakBlock(
                Number(data.x || 0),
                Number(data.y || 0),
                Number(data.z || 0),
                data.face === undefined ? 1 : Number(data.face),
              );
              sendJSON(200, { ok: true });
            } else {
              sendJSON(404, { error: 'unknown endpoint: ' + req.url });
            }
          } catch (err) {
            sendJSON(500, { error: String(err.message || err) });
          }
        });
        return;
      }

      sendJSON(405, { error: 'method not allowed' });
    });

    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({ server, url: `http://127.0.0.1:${port}` });
    });
  });
}

function runBedrockGameplaySuite(args, timeoutMs) {
  return new Promise((resolve) => {
    const start = Date.now();
    const child = spawn(BEDROCK_BIN, args, { stdio: ['ignore', 'pipe', 'pipe'] });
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
      let report = null;
      try { report = JSON.parse(stdout); } catch (_) {}
      resolve({
        exit_code: timedOut ? -2 : code,
        timed_out: timedOut,
        duration_ms: Date.now() - start,
        report,
        stdout_tail: report ? undefined : stdout.slice(-1500),
        stderr_tail: stderr.trim().slice(-1500),
      });
    });
  });
}

// T8 Log & Protocol Cleanliness Gate: scan full server stdout+stderr logs for
// PacketViolationWarning, decode failed, and Rust panics.
export function evaluateLogCleanliness(serverLogs) {
  const lines = serverLogs.split(/\r?\n/);
  const packetViolations = [];
  const decodeFailures = [];
  const panics = [];

  for (const line of lines) {
    if (!line) continue;
    if (/PacketViolationWarning/i.test(line)) {
      packetViolations.push(line.trim());
    }
    if (/decode failed/i.test(line)) {
      decodeFailures.push(line.trim());
    }
    if (/panicked at|RUST_BACKTRACE|thread '[^']+' panicked/i.test(line)) {
      panics.push(line.trim());
    }
  }

  const passed = packetViolations.length === 0 && decodeFailures.length === 0 && panics.length === 0;
  const errs = [];
  if (packetViolations.length > 0) errs.push(`${packetViolations.length} PacketViolationWarning line(s)`);
  if (decodeFailures.length > 0) errs.push(`${decodeFailures.length} decode failed line(s)`);
  if (panics.length > 0) errs.push(`${panics.length} panic line(s)`);

  return {
    name: 'T8_log_protocol_cleanliness',
    passed,
    duration_ms: 0,
    details: {
      total_log_lines: lines.length,
      packet_violation_warnings: packetViolations.length,
      decode_failures: decodeFailures.length,
      panics: panics.length,
      packet_violation_samples: packetViolations.slice(0, 10),
      decode_failure_samples: decodeFailures.slice(0, 10),
      panic_samples: panics.slice(0, 10),
    },
    ...(passed ? {} : { error: errs.join('; ') }),
  };
}

function httpRequestSimple({ host, port, method, reqPath, headers = {}, body = '', timeoutMs = 4000 }) {
  return new Promise((resolve, reject) => {
    const bodyBuf = Buffer.from(body, 'utf8');
    const req = http.request(
      {
        host,
        port,
        method,
        path: reqPath,
        timeout: timeoutMs,
        headers: {
          ...headers,
          ...(bodyBuf.length > 0 ? { 'Content-Length': bodyBuf.length } : {}),
        },
      },
      (res) => {
        let data = '';
        res.on('data', (chunk) => { data += chunk.toString('utf8'); });
        res.on('end', () => {
          resolve({ statusCode: res.statusCode || 0, headers: res.headers, body: data });
        });
      },
    );
    req.on('timeout', () => {
      req.destroy(new Error(`HTTP ${method} ${reqPath} timed out after ${timeoutMs}ms`));
    });
    req.on('error', reject);
    if (bodyBuf.length > 0) {
      req.write(bodyBuf);
    }
    req.end();
  });
}

// T12 Live NetherNet Edge Signaling Checks against the running beichenmc signaling port:
// 1. GET /status and GET /v1/join return HTTP 200 JSON with Bedrock protocol metadata.
// 2. POST /v1/join/42 with a forged SDP a=identity attribute is rejected pre-str0m with HTTP 401 (never 200).
// 3. POST /v1/join/notanumber is rejected with HTTP 400.
// 4. Subsequent GET / confirms signaling listener remains healthy after invalid probes.
export async function runT12EdgeFaults(host, port) {
  const start = Date.now();
  const errs = [];
  const details = {};

  try {
    const statusResp = await httpRequestSimple({ host, port, method: 'GET', reqPath: '/status' });
    details.status_http = statusResp.statusCode;
    let statusJson = null;
    try { statusJson = JSON.parse(statusResp.body); } catch (_) {}
    if (statusResp.statusCode !== 200 || !statusJson || statusJson.transport !== 'nethernet') {
      errs.push(`GET /status expected HTTP 200 nethernet JSON (got HTTP ${statusResp.statusCode})`);
    } else {
      details.status_protocol = statusJson.protocol;
    }

    const v1StatusResp = await httpRequestSimple({ host, port, method: 'GET', reqPath: '/v1/join' });
    details.v1_join_get_http = v1StatusResp.statusCode;
    let v1Json = null;
    try { v1Json = JSON.parse(v1StatusResp.body); } catch (_) {}
    if (v1StatusResp.statusCode !== 200 || !v1Json || typeof v1Json.protocol !== 'number') {
      errs.push(`GET /v1/join expected HTTP 200 status JSON (got HTTP ${v1StatusResp.statusCode})`);
    }

    // Build a syntactically valid SDP offer carrying a forged a=identity attribute.
    const forgedAssertion = JSON.stringify({
      fingerprints: 'eyJhbGciOiJFUzM4NCJ9..Zm9yZ2VkX3NpZ25hdHVyZQ',
      token: 'eyJhbGciOiJFUzM4NCJ9.eyJjcGsiOiJpbnZhbGlkIn0.Zm9yZ2VkX3Rva2Vu',
    });
    const forgedIdentityB64 = Buffer.from(
      JSON.stringify({
        assertion: forgedAssertion,
        idp: { domain: 'self', protocol: 'default' },
      }),
      'utf8',
    ).toString('base64');

    const forgedSdp = [
      'v=0',
      'o=- 42 2 IN IP4 127.0.0.1',
      's=-',
      't=0 0',
      `a=identity:${forgedIdentityB64}`,
      'm=application 9 UDP/DTLS/SCTP webrtc-datachannel',
      'c=IN IP4 0.0.0.0',
      'a=ice-ufrag:test',
      'a=ice-pwd:testpassword12345678901234',
      'a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF',
      'a=setup:actpass',
      'a=mid:0',
      'a=sctp-port:5000',
      '',
    ].join('\r\n');

    const forgedResp = await httpRequestSimple({
      host,
      port,
      method: 'POST',
      reqPath: '/v1/join/42',
      headers: { 'Content-Type': 'application/sdp' },
      body: forgedSdp,
    });
    details.forged_identity_http = forgedResp.statusCode;
    details.forged_identity_body = forgedResp.body.slice(0, 200);
    if (forgedResp.statusCode !== 401 && forgedResp.statusCode !== 400) {
      errs.push(`POST /v1/join/42 with forged a=identity expected HTTP 401/400 (got HTTP ${forgedResp.statusCode})`);
    }
    if (forgedResp.statusCode === 200) {
      errs.push('POST /v1/join/42 accepted forged a=identity with HTTP 200');
    }

    const badIdResp = await httpRequestSimple({
      host,
      port,
      method: 'POST',
      reqPath: '/v1/join/notanumber',
      headers: { 'Content-Type': 'application/sdp' },
      body: 'v=0\r\n',
    });
    details.bad_network_id_http = badIdResp.statusCode;
    if (badIdResp.statusCode !== 400) {
      errs.push(`POST /v1/join/notanumber expected HTTP 400 (got HTTP ${badIdResp.statusCode})`);
    }

    const postProbeHealth = await httpRequestSimple({ host, port, method: 'GET', reqPath: '/' });
    details.post_probe_root_http = postProbeHealth.statusCode;
    if (postProbeHealth.statusCode !== 200) {
      errs.push(`GET / health check after fault probes expected HTTP 200 (got HTTP ${postProbeHealth.statusCode})`);
    }
  } catch (err) {
    errs.push(`T12 signaling request failed: ${err.message || String(err)}`);
  }

  return {
    name: 'T12_nethernet_edge_live',
    passed: errs.length === 0,
    duration_ms: Date.now() - start,
    details,
    ...(errs.length === 0 ? {} : { error: errs.join('; ') }),
  };
}

async function main() {
  const cfg = parseArgs(process.argv.slice(2));
  if (!fs.existsSync(cfg.bin)) {
    throw new Error(`beichenmc binary not found at ${cfg.bin} (pass --bin <path>)`);
  }
  if (!fs.existsSync(BEDROCK_BIN)) {
    throw new Error(`bedrock-bots binary not found at ${BEDROCK_BIN}; run 'go build -o bedrock-bots.exe .' in tools/bedrock-bots`);
  }

  const javaPort = await getFreePort();
  const bedrockPort = await getFreePort();
  const rconPort = await getFreePort();
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'beichen-gameplay-harness-'));

  fs.writeFileSync(path.join(workDir, 'eula.txt'), 'eula=true\n');
  fs.writeFileSync(
    path.join(workDir, 'server.properties'),
    [
      `server-ip=127.0.0.1`,
      `server-port=${javaPort}`,
      `online-mode=false`,
      `enable-rcon=true`,
      `rcon.port=${rconPort}`,
      `rcon.password=${cfg.rconPass}`,
      `motd=BeichenMC Semantic Gameplay Harness`,
      `spawn-protection=0`,
      `view-distance=6`,
      `pvp=true`,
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
      `bind = "127.0.0.1:${bedrockPort}"`,
      `transport = "both"`,
      `auth_type = "offline"`,
      `motd_line1 = "BeichenMC Semantic Harness"`,
      `motd_line2 = "Bedrock 1.26.65 + Java 26.3"`,
      ``,
    ].join('\n'),
  );

  const serverProc = spawn(cfg.bin, [configPath, '--data-dir', cfg.dataDir], {
    cwd: workDir,
    env: {
      ...process.env,
      RUST_LOG: process.env.RUST_LOG || 'info,beichen_bedrock=info,beichen_net=info',
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let serverLogs = '';
  serverProc.stdout.on('data', (d) => { serverLogs += d.toString(); });
  serverProc.stderr.on('data', (d) => { serverLogs += d.toString(); });

  let javaBot = null;
  let javaCtrl = null;
  const startAll = Date.now();

  const transports = cfg.transport === 'both' ? ['nethernet', 'raknet'] : [cfg.transport];
  const requestedTokens = cfg.tests
    ? cfg.tests.split(',').map((t) => t.trim().toUpperCase()).filter(Boolean)
    : [];
  const goTestTokens = requestedTokens.filter((t) => t !== 'T8' && t !== 'T12');
  const runGoSuite = requestedTokens.length === 0 || goTestTokens.length > 0;
  const runT12 = requestedTokens.length === 0 || requestedTokens.includes('T12');

  const scorecard = {
    timestamp: new Date().toISOString(),
    binary: cfg.bin,
    data_dir: cfg.dataDir,
    ports: { java: javaPort, bedrock: bedrockPort, rcon: rconPort },
    transports,
    runs: [],
    t12_nethernet_edge: null,
    t8_log_gate: null,
    all_passed: false,
    duration_ms: 0,
  };

  try {
    // 1. Wait up to 30s for server RCON readiness.
    let ready = false;
    for (let i = 0; i < 60; i++) {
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
      scorecard.boot_error = `beichenmc failed to become ready (exit=${serverProc.exitCode})`;
      scorecard.server_logs_tail = serverLogs.slice(-3000);
    } else {
      // 2. Connect live Java 26.3 peer bot and start local HTTP control bridge (for T7).
      const needJava = requestedTokens.length === 0 || goTestTokens.includes('T7');
      if (needJava) {
        javaBot = await connectJava263Bot({
          host: '127.0.0.1',
          port: javaPort,
          username: cfg.peerName,
          timeoutMs: 15_000,
        });
        if (!javaBot.gotPosition) {
          await new Promise((resolve) => {
            const t = setTimeout(resolve, 4000);
            javaBot.once('position', () => { clearTimeout(t); resolve(); });
          });
        }
        javaCtrl = await startJavaControlServer(javaBot);
      }

      // 3. Run bedrock-bots --gameplay-suite for each requested transport.
      if (runGoSuite) {
        for (const tr of transports) {
          const botName = transports.length > 1 ? `${cfg.botName}_${tr}` : cfg.botName;
          const args = [
            '--gameplay-suite',
            '--host', '127.0.0.1',
            '--port', String(bedrockPort),
            '--transport', tr,
            '--name', botName,
            '--rcon-host', '127.0.0.1',
            '--rcon-port', String(rconPort),
            '--rcon-pass', cfg.rconPass,
            '--peer-name', cfg.peerName,
            '--timeout', '25',
          ];
          if (goTestTokens.length > 0) {
            args.push('--tests', goTestTokens.join(','));
          }
          if (javaCtrl) {
            args.push('--java-ctrl', javaCtrl.url);
          }
          const runRes = await runBedrockGameplaySuite(args, cfg.timeoutSec * 1000);
          scorecard.runs.push({
            transport: tr,
            exit_code: runRes.exit_code,
            timed_out: runRes.timed_out,
            duration_ms: runRes.duration_ms,
            all_passed: runRes.exit_code === 0 && !!(runRes.report && runRes.report.all_passed),
            report: runRes.report,
            stdout_tail: runRes.stdout_tail,
            stderr_tail: runRes.stderr_tail,
          });
        }
      }

      // 3b. Run T12 live NetherNet edge signaling fault checks against the running server.
      if (runT12) {
        scorecard.t12_nethernet_edge = await runT12EdgeFaults('127.0.0.1', bedrockPort);
      }
    }

    // 4. T8 Log & Protocol Cleanliness Gate over the complete run logs.
    await sleep(300);
    const t8 = evaluateLogCleanliness(serverLogs);
    scorecard.t8_log_gate = t8;
    scorecard.all_passed =
      !scorecard.boot_error &&
      (!runGoSuite || (scorecard.runs.length > 0 && scorecard.runs.every((r) => r.all_passed))) &&
      (!runT12 || !!(scorecard.t12_nethernet_edge && scorecard.t12_nethernet_edge.passed)) &&
      t8.passed;
    scorecard.duration_ms = Date.now() - startAll;

    if (!scorecard.all_passed) {
      scorecard.server_logs_tail = serverLogs.slice(-4000);
    }

    fs.mkdirSync(path.dirname(cfg.out), { recursive: true });
    fs.writeFileSync(cfg.out, JSON.stringify(scorecard, null, 2));
    if (cfg.logOut) {
      fs.mkdirSync(path.dirname(cfg.logOut), { recursive: true });
      fs.writeFileSync(cfg.logOut, serverLogs);
    }

    console.log(JSON.stringify(scorecard, null, 2));
    if (!scorecard.all_passed) {
      process.exit(1);
    }
  } finally {
    if (javaCtrl) {
      try { javaCtrl.server.close(); } catch (_) {}
    }
    if (javaBot) {
      try { javaBot.close(); } catch (_) {}
    }
    try { serverProc.kill('SIGTERM'); } catch (_) {}
    await sleep(400);
    try { fs.rmSync(workDir, { recursive: true, force: true }); } catch (_) {}
  }
}

const isEntrypoint = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isEntrypoint) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
