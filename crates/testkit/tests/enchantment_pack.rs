//! A datapack enchantment (`data/<ns>/enchantment/*.json`) with a
//! `run_function` post-attack effect, fired through a real player attack.

use std::fs;
use std::path::Path;

use beichen_testkit::{FakeClient, TestServer};

/// `post_attack` on the attacker's weapon, `run_function` on the victim.
const FX: &str = r##"{"description":"fx","supported_items":"#minecraft:enchantable/weapon","weight":1,"max_level":1,"min_cost":{"base":1,"per_level_above_first":0},"max_cost":{"base":1,"per_level_above_first":0},"anvil_cost":1,"slots":["mainhand"],"effects":{"minecraft:post_attack":[{"enchanted":"attacker","affected":"victim","effect":{"type":"minecraft:run_function","function":"test:fx"}}]}}"##;

fn write_pack(world: &Path) {
    let root = world.join("datapacks").join("enchfx");
    fs::create_dir_all(root.join("data/test/function")).expect("dirs");
    fs::create_dir_all(root.join("data/test/enchantment")).expect("dirs");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"enchantment fx"}}"#,
    )
    .expect("mcmeta");
    fs::write(
        root.join("data/test/function/fx.mcfunction"),
        "data modify storage test:out hit set value 1\n",
    )
    .expect("function");
    fs::write(root.join("data/test/enchantment/fx.json"), FX).expect("enchantment");
}

#[test]
fn a_pack_enchantment_runs_its_function_on_the_attack_path() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(&world);
    srv.cmd("reload");
    // The pack entry is in this server's registry, not the synced set.
    assert!(
        srv.server.core.enchantments.get("test:fx").is_some(),
        "pack enchantment not in the per-server registry"
    );
    assert!(
        mc_rules::enchant::registry().get("test:fx").is_none(),
        "pack enchantment leaked into the process-global registry"
    );

    let mut hitter = FakeClient::connect(&mut srv, "Hitter");
    let _victim = FakeClient::connect(&mut srv, "Victim");
    srv.tp("Hitter", 0.5, 201.0, 0.5);
    srv.tp("Victim", 1.5, 201.0, 0.5);
    srv.cmd("give Hitter minecraft:diamond_sword");
    let enchanted = srv.cmd("enchant Hitter test:fx 1");
    srv.tick_n(2);
    let victim = srv.eid("Victim");
    hitter.attack(&mut srv, victim);
    srv.tick_n(2);
    let got = srv.cmd("data get storage test:out hit");
    assert!(got.contains("1"), "run_function enchantment did not fire: {enchanted} / {got}");
    srv.server.save_all();
}
