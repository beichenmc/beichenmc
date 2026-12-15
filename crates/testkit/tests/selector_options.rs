//! `EntitySelector` options end to end:
//! the datapack `predicate=` option plus
//! team, name, gamemode, nbt, scores, advancements, level, rotations and
//! limit/sort, each observed through a command that echoes the selector size.

use std::fs;
use std::path::Path;

use beichen_testkit::{FakeClient, TestServer};

fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"selector test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, body).expect("file");
    }
}

/// Reset `names` to distinct homes, move the selector's single match to the
/// probe spot, and report which name ended up there.
fn selected_player(srv: &mut TestServer, names: &[&str], selector: &str) -> String {
    for (i, name) in names.iter().enumerate() {
        let x = if i == 0 { 2.5 } else { 40.5 };
        srv.tp(name, x, 201.0, 0.5);
    }
    srv.tick_n(1);
    // The probe is inside the loaded platform area, at a y no home uses.
    let out = srv.cmd(&format!("tp {selector} 0 190 0"));
    assert!(!out.is_empty() && !out.contains("No entity"), "selector {selector} matched nothing: {out}");
    srv.tick_n(1);
    let mut at_probe = Vec::new();
    for name in names {
        let pos = srv.cmd(&format!("data get entity {name} Pos"));
        if pos.contains("190.0") {
            at_probe.push(*name);
        }
    }
    assert_eq!(at_probe.len(), 1, "{selector} selected {at_probe:?}");
    at_probe[0].to_string()
}

/// Whether `selector` matched anything: the `tp` reply is empty on no match
/// (`argument.entity.notfound.entity` = "No entity was found",
/// `EntityArgument`; the reply is verbose-only otherwise).
fn matched(srv: &mut TestServer, selector: &str) -> bool {
    let out = srv.cmd(&format!("tp {selector} 20 201 20"));
    !out.is_empty() && !out.contains("No entity")
}

#[test]
fn predicate_option_reads_the_datapack_registry() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "preds",
        &[
            (
                "data/test/predicate/is_zombie.json",
                r#"{"condition":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:entity_type":"minecraft:zombie"}}"#,
            ),
            (
                "data/test/predicate/is_creeper.json",
                r#"{"condition":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:entity_type":"minecraft:creeper"}}"#,
            ),
        ],
    );
    srv.cmd("reload");
    assert!(srv.server.core.predicates.get(&"test:is_zombie".parse().expect("id")).is_some(), "predicate not loaded");

    let _near = FakeClient::connect(&mut srv, "PredNear");
    srv.tp("PredNear", 2.5, 201.0, 0.5);
    srv.tick_n(3);
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5 {PersistenceRequired:1b,NoAI:1b}");
    assert!(out.contains("Summoned"), "summon: {out}");
    srv.tick_n(1);
    // Outside BAND (x 0..20, z 0..20), so the scoped `is_creeper` check below
    // still selects nothing in the band.
    let out = srv.cmd("summon minecraft:creeper -5.5 201.0 -5.5 {PersistenceRequired:1b,NoAI:1b}");
    assert!(out.contains("Summoned"), "summon creeper: {out}");
    srv.tick_n(1);

    // No natural creeper exists to select at this fixture. The fixture stands at
    // (2.5, 201, 0.5), about 190 blocks above the cave band where natural
    // monsters spawn. Vanilla refuses a non-far-spawnable monster more than the
    // despawn distance (128 blocks, 3D) from every player: the check at
    // `NaturalSpawner`, where `canSpawnFarFromPlayer` is true only for
    // CREATURE and MISC by default (`EntityType`) and MONSTER's despawn
    // distance is 128 (`MobCategory`). The port agrees: no hostile natural
    // spawn is accepted here (`spawn_stats` far-from-player rejections), so the
    // creeper is summoned like the zombie.
    //
    // The box is a real vanilla one (`createAabb`, `EntitySelectorParser
    // ): x/y/z floor the box at the given coordinate and the matching
    // dx/dy/dz extend it. All three axes are given — `y=201,dy=20` alone would
    // leave a 1×21×1 column, because the axes with no coordinate default to 0.
    // The platform is bedrock 199 / stone 200 / air 201..215 over x,z ∈
    // [-15,15] (`TestServer::setup_platform`) and the fixture sits at
    // (2.5, 201, 0.5), so this box holds the fixture and nothing else.
    const BAND: &str = "x=0,dx=20,y=201,dy=20,z=0,dz=20";

    // The zombie matches `is_zombie` and is teleported; a predicate on another
    // type, and an unloaded id, select nothing so the zombie stays put.
    assert!(
        matched(&mut srv, &format!("@e[predicate=test:is_zombie,{BAND},limit=1]")),
        "is_zombie did not select the summoned zombie"
    );
    assert!(
        !matched(&mut srv, &format!("@e[predicate=test:is_creeper,{BAND},limit=1]")),
        "is_creeper selected a zombie"
    );
    assert!(
        !matched(&mut srv, &format!("@e[predicate=test:missing,{BAND},limit=1]")),
        "an unloaded predicate selected"
    );
    // Unscoped `is_creeper` selects the creeper summoned outside BAND above.
    assert!(
        matched(&mut srv, "@e[predicate=test:is_creeper,limit=1]"),
        "is_creeper must select a creeper"
    );
}

#[test]
fn team_name_gamemode_level_and_nbt_options() {
    let mut srv = TestServer::new().expect("boot");
    let _a = FakeClient::connect(&mut srv, "SelA");
    let _b = FakeClient::connect(&mut srv, "SelB");
    srv.tp("SelA", 2.5, 201.0, 0.5);
    srv.tick_n(3);

    srv.cmd("team add red");
    srv.cmd("team add blue");
    srv.cmd("team join red SelA");
    srv.cmd("team join blue SelB");
    let both = ["SelA", "SelB"];
    assert_eq!(selected_player(&mut srv, &both, "@a[team=red,limit=1]"), "SelA");
    assert_eq!(selected_player(&mut srv, &both, "@a[team=blue,limit=1]"), "SelB");
    assert_eq!(selected_player(&mut srv, &both, "@a[team=!red,limit=1]"), "SelB");

    assert_eq!(selected_player(&mut srv, &both, "@a[name=SelA,limit=1]"), "SelA");
    assert_eq!(selected_player(&mut srv, &both, "@a[name=!SelA,limit=1]"), "SelB");

    srv.cmd("gamemode creative SelA");
    assert_eq!(selected_player(&mut srv, &both, "@a[gamemode=creative,limit=1]"), "SelA");
    assert_eq!(selected_player(&mut srv, &both, "@a[gamemode=survival,limit=1]"), "SelB");

    srv.cmd("xp add SelA 7 levels");
    assert_eq!(selected_player(&mut srv, &both, "@a[level=7,limit=1]"), "SelA");
    assert_eq!(selected_player(&mut srv, &both, "@a[level=..3,limit=1]"), "SelB");

    // Repeated player predicates see the same live data, including the
    // selected stack. Dropping it must invalidate the match on the next command.
    srv.cmd("item replace entity SelA weapon.mainhand with minecraft:apple");
    let apple = r#"@a[nbt={Health:20.0f},nbt={SelectedItem:{id:"minecraft:apple"}},limit=1]"#;
    assert_eq!(selected_player(&mut srv, &both, apple), "SelA");
    assert_eq!(selected_player(&mut srv, &both, r#"@a[nbt=!{SelectedItem:{id:"minecraft:apple"}},limit=1]"#), "SelB");
    srv.cmd("clear SelA");
    assert!(!matched(&mut srv, apple));

    // `nbt=` on a non-player.
    let out = srv.cmd("summon minecraft:zombie 2.5 201.0 0.5 {NoAI:1b,PersistenceRequired:1b}");
    assert!(out.contains("Summoned"), "summon: {out}");
    srv.tick_n(1);
    assert!(matched(&mut srv, "@e[type=minecraft:zombie,nbt={NoAI:1b},limit=1]"), "nbt match failed");
    assert!(!matched(&mut srv, "@e[type=minecraft:zombie,nbt={NoAI:0b},limit=1]"), "nbt mismatch selected");
}

#[test]
fn scores_advancements_rotations_and_limit_sort() {
    let mut srv = TestServer::new().expect("boot");
    let _a = FakeClient::connect(&mut srv, "Rota");
    let _b = FakeClient::connect(&mut srv, "Rotb");
    srv.tp("Rota", 2.5, 201.0, 0.5);
    srv.tp("Rotb", 40.5, 201.0, 0.5);
    srv.tick_n(2);

    srv.cmd("scoreboard objectives add sel dummy");
    srv.cmd("scoreboard players set Rota sel 5");
    srv.cmd("scoreboard players set Rotb sel 1");
    let both = ["Rota", "Rotb"];
    assert_eq!(selected_player(&mut srv, &both, "@a[scores={sel=5..},limit=1]"), "Rota");
    assert_eq!(selected_player(&mut srv, &both, "@a[scores={sel=..3},limit=1]"), "Rotb");

    // `advancements=`: `story/root=false` holds for a fresh player.
    let name = selected_player(&mut srv, &both, "@a[advancements={minecraft:story/root=false},limit=1]");
    assert!(name == "Rota" || name == "Rotb", "advancements selector picked {name}");

    // `y_rotation=`: the full range admits players; a range no client yaw can
    // hold (-181..-180 is outside the normalized range) admits none.
    // `Mth.wrapDegrees` maps 180 to -180 (`EntitySelectorParser.createRotationPredicate`),
    // so `..180` is the full circle while a narrow high range matches nothing.
    assert!(matched(&mut srv, "@a[y_rotation=..180]"), "y_rotation full range matched nothing");
    assert!(!matched(&mut srv, "@a[y_rotation=100..170]"), "y_rotation narrow range matched");
    assert!(matched(&mut srv, "@a[x_rotation=..180]"), "x_rotation full range matched nothing");

    // `sort=nearest|furthest` with `limit=1` from the origin (0, 201, 0).
    assert_eq!(selected_player(&mut srv, &both, "@a[sort=nearest,limit=1,x=0,y=201,z=0,distance=..100]"), "Rota");
    assert_eq!(selected_player(&mut srv, &both, "@a[sort=furthest,limit=1,x=0,y=201,z=0,distance=..100]"), "Rotb");
}
