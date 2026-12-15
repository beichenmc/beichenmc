#!/usr/bin/env node
// Live-lab smoke for the opt-in beta bug intake (tools/smp/bug.md).
//
// Joins a loopback lab server as a protocol-778 bot and files a report with the
// real unsigned command packet — minecraft:chat_command, protocol_id 7 in the
// extracted 26.4 packet table (vanilla-data/data/packets.json,
// play.serverbound); body is the single utf8 command string WITHOUT a leading
// slash. (Sending "/bug ..." through the chat packet is wrong: it is literal
// chat text, never dispatched as a command.)
//
// Opt-in only: refuses to run unless BEICHEN_BUG_SMOKE=1 is set. Intended for
// the tools/smp/lab.py loopback lab (online-mode=false, white-list=false);
// never point it at a public server.
//
// Usage:
//   BEICHEN_BUG_SMOKE=1 node tools/smp/bug_smoke.mjs --port 25565 \
//     [--host 127.0.0.1] [--username BugSmoke] [--note "fell through the floor"]
// Prints BUG_SMOKE_PASS id=<n> and exits 0 once the server's
// "[Bug] Report #<n> queued" reply is observed; exits 1 on timeout (dumping
// every chat line seen) and 2 on setup/usage errors.

import { connectJava263Bot, encodeString } from '../bedrock-bots/java263_client.mjs';

const CHAT_COMMAND_ID = 7; // minecraft:chat_command (unsigned), play/serverbound

function parseArgs(argv) {
  const out = { host: '127.0.0.1', port: 25565, username: 'BugSmoke', note: 'fell through the floor at spawn', timeoutMs: 30000 };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const v = argv[i + 1];
    if (a === '--host' && v) { out.host = v; i++; }
    else if (a === '--port' && v) { out.port = Number(v); i++; }
    else if (a === '--username' && v) { out.username = v; i++; }
    else if (a === '--note' && v) { out.note = v; i++; }
    else if (a === '--timeout-ms' && v) { out.timeoutMs = Number(v); i++; }
    else { throw new Error(`unknown argument: ${a}`); }
  }
  return out;
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function main() {
  if (process.env.BEICHEN_BUG_SMOKE !== '1') {
    console.error('BUG_SMOKE_FAIL reason=opt-in-required set BEICHEN_BUG_SMOKE=1 to run this live-lab smoke');
    return 2;
  }
  let args;
  try {
    args = parseArgs(process.argv.slice(2));
  } catch (e) {
    console.error(`BUG_SMOKE_FAIL reason=usage ${e.message}`);
    return 2;
  }
  // chat_command carries the command WITHOUT the leading slash (the server
  // re-attaches it during dispatch); normalize a `--note` given as a command.
  let command = args.note.replace(/^\//, '');
  if (command === 'bug') command = 'bug smoke report';
  else if (!command.startsWith('bug ')) command = `bug ${command}`;
  command = command.replace(/[\u0000-\u001f]/g, ' ').trim().slice(0, 32767);

  let client;
  try {
    client = await connectJava263Bot({ host: args.host, port: args.port, username: args.username, timeoutMs: args.timeoutMs });
  } catch (e) {
    console.error(`BUG_SMOKE_FAIL reason=connect ${e.message}`);
    return 2;
  }
  try {
    const deadline = Date.now() + args.timeoutMs;
    while (!client.spawned && Date.now() < deadline) await sleep(100);
    if (!client.spawned) {
      console.error(`BUG_SMOKE_FAIL reason=not-spawned state=${client.state}`);
      return 1;
    }

    const seenBefore = client.chatMessages.length;
    client.sendPacket(CHAT_COMMAND_ID, encodeString(command));

    const replyRe = /\[Bug\] Report #(\d+) queued/;
    while (Date.now() < deadline) {
      for (const msg of client.chatMessages.slice(seenBefore)) {
        const m = replyRe.exec(msg);
        if (m) {
          console.log(`BUG_SMOKE_PASS id=${m[1]} username=${args.username} command=${JSON.stringify(command)}`);
          return 0;
        }
      }
      await sleep(100);
    }
    console.error(
      `BUG_SMOKE_FAIL reason=timeout-no-queued-reply seen=${JSON.stringify(client.chatMessages.slice(seenBefore))}`,
    );
    return 1;
  } finally {
    client.close();
  }
}

process.exit(await main());
