// walk_tree.js — dump the FULL op-4 tree, stopping at the
// first parser we cannot skip, printing the surrounding nodes.
const mc = require('minecraft-protocol');
const port = Number(process.argv[2] || 25590);
const user = process.argv[3] || 'CmdTreeZ';
const client = mc.createClient({ host: '127.0.0.1', port, username: user, version: '26.1', auth: 'offline' });
client.on('error', (e) => { console.log('error:', e.message); process.exit(1); });

function rv(buf, off) {
  let v = 0, s = 0, n = 0;
  for (;;) { const b = buf[off + n]; v |= (b & 0x7f) << s; n++; if ((b & 0x80) === 0) break; s += 7; }
  return [v, n];
}

const FIXED_EMPTY = new Set([0,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,46,49,50,51,52,53,54,55,56]);

function skip(buf, off, p) {
  switch (p) {
    case 1: case 2: case 3: case 4: {
      // brigadier numeric types (float/double/int/long):
      // a flags byte, then optional min/max.
      const f = buf[off++];
      const sz = p === 2 ? 8 : (p === 4 ? 8 : 4);
      if (f & 1) off += sz;
      if (f & 2) off += sz;
      return off;
    }
    case 40: {
      // brigadier:float_range — 26.1 wire carries
      // no property bytes (minecraft-data `void`).
      return off;
    }
    case 5: return off + 1;
    case 6: return off + 1;
    case 31: return off + 1;
    case 43: return off + 4;
    case 44: case 45: case 46: case 47: case 48: { const [l, n] = rv(buf, off); return off + n + l; }
    default:
      if (FIXED_EMPTY.has(p)) return off;
      return null;
  }
}

const parentOf = (idx) => {
  for (const n of globalThis.__nodes || []) if (n.children && n.children.includes(idx)) return n.i;
  return null;
};
client.on('packet', (data, meta, raw) => {
  if (meta.name !== 'declare_commands') return;
  globalThis.__nodes = [];
  let off = 0;
  const [pid, pl] = rv(raw, off); off += pl;
  const [count, cn] = rv(raw, off); off += cn;
  const nodes = [];
  for (let i = 0; i < count; i++) {
    const startOff = off;
    const flags = raw[off++];
    const type = flags & 3;
    const hasRedirect = (flags & 8) !== 0;
    const hasCmd = (flags & 4) !== 0;
    const hasSug = (flags & 16) !== 0;
    const nChild = raw[off++];
    const children = [];
    for (let j = 0; j < nChild; j++) { const [c, n] = rv(raw, off); children.push(c); off += n; }
    let redirect = null;
    if (hasRedirect) { const [r, n] = rv(raw, off); redirect = r; off += n; }
    let name = null, parserId = null, suggestion = null;
    if (type === 1 || type === 2) {
      const [len, ln] = rv(raw, off); off += ln;
      name = raw.toString('utf8', off, off + len); off += len;
      if (type === 2) {
        const [p, pn] = rv(raw, off); parserId = p;
        if (globalThis.__prevParser !== undefined && p > 56) {
          console.log('PARSER OVERFLOW at node', i, JSON.stringify(name), 'prev parser', globalThis.__prevParser, 'read', p);
          process.exit(0);
        }
        globalThis.__prevParser = p;
        off += pn;
        const next = skip(raw, off, parserId);
        if (next === null) {
          console.log('STOP at node', i, JSON.stringify(name), 'parser', parserId);
          console.log('previous nodes:', nodes.slice(-6).map(n => `${n.i}:${n.name}(p${n.parserId})`).join(' '));
          process.exit(0);
        }
        off = next;
      }
      if (hasSug) { const [sl, sn] = rv(raw, off); suggestion = raw.toString('utf8', off + sn, off + sn + sl); off += sn + sl; }
    }
    if (name !== null && !/^[a-zA-Z0-9_.:\/\-*=<>!]+$/.test(name)) {
      console.log('BAD NAME at', i, JSON.stringify(name), 'parser', parserId);
      console.log('context:', nodes.slice(-4).map(n => `${n.i}:${n.name}(p${n.parserId})`).join(' '));
      process.exit(0);
    }
    if (i >= 1176 && i <= 1185) { const par = parentOf(i); console.log('node', i, 'parent', par, 'off', off, JSON.stringify(name), 'parser', parserId, 'children', JSON.stringify(children)); }
    globalThis.__nodes.push({ i, name, parserId, redirect, children, type, flags, hasCmd, hasSug, suggestion });
    nodes.push({ i, name, parserId, redirect, children, type, flags, hasCmd, hasSug, suggestion });
  }
  const [root] = rv(raw, off);
  const fs = require('fs');
  const dir = require('path').join(__dirname, 'captures');
  fs.mkdirSync(dir, { recursive: true });
  const file = require('path').join(dir, `${port}-cmdtree.json`);
  fs.writeFileSync(file, JSON.stringify({ port, count, root, nodes }, null, 1));
  console.log('wrote', file, 'nodes:', count);
  const ids = new Map();
  for (const n of nodes) if (n.parserId !== null) ids.set(n.parserId, (ids.get(n.parserId) || 0) + 1);
  console.log('parser ids:', [...ids.entries()].sort((a, b) => a[0] - b[0]).map(([k, v]) => `${k}(x${v})`).join(' '));
  process.exit(0);
});
setTimeout(() => { console.log('timeout'); process.exit(1); }, 12000);
