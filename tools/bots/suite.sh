#!/usr/bin/env bash
# Run the vanilla-behavior bot suite against one server and diff each result
# against a baseline directory.
# Usage: bash suite.sh <host> <port> <rcon-port> <rcon-pass> [--baseline <dir>] [--oracle host:port:rcon:pass] [--diff-port <game port>] [--only <a,b,...>]
# `--baseline` names a directory under results/ (default baseline-vanilla).
# Oracle-diff bots compare against the vanilla oracle unless `--oracle` is
# given; they are skipped when the baseline is not baseline-vanilla (Paper
# vs vanilla oracle is not a meaningful gate).
# `--only` runs just the named scenarios (script names, `-` or `_`): the gate's
# rerun repeats only what failed. An unknown name is an error (exit 2).
set -u
cd "$(dirname "$0")"
host=$1 port=$2 rport=$3 rpass=$4
shift 4 || true
baseline=baseline-vanilla
oracle_ep=""
skip_oracle=0
diff_port=""
only=""
main_bots="inventory blocks fall combat projectiles consumables fluids death portal_diff"
diff_bots="menus_diff give_diff place_diff anvil_diff crafting_diff furnace_diff containers_diff"
while [ $# -gt 0 ]; do
  case "$1" in
    --baseline)
      baseline=${2:?--baseline needs a directory name}
      shift 2
      ;;
    --oracle)
      oracle_ep=${2:?--oracle needs host:port:rcon:pass}
      shift 2
      ;;
    --skip-oracle-diff)
      skip_oracle=1
      shift
      ;;
    --diff-port)
      diff_port=${2:?--diff-port needs the server game port}
      shift 2
      ;;
    --only)
      only=${2:?--only needs a comma list of scenarios}
      only=${only//-/_}
      shift 2
      ;;
    *)
      echo "unknown suite.sh flag $1" >&2
      exit 2
      ;;
  esac
done
if [ "$baseline" != "baseline-vanilla" ] && [ -z "$oracle_ep" ]; then
  skip_oracle=1
fi
if [ -n "$only" ]; then
  for n in ${only//,/ }; do
    case " smoke_join $main_bots $diff_bots " in *" $n "*) ;; *) echo "unknown suite scenario $n" >&2; exit 2 ;; esac
  done
fi
# `want <name>`: no `--only`, or the name is in it.
want() { [ -z "$only" ] && return 0; case ",$only," in *",$1,"*) return 0 ;; esac; return 1; }
fails=0
if want smoke_join; then
  # stderr joins the pipe: a bot's own `FAIL Error: …` must not read as a scenario line (the gate parses them).
  if node smoke-join.js "$host" "$port" 2>&1 | tail -1 | grep -q PASS; then echo "PASS smoke-join"; else echo "FAIL smoke-join"; fails=$((fails+1)); fi
fi
for s in $main_bots; do
  want "$s" || continue
  # portal_diff round-trips three dimensions against a pre-loaded oracle —
  # give it the same headroom the oracle-diff bots get.
  tlimit=240; [ "$s" = "portal_diff" ] && tlimit=420
  out=$(timeout $tlimit node "$s.js" "$host" "$port" "$rport" "$rpass" 2>&1)
  scenario=${s//_/-}
  summary=$(echo "$out" | grep -E "^(PASS|FAIL) $scenario " | tail -1)
  [ -z "$summary" ] && summary="FAIL $s (no summary: $(echo "$out" | tail -1))"
  echo "$summary"
  echo "$out" | grep -E "^FAIL  " | sed 's/^/    /'
  case "$summary" in PASS*) ;; *) fails=$((fails+1));; esac
  base="results/${baseline}/$scenario.json"
  ours="results/$scenario-$host-$port.json"
  if [ -f "$base" ] && [ -f "$ours" ]; then
    node diff-results.js "$base" "$ours" | grep -E "DIFF-(PASS|FAIL)|CHECK-DIFF" | sed 's/^/    /'
  fi
done
# Oracle diff bots: each drives an oracle and this server side by side and
# prints `N/N scenarios identical` on parity. They speak the backend's own
# protocol and reach this server on its own game port (`--diff-port`, default
# <port>), not through the 26.1 Via front. The protocol follows the ACTIVE
# vanilla tree (`.vanilla/version.json`), the same rule as `xtask
# version::native_bots`: 26.2 -> the 26.2 stack in `tools/bots/node262`, 26.3 ->
# the 26.3 stack in `tools/bots/node263` (protocol 777). An explicit
# BEICHEN_BOT_PROTOCOL still wins, so the gate can pin it.
root=$(cd ../.. && pwd)
proto=${BEICHEN_BOT_PROTOCOL:-}
if [ -z "$proto" ]; then
  proto=26.2
  if [ -f "$root/.vanilla/version.json" ]; then
    id=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["id"])' "$root/.vanilla/version.json" 2>/dev/null || true)
    case "$id" in
      26.1.2|26.2) proto=26.2 ;;
      26.3) proto=26.3 ;;
      "") echo "WARN: cannot read $root/.vanilla/version.json; oracle-diff bots speak 26.2" >&2 ;;
      *) echo "WARN: no oracle-diff bot stack for vanilla $id; these bots speak 26.2" >&2 ;;
    esac
  fi
fi
diff_stack=node${proto//./}
wanted_diffs=""
for d in $diff_bots; do want "$d" && wanted_diffs="$wanted_diffs $d"; done
if [ "$skip_oracle" -eq 0 ] && [ -n "$wanted_diffs" ]; then
  oracle_args=()
  if [ -n "$oracle_ep" ]; then
    oracle_args=(--oracle "$oracle_ep")
  fi
  if [ ! -d "$diff_stack/node_modules" ]; then
    echo "FAIL oracle-diff bots: no $proto bot stack in tools/bots/$diff_stack (install: tools/bots/$diff_stack/install.sh)"
    fails=$((fails+1))
  else
    for d in $wanted_diffs; do
      out=$(BEICHEN_BOT_PROTOCOL="$proto" timeout 600 node "$d.js" --ours "$host:${diff_port:-$port}:$rport:$rpass" "${oracle_args[@]}" 2>&1)
      line=$(echo "$out" | grep -E "^[0-9]+/[0-9]+ scenarios identical" | tail -1)
      if [ -n "$line" ] && [ "${line%%/*}" = "$(echo "$line" | sed -E 's#^[0-9]+/([0-9]+).*#\1#')" ]; then
        echo "PASS $d $line"
      else
        echo "FAIL $d ${line:-$(echo "$out" | tail -1)}"; fails=$((fails+1))
        # The failing scenarios and their oracle/ours rows, so the gate log says which one diverged.
        echo "$out" | grep -E '^ *(DIFF|FAIL) |^ *(ORACLE|OURS) ' | head -20 | sed 's/^/    /'
      fi
    done
  fi
elif [ "$skip_oracle" -ne 0 ]; then
  echo "SKIP oracle-diff bots (baseline $baseline)"
fi
echo "suite failures: $fails"
exit "$fails"
