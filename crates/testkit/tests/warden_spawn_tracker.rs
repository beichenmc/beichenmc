//! `WardenSpawnTracker` (`WardenSpawnTracker`) through the sculk
//! shrieker's warning ladder (`SculkShriekerBlockEntity`).
//!
//! Covers:
//!   - `tryShriek`'s warn path: a `can_summon=true` shrieker does
//!     not shriek outright — `WardenSpawnTracker.tryWarn` raises the shared
//!     ladder (`WardenSpawnTracker`) and the BE stores the new
//!     level as its `warningLevel`;
//!   - the per-level reply (`tryRespond`): the `SOUND_BY_LEVEL`
//!     reply sound + `Warden.applyDarknessAround(…, 40)`,
//!     and no warden below warning level 4 (`trySummonWarden`);
//!   - warned at level 3 the next warn takes the ladder to 4 and the
//!     response spawns a warden (`SpawnUtil.trySpawnMob`, `SpawnUtil`)
//!     with `Warden.finalizeSpawn`'s TRIGGERED half (`Warden`:
//!     EMERGING pose + `WARDEN_AGITATED`); the warden's presence then
//!     blocks further warns (`hasNearbyWarden`, `WardenSpawnTracker`);
//!   - the decay tick (`WardenSpawnTracker.tick`): one warning
//!     level per 12000 quiet ticks;
//!   - persistence in the player NBT (`warden_spawn_tracker`,
//!     `ServerPlayer`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_player::warden_spawn_tracker::DECREASE_WARNING_LEVEL_EVERY_INTERVAL;
use beichen_player::GAMEMODE_SURVIVAL;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::BlockPos;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "WarnBot";
/// `can_summon=true` shrieker cell.
const SHRIEKER: BlockPos = BlockPos::new(0, 201, 0);
/// Event source cell, 3 blocks from the shrieker (inside the 8-block
/// listener radius).
const NEAR: BlockPos = BlockPos::new(3, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -6.5, 201.0, 0.5);
    // `input.gameMode.isSurvival()` gates the darkness reply
    // (`MobEffectUtil`).
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    srv.server.core.config.difficulty = "normal".to_string();
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let shrieker = beichen_world::blocks::set(
            Block::from_name("minecraft:sculk_shrieker")
                .expect("shrieker")
                .default_state(),
            "can_summon",
            "true",
        );
        ctx.set_block(SHRIEKER, shrieker, flags::UPDATE_ALL);
    }
    (srv, c)
}

fn shrieking(srv: &TestServer) -> bool {
    srv.server
        .overworld()
        .world
        .block_state(SHRIEKER)
        .property("shrieking")
        == Some("true")
}

/// The BE's `warningLevel` (`SculkShriekerBlockEntity`).
fn be_warning_level(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .sculk_shriekers
        .iter()
        .find(|(p, _)| *p == SHRIEKER)
        .map(|(_, s)| s.warning_level)
        .unwrap_or(0)
}

fn find_warden(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:warden" && !e.removed)
        .map(|e| e.eid)
}

/// The warden's `DATA_POSE` (the variant's `pose`).
fn warden_pose(srv: &TestServer, eid: i32) -> i32 {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match m.variant {
                MobVariant::Warden { pose, .. } => Some(pose),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(-1)
}

fn has_darkness(srv: &TestServer) -> bool {
    let id = mc_rules::effects::MobEffect::from_name("darkness")
        .expect("darkness effect")
        .id;
    srv.player(N).effects.contains_key(&id)
}

fn heard(c: &FakeClient, name: &str) -> bool {
    c.all::<wp::Sound>()
        .iter()
        .any(|s| s.sound == SoundEvent::named(name))
}

/// One warn cycle: post the player's `SCULK_SENSOR_TENDRILS_CLICKING`, let
/// the vibration deliver `tryShriek` (the warn lands there), run the
/// 90-tick shriek and the queued `tryRespond` drain, then wait out the
/// 200-tick increase cooldown (`WardenSpawnTracker`). Returns the
/// BE warning level the warn produced.
fn warn_cycle(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    let eid = srv.eid(N);
    let center = beichen_world::game_event::center_of(NEAR);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.game_event(
            GameEvent::SCULK_SENSOR_TENDRILS_CLICKING,
            center,
            GameEventCtx::of_source(Some(eid)),
        );
    }
    let mut ticks = 0;
    while !shrieking(srv) && ticks < 30 {
        srv.tick();
        ticks += 1;
    }
    assert!(shrieking(srv), "the warn must start the shriek");
    let level = be_warning_level(srv);
    let mut ticks = 0;
    while shrieking(srv) && ticks < 120 {
        srv.tick();
        ticks += 1;
    }
    // The response's spawn attempt + drain run in the shriek-end tick.
    c.sync(srv, 3);
    // `WARNING_LEVEL_INCREASE_COOLDOWN` = 200 (`WardenSpawnTracker`).
    let mut ticks = 0;
    while srv.player(N).warden_spawn_tracker.on_cooldown() && ticks < 260 {
        srv.tick();
        ticks += 1;
    }
    assert!(!srv.player(N).warden_spawn_tracker.on_cooldown());
    level
}

/// The warning ladder (`tryWarn`, `WardenSpawnTracker`): warn 1-3
/// raise the shared level, and each response answers with the level's reply
/// sound (`SOUND_BY_LEVEL`, `SculkShriekerBlockEntity`) plus
/// DARKNESS (`Warden.applyDarknessAround`) — no warden below level 4.
#[test]
fn warning_ladder_warns_per_level_with_reply_sound_and_darkness() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let sounds = [
        "minecraft:entity.warden.nearby_close",
        "minecraft:entity.warden.nearby_closer",
        "minecraft:entity.warden.nearby_closest",
    ];
    for expected in 1..=3i32 {
        let level = warn_cycle(&mut srv, &mut c);
        assert_eq!(level, expected, "warning level after warn #{expected}");
        // The ladder is shared with the trigger player (`copyData`).
        let t = srv.player(N).warden_spawn_tracker;
        assert_eq!(t.get_warning_level(), expected);
        // `trySummonWarden` gates on `warningLevel < 4`.
        assert!(find_warden(&srv).is_none(), "no warden below warning level 4");
        assert!(
            heard(&c, sounds[(expected - 1) as usize]),
            "reply sound of warning level {expected}"
        );
        assert!(has_darkness(&srv), "darkness after warning level {expected}");
    }
}

/// Warned at level 3 the next warn takes the shared ladder to 4 and the
/// response spawns a warden (`trySummonWarden` → `SpawnUtil.trySpawnMob`,
/// `SculkShriekerBlockEntity`), emerging
/// (`Warden.finalizeSpawn`, `Warden`). With the warden up,
/// `hasNearbyWarden` (`WardenSpawnTracker`) refuses further warns
/// and the refused warn does not shriek (`tryShriek`).
#[test]
fn warned_at_level_three_the_response_spawns_a_warden() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // The ladder's first three rungs (`/warden_spawn_tracker set 3` shape).
    srv.player_mut(N).warden_spawn_tracker.set_warning_level(3);
    let level = warn_cycle(&mut srv, &mut c);
    assert_eq!(level, 4, "warned at level 3 the shared ladder reaches 4");
    let warden = find_warden(&srv).expect("the level-4 response spawns a warden");
    // `this.setPose(Pose.EMERGING)` (`Warden`).
    assert_eq!(
        warden_pose(&srv, warden),
        beichen_player::pose::EMERGING,
        "the summoned warden emerges"
    );
    // `SpawnUtil`'s placement window: `start + (dx, 6, dz)`, `dx/dz ∈ [-5,5]`,
    // scanned down onto a collider (`SpawnUtil`).
    let pos = srv.server.entity_of(warden).expect("warden").feet_pos();
    assert!(
        (pos.x - 0.5).abs() <= 5.0 + 1.0
            && (pos.z - 0.5).abs() <= 5.0 + 1.0
            && (201..=207).contains(&(pos.y.floor() as i32)),
        "warden spawned at {pos:?}, outside the ±5/+6 window"
    );
    // `hasNearbyWarden` blocks the warn → the refused warn does not shriek.
    let eid = srv.eid(N);
    let center = beichen_world::game_event::center_of(NEAR);
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.game_event(
            GameEvent::SCULK_SENSOR_TENDRILS_CLICKING,
            center,
            GameEventCtx::of_source(Some(eid)),
        );
    }
    for _ in 0..30 {
        srv.tick();
    }
    assert!(!shrieking(&srv), "a warn refused by hasNearbyWarden does not shriek");
    assert_eq!(be_warning_level(&srv), 0, "the refused warn reset the level");
}

/// The decay tick (`WardenSpawnTracker.tick`): one warning level
/// per 12000 quiet ticks, counter reset.
#[test]
fn warning_level_decays_after_ten_minutes_quiet() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    {
        let p = srv.player_mut(N);
        p.warden_spawn_tracker.set_warning_level(2);
        p.warden_spawn_tracker.ticks_since_last_warning =
            DECREASE_WARNING_LEVEL_EVERY_INTERVAL - 1;
    }
    srv.tick();
    assert_eq!(srv.player(N).warden_spawn_tracker.get_warning_level(), 2);
    srv.tick();
    assert_eq!(srv.player(N).warden_spawn_tracker.get_warning_level(), 1);
    assert_eq!(srv.player(N).warden_spawn_tracker.ticks_since_last_warning, 0);
}

/// The tracker persists in the player NBT (`warden_spawn_tracker`,
/// `ServerPlayer`): warning level, cooldown and decay counter.
#[test]
fn tracker_round_trips_through_the_player_nbt() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let (uuid, dir) = {
        let p = srv.player_mut(N);
        p.warden_spawn_tracker.set_warning_level(3);
        p.warden_spawn_tracker.cooldown_ticks = 77;
        p.warden_spawn_tracker.ticks_since_last_warning = 12;
        (p.identity.uuid, srv.server.overworld().world.dir.clone())
    };
    srv.server.save_player_data(srv.eid(N));
    let pd = beichen_world::playerdata::read_player_data(&dir, &uuid);
    let tag = pd.root.get_compound("warden_spawn_tracker").expect("tracker compound");
    let back = beichen_player::warden_spawn_tracker::WardenSpawnTracker::from_nbt(tag);
    assert_eq!(back.get_warning_level(), 3);
    assert_eq!(back.cooldown_ticks, 77);
    assert_eq!(back.ticks_since_last_warning, 12);
}

/// Build 1-block-wide E-W corridors inside the ±5 window around `NEAR` so every
/// valid cell has a solid stone wall immediately north (`cell.z - 1`). Before
/// adding `+ 0.5` to `feet.z`, the 0.9×2.9 box extended into `cell.z - 1` and
/// rejected 100% of candidate spawns.
#[test]
fn triggered_warden_spawns_centered_on_z_with_solid_wall_north() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
    for dz in [-5, -3, -1, 1, 3, 5] {
        for dx in -6..=6 {
            for y in 201..=208 {
                srv.server
                    .overworld_mut()
                    .world
                    .set_block(BlockPos::new(NEAR.x + dx, y, NEAR.z + dz), stone);
            }
        }
    }
    srv.player_mut(N).warden_spawn_tracker.set_warning_level(3);
    let level = warn_cycle(&mut srv, &mut c);
    assert_eq!(level, 4);
    let warden = find_warden(&srv).expect("warden must spawn inside 1-block corridors with wall at cell.z - 1");
    let feet = srv.server.entity_of(warden).expect("warden").feet_pos();
    assert!(
        (feet.x - (feet.x.floor() + 0.5)).abs() < 1e-6 && (feet.z - (feet.z.floor() + 0.5)).abs() < 1e-6,
        "warden must spawn centered at (x+0.5, y, z+0.5), got {feet:?}"
    );
    let north = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32 - 1);
    assert_eq!(
        srv.server.overworld().world.block_state(north).block().name(),
        "minecraft:stone",
        "north neighbor at cell.z - 1 must be solid stone"
    );
}
