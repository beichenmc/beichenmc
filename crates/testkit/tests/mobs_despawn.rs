//! `Mob.checkDespawn` (`Mob`) against the nearest non-spectator
//! player of the mob's level (`EntityGetter`): a non-persistent mob
//! is removed once that player is more than 128 blocks away, however far the
//! rest of the world is. The distance is 3D (`Entity.distanceToSqr`), and a
//! level with no player leaves its mobs alone.

use beichen_player::GAMEMODE_CREATIVE;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};

const N: &str = "DespawnT";

/// A stone floor at `y` over x in `x±15`, z in ±15, with the chunks around `x`
/// resident through residency pins. A mob stands at `y + 1`.
fn floor(srv: &mut TestServer, x: i32, y: i32) {
    srv.ensure_chunks(BlockPos::new(x, y, 0), 2);
    let cx = x >> 4;
    for dx in -2..=2 {
        for dz in -2..=2 {
            srv.server.overworld_mut().world.force_loaded_mode.insert(ChunkPos::new(cx + dx, dz));
        }
    }
    srv.cmd(&format!("fill {} {} -15 {} {} 15 minecraft:stone", x - 15, y, x + 15, y));
    srv.cmd(&format!("fill {} {} -15 {} {} 15 minecraft:air", x - 15, y + 1, x + 15, y + 15));
}

fn boot_with_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("difficulty normal");
    floor(&mut srv, 0, 200);
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    (srv, c)
}

/// `summon minecraft:spider` → the eid the command prints.
fn summon_spider(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    // The reply is vanilla's `commands.summon.success` ("Summoned new Spider")
    // and carries no id, so read the eid back from the store.
    // `{}` skips `finalizeSpawn`: a plain spider gets a skeleton rider 1% of
    // the time (`Spider`), and the despawn check must see a bare spider.
    srv.summon_eid("minecraft:spider", x, y, z, "{}")
}

#[test]
fn mob_beyond_128_blocks_of_its_players_despawns() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let far = summon_spider(&mut srv, 140.5, 201.0, 0.5);
    srv.tick_n(3);
    assert!(
        srv.server.entity_of(far).is_none(),
        "a non-persistent mob 140 blocks from the level's player is discarded"
    );
}

/// `Allay.removeWhenFarAway` returns false (`Allay`), so an allay
/// 140 blocks from the level's player is kept where a spider is discarded.
#[test]
fn an_allay_beyond_128_blocks_is_kept() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let allay = srv.summon_eid("minecraft:allay", 140.5, 201.0, 0.5, "");
    srv.tick_n(3);
    assert!(srv.server.entity_of(allay).is_some(), "an allay never despawns on distance");
}

#[test]
fn mob_within_128_blocks_of_its_player_stays() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 120, 200);
    let near = summon_spider(&mut srv, 120.5, 201.0, 0.5);
    srv.tick_n(40);
    assert!(
        srv.server.entity_of(near).is_some(),
        "a mob 120 blocks away is inside the instant-despawn radius"
    );
}

#[test]
fn despawn_distance_is_three_dimensional() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 90, 200);
    floor(&mut srv, 90, 300);
    // Same flat distance (90 blocks) to the player, 0 and 100 blocks up.
    let level_mob = summon_spider(&mut srv, 90.5, 201.0, 0.5);
    let high = summon_spider(&mut srv, 90.5, 301.0, 0.5);
    srv.tick_n(3);
    assert!(
        srv.server.entity_of(level_mob).is_some(),
        "3D distance 90 blocks: kept"
    );
    assert!(
        srv.server.entity_of(high).is_none(),
        "flat 90 blocks but 3D ≈134 blocks: discarded (Entity.distanceToSqr is 3D)"
    );
}

#[test]
fn a_level_without_players_leaves_its_mobs_alone() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("difficulty normal");
    floor(&mut srv, 0, 200);
    floor(&mut srv, 140, 200);
    let far = summon_spider(&mut srv, 140.5, 201.0, 0.5);
    srv.tick_n(10);
    assert!(
        srv.server.entity_of(far).is_some(),
        "with no player in the level, checkDespawn finds no nearest player"
    );
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tick_n(2);
    assert!(
        srv.server.entity_of(far).is_none(),
        "once a player is in the level, the mob 140 blocks away despawns"
    );
}

/// `Axolotl.requiresCustomPersistence` (`Axolotl`) and
/// `AbstractFish.requiresCustomPersistence` (`AbstractFish`):
/// `super.requiresCustomPersistence() || fromBucket()`, so a bucket-caught
/// axolotl or fish never despawns however far the player walks. A wild one
/// still does (`removeWhenFarAway`).
#[test]
fn a_bucket_caught_axolotl_or_fish_never_despawns() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    // `/summon` with `FromBucketb` — the flag the bucket carries.
    let axolotl = srv.summon("minecraft:axolotl", 140.5, 201.0, 0.5, "{FromBucket:1b}");
    let fish = srv.summon("minecraft:cod", 140.5, 201.0, 2.5, "{FromBucket:1b}");
    // A wild axolotl at the same distance is removed (it is not persistent).
    let wild = srv.summon("minecraft:axolotl", 140.5, 201.0, 4.5, "{FromBucket:0b}");
    srv.tick_n(5);
    assert!(
        srv.server.entity_of(axolotl).is_some(),
        "a bucket-caught axolotl is persistent (Axolotl)"
    );
    assert!(
        srv.server.entity_of(fish).is_some(),
        "a bucket-caught fish is persistent (AbstractFish)"
    );
    assert!(
        srv.server.entity_of(wild).is_none(),
        "a wild axolotl 140 blocks out still despawns"
    );
}

/// `AbstractGolem.removeWhenFarAway` (`AbstractGolem`) returns false for iron, snow and copper golems, so
/// an iron golem 140 blocks from its player is kept where a spider is discarded.
#[test]
fn golems_are_kept_beyond_128_blocks() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let iron = srv.summon_eid("minecraft:iron_golem", 140.5, 201.0, 0.5, "{}");
    let snow = srv.summon_eid("minecraft:snow_golem", 140.5, 201.0, 2.5, "{}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(iron).is_some(), "an iron golem never despawns on distance");
    assert!(srv.server.entity_of(snow).is_some(), "a snow golem never despawns on distance");
}

/// `Shulker extends AbstractGolem` (`Shulker`), so it takes `AbstractGolem.removeWhenFarAway`
/// (`AbstractGolem`): a shulker 140 blocks from its player is kept where a spider is discarded.
#[test]
fn a_shulker_beyond_128_blocks_is_kept() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let shulker = srv.summon_eid("minecraft:shulker", 140.5, 201.0, 0.5, "{}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(shulker).is_some(), "a shulker never despawns on distance");
}

/// `ZombieHorse.removeWhenFarAway` returns true (`ZombieHorse`), overriding `Animal`'s false: an undead
/// horse 140 blocks out is discarded like a monster.
#[test]
fn a_zombie_horse_beyond_128_blocks_despawns() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let horse = srv.summon_eid("minecraft:zombie_horse", 140.5, 201.0, 0.5, "{}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(horse).is_none(), "a zombie horse 140 blocks out despawns");
}

/// `AbstractNautilus.removeWhenFarAway` returns true (`AbstractNautilus`), and a tame nautilus is
/// persistent (`requiresCustomPersistence`, `AbstractNautilus`): a wild one 140 blocks out is discarded,
/// a tamed one is kept.
#[test]
fn a_tame_nautilus_is_kept_and_a_wild_one_despawns() {
    use beichen_player::entity::living::MobVariant;
    use beichen_player::entity::store::EntData;
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let wild = srv.summon_eid("minecraft:nautilus", 140.5, 201.0, 0.5, "{}");
    let tame = srv.summon_eid("minecraft:nautilus", 140.5, 201.0, 2.5, "{}");
    if let Some(e) = srv.server.entity_of_mut(tame) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.variant = MobVariant::Nautilus {
                tame: true,
                owner: None,
                dash: Default::default(),
                attack_target_cooldown: None,
            };
        }
    }
    srv.tick_n(3);
    assert!(srv.server.entity_of(wild).is_none(), "a wild nautilus 140 blocks out despawns");
    assert!(srv.server.entity_of(tame).is_some(), "a tame nautilus is persistent");
}

/// `ElderGuardian`'s constructor calls `setPersistenceRequired()` (`ElderGuardian`), so a
/// `/summon` (no NBT, `finalize` path) elder guardian 140 blocks away is kept where a plain guardian goes.
#[test]
fn an_elder_guardian_beyond_128_blocks_is_kept_by_its_constructor() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let elder = srv.summon_eid("minecraft:elder_guardian", 140.5, 201.0, 0.5, "");
    srv.tick_n(3);
    assert!(
        srv.server.entity_of(elder).is_some(),
        "an elder guardian is persistent from its constructor and never despawns on distance"
    );
}

/// `AbstractFish.removeWhenFarAway` is `!fromBucket() && !hasCustomName()` (`AbstractFish`):
/// a named cod 140 blocks away (past the 64-block water-ambient radius, `MobCategory`) is kept.
#[test]
fn a_named_cod_beyond_64_blocks_is_kept() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let named = srv.summon_eid("minecraft:cod", 140.5, 201.0, 0.5, r#"{CustomName:'"tag"'}"#);
    let plain = srv.summon_eid("minecraft:cod", 140.5, 201.0, 2.5, "{}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(named).is_some(), "a named cod is kept");
    assert!(srv.server.entity_of(plain).is_none(), "an unnamed cod past 64 blocks is discarded");
}

/// `Enderman.requiresCustomPersistence` is true while a block is carried (`Enderman`): an
/// enderman holding a dirt block 140 blocks away is kept, and an empty-handed one is discarded.
#[test]
fn an_enderman_carrying_a_block_beyond_128_blocks_is_kept() {
    let (mut srv, _c) = boot_with_player();
    floor(&mut srv, 140, 200);
    let carrying = srv.summon_eid(
        "minecraft:enderman",
        140.5,
        201.0,
        0.5,
        r#"{carriedBlockState:{Name:"minecraft:dirt"}}"#,
    );
    let empty = srv.summon_eid("minecraft:enderman", 140.5, 201.0, 2.5, "{}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(carrying).is_some(), "an enderman carrying a block is kept");
    assert!(srv.server.entity_of(empty).is_none(), "an empty-handed enderman is discarded");
}

/// `Entity.startRiding` links the rider but does not move it — the seat is only
/// written by `Entity.rideTick` → `positionRider` (`Entity`,
/// `2399-2428`), which runs inside the VEHICLE's `tickPassenger`
/// (`ServerLevel`). So a rider whose own `checkDespawn`
/// (`ServerLevel`) comes before the vehicle's turn is still measured
/// where it stood when it climbed on: 60 blocks out, `distSqr` is past the
/// 32-block no-despawn radius and `noActionTime` is NOT reset (`Mob`)
/// — it keeps counting up through `serverAiStep` (`Mob`) instead of
/// going back to 0 next to the boat's player.
#[test]
fn a_rider_is_checked_where_it_stood_on_the_mount_tick() {
    let (mut srv, _c) = boot_with_player();
    let boat = srv.summon_eid("minecraft:oak_boat", 2.5, 201.0, 0.5, "{}");
    floor(&mut srv, 60, 200);
    let rider = summon_spider(&mut srv, 60.5, 201.0, 0.5);
    srv.tick_n(5);
    let before = match &srv.server.entity_of(rider).expect("spider").data {
        beichen_player::entity::store::EntData::Mob(m) => m.no_action_time,
        _ => panic!("not a mob"),
    };
    assert!(beichen_server::gameplay::passengers::mount(&mut srv.server, rider, boat));
    srv.tick();
    let after = match &srv.server.entity_of(rider).expect("spider").data {
        beichen_player::entity::store::EntData::Mob(m) => m.no_action_time,
        _ => panic!("not a mob"),
    };
    assert_eq!(
        after,
        before + 1,
        "checkDespawn measured the rider where it stood, not at the seat (before={before})"
    );
}

/// Same mount with the rider inside the no-despawn radius: the seat write is
/// deferred, but `tick_riders` (`Entity.positionRider`) still reseats the
/// rider onto the boat by the end of the tick.
#[test]
fn a_nearby_rider_is_seated_by_the_next_tick() {
    let (mut srv, _c) = boot_with_player();
    let boat = srv.summon_eid("minecraft:oak_boat", 2.5, 201.0, 0.5, "{}");
    floor(&mut srv, 60, 200);
    let rider = summon_spider(&mut srv, 60.5, 201.0, 0.5);
    assert!(beichen_server::gameplay::passengers::mount(&mut srv.server, rider, boat));
    srv.tick();
    let (rp, bp) = (
        srv.server.entity_of(rider).expect("the spider survives").pos,
        srv.server.entity_of(boat).expect("the boat stays").pos,
    );
    let dxz = ((rp.x - bp.x).powi(2) + (rp.z - bp.z).powi(2)).sqrt();
    assert!(dxz < 2.0, "the rider is seated on the boat, dxz={dxz}");
}

/// C6 regression: Paper's `delay-chunk-unloads-by` keeps a departing player's
/// simulation radius entity-ticking for the grace window after disconnect so
/// PvE-logging despawns non-persistent hostile mobs (both when another player
/// is >128 blocks away and when zero players remain in the dimension), while
/// strictly preserving persistent, named, leashed, passive, and boss mobs.
#[test]
fn pve_logging_despawns_hostile_mobs_during_unload_delay_and_preserves_persistent() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("difficulty normal");
    // Configure Paper's `chunks.delay-chunk-unloads-by` (10s = 200 ticks).
    srv.server.core_mut().knobs.paper_world.delay_chunk_unloads_by_ticks = 200;

    // Platform at origin (NO force_loaded_mode pins — chunks are ticked ONLY by the
    // player's simulation ticket and, after disconnect, by the quit-grace ticket!).
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");

    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(3);

    // Spawn a hostile mob, plus protected mobs that MUST NOT despawn.
    let hostile = srv.summon_eid("minecraft:zombie", 4.5, 201.0, 0.5, "{}");
    let persistent = srv.summon_eid("minecraft:zombie", 5.5, 201.0, 0.5, "{PersistenceRequired:1b}");
    let named = srv.summon_eid("minecraft:skeleton", 6.5, 201.0, 0.5, r#"{CustomName:'"Guard"'}"#);
    let passive = srv.summon_eid("minecraft:cow", 7.5, 201.0, 0.5, "{}");
    let boss = srv.summon_eid("minecraft:wither", 8.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(hostile).is_some(), "hostile alive while player online");

    // Player disconnects (sole player in the dimension).
    let (conn_id, eid) = {
        let p = srv.player(N);
        (p.conn_id, p.eid)
    };
    drop(c);
    srv.server.remove_player(conn_id, eid);

    assert!(
        !srv.server.overworld().world.unload_delay_tickets().is_empty(),
        "disconnect with delay-chunk-unloads-by > 0 must post a quit-grace ticket"
    );

    srv.tick_n(2);
    assert!(
        srv.server.overworld().world.is_entity_ticking(ChunkPos::new(0, 0)),
        "departing player's chunk must remain entity-ticking during unload-delay grace"
    );
    assert!(
        srv.server.entity_of(hostile).is_none(),
        "non-persistent hostile mob must despawn on disconnect during unload-delay grace"
    );
    assert!(
        srv.server.entity_of(persistent).is_some(),
        "PersistenceRequired mob must NEVER despawn on disconnect"
    );
    assert!(
        srv.server.entity_of(named).is_some(),
        "named mob must NEVER despawn on disconnect"
    );
    assert!(
        srv.server.entity_of(passive).is_some(),
        "passive animal must NEVER despawn on disconnect"
    );
    assert!(
        srv.server.entity_of(boss).is_some(),
        "boss mob must NEVER despawn on disconnect"
    );
}

/// C6 multiplayer case: when Player A disconnects next to a hostile mob while
/// Player B is >128 blocks away in the same dimension, the unload-delay ticket
/// keeps Player A's chunks entity-ticking so the hostile mob despawns immediately.
#[test]
fn pve_logging_with_distant_player_online_despawns_hostile_mob() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("difficulty normal");
    srv.server.core_mut().knobs.paper_world.delay_chunk_unloads_by_ticks = 200;

    srv.ensure_chunks(BlockPos::new(0, 200, 0), 2);
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:stone");
    srv.cmd("fill -15 201 -15 15 215 15 minecraft:air");
    srv.ensure_chunks(BlockPos::new(200, 200, 0), 2);
    srv.cmd("fill 185 200 -15 215 200 15 minecraft:stone");
    srv.cmd("fill 185 201 -15 215 215 15 minecraft:air");

    let c1 = FakeClient::connect(&mut srv, "QuitP");
    let _c2 = FakeClient::connect(&mut srv, "FarP");
    srv.tp("QuitP", 0.5, 201.0, 0.5);
    srv.tp("FarP", 200.5, 201.0, 0.5);
    srv.player_mut("QuitP").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut("FarP").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(3);

    let hostile = srv.summon_eid("minecraft:creeper", 4.5, 201.0, 0.5, "{}");
    srv.tick_n(3);
    assert!(srv.server.entity_of(hostile).is_some(), "creeper alive while QuitP is nearby");

    let (conn_id, eid) = {
        let p = srv.player("QuitP");
        (p.conn_id, p.eid)
    };
    drop(c1);
    srv.server.remove_player(conn_id, eid);
    srv.tick_n(2);

    assert!(
        srv.server.entity_of(hostile).is_none(),
        "creeper near QuitP must despawn immediately once QuitP disconnects and FarP is >128 blocks away"
    );
}

/// Bonus parity regression: `Mob.doHurtTarget` applies weapon enchantments
/// (e.g. Sharpness V = +3.0 damage) for enchanted mob melee weapons.
#[test]
fn mob_melee_applies_sharpness_weapon_enchantment() {
    let (mut srv, mut c) = boot_with_player();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);

    let plain_zombie = srv.summon_eid(
        "minecraft:zombie",
        1.5,
        201.0,
        0.5,
        r#"{NoAI:1b,equipment:{mainhand:{id:"minecraft:iron_sword",count:1}}}"#,
    );
    let sharp_zombie = srv.summon_eid(
        "minecraft:zombie",
        2.5,
        201.0,
        0.5,
        r#"{NoAI:1b,equipment:{mainhand:{id:"minecraft:iron_sword",count:1,components:{"minecraft:enchantments":{"minecraft:sharpness":5}}}}}"#,
    );
    srv.tick_n(2);

    let pid = srv.player(N).eid;
    srv.player_mut(N).health = 20.0;
    srv.player_mut(N).damage_cooldown_time = 0;
    assert!(beichen_server::gameplay::mobs::do_hurt_target(&mut srv.server, plain_zombie, pid));
    let dmg_plain = 20.0 - srv.health(N);

    srv.player_mut(N).health = 20.0;
    srv.player_mut(N).damage_cooldown_time = 0;
    assert!(beichen_server::gameplay::mobs::do_hurt_target(&mut srv.server, sharp_zombie, pid));
    let dmg_sharp = 20.0 - srv.health(N);

    assert!(
        dmg_sharp >= dmg_plain + 2.9,
        "Sharpness V mob sword should add +3.0 damage (plain={dmg_plain}, sharp={dmg_sharp})"
    );
}
