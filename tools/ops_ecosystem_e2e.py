#!/usr/bin/env python3
"""End-to-end verification suite for XBeichen's 4 standalone ops & ecosystem packages:
  1. pkg/xb_profiler  — zero-alloc tick spans, folded stacks, self-contained HTML flamegraph,
                        beichen-profile/1 JSON, Prometheus 0.0.4 text & live HTTP /metrics.
  2. pkg/xb_replay    — chunked zlib .xbreplay & ReplayMod .mcpr ZIP record/verify + rolling window.
  3. pkg/xb_datapack  — multi-pack dir + .zip datapack scan, pack.mcmeta validation, priority
                        override, enable/disable, tag replace/merge, JSON assets, and macro
                        $(var) .mcfunction execution.
  4. apps/xb_seedmap  — release CLI rendering PNG, PPM, and JSON with --vanilla-data, --structures,
                        --slime, multi-threaded determinism, and independent slime-chunk parity.

Runs cleanly without modifying any tracked workspace files; temporary build/output
artifacts live in a TemporaryDirectory that is removed on exit.
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
import zlib
from pathlib import Path
from typing import Any

_REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_VANILLA_DATA = Path(
    os.environ.get("XBEICHEN_VANILLA_DATA")
    or (
        _REPO_ROOT / "vanilla-data"
        if (_REPO_ROOT / "vanilla-data").is_dir()
        else _REPO_ROOT.parent / "beichen" / "beichenmc" / "vanilla-data"
    )
)


def fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    sys.exit(1)


def expect(cond: bool, msg: str) -> None:
    if not cond:
        fail(msg)


def read_mc_varint(buf: bytes, pos: int) -> tuple[int, int]:
    """Decode a Minecraft VarInt (signed 32-bit two's complement) from buf[pos:]."""
    value = 0
    shift = 0
    while True:
        expect(pos < len(buf), "unexpected EOF decoding MC VarInt")
        b = buf[pos]
        pos += 1
        value |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            break
        shift += 7
        expect(shift < 35, "MC VarInt exceeds 5 bytes")
    if value & 0x80000000:
        value -= 0x100000000
    return value, pos


def java_slime_chunk(world_seed: int, cx: int, cz: int) -> bool:
    """Exact Vanilla Java Edition slime-chunk predicate."""
    def i32(v: int) -> int:
        v &= 0xFFFFFFFF
        return v - 0x100000000 if (v & 0x80000000) else v

    def i64(v: int) -> int:
        v &= 0xFFFFFFFFFFFFFFFF
        return v - 0x10000000000000000 if (v & 0x8000000000000000) else v

    p1 = i32(i32(cx * cx) * 0x4C1906)
    p2 = i32(cx * 0x5AC0DB)
    p3 = i64(i32(cz * cz) * 0x4307A7)
    p4 = i32(cz * 0x5F24F)
    seed = i64(i64(world_seed + p1 + p2 + p3 + p4) ^ 0x3AD8025F)
    state = (seed ^ 0x5DEECE66D) & ((1 << 48) - 1)
    while True:
        state = (state * 0x5DEECE66D + 0xB) & ((1 << 48) - 1)
        bits = (state >> 17) & 0x7FFFFFFF
        val = bits % 10
        if bits - val + 9 >= 0:
            return val == 0


def build_datapacks_fixture(dp_root: Path) -> None:
    """Create a realistic multi-pack datapacks/ directory (dir + .zip + disabled + incompatible)."""
    dp_root.mkdir(parents=True, exist_ok=True)

    # 1. Directory pack: 01_base (MC 26.4 min_format/max_format)
    base = dp_root / "01_base"
    (base / "data/demo/function").mkdir(parents=True, exist_ok=True)
    (base / "data/minecraft/tags/function").mkdir(parents=True, exist_ok=True)
    (base / "data/demo/tags/block").mkdir(parents=True, exist_ok=True)
    (base / "data/demo/tags/item").mkdir(parents=True, exist_ok=True)
    (base / "data/demo/recipe").mkdir(parents=True, exist_ok=True)
    (base / "data/demo/loot_table/chests").mkdir(parents=True, exist_ok=True)
    (base / "data/demo/predicate").mkdir(parents=True, exist_ok=True)
    (base / "data/demo/advancement").mkdir(parents=True, exist_ok=True)

    (base / "pack.mcmeta").write_text(
        json.dumps({"pack": {"description": "Base Ops Pack", "min_format": 60, "max_format": 120}}),
        encoding="utf-8",
    )
    (base / "data/demo/function/greet.mcfunction").write_text(
        "# Base greeting\n$say Hello $(player) from base at $(zone)\n",
        encoding="utf-8",
    )
    (base / "data/demo/function/init_base.mcfunction").write_text(
        "# Init command with continuation\nsay base_init \\\nready\n",
        encoding="utf-8",
    )
    (base / "data/demo/function/tick_base.mcfunction").write_text(
        "scoreboard players add #ticks clock 1\n",
        encoding="utf-8",
    )
    (base / "data/minecraft/tags/function/load.json").write_text(
        json.dumps({"replace": False, "values": ["demo:init_base"]}),
        encoding="utf-8",
    )
    (base / "data/minecraft/tags/function/tick.json").write_text(
        json.dumps({"replace": False, "values": ["demo:tick_base"]}),
        encoding="utf-8",
    )
    (base / "data/demo/tags/block/ore_targets.json").write_text(
        json.dumps({"replace": False, "values": ["minecraft:iron_ore", "minecraft:gold_ore"]}),
        encoding="utf-8",
    )
    (base / "data/demo/tags/item/wiped.json").write_text(
        json.dumps({"replace": False, "values": ["minecraft:stick", "minecraft:coal"]}),
        encoding="utf-8",
    )
    (base / "data/demo/recipe/emerald_blade.json").write_text(
        json.dumps({
            "type": "minecraft:crafting_shaped",
            "group": "weapons",
            "result": {"id": "minecraft:emerald", "count": 1},
        }),
        encoding="utf-8",
    )
    (base / "data/demo/loot_table/chests/arena.json").write_text(
        json.dumps({
            "type": "minecraft:chest",
            "random_sequence": "demo:chests/arena",
            "pools": [{"rolls": 2, "entries": []}],
        }),
        encoding="utf-8",
    )
    (base / "data/demo/predicate/is_day.json").write_text(
        json.dumps({"condition": "minecraft:time_check", "value": {"min": 0, "max": 12000}}),
        encoding="utf-8",
    )
    (base / "data/demo/advancement/first_blood.json").write_text(
        json.dumps({
            "parent": "minecraft:story/root",
            "criteria": {"hit": {"trigger": "minecraft:player_hurt_entity"}},
            "rewards": {"function": "demo:init_base"},
        }),
        encoding="utf-8",
    )

    # 2. ZIP pack: 02_override.zip (legacy pack_format + supported_formats, DEFLATE compressed)
    override_zip = dp_root / "02_override.zip"
    with zipfile.ZipFile(override_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr(
            "pack.mcmeta",
            json.dumps({
                "pack": {
                    "description": {"text": "Override Zip Pack"},
                    "pack_format": 71,
                    "supported_formats": [48, 120],
                }
            }),
        )
        zf.writestr(
            "data/demo/function/greet.mcfunction",
            "# Overridden macro function\n"
            "say pre_macro \\\nline\n"
            "$say Welcome $(player) to $(zone)!\n",
        )
        zf.writestr("data/demo/function/init_override.mcfunction", "say override_init\n")
        zf.writestr(
            "data/minecraft/tags/function/load.json",
            json.dumps({"replace": False, "values": ["demo:init_override"]}),
        )
        zf.writestr(
            "data/demo/tags/block/ore_targets.json",
            json.dumps({"replace": False, "values": ["minecraft:diamond_ore"]}),
        )
        zf.writestr(
            "data/demo/tags/item/wiped.json",
            json.dumps({"replace": True, "values": ["minecraft:diamond"]}),
        )
        zf.writestr(
            "data/demo/recipe/emerald_blade.json",
            json.dumps({
                "type": "minecraft:crafting_shaped",
                "group": "weapons",
                "result": {"id": "minecraft:emerald", "count": 3},
            }),
        )
        # Deliberately invalid JSON to exercise log-and-skip diagnostics
        zf.writestr("data/demo/predicate/broken.json", "{not valid json")

    # 3. Disabled ZIP pack: 03_disabled.zip
    disabled_zip = dp_root / "03_disabled.zip"
    with zipfile.ZipFile(disabled_zip, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr(
            "pack.mcmeta",
            json.dumps({"pack": {"description": "Disabled Pack", "pack_format": 71}}),
        )
        zf.writestr("data/demo/function/greet.mcfunction", "$say SHOULD_NOT_LOAD $(player)\n")

    # 4. Incompatible directory pack: 04_incompatible
    incompat = dp_root / "04_incompatible"
    incompat.mkdir(parents=True, exist_ok=True)
    (incompat / "pack.mcmeta").write_text(
        json.dumps({"pack": {"description": "Future Pack", "min_format": 999, "max_format": 999}}),
        encoding="utf-8",
    )


DRIVER_MAIN_BLOOD = r'''/// External E2E driver exercising the public APIs of xb_profiler, xb_replay, and xb_datapack.
namespace ops_e2e_driver

priv fn push_json_str(mut b: std.bytes.Bytes, s: str) {
    let opts = std.json.PutStrOptions { escape_del: false, escape_non_ascii: false }
    std.json.push_str_with(mut b, s, opts)
}

priv fn push_str_array(mut b: std.bytes.Bytes, items: [str]) {
    b.push_str("[")
    for i in 0..items.len() {
        if i > 0 {
            b.push_str(",")
        }
        push_json_str(mut b, items[i])
    }
    b.push_str("]")
}

priv fn run_profiler_e2e(out_dir: str, serve_http: bool) -> u8 needs { std.sys.Fs, std.sys.Net, std.sys.Poll, std.sys.Stdio } {
    let p = xb_profiler.TickProfiler.new()
    let sp_ai = xb_profiler.register_span(mut p, "mob_ai_brain", .Mobs)
    let sp_mesh = xb_profiler.register_span(mut p, "chunk_mesh", .Chunks)

    let base_ns: u64 = 1_000_000_000u64
    for i in 0u64..60u64 {
        let t0 = base_ns + i * 50_000_000u64
        let is_spike1 = i == 25u64
        let is_spike2 = i == 47u64
        let net_ns: u64 = 400_000u64
        let mob_ns: u64 = if is_spike1 { 54_000_000u64 } else if is_spike2 { 68_000_000u64 } else { 2_200_000u64 }
        let chunk_ns: u64 = 1_100_000u64
        let plugin_ns: u64 = 300_000u64

        xb_profiler.begin_tick(mut p, i + 1u64, t0)

        let tn = xb_profiler.begin_span(mut p, xb_profiler.SPAN_NET, t0 + 10_000u64)
        xb_profiler.end_span(mut p, tn, t0 + 10_000u64 + net_ns)

        let m_start = t0 + 500_000u64
        let tm = xb_profiler.begin_span(mut p, xb_profiler.SPAN_MOBS, m_start)
        let tai = xb_profiler.begin_span(mut p, sp_ai, m_start + 50_000u64)
        xb_profiler.end_span(mut p, tai, m_start + mob_ns - 50_000u64)
        xb_profiler.end_span(mut p, tm, m_start + mob_ns)

        let c_start = m_start + mob_ns + 50_000u64
        let tc = xb_profiler.begin_span(mut p, xb_profiler.SPAN_CHUNKS, c_start)
        let tmesh = xb_profiler.begin_span(mut p, sp_mesh, c_start + 20_000u64)
        xb_profiler.end_span(mut p, tmesh, c_start + chunk_ns - 20_000u64)
        xb_profiler.end_span(mut p, tc, c_start + chunk_ns)

        let p_start = c_start + chunk_ns + 20_000u64
        let tp = xb_profiler.begin_span(mut p, xb_profiler.SPAN_PLUGINS, p_start)
        xb_profiler.end_span(mut p, tp, p_start + plugin_ns)

        let t_end = p_start + plugin_ns + 50_000u64
        xb_profiler.end_tick(mut p, t_end, 17u32, 289u32, 412u32)
    }

    xb_profiler.refresh_rss_proc(mut p)
    if p.rss_bytes == 0u64 {
        p.rss_bytes = 67108864u64
    }

    let ok_io = try {
        xb_profiler.write_flamegraph_html(p, "XBeichen E2E Flamegraph", std.path.join(out_dir, "flamegraph.html"))?
        xb_profiler.write_folded_stacks(p, std.path.join(out_dir, "stacks.folded"))?
        xb_profiler.write_profile_json(p, std.path.join(out_dir, "profile.json"))?
        std.sys.write_text(std.path.join(out_dir, "metrics.prom"), xb_profiler.render_prometheus(p))?
        true
    } catch {
        std.sys.IoError { .. } => false,
    }
    if !ok_io {
        std.sys.Stdio.eprintln("failed writing profiler artifacts")
        return 10u8
    }

    if serve_http {
        let srv_opt: Option<xb_profiler.MetricsHttpServer> = try {
            .Some(xb_profiler.MetricsHttpServer.bind_loopback(0u16)?)
        } catch {
            xb_profiler.MetricsHttpError.BindFailed | xb_profiler.MetricsHttpError.PollFailed => .None,
        }
        let .Some(srv) = srv_opt else {
            std.sys.Stdio.eprintln("failed binding MetricsHttpServer")
            return 11u8
        }
        xb_profiler.set_title(mut srv, "XBeichen E2E Flamegraph")
        let port = xb_profiler.local_port(srv)
        let _ = try { std.sys.Stdio.write_out("HTTP_PORT=$port\n")? } catch { std.sys.IoError { .. } => () }
        let stop_file = std.path.join(out_dir, "http.stop")
        // Poll until Python scrapes all endpoints and touches http.stop (or cap iterations).
        for _ in 0u64..200000u64 {
            xb_profiler.poll_once(mut srv, p)
            let done = try { std.sys.Fs.exists(stop_file)? } catch { std.sys.IoError { .. } => false }
            if done {
                break
            }
        }
        xb_profiler.close(mut srv)
    }
    0u8
}

priv fn run_replay_e2e(out_dir: str) -> u8 needs { std.sys.Fs, std.sys.Stdio } {
    let cfg = xb_replay.ReplayConfig {
        server_name: "XBeichen-E2E",
        protocol: xb_replay.PROTOCOL_MC_26_4,
        start_epoch_ms: 1766600000000u64,
        codec: xb_replay.CODEC_ZLIB,
        chunk_flush_records: 8u32,
        chunk_flush_bytes: 16384u64,
        max_inflate_bytes: xb_replay.DEFAULT_MAX_INFLATE_BYTES,
        window_ticks: 0u64,
    }
    let rec = xb_replay.ReplayRecorder.new(cfg)
    let uuid_a: [u8; 16] = [1u8, 2u8, 3u8, 4u8, 5u8, 6u8, 7u8, 8u8, 9u8, 10u8, 11u8, 12u8, 13u8, 14u8, 15u8, 16u8]
    let uuid_b: [u8; 16] = [21u8, 22u8, 23u8, 24u8, 25u8, 26u8, 27u8, 28u8, 29u8, 30u8, 31u8, 32u8, 33u8, 34u8, 35u8, 36u8]

    rec.record_player_join(101, uuid_a, "Alex", 10.5, 64.0, -20.25, 45.0, 0.0)
    rec.record_s2c(0x2E, [0xAAu8, 0xBBu8, 0xCCu8, 0xDDu8])
    rec.record_c2s(0x1B, [0x01u8, 0x02u8])
    rec.record_marker("match_start", "E2E duel began")

    for t in 1u64..20u64 {
        rec.advance_tick()
        rec.record_player_pose(101, 10.5 + t.to_f64(), 64.0, -20.25, 90.0, -5.0, 1u16, 20.0)
        if t == 5u64 {
            rec.record_player_join(102, uuid_b, "Steve", 15.0, 64.0, -18.0, 180.0, 0.0)
            rec.record_s2c(300, [0xDEu8, 0xADu8, 0xBEu8, 0xEFu8])
        }
        if t == 10u64 {
            rec.record_combat(101, 102, 7.5, true, 12.5)
            rec.record_block_change(0u8, 12, 63i16, -19, 1u32, 9u32)
            rec.record_marker("first_hit", "critical strike")
        }
        if t == 15u64 {
            rec.record_s2c(0x41, [0x11u8, 0x22u8, 0x33u8])
            rec.record_player_quit(102, uuid_b, "disconnected")
        }
    }

    let xbr_path = std.path.join(out_dir, "session.xbreplay")
    let mcpr_path = std.path.join(out_dir, "session.mcpr")
    let ok1 = try {
        xb_replay.dump_xbreplay(mut rec, xbr_path)?
        xb_replay.dump_mcpr(mut rec, mcpr_path)?
        let dec = xb_replay.ReplayReader.read_file(xbr_path)?
        let mcpr = xb_replay.read_mcpr_file(mcpr_path)?
        dec.header.chunk_count >= 2u32
            && dec.records.len() == dec.header.total_records
            && mcpr.packets.len() == 3u64
            && mcpr.markers.len() == 2u64
    } catch {
        err => {
            std.sys.Stdio.eprintln("replay error: ${std.text.show(err)}")
            false
        },
    }
    if !ok1 {
        std.sys.Stdio.eprintln("replay session write/verify failed")
        return 20u8
    }

    // Rolling window test: keep last 10 ticks, advance 40 ticks -> early ticks evicted, active player kept.
    let roll_cfg = xb_replay.ReplayConfig {
        server_name: "XBeichen-Rolling",
        protocol: xb_replay.PROTOCOL_MC_26_4,
        start_epoch_ms: 1766600001000u64,
        codec: xb_replay.CODEC_ZLIB,
        chunk_flush_records: 4u32,
        chunk_flush_bytes: 4096u64,
        max_inflate_bytes: xb_replay.DEFAULT_MAX_INFLATE_BYTES,
        window_ticks: 10u64,
    }
    let roll = xb_replay.ReplayRecorder.rolling(roll_cfg, 10u64)
    roll.record_player_join(201, uuid_a, "GuardOnline", 0.0, 64.0, 0.0, 0.0, 0.0)
    roll.record_player_join(202, uuid_b, "LeftEarly", 1.0, 64.0, 1.0, 0.0, 0.0)
    roll.record_player_quit(202, uuid_b, "quit")
    for t in 1u64..41u64 {
        roll.advance_tick()
        roll.record_s2c(0x2E, [t.to_u8()])
    }
    let roll_xbr = std.path.join(out_dir, "rolling.xbreplay")
    let roll_mcpr = std.path.join(out_dir, "rolling.mcpr")
    let ok2 = try {
        xb_replay.dump_xbreplay(mut roll, roll_xbr)?
        xb_replay.dump_mcpr(mut roll, roll_mcpr)?
        let rdec = xb_replay.ReplayReader.read_file(roll_xbr)?
        rdec.records.len() > 0u64 && rdec.records.len() <= 20u64
    } catch {
        err => {
            std.sys.Stdio.eprintln("replay error: ${std.text.show(err)}")
            false
        },
    }
    if !ok2 {
        std.sys.Stdio.eprintln("rolling replay write/verify failed")
        return 21u8
    }
    0u8
}

priv fn run_datapack_e2e(dp_dir: str, out_dir: str) -> u8 needs { std.sys.Fs, std.sys.Stdio } {
    let cfg = xb_datapack.LoadConfig {
        min_supported_format: 48,
        max_supported_format: 120,
        enabled_order: ["01_base", "02_override.zip"],
        disabled: ["03_disabled.zip"],
        zip_limits: xb_datapack.ZipLimits.default(),
    }
    let overlay = xb_datapack.DatapackOverlay.load_dir(dp_dir, cfg)

    let macro_args: Map<str, str> = Map.new()
    macro_args.insert("player", "Alex")
    macro_args.insert("zone", "$(not_reexpanded)")
    let expanded_opt: Option<Vec<str>> = try {
        .Some(overlay.expand_function_by_id("demo:greet", macro_args)?)
    } catch {
        err => {
            std.sys.Stdio.eprintln("datapack error: ${std.text.show(err)}")
            .None
        },
    }
    let .Some(expanded) = expanded_opt else {
        std.sys.Stdio.eprintln("macro expansion failed for demo:greet")
        return 30u8
    }

    let ore_tags: Vec<str> = try {
        overlay.resolve_tag(.Block, "demo:ore_targets")?
    } catch {
        err => {
            std.sys.Stdio.eprintln("tag error: ${std.text.show(err)}")
            []
        },
    }
    let wiped_tags: Vec<str> = try {
        overlay.resolve_tag(.Item, "demo:wiped")?
    } catch {
        err => {
            std.sys.Stdio.eprintln("tag error: ${std.text.show(err)}")
            []
        },
    }

    let recipe_count: i64 = match overlay.get_recipe("demo:emerald_blade") {
        .Some(r) => r.result_count,
        .None => -1,
    }
    let loot_pools: u64 = match overlay.get_loot_table("demo:chests/arena") {
        .Some(lt) => lt.pool_count,
        .None => 0u64,
    }
    let pred_cond = match overlay.get_predicate("demo:is_day") {
        .Some(pr) => pr.condition,
        .None => "",
    }
    let adv_reward = match overlay.get_advancement("demo:first_blood") {
        .Some(ad) => ad.reward_function ?? "",
        .None => "",
    }
    let init_base_lines: Vec<str> = match overlay.get_function("demo:init_base") {
        .Some(f) => {
            let out: Vec<str> = []
            for i in 0..f.lines.len() {
                out.push(f.lines[i].raw.clone())
            }
            out
        },
        .None => [],
    }

    let b = std.bytes.Bytes.new()
    b.push_str("{\"summary\":")
    b.push_str(overlay.summary_json())
    b.push_str(",\"load_functions\":")
    push_str_array(mut b, overlay.load_functions().view_of())
    b.push_str(",\"tick_functions\":")
    push_str_array(mut b, overlay.tick_functions().view_of())
    b.push_str(",\"expanded_greet\":")
    push_str_array(mut b, expanded.view_of())
    b.push_str(",\"init_base_lines\":")
    push_str_array(mut b, init_base_lines.view_of())
    b.push_str(",\"ore_targets\":")
    push_str_array(mut b, ore_tags.view_of())
    b.push_str(",\"wiped_items\":")
    push_str_array(mut b, wiped_tags.view_of())
    b.push_str(",\"recipe_result_count\":")
    b.push_i64(recipe_count)
    b.push_str(",\"loot_pool_count\":")
    b.push_u64(loot_pools)
    b.push_str(",\"predicate_condition\":")
    push_json_str(mut b, pred_cond)
    b.push_str(",\"advancement_reward\":")
    push_json_str(mut b, adv_reward)
    b.push_str(",\"diagnostics_count\":")
    b.push_u64(overlay.diagnostics().len())
    b.push_str("}\n")

    let report = try { b.to_str()? } catch { std.Malformed { .. } => "{}" }
    let wrote = try {
        std.sys.write_text(std.path.join(out_dir, "datapack_report.json"), report)?
        true
    } catch {
        std.sys.IoError { .. } => false,
    }
    if !wrote {
        std.sys.Stdio.eprintln("failed writing datapack_report.json")
        return 31u8
    }
    0u8
}

pub fn main() -> u8 {
    provide { std.sys.Host } {
        let args = std.os.args()
        if args.len() < 2u64 {
            std.sys.Stdio.eprintln("usage: ops_e2e_driver <profiler|replay|datapack> <args...>")
            return 2u8
        }
        let cmd = args[0]
        if cmd == "profiler" {
            let serve = args.len() >= 3u64 && args[2] == "--http"
            run_profiler_e2e(args[1], serve)
        } else if cmd == "replay" {
            run_replay_e2e(args[1])
        } else if cmd == "datapack" {
            if args.len() < 3u64 {
                return 2u8
            }
            run_datapack_e2e(args[1], args[2])
        } else {
            std.sys.Stdio.eprintln("unknown mode: $cmd")
            2u8
        }
    }
}
'''


def build_e2e_driver(repo_root: Path, work_dir: Path, blood_db: Path) -> Path:
    ws_dir = work_dir / "e2e_ws"
    pkg_dst = ws_dir / "pkg"
    pkg_dst.mkdir(parents=True, exist_ok=True)
    for name in ("xb_profiler", "xb_replay", "xb_datapack"):
        shutil.copytree((repo_root / "pkg" / name).resolve(), pkg_dst / name)

    driver_dir = ws_dir / "driver"
    driver_dir.mkdir(parents=True, exist_ok=True)

    (ws_dir / "workspace.blood").write_text(
        'Workspace {\n'
        '    members: [\n'
        '        "pkg/*",\n'
        '        "driver",\n'
        '    ]\n'
        '}\n',
        encoding="utf-8",
    )
    (driver_dir / "package.blood").write_text(
        'Package {\n'
        '    name: "ops_e2e_driver"\n'
        '    version: "0.1.0"\n'
        '    entry: "ops_e2e_driver.main"\n'
        '    deps: [\n'
        '        Dep { name: "xb_profiler", caps: [.Fs, .Net, .Clock] }\n'
        '        Dep { name: "xb_replay", caps: [.Fs, .Clock] }\n'
        '        Dep { name: "xb_datapack", caps: [.Fs] }\n'
        '    ]\n'
        '}\n',
        encoding="utf-8",
    )
    (driver_dir / "main.blood").write_text(DRIVER_MAIN_BLOOD, encoding="utf-8")

    out_bin = work_dir / "ops_e2e_driver_bin"
    env = os.environ.copy()
    env["BLOOD_DB"] = str(blood_db)
    proc = subprocess.run(
        ["blood", "build", "--dev", "ops_e2e_driver.main", "-o", str(out_bin)],
        cwd=str(ws_dir),
        env=env,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        fail(f"failed to build ops_e2e_driver:\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}")
    return out_bin


def http_get(port: int, path: str, method: str = "GET") -> tuple[int, dict[str, str], str]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request(method, path)
        resp = conn.getresponse()
        body = resp.read().decode("utf-8", errors="replace")
        headers = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, headers, body
    finally:
        conn.close()


def verify_profiler_e2e(driver_bin: Path, work_dir: Path) -> None:
    print("[1/4] Verifying xb_profiler (flamegraph HTML + folded + JSON + live HTTP /metrics)...")
    out_dir = work_dir / "profiler_out"
    out_dir.mkdir(parents=True, exist_ok=True)

    proc = subprocess.Popen(
        [str(driver_bin), "profiler", str(out_dir), "--http"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        assert proc.stdout is not None
        line = proc.stdout.readline().strip()
        expect(line.startswith("HTTP_PORT="), f"expected HTTP_PORT=..., got {line!r}")
        port = int(line.split("=", 1)[1])
        expect(port > 0, f"invalid ephemeral port {port}")

        # Give non-blocking poll loop a tiny beat if needed and scrape all routes.
        status, hdrs, prom_body = http_get(port, "/metrics")
        expect(status == 200, f"/metrics returned {status}")
        expect("text/plain" in hdrs.get("content-type", ""), f"bad /metrics content-type: {hdrs}")

        status_fg, hdrs_fg, fg_body = http_get(port, "/flamegraph.html")
        expect(status_fg == 200, f"/flamegraph.html returned {status_fg}")
        expect("text/html" in hdrs_fg.get("content-type", ""), f"bad /flamegraph.html content-type: {hdrs_fg}")

        status_js, _, json_body = http_get(port, "/profile.json")
        expect(status_js == 200, f"/profile.json returned {status_js}")

        status_hz, _, hz_body = http_get(port, "/healthz")
        expect(status_hz == 200 and hz_body.strip() == "ok", f"/healthz unexpected: {status_hz} {hz_body!r}")

        status_404, _, _ = http_get(port, "/does-not-exist")
        expect(status_404 == 404, f"expected 404, got {status_404}")

        status_405, _, _ = http_get(port, "/metrics", method="POST")
        expect(status_405 == 405, f"expected 405, got {status_405}")
    finally:
        (out_dir / "http.stop").write_text("stop\n", encoding="utf-8")
        try:
            _, stderr = proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            _, stderr = proc.communicate()
            fail(f"profiler HTTP driver timed out on shutdown; stderr={stderr}")
    expect(proc.returncode == 0, f"profiler driver exited {proc.returncode}; stderr={stderr}")

    # Verify disk artifacts match live HTTP responses
    disk_html = (out_dir / "flamegraph.html").read_text(encoding="utf-8")
    disk_prom = (out_dir / "metrics.prom").read_text(encoding="utf-8")
    disk_folded = (out_dir / "stacks.folded").read_text(encoding="utf-8")
    disk_json = (out_dir / "profile.json").read_text(encoding="utf-8")

    expect(disk_html == fg_body, "HTTP /flamegraph.html differs from disk flamegraph.html")
    expect(disk_prom == prom_body, "HTTP /metrics differs from disk metrics.prom")
    expect(disk_json == json_body, "HTTP /profile.json differs from disk profile.json")

    expect("<!DOCTYPE html>" in disk_html and 'id="fg-svg"' in disk_html, "flamegraph HTML missing SVG")
    expect("XBeichen E2E Flamegraph" in disk_html, "flamegraph HTML missing title")
    expect("mob_ai_brain" in disk_html and "chunk_mesh" in disk_html, "flamegraph HTML missing nested spans")
    html_no_svg_ns = disk_html.replace("http://www.w3.org/2000/svg", "")
    expect("http://" not in html_no_svg_ns and "https://" not in html_no_svg_ns, "flamegraph HTML must be self-contained with zero CDN URLs")

    expect("tick_total;mobs;mob_ai_brain " in disk_folded, f"folded stacks missing mob_ai_brain:\n{disk_folded}")
    expect("tick_total;chunks;chunk_mesh " in disk_folded, f"folded stacks missing chunk_mesh:\n{disk_folded}")

    prof_obj = json.loads(disk_json)
    expect(prof_obj.get("format") == "beichen-profile/1", f"unexpected profile format: {prof_obj.get('format')}")
    expect(prof_obj["meta"]["tick_count"] == 60, f"expected meta.tick_count==60, got {prof_obj['meta']}")
    expect(prof_obj["meta"]["over_budget_ticks"] == 2, f"expected 2 over-budget ticks, got {prof_obj['meta']}")
    expect(prof_obj["mspt"]["max"] >= 60.0, f"expected spike max >= 60ms, got {prof_obj['mspt']}")
    expect(len(prof_obj.get("spikes", [])) > 0, "expected non-empty spikes")
    expect(len(prof_obj.get("tree", [])) > 0, "expected non-empty flamegraph tree")

    for required_metric in (
        "beichen_mspt_ms{quantile=\"0.5\"}",
        "beichen_mspt_ms{quantile=\"0.95\"}",
        "beichen_mspt_ms{quantile=\"0.99\"}",
        "beichen_mspt_ms_max",
        "beichen_tps ",
        "beichen_players_online 17",
        "beichen_chunks_loaded 289",
        "beichen_entities_total 412",
        "beichen_rss_bytes ",
        "beichen_tick_total 60",
        "beichen_tick_over_budget_total 2",
        'beichen_subsystem_mspt_ms{subsystem="mobs"}',
        'beichen_subsystem_mspt_ms{subsystem="chunks"}',
    ):
        expect(required_metric in prom_body, f"Prometheus /metrics missing {required_metric!r}")

    print("  OK: xb_profiler (60 ticks, 2 spikes, self-contained HTML flamegraph, live HTTP /metrics)")


def verify_replay_e2e(driver_bin: Path, work_dir: Path) -> None:
    print("[2/4] Verifying xb_replay (.xbreplay zlib chunks + ReplayMod .mcpr ZIP + rolling window)...")
    out_dir = work_dir / "replay_out"
    out_dir.mkdir(parents=True, exist_ok=True)

    proc = subprocess.run([str(driver_bin), "replay", str(out_dir)], capture_output=True, text=True)
    expect(proc.returncode == 0, f"replay driver failed ({proc.returncode}): {proc.stderr}")

    # 1. Independently validate .xbreplay binary container header + chunk zlib decompression + CRC32
    xbr = (out_dir / "session.xbreplay").read_bytes()
    expect(xbr[:4] == b"XBRP", f"bad .xbreplay magic: {xbr[:4]!r}")
    ver, proto = struct.unpack_from("<Hi", xbr, 4)
    expect(ver == 1 and proto == 775, f"unexpected version={ver} protocol={proto}")
    pos = 10
    srv_len = struct.unpack_from("<I", xbr, pos)[0]
    pos += 4
    srv_name = xbr[pos : pos + srv_len].decode("utf-8")
    pos += srv_len
    expect(srv_name == "XBeichen-E2E", f"unexpected server_name={srv_name!r}")
    start_ms, codec, win_ticks, base_tick, dur_ms, chunk_count, total_recs, roster_count = struct.unpack_from(
        "<QBQQIIQI", xbr, pos
    )
    pos += struct.calcsize("<QBQQIIQI")
    expect(codec == 1, f"expected zlib codec=1, got {codec}")
    expect(chunk_count >= 2, f"expected >=2 flushed chunks, got {chunk_count}")
    expect(roster_count == 2, f"expected 2 roster entries, got {roster_count}")
    for _ in range(roster_count):
        pos += 4 + 16  # entity_id + uuid
        nlen = struct.unpack_from("<I", xbr, pos)[0]
        pos += 4 + nlen
    for ci in range(chunk_count):
        expect(xbr[pos : pos + 4] == b"XBCK", f"chunk {ci} missing XBCK magic")
        pos += 4
        first_t, last_t, rcount, raw_len, comp_len, exp_crc = struct.unpack_from("<QQIIII", xbr, pos)
        pos += 32
        payload = xbr[pos : pos + comp_len]
        pos += comp_len
        raw = zlib.decompress(payload)
        expect(len(raw) == raw_len, f"chunk {ci} inflated len mismatch {len(raw)} != {raw_len}")
        actual_crc = zlib.crc32(raw) & 0xFFFFFFFF
        expect(actual_crc == exp_crc, f"chunk {ci} CRC32 mismatch {actual_crc:#x} != {exp_crc:#x}")
    expect(pos == len(xbr), f".xbreplay trailing bytes: pos={pos} len={len(xbr)}")

    # 2. Independently validate ReplayMod .mcpr ZIP archive via Python zipfile
    mcpr_path = out_dir / "session.mcpr"
    with zipfile.ZipFile(mcpr_path, "r") as zf:
        expect(zf.testzip() is None, "session.mcpr failed zipfile CRC test")
        names = set(zf.namelist())
        expect(
            {"metaData.json", "recording.tmcpr", "recording.tmcpr.crc32", "markers.json"}.issubset(names),
            f"missing .mcpr entries: {names}",
        )
        meta = json.loads(zf.read("metaData.json").decode("utf-8"))
        expect(meta["fileFormat"] == "MCPR", f"bad fileFormat: {meta}")
        expect(meta["fileFormatVersion"] == 14, f"bad fileFormatVersion: {meta}")
        expect(meta["protocol"] == 775, f"bad protocol: {meta}")
        expect(meta["mcversion"] == "26.4", f"bad mcversion: {meta}")
        expect(meta["generator"] == "XBeichen", f"bad generator: {meta}")
        expect(meta["singleplayer"] is False, f"bad singleplayer: {meta}")
        expect(len(meta["players"]) == 2, f"expected 2 player UUIDs in metaData.json: {meta}")

        tmcpr = zf.read("recording.tmcpr")
        crc_txt = zf.read("recording.tmcpr.crc32").decode("utf-8").strip()
        expect(int(crc_txt) == (zlib.crc32(tmcpr) & 0xFFFFFFFF), "recording.tmcpr.crc32 mismatch")

        # Parse [i32_be ts][i32_be len][varint pkt_id][payload]
        frames: list[tuple[int, int, bytes]] = []
        p = 0
        while p < len(tmcpr):
            ts, flen = struct.unpack_from(">ii", tmcpr, p)
            p += 8
            frame = tmcpr[p : p + flen]
            p += flen
            pkt_id, vlen = read_mc_varint(frame, 0)
            frames.append((ts, pkt_id, frame[vlen:]))
        expect(
            frames == [
                (0, 0x2E, b"\xaa\xbb\xcc\xdd"),
                (250, 300, b"\xde\xad\xbe\xef"),
                (750, 0x41, b"\x11\x22\x33"),
            ],
            f"unexpected recording.tmcpr frames: {frames}",
        )

        markers = json.loads(zf.read("markers.json").decode("utf-8"))
        expect(len(markers) == 2 and markers[0]["value"]["name"] == "match_start", f"bad markers: {markers}")

    # 3. Validate rolling-window auto-dump evicted old ticks and retained active roster
    with zipfile.ZipFile(out_dir / "rolling.mcpr", "r") as zf:
        expect(zf.testzip() is None, "rolling.mcpr failed zipfile CRC test")
        rmeta = json.loads(zf.read("metaData.json").decode("utf-8"))
        expect(len(rmeta["players"]) == 1, f"rolling window should keep only active online player: {rmeta}")
        rtmcpr = zf.read("recording.tmcpr")
        rframes = 0
        p = 0
        while p < len(rtmcpr):
            _, flen = struct.unpack_from(">ii", rtmcpr, p)
            p += 8 + flen
            rframes += 1
        expect(1 <= rframes <= 20, f"rolling window expected <=20 recent S2C frames, got {rframes}")

    print(f"  OK: xb_replay ({chunk_count} zlib chunks CRC-verified, .mcpr ZIP + varint stream + rolling dump)")


def verify_datapack_e2e(driver_bin: Path, work_dir: Path) -> None:
    print("[3/4] Verifying xb_datapack (dir + .zip multi-pack load, overrides, tags, macro .mcfunction)...")
    dp_dir = work_dir / "datapacks"
    out_dir = work_dir / "datapack_out"
    out_dir.mkdir(parents=True, exist_ok=True)
    build_datapacks_fixture(dp_dir)

    proc = subprocess.run([str(driver_bin), "datapack", str(dp_dir), str(out_dir)], capture_output=True, text=True)
    expect(proc.returncode == 0, f"datapack driver failed ({proc.returncode}): {proc.stderr}")

    rep: dict[str, Any] = json.loads((out_dir / "datapack_report.json").read_text(encoding="utf-8"))
    summary = rep["summary"]
    expect(summary["enabled"] == ["01_base", "02_override.zip"], f"unexpected enabled packs: {summary}")
    expect("03_disabled.zip" in summary["disabled"], f"03_disabled.zip should be disabled: {summary}")
    expect(rep["load_functions"] == ["demo:init_base", "demo:init_override"], f"bad #minecraft:load: {rep['load_functions']}")
    expect(rep["tick_functions"] == ["demo:tick_base"], f"bad #minecraft:tick: {rep['tick_functions']}")
    expect(
        rep["expanded_greet"] == ["say pre_macro line", "say Welcome Alex to $(not_reexpanded)!"],
        f"unexpected macro expansion: {rep['expanded_greet']}",
    )
    expect(rep["init_base_lines"] == ["say base_init ready"], f"line continuation failed: {rep['init_base_lines']}")
    expect(
        rep["ore_targets"] == ["minecraft:iron_ore", "minecraft:gold_ore", "minecraft:diamond_ore"],
        f"replace:false tag merge failed: {rep['ore_targets']}",
    )
    expect(rep["wiped_items"] == ["minecraft:diamond"], f"replace:true tag wipe failed: {rep['wiped_items']}")
    expect(rep["recipe_result_count"] == 3, f"recipe override failed: {rep['recipe_result_count']}")
    expect(rep["loot_pool_count"] == 1, f"loot table load failed: {rep['loot_pool_count']}")
    expect(rep["predicate_condition"] == "minecraft:time_check", f"predicate load failed: {rep['predicate_condition']}")
    expect(rep["advancement_reward"] == "demo:init_base", f"advancement load failed: {rep['advancement_reward']}")
    expect(rep["diagnostics_count"] >= 2, f"expected >=2 diagnostics (broken.json + incompatible pack), got {rep['diagnostics_count']}")

    print("  OK: xb_datapack (dir+.zip priority override, replace:true/false tags, macro $(var), log-and-skip)")


def verify_png_bytes(png: bytes, expected_w: int, expected_h: int) -> None:
    expect(png[:8] == b"\x89PNG\r\n\x1a\n", "invalid PNG signature")
    pos = 8
    idat = bytearray()
    saw_ihdr = False
    saw_iend = False
    while pos < len(png):
        clen = struct.unpack_from(">I", png, pos)[0]
        ctype = png[pos + 4 : pos + 8]
        cdata = png[pos + 8 : pos + 8 + clen]
        crc_got = struct.unpack_from(">I", png, pos + 8 + clen)[0]
        crc_exp = zlib.crc32(ctype + cdata) & 0xFFFFFFFF
        expect(crc_got == crc_exp, f"PNG chunk {ctype!r} CRC32 mismatch")
        if ctype == b"IHDR":
            w, h, depth, ctype_b, comp, flt, inter = struct.unpack(">IIBBBBB", cdata)
            expect((w, h, depth, ctype_b) == (expected_w, expected_h, 8, 2), f"unexpected IHDR: {(w, h, depth, ctype_b)}")
            saw_ihdr = True
        elif ctype == b"IDAT":
            idat.extend(cdata)
        elif ctype == b"IEND":
            expect(clen == 0, "non-empty IEND chunk")
            saw_iend = True
        pos += 12 + clen
    expect(saw_ihdr and saw_iend and pos == len(png), "incomplete PNG chunk structure")
    raw = zlib.decompress(bytes(idat))
    expect(len(raw) == expected_h * (expected_w * 3 + 1), f"unexpected PNG scanline bytes: {len(raw)}")
    # Confirm map actually contains varied non-black pixels
    rgb_sample = raw[1 : 1 + expected_w * 3]
    expect(any(b != 0 for b in rgb_sample), "PNG top scanline is completely zero")


def verify_seedmap_e2e(seedmap_bin: Path, vanilla_data: Path | None, work_dir: Path) -> None:
    print("[4/4] Verifying apps/xb_seedmap release binary (PNG/PPM/JSON + --structures + --slime + MT determinism)...")
    out_t1 = work_dir / "seedmap_t1"
    out_t4 = work_dir / "seedmap_t4"
    out_ppm = work_dir / "seedmap_ppm"
    out_json = work_dir / "seedmap_json"

    base_args = [
        str(seedmap_bin),
        "--seed", "12345",
        "--radius", "16",
        "--scale", "4",
        "--tile-size", "8",
        "--structures",
        "--slime",
    ]
    if vanilla_data is not None and vanilla_data.exists():
        base_args.extend(["--vanilla-data", str(vanilla_data)])

    p1 = subprocess.run(base_args + ["--format", "png", "--threads", "1", "--out", str(out_t1)], capture_output=True, text=True)
    expect(p1.returncode == 0, f"xb_seedmap threads=1 failed: {p1.stderr}")
    p4 = subprocess.run(base_args + ["--format", "png", "--threads", "4", "--out", str(out_t4)], capture_output=True, text=True)
    expect(p4.returncode == 0, f"xb_seedmap threads=4 failed: {p4.stderr}")

    png1 = (out_t1 / "seedmap.png").read_bytes()
    png4 = (out_t4 / "seedmap.png").read_bytes()
    expect(png1 == png4, "PNG output differs between --threads 1 and --threads 4!")
    expect((out_t1 / "structures.json").read_bytes() == (out_t4 / "structures.json").read_bytes(), "structures.json differs across thread counts!")
    expect((out_t1 / "manifest.json").read_bytes() == (out_t4 / "manifest.json").read_bytes(), "manifest.json differs across thread counts!")

    expected_dim = (16 * 2 + 1) * 4  # 33 chunks * 4 px/chunk = 132
    verify_png_bytes(png1, expected_dim, expected_dim)

    manifest = json.loads((out_t1 / "manifest.json").read_text(encoding="utf-8"))
    expect(manifest["seed"] == 12345, f"unexpected seed in manifest: {manifest}")
    expect(manifest["width"] == expected_dim and manifest["height"] == expected_dim, f"unexpected dims: {manifest}")
    if vanilla_data is not None and vanilla_data.exists():
        expect(manifest["vanilla_data_loaded"] is True, f"vanilla_data not loaded: {manifest}")
        expect(manifest["noise_param_count"] > 0, f"noise_param_count=0: {manifest}")

    # Cross-check slime chunks against independent Python Vanilla Java LCG oracle!
    expected_slime = [
        {"chunk_x": cx, "chunk_z": cz}
        for cz in range(-16, 17)
        for cx in range(-16, 17)
        if java_slime_chunk(12345, cx, cz)
    ]
    got_slime = manifest["slime_chunks"]
    expect(got_slime == expected_slime, f"slime_chunks mismatch: got {len(got_slime)} vs expected {len(expected_slime)}")

    # Verify structures.json sorted & valid
    structures = json.loads((out_t1 / "structures.json").read_text(encoding="utf-8"))
    expect(isinstance(structures, list) and len(structures) > 0, f"expected predicted structures within radius=16: {structures}")
    for i in range(1, len(structures)):
        a, b = structures[i - 1], structures[i]
        expect(
            (a["kind"], a["chunk_x"], a["chunk_z"]) <= (b["kind"], b["chunk_x"], b["chunk_z"]),
            f"structures.json not deterministically sorted at {i}: {a} > {b}",
        )

    # PPM P6 verification
    pp = subprocess.run(base_args + ["--format", "ppm", "--threads", "2", "--out", str(out_ppm)], capture_output=True, text=True)
    expect(pp.returncode == 0, f"xb_seedmap ppm failed: {pp.stderr}")
    ppm_bytes = (out_ppm / "seedmap.ppm").read_bytes()
    ppm_hdr = f"P6\n{expected_dim} {expected_dim}\n255\n".encode("ascii")
    expect(ppm_bytes.startswith(ppm_hdr), "PPM header mismatch")
    expect(len(ppm_bytes) == len(ppm_hdr) + expected_dim * expected_dim * 3, "PPM payload length mismatch")

    # JSON output verification
    pj = subprocess.run(base_args + ["--format", "json", "--threads", "2", "--out", str(out_json)], capture_output=True, text=True)
    expect(pj.returncode == 0, f"xb_seedmap json failed: {pj.stderr}")
    sm_json = json.loads((out_json / "seedmap.json").read_text(encoding="utf-8"))
    expect(len(sm_json["biomes"]) == expected_dim * expected_dim, "seedmap.json biomes grid length mismatch")
    expect(len(sm_json["heights"]) == expected_dim * expected_dim, "seedmap.json heights grid length mismatch")
    expect(sm_json["structures"] == structures, "seedmap.json structures mismatch structures.json")

    print(
        f"  OK: xb_seedmap ({expected_dim}x{expected_dim} PNG/PPM/JSON bit-identical 1T==4T, "
        f"{len(got_slime)} Vanilla slime chunks matched, {len(structures)} structures)"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="XBeichen ops & ecosystem end-to-end verification suite")
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--seedmap-bin", type=Path, default=None, help="Prebuilt release xb_seedmap binary")
    parser.add_argument(
        "--vanilla-data",
        type=Path,
        default=DEFAULT_VANILLA_DATA if DEFAULT_VANILLA_DATA.exists() else None,
        help="Optional vanilla-data directory for xb_seedmap validation",
    )
    args = parser.parse_args()

    repo_root = args.repo_root.resolve()
    with tempfile.TemporaryDirectory(prefix="xb_ops_e2e_") as td_str:
        work_dir = Path(td_str)
        blood_db = work_dir / "blood_db"

        seedmap_bin = args.seedmap_bin
        if seedmap_bin is None:
            print("Building --release apps/xb_seedmap...")
            seedmap_bin = work_dir / "xb_seedmap_release"
            env = os.environ.copy()
            env["BLOOD_DB"] = str(blood_db)
            proc = subprocess.run(
                ["blood", "build", "--release", "xb_seedmap.main", "-o", str(seedmap_bin)],
                cwd=str(repo_root),
                env=env,
                capture_output=True,
                text=True,
            )
            if proc.returncode != 0:
                fail(f"failed to build xb_seedmap release binary:\n{proc.stdout}\n{proc.stderr}")

        driver_bin = build_e2e_driver(repo_root, work_dir, work_dir / "driver_db")
        verify_profiler_e2e(driver_bin, work_dir)
        verify_replay_e2e(driver_bin, work_dir)
        verify_datapack_e2e(driver_bin, work_dir)
        verify_seedmap_e2e(seedmap_bin, args.vanilla_data, work_dir)

    print("ALL 4 OPS & ECOSYSTEM E2E SUITES PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
