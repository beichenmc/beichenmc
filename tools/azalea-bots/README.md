# `tools/azalea-bots` — Azalea client for the physics/wire-sensitive diffs

A Rust bot client built on [Azalea](https://github.com/azalea-rs/azalea), used
for the `tools/bots` scenarios whose value depends on **real vanilla client
physics** or on **exact wire bytes**. Everything else (menus, inventory,
crafting, containers, trading, vehicles, orchestration) stays on mineflayer —
see `docs/plan/notes/azalea-feasibility.md` for why that split was chosen.

The two stacks are not alternatives to each other: they are two clients for the
same oracle, and `tools/bots/diff-results.js` compares their result files with
no code changes.

## Why this is not a workspace member

Azalea needs **nightly** Rust (`min_specialization`, `generic_const_exprs`,
`type_changing_struct_update`, `error_generic_member_access`, `trait_alias`).
The server workspace is stable-pinned and contains no unstable features; adding
Azalea to `members` would force nightly, Bevy 0.19 and 17 crates into every
`cargo check` and every gate.

So:

* the root `Cargo.toml` has `exclude = ["tools/azalea-bots"]`,
* this directory has its own `rust-toolchain.toml` (a **dated** nightly) and its
  own `Cargo.lock`,
* `cargo check` / `cargo test` / the gates in the main workspace are unaffected.

`cargo` run *inside this directory* picks the pinned nightly automatically, so
there is nothing to remember.

## Build

```sh
cd tools/azalea-bots
cargo build --release
```

## Run

Every subcommand takes the shared target flags and writes
`tools/bots/results/azalea/<scenario>-<host>-<port>.json`, the same shape
`tools/bots/lib/harness.js` writes:

```sh
BIN=target/release/azalea-bots
$BIN movement --host 127.0.0.1 --port 25590 --rcon-port 25591 --rcon-pass oracle
$BIN fall
$BIN kb-diff
$BIN walk --bots 50 --seconds 10
AUTHME_PASSWORD=<pw> $BIN playtest --host 127.0.0.1 --port 25565 --bots 2
```

Then diff against a mineflayer run, unchanged:

```sh
node tools/bots/diff-results.js \
  tools/bots/results/azalea/movement-127.0.0.1-25590.json \
  tools/bots/results/movement-127.0.0.1-25590.json
```

A 50-bot `walk` against a slot server needs that slot started with
`--max-players 100`: the generated config defaults to 20
(`xtask/src/serve.rs`), and the run fails at "20/50 joined" otherwise.

`--out-dir` overrides where the JSON lands (useful for the oracle-vs-ours
comparison, where the two runs must not overwrite each other):

```sh
$BIN movement --port 25590 --out-dir /tmp/az --rcon-port 25591 --rcon-pass oracle
$BIN movement --port 25670 --out-dir /tmp/ours --rcon-port 25770 --rcon-pass smoke
node tools/bots/diff-results.js /tmp/az/movement-127.0.0.1-25590.json \
                               /tmp/ours/movement-127.0.0.1-25670.json
```

### Scenarios

| subcommand | ports from | notes |
|---|---|---|
| `movement` | `tools/bots/movement.js` | needs the oracle lock if you run it on 25591 (the JS harness takes it; this binary does not) |
| `fall` | `tools/bots/fall.js` | `--clutch false` skips the water-bucket phase |
| `kb-diff` | `tools/bots/kb_diff.js` | prints LpVec3 rows the JS side hand-decodes |
| `walk` | `tools/bench/bench.js` `scenarioWalk` | bot-side RSS/CPU, not server-side |
| `playtest` | — | parks N bots on a real server for a human playtest (AuthMe `/register`+`/login`, chat echo to stdout, auto-respawn/reconnect); never exits, no result JSON |

A/B numbers and the divergences the port exposed are in
[`RESULTS.md`](RESULTS.md); read it before trusting a diff row.

### The decode gate

Azalea does not return packet decode failures. `read_packets` in `azalea-client`
logs `Error reading packet <name> (id <n>): ...` at ERROR and drops the packet,
so a run can PASS against a server whose packets this client cannot read.
`src/decode_gate.rs` installs a tracing layer through `LogPlugin::custom_layer`
on the joined swarms (`playtest` keeps Azalea's default log plugin; it never
finishes, so it has no gate) and records those ERROR events. A system ordered
after `read_packets` attributes them to bots. The layer sees no entity, so each
record names every bot whose connection is alive in that frame: exact for a
one-bot run, a candidate list for a multi-bot one. `Result::finish` drains the
records into `decodeErrors` and fails `client_decode_errors` on any of them.
Stream-level failures (socket I/O, connection closed or reset) are excluded:
they are disconnects, which Azalea reports as `Event::Disconnect`.

### Concurrency with the JS suite

The vanilla oracle is one shared world and the diff scripts build fixtures at
fixed coordinates. The JS harness serialises them with a lock file under
`run/worlds/.oracle-locks/`; this binary does not take that lock, so **do not
run an `azalea-bots` scenario against 25590 while a JS diff is running**.
`fall`, `movement` and `kb-diff` all write the same cells.

## Toolchain / Azalea rev bump

Azalea is pinned to rev `8041a14706fbdb2b8c481d2e8960d7411e850796`, the tip of
the `26.3` branch (2026-09-25). Its README says `Currently supported Minecraft
version: 26.3`, `PROTOCOL_VERSION` is **777**, and `MC_VERSION` in `src/main.rs`
is `"26.3"`. The branch is on bevy 0.19, so `bevy_app`, `bevy_ecs` and `bevy_log`
are pinned to 0.19 in `Cargo.toml` as well. The previous pin was `0d38e0dc`
(upstream `main`, 26.2 / protocol 776).

**Status (2026-11-09):** this crate was moved to the 26.3 rev by reading that
revision's source, not by building it. The first `cargo build --release` and an
oracle run of every subcommand are the outstanding checks.

The nightly and the Azalea rev move **together**; a lone bump of either is how
this crate breaks. Procedure:

1. Pick the Azalea commit that targets the new Minecraft version
   (`azalea-protocol/src/packets/mod.rs` → `PROTOCOL_VERSION`). Check the
   README's "_Currently supported Minecraft version_" line.
2. Update **all** `rev = "…"` strings in `Cargo.toml` (eight `git` dependencies,
   same rev — they must agree or cargo builds two copies of the protocol), and
   the `bevy_*` versions to the bevy line that commit's workspace uses.
3. Bump `channel` in `rust-toolchain.toml` only if that commit needs a newer
   nightly. The 26.3 tree uses `error_generic_member_access`,
   `generic_const_exprs`, `min_specialization`, `trait_alias` and
   `type_changing_struct_update`; the pinned nightly takes all of them.
4. `cargo build --release` (this regenerates `Cargo.lock` for the new rev), then
   run **every** subcommand against the oracle and confirm the checks still pass.
5. Update `MC_VERSION` in `src/main.rs` and the version mentions in comments.
6. `cargo update -p <crate>` is *not* needed: the `rev` pins the whole graph.

If a bump is only a nightly fix, pin the older Azalea rev to a newer nightly
rather than the reverse — Azalea's API churn is the larger risk.

### Why a `rev` and not a branch or a version

The crates.io release is still `0.16.0+mc26.1` (protocol **775**). The `26.3`
branch moves, and upstream calls Azalea unstable ("breaking changes in the
future"), so the pin is the full commit hash of the branch tip, never the branch
name: a moving branch would break the suite at random.

## Why the workspace precheck stays green

The crate is `exclude`d, so `cargo xtask precheck` (fmt/clippy/test on the
stable tree) never sees it. It has no shared code with the server: the only
contract is the JSON file shape, which `diff-results.js` already understands.
If the crate ever needs to be checked in CI, run its own
`cargo fmt --check && cargo clippy && cargo test` from this directory (the
pinned nightly is picked up automatically).

## Known gaps (carried over from the 26.2 rev, 2026-10-16; not re-verified at 26.3)

These are upstream defects, not ours. They are why the physics scenarios were
ported and the menu ones were not:

* `set_player_inventory` is an empty handler (upstream #356) — `/item replace`
  never reaches the client's inventory. `/give` **does** work (it arrives as
  `container_set_slot`), which is what the diff scripts mostly use. Verified in
  the spike: `/item replace … hotbar.0` left the hand empty; `/give` synced.
* Menu click simulation is incomplete: stub `may_place`/`may_pickup` (#366),
  missing `onTake` (#366), QuickMove merge (#365), QuickCraft (#364),
  pickup-all (#363), swap dupe (#369), partial-remove dupe (#370), malformed
  `PlaceRecipe` (#393).
* `merchant_offers`, `set_passengers`, `update_recipes`, `take_item_entity`,
  `block_entity_data` and ~60 other clientbound handlers are `{}` — no villager
  trades, no riding, no recipe knowledge.
* Mining timing is reported broken (#309, #311) — do not port `blocks.js`.
* Physics gaps: `update_swimming()` is a TODO (no sprint-swimming), no entity
  pushing, no world border, no slow-falling, no passenger camera. Elytra and
  ladders are implemented.
* `Client::exit` panics on drop ("clients cannot exist without an Account");
  `Session::shutdown` disconnects and leaks the handle instead.

## Layout

```
src/main.rs        CLI (clap), target flags, LocalSet runtime
src/result.rs      the harness JSON contract (checks/metrics/finish)
src/decode_gate.rs the decode gate: tracing layer, per-bot attribution, drain into finish
src/rcon.rs        Source RCON client + setupPlatform
src/session.rs     one client: join, walk, raw move packet, packet tap, forcedMove count
src/scenarios/     one module per ported JS scenario
```

`Session::freeze_physics()` / `unfreeze_physics()` are the
`bot.physicsEnabled = false/true` equivalent that `movement.js` needs to drive
raw position claims: they take the `Physics` component off the local entity, so
physics systems stop integrating it. Two traps, both learned the hard way:

* freezing at join time (disabling `PhysicsPlugin`) also kills the walking
  phases — freeze per phase, not per run;
* a teleport issued **while frozen is dropped**, because vanilla's
  `ClientboundPlayerPosition` handler queries `&mut Physics`. Teleport first,
  settle, then freeze. The JS script only gets away with the other order
  because mineflayer assigns `bot.entity.position` directly.

All bots of one scenario must come from a single `Session::join_many`: a swarm
shares one ECS world, and `Client::attack(Entity)` only resolves within it.
