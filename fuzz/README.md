# fuzz/ — libFuzzer targets for the untrusted-input decoders

`cargo-fuzz` workspace (libFuzzer via `libfuzzer-sys`). It is **not** a member
of the root workspace (`members = ["crates/*", "xtask"]`), so
`cargo check --workspace`/`cargo test`/`xtask precheck` never build it; it
only builds when you ask for it, on nightly.

## Toolchain

libFuzzer needs LLVM sanitizer support, so `cargo-fuzz` builds with the
**nightly** toolchain (it passes `-Z` flags automatically):

```sh
rustup install nightly          # once
cargo install cargo-fuzz        # once
```

## Targets (20 total: 10 server + 10 proxy/edge)

### Server Decoders (10 targets)

| Target | What it fuzzes |
|---|---|
| `frame_decode` | `mc_protocol::FrameDecoder` — VarInt frame framing plus the compressed (`set_threshold`) path |
| `pre_play_decode` | Pre-play serverbound decoders (`handshake`, `status`, `login`, `configuration`) exposed before play state |
| `velocity_forwarding` | `beichen_net::velocity::verify_and_parse` — HMAC check and signed forwarding payload parser |
| `rcon_frame` | `beichen_net::rcon::take_frame` — Source RCON framing and length-bound checks |
| `play_serverbound` | `ServerboundPlay::decode` for every protocol-778 play packet id |
| `item_component` | `Slot::decode_untrusted` / `DataComponentPatch` (creative-click slot wire) |
| `snbt_parse` | `mc_nbt::snbt::parse` / `parse_compound` (command arguments) |
| `nbt_network` | `mc_nbt::read_network` / `read_network_limited` (anonymous-tag network form) |
| `zip_bundle` | `beichen_server::plugins::api::bundle::plan_unpack` — the bundle ZIP reader and name walk behind `unpack_bundle` (in memory, no disk writes; seeds are hand-built zips, see below) |
| `datapack_zip` | `mc_data::pack::PackSource::from_zip_bytes` & `PackStack::collect_latest` — native `.zip` datapack reader (Zip64, CRC-32, zip-slip, decompression caps, and `pack.mcmeta` parsing) |

### Proxy, Protocol Translation & Bedrock Edge Decoders (10 targets)

| Target | What it fuzzes |
|---|---|
| `haproxy_header` | `beichen_proxy::haproxy::read_proxy_protocol` — HAProxy PROXY protocol v1 (text) & v2 (binary) preface parser |
| `java_frame_preplay` | `mc_protocol::FrameDecoder` (uncompressed, compressed threshold, split reads), pre-play serverbound decoders, `beichen_proxy::status` text/MiniMessage/host-port parsers, and `plhide` command filtering |
| `via_clientbound` | `beichen_via::ViaSession::translate_clientbound` across all 16 Java versions (`1.20–26.4`, protocols `763..=778`) and all phases (`Login`, `Configuration`, `Play`) |
| `via_serverbound` | `beichen_via::ViaSession::translate_serverbound` across all 16 Java versions (`1.20–26.4`, protocols `763..=778`) and all phases — directly untrusted client-to-backend packets |
| `via_chunks_items_meta` | Deep structured `beichen_via` translators: chunks, light, block-section updates, slots/item components/hashed slots, legacy 1.20 items, entity metadata, Brigadier commands, particles, and NBT/JSON text components |
| `auth_parsers` | `beichen_auth` password hash dispatch & verification, TOTP base32/code verification & URI generation, IP/CIDR pattern matching, UUID parsing, and welcome template rendering |
| `geyser_raknet` | Raw UDP RakNet v11 `decode_frame_set`, `decode_ack_or_nack`, `read_raknet_addr`, and stateful multi-datagram `RakNetPeer::on_datagram` (split fragmentation/reassembly, reliable dedup, ACK/NACK) |
| `geyser_nethernet` | NetherNet HTTP `SignalCommand::parse`, `NetherNetReassembler::push`, RFC 5389 STUN Binding & XOR-MAPPED-ADDRESS parsing, RFC 7983 WebRTC/RakNet UDP demux, and `NetherNetMediaHub` SDP/ICE/UDP ingestion |
| `geyser_bedrock_batch` | Bedrock `0xFE` batch framing (`decode_batch` uncompressed, raw Deflate, Snappy — decompression bomb & OOM bounds) and Bedrock Network LE-VarInt NBT (`read_network_nbt_compound`) |
| `geyser_bedrock_packets` | Bedrock serverbound packet decoders (`RequestNetworkSettings`, `Login` + ES384 JWT/XUID/Floodgate identity, `ResourcePackClientResponse`, `PlayerAuthInput`, `Text`, `CommandRequest`, `RequestChunkRadius`, `PlayerAction`, `MobEquipment`, `InventoryTransaction`, `ContainerClose`) + `SessionTranslator::on_bedrock_packet` |

Server recursive-decoder targets (`frame_decode`..`nbt_network`) run on a thread with the server's decode
stack size (`mc_nbt::DECODE_THREAD_STACK`, via `mc_nbt::run_on_decode_stack`) so
depth limits match production; `zip_bundle` and the proxy/edge targets run inline.
Every target treats any panic/abort as a finding.

## Running

```sh
cd fuzz
cargo +nightly fuzz run <target> seeds/<target> -- -max_total_time=60
```

or from the repo root:

```sh
cargo xtask fuzz <target> 60        # thin wrapper around the above
```

`cargo fuzz` merges the committed `seeds/<target>` corpus into its own
`corpus/<target>` (git-ignored). **Crashes** land in `fuzz/artifacts/<target>/`
as `crash-<sha1>`; reproduce with `cargo +nightly fuzz run <target>
artifacts/<target>/crash-<sha1>` and file the input as a regression test in
the owning crate.

## Regenerating seeds

```sh
cd fuzz
cargo run --release --bin gen_seeds        # server targets
cargo run --release --bin gen_proxy_seeds  # proxy / via / auth / geyser targets
```

writes `seeds/<target>/` from real encoder output and the committed wire
fixtures (`crates/protocol/tests/fixtures/`).

`seeds/zip_bundle/` is not written by `gen_seeds`: it holds hand-built ZIPs
(Python `zipfile`) in the lobby bundle's shape (`DIM1/` tree plus root
metadata), five small synthetic entries matching a typical lobby archive, a 1 MiB
zero-filled deflate entry, `../` / absolute name probes, a symlink-mode entry
and a central-directory size above the entry cap. `cargo +nightly fuzz run`
reads `corpus/zip_bundle` (git-ignored), so copy the seeds there first.
