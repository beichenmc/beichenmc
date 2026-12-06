//! `/attribute` through the server (`AttributeCommand`): the value, base value,
//! base reset (`AttributeMap.resetBaseValue`), and permanent modifiers, with vanilla's refusals
//! (non-living target, attribute the type does not declare, duplicate or missing modifier).

use beichen_testkit::{FakeClient, TestServer};

const ALEX: &str = "AttrAlex";

#[test]
fn attribute_get_base_and_modifiers_follow_vanilla() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // `getAttributeValue`: a player's max health is the registry default, 20.0.
    let out = srv.cmd("attribute AttrAlex minecraft:max_health get");
    assert!(out.contains("The value of attribute Max Health for entity AttrAlex is 20.0"), "{out}");

    // `setAttributeBase` then `getAttributeBase`.
    let out = srv.cmd("attribute AttrAlex max_health base set 40");
    assert!(out.contains("The base value for attribute Max Health for entity AttrAlex set to 40.0"), "{out}");
    let out = srv.cmd("attribute AttrAlex max_health base get");
    assert!(out.contains("The base value of attribute Max Health for entity AttrAlex is 40.0"), "{out}");

    // `resetAttributeBase` restores the supplier base (`Player.createAttributes`).
    let out = srv.cmd("attribute AttrAlex max_health base reset");
    assert!(
        out.contains("The base value for attribute Max Health for entity AttrAlex reset to default 20.0"),
        "{out}"
    );

    // `addModifier` (permanent, add_value): the value grows by the amount.
    let out = srv.cmd("attribute AttrAlex max_health modifier add test:bonus 4 add_value");
    assert!(out.contains("Added modifier test:bonus to attribute Max Health for entity AttrAlex"), "{out}");
    let out = srv.cmd("attribute AttrAlex max_health get");
    assert!(out.contains("is 24.0"), "{out}");
    let out = srv.cmd("attribute AttrAlex max_health modifier value get test:bonus");
    assert!(
        out.contains("The value of modifier test:bonus on attribute Max Health for entity AttrAlex is 4.0"),
        "{out}"
    );

    // A second add with the same id is refused (`modifier_already_present`: modifier, attribute, target).
    let out = srv.cmd("attribute AttrAlex max_health modifier add test:bonus 9 add_value");
    assert!(
        out.contains("Modifier test:bonus is already present on attribute Max Health for entity AttrAlex"),
        "{out}"
    );

    // The permanent modifier survives a rebuild of the player's attribute map: the base set below
    // re-runs `refresh_attributes`, and the value is still 30 + 4.
    srv.cmd("attribute AttrAlex max_health base set 30");
    let out = srv.cmd("attribute AttrAlex max_health get");
    assert!(out.contains("is 34.0"), "{out}");

    let out = srv.cmd("attribute AttrAlex max_health modifier remove test:bonus");
    assert!(out.contains("Removed modifier test:bonus from attribute Max Health for entity AttrAlex"), "{out}");
    // Removing it again: `no_modifier` (attribute, target, modifier).
    let out = srv.cmd("attribute AttrAlex max_health modifier remove test:bonus");
    assert!(out.contains("Attribute Max Health for entity AttrAlex has no modifier test:bonus"), "{out}");
    let out = srv.cmd("attribute AttrAlex max_health modifier value get test:bonus");
    assert!(out.contains("Attribute Max Health for entity AttrAlex has no modifier test:bonus"), "{out}");

    // An attribute the player's type does not declare on a living entity: `no_attribute`.
    srv.cmd("summon minecraft:cow 3 201 0 {}");
    srv.tick_n(2);
    let out = srv.cmd("attribute @e[type=cow,limit=1] minecraft:max_health get");
    assert!(out.contains("The value of attribute Max Health for entity Cow is 10.0"), "{out}");
    let out = srv.cmd("attribute @e[type=cow,limit=1] minecraft:attack_speed get");
    assert!(out.contains("Entity Cow has no attribute Attack Speed"), "{out}");

    // A non-living entity: `failed.entity`.
    // A bare `/summon minecraft:item` is discarded on load (`ItemEntity`); a stack in NBT is a live entity.
    srv.cmd("summon minecraft:item 4 201 0 {Item:{id:\"minecraft:stone\",count:1}}");
    srv.tick_n(2);
    let out = srv.cmd("attribute @e[type=item,limit=1] minecraft:max_health get");
    assert!(out.contains("is not a valid entity for this command"), "{out}");

    // An unknown attribute: the resource lookup fails (`argument.resource.not_found`).
    let out = srv.cmd("attribute AttrAlex minecraft:nope get");
    assert!(out.contains("Can't find element 'minecraft:nope' of type 'minecraft:attribute'"), "{out}");
}
