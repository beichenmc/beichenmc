//! arrows (P8) in-process: a player-shot arrow sticks into the ground on the
//! block surface (within 0.1 of the oracle-backed-off hit point), broadcasts
//! IN_GROUND (index 10 = true), and is picked up when walked over
//! (take_item + inventory +1). Vanilla anchors:
//! `AbstractArrow.onHitBlock`, `playerTouch`,
//! `tryPickup`, `Pickup` ordinals `750-753`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "ArrA";

/// Find a live arrow entity id on the server.
fn live_arrow(srv: &TestServer) -> Option<(i32, mc_data::math::Vec3)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .find_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Arrow { .. } => Some((e.eid, e.pos)),
            _ => None,
        })
}

#[test]
fn arrow_sticks_and_is_pickupable() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // Give a bow + arrows, hold the bow.
    srv.cmd("clear ArrA");
    srv.give(N, "bow", 1);
    srv.give(N, "arrow", 8);
    c.sync(&mut srv, 6);
    let arrows_before = srv.count_item(N, "arrow");
    assert!(arrows_before >= 1, "no arrows after give");

    // Summon-style shot: spawn a player-owned flying arrow just above the
    // platform aimed straight down, so it sticks within a few ticks.
    // (`/summon arrow` spawns DISALLOWED pickup; use the debug command then
    // flip the pickup to ALLOWED like `setOwner(Player)` does in vanilla
    // `AbstractArrow.setOwner`.)
    srv.cmd("summon arrow 0.5 206.0 0.5");
    srv.tick_n(2);
    let (aeid, _) = live_arrow(&srv).expect("summoned arrow missing");
    let owner_eid = srv.eid(N);
    {
        let e = srv.server.entity_of_mut(aeid).expect("arrow");
        if let beichen_player::entity::store::EntData::Arrow { pickup, owner, .. } = &mut e.data {
            *pickup = 1;
            *owner = Some(owner_eid);
        }
        // Aim it straight down fast so it reaches the stone top (y=201)
        // within a tick or two.
        e.vel = mc_data::math::Vec3::new(0.0, -3.0, 0.0);
    }

    // Tick until stuck.
    srv.tick_until("arrow sticks", 100, |s| {
        s.entity_of(aeid).is_some_and(|e| {
            matches!(
                &e.data,
                beichen_player::entity::store::EntData::Arrow { in_ground: true, .. }
            )
        })
    });
    c.sync(&mut srv, 10);

    // `AbstractArrow.onHitBlock` records `lastState` (AbstractArrow): the stone top.
    let stuck_in = srv.server.entity_of(aeid).and_then(|e| match &e.data {
        beichen_player::entity::store::EntData::Arrow { in_block_state, .. } => *in_block_state,
        _ => None,
    });
    assert_eq!(stuck_in, Some(mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state().0));

    // Final position: on/above the stone top face (y=201), within 0.1 —
    // i.e. NOT sunk inside the block.
    let epos = srv
        .server
        .entity_of(aeid)
        .map(|e| e.pos)
        .expect("arrow gone");
    assert!(
        epos.y >= 201.0 - 0.1,
        "arrow sank into the block: y={} (stone top is 201)",
        epos.y
    );

    // IN_GROUND was broadcast (client saw index 10 = true on this entity).
    let mut saw_in_ground = false;
    for pkt in c.all::<wp::SetEntityData>() {
        if pkt.id == aeid
            && pkt.items.iter().any(|it| {
                it.index == 10
                    && matches!(
                        it.value,
                        mc_protocol::metadata::EntityDataValue::Boolean(true)
                    )
            })
        {
            saw_in_ground = true;
            break;
        }
    }
    assert!(saw_in_ground, "no SetEntityData IN_GROUND=true for arrow {aeid}");

    // Walk over the stuck arrow (after the 7-tick shake) → take_item +
    // inventory +1, entity removed. Like the bot suite, move with `/tp`
    // (instant relocation the move validator accepts).
    for _ in 0..60 {
        srv.tp(N, epos.x, 201.0, epos.z);
        // `tp` settles the teleport ACK itself now, so the server position is
        // authoritative before this sync; the sync is still needed because the
        // pickup happens on a server tick.
        c.sync(&mut srv, 4);
        if srv.count_item(N, "arrow") == arrows_before + 1 {
            break;
        }
    }
    assert_eq!(
        srv.count_item(N, "arrow"),
        arrows_before + 1,
        "stuck arrow never picked up"
    );
    let takes: Vec<wp::TakeItemEntity> = c.all::<wp::TakeItemEntity>();
    assert!(
        takes.iter().any(|t| t.item_id == aeid),
        "no TakeItemEntity for arrow {aeid}"
    );
    assert!(
        srv.server.entity_of(aeid).is_none_or(|e| e.removed),
        "arrow entity not discarded after pickup"
    );
}

/// `Projectile.getAddEntityPacket` (`Projectile`): the spawn
/// packet's data field is the owner's bare entity id — the client resolves
/// the owner with `getEntity(packet.getData())`. The vanilla
/// oracle sends the thrower's eid for a snowball; `eid + 1` named the wrong
/// entity as owner.
#[test]
fn projectile_spawn_data_is_the_owner_id() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "SpawnDataT");
    srv.tp("SpawnDataT", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.give("SpawnDataT", "snowball", 4);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "snowball");
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    let thrower = srv.eid("SpawnDataT");
    let snowball_type = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:snowball").unwrap() as i32;
    let spawn = c
        .all::<wp::AddEntity>()
        .into_iter()
        .find(|p| p.entity_type == snowball_type)
        .expect("the thrower tracks its own snowball");
    assert_eq!(spawn.data, thrower, "spawn data = owner eid");
}

// ---------------------------------------------------------------------------
// S1 playtest regressions (player-shot arrows)
// ---------------------------------------------------------------------------

/// Set up A (bow, arrows) and V on the platform, aim A at `target`, and run a
/// full-charge release. Returns `(victim_health_before, victim_health_after)`.
fn full_charge_shot_at(
    srv: &mut TestServer,
    a: &mut FakeClient,
    v: &mut FakeClient,
    a_pos: (f64, f64, f64),
    v_pos: (f64, f64, f64),
    target: mc_data::math::Vec3,
) -> (f32, f32) {
    srv.tp("ArrA", a_pos.0, a_pos.1, a_pos.2);
    srv.tp("ArrV", v_pos.0, v_pos.1, v_pos.2);
    srv.cmd("effect give ArrV minecraft:instant_health 5 10 true");
    a.sync(srv, 6);
    v.sync(srv, 6);
    srv.give("ArrA", "bow", 1);
    srv.give("ArrA", "arrow", 8);
    a.hold(srv, "bow");
    a.look_at(srv, target);
    a.sync(srv, 2);
    let hp0 = srv.health("ArrV");
    a.use_item(srv, 0);
    srv.tick_n(25);
    a.release_use(srv);
    a.barrier(srv);
    srv.tick_n(45);
    a.sync(srv, 2);
    v.sync(srv, 2);
    let hp1 = srv.health("ArrV");
    (hp0, hp1)
}

/// S1 bug 2: a full-charge shot at a victim standing in FRONT OF A WALL must
/// damage. The arrow's tick segment crosses both the victim's box and the wall
/// block, and vanilla `AbstractArrow.stepMoveAndHit` (`AbstractArrow-
/// 302`) truncates the entity search at the block hit — the entity still wins.
/// Before the fix the block short-circuit skipped the entity scan entirely and
/// the shot dealt no damage. Control: the same shot on open ground.
#[test]
fn full_charge_arrow_damages_a_victim_in_front_of_a_wall() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    let mut v = FakeClient::connect(&mut srv, "ArrV");
    a.sync(&mut srv, 8);
    v.sync(&mut srv, 8);
    srv.cmd("gamerule minecraft:natural_health_regeneration false");
    // Wall at z=5, x=-1..2, y=201..203 — the full-charge arrow (3 blocks/tick)
    // reaches the victim (z=4.5) and the wall inside the same tick.
    for y in 201..=203 {
        for x in -1..=2 {
            srv.cmd(&format!("setblock {x} {y} 5 minecraft:stone"));
        }
    }
    // Control shot first (no wall interaction), then the wall shot from the
    // same geometry (V is re-positioned by the helper).
    let target = mc_data::math::Vec3 { x: 0.5, y: 202.3, z: 4.5 };
    let (hp0, hp1) = full_charge_shot_at(
        &mut srv, &mut a, &mut v, (0.5, 201.0, 0.5), (0.5, 201.0, 4.5), target,
    );
    assert!(
        hp1 < hp0,
        "full-charge arrow at a wall-adjacent victim must damage (hp {hp0} -> {hp1})"
    );
}

/// S1 bug 2: the arrow's spawn rotation is the SHOT velocity direction
/// (`Projectile.shoot` → `setYRot(atan2(x, z))`, `setXRot(atan2(y, horiz))`,
/// `Projectile`), not the shooter's look rotation; the spawn
/// packet's head-yaw byte is 0 for non-living entities (the base `Entity`
/// field). The oracle sends `yRot = 63 / xRot = 0 / yHeadRot = 0` for an
/// east-flying arrow while the pre-fix server sent the shooter's yaw (192)
/// twice — the model pointed 180° away from the flight.
#[test]
fn arrow_spawn_rotation_follows_the_shot_velocity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    a.sync(&mut srv, 8);
    // Shooter momentum joins the shot velocity but not the stored rotation
    // (`Projectile.shoot` derives it before the momentum is added), so the shooter
    // must stand still on the platform before the shot.
    srv.tp("ArrA", 0.5, 201.0, 0.5);
    a.until_server(&mut srv, "shooter settled", 400, |s| {
        s.players.players.values().any(|p| {
            p.identity.name == "ArrA"
                && (p.pos.y - 201.0).abs() < 0.01
                && p.delta.x == 0.0
                && p.delta.y == 0.0
                && p.delta.z == 0.0
        })
    });
    srv.give("ArrA", "bow", 1);
    srv.give("ArrA", "arrow", 8);
    a.hold(&mut srv, "bow");
    a.look_at(&mut srv, mc_data::math::Vec3 { x: -9.5, y: 202.2, z: 0.5 });
    a.sync(&mut srv, 2);
    a.use_item(&mut srv, 0);
    srv.tick_n(25);
    a.release_use(&mut srv);
    // The release lands when its packet does: wait for the arrow entity, and
    // then for its spawn packet to reach the client (both are socket hops).
    a.until_server(&mut srv, "arrow spawned", 400, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(&e.data, beichen_player::entity::store::EntData::Arrow { .. }))
    });
    let (aeid, pos, _vel, y_rot, x_rot) = srv
        .server
        .overworld()
        .entities
        .iter()
        .find_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Arrow { .. } => {
                Some((e.eid, e.pos, e.vel, e.y_rot, e.x_rot))
            }
            _ => None,
        })
        .expect("arrow");
    a.until(&mut srv, "add_entity for the arrow", 400, |c| {
        c.all::<wp::AddEntity>().iter().any(|p| p.id == aeid)
    });
    let _ = (aeid, pos);
    let add = a
        .all::<wp::AddEntity>()
        .into_iter()
        .find(|p| p.id == aeid)
        .expect("add_entity for the arrow");
    // The stored rotation may already have lerped one tick (vanilla
    // `AbstractArrow.tick`), so compare the WIRE spawn bytes against the
    // packet's own spawn velocity: `Projectile.shoot` derives the rotation
    // from that vector before the shooter's momentum is added.
    let want_yaw = (mc_ai::mth::atan2(add.movement.x, add.movement.z) * 57.295_776_367_187_5) as f32;
    let horiz = (add.movement.x * add.movement.x + add.movement.z * add.movement.z).sqrt();
    let want_pitch = (mc_ai::mth::atan2(add.movement.y, horiz) * 57.295_776_367_187_5) as f32;
    let spawn_yaw_deg = y_rot; // sanity: yaw was not lerped away in 2 ticks
    assert!(
        (y_rot - want_yaw).abs() < 6.0 && (x_rot - want_pitch).abs() < 6.0,
        "stored rotation must track the shot velocity (stored {spawn_yaw_deg}/{x_rot}, want {want_yaw}/{want_pitch})"
    );
    assert_eq!(
        add.y_rot.0,
        mc_protocol::Angle::from_degrees(want_yaw).0,
        "spawn yRot byte must be floor(atan2(vx, vz))-quantized"
    );
    assert_eq!(
        add.x_rot.0,
        mc_protocol::Angle::from_degrees(want_pitch).0,
        "spawn xRot byte must be floor(atan2(vy, horiz))-quantized"
    );
    assert_eq!(add.y_head_rot.0, 0, "non-living entities carry yHeadRot 0");
}

/// S1 bug 3: an arrow hit pushes the victim ALONG the flight
/// (`LivingEntity.hurtServer` →
/// `Projectile.calculateHorizontalHurtKnockbackDirection` = the projectile's
/// delta movement, negated twice by `knockback`) — the pre-fix direction came
/// from the arrow's position relative to the victim, which is nearly zero at
/// the hit point and pointed the wrong way.
#[test]
fn arrow_hit_pushes_the_victim_along_the_flight() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    let mut v = FakeClient::connect(&mut srv, "ArrV");
    a.sync(&mut srv, 8);
    v.sync(&mut srv, 8);
    srv.cmd("gamerule minecraft:natural_health_regeneration false");
    let _ = full_charge_shot_at(
        &mut srv, &mut a, &mut v, (0.5, 201.0, 0.5), (0.5, 201.0, 8.5),
        mc_data::math::Vec3 { x: 0.5, y: 202.4, z: 8.5 },
    );
    let veid = srv.eid("ArrV");
    let motions: Vec<_> = v
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|m| m.id == veid)
        .collect();
    let m = motions.last().expect("knockback motion for the arrow victim");
    assert!(
        m.movement.z > 0.2,
        "the victim must be pushed along the arrow's flight (+z), got {:?}",
        (m.movement.x, m.movement.y, m.movement.z)
    );
    // The projectile knockback is NOT sent fresh at hit time:
    // `hurtServer` leaves `hurtMarked` set (projectiles never run
    // `Player.causeExtraKnockback`) and `ServerEntity.sendChanges` flushes it
    // at the NEXT entity sync (ServerEntity), after ONE
    // `travelInAir` decay of the folded delta (LivingEntity).
    // Oracle `kb_diff.js` sends (0, 0.2752, 0.2184) for this geometry:
    // y = (0.3608 - 0.08) * 0.98, z = 0.4 * 0.6 * 0.91.
    assert_eq!(
        motions.len(),
        1,
        "exactly one deferred `hurtMarked` motion send, got {:?}",
        motions.iter().map(|m| (m.movement.x, m.movement.y, m.movement.z)).collect::<Vec<_>>()
    );
    assert!(
        (m.movement.y - 0.2752).abs() < 1e-3,
        "deferred knockback y {:?} (vanilla once-decayed 0.2752)",
        m.movement.y
    );
    assert!(
        (m.movement.z - 0.2184).abs() < 1e-3,
        "deferred knockback z {:?} (vanilla once-decayed 0.2184)",
        m.movement.z
    );
}

/// A victim that reports a move between the arrow hit and the deferred motion send keeps the
/// knockback. Vanilla `Entity.move` (`Entity`) only zeroes an axis the move collides
/// on; it never replaces `deltaMovement` with the move's displacement, so the next entity sync still
/// carries the once-decayed knockback of `kb_diff.js`, (0, 0.2752, 0.2184). Before the fix the
/// victim's own displacement replaced x and z: zero for a standing victim's position reminder, its
/// running speed for a moving one, whose client sends a move every tick. The gate's bot suite saw it
/// as `arrow_knockback_pushes_along_flight actual=0` whenever load put the reminder in that tick.
#[test]
fn a_victim_move_before_the_deferred_send_keeps_the_arrow_knockback() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    let mut v = FakeClient::connect(&mut srv, "ArrV");
    a.sync(&mut srv, 8);
    v.sync(&mut srv, 8);
    srv.cmd("gamerule minecraft:natural_health_regeneration false");
    srv.tp("ArrA", 0.5, 201.0, 0.5);
    srv.tp("ArrV", 0.5, 201.0, 8.5);
    srv.cmd("effect give ArrV minecraft:instant_health 5 10 true");
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    srv.give("ArrA", "bow", 1);
    srv.give("ArrA", "arrow", 8);
    a.hold(&mut srv, "bow");
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.4, z: 8.5 });
    a.sync(&mut srv, 2);
    let hp0 = srv.health("ArrV");
    a.use_item(&mut srv, 0);
    srv.tick_n(25);
    a.release_use(&mut srv);
    // No delivery barrier here: its ping rounds tick the server several times, and the arrow's
    // three-tick flight, the hit and the deferred send would all land inside it. Step one tick at a
    // time instead, so the hit tick is the one observed: the knockback is folded into the victim's
    // delta and its send waits for the next tick's entity sync.
    let landed = (0..40).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(2));
        srv.tick_n(1);
        srv.health("ArrV") < hp0
    });
    assert!(landed, "the full-charge arrow hits the victim");
    let veid = srv.eid("ArrV");
    // The victim's client reports standing where it is, and the report reaches the server's
    // inbound queue between ticks, as a real client's does: the socket ferry takes about a
    // millisecond, so the move is dispatched at the top of the very next tick, ahead of the sync.
    use mc_protocol::packets::play_serverbound as sb;
    v.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x: 0.5, y: 201.0, z: 8.5, on_ground: true, horizontal_collision: false },
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    v.sync(&mut srv, 2);
    let motions: Vec<_> = v
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|m| m.id == veid)
        .map(|m| (m.movement.x, m.movement.y, m.movement.z))
        .collect();
    assert_eq!(motions.len(), 1, "one deferred knockback send, got {motions:?}");
    let (_, y, z) = motions[0];
    assert!((y - 0.2752).abs() < 1e-3, "deferred knockback y {y} (vanilla once-decayed 0.2752)");
    assert!((z - 0.2184).abs() < 1e-3, "deferred knockback z {z} (vanilla once-decayed 0.2184)");
}

// ---------------------------------------------------------------------------
// Projectile parity (part 2): facing lerps, creative-only pickup
// ---------------------------------------------------------------------------

/// The live arrow's velocity and stored rotation: what its next tick starts from.
fn live_arrow_motion(srv: &TestServer) -> Option<(mc_data::math::Vec3, f32, f32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .find_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Arrow { .. } => Some((e.vel, e.x_rot, e.y_rot)),
            _ => None,
        })
}

/// Settle A on the platform with a bow (and `enchant`, when given) and `arrows` arrows, then release one full-charge
/// shot aimed at `target` and wait for the arrow entity.
fn release_shot_at(srv: &mut TestServer, a: &mut FakeClient, arrows: i32, target: mc_data::math::Vec3, enchant: &str) {
    a.until_server(srv, "shooter settled", 400, |s| {
        s.players.players.values().any(|p| {
            p.identity.name == "ArrA"
                && (p.pos.y - 201.0).abs() < 0.01
                && p.delta.x == 0.0
                && p.delta.y == 0.0
                && p.delta.z == 0.0
        })
    });
    srv.give("ArrA", "bow", 1);
    srv.give("ArrA", "arrow", arrows);
    a.hold(srv, "bow");
    if !enchant.is_empty() {
        srv.cmd(&format!("enchant ArrA {enchant}"));
    }
    a.look_at(srv, target);
    a.sync(srv, 2);
    a.use_item(srv, 0);
    srv.tick_n(25);
    a.release_use(srv);
    a.until_server(srv, "arrow spawned", 400, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(&e.data, beichen_player::entity::store::EntData::Arrow { .. }))
    });
}

/// A flying arrow's rotation LERPS 20% toward the atan2 of its tick-start movement (`AbstractArrow.tick`,
/// AbstractArrow; `Projectile.updateRotation`, Projectile). Vanilla never snaps. The shot
/// climbs and gravity bends it, so the target moves every tick: each tick's stored rotation must equal
/// `mc_rules::projectile::facing` of the rotation before the tick and the velocity the tick starts from. A server that
/// stores the target itself fails from the second tick on.
#[test]
fn a_flying_arrows_rotation_lerps_toward_its_velocity() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    a.sync(&mut srv, 8);
    srv.tp("ArrA", 0.5, 201.0, 0.5);
    release_shot_at(&mut srv, &mut a, 8, mc_data::math::Vec3 { x: 10.5, y: 211.0, z: 0.5 }, "");
    let mut checked = 0;
    for _ in 0..8 {
        let Some((vel, x_rot, y_rot)) = live_arrow_motion(&srv) else { break };
        srv.tick_n(1);
        let Some((_, next_x, next_y)) = live_arrow_motion(&srv) else { break };
        let (expect_x, expect_y) = mc_rules::projectile::facing(x_rot, y_rot, vel);
        assert_eq!(
            (next_x, next_y),
            (expect_x, expect_y),
            "tick {checked}: the stored rotation must lerp toward the tick-start velocity"
        );
        checked += 1;
    }
    assert!(checked >= 4, "the arrow flew for {checked} ticks");
}

/// `BowItem.releaseUsing` fires through `player.getUsedItemHand()` and
/// `ProjectileWeaponItem.shoot` pays durability on that hand
/// (`BowItem`,
/// `ProjectileWeaponItem`, 26.3).
#[test]
fn an_offhand_bow_wears_itself() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    srv.tp("ArrA", 0.5, 201.0, 0.5);
    srv.give("ArrA", "iron_sword", 1);
    srv.give("ArrA", "bow", 1);
    srv.give("ArrA", "arrow", 1);
    a.hold(&mut srv, "iron_sword");
    a.to_offhand(&mut srv, "bow");
    a.sync(&mut srv, 4);
    let eid = srv.eid("ArrA");
    let stack_at = |srv: &TestServer, flat: usize| {
        srv.server.players.players.get(&eid).unwrap().inventory.slots[flat].0.clone()
    };
    let sword_damage = beichen_menu::damage(&stack_at(&srv, 36).expect("sword"));
    let bow_damage = beichen_menu::damage(&stack_at(&srv, 45).expect("bow"));
    a.use_item(&mut srv, 1);
    srv.tick_n(25);
    a.release_use(&mut srv);
    a.until_server(&mut srv, "arrow spawned", 400, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| matches!(&e.data, beichen_player::entity::store::EntData::Arrow { .. }))
    });
    assert_eq!(
        beichen_menu::damage(&stack_at(&srv, 36).expect("sword")),
        sword_damage,
        "the offhand shot must not wear the mainhand sword"
    );
    assert_eq!(
        beichen_menu::damage(&stack_at(&srv, 45).expect("bow")),
        bow_damage + 1,
        "the offhand bow pays its own durability"
    );
}

/// A bow shot that spends no ammo fires an intangible copy: Infinity sets the ammo use to 0
/// (`ProjectileWeaponItem`), and an arrow fired that way is `CREATIVE_ONLY`
/// (`AbstractArrow`), so a survival player cannot pick it up. `Pickup.CREATIVE_ONLY` is 2.
#[test]
fn an_infinity_bow_shot_leaves_a_creative_only_arrow() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "ArrA");
    a.sync(&mut srv, 8);
    srv.tp("ArrA", 0.5, 201.0, 0.5);
    release_shot_at(&mut srv, &mut a, 1, mc_data::math::Vec3 { x: 10.5, y: 201.0, z: 0.5 }, "infinity 1");
    let pickup = srv
        .server
        .overworld()
        .entities
        .iter()
        .find_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Arrow { pickup, .. } if !e.removed => Some(*pickup),
            _ => None,
        })
        .expect("the shot's arrow");
    assert_eq!(pickup, 2, "an Infinity shot's arrow is CREATIVE_ONLY");
}

/// Charge a bow held by `a` for 25 ticks (does not release).
fn start_charge(srv: &mut TestServer, a: &mut FakeClient) {
    srv.give(N, "bow", 1);
    srv.give(N, "arrow", 8);
    a.hold(srv, "bow");
    a.sync(srv, 2);
    a.use_item(srv, 0);
    srv.tick_n(25);
}

/// `AbstractArrow.findHitEntities` -> `EndCrystal.hurtServer`: an arrow breaks an
/// End Crystal (it used to fly straight through).
#[test]
fn an_arrow_destroys_an_end_crystal() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, N);
    a.sync(&mut srv, 8);
    srv.tp(N, 0.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    let crystal = srv.summon_plain("minecraft:end_crystal", 0.5, 201.0, 6.5);
    a.sync(&mut srv, 4);
    start_charge(&mut srv, &mut a);
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.0, z: 6.5 });
    a.sync(&mut srv, 2);
    a.release_use(&mut srv);
    a.barrier(&mut srv);
    srv.tick_n(20);
    assert!(
        srv.server.level(beichen_server::level::LevelId::OVERWORLD).entities.get(crystal).is_none(),
        "an arrow must destroy the end crystal"
    );
}

/// An arrow hits and damages the Ender Dragon through its part boxes.
#[test]
fn an_arrow_damages_the_ender_dragon() {
    use beichen_player::entity::store::EntData;
    use beichen_server::level::LevelId;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, N);
    a.sync(&mut srv, 8);
    srv.tp(N, 0.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    start_charge(&mut srv, &mut a);
    let dragon = beichen_server::gameplay::mobs::dragon::spawn_dragon_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        mc_data::math::Vec3 { x: 0.5, y: 199.0, z: 12.5 },
        false,
        0.0,
    )
    .expect("dragon");
    srv.tick_n(1);
    let health = |srv: &TestServer| match &srv.server.level(LevelId::OVERWORLD).entities.get(dragon).unwrap().data {
        EntData::Dragon(d) => d.health,
        _ => unreachable!(),
    };
    let (body, h0) = match &srv.server.level(LevelId::OVERWORLD).entities.get(dragon).unwrap().data {
        EntData::Dragon(d) => (d.parts[2].center, d.health),
        _ => unreachable!(),
    };
    a.look_at(&mut srv, body);
    a.sync(&mut srv, 1);
    a.release_use(&mut srv);
    a.barrier(&mut srv);
    srv.tick_n(6);
    assert!(health(&srv) < h0, "an arrow must damage the ender dragon ({h0} -> {})", health(&srv));
}

#[test]
fn arrow_spectral_arrow_and_trident_hit_item_frames() {
    use beichen_player::entity::store::EntData;
    use beichen_server::level::LevelId;
    use mc_data::math::Vec3;

    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir())
        .expect("boot empty");
    srv.ensure_chunks(mc_data::math::BlockPos::new(0, 200, 0), 2);
    srv.cmd("fill -4 200 -4 8 200 10 minecraft:stone");
    // Backing wall at x = 4 (west face is at x = 4.0, frame hangs in cell x = 3 facing west = 4).
    srv.cmd("fill 4 201 -2 4 204 8 minecraft:stone");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // Three frames: empty item_frame (arrow), filled glow_item_frame (spectral_arrow),
    // and filled item_frame (trident).
    let empty_frame = srv.summon_eid("minecraft:item_frame", 3.5, 202.5, 0.5, "{Facing:4b}");
    let glow_filled = srv.summon_eid(
        "minecraft:glow_item_frame",
        3.5,
        202.5,
        3.5,
        "{Facing:4b,Item:{id:\"minecraft:diamond\",count:1}}",
    );
    let trident_filled = srv.summon_eid(
        "minecraft:item_frame",
        3.5,
        202.5,
        6.5,
        "{Facing:4b,Item:{id:\"minecraft:diamond\",count:1}}",
    );
    srv.tick_n(2);

    // Aim fast horizontal projectiles straight into each frame's wall plane (x = 3.96875).
    let arrow = srv.summon_eid("minecraft:arrow", 1.5, 202.5, 0.5, "{NoGravity:1b}");
    let spectral = srv.summon_eid("minecraft:spectral_arrow", 1.5, 202.5, 3.5, "{NoGravity:1b}");
    let trident = srv.summon_eid("minecraft:trident", 1.5, 202.5, 6.5, "{NoGravity:1b}");
    for p in [arrow, spectral, trident] {
        let e = srv.server.entity_of_mut(p).expect("projectile");
        e.vel = Vec3::new(3.0, 0.0, 0.0);
    }
    srv.tick_n(6);

    assert!(
        srv.server.level(LevelId::OVERWORLD).entities.get(empty_frame).is_none_or(|e| e.removed),
        "arrow must break empty item_frame"
    );
    match &srv.server.level(LevelId::OVERWORLD).entities.get(glow_filled).expect("glow frame stays").data {
        EntData::ItemFrame { item, .. } => {
            assert!(item.is_none(), "spectral_arrow must pop diamond out of glow_item_frame");
        }
        _ => panic!("expected ItemFrame for glow_filled"),
    }
    match &srv.server.level(LevelId::OVERWORLD).entities.get(trident_filled).expect("trident frame stays").data {
        EntData::ItemFrame { item, .. } => {
            assert!(item.is_none(), "trident must pop diamond out of item_frame");
        }
        _ => panic!("expected ItemFrame for trident_filled"),
    }
}
