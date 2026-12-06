//! `EntityArgument` single-entity parse check (`EntityArgument`): a selector
//! whose `maxResults` exceeds 1 is rejected at parse time for a `single` argument, whatever
//! it would match. `@s`/`@p`/`@r`/`@n`, a bare name or UUID and `@e[limit=1]` stay legal,
//! and a multi-entity argument keeps accepting an unlimited selector.

use beichen_testkit::TestServer;

#[test]
fn single_entity_arguments_reject_an_unlimited_selector() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    // `damage` takes one entity; `@e`/`@a` without `limit` allow more than one, so the
    // check fires before the selector is resolved.
    for line in ["damage @e[type=minecraft:zombie] 1", "damage @a 1"] {
        let out = srv.cmd(line);
        assert!(
            out.to_lowercase().contains("only one entity"),
            "/{line} must be the entity toomany parse error: {out}"
        );
    }

    // `experience query` is players-only, so the same check reports the player message
    // (`argument.player.toomany`, `EntityArgument`).
    let out = srv.cmd("experience query @a points");
    assert!(
        out.to_lowercase().contains("only one player"),
        "players-only toomany: {out}"
    );

    // The check is on `maxResults`, not on the matches: the single-entity shortcuts and an
    // explicit `limit=1` are legal (they fail later with a not-found error, never toomany).
    for line in [
        "damage @s 1",
        "damage @p 1",
        "damage @r 1",
        "damage @n 1",
        "damage @e[limit=1] 1",
    ] {
        let out = srv.cmd(line);
        assert!(
            !out.to_lowercase().contains("only one entity"),
            "/{line} must parse: {out}"
        );
    }

    // A multi-entity argument keeps accepting an unlimited selector.
    let out = srv.cmd("kill @e[type=minecraft:zombie]");
    assert!(
        !out.to_lowercase().contains("only one entity"),
        "kill is multi-entity: {out}"
    );
}
