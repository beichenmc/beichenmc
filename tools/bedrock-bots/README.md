# BeichenMC Third-Party Bedrock Bot Harness (`tools/bedrock-bots`)

Independent Go Bedrock protocol verification client powered by [`gophertunnel`](https://github.com/sandertv/gophertunnel) (RakNet + NetherNet).
Used to verify `beichenmc` native Bedrock crossplay against an independent third-party codec and to run differential wire probes against official Bedrock Dedicated Server (BDS).

## Build

```powershell
cd tools/bedrock-bots
go build -o bedrock-bots.exe .
```

## Scenarios

| Scenario | Description |
|---|---|
| `ping` | RakNet `UnconnectedPing` MOTD + protocol version verification |
| `join` | Login + encryption handshake + resource packs + `StartGame` + `ItemRegistry` + `BiomeDefinitionList` + `CreativeContent` + `PlayStatus(PlayerSpawn)` |
| `chunks` | Verifies `LevelChunk` / `SubChunk` delivery and subchunk format versions |
| `movement` | Sends `PlayerAuthInput` walk/sprint/sneak ticks and checks for zero anticheat disconnects |
| `chat_cmd` | Sends chat + `/list` command and captures `Text`, `SetTitle`, scoreboard, and bossbar packets |
| `blocks` | Sends block break start/abort actions and observes `UpdateBlock` sync |
| `inventory` | Sends `ItemStackRequest` hotbar swap and observes `ItemStackResponse` |
| `combat` | Sends `Animate` swing and observes combat feedback packets |
| `forms` | Validates incoming `ModalFormRequest` JSON and responds with `ModalFormResponse` |
| `bds_diff` | Captures a `WireSummary` JSON (and optionally diffs it against a BDS baseline via `--diff`) |
| `bench` | Spawns `--bots N` concurrent Bedrock bots sending `PlayerAuthInput` for `--duration S` seconds |

## Examples

```powershell
# Capture ground-truth wire summary from local BDS
./bedrock-bots.exe --host 127.0.0.1 --port 19132 --scenario bds_diff --out results/bds.wire.json

# Run full crossplay verification suite against beichenmc
./bedrock-bots.exe --host 127.0.0.1 --port 19132 --scenario all --out results/beichenmc.json

# Diff beichenmc against captured BDS baseline
./bedrock-bots.exe --host 127.0.0.1 --port 19132 --scenario bds_diff --diff results/bds.wire.json
```

## Automated Semantic E2E Gameplay Harness (`--gameplay-suite` / `run_gameplay_harness.mjs`)

Verifies real Bedrock `1.26.65` (`2225`) + Java `26.3` (`777`) gameplay invariants **T1–T8** against a live `beichenmc` instance in a fresh temp world with RCON enabled:

| Test | Invariants Checked |
|---|---|
| `T1` | `StartGame` (`WorldSpawn.Y` non-corrupted), `ItemRegistry`, `JigsawStructureData`, `VoxelShapes`, `SetActorData` (`BREATHING \| HAS_COLLISION \| HAS_GRAVITY`, `AIR_SUPPLY == 300/300`), `CraftingData` (`>= 200` recipes, `BlockRuntimeID != 0` for `crafting_table`, `oak_planks`, `chest`, `furnace`, `torch`, `cobblestone_stairs`) |
| `T2` | 20+ `PlayerAuthInput` walk/sprint/jump/sneak ticks → `corrects == 0`, no underwater bubbles, no disconnect |
| `T3` | Place/mine `oak_log` & `oak_leaves` → `UpdateBlock` to air, `LevelEvent 2001` non-zero block RID, 0 `LevelEvent 2020`, `AddItemActor` non-zero `BlockRuntimeID`, pickup HUD update with `BlockRuntimeID != 0` & `StackNetworkID > 0` |
| `T4` | `Interact(6)` → `ContainerOpen(0, -1)` → 2×2 craft `oak_planks` & `crafting_table` (monotonic non-zero `StackNetworkID`, `BlockRuntimeID != 0` in inventory) → `ContainerClose(0, -1, false)` echo → reopen `Interact(6)` → legitimate `CraftRecipeAuto` OK, forged `CraftRecipeAuto` without `Consume` rejected (`Error`), 3×3 `CraftRecipeAuto` rejected in 2×2 inventory, hotbar `Q` drop (`InventoryTransactionTypeNormal` `SourceType=2 World`) |
| `T5` | Block containers & block entities: `crafting_table` (`type=1`, exact `BlockPos`, no immediate close, 3×3 craft sticks), `chest` (`type=0`, exact `BlockPos`, deposit & withdraw), `furnace` (`type=2`, exact `BlockPos`, raw_iron + coal → `ContainerSetData` `key=0 cookTime > 0` & `key=1 litTime > 0`), double chest (`BlockActorData` `pairx`/`pairz`), `barrel` open + `ContainerBarrel(58)` transfer, placed sign `BlockActorData` at `y=65` (`Position.Y == 65`) |
| `T6` | Mob summon grounded Y-coordinate (`AddActor`/`MoveActorAbsolute`), `ItemUseOnEntity` attack → `ActorEvent(Hurt)`, `/kill` → `Respawn(state=1)` + client `Respawn(state=2)` → `MovePlayer(Teleport)` + `PlayStatus(PlayerSpawn)` + restored `SetActorData`, `/weather rain` → `LevelEvent 3001` (not `3003`), `/gamemode spectator` → `SetPlayerGameType(6)`, `/playsound` exact Y |
| `T7` | Simultaneous Java `26.3` + Bedrock `1.26.65`: mutual `AddPlayer`/`MovePlayer`, `MobEquipment` + `MobArmourEquipment`, Java peer offhand (`MobEquipment(window_id=119)` without clobbering local `InventorySlot(119, 0)`), bidirectional block break/place, bidirectional chat, and PvP hit visibility |
| `T8` | Server log cleanliness gate: 0 `PacketViolationWarning`, 0 `decode failed`, 0 panics |

### Running the Semantic Harness

```powershell
# Full T1..T8 automated run (boots fresh temp beichenmc, NetherNet WebRTC + Java 26.3)
node tools/bedrock-bots/run_gameplay_harness.mjs

# Run specific tests or specify binary / transport (nethernet, raknet, or both)
node tools/bedrock-bots/run_gameplay_harness.mjs --bin F:\cargo-target\debug\beichenmc.exe --transport nethernet --tests T1,T2,T3,T4,T5,T6,T7

# Attach bedrock-bots --gameplay-suite directly to an already-running server (T1..T6)
./bedrock-bots.exe --gameplay-suite --transport nethernet --host 127.0.0.1 --port 19132 --rcon-port 25575 --rcon-pass beichen
```
