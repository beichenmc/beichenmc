//! Player bed sleeping: `ServerPlayer.startSleepInBed` (`ServerPlayer:
//! 1186-1239`), `BedBlock.useWithoutItem` (`BedBlock`), the
//! `BedRule` gates (`BedRule`) and `LivingEntity.startSleeping`
//! (`LivingEntity`).

use beichen_player::meta;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::TextContent;

const N: &str = "Sleeper";
/// The bed is a foot at `FOOT` facing east, so its head is `HEAD`
/// (`BedBlock.useWithoutItem` resolves a foot click to `pos.relative(facing)`).
const FOOT: BlockPos = BlockPos::new(3, 201, 0);
const HEAD: BlockPos = BlockPos::new(4, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("setblock 3 201 0 minecraft:red_bed[part=foot,facing=east]");
    srv.cmd("setblock 4 201 0 minecraft:red_bed[part=head,facing=east]");
    (srv, c)
}

/// Night, and one tick so the cached sky brightness (`ServerLevel.updateSkyBrightness`)
/// reflects it before the bed click reads `isDarkOutside`.
fn night(srv: &mut TestServer) {
    srv.cmd("time set 13000");
    srv.tick_n(2);
}

fn head_occupied(srv: &TestServer) -> Option<&'static str> {
    let state = srv.server.overworld().world.block_state(HEAD);
    beichen_world::blocks::prop(state, "occupied")
}

/// Translation keys of every action-bar overlay the client received.
fn overlay_keys(c: &FakeClient) -> Vec<String> {
    c.all::<up::SetActionBarText>()
        .into_iter()
        .filter_map(|p| match p.text.content {
            TextContent::Translatable { key, .. } => Some(key),
            _ => None,
        })
        .collect()
}

#[test]
fn night_bed_use_puts_the_player_in_the_bed() {
    let (mut srv, mut c) = boot();
    night(&mut srv);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    let p = srv.player(N);
    assert_eq!(p.sleeping_pos, Some(HEAD), "a foot click sleeps in the head half");
    assert_eq!(p.pose, beichen_player::pose::SLEEPING, "the pose is SLEEPING");
    assert_eq!(p.pos, Vec3::new(4.5, 201.6875, 0.5), "setPosToBed: bed centre at y + 0.6875");
    assert_eq!((p.delta.x, p.delta.z), (0.0, 0.0), "no horizontal drift while lying in the bed");
    assert_eq!(head_occupied(&srv), Some("true"), "startSleeping marks the bed occupied");
    // One sleeper of one player at 100%: `updateSleepingPlayerList` announces the night skip.
    assert_eq!(overlay_keys(&c), ["sleep.skipping_night"], "the sole sleeper is enough at 100%");
}

#[test]
fn sleeping_publishes_the_bed_position_and_pose() {
    let (mut srv, mut c) = boot();
    night(&mut srv);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    let items = srv.player(N).full_metadata();
    let sleeping_pos = items
        .iter()
        .find(|i| i.index == meta::SLEEPING_POS)
        .expect("SLEEPING_POS entry");
    assert!(
        matches!(sleeping_pos.value, EntityDataValue::OptionalBlockPos(Some(p)) if p == HEAD),
        "SLEEPING_POS carries the bed head"
    );
    let pose = items.iter().find(|i| i.index == meta::POSE).expect("POSE entry");
    assert!(matches!(pose.value, EntityDataValue::Pose(p) if p == beichen_player::pose::SLEEPING));
}

#[test]
fn daytime_bed_sets_spawn_but_does_not_sleep() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 6000");
    srv.tick_n(2);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None, "the WHEN_DARK rule refuses daytime sleep");
    let spawn = srv.player(N).respawn_point.clone().expect("canSetSpawn is ALWAYS");
    assert_eq!(spawn.pos, HEAD, "the bed head becomes the respawn point");
    assert_eq!(spawn.dimension, "minecraft:overworld");
    assert_eq!(overlay_keys(&c), ["block.minecraft.bed.no_sleep"]);
    assert_eq!(head_occupied(&srv), Some("false"), "a refused bed stays free");
}

#[test]
fn distant_bed_overlays_too_far_away() {
    let (mut srv, mut c) = boot();
    night(&mut srv);
    // Between the two distances, both of which are plainly visible to a real
    // client: the click has to land (`handleUseItemOn` needs the eye within
    // `block_interaction_range` 4.5 + the 1.0 buffer, `ServerGamePacketListener
    //  Java`), while `ServerPlayer.isReachableBedBlock`
    // (`ServerPlayer`) still refuses at more than 3 blocks
    // horizontally from the bed's bottom centre. x = 7.6 is 3.6 from the foot's
    // near face (inside 5.5) and 4.1 from its centre (outside 3.0), so the
    // overlay comes from the bed rule and not from a refused click.
    srv.tp(N, 7.6, 201.0, 0.5);
    c.sync(&mut srv, 4);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None);
    assert_eq!(overlay_keys(&c), ["block.minecraft.bed.too_far_away"]);
    assert_eq!(head_occupied(&srv), Some("false"));
}

#[test]
fn solid_block_above_the_head_obstructs_the_bed() {
    let (mut srv, mut c) = boot();
    night(&mut srv);
    srv.cmd("setblock 4 202 0 minecraft:stone");
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None);
    assert_eq!(overlay_keys(&c), ["block.minecraft.bed.obstructed"]);
}

#[test]
fn hostile_mob_in_the_box_makes_the_bed_not_safe() {
    let (mut srv, mut c) = boot();
    night(&mut srv);
    // Inside the 16 x 10 x 16 monster box around the bed (`ServerPlayer`).
    srv.cmd("summon minecraft:zombie 8 201 0 {}");
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, None);
    assert_eq!(overlay_keys(&c), ["block.minecraft.bed.not_safe"]);
}

#[test]
fn creative_player_sleeps_past_a_hostile_mob() {
    let (mut srv, mut c) = boot();
    night(&mut srv);
    srv.cmd("summon minecraft:zombie 8 201 0 {}");
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 2);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "creative skips the monster sweep");
}

#[test]
fn a_refused_bed_click_does_not_move_the_player() {
    let (mut srv, mut c) = boot();
    srv.cmd("time set 6000");
    srv.tick_n(2);
    let before = srv.player(N).pos;
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).pos, before, "only a started sleep moves the body");
    assert_eq!(srv.player(N).sleeping_pos, None);
}

/// `Level.skyDarken` (`Level`) over the whole day: the value stays
/// in 0..=15 and is dark from the dusk ramp (`day.json` keyframes 11867 → 13670)
/// through the night, so `BedRule.WHEN_DARK` (`Level.isDarkOutside`) is true there.
#[test]
fn sky_darken_is_dark_through_the_night_and_bounded() {
    let (mut srv, _c) = boot();
    let world = &mut srv.server.overworld_mut().world;
    for t in (0..24000).step_by(7) {
        world.level_dat.time_of_day = t;
        let d = world.sky_darken();
        assert!((0..=15).contains(&d), "skyDarken {d} at {t} out of range");
        if (13670..22330).contains(&t) {
            assert!(d >= 4, "night at {t} must be dark (skyDarken {d})");
        }
        if (133..11867).contains(&t) {
            assert!(d < 4, "day at {t} must be bright (skyDarken {d})");
        }
    }
}

/// `Level.skyDarken` (`Level`): `(int)(15.0F - getDimensionValue(SKY_LIGHT_LEVEL))`.
/// The attribute is the default 15.0 (`EnvironmentAttributes`) times the
/// overworld track `minecraft:gameplay/sky_light_level` of `day.json` (modifier
/// `multiply`, `FloatModifier`). Keyframes (133, 1.0) (11867, 1.0) (13670,
/// 0.26666668) (22330, 0.26666668), linear, period 24000. `KeyframeTrackSampler`
/// (`KeyframeTrackSampler`) bakes the wrap segment before the first keyframe
/// (from 22330 - 24000) and after the last (to 133 + 24000), samples
/// `alpha = (float)(t - from) / (to - from)` and interpolates with `Mth.lerp`
/// (`Mth`). Rain and thunder blend the attribute toward 4.0
/// (`WeatherAttributes`); the port has no rain level, so this is the clear-sky curve.
fn vanilla_sky_darken(ticks: i64) -> i32 {
    const PERIOD: i64 = 24000;
    const KEYS: [(i64, f32); 4] = [(133, 1.0), (11867, 1.0), (13670, 0.26666668), (22330, 0.26666668)];
    let t = ticks.rem_euclid(PERIOD);
    let (last_t, last_v) = KEYS[KEYS.len() - 1];
    let mut segments = vec![(last_t - PERIOD, last_v, KEYS[0].0, KEYS[0].1)];
    segments.extend(KEYS.windows(2).map(|w| (w[0].0, w[0].1, w[1].0, w[1].1)));
    segments.push((last_t, last_v, KEYS[0].0 + PERIOD, KEYS[0].1));
    let (from, from_v, to, to_v) = *segments
        .iter()
        .find(|(from, _, to, _)| *from <= t && t < *to)
        .expect("the baked segments cover one period");
    let alpha = (t - from) as f32 / (to - from) as f32;
    let factor = from_v + alpha * (to_v - from_v);
    let sky_light_level = 15.0f32 * factor;
    (15.0f32 - sky_light_level) as i32
}

/// The port's `World::sky_darken` against the `day.json` curve over a full day, every
/// 100 ticks: the dusk ramp 11867 → 13670, the night plateau, the dawn ramp and the
/// wrap segment all agree exactly.
#[test]
fn sky_darken_matches_the_day_json_track_every_100_ticks() {
    let (mut srv, _c) = boot();
    let world = &mut srv.server.overworld_mut().world;
    for t in (0..24000).step_by(100) {
        world.level_dat.time_of_day = t;
        assert_eq!(world.sky_darken(), vanilla_sky_darken(t), "skyDarken at tick {t}");
    }
}

/// Lie down for real: night, a bed click, and the sleep is started.
fn sleep_in_bed(srv: &mut TestServer, c: &mut FakeClient) {
    night(srv);
    c.place(srv, FOOT, 1);
    c.sync(srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "fixture: the sleeper must be in the bed");
}

#[test]
fn damage_wakes_the_sleeper_and_releases_the_bed() {
    use beichen_server::gameplay::health;
    let (mut srv, mut c) = boot();
    sleep_in_bed(&mut srv, &mut c);
    let eid = srv.eid(N);
    let generic = health::mk_simple_source_leaked("minecraft:generic").expect("generic source");
    health::hurt_player(&mut srv.server, eid, generic, 2.0, None);
    c.sync(&mut srv, 2);
    let p = srv.player(N);
    assert_eq!(p.sleeping_pos, None, "a hurt past the early-outs wakes the sleeper");
    assert_ne!(p.pose, beichen_player::pose::SLEEPING, "the pose returns to standing");
    assert_eq!(head_occupied(&srv), Some("false"), "stopSleeping releases the bed");
    assert!(
        (p.pos.y - 201.0).abs() < 0.2 && (p.pos.x - 4.5).abs() < 1.5,
        "the body stands at the bed's dismount spot, got {:?}",
        p.pos
    );
}

#[test]
fn leave_bed_command_wakes_the_sleeper_and_animates_leave_bed() {
    let (mut srv, mut c) = boot();
    sleep_in_bed(&mut srv, &mut c);
    // ServerboundPlayerCommandPacket.Action.STOP_SLEEPING is ordinal 0.
    c.player_command(&mut srv, 0, 0);
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    let p = srv.player(N);
    assert_eq!(p.sleeping_pos, None, "STOP_SLEEPING wakes the sleeper");
    assert_eq!(head_occupied(&srv), Some("false"));
    let animate = c.all::<wp::Animate>();
    // 26.3: `ServerPlayer.stopSleepInBed` sends
    // `ClientboundAnimatePacket(this, WAKE_UP)`, and `WAKE_UP` renumbered from 2
    // to 0 (`.vanilla-26.3/src/ServerPlayer`,
    // `ClientboundAnimatePacket`).
    assert!(
        animate.iter().any(|a| a.id == eid && a.action == 0),
        "the WAKE_UP animation (action 0 in 26.3) is sent"
    );
}

#[test]
fn breaking_the_bed_under_the_sleeper_wakes_it_on_the_next_tick() {
    let (mut srv, mut c) = boot();
    sleep_in_bed(&mut srv, &mut c);
    srv.cmd("setblock 4 201 0 minecraft:air");
    srv.tick_n(2);
    assert_eq!(srv.player(N).sleeping_pos, None, "LivingEntity.tick: checkBedExists fails → stopSleeping");
    assert_eq!(srv.player(N).pose, beichen_player::pose::STANDING);
}

#[test]
fn two_players_count_the_sleepers_and_announce_it() {
    let (mut srv, mut c) = boot();
    let mut other = FakeClient::connect(&mut srv, "Watcher");
    srv.tp("Watcher", 20.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    other.sync(&mut srv, 4);
    night(&mut srv);
    c.place(&mut srv, FOOT, 1);
    other.sync(&mut srv, 2);
    let level = beichen_server::level::LevelId::OVERWORLD;
    let st = srv.server.level(level).sleep_status;
    assert_eq!((st.amount_sleeping(), st.sleepers_needed(100)), (1, 2), "one of two sleeps; 100% needs both");
    assert!(
        overlay_keys(&other).contains(&"sleep.players_sleeping".to_string()),
        "the awake player sees the count, got {:?}",
        overlay_keys(&other)
    );
    // The sleeper leaves: the count drops back to zero.
    c.player_command(&mut srv, 0, 0);
    c.sync(&mut srv, 2);
    assert_eq!(srv.server.level(level).sleep_status.amount_sleeping(), 0);
}

#[test]
fn players_sleeping_percentage_gamerule_parses_and_rejects_negatives() {
    let (mut srv, _c) = boot();
    assert!(srv.cmd("gamerule players_sleeping_percentage 50").contains("is now set to 50"));
    assert_eq!(srv.server.core.gamerules.get("players_sleeping_percentage").copied(), Some(50));
    let refused = srv.cmd("gamerule players_sleeping_percentage -1");
    assert!(!refused.contains("is now set"), "a negative percentage is refused: {refused}");
    assert_eq!(srv.server.core.gamerules.get("players_sleeping_percentage").copied(), Some(50));
}

/// Drive ticks until the sleeper is awake and return the tick count it took.
/// The counter (`Player.sleepCounter`, `Player`) is read at the top of
/// `ServerLevel.tick` (`ServerLevel`), before the entity tick counts again,
/// so the wake tick reads exactly 100.
fn sleep_until_awake(srv: &mut TestServer, name: &str) -> u64 {
    let start = srv.server.core.tick_count;
    while srv.player(name).sleeping_pos.is_some() {
        assert!(srv.server.core.tick_count - start < 200, "{name} still asleep after 200 ticks");
        let timer = srv.player(name).sleep_timer;
        srv.tick();
        if srv.player(name).sleeping_pos.is_none() {
            assert_eq!(timer, 100, "the sleeper wakes on the tick its counter reads 100");
        }
    }
    srv.server.core.tick_count - start
}

/// The overworld clock (`LevelData.dayTime`).
fn time_of_day(srv: &TestServer) -> i64 {
    srv.server.overworld().world.level_dat.time_of_day
}

/// `ServerLevel.tick`'s sleep block (`ServerLevel`): a sleeper who has
/// lain 100 ticks wakes, and with `advance_time` on the overworld clock moves to the
/// wake-up marker, the next day start (`ServerClockManager.moveToTimeMarker`,
/// `ServerLevel`, marker `wake_up_from_sleep` = tick 0 of `day.json`).
/// The day clock steps once more in the wake tick (`day_time_tick` runs after the
/// night skip), hence 24000 or 24001.
#[test]
fn night_skip_wakes_the_sleeper_after_100_ticks_and_moves_to_the_next_day() {
    let (mut srv, mut c) = boot();
    sleep_in_bed(&mut srv, &mut c);
    let before = time_of_day(&srv);
    sleep_until_awake(&mut srv, N);
    let after = time_of_day(&srv);
    assert!(before < 24000, "fixture: the night starts before the wake-up marker, got {before}");
    assert!((24000..=24001).contains(&after), "the clock moves to the next day start, got {after}");
    let p = srv.player(N);
    assert_eq!(p.sleeping_pos, None, "wakeUpAllPlayers clears the sleeper");
    assert_ne!(p.pose, beichen_player::pose::SLEEPING, "the pose returns to standing");
    assert_eq!(head_occupied(&srv), Some("false"), "stopSleeping releases the bed");
}

/// `gamerule advance_time false` (`ServerLevel`): the sleeper still wakes
/// (`wakeUpAllPlayers` is not gated), but the clock never moves to the marker.
#[test]
fn night_skip_with_advance_time_off_wakes_but_keeps_the_clock() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule advance_time false");
    sleep_in_bed(&mut srv, &mut c);
    let before = time_of_day(&srv);
    sleep_until_awake(&mut srv, N);
    assert_eq!(time_of_day(&srv), before, "a stopped clock does not move to the wake-up marker");
    assert_eq!(srv.player(N).sleeping_pos, None, "the sleeper still wakes");
}

/// `SleepStatus.sleepersNeeded` (`SleepStatus`): two players at 50 %
/// need `ceil(2 * 50 / 100) = 1`, so one sleeper of two skips the night.
#[test]
fn night_skip_at_50_percent_needs_one_sleeper_of_two() {
    let (mut srv, mut c) = boot();
    let mut other = FakeClient::connect(&mut srv, "Watcher");
    srv.tp("Watcher", 20.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    other.sync(&mut srv, 4);
    srv.cmd("gamerule players_sleeping_percentage 50");
    sleep_in_bed(&mut srv, &mut c);
    sleep_until_awake(&mut srv, N);
    let after = time_of_day(&srv);
    assert!((24000..=24001).contains(&after), "one sleeper of two skips at 50 %, clock {after}");
    assert_eq!(srv.player("Watcher").sleeping_pos, None, "the awake player never sleeps");
    let level = beichen_server::level::LevelId::OVERWORLD;
    assert_eq!(srv.server.level(level).sleep_status.amount_sleeping(), 0, "the sleeper count clears");
    other.sync(&mut srv, 2);
}

/// The default 100 %: one sleeper of two never reaches the needed count, so the
/// sleeper stays in bed past 100 ticks and the night is not skipped.
#[test]
fn one_sleeper_of_two_does_not_skip_the_night_at_100_percent() {
    let (mut srv, mut c) = boot();
    let mut other = FakeClient::connect(&mut srv, "Watcher");
    srv.tp("Watcher", 20.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    other.sync(&mut srv, 4);
    sleep_in_bed(&mut srv, &mut c);
    srv.tick_n(150);
    assert!(srv.player(N).sleeping_pos.is_some(), "one of two is not enough at 100 %");
    assert!(srv.player(N).sleep_timer >= 100, "the sleeper is past the 100-tick deep sleep");
    let t = time_of_day(&srv);
    assert!((13000..24000).contains(&t), "the clock runs on through the night, got {t}");
    other.sync(&mut srv, 2);
}

/// `ServerLevel.resetWeatherCycle` (`ServerLevel`) from the night skip:
/// rain and thunder clear when `advance_weather` is on (`ServerLevel`).
/// The storm is started with `/weather thunder` and the clear is observed on the
/// flags plus the stop-raining (2) and stop-thundering (8) game events.
#[test]
fn night_skip_clears_rain_and_thunder() {
    let (mut srv, mut c) = boot();
    srv.cmd("weather thunder 3000");
    c.sync(&mut srv, 2);
    assert!(srv.server.core.weather_rain && srv.server.core.weather_thunder, "the storm is up");
    sleep_in_bed(&mut srv, &mut c);
    sleep_until_awake(&mut srv, N);
    assert!(!srv.server.core.weather_rain, "rain clears with the night");
    assert!(!srv.server.core.weather_thunder, "thunder clears with the night");
    c.sync(&mut srv, 2);
    let events: Vec<u8> = c.all::<wp::GameEvent>().iter().map(|g| g.event).collect();
    assert!(events.contains(&2) && events.contains(&8), "stop rain and stop thunder are sent, got {events:?}");
}

/// `advance_weather` false (`ServerLevel`): the night skip leaves rain alone.
#[test]
fn night_skip_keeps_rain_when_advance_weather_is_off() {
    let (mut srv, mut c) = boot();
    // A real storm; the gamerule is what must keep it alive through the night.
    srv.cmd("weather thunder 3000");
    srv.cmd("gamerule advance_weather false");
    c.sync(&mut srv, 2);
    assert!(srv.server.core.weather_rain, "the storm is up before sleeping");
    sleep_in_bed(&mut srv, &mut c);
    sleep_until_awake(&mut srv, N);
    assert!(srv.server.core.weather_rain, "rain stays with advance_weather off");
    assert!(srv.server.core.weather_thunder, "thunder stays with advance_weather off");
}

/// `ServerGamePacketListenerImpl.handleMovePlayer`: while asleep the
/// client's position claim is ignored (a small one leaves the body in the bed); a claim
/// more than one block from the anchor is snapped back with a connection teleport.
/// This is the race behind `night_bed_use_puts_the_player_in_the_bed` (a move packet
/// processed after the bed click overwrote the bed position).
#[test]
fn a_sleeper_ignores_the_clients_position_claims() {
    let (mut srv, mut c) = boot();
    sleep_in_bed(&mut srv, &mut c);
    let bed = srv.player(N).pos;
    let read = srv.player(N).received_move_packet_count;
    c.move_to(&mut srv, 0.5, 201.0, 0.5, true);
    c.until_server(&mut srv, "the small claim is read", 200, |s| {
        s.find_player(N).and_then(|e| s.players.players.get(&e)).is_some_and(|p| p.received_move_packet_count > read)
    });
    assert_eq!(srv.player(N).pos, bed, "a small claim does not move the sleeper");
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "the sleep holds");
    let teleports = c.all::<wp::PlayerPosition>().len();
    let read = srv.player(N).received_move_packet_count;
    c.move_to(&mut srv, 20.5, 201.0, 0.5, true);
    c.until_server(&mut srv, "the far claim is read", 200, |s| {
        s.find_player(N).and_then(|e| s.players.players.get(&e)).is_some_and(|p| p.received_move_packet_count > read)
    });
    assert_eq!(srv.player(N).pos, bed, "a far claim is snapped back to the bed");
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "the sleep holds through the snap-back");
    c.until(&mut srv, "the snap-back position packet", 200, |c| c.all::<wp::PlayerPosition>().len() > teleports);
}

/// `ServerLevel.tick`'s night-skip branch (`ServerLevel` →
/// `SleepStatus`/`wakeUpAllPlayers`): a night spent asleep with enough
/// sleepers advances the day clock to the next morning (`wake_up_time` rounds
/// up to the next 24000 multiple) and stands the sleeper up.
///
/// `players_sleeping_percentage` gates it, but `sleepersNeeded` floors at 1
/// (`SleepStatus`: `Mth.ceil(active * pct / 100).max(1)`), so one
/// sleeper is always enough — the percentage only matters with more players
/// awake. This uses two players to make the gate observable.
#[test]
fn enough_sleepers_skip_the_night_and_advance_the_clock() {
    let (mut srv, mut c) = boot();
    // A second player keeps `activePlayers` at 2 so 100% needs both.
    let mut c2 = FakeClient::connect(&mut srv, "Awake");
    srv.tp("Awake", 0.5, 201.0, 4.5);
    c2.sync(&mut srv, 4);
    night(&mut srv);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).sleeping_pos.is_some(), "the player is asleep");

    // 100% of 2 active players needs 2 sleepers; only one is asleep.
    srv.cmd("gamerule players_sleeping_percentage 100");
    let before = srv.server.overworld().world.level_dat.time_of_day;
    srv.tick_n(140); // past the 100-tick deep-sleep threshold
    let gated = srv.server.overworld().world.level_dat.time_of_day;
    assert!(
        gated >= before && gated < 24000,
        "at 100% of two players one sleeper is not enough (time {before} -> {gated})"
    );
    assert!(
        srv.player(N).sleeping_pos.is_some(),
        "and the player keeps sleeping"
    );

    // 50% of 2 is 1 sleeper: enough, so the clock jumps to the next morning.
    srv.cmd("gamerule players_sleeping_percentage 50");
    srv.tick_n(140);
    let after = srv.server.overworld().world.level_dat.time_of_day;
    assert!(
        after >= 24000,
        "the clock advanced past the night (got {after})"
    );
    // `wake_up_time` snaps to the next 24000 multiple, and the day cycle then
    // keeps advancing the 140 ticks this waits through.
    assert!(
        after % 24000 <= 140,
        "`wake_up_time` lands on a day boundary (got {after})"
    );
    assert!(
        srv.player(N).sleeping_pos.is_none(),
        "and the sleeper is woken"
    );
    let _ = &mut c2;
}

#[test]
fn a_bed_sleep_awards_sleep_in_bed_once() {
    use beichen_server::gameplay::statistics;
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    assert_eq!(statistics::value(&srv.server, eid, "minecraft:sleep_in_bed"), 0, "fixture: no sleep stat yet");
    sleep_in_bed(&mut srv, &mut c);
    // `awardStat(bedBlock.getSleptInBedStatType())` inside `ifRight` (`ServerPlayer`).
    assert_eq!(statistics::value(&srv.server, eid, "minecraft:sleep_in_bed"), 1, "a started bed sleep awards SLEEP_IN_BED once");
    assert_eq!(statistics::value(&srv.server, eid, "minecraft:sleep_in_straw_bed"), 0, "a bed never awards the straw stat");
}

/// A sleeper's claim more than a block from its position is a connection teleport back to the server's position
/// (`ServerGamePacketListenerImpl`), and the sleeper stays in bed: only `ServerPlayer.teleport` wakes a
/// sleeper, and the connection teleport does not call it.
#[test]
fn a_rejected_claim_from_a_sleeper_does_not_wake_it() {
    let (mut srv, mut c) = boot();
    sleep_in_bed(&mut srv, &mut c);
    let at = srv.player(N).pos;
    c.send(
        mc_protocol::packets::play_serverbound::MovePlayerPos::ID,
        &mc_protocol::packets::play_serverbound::MovePlayerPos {
            x: at.x + 3.0,
            y: at.y,
            z: at.z,
            on_ground: true,
            horizontal_collision: false,
        },
    );
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "a rejected claim must not wake the sleeper");
    assert_eq!(srv.player(N).pos, at, "the sleeper is teleported back, not moved");
}
