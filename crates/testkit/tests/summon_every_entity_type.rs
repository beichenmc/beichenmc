//! Every 26.3 entity type through `/summon` (`SummonCommand`), in both forms: `summon <type> <pos>` (no NBT,
//! `finalize = true`) and `summon <type> <pos> {}` (the NBT loader, `finalize = false`).
//!
//! The only documented failures are `player` and `fishing_bobber`, built with `noSummon()`
//! (`EntityTypes`): `ResourceArgument.getSummonableEntityType` refuses them with
//! `entity.not_summonable` (`ResourceArgument`).
//!
//! `lingering_potion` is `ThrownLingeringPotion` (`EntityTypes`), its own entity kind since the
//! `EntityKind::LingeringPotion` port, so it summons like every other throwable.

use beichen_testkit::TestServer;

/// `EntityTypes` entries built with `noSummon()`, with the refusal text (`entity.not_summonable`, en_us).
const NOT_SUMMONABLE: &[&str] = &["minecraft:player", "minecraft:fishing_bobber"];

fn expected(id: &str) -> Result<(), String> {
    if NOT_SUMMONABLE.contains(&id) {
        Err(format!("Can't summon entity of type {id}"))
    } else {
        Ok(())
    }
}

#[test]
fn every_entity_type_summons_except_the_documented_ones() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let table = mc_data::registry::registry_table("minecraft:entity_type").expect("entity_type registry");
    let ids: Vec<&str> = table.entries_by_id.iter().copied().collect();
    assert!(ids.len() >= 160, "the 26.3 registry has every entity type: {}", ids.len());
    let mut mismatches = Vec::new();
    for id in &ids {
        let want = expected(id);
        for (form, cmd) in [
            ("plain", format!("summon {id} 0 201 0")),
            ("nbt", format!("summon {id} 0 201 0 {{}}")),
        ] {
            let out = srv.cmd(&cmd);
            let ok = match &want {
                Ok(()) => out.starts_with("Summoned"),
                Err(text) => out == *text,
            };
            if !ok {
                mismatches.push(format!("{id} [{form}]: want {want:?}, got {out:?}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "summon mismatches:\n{}", mismatches.join("\n"));
}

/// `ItemEntity.readAdditionalSaveData` discards an entity with no `Item` (ItemEntity). `loadEntityRecursive`
/// still returns it, and `tryAddFreshEntityWithPassengers` refuses it inside `addEntity` (a removed entity) but returns true
/// (ServerLevel): the reply is the success line, and no item is added. The line names the empty stack's
/// item, Air (`ItemEntity.getName` → the stack's description id; the 26.3 command oracle prints "Summoned new Air").
#[test]
fn a_discarded_item_load_replies_success_and_spawns_nothing() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    assert_eq!(srv.cmd("summon minecraft:item 0 201 0 {}"), "Summoned new Air");
    srv.cmd("execute if entity @e[type=minecraft:item] run scoreboard objectives add itemfound dummy");
    assert!(srv.server.players.scoreboard.objective("itemfound").is_none(), "no item entity was added");
}
