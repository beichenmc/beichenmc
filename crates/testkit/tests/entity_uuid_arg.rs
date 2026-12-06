//! The bare-UUID entity argument — `EntitySelectorParser.parseNameOrUUID`
//! (`EntitySelectorParser`).
//!
//! A bare argument is tried as a UUID first (`UUID.fromString`), and only then
//! as a player name. The UUID form sets `includesEntities = true`, so it
//! targets ANY loaded entity, not just a player, and `maxResults = 1`. That is
//! why `/tag 1a2b…-… add x`, `/tp <uuid> …`, `/kill <uuid>`,
//! `/data get entity <uuid>` and `/execute as <uuid>` all work on a mob in
//! vanilla. When no loaded entity carries the UUID the command fails with
//! `argument.entity.notfound.entity` ("No entity was found").
//!
//! A parse failure is NOT an error: it falls through to the player-name
//! branch, which is why `parse_uuid` only accepts the canonical 36-character
//! form (a 1..16 char `[A-Za-z0-9_]` name can never collide with it).

use beichen_testkit::TestServer;

const N: &str = "UuidCmd";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// A summoned mob and its UUID as the command text the player would type.
fn zombie(srv: &mut TestServer, x: f64) -> (i32, String) {
    let eid = srv.summon_eid("minecraft:zombie", x, 201.0, 0.5, "{NoAI:1b}");
    let uuid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .map(|e| e.uuid)
        .expect("the zombie is in the store");
    (eid, uuid.to_string())
}

#[test]
fn a_bare_uuid_targets_a_mob_in_every_entity_command() {
    let mut srv = boot();
    let (eid, uuid) = zombie(&mut srv, 2.5);

    // `/tag <uuid> add <name>` — `TagCommand` takes `EntityArgument.entities()`.
    let out = srv.cmd(&format!("tag {uuid} add probe"));
    assert!(!out.contains("No entity") && !out.contains("failed"), "tag by uuid: {out}");
    assert!(
        srv.server.overworld().entities.iter().any(|e| e.eid == eid && e.tags.iter().any(|t| t == "probe")),
        "the tag landed on the mob named by its uuid"
    );

    // `/tp <uuid> <location>` — `TeleportCommand`'s targets argument.
    let out = srv.cmd(&format!("tp {uuid} 5.5 201.0 0.5"));
    assert!(!out.contains("No entity"), "tp by uuid: {out}");
    srv.tick_n(2);
    let pos = srv.server.overworld().entities.iter().find(|e| e.eid == eid).map(|e| e.pos);
    assert_eq!(pos.map(|p| (p.x, p.z)), Some((5.5, 0.5)), "the mob actually teleported");

    // `/data get entity <uuid>` — `DataCommands`' single-entity argument.
    // `data get` answers with the VALUE (`Zombie has the following entity data:
    // [...]`), not with the queried path, so the check is that it resolved an
    // entity and read the coordinate list rather than erroring.
    let out = srv.cmd(&format!("data get entity {uuid} Pos"));
    assert!(
        out.contains("has the following entity data") && out.contains('['),
        "data get by uuid: {out}"
    );

    // `/execute as <uuid>` — the executor argument. Inside the executor a mob
    // IS `@s`, which a player-name argument could never produce.
    let out = srv.cmd(&format!("execute as {uuid} run data get entity @s Pos"));
    assert!(
        out.contains("has the following entity data") && out.contains('['),
        "execute as by uuid: {out}"
    );

    // `/kill <uuid>` — last, because it removes the subject.
    let out = srv.cmd(&format!("kill {uuid}"));
    assert!(!out.contains("No entity"), "kill by uuid: {out}");
    srv.tick_n(2);
    // A dead mob stays in the store for its death animation, so the evidence is
    // its state, not its absence (`mob_death_drops` asserts the same way).
    let dead = srv.server.entity_of(eid).is_none_or(|e| {
        e.removed
            || matches!(&e.data, beichen_server::entity::store::EntData::Mob(m) if m.living.dead || m.living.health <= 0.0)
    });
    assert!(dead, "the mob died");
}

#[test]
fn an_unknown_uuid_is_the_vanilla_no_entity_error() {
    let mut srv = boot();
    // A well-formed UUID that nothing in the world carries.
    let ghost = "00000000-0000-4000-8000-000000000001";
    for line in [
        format!("tag {ghost} add x"),
        format!("tp {ghost} 0 201 0"),
        format!("kill {ghost}"),
        format!("data get entity {ghost} Pos"),
    ] {
        let out = srv.cmd(&line);
        assert_eq!(
            out, "No entity was found",
            "`{line}` must fail with argument.entity.notfound.entity, not the player error"
        );
    }
    // `execute as` reads its targets with `getOptionalEntities`
    // (`ExecuteCommand`): no match is an empty fork, not an error.
    let out = srv.cmd(&format!("execute as {ghost} run data get entity @s Pos"));
    assert_eq!(out, "", "an empty `as` fork runs nothing and says nothing");
}

#[test]
fn a_non_uuid_word_still_resolves_as_a_player_name() {
    let mut srv = boot();
    let _c = beichen_testkit::FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tick_n(2);
    // The player-name branch is untouched: a 16-char-or-shorter word is a name.
    let out = srv.cmd(&format!("tag {N} add named"));
    assert!(!out.contains("No entity"), "tag by name: {out}");
    // A malformed uuid-shaped word is a NAME; no such player leaves `entities()` empty, which is
    // `NO_ENTITIES_FOUND` (vanilla 26.2 `tag Nobody add x`, 2026-10-25).
    let out = srv.cmd("tag not-a-uuid-add add x");
    assert_eq!(out, "No entity was found", "a non-UUID word takes the player-name branch");
}
