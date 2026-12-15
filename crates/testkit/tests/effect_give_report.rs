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
    assert_eq!(out, "Unable to apply 1 effect(s) (Spider is either immune to effects, or has something stronger)");
}

/// 26.4's `effect` argument is a `ResourceOrTag`
/// (`EffectCommands.getMobEffect`): a `#tag` the `minecraft:mob_effect`
/// tag registry does not carry is the parse error
/// (`argument.resource_tag.not_found`), before any target is touched —
/// the same rejection an unknown single effect id gets.
#[test]
fn an_unknown_effect_tag_is_a_parse_error_on_give() {
    let mut srv = setup();
    let out = srv.cmd("effect give @a #minecraft:definitely_not_a_tag 10");
    assert!(
        out.contains("Can't find tag 'minecraft:definitely_not_a_tag' of type 'minecraft:mob_effect'"),
        "{out}"
    );
    assert!(out.contains("<--[HERE]"), "{out}");
}

#[test]
fn an_unknown_effect_tag_is_a_parse_error_on_clear() {
    let mut srv = setup();
    let out = srv.cmd("effect clear @a #minecraft:definitely_not_a_tag");
    assert!(
        out.contains("Can't find tag 'minecraft:definitely_not_a_tag' of type 'minecraft:mob_effect'"),
        "{out}"
    );
    assert!(out.contains("<--[HERE]"), "{out}");
}

#[test]
fn a_spider_takes_an_effect_it_can_hold_and_the_command_says_so() {
    let mut srv = setup();
    srv.cmd("summon minecraft:spider 2.5 201.0 2.5 {NoAI:1b}");
    let out = srv.cmd("effect give @e[type=minecraft:spider,limit=1] minecraft:speed 10");
    assert_eq!(out, "Applied 1 effect(s) to Spider");
}
