# Lockstep

Frozen-tick differential runs: both servers are
frozen, stepped one game tick at a time (`tick step 1` + `time query
gametime` confirmation), and the tagged entity's fields are compared
after every tick. The first divergence stops the scenario and is written
to the result JSON. See the header of `lockstep.js` for why the freeze,
the gametime observable, and the keep-alive client exist.

```bash
LOCKSTEP_ORACLE=127.0.0.1:25561:oracle@25560 \
  node tools/lockstep/lockstep.js --ours 127.0.0.1:25760:smoke mob_fall
node tools/lockstep/lockstep.js --selftest   # offline logic checks, no servers
```

Scenarios are `scenarios/<name>.json` (`{setup[], tag, ticks, fields[]}`,
known gaps under `known_gaps/`). Runner-facing options:

| Flag | Effect |
|---|---|
| `--seed N` | Substituted into setup commands as `{seed}`/`{SEED}` (a scenario's own numeric `seed` is the fallback), recorded in the result JSON and its `reproduce` line. |
| `--ticks N` | Run exactly N ticks instead of the scenario's count — the minimizer's knob (truncate to the first divergent tick). |
| `--out-dir DIR` | Result JSONs go here instead of `run/lockstep/` (per-job isolation under the unified runner). |
| `--scenario-dir DIR` | Read scenarios from DIR (same `known_gaps/` fallback). |

The shared oracle is serialized under one lock for the whole run
(`flock` where available, an atomic mkdir lock elsewhere — Windows has no
`flock`); the re-exec'd child carries `LOCKSTEP_LOCKED=1`.

Under `tools/parity/runner.py` this is one job per scenario:
`run --kind lockstep --ours <ep> --oracle <ep>`, with a derived `--seed`,
an isolated `--out-dir`, and endpoint-exclusive scheduling.
