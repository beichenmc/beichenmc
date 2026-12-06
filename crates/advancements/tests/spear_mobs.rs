//! `spear_mobs` (`SpearMobsTrigger`): the registry key maps to its
//! kind, and the optional `count` condition parses as a positive floor.
//! `spear_many_mobs` (`adventure/spear_many_mobs.json`) requires `count` 5.

use mc_advancements::{Conditions, TriggerInstance, TriggerKind};
use serde_json::json;

#[test]
fn spear_mobs_registry_key_is_modelled() {
    assert!(matches!(TriggerKind::from_registry("minecraft:spear_mobs"), TriggerKind::SpearMobs));
    assert!(TriggerKind::SpearMobs.is_listened());
}

#[test]
fn spear_mobs_count_parses_as_a_positive_floor() {
    let v = json!({ "count": 5 });
    let inst = TriggerInstance::parse("minecraft:spear_mobs", Some(&v)).expect("parse count 5");
    assert!(matches!(inst.conditions, Conditions::SpearMobs { count: Some(5), .. }));
    let none = TriggerInstance::parse("minecraft:spear_mobs", None).expect("parse no conditions");
    assert!(matches!(none.conditions, Conditions::SpearMobs { count: None, .. }));
    let zero = json!({ "count": 0 });
    // A non-positive count fails the modelled parse; `parse` then keeps the
    // trigger as `Unmodelled` (it never fires), as for every bad condition.
    let bad = TriggerInstance::parse("minecraft:spear_mobs", Some(&zero)).expect("parse wrapper");
    assert!(matches!(bad.conditions, Conditions::Unmodelled), "POSITIVE_INT rejects 0");
}
