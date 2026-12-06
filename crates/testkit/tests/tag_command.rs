//! `/tag` through the server (`TagCommand`): `add`/`remove`/`list` over an entity
//! argument, the 1024-tag cap of `Entity.addTag` (`Entity`), and player tags living
//! in the player data `Tags` list (`Entity, 1918-1920`).

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "TagAlex";
const BOB: &str = "TagBob";

fn tags_of(srv: &TestServer, name: &str) -> Vec<String> {
    srv.player(name).tags.clone()
}

#[test]
fn add_remove_and_list_on_a_player() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // `list` of an untagged player: `RESPONSE_NO_TAGS` (`TagCommand`) has no `onZero`, and the
    // reply counts non-zero targets (`CommandResponseTracker`), so the multiple form names 0 entities.
    let out = srv.cmd(&format!("tag {ALEX} list"));
    assert!(out.contains("There are no tags on the 0 entities"), "{out}");

    // `add` (`TagCommand.addTag`).
    let out = srv.cmd(&format!("tag {ALEX} add engineer"));
    assert!(out.contains(&format!("Added tag 'engineer' to {ALEX}")), "{out}");
    assert_eq!(tags_of(&srv, ALEX), vec!["engineer".to_string()]);

    // A tag already present is refused (`commands.tag.add.failed`).
    let out = srv.cmd(&format!("tag {ALEX} add engineer"));
    assert!(
        out.contains("Target either already has the tag or has too many tags"),
        "{out}"
    );

    srv.cmd(&format!("tag {ALEX} add builder"));
    let out = srv.cmd(&format!("tag {ALEX} list"));
    assert!(out.contains(&format!("{ALEX} has 2 tag(s): builder, engineer")), "{out}");

    // `remove` (`TagCommand.removeTag`), then again (`commands.tag.remove.failed`).
    let out = srv.cmd(&format!("tag {ALEX} remove builder"));
    assert!(out.contains(&format!("Removed tag 'builder' from {ALEX}")), "{out}");
    assert_eq!(tags_of(&srv, ALEX), vec!["engineer".to_string()]);
    let out = srv.cmd(&format!("tag {ALEX} remove builder"));
    assert!(out.contains("Target does not have this tag"), "{out}");
}

#[test]
fn multiple_targets_use_the_plural_keys() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    let mut b = FakeClient::connect(&mut srv, BOB);
    srv.tp(BOB, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    b.sync(&mut srv, 4);

    // `@a` matches both (`EntityArgument.entities()`), so the reply is the multiple form.
    let out = srv.cmd("tag @a add crew");
    assert!(out.contains("Added tag 'crew' to 2 entities"), "{out}");
    assert_eq!(tags_of(&srv, ALEX), vec!["crew".to_string()]);
    assert_eq!(tags_of(&srv, BOB), vec!["crew".to_string()]);

    // Only the targets that took the tag count (`TagCommand.addTag`): BOB already has it, so single.
    srv.cmd(&format!("tag {ALEX} remove crew"));
    let out = srv.cmd("tag @a add crew");
    assert!(out.contains(&format!("Added tag 'crew' to {ALEX}")), "{out}");

    // `list` over several targets is the union (`TagCommand.listTags`).
    srv.cmd(&format!("tag {BOB} add pilot"));
    let out = srv.cmd("tag @a list");
    assert!(out.contains("The 2 entities have 2 total tag(s): crew, pilot"), "{out}");

    let out = srv.cmd("tag @a remove crew");
    assert!(out.contains("Removed tag 'crew' from 2 entities"), "{out}");
    assert!(tags_of(&srv, ALEX).is_empty());

    // Nothing left to list (`commands.tag.list.multiple.empty`).
    srv.cmd(&format!("tag {BOB} remove pilot"));
    let out = srv.cmd("tag @a list");
    // Nothing left: the NON_ZERO count is 0, so the multiple form names 0 entities (`RESPONSE_NO_TAGS`).
    assert!(out.contains("There are no tags on the 0 entities"), "{out}");
}

#[test]
fn a_mob_carries_the_same_tags_and_the_selector_sees_them() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    srv.cmd("summon minecraft:villager 2 201 0 {NoAI:1b}");
    srv.tick_n(2);
    let out = srv.cmd("tag @e[type=minecraft:villager,limit=1] add smoke");
    // A non-player target names itself by its display name (`Entity.getDisplayName`).
    assert!(out.contains("Added tag 'smoke'"), "{out}");

    // The `tag=` selector reads the new tag (`EntitySelectorOptions`).
    let out = srv.cmd("kill @e[type=minecraft:villager,tag=smoke]");
    assert!(!out.contains("Unsupported selector key"), "{out}");
    srv.tick_n(2);
    // A dead mob animates for 20 ticks before it leaves the store (the `entity_tags` wait).
    let alive = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            if e.removed || e.kind.type_name() != "minecraft:villager" {
                return false;
            }
            match &e.data {
                beichen_player::entity::store::EntData::Mob(mob) => !mob.living.dead,
                _ => true,
            }
        })
        .count();
    assert_eq!(alive, 0, "the tagged villager died");
}

#[test]
fn player_tags_survive_a_save() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd(&format!("tag {ALEX} add keeper"));
    // `save-all flush` blocks until the queued writes are on disk (`SaveAllCommand`).
    srv.cmd("save-all flush");

    // `Tags` in `playerdata/<uuid>.dat` (`Entity`).
    let dir = srv.server.overworld().world.dir.clone();
    let uuid = srv.player(ALEX).identity.uuid;
    let pd = beichen_world::playerdata::read_player_data(&dir, &uuid);
    let tags: Vec<String> = pd
        .root
        .get_list("Tags")
        .map(|l| l.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    assert_eq!(tags, vec!["keeper".to_string()]);
}
