//! `CrossbowItem` (`CrossbowItem`, 26.2) —
//! hold to charge (`onUseTick` auto-loads at 100% of
//! `getChargeDuration`), the NEXT `use` fires the stored
//! `CHARGED_PROJECTILES` (`use` → `performShooting`), and
//! `releaseUsing` only gates the after-use side effects. Multishot
//! (`ProjectileWeaponItem.draw`), piercing
//! (`AbstractArrow`), Quick Charge and firework
//! loading (`createProjectile`) are covered here.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::DataComponent;

const N: &str = "BowBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn held(srv: &TestServer) -> mc_protocol::item::ItemStack {
    let p = srv.server.players.players.get(&srv.eid(N)).unwrap();
    p.inventory.slots[36 + p.inventory.selected as usize].0.clone().expect("held crossbow")
}

fn is_charged(srv: &TestServer) -> bool {
    matches!(
        held(srv).patch.get_named("charged_projectiles"),
        Some(DataComponent::ItemStackTemplates(t)) if !t.is_empty()
    )
}

fn live_arrows(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
        .count()
}

fn live_fireworks(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Firework { .. }))
        .count()
}

fn enchant_held(srv: &mut TestServer, enchants: &[(&str, i32)]) {
    let eid = srv.eid(N);
    let p = srv.server.players.players.get_mut(&eid).unwrap();
    let flat = 36 + p.inventory.selected as usize;
    let stack = p.inventory.slots[flat].0.as_mut().unwrap();
    let list: Vec<(i32, i32)> = enchants
        .iter()
        .map(|(name, lvl)| {
            (
                mc_data::synced::entry_id("minecraft:enchantment", &format!("minecraft:{name}"))
                    .expect("enchantment") as i32,
                *lvl,
            )
        })
        .collect();
    stack.patch.set_named("enchantments", DataComponent::Enchantments(list));
    p.inventory.dirty.insert(flat);
}

/// The 26.2 charge → auto-load → click-to-fire loop, then the Multishot /
/// Piercing / Quick Charge / firework variants.
#[test]
fn crossbow_charges_loads_and_fires() {
    let (mut srv, mut c) = boot();
    srv.give(N, "crossbow", 2);
    srv.give(N, "arrow", 16);
    c.hold(&mut srv, "crossbow");
    c.sync(&mut srv, 2);

    // Charge: `use` starts the 25-tick load; `releaseUsing` before the full
    // charge does not load (the gate) and nothing fires.
    c.use_item(&mut srv, 0);
    srv.tick_n(5);
    assert!(!is_charged(&srv), "5 ticks in: still loading");
    c.release_use(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(2);
    assert!(!is_charged(&srv), "early release does not load");
    assert_eq!(live_arrows(&srv), 0, "early release fires nothing");

    // Full charge auto-loads one arrow (`onUseTick`)…
    c.use_item(&mut srv, 0);
    srv.tick_n(30);
    assert!(is_charged(&srv), "auto-loaded at full charge");
    // …and the NEXT click shoots it (`use`) — the release between
    // the clicks ends the charge (vanilla sends RELEASE_USE_ITEM on button
    // up; holding would just re-load via `onUseTick`).
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(live_arrows(&srv) >= 1, "the bolt flies");
    assert!(!is_charged(&srv), "the shot clears CHARGED_PROJECTILES");

    // Multishot 1 + Piercing 1 + Quick Charge 3: the load is fast, the
    // shot fans out three bolts (`ProjectileWeaponItem.shoot`) and
    // each carries the pierce level (`AbstractArrow`).
    enchant_held(&mut srv, &[("multishot", 1), ("piercing", 1), ("quick_charge", 3)]);
    let before = live_arrows(&srv);
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    assert!(is_charged(&srv), "quick charge loads within a dozen ticks");
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    let spawned = live_arrows(&srv) - before;
    assert_eq!(spawned, 3, "multishot fires three bolts: {spawned}");
    let pierces: Vec<u8> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Arrow { pierce, .. } if !e.removed => Some(*pierce),
            _ => None,
        })
        .collect();
    assert!(
        pierces.iter().filter(|&&p| p >= 1).count() >= 3,
        "piercing applied to the multishot bolts: {pierces:?}"
    );

    // Firework loading (`createProjectile`): an offhand rocket is
    // valid ammo (`ARROW_OR_FIREWORK`, `CrossbowItem`) and the
    // shot spawns the rocket entity with the weapon paying 3 durability
    // (`getDurabilityUse`).
    srv.give(N, "firework_rocket", 1);
    let eid = srv.eid(N);
    {
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        // Move the rocket to the offhand (flat 45) and clear arrows so the
        // offhand wins the `getHeldProjectile` order.
        let rocket = p.inventory.slots.iter().position(|s| {
            s.0.as_ref().map(|s| s.item.name() == "minecraft:firework_rocket").unwrap_or(false)
        });
        let rocket = rocket.expect("rocket in inv");
        p.inventory.slots.swap(45, rocket);
        for slot in p.inventory.slots.iter_mut().take(36) {
            if slot.0.as_ref().map(|s| s.item.name() == "minecraft:arrow").unwrap_or(false) {
                slot.0 = None;
            }
        }
    }
    enchant_held(&mut srv, &[]);
    c.use_item(&mut srv, 0);
    srv.tick_n(30);
    assert!(is_charged(&srv), "the rocket loads as ammo");
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(live_fireworks(&srv) >= 1, "the rocket flies");
}

/// `ProjectileWeaponItem.shoot` (`ProjectileWeaponItem`): the Multishot fan is `maxAngle` 10 degrees from
/// `processProjectileSpread`, so three bolts take angle steps of `2 * 10 / (3 - 1)` = 10 degrees: -10, 0 and +10 around
/// the aim. Each bolt's horizontal velocity direction is compared (the drag is the same for all three).
#[test]
fn multishot_bolts_fan_out_ten_degrees_either_side_of_the_aim() {
    let (mut srv, mut c) = boot();
    srv.give(N, "crossbow", 1);
    srv.give(N, "arrow", 16);
    c.hold(&mut srv, "crossbow");
    enchant_held(&mut srv, &[("multishot", 1), ("quick_charge", 3)]);
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    let mut angles: Vec<f64> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
        .map(|e| mc_ai::mth::atan2(e.vel.x, e.vel.z).to_degrees())
        .collect();
    assert_eq!(angles.len(), 3, "multishot fires three bolts: {angles:?}");
    angles.sort_by(|a, b| a.partial_cmp(b).expect("finite angles"));
    let (lo, mid, hi) = (angles[0], angles[1], angles[2]);
    // Read two ticks after the shot the steps measure 9.0 to 9.9 degrees (not isolated further), so each step is
    // checked to 1.5 degrees.
    assert!(
        ((mid - lo) - 10.0).abs() < 1.5 && ((hi - mid) - 10.0).abs() < 1.5,
        "the bolts sit 10 degrees apart either side of the aim: {angles:?}"
    );
}

/// `CrossbowItem.onUseTick` (`CrossbowItem`) reads the use count BEFORE `updateUsingItem`'s decrement
/// (`LivingEntity`): a 25-tick charge is 0% on the first tick of the use and loads on the 26th. The use-timing
/// harness (`tools/parity/test_usetiming_parity.py`, `use` op, `charged` column) compares this tick by tick against 26.3.
#[test]
fn crossbow_auto_loads_on_the_26th_tick_of_use() {
    let (mut srv, mut c) = boot();
    srv.give(N, "crossbow", 1);
    srv.give(N, "arrow", 16);
    c.hold(&mut srv, "crossbow");
    c.sync(&mut srv, 2);
    c.begin_use_item(0);
    let mut loaded_at = 0;
    for tick in 1..=30 {
        c.sync(&mut srv, 1);
        if is_charged(&srv) {
            loaded_at = tick;
            break;
        }
    }
    assert_eq!(loaded_at, 26, "a 25-tick charge loads on the 26th tick of the use");
}

/// `CrossbowItem.tryLoadProjectiles` receives the live used-hand stack
/// (`CrossbowItem`), and `ProjectileWeaponItem.shoot` pays
/// durability through that same `InteractionHand` (`ProjectileWeaponItem`).
/// An offhand crossbow must therefore charge and wear itself, never the selected mainhand item.
#[test]
fn an_offhand_crossbow_charges_and_damages_itself() {
    let (mut srv, mut c) = boot();
    srv.give(N, "crossbow", 1);
    srv.give(N, "arrow", 1);
    srv.give(N, "iron_sword", 1);
    c.hold(&mut srv, "iron_sword");
    c.to_offhand(&mut srv, "crossbow");
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    let stack_at = |srv: &TestServer, flat: usize| {
        srv.server.players.players.get(&eid).unwrap().inventory.slots[flat]
            .0
            .clone()
    };
    let charged = |srv: &TestServer, flat: usize| {
        matches!(
            stack_at(srv, flat).and_then(|s| s.patch.get_named("charged_projectiles").cloned()),
            Some(DataComponent::ItemStackTemplates(t)) if !t.is_empty()
        )
    };

    c.use_item(&mut srv, 1);
    srv.tick_n(30);
    assert!(charged(&srv, 45), "the offhand crossbow loads its arrow");
    assert!(
        !charged(&srv, 36),
        "the mainhand sword must not receive charged_projectiles"
    );
    assert!(
        !stack_at(&srv, 36)
            .unwrap()
            .patch
            .get_named("charged_projectiles")
            .is_some()
    );

    let sword_damage = beichen_menu::damage(&stack_at(&srv, 36).unwrap());
    let crossbow_damage = beichen_menu::damage(&stack_at(&srv, 45).unwrap());
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 1);
    srv.tick_n(2);
    assert!(
        live_arrows(&srv) >= 1,
        "the offhand crossbow fires its loaded arrow"
    );
    assert_eq!(
        beichen_menu::damage(&stack_at(&srv, 36).unwrap()),
        sword_damage,
        "firing wears no mainhand item"
    );
    assert_eq!(
        beichen_menu::damage(&stack_at(&srv, 45).unwrap()),
        crossbow_damage + 1,
        "firing wears the offhand crossbow"
    );
}

/// `ProjectileWeaponItem.shoot` pays durability through `hurtAndBreak`, which skips a stack that is not
/// `isDamageableItem` (`ItemStack`): an unbreakable crossbow at `max_damage - 1` still loads and fires,
/// and the shot wears nothing.
#[test]
fn an_unbreakable_crossbow_stays_usable_and_takes_no_wear() {
    let (mut srv, mut c) = boot();
    srv.give(N, "crossbow", 1);
    srv.give(N, "arrow", 1);
    c.hold(&mut srv, "crossbow");
    c.sync(&mut srv, 2);
    let worn = {
        let eid = srv.eid(N);
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let stack = p.inventory.slots[36].0.as_mut().expect("held crossbow");
        let max = beichen_menu::max_damage(stack);
        stack.patch.set_named("unbreakable", DataComponent::Unit);
        stack.patch.set_named("damage", DataComponent::Int(max - 1));
        p.inventory.dirty.insert(36);
        max - 1
    };
    c.use_item(&mut srv, 0);
    srv.tick_n(30);
    assert!(is_charged(&srv), "the unbreakable crossbow loads its arrow");
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert!(live_arrows(&srv) >= 1, "the unbreakable crossbow fires");
    assert_eq!(beichen_menu::damage(&held(&srv)), worn, "firing wears an unbreakable crossbow by nothing");
    assert_eq!(held(&srv).item.name(), "minecraft:crossbow", "the crossbow does not break");
}
