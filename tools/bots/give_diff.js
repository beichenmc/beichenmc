// give_diff.js — data-component wire diff: beichenmc vs the vanilla oracle.
//
// For each scenario the same `/give <bot> <item>[<components>]` runs on both
// servers (via RCON) at a bot whose inventory was just cleared. The raw
// clientbound frames are tapped before nmp's deserializer (capture.js
// pattern), the ItemStack byte payload is extracted from every
// `set_slot` / `window_items` (ContainerSetContent) frame, and the two item
// byte lists are compared — bit-for-bit. The oracle's bytes ARE the expected
// value; any difference (and any client decode error) fails the run.
//
// Why item bytes and not the whole packet: the two servers need not agree on
// WHICH packet they use for the same inventory mutation (vanilla sends
// `set_slot` for the changed slot; beichenmc sends `window_items`), only on
// how the item itself is serialised (`ItemStack.OPTIONAL_STREAM_CODEC`:
// VarInt count | VarInt item id | DataComponentPatch).
//
// Usage:
//   node give_diff.js [scenarios...]
//     --oracle host:port:rconPort:rconPass
//     --ours   host:port:rconPort:rconPass
//     --raw    (also print every captured frame in hex)
// Defaults: --oracle $BEICHEN_ORACLE (host:port:rconPort:rconPass), else
//           127.0.0.1:25590:25591:oracle
//           --ours   127.0.0.1:25660:25760:smoke
// Each scenario joins with its own fresh username (Gv<nn>), so no saved
// player data from an earlier run can leak into the capture window.
// Exit 0 = identical item bytes on both servers, 1 = any diff/error.
const H = require('./lib/harness');

const argv = process.argv.slice(2);
function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass };
}
// The oracle under test: `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins, else
// the historical gate oracle (`tools/bots/lib/harness.js` `oracleEndpoint`).
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25660, rconPort: 25760, rconPass: 'smoke' };
const only = [];
let RAW = false;
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (argv[i] === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (argv[i] === '--raw') RAW = true;
  else only.push(argv[i]);
}

// One `/give` per data component under test (plus the filterable/vector/flag
// variants of the same codecs). `@p` is substituted with the bot name: our
// RCON grammar has no entity selectors.
const SCENARIOS = {
  lore: 'give @p diamond_sword[lore=["line1","line2"]] 1',
  lore_empty: 'give @p diamond_sword[lore=[]] 1',
  dyed_color: 'give @p leather_chestplate[dyed_color=16711680] 1',
  dyed_color_negative: 'give @p leather_chestplate[dyed_color=-1] 1',
  dyed_color_vector: 'give @p leather_chestplate[dyed_color=[1.0,0.0,0.5]] 1',
  written_book: 'give @p written_book[written_book_content={title:"T",author:"A",pages:["hi"]}] 1',
  written_book_full:
    'give @p written_book[written_book_content={title:"T",author:"A",generation:2,pages:["hi","there"],resolved:1b}] 1',
  written_book_filtered:
    'give @p written_book[written_book_content={title:{raw:"T",filtered:"U"},author:"A",pages:[{raw:"hi"}]}] 1',
  writable_book: 'give @p writable_book[writable_book_content={pages:["p1","p2"]}] 1',
  writable_book_filtered:
    'give @p writable_book[writable_book_content={pages:[{raw:"a",filtered:"b"},"c"]}] 1',
  trim: 'give @p diamond_chestplate[trim={pattern:"minecraft:sentry",material:"minecraft:gold"}] 1',
  trim_iron: 'give @p iron_helmet[trim={pattern:"minecraft:wild",material:"minecraft:netherite"}] 1',
  fireworks: 'give @p firework_rocket[fireworks={flight_duration:2,explosions:[{shape:"burst",colors:[16711680]}]}] 1',
  fireworks_full:
    'give @p firework_rocket[fireworks={flight_duration:255,explosions:[{shape:"creeper",colors:[1,2],fade_colors:[3],has_trail:1b,has_twinkle:1b},{shape:"small_ball"}]}] 1',
  firework_explosion:
    'give @p firework_star[firework_explosion={shape:"creeper",colors:[1,2],fade_colors:[3],has_trail:1b,has_twinkle:1b}] 1',
  firework_explosion_min: 'give @p firework_star[firework_explosion={shape:"star"}] 1',
  // Prototype-equal values: vanilla applies components with `ItemStack.set` ->
  // `PatchedDataComponentMap.set`, which drops an entry equal to the item's
  // prototype default (PatchedDataComponentMap) — `lore` defaults
  // to `[]` and `enchantments` to `{}` on every item, `fireworks` to
  // `{flight_duration:1b}` on a rocket, `max_stack_size` to 64 on stone.
  lore_empty: 'give @p diamond_sword[lore=[]] 1',
  enchantments_empty: 'give @p diamond_sword[enchantments={}] 1',
  writable_book_empty: 'give @p writable_book[writable_book_content={pages:[]}] 1',
  fireworks_default: 'give @p firework_rocket[fireworks={flight_duration:1}] 1',
  max_stack_default: 'give @p stone[max_stack_size=64] 1',
  // ... and `remove` only records a removal when the prototype HAS the
  // component (PatchedDataComponentMap): `lore` has a default so
  // the removal is kept, `custom_name` has none so the removal is a no-op.
  remove_lore: 'give @p diamond_sword[!lore] 1',
  remove_custom_name: 'give @p diamond_sword[!custom_name] 1',
};

// ---------------------------------------------------------------------------
// Raw ItemStack extraction
//
// `ItemStack.OPTIONAL_STREAM_CODEC` (ItemStack): `VarInt count`,
// then when count > 0 `Item.STREAM_CODEC` (plain `VarInt` registry id) and the
// patch. `DataComponentPatch.STREAM_CODEC` (DataComponentPatch):
//   VarInt positiveCount | VarInt negativeCount |
//   (VarInt typeId | <that component's value codec>)* | VarInt typeId*
// — both counts lead, and values carry no length prefix: each component's own
// stream codec delimits itself. Every scenario below therefore needs a skip
// rule per component it can produce; an unknown type id is a hard error rather
// than a silent mis-compare.
// ---------------------------------------------------------------------------

function readVarInt(buf, pos) {
  let value = 0;
  let shift = 0;
  const start = pos;
  for (;;) {
    const b = buf[pos++];
    if (b === undefined) throw new Error('varint overrun');
    value |= (b & 0x7f) << shift;
    if ((b & 0x80) === 0) break;
    shift += 7;
    if (pos - start > 5) throw new Error('varint too long');
  }
  return { value: value | 0, next: pos };
}
const readShort = (buf, pos) => ({ value: buf.readInt16BE(pos), next: pos + 2 });
const readBool = (buf, pos) => ({ value: buf[pos] !== 0, next: pos + 1 });
const skipVarInt = (buf, pos) => readVarInt(buf, pos).next;
function skipString(buf, pos) {
  const n = readVarInt(buf, pos);
  return n.next + n.value;
}

// Network NBT (`NbtIo.readAnyTag`: one tag-id byte, then the payload).
function skipNbt(buf, pos) {
  const id = buf[pos];
  return skipNbtPayload(buf, pos + 1, id);
}
function skipNbtPayload(buf, pos, id) {
  switch (id) {
    case 0: return pos;
    case 1: return pos + 1;
    case 2: return pos + 2;
    case 3: return pos + 4;
    case 4: return pos + 8;
    case 5: return pos + 4;
    case 6: return pos + 8;
    case 7: return pos + 4 + buf.readInt32BE(pos);
    case 8: return pos + 2 + buf.readUInt16BE(pos);
    case 9: {
      const el = buf[pos];
      const n = buf.readInt32BE(pos + 1);
      let p = pos + 5;
      for (let i = 0; i < n; i++) p = skipNbtPayload(buf, p, el);
      return p;
    }
    case 10: {
      let p = pos;
      for (;;) {
        const t = buf[p++];
        if (t === 0) return p;
        p = skipNbtPayload(buf, p + 2 + buf.readUInt16BE(p), t); // named entry
      }
    }
    case 11: return pos + 4 + buf.readInt32BE(pos) * 4;
    case 12: return pos + 4 + buf.readInt32BE(pos) * 8;
    default: throw new Error(`unknown NBT tag id ${id}`);
  }
}

// Component protocol ids by name, from the 26.3 `data_component_type` registry
// (`H.dataComponentId` reads crates/data/assets/registries.json). The wire id
// moves with every release (dyed_color was 44 in 26.2, 47 in 26.3), so a
// hard-coded table silently mis-skips the next component (writable_book_content
// read as trim). An unresolved name is a harness error, not a skip.
const C = {};
for (const name of ['lore', 'enchantments', 'stored_enchantments', 'dyed_color',
  'writable_book_content', 'written_book_content', 'trim', 'firework_explosion', 'fireworks']) {
  C[name] = H.dataComponentId(`minecraft:${name}`);
  if (C[name] === null) throw new Error(`minecraft:${name} missing from the data_component_type registry`);
}

function skipExplosion(buf, pos) {
  pos = skipVarInt(buf, pos); // shape idMapper
  for (let i = 0; i < 2; i++) { // colors, fade_colors
    const n = readVarInt(buf, pos);
    pos = n.next + n.value * 4;
  }
  return pos + 2; // has_trail, has_twinkle
}
// `Filterable<T>` (Filterable): value, then bool + optional value.
function skipFilterable(buf, pos, skipValue) {
  pos = skipValue(buf, pos);
  const has = readBool(buf, pos);
  return has.value ? skipValue(buf, has.next) : has.next;
}
function skipComponentValue(id, buf, pos) {
  switch (id) {
    case C.lore: {
      const n = readVarInt(buf, pos);
      let p = n.next;
      for (let i = 0; i < n.value; i++) p = skipNbt(buf, p);
      return p;
    }
    case C.dyed_color: return pos + 4; // big-endian i32
    // `ItemEnchantments.STREAM_CODEC`: VarInt count, then (plain
    // `minecraft:enchantment` entry id, VarInt level) pairs.
    case C.enchantments:
    case C.stored_enchantments: {
      const n = readVarInt(buf, pos);
      let p = n.next;
      for (let i = 0; i < n.value; i++) p = skipVarInt(buf, skipVarInt(buf, p));
      return p;
    }
    case C.trim: return skipVarInt(buf, skipVarInt(buf, pos)); // two holder refs
    case C.firework_explosion: return skipExplosion(buf, pos);
    case C.fireworks: {
      const n = readVarInt(buf, skipVarInt(buf, pos)); // flight, then explosions
      let p = n.next;
      for (let i = 0; i < n.value; i++) p = skipExplosion(buf, p);
      return p;
    }
    case C.written_book_content: {
      let p = skipFilterable(buf, pos, skipString); // title
      p = skipString(buf, p); // author
      p = skipVarInt(buf, p); // generation
      const n = readVarInt(buf, p);
      p = n.next;
      for (let i = 0; i < n.value; i++) p = skipFilterable(buf, p, skipNbt); // pages
      return p + 1; // resolved
    }
    case C.writable_book_content: {
      const n = readVarInt(buf, pos);
      let p = n.next;
      for (let i = 0; i < n.value; i++) p = skipFilterable(buf, p, skipString);
      return p;
    }
    default:
      throw new Error(`no skip rule for component id ${id} — add one to skipComponentValue`);
  }
}

function skipPatch(buf, pos) {
  const positive = readVarInt(buf, pos);
  pos = positive.next;
  const negative = readVarInt(buf, pos);
  pos = negative.next;
  for (let i = 0; i < positive.value; i++) {
    const t = readVarInt(buf, pos); // type id
    pos = skipComponentValue(t.value, buf, t.next);
  }
  for (let i = 0; i < negative.value; i++) pos = skipVarInt(buf, pos);
  return pos;
}

// Read one optional ItemStack: `{ empty, next, bytes }`.
function readItem(buf, pos) {
  const start = pos;
  const count = readVarInt(buf, pos);
  if (count.value === 0) return { empty: true, next: count.next };
  let p = skipVarInt(buf, count.next); // item id
  p = skipPatch(buf, p);
  return { empty: false, next: p, bytes: buf.slice(start, p) };
}

// Non-empty ItemStack payloads (count | item id | patch) carried by a
// `set_slot` / `window_items` frame. `payload` includes the leading packet-id
// varint (nmp `client.on('packet')` buffer). The parse must land exactly on the
// frame end — a silently wrong skip rule would desync and throw here.
function nonEmptyItems(name, payload) {
  const out = [];
  let pos = readVarInt(payload, 0).next; // packet id
  pos = readVarInt(payload, pos).next; // container id
  pos = readVarInt(payload, pos).next; // state id
  if (name === 'set_slot') {
    pos = readShort(payload, pos).next; // slot
    const item = readItem(payload, pos);
    if (!item.empty) out.push(item.bytes.toString('hex'));
    pos = item.next;
  } else if (name === 'window_items') {
    const n = readVarInt(payload, pos);
    pos = n.next;
    for (let i = 0; i < n.value; i++) {
      const item = readItem(payload, pos);
      pos = item.next;
      if (!item.empty) out.push(item.bytes.toString('hex'));
    }
    const carried = readItem(payload, pos);
    pos = carried.next;
    if (!carried.empty) out.push(carried.bytes.toString('hex'));
  } else {
    return out;
  }
  if (pos !== payload.length) {
    throw new Error(`${name} parse left ${payload.length - pos} of ${payload.length} bytes unread`);
  }
  return out;
}

// ---------------------------------------------------------------------------
// Scenario runner
// ---------------------------------------------------------------------------

async function runScenario(ep, command, name) {
  const rc = H.rconClient(ep.host, ep.rconPort, ep.rconPass);
  const bot = await H.spawnBot({ host: ep.host, port: ep.port, username: name });
  const frames = [];
  const onPacket = (data, meta, buffer) => {
    const pname = meta && meta.name;
    if (!buffer || (pname !== 'set_slot' && pname !== 'window_items')) return;
    frames.push({ name: pname, buf: buffer });
  };
  try {
    bot._client.on('packet', onPacket);
    await bot.waitForChunksToLoad();
    // No item pickup can move into the captured slot: the bot must not be
    // standing on drops (see the kill below for the residual race).
    await H.setupPlatform(rc, [name]); // fills + gamemode survival + clear + tp
    // setupPlatform ignores its RCON output; verify the clear actually landed
    // (a bot name that is new to the server has no saved inventory anyway, but
    // a failed clear would silently leave items in the window).
    const clr = await rc.cmd(`clear ${name}`);
    if (/no player|unknown|incorrect|error/i.test(clr)) {
      throw new Error(`clear failed: ${String(clr).slice(0, 200)}`);
    }
    await H.sleep(1200);
    // Stray item entities picked up mid-capture add a SECOND `set_slot` (the
    // pickup), which reads as a diff even though the given item is
    // byte-identical (`crafting_diff.js` hit the same flake and kills them for
    // the same reason, e39770a1). The oracle is shared, so another bot's drops
    // can be lying on the platform the bot spawns on.
    for (let i = 0; i < 3; i++) {
      const out = String(await rc.cmd('kill @e[type=item]'));
      if (/Killed|No entity|error|unknown/i.test(out)) break;
      await H.sleep(300);
    }
    await H.sleep(500);
    frames.length = 0; // capture window opens after the platform/clear traffic
    const res = await rc.cmd(command.replace('@p', name));
    if (/error|unknown|incorrect|failed|not supported/i.test(res) && !/success|gave/i.test(res)) {
      throw new Error(`give failed: ${String(res).slice(0, 200)}`);
    }
    await H.sleep(1500);
    const items = [];
    const warns = [];
    for (const f of frames) {
      try {
        items.push(...nonEmptyItems(f.name, f.buf));
      } catch (e) {
        // An unrelated resync (e.g. a delayed slot correction) must not hide
        // the item under test, but it is reported loudly and fails if it left
        // us with nothing to compare.
        warns.push(`${f.name}: ${e.message} (${f.buf.toString('hex').slice(0, 120)})`);
      }
    }
    if (items.length === 0) {
      throw new Error(`no item bytes captured${warns.length ? ` (frame errors: ${warns.join('; ')})` : ''}`);
    }
    items.sort();
    // Dedupe: a server may report the same stack in several frames.
    const uniq = [...new Set(items)];
    return {
      items: uniq,
      packets: frames.map((f) => f.name),
      raw: frames.map((f) => `${f.name}:${f.buf.toString('hex')}`),
      warns,
    };
  } finally {
    bot._client.removeListener('packet', onPacket);
    try { bot.quit(); } catch (_) {}
    await H.sleep(400);
  }
}

function rowEqual(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

async function main() {
  const names = only.length ? only : Object.keys(SCENARIOS);
  let bad = 0;
  for (let i = 0; i < names.length; i++) {
    const n = names[i];
    if (!SCENARIOS[n]) { console.log('unknown scenario', n); bad++; continue; }
    // One fresh username per scenario (<=16 chars): a reused name would make
    // both servers load that name's SAVED inventory, which leaks items from
    // earlier sessions into the capture window on both sides.
    const botName = `Gv${String(i).padStart(2, '0')}`;
    let oracle, ours, err = null;
    try {
      oracle = await runScenario(ORACLE, SCENARIOS[n], botName);
    } catch (e) { err = `oracle: ${e.message}`; }
    if (!err) {
      try {
        ours = await runScenario(OURS, SCENARIOS[n], botName);
      } catch (e) { err = `ours: ${e.message}`; }
    }
    if (err) { bad++; console.log(` FAIL ${n}: ${err}`); continue; }
    const same = rowEqual(oracle.items, ours.items);
    if (!same) bad++;
    console.log(` ${same ? ' OK ' : 'DIFF'} ${n}  (oracle ${oracle.packets.join('+') || 'none'}, ours ${ours.packets.join('+') || 'none'})`);
    if (RAW) {
      console.log(`   oracle raw ${JSON.stringify(oracle.raw)}`);
      console.log(`   ours   raw ${JSON.stringify(ours.raw)}`);
    }
    for (const w of [...oracle.warns, ...ours.warns]) console.log(`   WARN  ${w}`);
    if (!same) {
      console.log(`   oracle ${JSON.stringify(oracle.items)}`);
      console.log(`   ours   ${JSON.stringify(ours.items)}`);
    } else {
      console.log(`   bytes  ${JSON.stringify(oracle.items)}`);
    }
  }
  console.log(`\n${names.length - bad}/${names.length} scenarios identical`);
  // decodeSummary() always returns an object; only a non-zero count is a failure.
  const decode = H.decodeSummary ? H.decodeSummary() : { count: 0, byPacket: {} };
  if (decode.count) console.log(`DECODE-ERRORS ${decode.count}: ${JSON.stringify(decode.byPacket)}`);
  process.exit(bad === 0 && decode.count === 0 ? 0 : 1);
}

main().catch((e) => { console.error(e); process.exit(1); });
