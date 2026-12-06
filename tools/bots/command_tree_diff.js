// command_tree_diff.js — differential harness for `/locate structure`-class tab-completion bugs:
// the `declare_commands` tree (parser ids, properties, suggestion providers, flags, redirects) and
// the server's answers to `ServerboundCommandSuggestionPacket`, beichenmc vs the vanilla 26.3 oracle.
//
//   node tools/bots/command_tree_diff.js [--oracle spec] [--ours spec] [--suggest] [--baseline f]
//        [--update-baseline] [--dump <port>-cmdtree.json]
//
// `spec` is `host:port:rconPort[:rconPass]`; `--oracle` defaults to `BEICHEN_ORACLE`, else the gate
// oracle 127.0.0.1:25590:25591:oracle; `--ours` defaults to 127.0.0.1:25820:25821:smoke.
//
// Why a live diff and not a fixture: the vanilla `commands.json` data-generator report carries no
// suggestion ids at all (`crates/testkit/tests/command_tree_parity.rs` says so), and only the live
// server can answer a suggestion request. Both servers are made op 4 (`op <bot>` over RCON + one
// reconnect, `PlayerList.op` writes `ops.json`), because vanilla sends a permission-filtered tree
// (`Commands.sendCommands` / `Commands.hasPermission`) and we must compare the full op tree.
//
// Tree comparison: the packet is a DAG (the `execute run` and `return run` redirects point back at
// the root), so every node is rendered as a PATH of names from the root (cycles cut, depth-capped)
// and compared field by field: node type, parser id, parser properties (canonical JSON), suggestion
// provider id, `executable`, `restricted` and the redirect chain. Sibling order is not compared —
// brigadier's completion does not depend on it (`CommandNode.getRelevantNodes`).
//
// Suggestion comparison: every probe line is sent as `ServerboundCommandSuggestionPacket` (raw frame:
// the 26.3 minecraft-data build in tools/bots/node263 has no schema for it) and the `command_suggestions`
// reply is compared: `start`, `length`, and the match list in order (text + tooltip presence).
// The probe table must cover every `ask_server` parser kind the oracle declares, or the run fails —
// that is what keeps this harness honest when a new command lands.
//
// Exit 0 = tree and suggestions identical to the oracle; 1 = any difference.
const H = require('./lib/harness');

// ---- endpoints -------------------------------------------------------------
function parseEndpoint(spec, def) {
  if (!spec) return def;
  const [host, port, rconPort, rconPass] = spec.split(':');
  return { host, port: +port, rconPort: +rconPort, rconPass: rconPass || 'oracle' };
}
const argv = process.argv.slice(2);
let ORACLE = H.oracleEndpoint();
let OURS = { host: '127.0.0.1', port: 25820, rconPort: 25821, rconPass: 'smoke' };
let DO_SUGGEST = true;
let BASELINE = null;
let UPDATE_BASELINE = false;
let DUMP = null;
for (let i = 0; i < argv.length; i++) {
  const a = argv[i];
  if (a === '--oracle') ORACLE = parseEndpoint(argv[++i], ORACLE);
  else if (a === '--ours') OURS = parseEndpoint(argv[++i], OURS);
  else if (a === '--suggest') DO_SUGGEST = true;
  else if (a === '--no-suggest') DO_SUGGEST = false;
  else if (a === '--baseline') BASELINE = argv[++i];
  else if (a === '--update-baseline') UPDATE_BASELINE = true;
  else if (a === '--dump') DUMP = argv[++i];
  else {
    console.error(`command_tree_diff: unknown argument ${a}`);
    process.exit(2);
  }
}

// ---- wire helpers ---------------------------------------------------------
function varint(n) {
  const out = [];
  do {
    let b = n & 0x7f;
    n >>>= 7;
    if (n) b |= 0x80;
    out.push(b);
  } while (n);
  return Buffer.from(out);
}
function mcString(s) {
  const d = Buffer.from(s, 'utf8');
  return Buffer.concat([varint(d.length), d]);
}

// ---- capture --------------------------------------------------------------
// Join once (so usercache knows the name), `op` it over RCON, rejoin and take the op-4 tree.
async function captureTree(spec, username) {
  const rcon = H.rconClient(spec.host, spec.rconPort, spec.rconPass);
  const first = H.createBot({ host: spec.host, port: spec.port, username, version: '26.3', auth: 'offline' });
  await new Promise((res, rej) => {
    first.once('spawn', res);
    first.once('error', rej);
    setTimeout(() => rej(new Error(`${username}: join timeout`)), 20000);
  });
  await rcon.cmd(`op ${username}`);
  first.quit();
  await H.sleep(500);

  const bot = H.createBot({ host: spec.host, port: spec.port, username, version: '26.3', auth: 'offline' });
  const tree = await new Promise((res, rej) => {
    bot._client.on('declare_commands', res);
    bot.once('error', rej);
    setTimeout(() => rej(new Error(`${username}: declare_commands timeout`)), 20000);
  });
  // The bot stays connected so the suggestion probes share its session and permissions.
  return { bot, tree };
}

// ---- tree normalisation ---------------------------------------------------
// `minecraft:command_argument_type` ids the patched 26.3 data build has no mapping for (it stops at
// 56); the names are the registry's own (`reports/registries.json`, protocol ids 57 and 60).
const PARSER_NAMES = { 57: 'minecraft:slot_source', 60: 'minecraft:swing_animation' };
function parserName(parser) {
  if (parser === undefined) return undefined;
  return typeof parser === 'number' ? PARSER_NAMES[parser] ?? String(parser) : parser;
}
function nodeType(node) {
  return ['root', 'literal', 'argument'][node.flags.command_node_type] ?? '?';
}
function nodeName(node) {
  return node.extraNodeData && node.extraNodeData.name !== undefined ? node.extraNodeData.name : null;
}
function nodeLabel(node) {
  const t = nodeType(node);
  if (t === 'root') return '<root>';
  const name = nodeName(node);
  return t === 'argument' ? `${name}<${parserName(node.extraNodeData.parser)}>` : name;
}
function canonicalJson(value) {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(',')}]`;
  if (value && typeof value === 'object') {
    const keys = Object.keys(value).sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJson(value[k])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}
// The redirect chain as labels, stopping at a repeat or a non-redirect node.
function redirectChain(nodes, node) {
  const seen = new Set();
  const parts = [];
  let cur = node;
  while (cur && cur.flags.has_redirect_node && cur.redirectNode !== undefined && !seen.has(cur.redirectNode)) {
    seen.add(cur.redirectNode);
    const target = nodes[cur.redirectNode];
    parts.push(nodeLabel(target));
    cur = target;
  }
  return parts.join('>');
}
function record(nodes, node) {
  const t = nodeType(node);
  return {
    type: t,
    parser: t === 'argument' ? parserName(node.extraNodeData.parser) ?? '-' : '-',
    properties:
      t === 'argument' && node.extraNodeData.properties !== undefined
        ? canonicalJson(node.extraNodeData.properties)
        : '-',
    suggestion: t === 'argument' && node.extraNodeData.suggestionType ? node.extraNodeData.suggestionType : '-',
    executable: node.flags.has_command ? 'yes' : 'no',
    restricted: node.flags.allows_restricted ? 'yes' : 'no',
    redirect: redirectChain(nodes, node),
  };
}
function recordLine(rec) {
  return `type=${rec.type} parser=${rec.parser} properties=${rec.properties} suggestion=${rec.suggestion} executable=${rec.executable} restricted=${rec.restricted} redirect=${rec.redirect || '-'}`;
}
// path -> record map. The packet is a DAG (redirect cycles), so a path stops at a node that is
// already on it, and the walk is depth-capped.
function pathRecords(nodes) {
  const out = new Map();
  const walk = (i, path, depth) => {
    const node = nodes[i];
    const key = path.join('/') || '<root>';
    if (!out.has(key)) out.set(key, { rec: record(nodes, node), nodeIndex: i });
    if (depth >= 16) return;
    for (const c of node.children) {
      const child = nodes[c];
      const name = nodeType(child) === 'root' ? '<root>' : nodeName(child);
      if (!name) continue;
      // A child that is already on this path is a cycle (`execute run` -> root): the node is compared at
      // its primary path, so the edge is not recorded again.
      if (path.includes(name)) continue;
      walk(c, [...path, name], depth + 1);
    }
  };
  walk(0, [], 0);
  return out;
}

// ---- suggestion probes ----------------------------------------------------
// One probe per argument kind that can complete values, with the parser it is meant to exercise.
// `ask_server` is what the client forwards (`SuggestionProviders.ASK_SERVER` ->
// `SharedSuggestionProvider.customSuggestion`), so every `ask_server` parser kind the oracle declares
// must appear here or the run fails. The registry-valued kinds (`resource`, `resource_or_tag`,
// `resource_or_tag_key`, `resource_key`) are answered by the server too whenever a client asks for
// them — the `/locate structure` row (playtest 2026-11-14 row 15) is that class.
const PROBES = [
  // --- ask_server kinds ----------------------------------------------------
  { cmd: 'function ', kind: 'minecraft:function' },
  { cmd: 'function foo with storage ', kind: 'minecraft:resource_location' },
  { cmd: 'schedule function ', kind: 'minecraft:function' },
  { cmd: 'execute if function ', kind: 'minecraft:function' },
  { cmd: 'data get storage ', kind: 'minecraft:resource_location' },
  { cmd: 'execute if data storage ', kind: 'minecraft:resource_location' },
  { cmd: 'execute store result storage ', kind: 'minecraft:resource_location' },
  { cmd: 'scoreboard players get ', kind: 'minecraft:score_holder' },
  { cmd: 'scoreboard players operation ', kind: 'minecraft:score_holder' },
  { cmd: 'scoreboard players enable ', kind: 'minecraft:score_holder' },
  { cmd: 'execute if score ', kind: 'minecraft:score_holder' },
  { cmd: 'execute store result score ', kind: 'minecraft:score_holder' },
  { cmd: 'team join ', kind: 'minecraft:team' },
  { cmd: 'scoreboard objectives remove ', kind: 'minecraft:objective' },
  { cmd: 'scoreboard objectives setdisplay sidebar ', kind: 'minecraft:objective' },
  { cmd: 'trigger ', kind: 'minecraft:objective' },
  { cmd: 'bossbar get ', kind: 'minecraft:resource_location' },
  { cmd: 'bossbar set ', kind: 'minecraft:resource_location' },
  { cmd: 'stopwatch query ', kind: 'minecraft:resource_location' },
  { cmd: 'place template ', kind: 'minecraft:resource_location' },
  { cmd: 'random value 1..2 ', kind: 'minecraft:resource_location' },
  { cmd: 'schedule clear ', kind: 'minecraft:resource_location' },
  { cmd: 'datapack disable ', kind: 'brigadier:string' },
  { cmd: 'datapack enable ', kind: 'brigadier:string' },
  { cmd: 'tag @p remove ', kind: 'brigadier:string' },
  { cmd: 'pardon ', kind: 'minecraft:game_profile' },
  { cmd: 'pardon-ip ', kind: 'brigadier:string' },
  { cmd: 'op ', kind: 'minecraft:game_profile' },
  { cmd: 'whitelist add ', kind: 'minecraft:game_profile' },
  { cmd: 'advancement grant @p only minecraft:story/root ', kind: 'brigadier:string' },
  { cmd: 'loot give @p loot ', kind: 'minecraft:loot_table' },
  { cmd: 'summon ', kind: 'minecraft:resource' },
  { cmd: 'execute summon ', kind: 'minecraft:resource' },
  { cmd: 'attribute @p ', kind: 'minecraft:resource' },
  { cmd: 'attribute @p minecraft:generic.max_health modifier remove ', kind: 'minecraft:resource_location' },
  { cmd: 'tick rate ', kind: 'brigadier:float' },
  { cmd: 'tick step ', kind: 'minecraft:time' },
  { cmd: 'tick step 100', kind: 'minecraft:time' },
  { cmd: 'time set 100', kind: 'minecraft:time' },
  { cmd: 'time set ', kind: 'minecraft:resource_location' },
  { cmd: 'time query ', kind: 'minecraft:resource' },
  { cmd: 'playsound ', kind: 'minecraft:resource_location' },
  { cmd: 'posteffect add @p ', kind: 'minecraft:resource_location' },
  // --- other value kinds (the server answers these when a client asks) ------
  { cmd: 'locate structure ', kind: 'minecraft:resource_or_tag_key' },
  { cmd: 'locate structure b', kind: 'minecraft:resource_or_tag_key' },
  { cmd: 'locate structure #minecraft:', kind: 'minecraft:resource_or_tag_key' },
  { cmd: 'locate biome ', kind: 'minecraft:resource_or_tag' },
  { cmd: 'locate poi ', kind: 'minecraft:resource_or_tag' },
  { cmd: 'advancement grant @p only ', kind: 'minecraft:resource_key' },
  { cmd: 'recipe give @p ', kind: 'minecraft:resource_key' },
  { cmd: 'effect give @p ', kind: 'minecraft:resource' },
  { cmd: 'enchant @p ', kind: 'minecraft:resource' },
  { cmd: 'clear @p ', kind: 'minecraft:item_predicate' },
  { cmd: 'give @p ', kind: 'minecraft:item_stack' },
  { cmd: 'setblock 0 0 0 ', kind: 'minecraft:block_state' },
  { cmd: 'fill 0 0 0 1 1 1 ', kind: 'minecraft:block_state' },
  { cmd: 'fill 0 0 0 1 1 1 stone replace ', kind: 'minecraft:block_predicate' },
  { cmd: 'item replace entity @p ', kind: 'minecraft:slot_source' },
  { cmd: 'execute if items block 0 0 0 ', kind: 'minecraft:slot_source' },
  { cmd: 'execute positioned over ', kind: 'minecraft:heightmap' },
  { cmd: 'particle ', kind: 'minecraft:particle' },
  { cmd: 'swing @p mainhand ', kind: 'minecraft:swing_animation' },
  { cmd: 'execute in ', kind: 'minecraft:dimension' },
  { cmd: 'tp ', kind: 'minecraft:entity' },
  { cmd: 'gamemode ', kind: 'minecraft:gamemode' },
  // --- the `test` command (not ported; accepted in the baseline) -------------
  { cmd: 'test run ', kind: 'minecraft:resource_selector' },
];

async function probeSuggestions(bot, probes) {
  let tid = 100;
  const pending = new Map();
  bot._client.on('tab_complete', (p) => {
    const resolve = pending.get(p.transactionId);
    if (resolve) {
      pending.delete(p.transactionId);
      resolve(p);
    }
  });
  const out = new Map();
  for (const { cmd: command } of probes) {
    const id = tid++;
    const reply = new Promise((res) => pending.set(id, res));
    const frame = Buffer.concat([varint(15), varint(id), mcString(command)]);
    bot._client.writeRaw(frame);
    const answer = await Promise.race([reply, H.sleep(4000).then(() => null)]);
    out.set(command, answer);
  }
  return out;
}
function summary(answer) {
  if (!answer) return 'no answer';
  const matches = answer.matches.map((m) => (m.tooltip === undefined || m.tooltip === null ? m.match : `${m.match}*`));
  return `start=${answer.start} length=${answer.length} matches=[${matches.join(',')}]`;
}
function compareSuggestions(cmd, ours, oracle) {
  if (!ours && !oracle) return { line: null, ok: true };
  if (!ours || !oracle) {
    return {
      line: `suggest ${JSON.stringify(cmd)}: ours ${summary(ours)} | oracle ${summary(oracle)}`,
      ok: false,
    };
  }
  const a = ours.matches.map((m) => (m.tooltip === undefined || m.tooltip === null ? m.match : `${m.match}*`));
  const b = oracle.matches.map((m) => (m.tooltip === undefined || m.tooltip === null ? m.match : `${m.match}*`));
  if (ours.start === oracle.start && ours.length === oracle.length && a.join('\u0000') === b.join('\u0000')) {
    return { line: `match ${JSON.stringify(cmd)} (${a.length} suggestions)`, ok: true };
  }
  const firstDiff = a.findIndex((v, i) => v !== b[i]);
  const detail = [
    ours.start !== oracle.start ? `start ours=${ours.start} oracle=${oracle.start}` : '',
    ours.length !== oracle.length ? `length ours=${ours.length} oracle=${oracle.length}` : '',
    a.length !== b.length ? `count ours=${a.length} oracle=${b.length}` : '',
    firstDiff >= 0 ? `first diff at ${firstDiff}: ours=${JSON.stringify(a[firstDiff])} oracle=${JSON.stringify(b[firstDiff])}` : '',
  ]
    .filter(Boolean)
    .join('; ');
  const oursOnly = a.filter((v) => !b.includes(v));
  const oracleOnly = b.filter((v) => !a.includes(v));
  return {
    line:
      `suggest ${JSON.stringify(cmd)}: DIFF (${detail})` +
      (oursOnly.length ? ` ours-only=[${oursOnly.slice(0, 12).join(',')}]` : '') +
      (oracleOnly.length ? ` oracle-only=[${oracleOnly.slice(0, 12).join(',')}]` : ''),
    ok: false,
  };
}
// Every `ask_server` parser kind the oracle declares must appear in a probe line, or the harness
// would silently stop covering a new command's suggestions.
function askServerKinds(nodes) {
  const kinds = new Set();
  for (const n of nodes) {
    if (n.flags && n.flags.has_custom_suggestions && n.extraNodeData && n.extraNodeData.parser) {
      kinds.add(parserName(n.extraNodeData.parser));
    }
  }
  return [...kinds].sort();
}

// ---- main -----------------------------------------------------------------
function loadBaseline(path) {
  if (!path) return new Set();
  try {
    return new Set(
      require('fs')
        .readFileSync(path, 'utf8')
        .split('\n')
        .map((l) => l.trim())
        .filter((l) => l && !l.startsWith('#'))
    );
  } catch (_) {
    return new Set();
  }
}

(async () => {
  console.log(`oracle: ${ORACLE.host}:${ORACLE.port}  ours: ${OURS.host}:${OURS.port}`);
  const oracle = await captureTree(ORACLE, 'CmdTreeOracle');
  let ours;
  try {
    ours = await captureTree(OURS, 'CmdTreeOurs');
  } catch (e) {
    oracle.bot.quit();
    console.log(`FAIL  ours: ${e.message}`);
    process.exit(1);
  }
  console.log(`nodes: ours ${ours.tree.nodes.length}  oracle ${oracle.tree.nodes.length}`);
  if (DUMP) {
    require('fs').writeFileSync(DUMP, JSON.stringify({ ours: ours.tree, oracle: oracle.tree }, null, 1));
  }

  const oursPaths = pathRecords(ours.tree.nodes);
  const oraclePaths = pathRecords(oracle.tree.nodes);
  const lines = [];
  let diffs = 0;
  const note = (line) => {
    lines.push(line);
    diffs++;
  };
  const keys = new Set([...oursPaths.keys(), ...oraclePaths.keys()]);
  for (const key of [...keys].sort()) {
    const a = oursPaths.get(key);
    const b = oraclePaths.get(key);
    if (!a) {
      note(`oracle-only ${key} [${recordLine(b.rec)}]`);
      continue;
    }
    if (!b) {
      note(`ours-only   ${key} [${recordLine(a.rec)}]`);
      continue;
    }
    for (const field of Object.keys(a.rec)) {
      if (a.rec[field] !== b.rec[field]) {
        note(`field       ${key}: ${field} ours=${a.rec[field]} oracle=${b.rec[field]}`);
      }
    }
  }
  const treeDiffs = lines.length;

  if (DO_SUGGEST) {
    const kinds = askServerKinds(oracle.tree.nodes);
    console.log(`ask_server parsers in the oracle tree: ${kinds.join(' ')}`);
    const oursKinds = new Set(askServerKinds(ours.tree.nodes));
    for (const k of kinds) {
      if (!oursKinds.has(k)) note(`ask_server    missing in ours: ${k}`);
    }
    // Coverage: every ask_server parser kind needs a probe, and each probe's declared kind is
    // checked against the node the line actually resolves to in the oracle tree (so the table
    // cannot rot into probing something else).
    const covered = new Set();
    for (const probe of PROBES) {
      covered.add(probe.kind);
      const resolved = probeKinds(oracle.tree.nodes, probe.cmd);
      if (!resolved.has(probe.kind)) {
        note(
          `probe        ${JSON.stringify(probe.cmd)} declared ${probe.kind}, resolves to ` +
            `[${[...resolved].join(',')}]`
        );
      }
    }
    for (const k of kinds) {
      if (!covered.has(k)) note(`probe        uncovered ask_server parser: ${k}`);
    }
    const [oursSug, oracleSug] = await Promise.all([
      probeSuggestions(ours.bot, PROBES),
      probeSuggestions(oracle.bot, PROBES),
    ]);
    for (const probe of PROBES) {
      const cmp = compareSuggestions(probe.cmd, oursSug.get(probe.cmd), oracleSug.get(probe.cmd));
      if (cmp.ok) {
        if (process.env.COMMAND_TREE_VERBOSE) console.log(cmp.line);
      } else {
        note(cmp.line);
      }
    }
  }

  ours.bot.quit();
  oracle.bot.quit();

  const baseline = loadBaseline(BASELINE);
  const accepted = [];
  const failed = [];
  for (const line of lines) (baseline.has(line) ? accepted : failed).push(line);
  // A baseline line that no longer differs is stale: report it so the file can shrink (it never fails the
  // run — a stale line cannot hide a regression, an unlisted difference can).
  const current = new Set(lines);
  const stale = [...baseline].filter((l) => !current.has(l));
  if (UPDATE_BASELINE && BASELINE) {
    const groups = [
      '# Accepted command tree / suggestion differences, one line per difference the gate does not fail on.',
      '# Regenerate: node tools/bots/command_tree_diff.js --update-baseline --baseline <this file>',
      '#',
      '# The groups a line can belong to:',
      '#  - WorldEdit family (/wand, /pos1, /copy, /paste, /schem, /sel, /set, /replace, /rotate, /undo, /redo,\n' +
        '#    /cut, /size, /fill?, /replacenear): server-native FAWE-lite commands vanilla has no node for.',
      '#  - server-native extras (/pregen, /pregenerate, /raid, /profiler, /tps, /debugpoi, /chat, /autoteamchat,\n' +
        '#    the /vanish family, the /invsee family, /spectate, /setidletimeout, /warden_spawn_tracker):\n' +
        '#    deliberate BeichenMC features (crates/server/src/command/{pregen,raid,profiler,invsee}_cmds.rs).',
      '#  - feature commands not ported (test, debug, perf, jfr): vanilla-only subtrees, accepted until a slice\n' +
        '#    ports them (`crates/testkit/tests/command_tree_parity.rs` lists the same group).',
      '#  - plhide-hidden roots (help, me, version): the production PL-Hide policy removes them from the wire\n' +
        '#    tree (plugins/plhide, the deployed Pl-Hide-Free/config.yml), while\n' +
        '#    dispatch still answers them; a plhide decision, not a commands one.',
      '#  - gamerule/max_minecart_speed: the rule sits behind the disabled `minecart_improvements` feature flag\n' +
        '#    (gated behind `minecart_improvements`), so vanilla omits it from `/gamerule`;\n' +
        '#    filtering the literal belongs to the world-side rule table (crates/beichen-world/src/gamerules.rs),\n' +
        '#    not to this slice — known gap, tracked here so the count cannot drift unnoticed.',
      '#  - suggest "random value 1..2 ": the oracle world already holds the `minecraft:blocks/oak_leaves`\n' +
        '#    random sequence (created by an earlier seeded run); a fresh world has none, and `suggest` never\n' +
        '#    creates one (`RandomSequences.getOrCreate` only runs on dispatch). Data, not a code difference.',
      '#  - suggest "execute positioned over ": the heightmap list differs in order and length; the vanilla\n' +
        '#    client computes that argument locally (`HeightmapTypeArgument.listSuggestions`), so a server answer\n' +
        '#    is only reached by a client that cannot. Known cosmetic gap; ours lists all six `Heightmap.Types`.',
      '#',
    ].join('\n');
    require('fs').writeFileSync(
      BASELINE,
      groups + '\n' + lines.map((l) => `${l}\n`).join('')
    );
    console.log(`wrote ${BASELINE} (${lines.length} lines)`);
  }
  const shown = failed.slice(0, Number(process.env.COMMAND_TREE_MAX || 400));
  for (const l of shown) console.log(l);
  if (failed.length > shown.length) console.log(`… ${failed.length - shown.length} more`);
  const total = treeDiffs + (DO_SUGGEST ? PROBES.length : 0);
  console.log(
    `\ncommand tree: ${oursPaths.size} paths compared; ${failed.length} unaccepted difference(s), ` +
      `${accepted.length} accepted, ${lines.length} total` +
      (stale.length ? `, ${stale.length} stale baseline line(s) — rerun with --update-baseline` : '')
  );
  console.log(`suggestion probes: ${PROBES.length}${DO_SUGGEST ? '' : ' (skipped)'}; ${total} checks`);
  process.exit(failed.length === 0 ? 0 : 1);
})().catch((e) => {
  console.log(`FAIL  ${e && e.stack ? e.stack : e}`);
  process.exit(1);
});

// The parser kinds a probe line can complete into: walk the complete tokens (every literal by name,
// every argument consuming one token), then return the parser of each argument child of every node
// the cursor can sit on. Sibling arguments are all candidates, which is what brigadier does
// (`CommandNode.getRelevantNodes`).
function probeKinds(nodes, line) {
  // The last token is the partially typed value unless the line ends with a space; the tokens before
  // it are complete and get walked (`CommandContextBuilder.findSuggestionContext`).
  const all = line.split(' ');
  const tokens = all.slice(0, -1);
  // How many tokens a positional argument consumes (`Vec3Argument`/`BlockPosArgument` read three,
  // `Vec2Argument`/`ColumnPosArgument`/`RotationArgument` two).
  const tokenCount = (parser) => {
    if (parser === 'minecraft:block_pos' || parser === 'minecraft:vec3') return 3;
    if (parser === 'minecraft:column_pos' || parser === 'minecraft:vec2' || parser === 'minecraft:rotation') return 2;
    return 1;
  };
  const candidates = new Set();
  const walk = (i, at, depth) => {
    if (depth > 24) return;
    const node = nodes[i];
    // A redirect node (`tp` -> `teleport`) contributes no token of its own; brigadier's completion
    // continues at the target (`CommandDispatcher` follows redirects while parsing).
    if (node.flags.has_redirect_node && node.redirectNode !== undefined) {
      walk(node.redirectNode, at, depth + 1);
      return;
    }
    if (at >= tokens.length) {
      for (const c of node.children) {
        const n = nodes[c];
        if (nodeType(n) === 'argument' && n.extraNodeData.parser) candidates.add(parserName(n.extraNodeData.parser));
      }
      return;
    }
    const tok = tokens[at];
    for (const c of node.children) {
      const n = nodes[c];
      const t = nodeType(n);
      if (t === 'literal') {
        if (nodeName(n) === tok) walk(c, at + 1, depth + 1);
      } else if (t === 'argument') {
        walk(c, Math.min(tokens.length, at + tokenCount(n.extraNodeData.parser)), depth + 1);
      }
    }
  };
  walk(0, 0, 0);
  return candidates;
}
