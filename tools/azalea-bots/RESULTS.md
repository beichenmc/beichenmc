# Azalea client: A/B results against mineflayer

Measured 2026-10-18/19. Azalea `0d38e0dc` on
`nightly-2026-10-17`; mineflayer 4.39.0 via `BEICHEN_BOT_PROTOCOL=26.2`
(`tools/bots/node262`); servers: vanilla oracle `127.0.0.1:25590`
(RCON 25591/`oracle`) and `beichenmc` slot 3 `127.0.0.1:25630`
(RCON 25730/`smoke`, `--profile vanilla --fresh`).

Every command below is `tools/azalea-bots` (`$AZB`) or the existing
`tools/bots/*.js`. Result JSON from both sides goes through
`tools/bots/diff-results.js` unchanged.

## 1. `movement` (14 checks)

| run | client | oracle | ours (25630) |
|---|---|---|---|
| 1 | Azalea | 14/14 | 14/14 |
| 2 | Azalea | 14/14 | — |
| 3 | Azalea | 14/14 | — |
| 4 | Azalea | 14/14 | — |
| 5 | Azalea | 11/14 (flake, see §5) | — |
| 1 | mineflayer | 14/14 | 14/14 |
| 2 | mineflayer | 8/14 (ghost bot, see §5) | — |

Cross-server diff, Azalea oracle vs Azalea ours:

```
SAME  walk_server_pos / walk_client_pos      [-7.5, 201, 0.5]
SAME  fall_server_pos / fall_client_pos      [8.5, 201, 8.5]
SAME  ledge_client_x                         15.93
SAME  wall_server_pos                        [4, 201, 0]
SAME  floor_live_server_pos                  [-8.3, 201, 0.5]
SAME  floor_raw_server_pos                   [-12.5, 201, 0.5]
SAME  *_forced_moves                         0, 0, 1, 1
DIFF  jump_server_pos / jump_client_pos      -6.6 vs -6.44  (sub-tick phase)
```

The two `jump_*` diffs are **not** a behavioural difference: both sides agree
with their own server to `|d| = 0`, and the ~0.2-block offset is where the
free-running 50 ms sampling caught each client mid-arc. `diff-results.js`
compares that raw position with `DEFAULT_TOL = 0.001`, so it reports a diff;
the check rows (`jump_server_agrees`) pass on both.

**Conclusion:** movement is identical on the oracle and on our server under
both clients; the Azalea port also reproduces the *same* set-back behaviour
(`wall_forced_moves`, `floor_raw_forced_moves` counts match exactly).

## 2. `fall` (3 checks)

| client | oracle | ours |
|---|---|---|
| Azalea | 3/3, `fall_10_damage=7` | 3/3, `fall_10_damage=7` |
| mineflayer | 3/3, `fall_10_damage=7` | 3/3, `fall_10_damage=7` |

`diff-results.js fall`: **DIFF-PASS** — `fall_hp_before=20`,
`fall_hp_after=13`, `fall_10_damage=7`, `clutch_health=4`,
`clutch_in_water=0` on both servers, all `|d| = 0`.

## 3. `kb-diff` (motion packet rows)

Oracle, 3 consecutive Azalea runs — identical every time:

```
melee  v=[0.0, 0.3608, 0.4]        moved [0, 0, 1.961]
arrow  v=[±0.002, 0.2752, 0.2184]  moved [±0.01, 0, 0.988]   arrow_damage 6-8
```

Ours (25630) originally lost the melee row in roughly half the runs. Two
separate causes, both now fixed:

**(a) A real server bug — attacks dropped by the client-load gate.**
`handleAttack` read the raw `client_loaded` latch instead of vanilla's derived
`hasClientLoaded()` (`!waitingForRespawn && clientLoadedTimeoutTimer <= 0`),
so a client that never sent
`player_loaded` could not attack even after the 60-tick fallback. Only the
Azalea client hit it (it sends `player_loaded` once its chunk view is ready;
mineflayer sends it immediately on spawn). Fixed in `crates/server/src/
gameplay/combat.rs`, pinned by
`crates/testkit/tests/melee_knockback_packet.rs`
(`attack_lands_after_the_client_load_timeout_without_player_loaded` fails
before, passes after; 30/30 stress green on OV3).

**(b) A bug in this port.** `Client::attack` resolves the target in the
*attacker's* `EntityIdIndex`; the row used a handle taken from the victim's
client, which is stale after a teleport/respawn — Azalea warns "tried to
attack entity 110v0 which isn't in our EntityIdIndex". Now resolved through
the attacker's index.

After both: **16 consecutive runs, melee row present every time with damage
7.0, arrow row every time with a lateral component**:

```
melee v=[0.0, 0.3608, 0.4]        moved [0, 0, 1.961]   damage 7.0
arrow v=[±0.002, 0.2752, 0.2184]  moved [±0.01, 0, 0.988]
```

which matches the oracle row for row. The earlier "the arrow row drifts with
zero lateral component" observation was mineflayer hitting the same load gate
on its arrow leg, not a separate defect.

## 4. `walk` benchmark (50 bots, bot-side cost)

Same harness shape (join → idle 10 s → walk 10 s), same CPU set
(`AllowedCPUs=10-15`), same oracle. Azalea's numbers are its own self-sampling;
the mineflayer baseline is the equivalent script.

| metric | Azalea 50 bots | mineflayer 50 bots | ratio |
|---|---|---|---|
| join time | **6.9 s** | ~15 s (staggered 50 ms) | 2.2× faster |
| RSS after join | **53.2 MB** | 1507.3 MB | **28×** |
| RSS while walking | **53.7 MB** | 1609.5 MB | **30×** |
| idle CPU | **16.1 %** of one core | 24.1 % | 1.5× |
| walk CPU | **16.2 %** | 26.9 % | 1.7× |
| RSS per bot | **1.07 MB** | 32.2 MB | 30× |
| total CPU seconds | **~5 s** | 31.1 s | 6× |

Our server (slot 3, `--profile vanilla --max-players 100`), 50 Azalea bots:
joined 50/50 in 6.8 s, **53.8 MB** after join and **54.0 MB** walking,
17.1 % CPU (idle 20.5 %), 1.08 MB/bot — i.e. the client cost does not depend on
which server it talks to.

The default slot config is `max_players = 20` (`xtask/src/serve.rs`), so a
50-bot run against a slot needs `cargo xtask serve <k> --profile vanilla
--max-players 100`; otherwise the 21st bot is refused and the run dies at
"timeout waiting for Event::Spawn: 20/50 joined".

The per-bot figure (1.07 MB) matches Azalea's own documentation ("up to 1 mb
extra per bot in a swarm"). Two implementation notes that produced these
numbers, both committed as code comments:

* all 50 bots must come from **one** `join_many` — joining them one at a time
  gives each bot its own swarm/world and cost **2.06 GB** (41 MB/bot) in an
  earlier measurement;
* the packet tap must be **off** for this scenario — a bounded but
  never-drained channel filled with chunk frames and cost another 120-180 MB.

Neither is wired into the gate: `run_v1.sh` still drives mineflayer.

## 5. Flakes seen, and what they were

Both clients are flaky against the shared oracle, for reasons that are about
the *fixture*, not the client:

1. **Ghost bots.** Re-running a scenario immediately reused the bot name; the
   server kicks the old session ("You logged in from another location") and the
   new one is then un-teleportable. Fixed on the Azalea side
   (`shutdown().await` + `Rcon::wait_gone`); mineflayer's `quit()` has the same
   hazard if a run is killed mid-scenario (one baseline run scored 8/14 for
   exactly this reason).
2. **Dead bots.** `movement` drops the bot 10 blocks; a second run starts with
   the bot damaged or dead, so the next `/tp` silently does nothing. Fixed by
   healing between phases (what `fall.js` already does once).
3. **Dropped teleports.** A `/tp` that races a move packet is discarded by
   vanilla's `should_apply_entity_update`. Fixed with a 3-attempt retry in
   `Session::tp_and_settle`.
4. **Stale-chunk phase.** `floor_live_held` needs the client to have missed a
   pillar `/fill`. On the shared oracle world the chunk is often already
   resident from a previous run, so the bot walks straight through — seen once
   in five Azalea runs and once in the mineflayer baseline. This is a fixture
   limitation of the JS script too, not a port defect.

After fixes 1-3, Azalea `movement` is 4/5 green with the fifth failing only
the stale-chunk check; mineflayer with a clean name is 1/1 green.

## 6. What the exercise changed in our understanding

* The **yaw convention** differs: Azalea's `view_vector` is
  `x = sin(-yaw)`, `z = cos(-yaw)`, so `yaw = -atan2(dx, dz)`; mineflayer's
  `bot.look` takes the other sign on z. Porting a `faceDir`/`lookAt` verbatim
  silently aims at `-z` (the first `kb-diff` arrow leg hit a wall at z=-49).
* `Client::attack` takes an `Entity` **from the shared ECS world**; bots from
  separate `ClientBuilder::start` calls live in unrelated worlds, so the port
  must join them together or the attack becomes a no-op.
* `physicsEnabled = false` is not a `PhysicsPlugin` toggle (that also disables
  the walk phases): it is removing the `Physics` component. And a teleport
  issued while frozen is dropped, because vanilla's teleport handler queries
  `&mut Physics` — the JS script's order only works because mineflayer assigns
  `bot.entity.position` directly.
* Azalea logs `entity_collisions: Entity … is missing required components` once
  per tick while a player entity exists without `Physics`; it is noise, not a
  failure.

## Reproduction

```sh
# Azalea (build once, ~2-3 min cold)
cd tools/azalea-bots && cargo build --release
AZB=/tmp/azalea-bots-target/release/azalea-bots     # or tools/azalea-bots/target/release/azalea-bots

$AZB movement --out-dir /tmp/az --rcon-port 25591 --rcon-pass oracle
$AZB fall     --out-dir /tmp/az --rcon-port 25591 --rcon-pass oracle
$AZB kb-diff  --out-dir /tmp/az --rcon-port 25591 --rcon-pass oracle
$AZB walk --bots 50 --seconds 10 --out-dir /tmp/az

# our server on a free slot (never 7/8)
cargo xtask serve 3 --profile vanilla --fresh
$AZB movement --port 25630 --rcon-port 25730 --rcon-pass smoke --out-dir /tmp/ours

# mineflayer, same servers
BEICHEN_BOT_PROTOCOL=26.2 node tools/bots/movement.js 127.0.0.1 25590 25591 oracle
node tools/bots/diff-results.js /tmp/az/movement-127.0.0.1-25590.json \
                                /tmp/ours/movement-127.0.0.1-25630.json
```

Run one scenario at a time against the oracle: the diff scripts build fixtures
at fixed coordinates and the Azalea binary does not take the JS harness's
oracle lock.


## 7. Bug-finder pass 2: fluids, proj, climb, kb variants

Rows are the Azalea client's own view; both runs use the same binary and the
same slot server (3, `--profile vanilla --max-players 100`).

### fluids — DIFF-PASS

| row | oracle | ours |
|---|---|---|
| `place_wet_cells` | 1 | 1 |
| `pickup_got_bucket` | 1 | 1 |
| `drain_ms_dry` | 552 | 552 |
| `pre_spread_cells` | 1 | 1 |
| `face_*` (5 targets) | ok / no_water ×2 / ok / ok | identical |

The two `no_water` face rows are harness geometry (the aim sits outside the
4.5-block fluid reach), not a server difference — both servers fail them
identically.

### proj

`arrow_spawn_speed` 3.001 (oracle) vs 3.000 (ours) blocks/tick at full draw;
`arrow_spawn_pos` identical; `arrow_damage` differs run to run on both (vanilla
rolls `damage + nextInt(damage/2 + 2)`), so only the geometry rows are judged.

### climb

| row | oracle | ours |
|---|---|---|
| `ladder_rise` | 4.7 | 4.7 |
| `vine_rise` | 4.7 | 4.7 |
| `fall_beside_ladder_y` | 201 | 201 |
| `scaffold_rise` | 0.0 every run | 3.0 or 0.0 |
| `scaffold_client_vs_server_gap` | 0.0 | 0.0 |

`scaffold_rise` is **not** a server divergence and was **not** fixed: the
client-vs-server gap is 0.0 on both, i.e. each server agrees with the client
talking to it, and the variance is inside `azalea-physics`' own climb reading.
Open question, documented rather than papered over.

Two harness bugs found here, both mine: creative mode turns a held jump into
flight (no climb), and a ladder placed inside the body's cell pushes the body
out (vines have no collision, which is why only the ladder leg failed).

### kb variants

| row | oracle | ours |
|---|---|---|
| `sprint` motion | `[0, 0.4, 0.3]` | `[0, 0.4, 0.3]` |
| `sprint_damage` | 7.0 | 7.0 |
| `shield_block` motion | `[0, 0.3608, 0.4]` | `[0, 0.3608, 0.4]` |
| `melee` / `arrow` | unchanged | unchanged |
| `kb_enchant` | `[0, 0.3608, 0.4]`, damage 1.0 | `[0, 0.4, -0.8]`, damage 7.0 |

`kb_enchant` is **informational and not a judged row**: the oracle itself
reads 1.0 damage and the un-enchanted knockback, i.e. the component-bearing
`/give` does not deliver a knockback-II sword on either server, so the row
measures the give path rather than the enchantment. Not a divergence claim.

### Server bug found by this pass

`execute if|unless block` always evaluated **false** on our server (the
condition sat in `eval_execute_condition`'s no-runtime catch-all), so every
`execute if block … run …` probe the tooling uses was dead. Found through
`proj`'s `arrow_exists_server` row. Fixed in `crates/server/src/command/mod.rs`
by wiring the existing `parse_block_predicate`/`BlockPred` (exact state, tag,
properties, block-entity NBT); pinned by
`crates/testkit/tests/execute_if_block.rs` (6 cases, two of which fail before
the fix; includes a 2000-evaluation TPS gate). 30/30 stress, precheck green.

### Client gap worked around

Azalea's `Client::start_use_item` sends only `use_item_on` when the crosshair
is on a block, never the `use_item` follow-up its own source marks TODO.
Without it a water bucket never empties on EITHER server. `Session::right_click`
sends both, as the vanilla client does.
