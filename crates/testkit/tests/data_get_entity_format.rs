//! `/data get entity <selector> <path>` on a non-player entity prints the
//! entity's `Pos`/`Motion` lists exactly as vanilla does: `DataCommands.getData`
//! → `EntityDataAccessor.getPrintSuccess(Tag)` → `NbtUtils.toPrettyComponent`
//! (`TextComponentTagVisitor` with an empty indentation), where each double is
//! `String.valueOf(double)` plus the `d` suffix (`TextComponentTagVisitor:
//! 85-97`, `DataCommands`, `EntityDataAccessor`).
//!
//! The expected strings below were captured from the vanilla oracle (26.2,
//! JDK 25) with `summon minecraft:arrow 0.5 210 0.5 {Tags:["cap"],Motion:[…]}`
//! and `data get entity @e[tag=cap,limit=1] Motion`. Java's `Double.toString`
//! switches to `d.dddE<n>` below 1e-3 and from 1e7 on, always keeps a decimal
//! point in the mantissa, and prints the exact `-0.0` sign only for values the
//! NBT layer keeps (`DoubleTag.valueOf` folds `-0.0` into `ZERO`).

use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv
}

/// Summon an arrow with the given NBT and read back one list field.
fn get(srv: &mut TestServer, nbt: &str, field: &str) -> String {
    srv.cmd("kill @e[tag=cap]");
    let out = srv.cmd(&format!("summon minecraft:arrow 0.5 210 0.5 {{Tags:[\"cap\"],{nbt}}}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.cmd(&format!("data get entity @e[tag=cap,limit=1] {field}"))
}

#[test]
fn motion_prints_java_double_strings() {
    let mut srv = boot();
    // Small magnitudes switch to scientific below 1e-3, with `.0` in the mantissa.
    let out = get(&mut srv, "Motion:[1.0E-5,0.0001,-0.0]", "Motion");
    assert_eq!(out, "Arrow has the following entity data: [1.0E-5d, 1.0E-4d, 0.0d]");

    // 1e-3 itself is still plain; just below it is scientific.
    let out = get(&mut srv, "Motion:[9.999999E-4,0.001,1.0E-3]", "Motion");
    assert_eq!(out, "Arrow has the following entity data: [9.999999E-4d, 0.001d, 0.001d]");

    let out = get(&mut srv, "Motion:[0.0123456789,1.5E-7,-4.5E-6]", "Motion");
    assert_eq!(out, "Arrow has the following entity data: [0.0123456789d, 1.5E-7d, -4.5E-6d]");

    // Shortest round-trip digits, with the last digit as Java rounds it.
    let out = get(&mut srv, "Motion:[5.0,-9.25,0.0]", "Motion");
    assert_eq!(out, "Arrow has the following entity data: [5.0d, -9.25d, 0.0d]");
    let out = get(&mut srv, "Motion:[1.2345678901234567,0.30000000000000004,9.999999999999998]", "Motion");
    assert_eq!(
        out,
        "Arrow has the following entity data: [1.2345678901234567d, 0.30000000000000004d, 9.999999999999998d]"
    );
}

#[test]
fn pos_prints_the_block_centred_feet_position() {
    let mut srv = boot();
    // `Vec3Argument` centres integer coordinates (`x.5`), and `Pos` is the feet.
    let out = get(&mut srv, "Motion:[0.0,0.0,0.0]", "Pos");
    assert_eq!(out, "Arrow has the following entity data: [0.5d, 210.0d, 0.5d]");
}

#[test]
fn values_at_and_above_1e7_switch_to_scientific() {
    // Oracle: `data merge storage minecraft:fmt {v:12345678.5d}` then
    // `data get storage minecraft:fmt v` → `1.23456785E7d`. Position-sized
    // doubles print through the same `TextComponentTagVisitor` path.
    let mut srv = boot();
    srv.cmd("data merge storage minecraft:fmt {v:12345678.5d}");
    let out = srv.cmd("data get storage minecraft:fmt v");
    assert_eq!(out, "Storage minecraft:fmt has the following contents: 1.23456785E7d");
}
