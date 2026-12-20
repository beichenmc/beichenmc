//! Lunge (`post_piercing_attack`) through the melee path, driven by a spear.
//!
//! Vanilla: `Player.attack` runs `postPiercingAttack()` after the hit
//! (`Player`), and `EnchantmentHelper.doPostPiercingAttackEffects`
//! applies the mainhand weapon's `post_piercing_attack` effects to the user
//! (`EnchantmentHelper`, `Enchantment`). Lunge
//! (`data/minecraft/enchantment/lunge.json`) is an `all_of` of
//! change_item_damage 1, apply_exhaustion 4 + 4·(lvl-1), apply_impulse
//! direction (0,0,1) · coordinate scale (1,0,1) · 0.458·lvl
//! (`ApplyEntityImpulse`, `Vec3`) and a sound. Its
//! requirements: not riding, not fall-flying, not in water, and (not a player,
//! or creative, or food >= 7).
//!
//! The stab goes through `spear::handle_stab`, the call the STAB player action
//! makes, so the reads happen with no server tick in between. The
//! packet path's barrier ticks a load-dependent number of times, which would
//! make the food and exhaustion reads timing-dependent.

use beichen_server::gameplay::spear;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::DataComponent;

const A: &str = "LungeA";
const V: &str = "LungeV";

/// Two survival players on the platform; the attacker holds a
/// `diamond_spear`, enchanted with `enchant` (`name:level`) when given.
fn boot(enchant: Option<&str>) -> (TestServer, FakeClient, FakeClient, i32, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let v = FakeClient::connect(&mut srv, V);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let item = match enchant {
        Some(e) => format!("minecraft:diamond_spear[enchantments={{{e}}}]"),
        None => "minecraft:diamond_spear".to_string(),
    };
    srv.cmd(&format!("give {A} {item} 1"));
    a.hold(&mut srv, "diamond_spear");
    a.sync(&mut srv, 4);
    let (aeid, veid) = (srv.eid(A), srv.eid(V));
    (srv, a, v, aeid, veid)
}

/// `damage` component of the attacker's held stack (0 when undamaged).
fn held_damage(srv: &TestServer, eid: i32) -> i32 {
    let p = srv.server.players.players.get(&eid).expect("attacker");
    let stack = p.inventory.slots[36 + p.inventory.selected as usize].0.as_ref();
    match stack.and_then(|s| s.patch.get_named("damage")) {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

struct Swing {
    exhaustion: f32,
    delta_x: f64,
    durability: i32,
}

/// One melee hit from a clean slate: full attack strength, facing +X (yaw -90)
/// at a victim two blocks away, zero exhaustion and velocity beforehand.
fn swing(srv: &mut TestServer, aeid: i32, veid: i32) -> Swing {
    let dur0 = held_damage(srv, aeid);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.delta = Vec3::default();
        p.food_data.exhaustion_level = 0.0;
    }
    // A spear never runs `Player.attack` from the attack packet
    // (`ServerGamePacketListenerImpl`); its hit is the STAB action.
    let _ = veid;
    spear::handle_stab(&mut srv.server, aeid);
    let p = srv.server.players.players.get(&aeid).expect("attacker");
    Swing {
        exhaustion: p.food_data.exhaustion_level,
        delta_x: p.delta.x,
        durability: held_damage(srv, aeid) - dur0,
    }
}

#[test]
fn plain_spear_hit_has_no_lunge_effects() {
    let (mut srv, _a, _v, aeid, veid) = boot(None);
    let s = swing(&mut srv, aeid, veid);
    assert!(
        (s.exhaustion - 0.1).abs() < 1e-4,
        "a landed melee hit costs 0.1 exhaustion (Player): {}",
        s.exhaustion
    );
    assert!(s.delta_x.abs() < 1e-9, "no lunge, no impulse: {}", s.delta_x);
}

#[test]
fn lunge_enchanted_spear_costs_exhaustion_durability_and_pushes_forward() {
    // Control: the same hit without the enchant fixes the melee's own cost.
    let (mut srv, _a, _v, aeid, veid) = boot(None);
    let base = swing(&mut srv, aeid, veid);
    drop(srv);

    // lunge 2 at food 20 (the player's default): `all_of` fires.
    let (mut srv, _a, _v, aeid, veid) = boot(Some("lunge:2"));
    let s = swing(&mut srv, aeid, veid);

    // apply_exhaustion 4 + 4·(2-1) = 8.0 on top of the melee's 0.1.
    assert!(
        (s.exhaustion - (0.1 + 8.0)).abs() < 1e-4,
        "lunge 2 exhaustion: {} (want 8.1)",
        s.exhaustion
    );
    // apply_impulse: forwards (0,0,1) rotated by yaw -90 is +X; x/z scale 1,
    // magnitude 0.458·2 = 0.916 (lunge.json impulse magnitude).
    assert!(
        (s.delta_x - 0.916).abs() < 1e-4,
        "lunge 2 impulse along +X: {} (want 0.916)",
        s.delta_x
    );
    // change_item_damage 1.0 on top of the melee's own durability hit.
    assert_eq!(
        s.durability,
        base.durability + 1,
        "lunge adds one durability (lunge.json change_item_damage)"
    );
}

#[test]
fn lunge_does_not_fire_below_food_seven() {
    // The `player.food.level >= 7` term of lunge's requirements: at food 6 the
    // lunge effect is gated off, leaving the plain melee cost.
    let (mut srv, _a, _v, aeid, veid) = boot(None);
    let base = swing(&mut srv, aeid, veid);
    drop(srv);

    let (mut srv, _a, _v, aeid, veid) = boot(Some("lunge:2"));
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.food = 6;
        p.food_data.food_level = 6;
    }
    let s = swing(&mut srv, aeid, veid);
    assert!(
        (s.exhaustion - 0.1).abs() < 1e-4,
        "food 6 gates lunge off: exhaustion {}",
        s.exhaustion
    );
    assert!(s.delta_x.abs() < 1e-9, "food 6 gates lunge off: impulse {}", s.delta_x);
    assert_eq!(s.durability, base.durability, "food 6 gates lunge off: durability");
}

#[test]
fn lunge_is_blocked_in_water_and_allowed_in_dry_air() {
    let (mut srv, _a, _v, aeid, veid) = boot(None);
    let base = swing(&mut srv, aeid, veid);
    drop(srv);

    // Mid-air outside water: lunge still fires normally.
    let (mut srv, _a, _v, aeid, veid) = boot(Some("lunge:2"));
    srv.tp(A, 0.5, 202.0, 0.5);
    srv.player_mut(A).on_ground = false;
    let air = swing(&mut srv, aeid, veid);
    assert!(
        (air.delta_x - 0.916).abs() < 1e-4,
        "lunge 2 fires in dry air: {} (want 0.916)",
        air.delta_x
    );
    assert!(
        (air.exhaustion - 8.0).abs() < 1e-4,
        "lunge 2 exhausts in dry air (no hit): {}",
        air.exhaustion
    );
    drop(srv);

    // Standing in water: `is_in_water: false` predicate blocks lunge completely.
    let (mut srv, _a, _v, aeid, veid) = boot(Some("lunge:2"));
    srv.cmd("setblock 0 201 0 minecraft:water");
    srv.tp(A, 0.5, 201.0, 0.5);
    let wet = swing(&mut srv, aeid, veid);
    assert!(
        wet.delta_x.abs() < 1e-9,
        "lunge must not fire in water: delta_x={}",
        wet.delta_x
    );
    assert!(
        (wet.exhaustion - 0.1).abs() < 1e-4,
        "lunge must not add exhaustion in water: {}",
        wet.exhaustion
    );
    assert_eq!(
        wet.durability, base.durability,
        "lunge must not add extra durability in water"
    );
}

#[test]
fn lunge_is_blocked_while_fall_flying() {
    let (mut srv, _a, _v, aeid, veid) = boot(None);
    let base = swing(&mut srv, aeid, veid);
    drop(srv);

    let (mut srv, _a, _v, aeid, veid) = boot(Some("lunge:2"));
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.pose = beichen_player::pose::FALL_FLYING;
        p.shared_flag_bits |= beichen_player::shared_flags::FALL_FLYING;
    }
    let s = swing(&mut srv, aeid, veid);
    assert!(s.delta_x.abs() < 1e-9, "fall flying blocks lunge: {}", s.delta_x);
    assert!((s.exhaustion - 0.1).abs() < 1e-4, "fall flying blocks lunge exhaustion: {}", s.exhaustion);
    assert_eq!(s.durability, base.durability, "fall flying blocks lunge durability");
}

#[test]
fn lunge_cooldown_blocks_second_lunge_without_blocking_stab_damage_and_expires() {
    use beichen_server::hooks::{EventMask, GameHooks, HostOps};
    use std::sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    };

    struct LungeCooldownStub {
        ticks: i32,
        last_level: Arc<AtomicI32>,
    }

    impl GameHooks for LungeCooldownStub {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY
        }
        fn on_lunge_cooldown(&mut self, _host: &mut dyn HostOps, _player: i32, level: i32) -> i32 {
            self.last_level.store(level, Ordering::SeqCst);
            self.ticks
        }
    }

    let (mut srv, _a, _v, aeid, veid) = boot(None);
    let base = swing(&mut srv, aeid, veid);
    drop(srv);

    let (mut srv, mut a, _v, aeid, veid) = boot(Some("lunge:2"));
    let last_level = Arc::new(AtomicI32::new(-1));
    srv.server.set_game_hooks(Box::new(LungeCooldownStub {
        ticks: 200,
        last_level: Arc::clone(&last_level),
    }));

    // 1st stab: lunge fires, passes level 2 to the hook, and applies 200-tick cooldown.
    let first = swing(&mut srv, aeid, veid);
    assert_eq!(last_level.load(Ordering::SeqCst), 2, "hook must receive lunge level 2");
    assert!((first.delta_x - 0.916).abs() < 1e-4, "1st lunge impulse: {}", first.delta_x);
    assert!((first.exhaustion - 8.1).abs() < 1e-4, "1st lunge exhaustion: {}", first.exhaustion);
    assert_eq!(first.durability, base.durability + 1, "1st lunge durability");
    assert_eq!(
        srv.server.players.players.get(&aeid).and_then(|p| p.item_cooldowns.get("minecraft:lunge").copied()),
        Some(200),
        "1st lunge must set minecraft:lunge cooldown"
    );

    // Clear hurt immunity and reset positions so the 2nd stab measures real spear damage while on cooldown.
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    {
        let vp = srv.server.players.players.get_mut(&veid).expect("victim");
        vp.damage_cooldown_time = 0;
        vp.health = 20.0;
    }
    let hp_before = srv.server.players.players.get(&veid).expect("victim").health;

    // 2nd stab inside cooldown: spear damage lands, zero lunge impulse/exhaustion/extra durability.
    let second = swing(&mut srv, aeid, veid);
    let hp_after = srv.server.players.players.get(&veid).expect("victim").health;
    assert!(hp_after < hp_before, "2nd stab must still deal spear damage ({hp_before} -> {hp_after})");
    assert!(second.delta_x.abs() < 1e-9, "cooldown must block lunge impulse: {}", second.delta_x);
    assert!((second.exhaustion - 0.1).abs() < 1e-4, "cooldown must block lunge exhaustion: {}", second.exhaustion);
    assert_eq!(second.durability, base.durability, "cooldown must block extra lunge durability");

    // Advance cooldown to expiry (1 tick left -> ticked to 0 and removed) and confirm lunge fires again.
    srv.server
        .players
        .players
        .get_mut(&aeid)
        .expect("attacker")
        .item_cooldowns
        .insert("minecraft:lunge".to_string(), 1);
    a.sync(&mut srv, 2);
    assert!(
        !srv.server
            .players
            .players
            .get(&aeid)
            .expect("attacker")
            .item_cooldowns
            .contains_key("minecraft:lunge"),
        "minecraft:lunge cooldown must expire and clear"
    );

    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    {
        let ap = srv.server.players.players.get_mut(&aeid).expect("attacker");
        ap.food = 20;
        ap.food_data.food_level = 20;
    }
    srv.server.players.players.get_mut(&veid).expect("victim").damage_cooldown_time = 0;
    let third = swing(&mut srv, aeid, veid);
    assert!((third.delta_x - 0.916).abs() < 1e-4, "lunge must fire again after cooldown expires: {}", third.delta_x);
    assert!((third.exhaustion - 8.1).abs() < 1e-4, "lunge exhaustion after expiry: {}", third.exhaustion);
    assert_eq!(third.durability, base.durability + 1, "lunge durability after expiry");
}
