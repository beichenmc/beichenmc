// Real offline clients, intentionally reconnected in reverse order after a cold
// restart. A count alone cannot detect swapped player records or stripped tags.
import { connectJava263Bot } from '../bedrock-bots/java263_client.mjs';
import rcon from '../bench/rcon.js';
import { writeFileSync } from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';

const [phase, game, control, count, report] = process.argv.slice(2);
const host = '127.0.0.1';
const ids = Array.from({ length: Number(count) }, (_, i) => i + 1);
if (phase === 'reload' || phase === 'import') ids.reverse();
const rc = rcon.client(host, Number(control), process.env.SMP_RCON_PASSWORD);
const clients = [], failures = [];
let assertions = 0;
async function command(cmd, expect) {
  const { ok, text } = await rc.cmd(cmd);
  if (!ok) throw new Error(text);
  assertions++;
  if (!expect.test(text.trim())) failures.push({ cmd, expected: expect.source, actual: text });
}

try {
  await rc.ready;
  for (const id of ids) {
    const bot = await connectJava263Bot({ host, port: Number(game), username: `StoreBot${id}`, timeoutMs: 60000 });
    clients.push(bot);
  }
  for (const id of ids) {
    const name = `StoreBot${id}`;
    if (phase === 'seed') await command(`gamemode creative ${name}`, /creative/i);
    // Include both signs and both sides of a region boundary.
    const x = [511, 512, -513, -512, -1, 0][(id - 1) % 6];
    const z = id * 3;
    await command(`tp ${name} ${x + 0.5} 202 ${z + 0.5}`, /teleported/i);
    const deadline = Date.now() + 30000;
    while (!(await rc.cmd(`execute if loaded ${x} 201 ${z}`)).text.includes('Test passed')) {
      if (Date.now() > deadline) throw new Error(`chunk did not load for ${name} at ${x},${z}`);
      await sleep(100);
    }
    if (phase === 'seed') await command(`setblock ${x} 201 ${z} barrel`, /changed|placed/i);
    await command(`execute if block ${x} 201 ${z} barrel`, /^Test passed$/);
    for (const [owner, slot, kind, n] of [
      [`entity ${name}`, 'hotbar.0', 'diamond', id],
      [`entity ${name}`, 'enderchest.26', 'emerald', 2 * id],
      [`block ${x} 201 ${z}`, 'container.26', 'gold_ingot', 3 * id],
    ]) {
      const marker = `{owner:${id},nested:{token:[I;7,${id},-3]}}`;
      if (phase === 'seed') {
        await command(`item replace ${owner} ${slot} with minecraft:${kind}[minecraft:custom_data=${marker}] ${n}`, /replaced/i);
      }
      const expected = new RegExp(`^Test passed\\. Count: ${n}$`);
      await command(`execute if items ${owner} ${slot} minecraft:${kind}[minecraft:custom_data~${marker}]`, expected);
      await command(`execute if items ${owner} ${slot.split('.')[0]}.* minecraft:${kind}`, expected);
    }
  }
  if (phase !== 'reload') await command('save-all flush', /saved the game/i);
  for (const client of clients) {
    if (client.closed || client.errors.length) failures.push({ name: client.username, closed: client.closed, errors: client.errors });
  }
} catch (error) {
  failures.push({ error: error.message });
} finally {
  for (const client of clients) client.close();
  rc.close();
  writeFileSync(report, JSON.stringify({ phase, clients: clients.length, assertions, failures }, null, 2));
  console.log(`${phase}: ${clients.length} clients, ${assertions} assertions, ${failures.length} failures`);
  if (failures.length) process.exitCode = 1;
}
