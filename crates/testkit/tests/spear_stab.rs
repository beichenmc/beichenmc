//! Spear combat: the STAB piercing attack and the held kinetic charge.
//!
//! Vanilla: `PiercingWeapon.attack` (`PiercingWeapon`) stabs every
//! entity on one reach ray; the attack packet is ignored for a piercing weapon
//! (`ServerGamePacketListenerImpl`); `KineticWeapon.damageEntities`
//! (`KineticWeapon`) gates each hit on the attacker's look-projected
//! speed and the closing speed against the target.
//!
//! Driven through `spear::handle_stab` (the STAB action's entry point) and the
//! real `UseItem` packet, so the tick order is the server's own.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{combat, spear};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "SpearA";
const V1: &str = "SpearV1";
const V2: &str = "SpearV2";

/// Attacker at x=0.5 facing +X (yaw -90) holding `item`; victims are placed by
/// the caller with `srv.tp`.
fn boot(item: &str) -> (TestServer, FakeClient, FakeClient, FakeClient, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let v1 = FakeClient::connect(&mut srv, V1);
    let v2 = FakeClient::connect(&mut srv, V2);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V1, 2.5, 201.0, 0.5);
    srv.tp(V2, 3.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(V1).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(V2).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:{item} 1"));
    a.hold(&mut srv, item);
    a.sync(&mut srv, 4);
    let aeid = srv.eid(A);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.attack_strength_ticks = 100;
    }
    (srv, a, v1, v2, aeid)
}

/// One STAB from a fully charged swing, facing +X.
fn stab(srv: &mut TestServer, aeid: i32) {
    srv.server.players.players.get_mut(&aeid).expect("attacker").attack_strength_ticks = 100;
    spear::handle_stab(&mut srv.server, aeid);
}

/// `EntityTypeTags.CANNOT_BE_DISMOUNTED_BY_ITEM_USAGE` holds the interaction
/// only (`EntityTypeTagsProvider`). The stab's dismount check reads
/// this tag (`spear.rs`, `cannot_be_dismounted_by_item_usage`).
#[test]
fn cannot_be_dismounted_tag_holds_only_the_interaction() {
    const TAG: &str = "minecraft:cannot_be_dismounted_by_item_usage";
    let id = |name: &str| {
        let raw = mc_data::registry::protocol_id("minecraft:entity_type", name)
            .unwrap_or_else(|| panic!("{name} has no entity_type id"));
        u16::try_from(raw).unwrap_or_else(|_| panic!("{name} id out of range"))
    };
    assert!(mc_data::tags::contains("minecraft:entity_type", TAG, id("minecraft:interaction")));
    assert!(!mc_data::tags::contains("minecraft:entity_type", TAG, id("minecraft:zombie")));
    assert!(!mc_data::tags::contains("minecraft:entity_type", TAG, id("minecraft:chicken")));
}

#[test]
fn stab_hits_every_target_on_the_ray() {
    let (mut srv, _a, _v1, _v2, aeid) = boot("iron_spear");
    let h1 = srv.health(V1);
    let h2 = srv.health(V2);
    stab(&mut srv, aeid);
    assert!(srv.health(V1) < h1, "the near victim on the ray takes the stab");
    assert!(srv.health(V2) < h2, "the far victim behind it takes the stab too (piercing)");
}

#[test]
fn stab_costs_exhaustion_per_landed_target() {
    // `Player.stabAttack`'s tail: `causeFoodExhaustion(0.1F)` per target that
    // returns true (`Player`); both victims on the ray are landed.
    let (mut srv, _a, _v1, _v2, aeid) = boot("iron_spear");
    srv.server.players.players.get_mut(&aeid).expect("attacker").food_data.exhaustion_level = 0.0;
    stab(&mut srv, aeid);
    let e = srv.server.players.players.get(&aeid).expect("attacker").food_data.exhaustion_level;
    assert!((e - 0.2).abs() < 1e-4, "two landed stabs = 0.2 exhaustion, got {e}");
}

#[test]
fn attack_packet_is_ignored_for_a_spear() {
    // `if (!mainHandItem.has(DataComponents.PIERCING_WEAPON))`
    // (`ServerGamePacketListenerImpl`): the attack packet never melees.
    let (mut srv, _a, _v1, _v2, aeid) = boot("iron_spear");
    let veid = srv.eid(V1);
    let h1 = srv.health(V1);
    srv.server.players.players.get_mut(&aeid).expect("attacker").attack_strength_ticks = 100;
    combat::handle_attack(&mut srv.server, aeid, veid);
    assert_eq!(srv.health(V1), h1, "a spear's attack packet does nothing");
}

/// One tick of the charge run: close 0.3 blocks along +X and face +X. The fake
/// client's movement packets reset the yaw to 0, so it is pinned every tick.
fn charge_step(srv: &mut TestServer, aeid: i32) {
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.pos.x += 0.3;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
    }
    srv.tick();
}

#[test]
fn charge_hits_after_the_delay_not_before() {
    // iron spear: `delay_ticks 12`, `damage_conditions max_duration_ticks 225,
    // min_relative_speed 4.6`. The attacker closes at 0.3 blocks/tick (6 blocks/s,
    // above the 4.6 relative-speed gate); the victim stands still.
    let (mut srv, mut a, _v1, _v2, aeid) = boot("iron_spear");
    // Only the far victim is in the charge's path: move V1 out of the lane.
    srv.tp(V1, 0.5, 201.0, 8.0);
    srv.tp(V2, 8.0, 201.0, 0.5);
    srv.tick_n(2);
    a.use_item(&mut srv, 0);
    let h0 = srv.health(V2);
    for _ in 0..5 {
        charge_step(&mut srv, aeid);
    }
    assert_eq!(srv.health(V2), h0, "no damage inside the 12-tick delay");
    for _ in 0..12 {
        charge_step(&mut srv, aeid);
    }
    assert!(srv.health(V2) < h0, "the charge hits once ticks_used passes the delay");
}

/// `KineticWeapon.damageEntities` (`KineticWeapon`) runs for every entity the charge reaches, mobs included:
/// a NoAI zombie in the lane takes the charge's damage once the delay passes, as a player victim does above.
#[test]
fn charge_damages_a_mob_in_its_lane_after_the_delay() {
    let (mut srv, mut a, _v1, _v2, aeid) = boot("iron_spear");
    srv.cmd("time set 18000");
    srv.tp(V1, 2.5, 201.0, 8.5);
    srv.tp(V2, 3.5, 201.0, 9.5);
    let zid = srv.summon("minecraft:zombie", 8.0, 201.0, 0.5, "{NoAI:1b,PersistenceRequired:1b}");
    srv.tick_n(2);
    a.use_item(&mut srv, 0);
    let mob_health = |srv: &TestServer| match srv.server.entity_of(zid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("the zombie is gone"),
    };
    let h0 = mob_health(&srv);
    for _ in 0..5 {
        charge_step(&mut srv, aeid);
    }
    assert_eq!(mob_health(&srv), h0, "no damage inside the 12-tick delay");
    for _ in 0..12 {
        charge_step(&mut srv, aeid);
    }
    assert!(mob_health(&srv) < h0, "the charge damages the zombie once ticks_used passes the delay");
}

/// `ItemStack.onUseTick` dispatches a kinetic weapon with
/// `livingEntity.getUsedItemHand().asEquipmentSlot()` (`ItemStack`).
/// The player charge path must snapshot that hand too, not hardcode main hand.
#[test]
fn an_offhand_spear_charges_and_hits() {
    let (mut srv, mut a, _v1, _v2, aeid) = boot("iron_spear");
    srv.give(A, "iron_sword", 1);
    a.hold(&mut srv, "iron_sword");
    a.to_offhand(&mut srv, "iron_spear");
    a.sync(&mut srv, 2);
    srv.tp(V1, 0.5, 201.0, 8.0);
    srv.tp(V2, 8.0, 201.0, 0.5);
    srv.tick_n(2);
    let stack_at = |srv: &TestServer, flat: usize| {
        srv.server.players.players.get(&aeid).expect("attacker").inventory.slots[flat]
            .0
            .clone()
            .expect("hand stack")
    };
    let sword_before = beichen_menu::damage(&stack_at(&srv, 36));
    let spear_before = beichen_menu::damage(&stack_at(&srv, 45));
    a.use_item(&mut srv, 1);
    let h0 = srv.health(V2);
    for _ in 0..17 {
        charge_step(&mut srv, aeid);
    }
    assert!(srv.health(V2) < h0, "the offhand spear charge reaches and hits its target");
    assert!(
        beichen_menu::damage(&stack_at(&srv, 45)) > spear_before,
        "the charged offhand spear takes its own weapon wear"
    );
    assert_eq!(
        beichen_menu::damage(&stack_at(&srv, 36)),
        sword_before,
        "the mainhand sword takes no offhand-spear wear"
    );
}

/// A STAB sends the spear's own `attack_animation` to trackers, not the default
/// WHACK/6: `PiercingWeapon` swings with `getAttackAnimation()`, and
/// `items.json` gives `minecraft:iron_spear` `{duration:19,type:"stab"}`. The
/// swinger is not sent its own swing (`swing(..., false)`).
#[test]
fn stab_broadcasts_the_spear_stab_animation() {
    let (mut srv, mut a, mut v1, _v2, aeid) = boot("iron_spear");
    a.clear_journal();
    v1.clear_journal();
    stab(&mut srv, aeid);
    v1.sync(&mut srv, 2);
    a.sync(&mut srv, 2);
    let seen = v1.all::<wp::SwingAnimation>();
    assert!(
        seen.iter().any(|s| s.entity_id == aeid
            && s.animation == wp::SWING_ANIMATION_STAB
            && s.duration == 19),
        "a stab must send Stab/19 to trackers: got {seen:?}"
    );
    assert!(
        a.all::<wp::SwingAnimation>().is_empty(),
        "the swinger is not sent its own swing"
    );
}

/// A punch with the spear held swings with the held item's animation
/// (`ServerGamePacketListenerImpl`: `getItemInHand(MAIN_HAND)
/// .getAttackAnimation()`), so it is Stab/19 too, not the empty-hand WHACK/6.
#[test]
fn punch_with_a_spear_swings_its_stab_animation() {
    let (mut srv, mut a, mut v1, _v2, aeid) = boot("iron_spear");
    a.clear_journal();
    v1.clear_journal();
    combat::handle_punch(&mut srv.server, aeid);
    v1.sync(&mut srv, 2);
    let seen = v1.all::<wp::SwingAnimation>();
    assert!(
        seen.iter().any(|s| s.entity_id == aeid
            && s.animation == wp::SWING_ANIMATION_STAB
            && s.duration == 19),
        "a punch with a spear held must send Stab/19: got {seen:?}"
    );
}
