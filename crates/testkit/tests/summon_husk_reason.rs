//! `Husk.finalizeSpawn` (`Husk`): only a NATURAL husk tries to ride a camel husk. `/summon` finalizes with
//! `EntitySpawnReason.COMMAND` (`SummonCommand`), so no summoned husk rides one.

use beichen_testkit::TestServer;

#[test]
fn a_summoned_husk_never_rides_a_camel_husk() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    for i in 0..60 {
        let x = (i % 10) * 2 - 10;
        let z = (i / 10) * 2 - 8;
        srv.cmd(&format!("summon minecraft:husk {}.5 201 {}.5", x, z));
    }
    let count = |name: &str| {
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == name)
            .count()
    };
    assert_eq!(count("minecraft:husk"), 60, "every summon made a husk");
    assert_eq!(count("minecraft:camel_husk"), 0, "a COMMAND summon never tries the camel-husk roll (Husk)");
}
