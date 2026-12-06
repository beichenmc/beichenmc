//! `/give` with item components must match vanilla's codec strictness.
//!
//! `ItemEnchantments.CODEC` is `Codec.unboundedMap(Enchantment.CODEC,
//! LEVEL_CODEC)` with `LEVEL_CODEC = Codec.intRange(1, 255)`
//! (`ItemEnchantments`): a FLAT `{ "id": level }` map.
//!
//! Vanilla's `/give` on 26.2 rejects the wrapper spelling:
//!
//! ```text
//! give Bot minecraft:diamond_sword[minecraft:enchantments={levels:{"minecraft:knockback":2}}] 1
//! -> Malformed 'minecraft:enchantments' component: 'Not a number; Failed to
//!    get element minecraft:levels missed input: {levels:{…}}'
//! ```
//!
//! while `enchantments={"minecraft:knockback":2}` succeeds. Ours used to accept
//! both: the parser unwrapped a `levels` compound when present and otherwise
//! treated the whole tag as the map, so the invalid form created a knockback-II
//! sword. That is the `kb_enchant` row of `tools/azalea-bots` reading 7.0
//! damage and an enchanted knockback on our server where the oracle gave 1.0
//! and the plain 0.4.
//!
//! The assertions are behavioural: a rejected `/give` must leave the inventory
//! untouched, and an accepted one must land the stack.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "GiveC";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd(&format!("clear {N}"));
    (srv, c)
}

/// Does the bot hold a diamond sword after the command?
fn gave_sword(srv: &mut TestServer, give: &str) -> bool {
    srv.cmd(&format!("clear {N}"));
    let reply = srv.cmd(&format!("give {N} {give}"));
    // A rejected argument never reaches the give body, so the reply is the
    // parse error rather than the success line.
    let accepted = reply.contains("Gave") || reply.contains("gave");
    if !accepted {
        return false;
    }
    srv.count_item(N, "diamond_sword") > 0
}

#[test]
fn flat_enchantment_map_is_accepted() {
    let (mut srv, _c) = boot();
    assert!(
        gave_sword(
            &mut srv,
            r#"minecraft:diamond_sword[minecraft:enchantments={"minecraft:knockback":2}] 1"#
        ),
        "vanilla accepts a flat id -> level map (`ItemEnchantments.CODEC`)"
    );
    assert!(
        gave_sword(
            &mut srv,
            r#"minecraft:diamond_sword[enchantments={"minecraft:knockback":2}] 1"#
        ),
        "the `minecraft:` prefix on the component name is optional"
    );
}

#[test]
fn levels_wrapper_is_rejected_like_vanilla() {
    let (mut srv, _c) = boot();
    for bad in [
        r#"minecraft:diamond_sword[minecraft:enchantments={levels:{"minecraft:knockback":2}}] 1"#,
        r#"minecraft:diamond_sword[enchantments={levels:{"minecraft:knockback":2}}] 1"#,
        r#"minecraft:diamond_sword[minecraft:enchantments={levels:{"minecraft:knockback":2},show_in_tooltip:true}] 1"#,
    ] {
        assert!(
            !gave_sword(&mut srv, bad),
            "vanilla rejects the `levels` wrapper ({bad}); ours must too"
        );
    }
}

#[test]
fn enchantment_level_must_be_in_range() {
    let (mut srv, _c) = boot();
    // `Codec.intRange(1, 255)`.
    for bad in [
        r#"minecraft:diamond_sword[enchantments={"minecraft:knockback":0}] 1"#,
        r#"minecraft:diamond_sword[enchantments={"minecraft:knockback":256}] 1"#,
    ] {
        assert!(
            !gave_sword(&mut srv, bad),
            "level outside 1..=255 must be rejected ({bad})"
        );
    }
    assert!(
        gave_sword(
            &mut srv,
            r#"minecraft:diamond_sword[enchantments={"minecraft:knockback":255}] 1"#
        ),
        "level 255 is the inclusive upper bound and must be accepted"
    );
}

/// A non-numeric level is a codec error, not a silently-defaulted 0.
#[test]
fn non_numeric_level_is_rejected() {
    let (mut srv, _c) = boot();
    assert!(
        !gave_sword(
            &mut srv,
            r#"minecraft:diamond_sword[enchantments={"minecraft:knockback":"two"}] 1"#
        ),
        "a string level must fail the int codec"
    );
}
