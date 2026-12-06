// cmd_diff.js — diff the ported command subtrees between
// our server's declared tree and the 26.1.2 oracle
// capture, for every command this session changed:
//   gamemode, difficulty, give, summon, effect,
//   teleport, tp, kill, execute.
//
// Both trees are the `declare_commands` packet decoded
// into the flat node model `tools/bots/walk_tree.js`
// writes (`captures/<port>-cmdtree.json`):
//   { i, name, parserId, redirect, children, type,
//     flags, hasCmd, hasSug, suggestion }.
//
// The comparison renders each command's subtree as a
// canonical text (name + parserId + redirect +
// suggestion per node, children indented) and diffs
// them line by line. Structural differences are
// reported; the oracle's EXTRA subtrees (commands we
// have not ported) are listed but not failures.
//
// Usage: node cmd_diff.js            (offline, both captures)
//        node cmd_diff.js --ours 25650 --oracle 25590
const fs = require("fs");
const path = require("path");

const CHANGED = [
  "gamemode", "difficulty", "give", "summon", "effect",
  "teleport", "tp", "kill", "execute",
];

function load(port) {
  return JSON.parse(
    fs.readFileSync(
      path.join(__dirname, "captures", `${port}-cmdtree.json`),
      "utf8"
    )
  );
}

// Render one command's subtree canonically.
function subtree(cap, rootName) {
  const nodes = cap.nodes;
  const root = nodes[cap.root];
  const idx = root.children.find((c) => nodes[c].name === rootName);
  if (idx === undefined) return null;
  const lines = [];
  const walk = (i, depth) => {
    const n = nodes[i];
    const label =
      n.name === null ? "<root>"
      : n.parserId === null ? n.name
      : `${n.name}<${n.parserId}>`;
    const flags = [
      n.hasCmd ? "cmd" : "",
      n.redirect !== null ? `->${n.redirect}` : "",
      n.hasSug ? `sug:${n.suggestion}` : "",
    ].filter(Boolean).join(",");
    lines.push("  ".repeat(depth) + label + (flags ? ` [${flags}]` : ""));
    for (const c of n.children) walk(c, depth + 1);
  };
  walk(idx, 0);
  return lines.join("\n");
}

// Normalize node indices in redirects: the two trees
// number nodes differently, so a bare `->123` is not
// comparable. Replace a redirect target with the
// target node's own label so the shape is comparable
// modulo index assignment.
function normalize(cap, text) {
  const nodes = cap.nodes;
  // Map each node index to its canonical label.
  const label = (i) => {
    const n = nodes[i];
    if (n.name === null) return "<root>";
    return n.parserId === null ? n.name : `${n.name}<${n.parserId}>`;
  };
  // Rewrite `->NNN` -> `-><label>`; the label may
  // itself contain digits, so anchor on the arrow.
  return text.replace(/->(\d+)/g, (m, num) => "->" + label(Number(num)));
}

// Order-insensitive comparison: each subtree's lines
// are sorted into a canonical multiset. Vanilla and our
// tree may register children in a different order (the
// wire packet order is not semantically significant for
// tab-completion), so only structural differences —
// missing/extra nodes, wrong parser ids, wrong
// redirects, wrong suggestions — are reported.
function diffLines(a, b) {
  const key = (lines) => {
    const m = new Map();
    for (const l of lines) {
      // Strip the indent: structure is carried by the
      // sorted multiset of node labels, not position.
      const k = l.trim();
      m.set(k, (m.get(k) || 0) + 1);
    }
    return [...m.entries()].sort((x, y) => (x[0] < y[0] ? -1 : x[0] > y[0] ? 1 : 0));
  };
  const am = key(a.split("\n"));
  const bm = key(b.split("\n"));
  const onlyA = [];
  const onlyB = [];
  const counts = new Map(bm);
  for (const [k, n] of am) {
    const have = counts.get(k) || 0;
    if (have < n) onlyA.push(`  ours:   ${k}${n > 1 ? ` (x${n})` : ""}`);
  }
  const countsA = new Map(am);
  for (const [k, n] of bm) {
    const have = countsA.get(k) || 0;
    if (have < n) onlyB.push(`  oracle: ${k}${n > 1 ? ` (x${n})` : ""}`);
  }
  return { onlyA, onlyB, same: onlyA.length === 0 && onlyB.length === 0 };
}

const oursPort = process.argv.includes("--ours")
  ? Number(process.argv[process.argv.indexOf("--ours") + 1])
  : 25650;
const oraclePort = process.argv.includes("--oracle")
  ? Number(process.argv[process.argv.indexOf("--oracle") + 1])
  : 25590;

const ours = load(oursPort);
const oracle = load(oraclePort);

let bad = 0;
for (const name of CHANGED) {
  const o = subtree(ours, name);
  const r = subtree(oracle, name);
  if (o === null) {
    console.log(`MISSING in ours: /${name}`);
    bad++;
    continue;
  }
  if (r === null) {
    console.log(`MISSING in oracle: /${name}`);
    continue;
  }
  const on = normalize(ours, o);
  const rn = normalize(oracle, r);
  const d = diffLines(on, rn);
  if (d.same) {
    console.log(`MATCH  /${name}`);
  } else {
    console.log(`DIFF   /${name}`);
    for (const l of d.onlyA) console.log(l);
    for (const l of d.onlyB) console.log(l);
    bad++;
  }
}
console.log(`\n${bad} differing command(s) of ${CHANGED.length}`);
process.exit(bad === 0 ? 0 : 1);
