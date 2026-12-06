//! `/effect give` reports the `addEffect` boolean per target (`EffectCommands`, `LivingEntity.addEffect`
//! returns `changed`, `LivingEntity`): a target that refuses the effect is a failure, not an applied one.
//! `Spider.canBeAffected` refuses POISON (`Spider`).

use beichen_testkit::TestServer;

fn setup() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv
}

#[test]
fn a_spider_refuses_poison_and_the_command_says_so() {
    let mut srv = setup();
    srv.cmd("summon minecraft:spider 2.5 201.0 2.5 {NoAI:1b}");
    let out = srv.cmd("effect give @e[type=minecraft:spider,limit=1] minecraft:poison 10");
    assert!(
        out.contains("Unable to apply this effect"),
        "a refused effect is reported as the failure message, got: {out}"
    );
    assert!(!out.contains("Applied effect"), "the refused effect is not reported as applied: {out}");
}

#[test]
fn a_spider_takes_an_effect_it_can_hold_and_the_command_says_so() {
    let mut srv = setup();
    srv.cmd("summon minecraft:spider 2.5 201.0 2.5 {NoAI:1b}");
    let out = srv.cmd("effect give @e[type=minecraft:spider,limit=1] minecraft:speed 10");
    assert!(out.contains("Applied effect"), "a spider takes speed, got: {out}");
}
