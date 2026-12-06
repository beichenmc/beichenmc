#!/usr/bin/env node
// Persistent Source-RCON client, shared by bench.js and run_v1.sh's post-boot steps.
//
// One TCP socket, sequential commands. Vanilla and Purpur also emit a spurious empty type-0 packet after
// auth, so responses are routed by request id. A dead connection answers every queued command with
// `{ok:false, text:"RCON …"}`, which is what the callers' error paths already expect.
//
// Usage as a module:
//   const rcon = require('./rcon');
//   const rc = rcon.client(host, port, pass);
//   await rc.ready;                      // rejects on connect/auth failure
//   const r = await rc.cmd('gamerule spawn_mobs false');   // {ok, text}
//   rc.close();
//
// Usage from the shell (run_v1.sh boots Purpur before bench.js connects):
//   node tools/bench/rcon.js --port 25612 --pass bench --expect-ok "gamerule spawn_mobs false" …
// It runs each command in order, prints `<cmd> => <reply>` for each, and exits 1 unless every reply was
// accepted (empty or `unknown`/`error`/`incomplete` replies count as a refusal, the same test bench.js uses
// for `kick`).
'use strict';
const net = require('net');

function client(host, port, pass, opts = {}) {
  const timeoutMs = opts.timeoutMs || 15000;
  const sock = net.connect(port, host);
  sock.setNoDelay(true);
  let acc = Buffer.alloc(0);
  let authed = false;
  let open = true;
  let nextId = 1;
  const pending = new Map();   // id -> {resolve, timer}
  const queue = [];            // {cmd, resolve}
  let busy = false;
  let resolveReady, rejectReady;
  const ready = new Promise((res, rej) => { resolveReady = res; rejectReady = rej; });
  sock.once('error', (e) => { open = false; rejectReady(new Error('rcon connect: ' + e.message)); });

  function send(id, type, body) {
    const b = Buffer.from(body, 'utf8');
    const p = Buffer.alloc(14 + b.length);
    p.writeInt32LE(10 + b.length, 0);
    p.writeInt32LE(id, 4);
    p.writeInt32LE(type, 8);
    b.copy(p, 12);
    p.writeInt16LE(0, 12 + b.length);
    sock.write(p);
  }
  send(0, 3, pass); // SERVERDATA_AUTH

  function throwRcon(msg) {
    while (queue.length) queue.shift().resolve({ ok: false, text: 'RCON DEAD: ' + msg });
    for (const [, p] of pending) { clearTimeout(p.timer); p.resolve({ ok: false, text: 'RCON DEAD: ' + msg }); }
    pending.clear(); busy = false;
  }
  function pump() {
    if (busy || !authed || !queue.length) return;
    busy = true;
    const { cmd, resolve } = queue.shift();
    const id = nextId++;
    const timer = setTimeout(() => {
      pending.delete(id); busy = false;
      resolve({ ok: false, text: 'RCON TIMEOUT: ' + cmd });
      pump();
    }, timeoutMs);
    pending.set(id, { resolve, timer });
    send(id, 2, cmd);
  }
  sock.on('data', (d) => {
    acc = Buffer.concat([acc, d]);
    while (acc.length >= 12) {
      const L = acc.readInt32LE(0);
      if (acc.length < 4 + L) break;
      const rid = acc.readInt32LE(4);
      const body = acc.toString('utf8', 12, 4 + L - 2);
      acc = acc.slice(4 + L);
      if (rid === -1) {
        open = false; sock.destroy();
        rejectReady(new Error('rcon auth failed'));
        throwRcon('rcon auth failed');
        continue;
      }
      if (!authed) { authed = true; resolveReady(); pump(); continue; } // auth response
      const p = pending.get(rid);
      if (!p) continue; // spurious packet (post-auth type-0 echo)
      pending.delete(rid);
      clearTimeout(p.timer);
      p.resolve({ ok: true, text: body });
      busy = false;
      pump();
    }
  });
  sock.on('error', () => { open = false; });
  sock.on('close', () => { open = false; });

  async function cmd(command) {
    if (!open) return { ok: false, text: 'RCON CLOSED' };
    return new Promise((resolve) => { queue.push({ cmd: command, resolve }); pump(); });
  }
  function close() { try { sock.end(); } catch {} }
  return { ready, cmd, close, isOpen: () => open };
}

/// True when a command reply means the server refused it. Empty replies are refusals for the commands the
/// driver sends on purpose (a gamerule assignment answers with the new value); `unknown`/`error`/`incomplete`
/// cover both vanilla's and our own text.
function refused(text) {
  return !text || /unknown|incomplete|incorrect|no such|error/i.test(text);
}

module.exports = { client, refused };

// ------------------------------------------------------------------- CLI ----
if (require.main === module) {
  const args = process.argv.slice(2);
  const opt = { host: '127.0.0.1', port: 0, pass: '', commands: [] };
  for (let i = 0; i < args.length; i++) {
    const k = args[i];
    if (k === '--host') opt.host = args[++i];
    else if (k === '--port') opt.port = Number(args[++i]);
    else if (k === '--pass') opt.pass = args[++i];
    else if (k === '--expect-ok') opt.commands.push(args[++i]);
    else {
      console.error('rcon: unknown argument ' + k);
      console.error('usage: node rcon.js --port P [--host H] [--pass PW] --expect-ok "cmd" [--expect-ok "cmd" ...]');
      process.exit(2);
    }
  }
  if (!opt.port || !opt.commands.length) {
    console.error('rcon: need --port and at least one --expect-ok');
    process.exit(2);
  }
  (async () => {
    const rc = client(opt.host, opt.port, opt.pass);
    let bad = 0;
    try {
      await rc.ready;
    } catch (e) {
      console.error('rcon: ' + e.message);
      process.exit(1);
    }
    for (const c of opt.commands) {
      const r = await rc.cmd(c);
      const ok = r.ok && !refused(r.text);
      if (!ok) bad++;
      console.log(`${ok ? 'ok  ' : 'FAIL'} ${c} => ${JSON.stringify(r.text)}`);
    }
    rc.close();
    process.exit(bad ? 1 : 0);
  })();
}
