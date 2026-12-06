//! `execute summon <entity>` (`ExecuteCommand`, `spawnEntityAndRedirect`): the entity is created at
//! the source position (`SummonCommand.createEntity`), and the rest of the chain runs with it as the executor.

use beichen_testkit::TestServer;

fn objective_exists(srv: &TestServer, name: &str) -> bool {
    srv.server.players.scoreboard.objective(name).is_some()
}

#[test]
fn summon_makes_the_new_entity_the_executor_of_the_tail() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("execute summon minecraft:zombie run tag @s add sumz");
    // The tail ran with the zombie as `@s`: the tag is on the zombie.
    srv.cmd("execute if entity @e[type=minecraft:zombie,tag=sumz] run scoreboard objectives add found dummy");
    assert!(objective_exists(&srv, "found"), "the new zombie is the tail's executor");
}

#[test]
fn summon_of_a_projectile_type_spawns_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("execute summon minecraft:arrow run tag @s add sumarrow");
    srv.cmd("execute if entity @e[type=minecraft:arrow,tag=sumarrow] run scoreboard objectives add arrow dummy");
    assert!(objective_exists(&srv, "arrow"));
}

#[test]
fn the_canonical_ids_of_the_debug_aliases_summon() {
    let mut srv = TestServer::new().expect("boot");
    // `SummonCommand` resolves the registry id; `orb`/`xp` and `firework` are only aliases of these arms.
    assert!(srv.cmd("summon minecraft:experience_orb 0 201 0").starts_with("Summoned"));
    assert!(srv.cmd("summon minecraft:firework_rocket 0 201 0").starts_with("Summoned"));
}

#[test]
fn an_unknown_entity_type_is_refused_before_anything_spawns() {
    let mut srv = TestServer::new().expect("boot");
    // `ResourceArgument` over `entity_type`: `argument.resource.not_found`, read at parse time (the id's end, cursor 29),
    // so the RCON text carries the input context (`CommandSyntaxException.getContext`).
    assert_eq!(
        srv.cmd("execute summon minecraft:nope run say hi"),
        "Can't find element 'minecraft:nope' of type 'minecraft:entity_type'...craft:nope run say hi<--[HERE]"
    );
}

/// `/summon <entity> <x> <y> <z>` takes `Vec3Argument.vec3()`
/// (`SummonCommand`), so a coordinate written without a decimal
/// gets the x/z centre correction and y stays raw (`WorldCoordinate`,
/// `WorldCoordinates`). Both the bare and the `<nbt>` node read it
/// — the NBT branch is a separate handler.
#[test]
fn summon_integer_coordinates_are_centre_corrected_on_x_and_z() {
    let mut srv = TestServer::new().expect("boot");

    /// Run one `/summon` line and return the new entity's feet position.
    fn summon_feet(srv: &mut TestServer, line: &str) -> mc_data::math::Vec3 {
        let before: std::collections::HashSet<i32> =
            srv.server.overworld().entities.iter().map(|e| e.eid).collect();
        let out = srv.cmd(line);
        assert!(out.starts_with("Summoned"), "{line} failed: {out}");
        srv.server
            .overworld()
            .entities
            .iter()
            .find(|e| !before.contains(&e.eid))
            .expect("summoned entity in the store")
            .feet_pos()
    }

    let bare = summon_feet(&mut srv, "summon minecraft:zombie 2 64 2");
    assert_eq!((bare.x, bare.y, bare.z), (2.5, 64.0, 2.5), "bare pos is centre-corrected on x/z only");

    let nbt = summon_feet(&mut srv, "summon minecraft:zombie 6 64 6 {NoAI:1b}");
    assert_eq!((nbt.x, nbt.y, nbt.z), (6.5, 64.0, 6.5), "the NBT node takes the same Vec3 read");

    let written = summon_feet(&mut srv, "summon minecraft:zombie 10.0 64.0 10.25");
    assert_eq!(
        (written.x, written.y, written.z),
        (10.0, 64.0, 10.25),
        "a written decimal is not centre-corrected"
    );
}

/// The testkit's `summon*` and `tp` helpers write every coordinate as a
/// decimal token (`beichen_testkit::coord`), so the `f64` a test passes IS the
/// position the command uses. Without the decimal, vanilla reads the token as
/// a block coordinate and adds 0.5 on x/z (`WorldCoordinate`, the
/// rule pinned by the test above), so a helper call with an integral `2.0`
/// used to land the entity at 2.5 — the helper and the command disagreed.
#[test]
fn helper_coordinates_are_the_exact_double_the_test_passed() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = beichen_testkit::FakeClient::connect(&mut srv, "ExactBot");

    let zid = srv.summon_plain("minecraft:zombie", 2.0, 201.0, 3.0);
    let feet = srv.server.entity_of(zid).expect("zombie").feet_pos();
    assert_eq!(
        (feet.x, feet.y, feet.z),
        (2.0, 201.0, 3.0),
        "an integral f64 is not centre-corrected"
    );

    let fid = srv.summon_plain("minecraft:zombie", -3.5, 201.0, 0.25);
    let feet = srv.server.entity_of(fid).expect("zombie").feet_pos();
    assert_eq!(
        (feet.x, feet.y, feet.z),
        (-3.5, 201.0, 0.25),
        "fractional coordinates pass through unchanged"
    );

    // The bare `summon` helper is a separate format site from `summon_eid`.
    let sid = srv.summon("minecraft:zombie", 4.0, 201.0, -2.0, "{}");
    let feet = srv.server.entity_of(sid).expect("zombie").feet_pos();
    assert_eq!(
        (feet.x, feet.y, feet.z),
        (4.0, 201.0, -2.0),
        "`summon` writes the same decimal tokens"
    );

    srv.tp("ExactBot", 5.0, 201.0, 4.0);
    let pos = srv.player("ExactBot").pos;
    assert_eq!(
        (pos.x, pos.y, pos.z),
        (5.0, 201.0, 4.0),
        "the tp helper writes the same decimal tokens"
    );
}
