//! Gameplay parity regression tests for the 2026-12-16 repair wave:
//! - zombie melee keeps its attack goal and look pitch (no head nodding),
//! - slime random-direction turns stay within vanilla's 90 deg/tick shortest
//!   arc (the reported 319 deg/2.4 s is the 0..360 wrap plus allowed turns),
//!   and a targeted slime tracks at 10 deg/tick,
//! - piglin 8-slot inventory storage + NBT persistence.

use beichen_player::entity::living::{mob_from_nbt, mob_to_nbt, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_player::{GAMEMODE_CREATIVE, GAMEMODE_SURVIVAL};
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer as _;
use mc_ai::control::MoveControl;
use mc_data::item::Item;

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
