//! `EntitySelector` options through real commands (`EntitySelectorOptions`).
//! Each option changes which entities `kill`, `gamemode`, `scoreboard` or `summon` act on,
//! so the assertions read world state: live mob positions, player gamemodes, scores.
//! Mob sweeps run from the console (position `0 0 0`); `@s` runs from a connected player.

use beichen_plugin_types::host::TeamOp;
use beichen_testkit::{FakeClient, TestServer};

const ALPHA: &str = "Alpha";
const BETA: &str = "Beta";

/// Live cow x positions, read as the column the summon named: an integer
/// `/summon` coordinate is centre-corrected to `x + 0.5`
/// (`WorldCoordinate`), so the feet x of a cow summoned at `x` is
/// `x + 0.5` and its floor is that column.
fn cow_xs(server: &beichen_server::Server) -> Vec<i64> {
    let mut xs: Vec<i64> = server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            if e.removed || e.kind.type_name() != "minecraft:cow" {
                return false;
            }
            match &e.data {
                beichen_player::entity::store::EntData::Mob(mob) => !mob.living.dead,
                _ => true,
            }
        })
        .map(|e| e.pos.x.floor() as i64)
        .collect();
    xs.sort_unstable();
    xs
}

fn zombies(server: &beichen_server::Server) -> usize {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && e.kind.type_name() == "minecraft:zombie"
                && match &e.data {
                    beichen_player::entity::store::EntData::Mob(mob) => !mob.living.dead,
                    _ => true,
                }
        })
        .count()
}

fn no_unsupported(out: &str) {
    assert!(
        !out.contains("Unsupported selector"),
        "selector must parse: {out}"
    );
}

#[test]
fn mob_selectors_name_type_nearest_sort_distance_box_nbt_rotation() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // The counts below are exact: natural spawns (cave zombies, cows) would add to them.
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, ALPHA);
    srv.tp(ALPHA, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // `name=` — a custom name, and the type's default name ("Cow") for an unnamed cow.
    srv.cmd("summon minecraft:cow 2 201 0 {NoAI:1b,CustomName:Bessie}");
    srv.cmd("summon minecraft:cow 6 201 0 {NoAI:1b}");
    srv.cmd("summon minecraft:zombie 3 201 0 {NoAI:1b}");
    srv.tick_n(2);
    assert_eq!(cow_xs(&srv.server), vec![2, 6]);
    let out = srv.cmd("kill @e[name=Bessie]");
    no_unsupported(&out);
    srv.tick_n(2);
    assert_eq!(
        cow_xs(&srv.server),
        vec![6],
        "name=Bessie kills only the named cow: {out}"
    );
    assert_eq!(zombies(&srv.server), 1, "the zombie is untouched");
    let out = srv.cmd("kill @e[name=Cow,type=cow]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        Vec::<i64>::new(),
        "name=Cow matches the unnamed cow: {out}"
    );

    // `type=#<tag>` — `minecraft:undead` nests `#minecraft:zombies` (the zombie dies, the cow stays).
    srv.cmd("summon minecraft:cow 6 201 0 {NoAI:1b}");
    srv.tick_n(2);
    let out = srv.cmd("kill @e[type=#minecraft:undead]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        zombies(&srv.server),
        0,
        "type=#minecraft:undead kills the zombie: {out}"
    );
    assert_eq!(cow_xs(&srv.server), vec![6], "the cow is not undead");

    // `@n` — the nearest living entity (console origin is 0 0 0): the cow at x=2 is nearer.
    srv.cmd("summon minecraft:cow 2 201 0 {NoAI:1b}");
    srv.tick_n(2);
    assert_eq!(cow_xs(&srv.server), vec![2, 6]);
    let out = srv.cmd("kill @n[type=cow]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![6],
        "@n kills only the nearest cow: {out}"
    );

    // `sort=furthest,limit=1` — the far cow dies, the near one survives.
    srv.cmd("summon minecraft:cow 2 201 0 {NoAI:1b}");
    srv.tick_n(2);
    let out = srv.cmd("kill @e[type=cow,sort=furthest,limit=1]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![2],
        "sort=furthest,limit=1 picks the far cow: {out}"
    );

    // `distance=..3` around an explicit origin (x=2 y=201 z=0): the cow at x=2 (distance 0)
    // is in; a cow at x=20 is out.
    srv.cmd("summon minecraft:cow 20 201 0 {NoAI:1b}");
    srv.tick_n(2);
    let out = srv.cmd("kill @e[type=cow,x=2,y=201,z=0,distance=..3]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![20],
        "distance=..3 kills the cow within 3 of the origin: {out}"
    );

    // `dx/dy/dz` — the box from (19,200,-1) to (21,203,1) contains the cow at x=20.
    srv.cmd("summon minecraft:cow 20 201 0 {NoAI:1b}");
    srv.cmd("summon minecraft:cow 30 201 0 {NoAI:1b}");
    srv.tick_n(2);
    let out = srv.cmd("kill @e[type=cow,x=19,y=200,z=-1,dx=2,dy=3,dz=2]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![30],
        "dx/dy/dz box kills only the cow inside: {out}"
    );

    // `nbt=` — `Entity.saveWithoutId` partial match: Silent is persisted.
    srv.cmd("summon minecraft:cow 40 201 0 {Silent:1b}");
    srv.cmd("summon minecraft:cow 41 201 0 {}");
    srv.tick_n(2);
    let out = srv.cmd("kill @e[type=cow,nbt={Silent:1b}]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![30, 41],
        "nbt={{Silent:1b}} kills only the silent cow: {out}"
    );

    // `y_rotation` / `x_rotation` — ranges wrap like `Mth.wrapDegrees`.
    srv.cmd("summon minecraft:cow 50 201 0 {Rotation:[90f,0f]}");
    srv.cmd("summon minecraft:cow 51 201 0 {Rotation:[0f,0f]}");
    srv.tick_n(2);
    let out = srv.cmd("kill @e[type=cow,y_rotation=80..100]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![30, 41, 51],
        "y_rotation=80..100 kills the 90° cow: {out}"
    );
    let out = srv.cmd("kill @e[type=cow,x_rotation=-1..1,x=51,y=201,z=0,distance=..1]");
    srv.tick_n(2);
    no_unsupported(&out);
    assert_eq!(
        cow_xs(&srv.server),
        vec![30, 41],
        "x_rotation=-1..1 kills the 0° cow in range: {out}"
    );

    // `@e` is arbitrary-ordered; `limit=0` and an unknown `sort` are errors, not silent.
    assert!(srv.cmd("kill @e[limit=0]").contains("at least 1"));
    assert!(srv.cmd("kill @e[sort=sideways]").contains("sideways"));
    // `predicate=` with a valid but unregistered id parses and selects nothing
    // (`EntitySelectorOptions` predicate option: a missing predicate is `false`).
    srv.cmd("kill @e[predicate=minecraft:x]");
    assert_eq!(
        cow_xs(&srv.server),
        vec![30, 41],
        "an unknown predicate kills nothing"
    );
    // Bare `tag` is an error: vanilla requires `=` (`EntitySelectorParser.parseOptions`).
    assert!(srv.cmd("kill @e[tag]").contains("tag"));
}

#[test]
fn player_selectors_gamemode_team_scores_advancements_level_and_self() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // `@s` runs as Alpha's own chat command, which the server gates on `op_level` (play.rs:1126).
    assert!(
        srv.server
            .core.ops
            .op(beichen_net::offline_uuid(ALPHA), ALPHA, 4),
        "grant op"
    );
    let mut alpha = FakeClient::connect(&mut srv, ALPHA);
    let mut beta = FakeClient::connect(&mut srv, BETA);
    srv.tp(ALPHA, 0.5, 201.0, 0.5);
    srv.tp(BETA, 2.5, 201.0, 0.5);
    alpha.sync(&mut srv, 4);
    beta.sync(&mut srv, 4);
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);
    let mode = |srv: &TestServer, n: &str| srv.player(n).gamemode;

    // `name=` (and a name that matches nobody).
    let out = srv.cmd(&format!("gamemode creative @a[name={ALPHA}]"));
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (1, 0),
        "name=Alpha: {out}"
    );

    // `gamemode=!creative` and `gamemode=creative` (the spectator-like inversion).
    let out = srv.cmd("gamemode adventure @a[gamemode=!creative]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (1, 2),
        "gamemode=!creative: {out}"
    );
    let out = srv.cmd("gamemode spectator @a[gamemode=creative]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (3, 2),
        "gamemode=creative: {out}"
    );
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `@r` — one random player, so exactly one changes.
    srv.cmd("gamemode creative @r");
    srv.tick_n(2);
    let creative = [mode(&srv, ALPHA), mode(&srv, BETA)]
        .iter()
        .filter(|m| **m == 1)
        .count();
    assert_eq!(creative, 1, "@r picks one player");
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `@s` — the executing player, from a chat command.
    alpha.command(&mut srv, "gamemode spectator @s");
    srv.tick_n(2);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (3, 0),
        "@s is the sender Alpha"
    );
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `team=` — the team is scoreboard membership (no `/team` command in the vanilla core).
    srv.server.players.scoreboard.apply(&TeamOp::Upsert {
        name: "red".into(),
        prefix: String::new(),
        color: "red".into(),
        friendly_fire: true,
        nametag: Default::default(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "red".into(),
        entry: BETA.into(),
    });
    let out = srv.cmd("gamemode creative @a[team=red]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (0, 1),
        "team=red: {out}"
    );
    let out = srv.cmd("gamemode spectator @a[team=!red]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (3, 1),
        "team=!red: {out}"
    );
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `scores={objective=range}` — players only, the holder is the player name.
    srv.cmd("scoreboard objectives add sc dummy");
    srv.cmd(&format!("scoreboard players set {BETA} sc 7"));
    srv.cmd(&format!("scoreboard players set {ALPHA} sc 2"));
    srv.tick_n(2);
    let out = srv.cmd("gamemode creative @a[scores={sc=5..}]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (0, 1),
        "scores={{sc=5..}}: {out}"
    );
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `advancements={id=bool}` — players whose advancement is granted.
    srv.cmd(&format!(
        "advancement grant {ALPHA} only minecraft:story/root"
    ));
    srv.tick_n(2);
    let out = srv.cmd("gamemode adventure @a[advancements={minecraft:story/root=true}]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (2, 0),
        "advancements root granted: {out}"
    );
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `level=` — experience level, players only.
    srv.cmd(&format!("xp add {ALPHA} 5 levels"));
    srv.tick_n(2);
    let out = srv.cmd("gamemode creative @a[level=5..]");
    no_unsupported(&out);
    assert_eq!(
        (mode(&srv, ALPHA), mode(&srv, BETA)),
        (1, 0),
        "level=5..: {out}"
    );
    srv.cmd("gamemode survival @a");
    srv.tick_n(2);

    // `limit=1,sort=furthest` — one player, the one furthest from the console origin's box.
    let out = srv.cmd("gamemode creative @a[sort=furthest,limit=1]");
    no_unsupported(&out);
    let creative = [mode(&srv, ALPHA), mode(&srv, BETA)]
        .iter()
        .filter(|m| **m == 1)
        .count();
    assert_eq!(creative, 1, "limit=1 keeps one player: {out}");
}
