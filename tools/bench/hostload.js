#!/usr/bin/env node
// hostload.js — host-load evidence for bench results (Linux only), plus the `--quiet-check` gate.
//
// Library (bench.js): snapshot() before and after a window, describe(a, b, benchCpus) -> per-set busy %.
// CLI (run_v1.sh --quiet-check): samples /proc/stat for --sample seconds (default 5), prints one JSON
// object and exits 1 when the host is not quiet.
//
//   node hostload.js [--sample S] [--bench-cpus 10-15] [--max-other-busy PCT] [--max-load1 N]
//
// "other" = every CPU outside the bench set: builds, the gate, staging, cron. It cannot steal bench CPU
// (cpuset), but it shares the L3, memory bandwidth and the power/thermal budget, so a scored run needs it
// near idle. Without a bench set (unpartitioned run) "other" is empty and the whole host is judged by
// `all_busy_pct`. Busy = non-idle, non-iowait jiffies. The sample runs before our own servers boot, so it
// sees only foreign work. Thresholds: --max-other-busy default 10 (% of the other CPUs' capacity);
// --max-load1 off by default (loadavg lags 60 s and includes our previous run's tail; it is recorded only).
'use strict';
const fs = require('fs');

function parseList(s) {
  const out = new Set();
  for (const part of String(s || '').split(',').map((x) => x.trim()).filter(Boolean)) {
    const [lo, hi] = part.includes('-') ? part.split('-').map(Number) : [Number(part), Number(part)];
    for (let c = lo; c <= hi; c++) out.add(c);
  }
  return out;
}

// Per-CPU {busy, total} jiffies from /proc/stat.
function readStat() {
  const cpus = new Map();
  for (const line of fs.readFileSync('/proc/stat', 'utf8').split('\n')) {
    const m = /^cpu(\d+)\s+(.*)$/.exec(line);
    if (!m) continue;
    const f = m[2].split(/\s+/).map(Number);
    const total = f.slice(0, 8).reduce((a, b) => a + b, 0); // user nice system idle iowait irq softirq steal
    const idle = f[3] + f[4];
    cpus.set(+m[1], { busy: total - idle, total });
  }
  return cpus;
}

function snapshot() { return { t: Date.now(), stat: readStat() }; }

function busyPct(a, b, cpus) {
  let busy = 0, total = 0;
  for (const c of cpus) {
    const x = a.stat.get(c), y = b.stat.get(c);
    if (!x || !y) continue;
    busy += y.busy - x.busy;
    total += y.total - x.total;
  }
  return total > 0 ? +(100 * busy / total).toFixed(2) : null;
}

function loadavg() {
  const f = fs.readFileSync('/proc/loadavg', 'utf8').split(/\s+/);
  return { load1: +f[0], load5: +f[1], load15: +f[2], running: f[3] };
}

// /proc/pressure/cpu "some" averages (null where PSI is off).
function psiCpu() {
  try {
    const m = /^some avg10=([\d.]+) avg60=([\d.]+) avg300=([\d.]+)/m.exec(fs.readFileSync('/proc/pressure/cpu', 'utf8'));
    return m ? { avg10: +m[1], avg60: +m[2], avg300: +m[3] } : null;
  } catch { return null; }
}

function allowedCpus() {
  try {
    const m = /^Cpus_allowed_list:\s*(.*)$/m.exec(fs.readFileSync('/proc/self/status', 'utf8'));
    return m ? m[1].trim() : null;
  } catch { return null; }
}

// The bench set of this process tree: the cpuset.sh scope when active, else null.
function benchCpusFromEnv() {
  return process.env.BEICHEN_CPUSET_ACTIVE === 'bench' && process.env.BEICHEN_CPUSET_CPUS ? process.env.BEICHEN_CPUSET_CPUS : null;
}

// Busy % between two snapshots: whole host, the bench set, and every CPU outside it.
function describe(a, b, benchCpusList) {
  const all = [...a.stat.keys()];
  const bench = parseList(benchCpusList);
  const other = all.filter((c) => !bench.has(c));
  return {
    window_s: +((b.t - a.t) / 1000).toFixed(1),
    bench_cpus: benchCpusList || null,
    all_busy_pct: busyPct(a, b, all),
    bench_busy_pct: bench.size ? busyPct(a, b, [...bench]) : null,
    other_busy_pct: other.length && bench.size ? busyPct(a, b, other) : null,
  };
}

async function main() {
  const args = {};
  const argv = process.argv.slice(2);
  for (let i = 0; i < argv.length; i += 2) args[argv[i].replace(/^--/, '')] = argv[i + 1];
  const sampleS = +(args.sample ?? 5);
  const benchCpus = args['bench-cpus'] ?? benchCpusFromEnv();
  const maxOther = +(args['max-other-busy'] ?? 10);
  const maxLoad1 = args['max-load1'] === undefined ? null : +args['max-load1'];
  const a = snapshot();
  await new Promise((r) => setTimeout(r, sampleS * 1000));
  const b = snapshot();
  const d = describe(a, b, benchCpus);
  const load = loadavg();
  const reasons = [];
  const judged = d.other_busy_pct ?? d.all_busy_pct;
  if (judged !== null && judged > maxOther) reasons.push(`${d.other_busy_pct !== null ? 'other' : 'all'} CPUs ${judged}% busy > ${maxOther}%`);
  if (maxLoad1 !== null && load.load1 > maxLoad1) reasons.push(`loadavg1 ${load.load1} > ${maxLoad1}`);
  const out = { ...d, ...load, psi_cpu_some: psiCpu(), allowed_cpus: allowedCpus(), max_other_busy_pct: maxOther, max_load1: maxLoad1, quiet: reasons.length === 0, reasons };
  console.log(JSON.stringify(out));
  process.exit(out.quiet ? 0 : 1);
}

module.exports = { snapshot, describe, loadavg, psiCpu, allowedCpus, benchCpusFromEnv, parseList };
if (require.main === module) main();
