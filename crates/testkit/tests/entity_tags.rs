//! `EntitySelector`'s `tag` argument (`EntitySelectorOptions`):
//! `/kill @e[tag=…]` removes exactly the entities whose scoreboard tags
//! match, which is the cleanup the live villager smoke relies on
//! (`summon … {Tags:["smoke"]}` + `kill @e[type=minecraft:villager,tag=smoke]`).
//!
//! Vanilla semantics (`EntitySelectorOptions`):
//! `tag=<name>` matches containment, `tag=!<name>` negates it, an empty name
//! (`tag=`) matches entities without tags and `tag=!` any tagged one; a bare `tag` is an error.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Killer";

/// Entity ids of the overworld store, natural spawns included.
fn ids(server: &beichen_server::Server) -> Vec<i32> {
    server.overworld().entities.iter().map(|e| e.eid).collect()
}

/// The entity of `ty` (with `tag`, when given) that the summon since `before` made. A command's summon is in the store
/// at once and no tick runs before this lookup, so a natural spawn cannot be the one found.
fn summoned(server: &beichen_server::Server, before: &[i32], ty: &str, tag: Option<&str>) -> i32 {
    server
        .overworld()
        .entities
        .iter()
        .find(|e| {
            !before.contains(&e.eid)
                && !e.removed
                && e.kind.type_name() == ty
                && tag.is_none_or(|t| e.tags.iter().any(|x| x == t))
        })
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("no {ty} spawned by the summon"))
}

/// How many of `eids` are still alive: in the store, not removed, and not a mob that is dying (dead-but-animating mobs
/// still sit in the store until their 20-tick death completes).
fn alive(server: &beichen_server::Server, eids: &[i32]) -> usize {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            if e.removed || !eids.contains(&e.eid) {
                return false;
            }
            match &e.data {
                beichen_player::entity::store::EntData::Mob(mob) => !mob.living.dead,
                _ => true,
            }
        })
        .count()
}

/// The tag lists of the live entities among `eids`, in store order.
fn tags_of(server: &beichen_server::Server, eids: &[i32]) -> Vec<Vec<String>> {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && eids.contains(&e.eid))
        .map(|e| e.tags.clone())
        .collect()
}

#[test]
fn kill_with_a_tag_selector_spares_untagged_entities() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // Only the entities this test summons are counted: a natural spawn (chunk generation puts cows on the grass) would
    // otherwise join the count, as it did once under load ("cow up" left 2, right 1).
    let before = ids(&srv.server);
    srv.cmd("summon minecraft:villager 2 201 0 {NoAI:1b,Tags:[\"smoke\"]}");
    let smoke = summoned(&srv.server, &before, "minecraft:villager", Some("smoke"));
    let before = ids(&srv.server);
    srv.cmd("summon minecraft:villager 3 201 0 {NoAI:1b,Tags:[\"keep\"]}");
    let keep = summoned(&srv.server, &before, "minecraft:villager", Some("keep"));
    let before = ids(&srv.server);
    srv.cmd("summon minecraft:cow 4 201 0 {NoAI:1b}");
    let cow = summoned(&srv.server, &before, "minecraft:cow", None);
    srv.tick_n(2);
    assert_eq!(alive(&srv.server, &[smoke, keep]), 2, "two villagers up");
    assert_eq!(alive(&srv.server, &[cow]), 1, "cow up");
    assert_eq!(
        tags_of(&srv.server, &[smoke, keep]),
        vec![vec!["smoke".to_string()], vec!["keep".to_string()]],
        "summon keeps Tags"
    );

    // `tag=smoke`: only the smoke villager dies.
    let out = srv.cmd("kill @e[type=minecraft:villager,tag=smoke]");
    srv.tick_n(2);
    assert!(!out.contains("Unsupported selector key"), "tag parses: {out}");
    assert_eq!(alive(&srv.server, &[keep]), 1, "one villager left: {out}");
    assert_eq!(alive(&srv.server, &[cow]), 1, "the untagged cow is untouched");

    // `tag=!smoke`: the survivor (tagged `keep`) matches; the cow does not.
    let out = srv.cmd("kill @e[type=minecraft:villager,tag=!smoke]");
    srv.tick_n(2);
    assert!(!out.contains("Unsupported selector key"), "negated tag parses: {out}");
    assert_eq!(alive(&srv.server, &[keep]), 0, "the kept villager died");
    assert_eq!(alive(&srv.server, &[cow]), 1, "untagged types stay out of `type`");

    // `tag=` (empty value, not inverted): entities with no tags at all. A bare `tag` has no `=`
    // and is rejected (`EntitySelectorParser.parseOptions`, `ERROR_EXPECTED_OPTION_VALUE`).
    let out = srv.cmd("kill @e[type=minecraft:cow,tag=]");
    srv.tick_n(2);
    assert!(!out.contains("Unsupported selector key"), "bare tag parses: {out}");
    assert_eq!(alive(&srv.server, &[cow]), 0, "the untagged cow died");
}
