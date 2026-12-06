//! `/compute` (ComputeCommand) and the `LootContextSources` sources
//! (LootContextSources): `default`, `block <computePos>`, `entity <computeTarget>`.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ComputeA";

#[test]
fn compute_default_integer_and_float() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `integer` → `getIntUnsafe`, always the exact form (ComputeCommand.computeAsInt).
    // Unnamed inline provider: `command.compute.result.unnamed.exact`.
    let out = srv.cmd(r#"compute default integer {type:"minecraft:constant",value:5}"#);
    assert!(out.contains("Number provider returned value 5"), "out: {out}");

    // `float` with scale 2: 2.5 * 2 = 5.0 → Mth.floor = 5, which differs from 2.5,
    // so the rounded form (`command.compute.result.unnamed.rounded`).
    let out = srv.cmd(r#"compute default float {type:"minecraft:constant",value:2.5} 2"#);
    assert!(out.contains("Number provider returned value 2.5 (rounded to 5)"), "out: {out}");

    // Exact float: 4.0 * 1.0 = 4 == 4.0 → exact form.
    let out = srv.cmd(r#"compute default float {type:"minecraft:constant",value:4.0}"#);
    assert!(out.contains("Number provider returned value 4"), "out: {out}");
    assert!(!out.contains("rounded"), "out: {out}");

    // Bare numbers are not SNBT values: `2.5` is an Identifier-shaped token and wins
    // the `ResourceOrIdArgument` grammar (ResourceOrIdArgument), so the
    // registry lookup fails with `no_such_element`.
    let out = srv.cmd("compute default float 2.5");
    assert!(
        out.contains("Can't find element 'minecraft:2.5' in registry 'minecraft:context_float_provider'"),
        "out: {out}"
    );

    // Named registry id that does not exist.
    let out = srv.cmd("compute default integer minecraft:missing_provider");
    assert!(
        out.contains("Can't find element 'minecraft:missing_provider' in registry 'minecraft:context_int_provider'"),
        "out: {out}"
    );
}

#[test]
fn compute_entity_target_uses_target_entity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `entity <computeTarget>` resolves one entity and binds it as TARGET_ENTITY
    // (LootContextSources). A provider that reads the target's
    // `minecraft:entity_properties`-style value is covered by the loot crate tests;
    // here only the source wiring is checked: a constant provider runs and prints.
    let out = srv.cmd(&format!(r#"compute entity {N} integer {{type:"minecraft:constant",value:7}}"#));
    assert!(out.contains("Number provider returned value 7"), "out: {out}");
}
