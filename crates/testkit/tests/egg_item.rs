//! `EggItem` (`EggItem`) — the 26.2 blue/brown egg variants
//! (`Items`) are `EggItem` instances: they throw like the
//! plain egg (`EggItem.use`) and their `ThrownEgg` hatch carries the
//! egg's `chicken_variant` into the spawned baby chicken
//! (`ThrownEgg`, `Chicken.setVariant`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::DataComponent;

const N: &str = "EggBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Live `ThrowableKind::Egg` projectiles with their carried item name.
fn egg_throwables(srv: &TestServer) -> Vec<(i32, String)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Throwable { kind: ThrowableKind::Egg, stack, .. } => {
                Some((e.eid, stack.item.name().to_string()))
            }
            _ => None,
        })
        .collect()
}

/// A live chicken's `(variant, age)` (`MobVariant::Chicken`).
fn chicken_with_variant(srv: &TestServer, want: &str) -> Option<(Option<String>, i32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .find_map(|e| match &e.data {
            EntData::Mob(m) if m.type_name() == "minecraft:chicken" => match &m.variant {
                MobVariant::Chicken { variant, .. } if variant.as_deref() == Some(want) => {
                    Some((variant.clone(), m.age))
                }
                _ => None,
            },
            _ => None,
        })
}

/// Throw `egg` downward from the platform until one hatches; returns the
/// hatched chicken's `(variant, age)`.
fn throw_until_hatch(
    srv: &mut TestServer,
    c: &mut FakeClient,
    egg: &str,
    want_variant: &str,
) -> (Option<String>, i32) {
    srv.give(N, egg, 64);
    c.hold(srv, egg);
    // Look straight down: the egg hits the platform top within a tick or two.
    c.look_at(srv, Vec3::new(0.5, 200.0, 0.5));
    c.sync(srv, 2);
    for _ in 0..60 {
        // Eggs stack to 16 (`Items` `.stacksTo(16)`), so the
        // held stack empties after 16 throws and vanilla never restocks the
        // hand — refill from the give'd backpack stacks like a player, or the
        // rest of the loop silently throws nothing (`use_item` on an empty
        // hand PASSes server-side and still acks).
        if hand_is_empty(srv) {
            c.hold(srv, egg);
        }
        c.use_item(srv, 0);
        srv.tick_n(3);
        if let Some(hit) = chicken_with_variant(srv, want_variant) {
            return hit;
        }
    }
    panic!("no {want_variant} chicken hatched from 60 {egg} throws");
}

/// Whether the player's held stack (`items::hand_slot` for hand 0) is empty
/// server-side — the client-side mirror lags the consume, so restock decisions
/// read the server's inventory.
fn hand_is_empty(srv: &TestServer) -> bool {
    let p = srv.player(N);
    let slot = 36 + p.inventory.selected as usize;
    p.inventory.slots.get(slot).and_then(|s| s.0.as_ref()).is_none_or(|s| s.is_empty())
}

/// Both egg variants throw as `ThrownEgg` carrying their own item, and the
/// hatch spawns the matching baby chicken (cold/warm variant).
#[test]
fn blue_and_brown_eggs_throw_and_hatch_their_variant_chickens() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);

    // Blue egg: the throw spawns a `ThrowableKind::Egg` carrying
    // `minecraft:blue_egg` (`EggItem.use` → `spawnProjectileFromRotation`).
    srv.give(N, "blue_egg", 16);
    c.hold(&mut srv, "blue_egg");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(1);
    let thrown = egg_throwables(&srv);
    assert!(
        thrown.iter().any(|(_, item)| item == "minecraft:blue_egg"),
        "the blue egg threw a ThrownEgg carrying itself: {thrown:?}"
    );
    assert_eq!(srv.count_item(N, "blue_egg"), 15, "one blue egg consumed");

    // The hatch (`ThrownEgg.onHit`) spawns a baby chicken whose
    // variant is the egg's `chicken_variant` (`Items` = COLD).
    let (variant, age) = throw_until_hatch(&mut srv, &mut c, "blue_egg", "minecraft:cold");
    assert_eq!(variant.as_deref(), Some("minecraft:cold"), "blue → cold");
    assert!(age < 0, "hatched chickens are babies (setAge(-24000)): age={age}");

    // Brown egg: same throw path, `Items` = WARM.
    let (variant, age) = throw_until_hatch(&mut srv, &mut c, "brown_egg", "minecraft:warm");
    assert_eq!(variant.as_deref(), Some("minecraft:warm"), "brown → warm");
    assert!(age < 0, "hatched chickens are babies: age={age}");
}

/// A `chicken/variant` component on the thrown stack overrides the item default
/// (`ThrownEgg` reads the stack's `chicken_variant` holder before the
/// `delayedHolderComponent` default): a plain egg carrying `chicken/variant` = cold
/// hatches a cold chicken, not the temperate default.
#[test]
fn egg_chicken_variant_component_overrides_the_plain_egg_default() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    srv.give(N, "egg", 64);
    let cold = mc_data::synced::entry_id("minecraft:chicken_variant", "minecraft:cold")
        .expect("cold is a chicken_variant entry") as i32;
    {
        let eid = srv.eid(N);
        let player = srv.server.players.players.get_mut(&eid).expect("player");
        for slot in player.inventory.slots.iter_mut() {
            if let Some(stack) = slot.0.as_mut() {
                if stack.item.name() == "minecraft:egg" {
                    stack.patch.set_named("chicken/variant", DataComponent::RegistryEntry(cold));
                }
            }
        }
    }
    c.hold(&mut srv, "egg");
    c.look_at(&mut srv, Vec3::new(0.5, 200.0, 0.5));
    c.sync(&mut srv, 2);
    // Same throw loop as `throw_until_hatch`, but the eggs already carry the component
    // (that helper gives fresh, unpatched eggs), so every refill is patched too.
    for _ in 0..60 {
        if hand_is_empty(&srv) {
            c.hold(&mut srv, "egg");
        }
        c.use_item(&mut srv, 0);
        srv.tick_n(3);
        if chicken_with_variant(&srv, "minecraft:cold").is_some() {
            return;
        }
    }
    panic!("no cold chicken hatched from 60 patched eggs");
}
