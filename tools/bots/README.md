# Behavior bot suite (`tools/bots`)

Black-box gameplay checks for `beichenmc`, written against the **vanilla
oracle** so the same scripts can later run against our server and be diffed
numerically.

- Client: mineflayer 4.39, version `26.1` (protocol 775) by default; `BEICHEN_BOT_PROTOCOL=26.2` selects the
  native 26.2 stack, `BEICHEN_BOT_PROTOCOL=26.3` the native 26.3 one, and `BEICHEN_BOT_PROTOCOL=1.21.11` a 1.21.11 client
  on the 26.3 stack (see "Native stacks" below).
- Oracle game: `127.0.0.1:25590`; oracle RCON: `127.0.0.1:25591`, password
  `oracle` (Source RCON protocol). Do NOT stop/restart the oracle.
- **Oracle address:** every diff bot resolves its oracle through
  `H.oracleEndpoint()` — `BEICHEN_ORACLE=host:port:rconPort[:rconPass]` wins,
  else `127.0.0.1:25590:25591:oracle`. The gate exports it for the oracle it
  owns. **Workers must not use the shared oracle**: start a dedicated one with
  `tools/oracle-dedicated.sh start --port 25560`, then
  `export BEICHEN_ORACLE=127.0.0.1:25560:25561:oracle`
  (`docs/plan/worker-contract.md` rule 16). The per-port lock below only
  serialises runs on the SAME oracle; it does not isolate fixtures.
- Every scenario builds a flat stone platform (`fill` bedrock y=199, stone
  y=200, clear air above, x/z in [-15,15]) and teleports its bots there, so
  results don't depend on world terrain. Bot names are unique per scenario
  (`BotBlocksA`, `BotInvA`, `BotCbtA/BotCbtV`, `BotPrjA/BotPrjV`, `BotEatA`,
  `BotFallA`, `BotFluidA`).

## Layout

- `lib/harness.js` — arg parsing, Source-RCON client, bot spawner with
  timeout, `useHeldItem` (26.1 `use_item` packet: buckets, pearls, splash
  potions), `waitFor`, check collector, JSON result writer, platform setup,
  authoritative `serverHealth` via RCON `data get`.
- `blocks.js` — dig dirt by hand (drop + pickup), place cobblestone
  (`blockAt`), shovel-vs-hand timing.
- `inventory.js` — `/give` counts, `moveSlotItem`, `clickWindow` pickup/place,
  armor equip, `tossStack` drop entity + walk-over pickup.
- `combat.js` — full-cooldown diamond-sword hit, 5-hit spam, crit (tp-hop
  +0.5, strike mid-fall; vanilla `canCriticalAttack`: `fallDistance > 0`,
  airborne, no sprint, cooldown full), knockback impulse (victim's own
  `entity_velocity`, blocks/tick), full-diamond-armor reduction, shield block,
  axe shield-disable.
- `plugins_e2e.js` — WASM plugins end-to-end (plugin commands in the
  `declare_commands` packet, cmhelp `/reglas` page, chatfilter banned-word
  cancel + `/mutechat` toggle, badloop trap isolation with TPS≈20). Needs a
  `wasm-plugins` build (see ARCHITECTURE.md) and a backend config
  WITHOUT proxy forwarding — e.g. `run/t9/server.noforward.toml`.
- `proxy_e2e.js` — Velocity modern-forwarding end-to-end (26.1 + 1.21.11
  bots through the slot-9 modern front, mutual visibility + cross-version
  chat, forwarded uuid/IP in the backend log, direct backend connect rejected).
  Old-client book and recipe: over RCON a 1.21.11 bot is given a written book
  whose pages must arrive as text and open on use (`open_book`), and
  `recipe give` must decode `recipe_book_add`; a native 26.3 bot runs the same
  steps through the same front, and both results print as `COMPARE` lines.
  Run: `cargo xtask serve 9 --profile vanilla --fresh --front-modern`, then
  `node tools/bots/proxy_e2e.js 127.0.0.1 25697 run/t9/server.log 127.0.0.1 25690`
  (the RCON defaults are game port + 100 and `smoke`; pass `25790 smoke` to
  set them explicitly).
- `projectiles.js` — bow full-draw hit at 10 blocks, ender-pearl teleport
  distance + fall damage, splash harming / splash healing.
- `consumables.js` — golden apple (Absorption + Regeneration effects,
  `AbsorptionAmount` 4.0, regen heal), cooked beef hunger restore (hunger
  drained via high-amplifier hunger effect + sprint-jumping).
- `fall.js` — 10-block fall damage (regen off; vanilla `fallHeight - 3 = 7`),
  water-bucket clutch attempt (informational).
- `fluids.js` — water place via `use_item` raycast, pickup with empty bucket
  at adjacent range (asserts the water bucket is obtained AND the aimed cell
  reads air after the fluid settles; an immediate post-use read races fluid
  reflow + block-update propagation and conflates aim with reflow timing),
  lava damage + on-fire flag.
- `death.js` — death/respawn, keep_inventory true/false, fatal fall. Drop
  visibility is asserted client-side only (tracked item entities near the
  death point): no RCON `/execute ... if entity @e[...]` cross-check — our
  RCON covers the command set the suite needs (`fill`/`setblock`/`tp`/`give`/
  `clear`/`kill`/`gamemode`/`effect`/`damage`/`gamerule`/`time`/`weather`/
  `difficulty`/`data get` ...) but not the `/execute` multi-branch +
  entity-selector evaluator, and the death scenario must not depend on that
  unrelated feature.
- `diff-results.js` — numeric diff of two result JSONs with per-metric
  tolerances; exit 0 = within tolerance.
- `results/<scenario>-<host>-<port>.json` — latest run output.
- `results/baseline-vanilla/*.json` — validated oracle baselines.

## Running

```sh
cd tools/bots
node blocks.js      [host] [port] [rconPort] [rconPass]   # defaults: 127.0.0.1 25590 25591 oracle
node inventory.js   [host] [port] [rconPort] [rconPass]
node combat.js      [host] [port] [rconPort] [rconPass]
node projectiles.js [host] [port] [rconPort] [rconPass]
node consumables.js [host] [port] [rconPort] [rconPass]
node fall.js        [host] [port] [rconPort] [rconPass] [clutch0|1]
node fluids.js      [host] [port] [rconPort] [rconPass]
node bucket_client_diff.js [host] [port] [rconPort] [rconPass]   # BEICHEN_BOT_PROTOCOL=26.2; the client's block_place + use_item pair per bucket click (prints server truth as JSON)
```

Each script prints `PASS`/`FAIL` per check with measured values, writes its
JSON result file, and exits 0 only if every check passed. Global timeouts guard
every run (3–5 min depending on scenario).

## Strict decode gate and exit codes

node-minecraft-protocol drops a packet it cannot parse without raising an error, so a wire bug looks like a quiet bot.
Every bot a driver connects goes through `H.createBot` (or `spawnBot`), which attaches the decode guard before the first
packet arrives. `H.createBot({version})` picks the native stack of that version, so one run can hold 26.1, 26.3 and
1.21.11 bots side by side. A clientbound decode error prints `DECODE-ERROR bot=… packet=…` and fails the run:

- drivers that end in `H.finish()` (`proxy_e2e.js`, the diff bots) add a `client_decode_errors` FAIL row;
- `generation_soak.js` and `playtest_checklist.js` exit with
  `H.decodeExitCode(code)`: the `FAIL  client_decode_errors` line and exit 1;
- `proxy-smoke.js` fails with a `client_decode_errors` message;
- `idle_bots.js` runs until stopped, so it stops at the first decode error with the same line and exit 1, and prints an
  `IDLE-SUMMARY` line (kicks, reconnects) on SIGINT/SIGTERM.

A kick after spawn is logged with its full reason and counted: `kicks=` in the playtest output, the
`GENERATION-SOAK-SUMMARY` of `generation_soak.js`, and the `kicks` metric of `proxy_e2e.js`.

`generation_soak.js` also enforces the memory bar: RSS growth from the first minute to the last sample must stay under
50 MB (`MEMORY_BAR_MB`). A `FAIL` prints `GENERATION-SOAK FAIL` and exits 1. Without `--pid` there is no RSS to compare,
and the bar is not evaluated.

`BEICHEN_OLD_CLIENT_PROTOCOL` (default `1.21.11`) names the old client the proxy drivers use (`H.OLD_CLIENT_VERSION`).

## Native stacks: 26.2 and 26.3 (`BEICHEN_BOT_PROTOCOL`)

`lib/harness.js` picks the client library tree from `BEICHEN_BOT_PROTOCOL`; the bots themselves are
version-agnostic.

| value | stack | protocol | needs a front? |
|---|---|---|---|
| unset (default) | `tools/bots/node_modules` (mineflayer 4.39, minecraft-data 3.117.0) | 26.1 / 775 | yes, against a 26.2 or 26.3 backend |
| `26.3` | `tools/bots/node263` | 26.3 / 777 | no |
| `1.21.11` | `tools/bots/node263` (the 26.3 tree; its minecraft-protocol lists 1.21.11) | 1.21.11 / 774 | yes: a Velocity + ViaBackwards front in front of a 26.x backend |

Install: `bash tools/bots/node263/install.sh` (pass an optional target directory for a shared
copy). The install runs `npm ci`, and replays local `tools/bots/node263/patches/` with
`patch-package --error-on-fail` when that gitignored directory is present locally (patches are
generated locally rather than committed because `minecraft-data` patches embed Mojang-derived
data tables).

### 26.3: what upstream has, and what we patch (checked 2026-10-30)

Nothing released speaks 26.3 yet: `minecraft-data` 3.119.0 (latest) still stops at 26.1, and
`minecraft-protocol` 1.68.0 / `mineflayer` 4.39.0 / `prismarine-chunk` 1.41.0 /
`prismarine-physics` 1.11.1 are the newest on npm. Every 26.3 fix is an **open PR**, so the stack is
patch-package over the 26.2-era releases, exactly like `node262`:

| library | upstream | what our patch adds |
|---|---|---|
| minecraft-data 3.117.0 | [#1300](https://github.com/PrismarineJS/minecraft-data/pull/1300) (26.3 data), [#1301](https://github.com/PrismarineJS/minecraft-data/pull/1301) (protocol + data fixes), issue [#1299](https://github.com/PrismarineJS/minecraft-data/issues/1299) | `data/pc/26.3/` (version 777, `protocol.json`, blocks, items, entities, foods, recipes, collision shapes), the `dataPaths.json`/`data.js` entries, and the `clientTickEndPacket` / `playerActionHasChangeDestroyDirection` feature flags. 26.2 stays from #1298 (already in `node262`). |
| minecraft-protocol 1.68.0 | [#1532](https://github.com/PrismarineJS/node-minecraft-protocol/pull/1532) (`26.3` version list), [#1538](https://github.com/PrismarineJS/node-minecraft-protocol/pull/1538) (`entityDelta`) | 26.3 in `supportedVersions`, and the `entityDelta` native type plus its compiler registrations for the stepped `rel_entity_move` / `entity_move_look` encoding. Without it those packets throw, and `minecraft-protocol` silently DROPS packets it cannot parse. |
| mineflayer 4.39.0 | [#4124](https://github.com/PrismarineJS/mineflayer/pull/4124) (26.3), [#4128](https://github.com/PrismarineJS/mineflayer/pull/4128) + [#4201](https://github.com/PrismarineJS/mineflayer/pull/4201) (`tick_end`), [#4125](https://github.com/PrismarineJS/mineflayer/pull/4125) + [#4130](https://github.com/PrismarineJS/mineflayer/pull/4130) (teleport confirm), [#4144](https://github.com/PrismarineJS/mineflayer/pull/4144) (stepped moves), [#4146](https://github.com/PrismarineJS/mineflayer/pull/4146) (player-action ids) | 26.3 in `testedVersions`; a `tick_end` at the end of every physics tick AND between any two position-bearing packets; the resolved position/rotation echoed in `teleport_confirm`; stepped entity-move and stepped `sync_entity_position` application; the 26.3 `block_dig` status ids (`start 0`, `abort 2`, `finish 3`, release-use-item 6). |
| prismarine-chunk 1.41.0 | [#334](https://github.com/PrismarineJS/prismarine-chunk/pull/334) | the 26.2/26.3 chunk maps to the 1.18 implementation, and the four light-section masks are read/written as byte arrays (26.3 switched the BIT_SET codec from longs to bytes), otherwise `loadParsedLight` throws on every chunk. |
| prismarine-physics 1.11.1 | [#145](https://github.com/PrismarineJS/prismarine-physics/pull/145) | 26.3 in `proportionalLiquidGravity`. |

Two of these are not cosmetic: without `tick_end` a vanilla 26.3 server kicks the bot ~1.5 s after
spawn (`multiplayer.disconnect.invalid_player_movement`, `ServerGamePacketListenerImpl.handleMovePlayer`
-> `handleClientTickEnd`), and without the `teleport_confirm` echo the first forced teleport kicks it
the same way. Both were observed here before the patches and are gone after.

```sh
# 26.3 vanilla oracle on 25570/25571 (its own world copy under run/oracle-dedicated/25570)
tools/oracle-dedicated.sh start --port 25570 --version 26.3
export BEICHEN_ORACLE=127.0.0.1:25570:25571:oracle

# a bot on the 26.3 stack, straight at the oracle
cd tools/bots && BEICHEN_BOT_PROTOCOL=26.3 node smoke-join.js 127.0.0.1 25570

# ... and through the 26.3 decode tap (25580 -> the oracle), which must report 0 errors
bash tools/decode-tap/run.sh --version 26.3 \
  --listen 127.0.0.1:25580 --target 127.0.0.1:25570 --report /tmp/tap263.json &
cd tools/bots && BEICHEN_BOT_PROTOCOL=26.3 node smoke-join.js 127.0.0.1 25580
cat /tmp/tap263.json   # {"packets": N, "errors": 0, ...}
```

### Where our server stands (measured 2026-10-30, `wt/v263proto` at 98c59e85)

Against a 26.3 **vanilla** oracle everything above is green: `smoke-join.js` passes directly on 25570 and
through the tap, and the tap reports `{"packets": 7134, "errors": 0}`.

Against `origin/wt/v263proto` (built with `cargo build -p beichen-server`, slot 4 = 25640/25740, pw
`smoke`) the 26.3 bot **joins and spawns** (`A spawned at (-15.5, 66, 16.5) gamemode survival`, a walk
of 5.30 blocks), and then the tap records 162 errors out of 3108 packets. The first one is the recipe
book, and every chunk packet is oversized:

```
s2c play 75 minecraft:recipe_book_add
  DecoderException: Failed to decode packet 'clientbound/minecraft:recipe_book_add'
  head_hex 4b01be020102020406106d696e6563726166743a706c616e6b73...
s2c play 46 minecraft:level_chunk_with_light
  IllegalStateException: Packet 46/minecraft:level_chunk_with_light was larger than expected, found 24353 bytes extra
```

The client side sees it as `PartialReadError ... packet=recipe_book_add` and `Chunk size is 38341 but only
23960 was read`. Both are data-regeneration gaps in the 26.3 wire (the synced registry/recipe tables and
the chunk section payload our server emits), not harness bugs: the same 26.3 client parses the vanilla
26.3 oracle's packets with no error, so the stack is proven and the server side is the remaining work.

The tap's `--version <ver>` reads `.vanilla-<ver>` (26.3 lives in `.vanilla-26.3`, next to the active
`.vanilla`), and such a tree may ship its own `tools/decode-tap/bootstrap-<ver>/VanillaBootstrap.java`:
the shared bootstrap is written against the active tree's API and does not compile on 26.3.

## Diffing vanilla vs our server

```sh
# run the suite against our server (example port 25565, same RCON layout)
node blocks.js 127.0.0.1 25565 25591 oracle
# ... repeat for each scenario ...
# compare each metric against the vanilla baseline:
node diff-results.js results/baseline-vanilla/blocks.json results/blocks-127.0.0.1-25565.json
```

`SAME` = within tolerance, `DIFF` = outside, `CHECK-DIFF` = a check that
passed on one target and failed on the other. Any `DIFF`/`CHECK-DIFF` line is
a behavioral divergence to investigate in `beichenmc`.

## Wire diff (`wirediff.js`)

Raw packet-byte diff of `beichenmc` vs the oracle — catches malformed
packets mineflayer bots silently tolerate (mineflayer logs a
`PartialReadError` and DROPS the packet instead of failing). For each
scenario the tool connects a raw 26.1 `node-minecraft-protocol` client to
BOTH servers, taps pre-parse frames (`decompressor`/`splitter` `data`),
decodes each with nmp's `FullPacketParser` (parse errors, unknown packet ids
and trailing bytes are hard FAILs with a hex dump), normalizes volatile
fields (entity ids, uuids, positions/rotations within tolerance, timestamps,
seeds, keep-alive/teleport/chat indices) and prints per-packet-type
structural diffs. It also flags `map_chunk`/`update_light` delivered outside
the last `update_view_position` ± (view distance + 3) — the vanilla client
drops those ("Ignoring chunk … not in the view range").

```sh
# all scenarios (oracle 127.0.0.1:25590/25591, ours 127.0.0.1:25620/25720)
node wirediff.js
# single scenarios, custom endpoints, raw captures on disk
node wirediff.js join give summon --ours 127.0.0.1:25620:25720:smoke --dump
```

Scenarios (RCON-driven, each isolated): `join` (login/spawn info/abilities/
attributes/effects/inventory), `give` (enchanted sword sharpness 5 +
unbreaking 3, enchanted_book stored_enchantments, strong_healing potion,
splash potion, tipped arrow, golden apple, written_book, custom_name/lore,
dyed leather armor, trimmed chestplate, attribute_modifiers sword, firework
rocket), `effect` (speed 30×1, resistance 30×4), `attribute` (scale 1.5,
max_health 40), `damage`, `kill` + client respawn (`client_command`
`perform_respawn`), `time set night`, `summon` (arrow, tnt, item, firework,
snowball, ender pearl, splash potion, wind charge, falling block, tnt
minecart, xp orb — non-player `entity_metadata` index→serializer layout),
`far` (tp to 1800,1800 before measuring — chunk cache-center check), `chat`
(clientbound `player_chat` between two clients).

Exit 0 = structurally identical within normalization, 1 = diffs found.
`@p`/`@s` are rewritten to the bot's name and `summon` uses registry ids on
the oracle but our debug kinds on ours — a command that errors on one side
is reported as a diff (e.g. missing `/attribute` on ours).

## Brewing diff (`brewing_diff.js`)

Brewing-stand behaviour diff — the same scripted chain runs on both servers
and the oracle's row IS the expected value: three filled water bottles →
awkward (nether wart) → strength (blaze powder) → strength II (glowstone
dust) → splash (gunpowder), plus a close-return scenario (items stay in the
stand). Each brew's result is compared as raw `ItemStack` bytes (tapped
pre-deserializer, `give_diff.js` pattern), alongside the brew duration in
ticks (±1) and the fuel counter.

```sh
# oracle 127.0.0.1:25590/25591, ours slot 4 (25640/25740)
node brewing_diff.js
node brewing_diff.js brew_chain --ours 127.0.0.1:25640:25740:smoke
```

Bottles are given WITH `potion_contents={potion:"minecraft:water"}`:
`Items.POTION`'s default component is `PotionContents.EMPTY`,
so a bare `/give potion` is not brewable on either
server. Exit 0 = identical rows, 1 = any diff/error.

## 26.1 gotchas encoded here (all verified against the oracle)

- Buckets/pearls/splash potions use `use_item` (`hand, sequence, rotation`);
  `placeBlock`/`_genericPlace` does NOT work for fluids.
- Melee crits need `fallDistance > 0` + airborne + no sprint + full cooldown;
  a jump-attack from flat ground lands too fast (single falling tick), so the
  suite hops via `/tp +0.5` and strikes mid-fall.
- `bot.health` goes stale around teleports; authoritative reads use RCON
  `data get entity <name> Health`.
- Idle remote players report no client-side displacement on knockback; the
  victim's own `entity_velocity` packet is the observable.
- `bot.consume()` refuses at full hunger; tests drain hunger first.
- Gamerules are namespaced (`gamerule minecraft:keep_inventory true`).
