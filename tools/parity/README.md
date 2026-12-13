# Parity harnesses

Differential tests against the vanilla server: a Java **oracle** runs vanilla's
own code on a headless level and a Rust **probe** runs ours on the same input,
and the two outputs must be byte-identical. Horizon's kit, adapted to this repo —
`docs/plan/v3-horizon-plan.md`, phase A2.

## Unified runner

`tools/parity/runner.py` schedules every differential workflow in this repo
under one deterministic, resource-aware plan — the `test_*_parity.py`
harnesses below, `tools/lockstep/lockstep.js` (frozen ticks), one
`tools/bots/packet_diff.js` job per scenario, `tools/save_diff.py`, and
arbitrary commands from a `--manifest` JSON file:

```bash
python3 tools/parity/runner.py list                        # discover, spawn nothing
python3 tools/parity/runner.py run --only loot --count 400 --seed 7 --rng-trace
python3 tools/parity/runner.py run --kind lockstep --ours 127.0.0.1:25760:smoke \
    --oracle 127.0.0.1:25561:oracle@25560 --only mob_fall
python3 tools/parity/runner.py run --kind packet --packet-scenarios inventory,crafting --packet-ours host:port:rcon:pass
python3 tools/parity/runner.py run --kind save --save-slot 6
python3 tools/parity/runner.py run --dry-run --only loot   # plan only: argv, seeds, permits
python3 tools/parity/runner.py report  run/parity-runner/seed-7
python3 tools/parity/runner.py minimize run/parity-runner/seed-7   # shrink + re-verify failures
python3 tools/parity/runner.py reproduce run/parity-runner/seed-7  # exact recorded commands
```

Determinism: the plan in `plan.json` (written before anything spawns) is a
pure function of the master `--seed` and options. Per-job seeds derive from
`sha256("<master>:<job id>")`; every job writes only under its own dir in
the run dir (`--build`, lockstep `--out-dir`, packet/save `--json` +
`--scratch`); packet bot names derive from the seed with `--pin` (offline
UUIDs included); lockstep `{seed}` substitution and `--ticks` override
live in `lockstep.js`. Artifact comparison normalizes only actual
volatile identities on copies (originals untouched): UUIDs, ISO
wall-clock timestamps, minted bot names (`Pd<digit>…`, `LsKeep…`,
`Bot<Upper/digit>…`), and repo/run roots in either separator spelling
(case-insensitive for drive-letter roots). Bare epoch-looking integers
and lookalike words (`Bottle`, `Bottom`, `Both`) are semantic values
and are never folded, so a real divergence in them still diverges.

Resources: a job starts only when its CPU/RAM permits fit `--cpu` /
`--ram-mib` (host-detected defaults) **and** none of its exclusive keys
(shared lockstep/packet endpoints, save slot/world) is held. Parity runs
are prewarmed once, sequentially (fixtures, every oracle class including
`DrawTrace`, the probe), so parallel harnesses cannot race the
fixture/compile stamps; `oracle_harness` also serializes cache writers
with a lock file (and publishes the compile stamp atomically), so even
direct parallel harness runs cannot interleave `javac` output. A job that
can never fit its budget fails in the report instead of deadlocking.

Sharding is exactly-once, with one mechanism per harness: a `--count`
harness is partitioned by seeded count slices (`--shards N` splits the
count, each slice with its own seed, zero-width slices dropped) and
never receives `PARITY_SHARD`; a harness declaring `PARITY_SHARDS = n`
(non-count) runs as exactly n jobs with `PARITY_SHARD=i/n`, slicing its
fixed case list (named cases included) disjointly; any other harness
runs once, whole, with a warning if `--shards` was requested. An
explicit `--count 0` is a single named-cases-only job.

Failures: each report row carries the job's first divergence (parity case
diff or `rng_trace_divergences`, lockstep divergent tick, packet
`diffs[0]`, save `entries[0]`) and a `reproduce` command. `minimize`
bisects parity `--count` (case generation is prefix-stable), truncates
lockstep to the divergent tick, and keeps packet runs at their single
scenario — every reduction is re-run and kept only if it still fails.

RNG traces: `--rng-trace` passes `--trace-rng` to shared-parser harnesses
(verified per stream in-harness by `draw_trace_harness.compare_traces`)
and sets `PARITY_RNG_TRACE` / `BEICHEN_RNG_TRACE` per job; the runner
locates either naming (`rng-*.txt`, `*-rng.trace`) and reports the draw
pinpoint. The runner's own tests are `tools/parity/test_runner.py`
(scheduler permits, exclusivity, isolation, seeds, minimization).

## Run one harness

The first harness is block updates (vanilla `BlockState.updateShape` and
`BlockBehaviour.neighborChanged`), one case per block state:

```bash
python3 tools/parity/test_block_update_parity.py --count 2000
```

That single command builds the probe (`cargo build -p parity-probe`), compiles the oracle
with the pinned `javac`, builds the fixture cache if the release changed, runs
both sides over the generated cases, diffs the outputs and prints a per-block
report:

```
26.3: …/versions/26.3/server-26.3.jar (39 libraries, protocol 777) — VanillaBlockUpdateOracle / parity-probe block_update
blocks tested: 96
…
244/300 compared cases match (56 behaviour mismatches, 0 skipped: 0 oracle errors, 0 states our tables lack)
```

Exit status is 1 when any case differs, 0 otherwise; `differences.json` under the
run directory keeps the first five mismatching cases per block. Useful switches:
`--only <name>` (one block), `--seed`, `--count`, `--show <n>` (examples per
block), `--ignore S,G` (skip side-effect line prefixes, for a states-only diff),
`--build <dir>` (work directory), `--chunk <n>` (cases per oracle/probe round).

The loot harness evaluates every vanilla loot-table group on both sides —
block drops with tools/enchantments and the explosion path, entity death loot
with looting, container `fill` placement, fishing and named tables under their
own param sets — and diffs `ItemStack.CODEC` SNBT (`ParityData.canon`) per drop:

```bash
python3 tools/parity/test_loot_parity.py --count 400 --seed 7
```

`--only block|entity|chest|fishing|table` restricts the generator to one
group; `--build <dir>` keeps oracle/probe output. Seeded RNG is identical on
both sides by construction: a nonzero table seed → `RandomSource.create` (the
legacy LCG), seed 0 → the table's `random_sequence` under `world_seed`
(`RandomSequences.get`, xoroshiro).

Two kinds of non-mismatch are reported apart from behaviour diffs, because both
would otherwise look like port bugs:

- **`error missing <state>`** (probe side): the case names a block state of the
  pinned release that this branch's `crates/data` tables do not model. On a
  branch whose data matches the pin (26.3 data + the 26.3 pin) the bucket is
  empty; on a 26.2 data tree run against the 26.3 jar it holds every new 26.3
  block, which is the track-V skew, not a defect.
- **`oracle error …`** (oracle side): vanilla itself threw on the case. Rare by
  construction (the generator only builds consistent neighbourhoods).

### Loot production call sites

`--cover` evaluates every jar table once per `--seeds` value; `--enchant` adds the fortune, looting and silk touch
sweep over every table that reads them. The routed groups (`barter`, `archaeology`, `gift`, `vault`, `spawner`) run
under their own param set, and `--only <group>` selects one. The audit below maps each production site that rolls a
loot table to the harnessed function it calls, the RNG it draws from, and its vanilla source.

| Production site | Function and RNG | Vanilla param set and source | Group |
|---|---|---|---|
| Block break, explosion drops (`gameplay/blocks.rs`, `gameplay/entities.rs`) | `mc_loot::block_drops`; the table's sequence or the level random | `Block.getDrops`, `BlockBehaviour` | block |
| Entity death, player and mob kills (`gameplay/mobs/mod.rs` death roll) | `named_table_drops` on the mob's `DeathLootTable` override, seeded by a non-zero `DeathLootTableSeed`, else `entities/<type>` | `LivingEntity.dropFromLootTable` `LivingEntity`; `Mob` | entity |
| Charged creeper (`gameplay/mobs/creeper.rs`) | `named_table_drops` on `charged_creeper/root` | `Creeper` | table |
| Mob equipment (`gameplay/mobs/equipment.rs`) | `eval_table_with_tables` with ORIGIN and THIS_ENTITY | `Mob.createEquipmentParams`, `Mob` | table |
| Container fill, chests and dispensers (`gameplay/chest_loot.rs`) | `LootTable.fill`; a non-zero seed seeds `RandomSource.create`, zero takes the stream | `BaseContainerBlockEntity`; `LootTable` | chest |
| Decorated pot (`gameplay/decorated_pot.rs`) | `eval_table_with_tables_and_enchantments`, ORIGIN at the block centre | `BaseContainerBlockEntity` | chest |
| Fishing (`gameplay/fishing.rs`) | `roll_fishing_loot`, luck = luck + owner luck | `FishingHook` | fishing |
| Piglin barter (`gameplay/mobs/piglin.rs`) | `named_table_drops`, THIS_ENTITY only, unseeded | `PiglinAi` | barter |
| Brushing (`gameplay/brushable.rs`) | `unpack_loot_table` roll, ORIGIN, luck, THIS_ENTITY = brusher, TOOL = brush | `BrushableBlockEntity` | archaeology |
| Sniffer digging (`gameplay/mobs/sniffer.rs`) | `named_table_drops`, ORIGIN = sniffer position, THIS_ENTITY = sniffer | `Sniffer`; `LivingEntity` | gift |
| Cat morning gift (`gameplay/mobs/cat.rs`) | `eval_table_with_tables`, ORIGIN = cat position, THIS_ENTITY = cat | `LivingEntity` | gift |
| Hero gift (`gameplay/raids.rs` `give_gift`) | `named_table_drops`, ORIGIN = villager feet, THIS_ENTITY = villager | `GiveGiftToHero`; `LivingEntity` | gift |
| Panda sneeze, turtle grow (`gameplay/mobs/misc.rs`, `gameplay/mobs/mod.rs` `drop_gift_loot`) | `named_table_drops`, ORIGIN = feet, THIS_ENTITY = mob | `LivingEntity` | gift |
| Vault reward and display (`gameplay/vault.rs`) | ORIGIN at the block centre, luck, THIS_ENTITY = player, TOOL = key; display pick on the level random | `VaultBlockEntity` | vault |
| Trial spawner reward (`gameplay/spawner.rs` `eject_reward`) | `EMPTY` param set, unseeded | `TrialSpawner` | spawner |
| Shearing (`gameplay/mobs/interact.rs` `shearing_drops`, `gameplay/mobs/farm.rs` `shear_mooshroom`) | `shearing_drops`: ORIGIN = the sheared mob's feet, THIS_ENTITY = the mob, TOOL = the shears; the mooshroom rolls `shearing/mooshroom` | `LivingEntity`; `MushroomCow` | table |
| Cave vines, sweet berry bush (`gameplay/blocks.rs` `roll_block_interact_loot`) | INTERACTING_ENTITY = the picker, TOOL null, ORIGIN at the block centre, `named_table_drops_keep_empty` | `CaveVines`; `SweetBerryBushBlock` | table |
| Pumpkin carve (`gameplay/blocks.rs`, shears on a pumpkin) | `roll_block_interact_loot` over `carve/pumpkin`, TOOL = the shears, INTERACTING_ENTITY = the player | `PumpkinBlock` | table |
| Honeycomb from a full hive (`gameplay/beehive.rs` `drop_honeycomb_with_tool`) | `roll_block_interact_loot` over `harvest/beehive`, TOOL = the tool, INTERACTING_ENTITY = the breaker (none from a dispenser) | `BeehiveBlock` (`dropHoneycomb`) | table |
| Hoe transform (`gameplay/items.rs` `drop_block_interact_loot`) | `roll_block_interact_loot`, TOOL = the hoe, INTERACTING_ENTITY = the player | `BlockTransformer`; `Block` | table |
| Advancement reward (`gameplay/advancements.rs`) | `named_table_drops`, THIS_ENTITY and ORIGIN = player position | `AdvancementRewards` | table |
| `/loot` (`command/loot_cmds.rs`) | the command's chest, loot and kill sources | `LootCommand` | command |

Checked: shearing (ORIGIN, TOOL; the mooshroom now rolls its table instead of a hard-coded five) and every `BLOCK_INTERACT`
caller (INTERACTING_ENTITY, TOOL null where vanilla passes `null`). Not modelled: the `BLOCK_ENTITY` param of `BLOCK_INTERACT`;
no shipped `block_interact` table reads it (checked: `carve/pumpkin`, `harvest/*`, `till/rooted_dirt`).

## Multi-tick circuits (redstone timing)

`test_redstone_timing_parity.py` runs Horizon's `redstone_diff` machines (its
hand-built circuits and random soups, same generator and seeds) tick by tick
against vanilla, and compares every block after each tick:

```bash
python3 tools/parity/test_redstone_timing_parity.py                # 40 hand-built circuits + 200 soups, 40 ticks
python3 tools/parity/test_redstone_timing_parity.py --only piston  # the circuits whose name has "piston"
python3 tools/parity/test_redstone_timing_parity.py --count 0      # hand-built circuits only
```

Each machine is one `run` case. Its fills are the starting cells; each
`setblock` of the setup and of the timed events is a `command` op (vanilla
`/setblock` in replace mode, with `updateNeighboursOnBlockSet`); each game tick is
a `full` op (`ServerLevel.tick` without entities: scheduled ticks, block events,
moving pistons), followed by a `tick` snapshot of the cells that changed. The
report gives pass/total per scenario, the kind of each mismatch's first differing
line, and the tick it follows. Exit status is 1 on any difference. Entities and
random ticks are not compared (Horizon runs with random ticks off).

Result on this branch (seed 1, 40 ticks, 200 soups): the 40 hand-built circuits
and all 200 soups match — 240 of 240 cases. Before the fixes in this branch:
116 of 240, then 192 once the note-block events landed. The last two causes:
the probe ran `Block.dropResources`'s loot hook for blocks registered
`.noLootTable()` (the piston head — `BlockBehaviour.getDrops`'s early return,
`BlockBehaviour`), and the support/collision shape of a moving
piston came from the static table instead of the block entity
(`MovingPistonBlock` → `PistonMovingBlockEntity`), so
attachments (torches, wire, repeaters, wall torches) popped off piston bases
that vanilla considers sturdy.

## Where the two sides come from

| | |
|---|---|
| Oracle | `tools/parity/java/dev/beichen/parity/VanillaBlockUpdateOracle.java` — vanilla block code over a map-backed headless `ServerLevel`. |
| Probe | `crates/parity-probe` (`parity-probe block_update <resources> <cases.jsonl> <out.txt>`) — our `beichen-world` block code over an offline `World`, through public APIs only (`blocks::update_shape`, `blocks::on_neighbor_changed`, `behavior::random_tick`, the `LevelAccess` trait). |
| Generator + driver | `tools/parity/test_block_update_parity.py`, `tools/parity/block_update_harness.py`. |
| Plumbing | `tools/parity/oracle_harness.py` (compile/run/diff), `tools/parity/pin.py` (which release), `tools/parity/parity_shim.py` (oracle result reuse), `tools/parity/parity_shard.py` (case sharding), `tools/parity/class_index.py` (jar-vs-jar class index). |
| Notices | `tools/parity/notices_check.py` — fails when a file with a `derived from horizon-rust/horizon` header has no `THIRD_PARTY_NOTICES.md` row, or a row names a file that does not exist. |

Output format, per case (the oracle's, unchanged): `case N`, the mode's own lines
(`shape <state id>`), `set x,y,z <state id>` for every position whose state
changed, `bt`/`ft` lines for the scheduled block/fluid ticks still queued, the
side-effect log (`L` level event, `S` sound, `G` game event, `E` entity spawn,
`B` block event, `D` loot table), and `rng <long>` — a `Level.random` fingerprint
that catches a differing RNG consumption order even when the resulting state
agrees.

Both sides print **the pinned release's** state ids, never ours: the probe
canonicalises every state it reads or writes through `facts.json` (the oracle's
registry dump), so `4135` means the same block state on both sides.

## How the pin is followed

`versions/<id>.toml` (`cargo xtask version fetch|activate`) is the pin. `pin.py`
resolves the release once, for the whole kit:

- `pin.target()` — `BEICHEN_PARITY_PIN` if set, else the **newest staged**
  release: the highest `versions/<id>.toml` whose `.vanilla-<id>/versions/<id>/server-<id>.jar`
  exists. So the kit follows 26.3 as soon as that tree is staged, and a pin file
  that has not merged yet only warns (`26.3 resolves from …/version.json`): the
  release's own `version.json` answers for protocol/world/java.
- classpath — the inner jar (`versions/<id>/server-<id>.jar`, which carries both
  the game classes and the vanilla data pack) plus every `libraries/**/*.jar`.
- `javac`/`java` — `$JAVA_HOME/bin` or `PATH`, warned when the major differs from
  the pin's `java_major`.
- fixtures — `.local/parity/<id>/`: `facts.json` (`ParityFacts export`: every
  block state with its id, air/fluid flags, description and codec), `block-tags.json`
  and `data/minecraft/tags/fluid/`, all extracted from the pinned jar. They are
  rebuilt when the stamp file names another release; `PARITY_CACHE` moves the
  directory.

Nothing in the kit downloads or activates a release; a missing tree
is an error naming `cargo xtask version fetch <id>`.

## Known, deliberate differences from Horizon's kit

- One probe binary for every harness (`crates/parity-probe`) instead of one
  cargo example per oracle.
- `--chunk`: a long run starts the JVM once per 1000 cases, so a 40 000-case
  sweep does not hold one giant process (and one huge `facts.json` read) alive.
- The generator's default count is 4 000, sized for this host.
- `time` in a case is ignored on both sides for these modes: only absolute-time
  triggers read it, and shape/neighbour paths compare clock deltas. `Level.randValue`
  starts at 0 on the oracle's level object (it is allocated without a
  constructor); the probe starts it at 0 too, so `getBlockRandomPos` walks the
  same LCG.
- `--events` from Horizon's driver is gone: side effects are always compared
  (use `--ignore` for a states-only diff).

## Command parse harness

Vanilla's Brigadier tree against `beichen-server`'s parser and tab completion, command by command
(Horizon's `test_command_parse_parity.py`, derived at `afa7e36`):

```bash
python3 tools/parity/test_command_parse_parity.py              # permissions 4, 2, 0
python3 tools/parity/test_command_parse_parity.py --permission 4 --limit 10
```

The oracle is `VanillaCommandParseOracle` (the pinned jar's `Commands` dispatcher); the probe is
`parity-probe command_parse`, which boots a test server (`beichen-testkit`) for the suggestion engine. The run
directory is `.local/parity/<release>/command-parse/`: `report.json` (per command and permission) and
`perm<N>/mismatches.jsonl` (every difference, classed as parse success, error text, error cursor or
suggestion list). Exit status is 1 on any difference unless `--allow-gaps`.

The score is 117269 of 119437 (permissions 4, 2, 0; 2168 differences). The oracle runs the dedicated tree
(`VanillaCommandParseOracle` defaults to `Commands.CommandSelection.DEDICATED`, the server BeichenMC is: `Commands`
registers ban, op, stop, whitelist, setidletimeout and the other dedicated-only commands only for it) and its server source
answers `getSelectedEntities()` with no entries (`SharedSuggestionProvider`). Before that correction the oracle
built the integrated tree and answered the client's crosshair UUID for every entity-argument list: 1954 rows that were
oracle artifacts, not port work, and they are no longer in the score. Remaining differences are genuine and listed by class
in the run output.

## Adds a harness

Add `tools/parity/java/dev/beichen/parity/VanillaXOracle.java` (with the
`derived from horizon-rust/horizon …` header if it derives from one) and a
`tools/parity/test_x_parity.py` that builds cases and calls
`block_update_harness.execute` (or `oracle_harness.differential` directly), plus a
subcommand in `crates/parity-probe`. `python3 tools/parity/notices_check.py`
keeps `THIRD_PARTY_NOTICES.md` in step with the headers.

## Projectile launch

`test_projectile_parity.py` compares launch with vanilla's `VanillaProjectileOracle`: the bow's draw curve and
release gate, the crossbow's charge and shot vector (JOML's quaternion), `Projectile.shootFromRotation` and
`Projectile.shoot` for the arrow and the throwables, the riptide push and the multishot fan:

```bash
python3 tools/parity/test_projectile_parity.py --count 2000 --seed 7
```

Floats compare as IEEE bits; each case draws from a `LegacyRandomSource` on its seed on both sides and ends with
that stream's next `nextDouble`. Flight per tick and pickup rules are not compared yet.
