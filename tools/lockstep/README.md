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

## Bot-only SMP lab

Run from the repository root with Python 3.11+, Java 25 and Node 24.
Set `SMP_SERVER` to the BeichenMC executable, `BEICHEN_DATA_DIR` to the
extracted 26.4 data, and `SMP_EULA_FILE` to an **already accepted** `eula.txt`.
The lab checks `.vanilla-26.4/server-26.4.jar` against the release pin.
For Java differentials, set `BEICHEN_TEST_WORLD` to the prepared Vanilla
`oracle-copy` directory. The testkit stages disposable copies of it.
It creates temporary worlds on loopback with fresh RCON credentials. Leave
`LOCKSTEP_ORACLE` unset. Do not pass live endpoints to these scenarios:
they edit blocks, kill entities and change game rules.

```bash
python3 tools/smp/lab.py restart --cross --bots 6 --out-dir run/ownership
python3 tools/smp/lab.py restart --export --bots 6 --out-dir run/export
python3 tools/smp/lab.py report --out-dir run/bug-lab
python3 tools/save_diff.py --smp-gate --ticks 1000
python3 tools/parity/runner.py run --kind lockstep --only smp_ --jobs-max 2 --run-dir run/smp
python3 tools/parity/runner.py minimize run/smp
python3 tools/smp/lab.py soak --bots 10 --seconds 300 --out-dir run/soak
```

Omitting `--seconds` requests five days. A short run is not an endurance
result. `restart --cross` tracks hotbar, ender chest and barrel stacks through
Vanilla → BeichenMC → BeichenMC → Vanilla. `--export` starts with a fresh
BeichenMC world instead. Use neither switch for a same-engine restart
(add `--vanilla` for the control).

Compound scenarios use `fields: []`. Each `actions` entry runs its `commands`
before the numbered tick (`@relog` reconnects the client). Each `checks`
entry runs its `command` **after** the numbered tick. The reference reply must
match `expect` before it is compared to BeichenMC. A failed reference is a
fixture error, not evidence of a gameplay difference. Unobserved intervals
are stepped in batches, verifying the game clock on each server.

PRs check schedules and runner logic without assets. For the live gate, the
operator must enable `SMP_LAB_ENABLED=true` and dispatch CI on `main` on a
private Linux runner labelled `smp-lab`. Set `SMP_VANILLA_HOME` to the local
unpacked bundle directory and provide `BEICHEN_DATA_DIR` and `SMP_EULA_FILE`
in the runner environment. No world data is published.
