//! Gameplay parity regression tests for the 2026-12-16 repair wave:
//! - zombie melee keeps its attack goal and look pitch (no head nodding),
//! - slime random-direction turns stay within vanilla's 90 deg/tick shortest
//!   arc (the reported 319 deg/2.4 s is the 0..360 wrap plus allowed turns),
//!   and a targeted slime tracks at 10 deg/tick,
//! - piglin 8-slot inventory storage + NBT persistence,
//! - spawn head yaw == body yaw and stationary body/head rotation,
//! - breeze Sliding pose, inhale sound, creative target exclusion,
//! - villager competitor POI ticket release and merchant screen titles.

use beichen_player::entity::living::{mob_from_nbt, mob_to_nbt, BreezePose, MobVariant};
use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_player::{pack_degrees, GAMEMODE_CREATIVE, GAMEMODE_SURVIVAL};
use beichen_server::gameplay::mobs as server_mobs;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer as _;
use mc_ai::control::MoveControl;
use mc_data::item::Item;
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::TextContent;

const N: &str = "ParityT";

fn item(name: &str) -> Item {
    Item::from_name(name).unwrap_or_else(|| panic!("item {name}"))
}

fn wrap_delta(delta: f32) -> f32 {
    let mut d = delta % 360.0;
    if d > 180.0 {
        d -= 360.0;
    }
    if d < -180.0 {
        d += 360.0;
    }
    d
}

fn summon_item(srv: &mut TestServer, name: &str, count: i32, x: f64, y: f64, z: f64) -> i32 {
    srv.summon_eid(
        "minecraft:item",
        x,
        y,
        z,
        &format!(r#"{{Item:{{id:"minecraft:{name}",count:{count}}}}}"#),
    )
}

fn piglin_inventory(srv: &TestServer, eid: i32) -> &beichen_player::entity::living::VillagerInventory {
    let e = srv.server.entity_of(eid).expect("piglin");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    match &mob.variant {
        MobVariant::Piglin { inventory, .. } => inventory,
        _ => panic!("not a piglin"),
    }
}

#[test]
fn piglin_keeps_picked_up_gold_nuggets_in_its_eight_slot_inventory() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    let piglin = srv.summon_eid(
        "minecraft:piglin",
        2.5,
        201.0,
        0.5,
        r#"{IsBaby:0b,PersistenceRequired:1b,HandItems:[{id:"minecraft:crossbow",count:1},{}]}"#,
    );
    let nuggets = summon_item(&mut srv, "gold_nugget", 10, 2.5, 201.0, 1.5);
    srv.tick_n(10);
    assert!(
        srv.server.entity_of(nuggets).is_none(),
        "the nugget item entity must be consumed into the piglin inventory, not thrown back"
    );
    assert_eq!(
        piglin_inventory(&srv, piglin).count_item(item("minecraft:gold_nugget")),
        10,
        "the gold nugget stack is stored in the piglin's 8-slot inventory"
    );
    let loose_items = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Item { .. }))
        .count();
    assert_eq!(loose_items, 0, "nothing is thrown back out while the inventory has space");

    // The inventory round-trips through the mob NBT save/load path.
    let mob = match &srv.server.entity_of(piglin).expect("piglin").data {
        EntData::Mob(m) => m,
        _ => panic!("piglin is not a mob"),
    };
    let mut tag = mc_nbt::Compound::new();
    mob_to_nbt(mob, &mut tag);
    let back = mob_from_nbt("minecraft:piglin", &tag).expect("piglin reloads");
    let MobVariant::Piglin { inventory, .. } = &back.variant else { panic!("reloaded piglin") };
    assert_eq!(
        inventory.count_item(item("minecraft:gold_nugget")),
        10,
        "the piglin inventory is saved as Inventory and restored on load"
    );
}

#[test]
fn a_full_piglin_inventory_does_not_re_pick_up_dropped_overflow() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    let piglin = srv.summon_eid(
        "minecraft:piglin",
        2.5,
        201.0,
        0.5,
        r#"{IsBaby:0b,PersistenceRequired:1b,HandItems:[{id:"minecraft:crossbow",count:1},{}]}"#,
    );
    if let Some(EntData::Mob(mob)) = srv
        .server
        .overworld_mut()
        .entities
        .iter_mut()
        .find(|e| e.eid == piglin)
        .map(|e| &mut e.data)
    {
        if let MobVariant::Piglin { inventory, .. } = &mut mob.variant {
            for slot in 0..8 {
                let mut stack = beichen_player::entity::living::empty_stack();
                stack.item = item("minecraft:stone");
                stack.count = 64;
                inventory.set_item(slot, stack);
            }
        }
    }
    let nuggets = summon_item(&mut srv, "gold_nugget", 4, 2.5, 201.0, 1.5);
    srv.tick_n(30);
    // The full inventory refuses the pickup; the item stays on the ground
    // instead of looping pickup -> overflow throw -> pickup.
    assert!(
        srv.server.entity_of(nuggets).is_some_and(|e| !e.removed),
        "a full inventory refuses the pickup instead of looping"
    );
}

#[test]
fn zombie_melee_keeps_look_pitch_and_attack_goal_without_nodding() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    // Sneaking lowers the player's eyes, giving the zombie a clearly non-zero
    // downward look pitch while it attacks.
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 2);
    let zombie = srv.summon_eid(
        "minecraft:zombie",
        1.3,
        201.0,
        0.5,
        "{IsBaby:0b,PersistenceRequired:1b}",
    );

    // Wait until the attack goal (priority 3) is running in melee range
    // (game time has to pass the initial canUse cooldown).
    let mut started = false;
    for _ in 0..100 {
        srv.player_mut(N).health = 20.0;
        srv.tick();
        if let Some(EntData::Mob(m)) = srv.server.entity_of(zombie).map(|e| &e.data) {
            let running = m.ai.goals.available.iter().any(|g| g.priority == 3 && g.running);
            if running {
                started = true;
                break;
            }
        }
    }
    assert!(started, "the zombie's melee attack goal starts in melee range");

    // End the current path exactly as the stuck timeout does while the zombie
    // is already in melee range: the goal must stay running and keep looking.
    if let Some(EntData::Mob(m)) = srv.server.entity_of_mut(zombie).map(|e| &mut e.data) {
        m.ai.navigation.stop();
    }

    let mut stopped = 0;
    let mut zero_pitch = 0;
    let mut min_abs_pitch = f32::MAX;
    let mut pitches = Vec::new();
    for _ in 0..40 {
        srv.player_mut(N).health = 20.0;
        srv.tick();
        let (x_rot, running) = match srv.server.entity_of(zombie) {
            Some(e) => match &e.data {
                EntData::Mob(m) => (
                    e.x_rot,
                    m.ai.goals.available.iter().any(|g| g.priority == 3 && g.running),
                ),
                _ => panic!("zombie data"),
            },
            None => panic!("zombie gone"),
        };
        pitches.push((x_rot, running));
        if !running {
            stopped += 1;
        }
        if x_rot.abs() < 2.0 {
            zero_pitch += 1;
        }
        min_abs_pitch = min_abs_pitch.min(x_rot.abs());
    }
    assert_eq!(stopped, 0, "MeleeAttackGoal stops in melee range; pitches={pitches:?}");
    assert_eq!(zero_pitch, 0, "zombie pitch resets to 0 while attacking (nodding); pitches={pitches:?}");
    assert!(min_abs_pitch > 5.0, "pitch stays at the downward target pitch: {min_abs_pitch}; pitches={pitches:?}");
}

#[test]
fn slime_turns_take_the_shortest_arc_and_target_look_is_ten_degrees() {
    // From yaw 0 to a heading of 301: the shortest arc is -59, not +301.
    // `rotlerp` normalizes the result to 0..360 (301), the same vanilla
    // representation whose raw difference looked like a 301-degree spin.
    let wrapped = MoveControl::rotlerp(0.0, 301.0, 90.0);
    assert!((wrapped - 301.0).abs() < 1e-3, "vanilla 0..360 normalization: {wrapped}");
    assert!(
        (wrap_delta(wrapped - 0.0) + 59.0).abs() < 1e-3,
        "the actual turn is -59 degrees, got {}",
        wrap_delta(wrapped)
    );

    // Random-direction slime (no target): every tick turns at most 90 deg
    // (vanilla CubeMobMoveControl), yaw stays 0..360, and new random headings
    // are at least 40 ticks apart (not every hop).
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    let slime = srv.summon_eid("minecraft:slime", 10.5, 201.0, 10.5, "{Size:1}");
    let mut prev_y = 0.0f32;
    let mut prev_dir = f32::NAN;
    let mut dir_changes = Vec::new();
    for tick in 0..160u32 {
        srv.tick();
        let e = srv.server.entity_of(slime).expect("slime");
        let (y, dir) = match &e.data {
            EntData::Mob(m) => (e.y_rot, m.ai.state.slime_dir_rot),
            _ => panic!("slime data"),
        };
        let delta = wrap_delta(y - prev_y);
        assert!(delta.abs() <= 90.01, "slime yaw step {delta} exceeds vanilla 90 deg/tick at tick {tick}");
        assert!((0.0..=360.0).contains(&y), "slime yaw normalized 0..360, got {y}");
        if !prev_dir.is_nan() && (dir - prev_dir).abs() > 0.01 {
            dir_changes.push(tick);
        }
        prev_dir = dir;
        prev_y = y;
    }
    assert!(!dir_changes.is_empty(), "the random-direction goal picked a heading");
    for w in dir_changes.windows(2) {
        assert!(
            w[1] - w[0] >= 40,
            "random headings changed only {0} ticks apart (vanilla is 40..100 ticks, not every hop): {dir_changes:?}",
            w[1] - w[0]
        );
    }

    // Targeted slime: `look_at` turns 10 deg/tick toward the player and locks
    // onto the west heading (90 deg, atan2 table error ~2 deg).
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    let slime = srv.summon_eid("minecraft:slime", 4.5, 201.0, 0.5, "{Size:1}");
    let mut prev_y = 0.0f32;
    let mut had_target = false;
    let mut final_yaw = 0.0f32;
    for tick in 0..100u32 {
        srv.player_mut(N).health = 20.0;
        srv.tick();
        let e = srv.server.entity_of(slime).expect("slime");
        let (y, has_target) = match &e.data {
            EntData::Mob(m) => (e.y_rot, m.ai.state.target.is_some()),
            _ => panic!("slime data"),
        };
        let delta = wrap_delta(y - prev_y);
        if has_target {
            had_target = true;
            assert!(
                delta.abs() <= 10.01,
                "targeted slime turns at most 10 deg/tick via lookAt, stepped {delta} at tick {tick}"
            );
        }
        prev_y = y;
        final_yaw = y;
    }
    assert!(had_target, "the slime acquired the survival player as its target");
    let e = srv.server.entity_of(slime).expect("slime");
    let (sp, pp) = (e.pos, srv.player(N).pos);
    let expected_yaw = (mc_ai::mth::atan2(pp.z - sp.z, pp.x - sp.x) as f32 * mc_ai::mth::RAD_TO_DEG) - 90.0;
    assert!(
        wrap_delta(final_yaw - expected_yaw).abs() < 12.0,
        "targeted slime faces the player (expected ~{expected_yaw}, got {final_yaw})"
    );
}

/// A mob spawned with a non-south rotation must start with head and body yaw
/// equal to the spawn yaw in both the persistent AI body and the pairing
/// `AddEntity` packet (`Entity.snapTo` sets `yRot`/`yHeadRot`/`yBodyRot`).
#[test]
fn spawned_mob_starts_with_head_yaw_equal_to_spawn_yaw() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);

    // `/summon ... {Rotation:[135.0f,0.0f]}` goes through the NBT loader.
    let cow = srv.summon_eid(
        "minecraft:cow",
        2.5,
        201.0,
        0.5,
        r#"{Rotation:[135.0f,0.0f],NoAI:1b}"#,
    );
    {
        let e = srv.server.entity_of(cow).expect("summoned cow");
        assert!(
            (e.y_rot - 135.0).abs() < 1.0,
            "the spawn yaw comes from the NBT Rotation tag, got {}",
            e.y_rot
        );
        let EntData::Mob(mob) = &e.data else { panic!("cow is a mob") };
        assert!(
            (mob.ai.state.y_rot - e.y_rot).abs() < 1e-3,
            "AI body yaw starts at the spawn yaw: {} vs {}",
            mob.ai.state.y_rot,
            e.y_rot
        );
        assert!(
            (mob.ai.state.y_head_rot - e.y_rot).abs() < 1e-3,
            "head yaw starts at the spawn yaw, not 0 (south): {} vs {}",
            mob.ai.state.y_head_rot,
            e.y_rot
        );
        assert!(
            (mob.ai.state.y_body_rot - e.y_rot).abs() < 1e-3,
            "body yaw starts at the spawn yaw: {} vs {}",
            mob.ai.state.y_body_rot,
            e.y_rot
        );
    }
    c.sync(&mut srv, 2);
    let add = c
        .all::<wp::AddEntity>()
        .into_iter()
        .find(|p| p.id == cow)
        .expect("cow AddEntity pairing");
    assert_eq!(add.y_rot.0, pack_degrees(135.0), "AddEntity body yaw is the spawn yaw");
    assert_eq!(
        add.y_head_rot.0,
        pack_degrees(135.0),
        "AddEntity head yaw matches the spawn yaw instead of 0 (south)"
    );

    // `/summon <type> <pos>` (plain `add_mob` path) with an explicit yaw.
    let feet = mc_data::math::Vec3::new(4.5, 201.0, 2.5);
    let eid = server_mobs::spawn_mob_finalized(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:cow",
        feet,
        210.0,
        "command",
    )
    .expect("plain spawn succeeds");
    let e = srv.server.entity_of(eid).expect("plain cow");
    assert!((e.y_rot - 210.0).abs() < 1e-3);
    let EntData::Mob(mob) = &e.data else { panic!("cow is a mob") };
    assert!((mob.ai.state.y_head_rot - 210.0).abs() < 1e-3, "plain add_mob seeds head yaw");
    assert!((mob.ai.state.y_body_rot - 210.0).abs() < 1e-3, "plain add_mob seeds body yaw");
}

/// `BodyRotationControl` runs every tick and drives the persistent
/// `y_body_rot` toward `y_head_rot` for a stationary mob; `sync_mob_body` must
/// not re-seed body yaw from `Entity.y_rot` (which still faces west).
#[test]
fn stationary_mob_rotates_body_toward_head_through_body_rotation_control() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    let cow = srv.summon_eid(
        "minecraft:cow",
        4.5,
        201.0,
        8.5,
        r#"{Rotation:[90.0f,0.0f]}"#,
    );
    // Keep the mob stationary: only the injected look target drives rotation.
    if let Some(EntData::Mob(mob)) = srv
        .server
        .entity_of_mut(cow)
        .map(|e| &mut e.data)
    {
        mob.ai.goals.available.clear();
        mob.ai.targets.available.clear();
        mob.ai.brain = None;
    }

    let (tx, ty, tz) = (14.5_f64, 201.0 + 1.3, 8.5_f64);
    let expected = (mc_ai::mth::atan2(tz - 8.5, tx - 4.5) as f32 * mc_ai::mth::RAD_TO_DEG) - 90.0;
    let mut prev_head = 90.0_f32;
    let mut prev_body = 90.0_f32;
    let mut body_steps = 0usize;
    for tick in 0..80 {
        if let Some(EntData::Mob(mob)) = srv
            .server
            .entity_of_mut(cow)
            .map(|e| &mut e.data)
        {
            mob.ai
                .controls
                .look_control
                .set_look_at(tx, ty, tz, 10.0, 40.0);
        }
        srv.tick();
        let e = srv.server.entity_of(cow).expect("cow");
        assert!(
            (e.y_rot - 90.0).abs() < 1e-3,
            "a stationary mob's body entity yaw stays at its spawn yaw: {}",
            e.y_rot
        );
        let EntData::Mob(mob) = &e.data else { panic!("cow is a mob") };
        let (head, body) = (mob.ai.state.y_head_rot, mob.ai.state.y_body_rot);
        let dh = wrap_delta(head - prev_head);
        let db = wrap_delta(body - prev_body);
        assert!(
            dh.abs() <= 10.01,
            "head yaw turns at most 10 deg/tick, stepped {dh} at tick {tick} (head {head})"
        );
        assert!(
            db.abs() <= 25.0,
            "body yaw follows without a cross-body snap, stepped {db} at tick {tick} (body {body})"
        );
        if db.abs() > 1.0 {
            body_steps += 1;
        }
        prev_head = head;
        prev_body = body;
    }
    assert!(
        body_steps >= 5,
        "the body rotated toward the head in several ticks, not by snapping: {body_steps} steps"
    );
    let e = srv.server.entity_of(cow).expect("cow");
    let EntData::Mob(mob) = &e.data else { panic!("cow is a mob") };
    assert!(
        wrap_delta(mob.ai.state.y_head_rot - expected).abs() < 3.0,
        "the head faces the target yaw (~{expected}), got {}",
        mob.ai.state.y_head_rot
    );
    assert!(
        wrap_delta(mob.ai.state.y_body_rot - expected).abs() < 3.0,
        "the body follows the head to the target yaw (~{expected}), got {}",
        mob.ai.state.y_body_rot
    );
}

fn boot_breeze() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    (srv, c)
}

/// `Slide.start` sets the jump machine's `Sliding` pose (synced as
/// `Pose.SLIDING`), keeps it while the walk runs, and restores `Standing`
/// when the slide finishes.
#[test]
fn breeze_slide_sets_the_sliding_pose_and_restores_standing() {
    let (mut srv, mut c) = boot_breeze();
    c.sync(&mut srv, 4);
    let breeze = srv.summon_eid(
        "minecraft:breeze",
        3.5,
        201.0,
        0.5,
        r#"{Tags:["t"]}"#,
    );
    c.sync(&mut srv, 2);
    // Three blocks from the player: `LongJump.tooCloseForJump` refuses the
    // jump, so the priority-4 `Slide` starts once the breeze is grounded.
    c.clear_journal();
    let mut saw_sliding = false;
    let mut saw_slide_walk = false;
    let mut restored_standing = false;
    for _ in 0..600 {
        c.sync(&mut srv, 1);
        let e = srv.server.entity_of(breeze).expect("breeze");
        let EntData::Mob(mob) = &e.data else { panic!("breeze") };
        let MobVariant::Breeze { jump, .. } = &mob.variant else { panic!("breeze variant") };
        let walking = !mob.ai.navigation.is_done();
        if jump.pose == BreezePose::Sliding {
            saw_sliding = true;
            saw_slide_walk |= walking;
        }
        if saw_sliding && jump.pose == BreezePose::Standing {
            restored_standing = true;
            break;
        }
    }
    assert!(saw_sliding, "Slide.start sets jump pose Sliding");
    assert!(saw_slide_walk, "the breeze walks while the Sliding pose is held");
    assert!(restored_standing, "Slide restores Standing when the slide finishes");
    let poses: Vec<i32> = c
        .all::<wp::SetEntityData>()
        .into_iter()
        .filter(|p| p.id == breeze)
        .flat_map(|p| p.items)
        .filter(|it| it.index == 6)
        .filter_map(|it| match it.value {
            EntityDataValue::Pose(pose) => Some(pose),
            _ => None,
        })
        .collect();
    assert!(
        poses.contains(&beichen_player::pose::SLIDING),
        "the synced metadata pose is Pose.SLIDING during the slide: {poses:?}"
    );
}

/// `Shoot.start` plays `minecraft:entity.breeze.inhale` (volume 1.0, HOSTILE
/// source) when the 20-tick shooting window opens.
#[test]
fn breeze_plays_the_inhale_sound_when_entering_the_shoot_window() {
    let (mut srv, mut c) = boot_breeze();
    c.sync(&mut srv, 4);
    let breeze = srv.summon_eid(
        "minecraft:breeze",
        8.5,
        201.0,
        0.5,
        r#"{Tags:["t"]}"#,
    );
    // Keep the jump machine idle and arm `BREEZE_SHOOT` so only the Shoot cycle runs.
    if let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(breeze).map(|e| &mut e.data) {
        if let MobVariant::Breeze { jump, .. } = &mut mob.variant {
            jump.cooldown = 100_000;
            jump.shoot = 100_000;
        }
    }
    c.sync(&mut srv, 2);
    c.clear_journal();
    for _ in 0..40 {
        c.sync(&mut srv, 1);
    }
    let inhales: Vec<_> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == mc_protocol::item::SoundEvent::named("minecraft:entity.breeze.inhale"))
        .collect();
    assert!(!inhales.is_empty(), "entering the shoot window plays the inhale sound");
    assert!((inhales[0].volume - 1.0).abs() < 1e-4, "inhale sound volume is 1.0");
    assert_eq!(inhales[0].source, 5, "a breeze is a Monster: HOSTILE source (5)");
}

/// `TargetingConditions.forCombat()` excludes creative players from the
/// breeze's `ATTACK_TARGET` scan.
#[test]
fn breeze_excludes_creative_players_from_combat_targets() {
    let (mut srv, mut c) = boot_breeze();
    c.sync(&mut srv, 4);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    let breeze = srv.summon_eid(
        "minecraft:breeze",
        8.5,
        201.0,
        0.5,
        r#"{Tags:["t"]}"#,
    );
    srv.tick_n(2);
    assert!(
        server_mobs::breeze::attack_target(&srv.server, breeze).is_none(),
        "a creative player is not a combat target for the breeze"
    );
    let mut fired = false;
    for _ in 0..60 {
        srv.tick();
        fired |= srv.server.overworld().entities.iter().any(|e| {
            !e.removed
                && matches!(
                    &e.data,
                    EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. }
                )
        });
    }
    assert!(!fired, "a creative player never triggers a breeze wind charge");
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    srv.tick();
    assert!(
        server_mobs::breeze::attack_target(&srv.server, breeze).is_some(),
        "the same player in survival is a valid combat target"
    );
}

/// `PoiCompetitorScan` erases the losing claimant's `JOB_SITE` and returns its
/// POI ticket to the `PoiManager` so the site does not stay taken forever.
#[test]
fn villager_competitor_scan_releases_the_losers_job_site_ticket() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 5 201 5 minecraft:lectern");
    let lectern = srv
        .server
        .overworld()
        .poi
        .dump()
        .into_iter()
        .find(|(_, name, _)| name.contains("librarian"))
        .map(|(pos, _, _)| pos)
        .expect("lectern registered as a librarian POI");
    let free_before = srv
        .server
        .overworld()
        .poi
        .dump()
        .into_iter()
        .find(|(pos, _, _)| *pos == lectern)
        .map(|(_, _, free)| free)
        .expect("lectern record");
    assert_eq!(free_before, 1, "a fresh librarian POI has one free ticket");
    // Claim the single ticket the way `AcquirePoi` does (`free` 1 → 0).
    let claimed = srv.server.overworld_mut().poi.take(
        |t| t.name == "minecraft:librarian",
        |_, pos| pos == lectern,
        lectern,
        1,
    );
    assert_eq!(claimed, Some(lectern), "the lectern ticket is taken");

    let site = (lectern.x, lectern.y, lectern.z);
    srv.cmd(
        "summon minecraft:villager 0 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:1}",
    );
    srv.cmd(
        "summon minecraft:villager 3 201 2 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:1},Xp:9}",
    );
    let ids: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .collect();
    assert_eq!(ids.len(), 2, "two librarians summoned");
    for &eid in &ids {
        if let EntData::Mob(mob) = &mut srv.server.entity_of_mut(eid).expect("villager").data {
            if let MobVariant::Villager { job_site, next_job_site_scan, .. } = &mut mob.variant {
                *job_site = Some(site);
                // Keep `AcquirePoi` from immediately re-taking the released
                // ticket during the 3 measured ticks.
                *next_job_site_scan = i64::MAX;
            }
        }
    }
    srv.tick_n(3);
    let keepers: Vec<i32> = ids
        .iter()
        .copied()
        .filter(|&eid| match &srv.server.entity_of(eid).expect("villager").data {
            EntData::Mob(mob) => matches!(
                &mob.variant,
                MobVariant::Villager { job_site: Some(j), .. } if *j == site
            ),
            _ => false,
        })
        .collect();
    assert_eq!(keepers.len(), 1, "exactly one claimant keeps the contested job site");
    let free_after = srv
        .server
        .overworld()
        .poi
        .dump()
        .into_iter()
        .find(|(pos, _, _)| *pos == lectern)
        .map(|(_, _, free)| free)
        .expect("lectern record after the scan");
    assert_eq!(
        free_after, free_before,
        "the losing villager's POI ticket is released back to the manager"
    );
}

/// `Merchant.openTradingScreen` uses the trader's custom name when set and
/// `entity.minecraft.wandering_trader` for a wandering trader instead of
/// hardcoding the villager title.
#[test]
fn merchant_screen_title_uses_custom_name_and_wandering_trader_key() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let trader = srv.summon_eid(
        "minecraft:wandering_trader",
        2.5,
        201.0,
        0.5,
        r#"{Tags:["wt"]}"#,
    );
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, trader, 0);
    c.sync(&mut srv, 2);
    let open = c
        .all::<wp::OpenScreen>()
        .into_iter()
        .last()
        .expect("the wandering trader screen opened");
    assert!(
        matches!(&open.title.content, TextContent::Translatable { key, .. } if key == "entity.minecraft.wandering_trader"),
        "a wandering trader's screen title is entity.minecraft.wandering_trader: {:?}",
        open.title
    );

    let named = srv.summon_eid(
        "minecraft:wandering_trader",
        4.5,
        201.0,
        0.5,
        r#"{Tags:["wt2"],CustomName:{text:"Trader Bob"}}"#,
    );
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.interact_entity(&mut srv, named, 0);
    c.sync(&mut srv, 2);
    let open = c
        .all::<wp::OpenScreen>()
        .into_iter()
        .last()
        .expect("the named trader screen opened");
    assert!(
        matches!(&open.title.content, TextContent::Text(name) if name == "Trader Bob"),
        "a named trader's screen title is its custom name: {:?}",
        open.title
    );
}

/// `AbstractPiglin.finishConversion` plays
/// `minecraft:entity.piglin.converted_to_zombified` before the piglin turns
/// into a zombified piglin.
#[test]
fn piglin_plays_the_conversion_sound_before_zombifying() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    let piglin = srv.summon_eid(
        "minecraft:piglin",
        3.5,
        201.0,
        0.5,
        r#"{Tags:["p"],PersistenceRequired:1b}"#,
    );
    if let EntData::Mob(mob) = &mut srv.server.entity_of_mut(piglin).expect("piglin").data {
        if let MobVariant::Piglin { time_in_overworld, .. } = &mut mob.variant {
            *time_in_overworld = 300;
        }
    }
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .entity_of(piglin)
            .is_some_and(|e| e.kind.type_name() == "minecraft:zombified_piglin"),
        "the piglin converts after the overworld timer exceeds 300"
    );
    let sounds: Vec<_> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| {
            s.sound
                == mc_protocol::item::SoundEvent::named(
                    "minecraft:entity.piglin.converted_to_zombified",
                )
        })
        .collect();
    assert!(
        !sounds.is_empty(),
        "the piglin plays the conversion sound before zombifying"
    );
}

/// `AbstractPiglin.finishConversion` plays
/// `minecraft:entity.piglin_brute.converted_to_zombified` before a piglin brute
/// turns into a zombified piglin.
#[test]
fn piglin_brute_plays_the_conversion_sound_before_zombifying() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    let brute = srv.summon_eid(
        "minecraft:piglin_brute",
        3.5,
        201.0,
        0.5,
        r#"{Tags:["pb"],PersistenceRequired:1b}"#,
    );
    if let EntData::Mob(mob) = &mut srv.server.entity_of_mut(brute).expect("piglin_brute").data {
        if let MobVariant::PiglinBrute { time_in_overworld, .. } = &mut mob.variant {
            *time_in_overworld = 300;
        }
    }
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .entity_of(brute)
            .is_some_and(|e| e.kind.type_name() == "minecraft:zombified_piglin"),
        "the piglin brute converts after the overworld timer exceeds 300"
    );
    let sounds: Vec<_> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| {
            s.sound
                == mc_protocol::item::SoundEvent::named(
                    "minecraft:entity.piglin_brute.converted_to_zombified",
                )
        })
        .collect();
    assert!(
        !sounds.is_empty(),
        "the piglin brute plays its conversion sound before zombifying"
    );
}
