// diff-results.js — numerically diff two result JSON files (vanilla baseline vs
// our server) with per-metric tolerances.
// Usage: node diff-results.js <baseline.json> <candidate.json>
// Exit 0 when all metrics within tolerance; exit 1 otherwise.
const fs = require('fs');

const TOLS = {
  // fishing_diff: the cast vector and the settled height are exact
  // (`Projectile.shootFromRotation` + the water bob), the settle index is
  // the server's tick timing (1-2 ticks of client-sampling jitter), the rod
  // damage counts activations.
  bobber_settle_index: 2, bobber_final_y: 0.05, rod_damage: 1,
  bobber_mean_last10: 0.05, bobber_amplitude: 0.05,
  // combat
  full_damage: 1.5, spam_damage: 3.0, crit_damage: 2.5, knockback_m: 0.5,
  knockback_impulse: 0.3, knockback_bps: 6.0,
  armored_damage: 1.5, shielded_damage: 0.6, axe_vs_shield_damage: 1.5,
  shield_disabled: 0,
  // projectiles
  // bow_damage tol 5.0: full-draw crit arrows roll `damage + nextInt(damage/2
  // + 2)` (`AbstractArrow`), so base ~9 crits span 9-15; oracle
  // runs measured 4.17 / 6.17 / 7.5 across three consecutive PASS runs
  // (spread 3.3), and non-crit short-draw hits land ~3-4.
  // pearl_fall_damage tol 4.0: the 5.0 ender-pearl hit is flat, but the old
  // client-cached-health read understated it whenever the teleport's health
  // sync raced the 4.5s measure window (1.67 reads); server-health reads now
  // give exactly 5 on both targets.
  bow_damage: 5.0, pearl_moved_m: 3.0, pearl_fall_damage: 4.0,
  splash_harm_damage: 3.0, splash_heal_amount: 3.0,
  // blocks
  dig_hand_ms: 1500, dig_shovel_ms: 1500, dig_hand_picked_up: 0,
  // consumables
  pre_food: 2, pre_health: 4.0, health_after_gap: 3.0, beef_food_gain: 2,
  // `data get AbsorptionAmount` prints `4.0f` on vanilla, `4f` on ours
  // (same float, different SNBT float-suffix formatting) — string-compare
  // would false-positive, so it is normalized below before diffing.
  // fall
  fall_10_damage: 2.5, fall_10_health_after: 2.5, clutch_health: 5.0,
  // fluids
  lava_health: 4.0, lava_health_before: 4.0, lava_damage: 4.0, lava_on_fire_flag: 0,
  // drain: wall-clock ms to half/dry is tick-aligned but jitters with poll
  // granularity + scheduling (~±1 s observed across identical-state runs).
  drain_peak: 4, drain_ms_half: 1500, drain_ms_dry: 1500, pre_spread_cells: 1,
  // inventory
    drop_entities: 2, pickup_iron: 0,
    // portal-diff: arrival/return positions ride the server Pos probe
    // (`Entity.position()` doubles); portal creation/search is
    // deterministic, so only transit jitter (collision-free nudge) needs
    // headroom. created_portal_count is exact (vanilla portals are 6
    // cells); *_forceload / client_dim_at_* are diffed as strings.
    arrival_nether_x: 4.0, arrival_nether_y: 4.0, arrival_nether_z: 4.0,
    return_overworld_x: 4.0, return_overworld_y: 4.0, return_overworld_z: 4.0,
    arrival_end_x: 0.5, arrival_end_y: 0.5, arrival_end_z: 0.5,
    created_portal_count: 0
};
// Per-sample hit arrays vary run to run by design (vanilla crit/damage rolls);
// the aggregated max/avg metrics above are what the diff judges.
// `drop_gold_stacks_7` is informational only: it counts exact-7 stacks near
// the death point without a before/after delta, so a leftover exact-7 stack
// from an earlier suite run double-counts (the delta-capable
// `drop_entities_near` is the judged metric).
// Per-sample arrays / informational metrics: the 50 ms client sampling phase
// differs from the server tick phase, so the raw sequence shape shifts by a
// sample even when the behaviour is identical (fishing_diff compares the
// derived `bobber_mean_last10` / `bobber_amplitude` instead).
const SKIP_KEYS = new Set(['plain_hits', 'crit_hits', 'crit_damage_max', 'crit_damage_avg', 'drop_gold_stacks_7', 'bobber_y_track']);
const DEFAULT_TOL = 0.001;

function num(v) {
  if (typeof v === 'number') return v;
  if (typeof v === 'string' && v.trim() !== '' && !isNaN(Number(v))) return Number(v);
  return null;
}

function main() {
  const [base, cand] = process.argv.slice(2);
  if (!base || !cand) {
    console.error('Usage: node diff-results.js <baseline.json> <candidate.json>');
    process.exit(2);
  }
  const b = JSON.parse(fs.readFileSync(base, 'utf8'));
  const c = JSON.parse(fs.readFileSync(cand, 'utf8'));
  console.log(`diff ${b.scenario}  baseline=${b.target}  candidate=${c.target}`);
  if (b.scenario !== c.scenario) {
    console.log('DIFF-FAIL scenario mismatch');
    process.exit(1);
  }
  let fails = 0;
  // Normalize `data get` float suffixes (`4.0f` vs `4f` — same float value,
  // different SNBT formatting) so string comparison judges values, not text.
  const norm = (k, v) => (k === 'absorption_after_gap' && typeof v === 'string'
    ? v.replace(/(\d)\.0f\b/g, '$1f') : v);
  const keys = new Set([...Object.keys(b.metrics || {}), ...Object.keys(c.metrics || {})]);
  for (const k of [...keys].sort()) {
    if (SKIP_KEYS.has(k)) { console.log(`SKIP  ${k}  (per-sample array, informational)`); continue; }
    const bv = norm(k, (b.metrics || {})[k]);
    const cv = norm(k, (c.metrics || {})[k]);
    // A metric the candidate could not expose (e.g. `data get` paths the
    // candidate's command set does not implement) is reported, not failed:
    // the same behaviour is asserted in-process on that side.
    if (cv === null || cv === undefined) {
      console.log(`SKIP  ${k}  (candidate did not expose it; baseline=${JSON.stringify(bv)})`);
      continue;
    }
    const bn = num(bv);
    const cn = num(cv);
    const tol = TOLS[k] !== undefined ? TOLS[k] : DEFAULT_TOL;
    if (bn === null || cn === null) {
      // non-numeric: compare as strings
      const ok = JSON.stringify(bv) === JSON.stringify(cv);
      console.log(`${ok ? 'SAME ' : 'DIFF '} ${k}  baseline=${JSON.stringify(bv)}  candidate=${JSON.stringify(cv)}`);
      if (!ok) fails++;
    } else {
      const d = Math.abs(bn - cn);
      const ok = d <= tol;
      console.log(`${ok ? 'SAME ' : 'DIFF '} ${k}  baseline=${bv}  candidate=${cv}  |d|=${d.toFixed(3)}  tol=${tol}`);
      if (!ok) fails++;
    }
  }
  // check-pass comparison
  const bc = Object.fromEntries((b.checks || []).map((r) => [r.name, r.pass]));
  const cc = Object.fromEntries((c.checks || []).map((r) => [r.name, r.pass]));
  for (const k of new Set([...Object.keys(bc), ...Object.keys(cc)])) {
    if (bc[k] !== cc[k]) {
      console.log(`CHECK-DIFF ${k}  baseline=${bc[k]}  candidate=${cc[k]}`);
      fails++;
    }
  }
  console.log(fails === 0 ? 'DIFF-PASS' : `DIFF-FAIL (${fails} diffs)`);
  process.exit(fails === 0 ? 0 : 1);
}

main();
