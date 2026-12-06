//! Spear targets beyond mobs and players: `PiercingWeapon.canHitEntity`
//! (`PiercingWeapon`) accepts any pickable store entity, and the
//! ray finds them through the per-tick store index (`ensure_activation_mobs`),
//! not a level scan.
//!
//! The end crystal is a store-entity case here: a crystal hit is a real hurt (`mobs/crystal.rs`) and the stab charges
//! its exhaustion (`Player.stabAttack`, `Player`). An armour stand is a `LivingEntity`, so a stab on it wears
//! the spear through `itemAttackInteraction` (`Player`).
//! The interaction case is its hitbox: `Interaction.getDimensions` is the
//! DATA_WIDTH/DATA_HEIGHT box (`Interaction`), so the ray tests
//! that box, not a point. A stab on it does not hurt (`Interaction`).

use beichen_server::gameplay::spear;
use beichen_testkit::{FakeClient, TestServer};

const A: &str = "TargetA";

#[test]
fn stab_ray_finds_an_end_crystal_through_the_store_index() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:iron_spear 1"));
    let aeid = srv.eid(A);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.attack_strength_ticks = 100;
    }
    // `spawn_crystal` is the same spawn the port's end-crystal placement uses
    // (`EndCrystal` without a beam, `EndCrystal`).
    let crystal = beichen_server::gameplay::mobs::crystal::spawn_crystal(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        mc_data::math::Vec3::new(3.0, 202.0, 0.5),
        false,
        None,
    );
    srv.tick_n(2);

    let att = spear::player_attacker(&mut srv.server, aeid, 0).expect("the spear is held");
    let hits = spear::ray_hits(&mut srv.server, &att, att.attack_range());
    assert!(
        hits.iter().any(|h| h.eid == crystal),
        "the end crystal in the lane is a target (hits: {:?})",
        hits.iter().map(|h| h.eid).collect::<Vec<_>>()
    );
}

#[test]
fn a_stab_against_an_interaction_does_not_wear_the_spear() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:iron_spear 1"));
    let aeid = srv.eid(A);
    let interaction = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        beichen_player::entity::store::EntData::Interaction {
            width: 2.0,
            height: 2.0,
            response: false,
            attack: None,
            interaction: None,
        },
        mc_data::math::Vec3::new(3.0, 202.0, 0.5),
        mc_data::math::Vec3::default(),
        0.0,
        0.0,
        None,
    );
    srv.tick_n(2);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.attack_strength_ticks = 100;
    }
    {
        let att = spear::player_attacker(&mut srv.server, aeid, 0).expect("mainhand spear");
        let hits = spear::ray_hits(&mut srv.server, &att, att.attack_range());
        assert!(
            hits.iter().any(|h| h.eid == interaction),
            "the interaction is in the stab ray: {:?}",
            hits.iter().map(|h| h.eid).collect::<Vec<_>>()
        );
    }
    let before = beichen_menu::damage(
        srv.server
            .players.players
            .get(&aeid)
            .expect("attacker")
            .inventory
            .slots[36]
            .0
            .as_ref()
            .expect("mainhand spear"),
    );
    spear::handle_stab(&mut srv.server, aeid);
    assert_eq!(
        srv.server.players.players.get(&aeid).expect("attacker").attack_strength_ticks,
        0,
        "handle_stab reached the attack and reset the swing"
    );
    let after = beichen_menu::damage(
        srv.server
            .players.players
            .get(&aeid)
            .expect("attacker")
            .inventory
            .slots[36]
            .0
            .as_ref()
            .expect("mainhand spear"),
    );
    assert_eq!(
        after, before,
        "an Interaction is not a LivingEntity, so hurtEnemy/postHurtEnemy must not wear the spear"
    );
}

#[test]
fn stab_ray_hits_an_interaction_by_its_width_and_height() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:iron_spear 1"));
    let aeid = srv.eid(A);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.attack_strength_ticks = 100;
    }
    // A 2x2 box centred on the eye line (feet 201 + 1.62) at x=3. A zero-size
    // point at the same centre would miss the ray.
    let interaction = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        beichen_player::entity::store::EntData::Interaction {
            width: 2.0,
            height: 2.0,
            response: false,
            attack: None,
            interaction: None,
        },
        mc_data::math::Vec3::new(3.0, 202.0, 0.5),
        mc_data::math::Vec3::default(),
        0.0,
        0.0,
        None,
    );
    srv.tick_n(2);

    let att = spear::player_attacker(&mut srv.server, aeid, 0).expect("the spear is held");
    let hits = spear::ray_hits(&mut srv.server, &att, att.attack_range());
    assert!(
        hits.iter().any(|h| h.eid == interaction),
        "the interaction's 2x2 box is in the lane (hits: {:?})",
        hits.iter().map(|h| h.eid).collect::<Vec<_>>()
    );
}

/// `PiercingWeapon.canHitEntity` refuses `isInvulnerableToPiercingWeapon()`
/// (`PiercingWeapon`), which is `Entity.isInvulnerable()`
/// (`Entity`): a permanently invulnerable mob in the lane is not a
/// hit. The control is the same zombie before the flag is set.
#[test]
fn stab_ray_skips_a_permanently_invulnerable_mob() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:iron_spear 1"));
    let aeid = srv.eid(A);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.attack_strength_ticks = 100;
    }
    // `{}` skips `finalizeSpawn`: a baby zombie's smaller box changes what the
    // spear reach test can hit.
    let zombie = srv.summon("minecraft:zombie", 3.0, 201.0, 0.5, "{}");
    srv.tick_n(2);

    let att = spear::player_attacker(&mut srv.server, aeid, 0).expect("the spear is held");
    let before = spear::ray_hits(&mut srv.server, &att, att.attack_range());
    assert!(
        before.iter().any(|h| h.eid == zombie),
        "control: the zombie in the lane is a hit (hits: {:?})",
        before.iter().map(|h| h.eid).collect::<Vec<_>>()
    );
    srv.server.entity_of_mut(zombie).expect("zombie").permanently_invulnerable = true;
    let after = spear::ray_hits(&mut srv.server, &att, att.attack_range());
    assert!(
        !after.iter().any(|h| h.eid == zombie),
        "an invulnerable mob is refused as a stab target (hits: {:?})",
        after.iter().map(|h| h.eid).collect::<Vec<_>>()
    );
}

/// A survival player with an iron spear at `(0.5, 201, 0.5)` facing +X, fully recharged. The client must outlive the
/// test body, or the player disconnects.
fn spear_bot(srv: &mut TestServer) -> (i32, FakeClient) {
    srv.setup_platform();
    let mut a = FakeClient::connect(srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    a.sync(srv, 4);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:iron_spear 1"));
    let aeid = srv.eid(A);
    let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
    p.y_rot = -90.0;
    p.x_rot = 0.0;
    p.attack_strength_ticks = 100;
    (aeid, a)
}

fn spear_damage(srv: &TestServer, aeid: i32) -> i32 {
    beichen_menu::damage(
        srv.server.players.players.get(&aeid).expect("attacker").inventory.slots[36].0.as_ref().expect("mainhand spear"),
    )
}

/// `ArmorStand extends LivingEntity` (`ArmorStand`): `Player.stabAttack` ends in `itemAttackInteraction`, whose
/// `hurtEnemy`/`postHurtEnemy` wear the spear for any `LivingEntity` target (`Player`).
#[test]
fn a_stab_on_an_armor_stand_wears_the_spear() {
    let mut srv = TestServer::new().expect("boot");
    let (aeid, _a) = spear_bot(&mut srv);
    let stand = srv.summon("minecraft:armor_stand", 3.0, 201.0, 0.5, "");
    srv.tick_n(2);
    srv.server.players.players.get_mut(&aeid).expect("attacker").attack_strength_ticks = 100;
    {
        let att = spear::player_attacker(&mut srv.server, aeid, 0).expect("mainhand spear");
        let hits = spear::ray_hits(&mut srv.server, &att, att.attack_range());
        assert!(hits.iter().any(|h| h.eid == stand), "the armor stand is in the stab ray");
    }
    let before = spear_damage(&srv, aeid);
    spear::handle_stab(&mut srv.server, aeid);
    assert_eq!(spear_damage(&srv, aeid), before + 1, "the armor stand stab wears the spear by item_damage_per_attack");
}

/// `Player.stabAttack` (`Player`) returns true and charges `causeFoodExhaustion(0.1)` for any stab that
/// hurt its target or dealt knockback; an end crystal is no exception, though it is not a `LivingEntity`, so the spear
/// itself does not wear (`itemAttackInteraction` runs `hurtEnemy` for living targets only).
#[test]
fn a_stab_on_an_end_crystal_costs_exhaustion_without_wearing_the_spear() {
    let mut srv = TestServer::new().expect("boot");
    let (aeid, _a) = spear_bot(&mut srv);
    // Resistance V cancels the blast's damage, and with it the hurt's own exhaustion: only the stab's is left.
    srv.cmd(&format!("effect give {A} minecraft:resistance 1000 4 true"));
    let crystal = beichen_server::gameplay::mobs::crystal::spawn_crystal(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        mc_data::math::Vec3::new(3.0, 202.0, 0.5),
        false,
        None,
    );
    srv.tick_n(2);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.attack_strength_ticks = 100;
        p.food_data.exhaustion_level = 0.0;
    }
    beichen_server::gameplay::health::set_sprinting(&mut srv.server, aeid, true);
    let before = spear_damage(&srv, aeid);
    spear::handle_stab(&mut srv.server, aeid);
    assert!(
        srv.server.entity_of(crystal).is_none_or(|e| e.removed),
        "the stab hurt the crystal, which exploded"
    );
    let e = srv.server.players.players.get(&aeid).expect("attacker").food_data.exhaustion_level;
    assert!((e - 0.1).abs() < 1e-4, "an end crystal stab costs EXHAUSTION_ATTACK, got {e}");
    assert_eq!(spear_damage(&srv, aeid), before, "an end crystal is not a LivingEntity: no hurtEnemy wear");
    assert!(!sprinting(&srv, aeid), "causeExtraKnockback drops the sprint even for a non-living target");
}

fn sprinting(srv: &TestServer, aeid: i32) -> bool {
    srv.server.players.players.get(&aeid).expect("attacker").shared_flag_bits & beichen_player::shared_flags::SPRINTING != 0
}

/// `Player.stabAttack` calls `causeExtraKnockback` (`Player`): `ArmorStand` is a `LivingEntity` with no
/// knockback resistance (`ArmorStand`), so `LivingEntity.knockback` moves it, and `Player.causeExtraKnockback`
/// (`Player`) always damps the attacker's horizontal motion by 0.6 and drops the sprint. The first stab
/// only plays the stand's hit sound; a second one inside the 5-tick window breaks it.
#[test]
fn a_sprinting_stab_knocks_an_armor_stand_back_and_stops_the_sprint() {
    let mut srv = TestServer::new().expect("boot");
    let (aeid, _a) = spear_bot(&mut srv);
    let stand = srv.summon("minecraft:armor_stand", 3.0, 201.0, 0.5, "");
    srv.tick_n(2);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.attack_strength_ticks = 100;
        p.delta = mc_data::math::Vec3::new(1.0, 0.0, 0.0);
    }
    beichen_server::gameplay::health::set_sprinting(&mut srv.server, aeid, true);
    assert!(sprinting(&srv, aeid), "setup: the attacker sprints");
    let vel_before = srv.server.entity_of(stand).expect("stand").vel;
    spear::handle_stab(&mut srv.server, aeid);
    let stand_after = srv.server.entity_of(stand).expect("stand");
    assert!(!stand_after.removed, "the first stab only plays the hit sound");
    assert!(stand_after.vel.x > vel_before.x + 0.1, "the stab pushes the stand along +X (vel {:?})", stand_after.vel);
    assert!(!sprinting(&srv, aeid), "causeExtraKnockback drops the attacker's sprint");
    let dx = srv.server.players.players.get(&aeid).expect("attacker").delta.x;
    assert!((dx - 0.6).abs() < 1e-6, "the attacker's horizontal motion is damped by 0.6, got {dx}");

    // Same tick: inside the 5-tick window, the second stab breaks the stand.
    srv.server.players.players.get_mut(&aeid).expect("attacker").attack_strength_ticks = 100;
    spear::handle_stab(&mut srv.server, aeid);
    assert!(srv.server.entity_of(stand).is_none_or(|e| e.removed), "a second stab within 5 ticks breaks the stand");
}

/// `Player.attack` charges `causeFoodExhaustion(0.1)` once `hurtOrSimulate` lands (`Player`), for any target:
/// a melee hit that explodes an end crystal costs the attacker `EXHAUSTION_ATTACK`.
#[test]
fn a_melee_hit_on_an_end_crystal_costs_exhaustion() {
    let mut srv = TestServer::new().expect("boot");
    let (aeid, mut a) = spear_bot(&mut srv);
    // A bare hand: the melee path is `Player.attack`, not the spear's stab.
    srv.cmd(&format!("clear {A}"));
    // Resistance V cancels the blast's damage, and with it the hurt's own exhaustion: only the swing's is left.
    srv.cmd(&format!("effect give {A} minecraft:resistance 1000 4 true"));
    let crystal = beichen_server::gameplay::mobs::crystal::spawn_crystal(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        mc_data::math::Vec3::new(2.5, 202.0, 0.5),
        false,
        None,
    );
    a.sync(&mut srv, 2);
    srv.server.players.players.get_mut(&aeid).expect("attacker").food_data.exhaustion_level = 0.0;
    a.attack(&mut srv, crystal);
    a.sync(&mut srv, 3);
    assert!(
        srv.server.level(beichen_server::level::LevelId::OVERWORLD).entities.get(crystal).is_none(),
        "the hit exploded the crystal"
    );
    let e = srv.server.players.players.get(&aeid).expect("attacker").food_data.exhaustion_level;
    assert!((e - 0.1).abs() < 1e-3, "a landed melee hit costs EXHAUSTION_ATTACK, got {e}");
}

/// A bare-sword attacker (Resistance V against the crystal's blast) and a fresh end crystal two blocks ahead.
fn sword_vs_crystal(srv: &mut TestServer) -> (i32, FakeClient, i32) {
    let (aeid, mut a) = spear_bot(srv);
    srv.cmd(&format!("clear {A}"));
    srv.cmd(&format!("give {A} minecraft:iron_sword 1"));
    a.hold(srv, "iron_sword");
    srv.cmd(&format!("effect give {A} minecraft:resistance 1000 4 true"));
    let crystal = beichen_server::gameplay::mobs::crystal::spawn_crystal(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        mc_data::math::Vec3::new(2.5, 202.0, 0.5),
        false,
        None,
    );
    a.sync(srv, 20);
    (aeid, a, crystal)
}

/// `Player.attack` → `causeExtraKnockback` (`Player`): for a non-living target (`Entity.push`) the attacker
/// still loses its sprint, as for a living one.
#[test]
fn a_sprinting_melee_hit_on_an_end_crystal_drops_the_sprint() {
    let mut srv = TestServer::new().expect("boot");
    let (aeid, mut a, crystal) = sword_vs_crystal(&mut srv);
    beichen_server::gameplay::health::set_sprinting(&mut srv.server, aeid, true);
    assert!(sprinting(&srv, aeid), "setup: the attacker sprints");
    a.attack_queued(crystal);
    srv.tick();
    assert!(
        srv.server.level(beichen_server::level::LevelId::OVERWORLD).entities.get(crystal).is_none(),
        "the hit exploded the crystal"
    );
    assert!(!sprinting(&srv, aeid), "causeExtraKnockback drops the sprint for a non-living target");
}

/// `Player.attack` runs `doSweepAttack` for any target once `isSweepAttack` holds (`Player`, nothing in
///  needs a `LivingEntity`): a full-strength, grounded, non-sprinting sword hit on a crystal sends the
/// `SWEEP_ATTACK` particle.
#[test]
fn a_sweeping_sword_hit_on_an_end_crystal_sends_the_sweep_particle() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut srv = TestServer::new().expect("boot");
    let (_aeid, mut a, crystal) = sword_vs_crystal(&mut srv);
    a.clear_journal();
    a.attack_from_here(&mut srv, crystal);
    a.sync(&mut srv, 3);
    let sweep = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:sweep_attack").expect("particle");
    let seen: Vec<i32> = a.all::<wp::LevelParticles>().into_iter().map(|p| p.particle.particle_type).collect();
    assert!(seen.contains(&sweep), "the sweep particle follows a landed hit on a crystal; saw {seen:?}");
}

/// The attacker's horizontal delta right after one punch on a crystal two blocks ahead, from a zero delta.
fn delta_after_crystal_punch(sprint: bool) -> (f64, f64) {
    let mut srv = TestServer::new().expect("boot");
    let (aeid, mut a, crystal) = sword_vs_crystal(&mut srv);
    srv.server.players.players.get_mut(&aeid).expect("attacker").delta = mc_data::math::Vec3::default();
    if sprint {
        beichen_server::gameplay::health::set_sprinting(&mut srv.server, aeid, true);
    }
    a.attack_queued(crystal);
    srv.tick();
    let d = srv.server.players.players.get(&aeid).expect("attacker").delta;
    (d.x, d.z)
}

/// `causeExtraKnockback` damps the CURRENT delta by 0.6 after `hurtOrSimulate` (`Player`), and the crystal's
/// blast has already pushed the attacker by then (`ServerExplosion`): a sprinting punch ends with the blast
/// push times 0.6 on x and z, not with the pre-hit delta times 0.6. The control is the same punch without sprint.
#[test]
fn a_sprinting_crystal_punch_damps_the_blast_push() {
    let (cx, cz) = delta_after_crystal_punch(false);
    assert!(cx.abs() + cz.abs() > 0.05, "control: the blast pushes the attacker (delta {cx}, {cz})");
    let (sx, sz) = delta_after_crystal_punch(true);
    assert!((sx - cx * 0.6).abs() < 1e-4, "x: {sx} should be the blast push {cx} times 0.6");
    assert!((sz - cz * 0.6).abs() < 1e-4, "z: {sz} should be the blast push {cz} times 0.6");
}
