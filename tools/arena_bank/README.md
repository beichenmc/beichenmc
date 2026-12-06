# Arena bank

A **bank** is a set of pregenerated Meetups arenas ("cells") inside one Anvil
world. Cell `i` sits at column `i % 24`, row `i / 24` of a 200-block grid; its
*play area* is the 96-block square around the cell center and its *generation
rectangle* covers `center ± 208` blocks — the play radius plus the deployed
7-chunk view margin (`96 + 7*16 = 208`). The meetups mode reads
`arena_bank.json` from the world dir and cycles exactly the cells it lists
(`VenueGrid.adopt_bank_json`, `crates/meetups/src/grid.rs`).

There are two generators, both writing the same manifest schema:

| Tool | Runs | Use |
|---|---|---|
| `arena_bank.py` | the pinned vanilla server (26.2, `.vanilla/version.json`; RCON `forceload add` + world export) | **the vanilla oracle**: reference chunks for `cargo xtask worldgen-diff` |
| `beichen-pregen` | the Rust server's live worldgen driver (`crates/worldgen/src/chunkgen/`) | **the arena source** for the meetups profile — no Java server involved |

## `arena_bank.py` (vanilla oracle)

```
python tools/arena_bank/arena_bank.py generate --seed 20260930 --cells 12 \
    --out run/worlds/uhcmundo12 [--datapack <dir>] [--rect cx0 cz0 cx1 cz1]
python tools/arena_bank/arena_bank.py verify --world run/worlds/uhcmundo12
```

It boots a throwaway vanilla server on port 25592/25593, kills the
post-generation mutators (`random_tick_speed 0`, `advance_weather false`,
`fire_spread_radius_around_player 0`), force-loads each cell's generation
rectangle in pieces of at most 256 chunks (`ForceloadCommand.MAX_CHUNK_LIMIT`),
waits for every chunk to reach `Status minecraft:full`, stops the server and
copies the world out. Adjacent cells overlap (a 27-chunk rect on a 12.5-chunk
pitch), so each cell only force-loads its *new* columns; a chunk is generated
once, by the first cell that covers it.

The exported world therefore contains the generation rectangles plus a
13-chunk ring at `minecraft:structure_starts` (the forceload ticket
propagation — chunks saved at the lowest generated status, `ChunkLevel.byStatus`
level 44). Only rectangle chunks are counted by the manifest.

## `beichen-pregen` (the arena source)

```
cargo run --release -p beichen-world --bin beichen-pregen -- \
    --seed 20260930 --cells 12 --out run/worlds/pregen12-20260930 [--threads N]
```

Lives in `crates/beichen-world/src/bin/beichen-pregen.rs` — the crate is the
only one that already depends on both the generation engine (`mc-worldgen`'s
live `chunkgen` driver, wrapped by the `ChunkGenerator` pool the server
spawns) and the Anvil region writer (`mc-world`'s `ChunkStore`/`RegionFile`),
and it owns the platform half of generation (`chunkgen::proto_to_chunk`, the
function the live server installs on every generated chunk).

Per cell it requests the generation rectangle through the live pool, in the
order a vanilla `forceload add` reaches `FEATURES` (mirrors
`xtask/src/worldgen_diff.rs::reference_rect_order` — `forceload` accepts at
most 256 chunks per command and walks each `x` outer / `z` inner), converts
each delivered chunk with `proto_to_chunk` (packed sections, the four FINAL
heightmaps, block entities, sky-light sources), settles sky and block light
over the fresh chunks and their neighbours, and persists:

* `<out>/dimensions/minecraft/overworld/region/r.X.Z.mca` — chunks at
  `Status minecraft:full`, with heightmaps, sky/block light and `isLightOn`;
* `<out>/dimensions/minecraft/overworld/entities/` — structure entities, only
  when a chunk carries any;
* `<out>/level.dat` — the seed (`WorldGenSettings.seed` + `RandomSeed`);
* `<out>/arena_bank.json` — the manifest (same schema as `arena_bank.py`);
* `<out>/worldgen_ref.json` — the cell rects, for
  `cargo xtask worldgen-diff --build-mask`.

Differences from the vanilla export, by design:

* no 13-chunk `structure_starts` ring — the rectangles already cover exactly
  the play areas' view range, and generating a partial ring would triple the
  disk footprint for chunks no player can see;
* a cell's outside border initially lacks light from chunks not yet present.
  Later cells reload the needed context on both axes (including at row
  wraps), then re-light and save only the fresh chunks and their one-chunk
  neighbourhood. Only the outside of the finished bank lacks neighbours;
* `--datapack <dir>` is accepted and wires the datapack registry overlay
  (plan W11 — Terralith/Incendium/Nullscape packs): each pack directory (or a
  directory of packs, e.g. `run/datapacks`) is loaded through
  `mc_data::registry_set::RegistrySet` + `WorldgenData`, overriding
  `worldgen/{biome,noise_settings,density_function,noise,feature,
  placed_feature,dimension,…}` and the synced biome/dimension_type
  registries. A pack document the vanilla codecs reject is skipped and
  reported (`FeatureRegistry::skipped()`, one WARN per document in the
  server log) instead of failing the load — a deliberate divergence from
  vanilla, which refuses to start on invalid datapack entries;
  an unresolvable biome reference in a dimension/parameter-list document is
  still a hard error. (Measured on the parked 26.1.2 oracle, 2026-10-07: the
  pinned terrain packs are built for MC 26.2, so Terralith and Incendium were
  refused (26.2-only content) and Nullscape loaded with 4 documents skipped.)

Cells overlap and are generated once, first-cell-wins, exactly like
`arena_bank.py`. The generator cache evicts entries and decoration claims
only outside the remaining cells' two-axis footprint, including the halo
needed by ordered decoration and structure dependencies.

## Loading a bank

```
cargo xtask serve 9 --profile survival --fresh --release \
    --world pregen12-20260930
```

`--world` takes a name under `run/worlds/` (the slot stages a private copy).
`beichen-pregen` generates region banks matching the `arena_bank.json` manifest
schema.

Banks written before the block-entity merge fix in `crates/worldgen/src/structure/template.rs`
replaced each structure block entity's compound with the template's data, dropping its `id`
and position. The loader skips those entries with a per-chunk `mc_world::nbt_conv` warning, so
the arena still loads, but their loot and contents are gone; regenerate the bank with
`beichen-pregen` to restore them. A bank is clean when every `block_entities` compound has `id`,
`x`, `y` and `z`.

## Diffing against the vanilla bank

```
cargo xtask worldgen-diff --ref run/worlds/uhcmundo12 --seed 20260930 \
    --stage full --rect -13 -13 13 13 [--rect ...]   # one --rect per cell
```

Per-stage references (stages `noise`/`surface`/`carvers`/`features`, probe
rect `98 98 102 102`) can be generated against a reference oracle into
`run/worldgen-ref/<stage>-<seed>`.

`worldgen-diff` regenerates the rects with mc-worldgen and compares block
states, biome palettes, the four heightmaps and block entities against the
reference chunks. A residual is expected while the feature/structure ports
(W7/W8) are still in flight; the `--stable-mask` machinery exists because
vanilla's own cross-chunk decoration order is not run-to-run deterministic.

Measured against `run/worlds/uhcmundo12` on 2026-10-07:

| check | result |
|---|---|
| `--stage full --rect -13 -13 13 13` (harness regenerates, cell 0) | 1,275,443 / 71,663,616 blocks differ (1.78%), 726 / 729 chunks touched, 88,939 heightmap cells, 0 biome mismatches, 0 decoration errors |
| `--stage full --rect 124 -13 150 13` (cell 11) | 549,807 / 71,663,616 blocks differ (0.77%), 715 / 729 chunks touched, 5,313 heightmap cells, 0 biome mismatches |
| `--stage ref-delta --ref pregen12-20260930 --ref-before uhcmundo12 --rect -13 -13 150 13` (bank vs bank, whole bank) | 725,307 / 435,290,112 blocks differ (0.17%), 3,917 / 4,428 chunks touched, 92,138 heightmap cells |

The residual varies by cell (cell 0 sits on dripstone-heavy terrain); biome
palettes match everywhere. Reports: `run/worldgen-diff/full-20260930.json`
(absolute paths in the file), `ref-delta-20260930.json`.

Dominant mismatch kinds: dripstone placement (`stone/deepslate ↔
dripstone_block`, both directions) and oak-leaf `distance=` relaxation (the
persisted vanilla chunks are the fixed point of the leaf scheduled-tick
relaxation, `LeavesBlock.updateDistance` — the same gap the harness's
`relax_leaf_distances` compensates for).

## Acceptance

```
cargo xtask serve 9 --profile meetups --world pregen12-20260930 --fresh --release
node tools/bots/meetups_e2e.js 127.0.0.1 25690 25790 smoke
```

→ `PASS meetups 22/22`, `TPS from last 1m, 5s, 1s: 20.0 (0.4 MSPT)`, spread
min XZ 43.1, pedestals and round-2 reset all green (run on slot 7 before slots 7, 8, 10
and 11 became gate-only on 2026-10-25: `tools/bots/results/meetups-127.0.0.1-25670.json`). The server logs
`arena bank: 12 pregenerated cell(s) from arena_bank.json` and the arena water
fill replaces 45,163 blocks across the 196 play columns, exactly like the
vanilla bank.

## Measured (2026-10-07)

12 cells, seed 20260930, 4428 distinct generation chunks each (adjacent cells
overlap; a chunk is generated once):

| | vanilla `arena_bank.py` (`run/worlds/uhcmundo12`) | `beichen-pregen` (`run/worlds/pregen12-20260930`) |
|---|---|---|
| chunks/s (total wall) | 16.4 (270.1 s) | 8.8 (504.4 s) |
| chunks/s (generation only) | 17.5 (252.3 s) | 9.3 (478.8 s) |
| boot / finalize | 12.0 s / 5.7 s (server stop + export copy) | 0.0 s / 24.7 s (read-back verify) |
| first-cell warm-up | — | 131.5 s (cell 0), ~25-43 s per later cell |

`beichen-pregen` runs on all cores (`--threads` overrides). The gap to the
vanilla oracle is per-chunk CPU in the *port*, not the bank tool: the live
driver's status tally for the run is 4,871 s `features` + 499 s `surface` +
407 s `noise` + 91 s `biomes` + 62 s `structure_starts` + 26 s `carvers`
(5,956 s across 12 threads, 4,814 decoration passes = the 4,428 rect chunks +
their 1-chunk ring — no duplicated work). Shrinking `features` is the W7/W8
feature-port item on the Phase-8 speed gate; the bank itself matches the
vanilla schema and passes the meetups e2e (below).

Vanilla reference numbers are from `run/worlds/uhcmundo12/arena_bank.json`
(that bank also carries a 13-chunk `structure_starts` ring this tool
deliberately skips).
