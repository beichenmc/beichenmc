//! Non-player hurt / below-world / area-cloud cadence / spectral glowing.
//!
//! Vanilla anchors:
//! - `ItemEntity.hurtServer` (`ItemEntity`) + `DEFAULT_HEALTH = 5`
//!   (`ItemEntity`); lava contact `Entity.lavaHurt` 4 dmg
//!   (`Entity`) via `LavaFluid.entityInside` (`LavaFluid`).
//! - `Entity.checkBelowWorld` → `onBelowWorld` discard (`Entity`)
//!   when `y < minY - 64` (`minY = -64` → y < -128).
//! - `ServerExplosion.hurtEntities` (`ServerExplosion`) +
//!   `ItemEntity.ignoreExplosion` only for non-blocklike blasts (`ItemEntity`).
//! - `AreaEffectCloud.serverTick` 5-tick reapply (`AreaEffectCloud`) via
//!   `mc_rules::consumables::{cloud_tick,cloud_apply}`.
//! - `SpectralArrow.doPostHurtEffects` Glowing 200 (`SpectralArrow`).

use beichen_player::entity::store::{EntData, ITEM_DEFAULT_HEALTH};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::item::SoundEvent;
use beichen_server::gameplay::entities;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

const N: &str = "HurA";

fn stone_stack() -> ItemStack {
    let item = mc_data::item::Item::from_name("minecraft:stone").expect("stone");
    ItemStack {
        item,
        count: 1,
        patch: Default::default(),
    }
}

fn spawn_item_at(srv: &mut TestServer, pos: Vec3) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        EntData::Item {
            stack: stone_stack(),
            pickup_delay: 40,
            age: 0,
            thrower: None,
            target: None,
            health: ITEM_DEFAULT_HEALTH,
        },
        pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

fn item_alive(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .entity_of(eid)
        .is_some_and(|e| !e.removed && matches!(e.data, EntData::Item { .. }))
}

fn item_health(srv: &TestServer, eid: i32) -> Option<i32> {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Item { health, .. } => Some(*health),
        _ => None,
    })
}

/// Drop a stone item into lava: health starts at 5, lava deals 4/tick
/// (`lavaHurt`), so the entity is gone within vanilla's short burn window
/// (well under the 8-tick fire-ignite second).
#[test]
fn item_in_lava_is_removed_within_burn_ticks() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 0 minecraft:lava");
    assert_eq!(srv.block_name(BlockPos::new(0, 201, 0)), "minecraft:lava");

    let eid = spawn_item_at(&mut srv, Vec3::new(0.5, 201.125, 0.5));
    assert_eq!(item_health(&srv, eid), Some(ITEM_DEFAULT_HEALTH));

    // Lava contact is a move-time effect: the first ticked tick takes the
    // full 4 (`Entity.lavaHurt`, `Entity`) — 5 -> 1.
    srv.tick();
    assert_eq!(
        item_health(&srv, eid),
        Some(1),
        "first tick in lava must deal exactly 4 (health 5 -> 1)"
    );

    let mut gone_at = None;
    for t in 2..=8 {
        srv.tick();
        if !item_alive(&srv, eid) {
            gone_at = Some(t);
            break;
        }
    }
    let gone_at = gone_at.expect("item must burn down in lava");
    assert!(
        gone_at <= 4,
        "item should be gone by the 4th tick (vanilla discards at 2), got {gone_at}"
    );
}

/// `Entity.checkBelowWorld`: y < minY - 64 = -128 → discard.
#[test]
fn item_below_world_is_removed() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Center y = -128.5 → feet ≈ -128.625, strictly below -128.
    let eid = spawn_item_at(&mut srv, Vec3::new(0.5, -128.5, 0.5));
    srv.tick_until("item discarded below world", 4, |s| {
        s.entity_of(eid).is_none_or(|e| e.removed)
    });
    assert!(
        !item_alive(&srv, eid),
        "item below y=-128 must be discarded"
    );
}

/// Destroy-interaction explosion near an item kills it (`hurtEntities` +
/// `ItemEntity.hurtServer`; KEEP blasts are ignored).
#[test]
fn explosion_destroys_nearby_item() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Explode in air so `getSeenPercent` isn't zeroed by the stone floor.
    let pos = Vec3::new(0.5, 203.0, 0.5);
    let eid = spawn_item_at(&mut srv, pos);
    assert!(item_alive(&srv, eid));
    entities::explode_at(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        pos,
        4.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Destroy,
    );
    srv.tick();
    assert!(
        !item_alive(&srv, eid),
        "explosion should destroy the item (health was {})",
        ITEM_DEFAULT_HEALTH
    );
}

/// Lingering-style cloud: wait 20, then apply on the 5-tick cadence
/// (`tickCount % 5 == 0`). `reapplicationDelay` is set to 5 so the same
/// player is eligible every sweep (vanilla default is 20).
#[test]
fn area_cloud_applies_on_five_tick_cadence() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let poison = mc_rules::effects::MobEffect::from_name("minecraft:poison").expect("poison");
    let inst = mc_rules::effects::MobEffectInstance::new(poison, 200);
    let eid = entities::spawn_area_effect_cloud(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        Vec3::new(0.5, 201.0, 0.5),
        vec![inst],
        3.0,
        600,
        None,
    );
    {
        let e = srv.server.entity_of_mut(eid).expect("cloud");
        if let EntData::AreaCloud {
            wait_time,
            reapplication_delay,
            radius_per_tick,
            radius_on_use,
            ..
        } = &mut e.data
        {
            *wait_time = 20;
            *reapplication_delay = 5;
            *radius_per_tick = 0.0;
            *radius_on_use = 0.0;
        }
    }

    let poison_id = poison.id;
    let mut applied: Vec<i32> = Vec::new();
    let mut last_dur = 0i32;
    for t in 1..=45 {
        srv.tick();
        let dur = srv
            .player(N)
            .effects
            .get(&poison_id)
            .map(|e| e.duration)
            .unwrap_or(0);
        // Fresh apply / reapply jumps duration back up toward 200.
        if dur > last_dur {
            applied.push(t);
        }
        last_dur = dur;
    }
    c.sync(&mut srv, 2);
    assert!(
        !applied.is_empty(),
        "cloud never applied poison; effects={:?}",
        srv.player(N).effects.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        applied[0] % 5,
        0,
        "first apply must land on the 5-tick sweep (waitTime=20), got {applied:?}"
    );
    assert!(
        applied[0] >= 20 && applied[0] <= 21,
        "first apply should be at waitTime 20, got {applied:?}"
    );
    for w in applied.windows(2) {
        let dt = w[1] - w[0];
        assert_eq!(
            dt, 5,
            "cloud reapply cadence should be 5 ticks, got {applied:?}"
        );
    }
    assert!(
        applied.len() >= 4,
        "expected several 5-tick reapplies, got {applied:?}"
    );
}

/// Spectral arrow hit applies Glowing 200 (`SpectralArrow`).
#[test]
fn spectral_arrow_hit_gives_glowing_200() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let owner = None;
    let aeid = entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 0,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner,
            spectral: true,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(0.5, 201.9, 2.5),
        Vec3::new(0.0, 0.0, -2.0),
        0.0,
        0.0,
        owner,
    );
    assert_eq!(
        srv.server.entity_of(aeid).map(|e| e.kind),
        Some(beichen_player::entity::store::EntityKind::SpectralArrow)
    );

    let glow = mc_rules::effects::MobEffect::from_name("minecraft:glowing").expect("glowing");
    srv.tick_until("spectral glowing", 40, |s| {
        s.players.players
            .values()
            .any(|p| p.identity.name == N && p.effects.contains_key(&glow.id))
    });
    c.sync(&mut srv, 4);
    let inst = srv
        .player(N)
        .effects
        .get(&glow.id)
        .unwrap_or_else(|| panic!("no glowing; effects={:?}", c.effects));
    assert_eq!(inst.amplifier, 0, "glowing amplifier 0");
    // Duration ticks down each player tick after apply; allow a few ticks of
    // drain from the until-loop but it must have started at 200.
    assert!(
        inst.duration > 160 && inst.duration <= 200,
        "glowing duration started at 200, got {}",
        inst.duration
    );
}

/// `LivingEntity.lavaHurt` (`Entity`):
///
/// ```java
/// if (this.level() instanceof ServerLevel serverLevel
///    && this.hurtServer(serverLevel, this.damageSources().lava(), 4.0F)
///    && this.shouldPlayLavaHurtSound() && !this.isSilent()) {
///    serverLevel.playSound(null, x, y, z, SoundEvents.GENERIC_BURN,
///                          this.getSoundSource(), 0.4F, 2.0F + random.nextFloat() * 0.4F);
/// }
/// ```
///
/// The sound is gated on `hurtServer` RETURNING TRUE, i.e. on the hit landing
/// outside the invulnerability window (`LivingEntity` returns
/// false for `damage <= lastHurt` inside it). A player standing in lava for two
/// seconds therefore hears about two burns (one per 20-tick window), not twenty;
/// vanilla also plays it to the player itself (`except = null`) at the player's
/// own sound source (PLAYERS = 7). We played no burn at all, and the hurt sound
/// we did send went out on every tick with source 3 (WEATHER) to the victim as
/// well.
#[test]
fn lava_plays_one_burn_sound_per_landed_hit_not_one_per_tick() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "LvA");
    srv.tp("LvA", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // A lava pool under the player's feet. Survival first, THEN the lava: a
    // creative player takes no fire damage at all.
    srv.cmd("gamemode survival LvA");
    srv.cmd("effect give LvA minecraft:regeneration 30 3 true");
    srv.cmd("fill -1 200 -1 1 201 1 minecraft:lava");
    c.sync(&mut srv, 4);
    c.clear_journal();
    c.sync(&mut srv, 30);

    let burns: Vec<wp::Sound> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.generic.burn"))
        .collect();
    assert!(!burns.is_empty(), "standing in lava plays the burn sound");
    for b in &burns {
        assert_eq!(b.volume, 0.4, "Entity.lavaHurt's volume");
        assert!((2.0..=2.4).contains(&b.pitch), "pitch is 2.0 + rnd*0.4, got {}", b.pitch);
        assert_eq!(b.source, 7, "the player's own source (PLAYERS)");
    }
    // One per landed hit, not one per tick: 30 ticks of lava is at most two
    // windows (invulnerable_time = 20), and the sound never repeats within one.
    assert!(
        burns.len() <= 3,
        "one burn per landed hit (invulnerability window), not per tick; got {}",
        burns.len()
    );
}

/// Regression: falling into lava and swimming/jumping upward must not have
/// `lavaHurt` / `on_fire` velocity syncs slam the client back down with stale
/// pre-entry fall velocity (`-0.96`) or phantom free-fall gravity.
#[test]
fn lava_hurt_does_not_slam_swimming_or_climbing_player_downward() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "LvSwim");
    srv.tp("LvSwim", 0.5, 205.0, 0.5);
    c.sync(&mut srv, 4);

    // 4-block-deep lava pool (y=200..=203) with solid bedrock floor at y=199.
    srv.cmd("fill -2 199 -2 2 199 2 minecraft:stone");
    srv.cmd("fill -2 200 -2 2 203 2 minecraft:lava");
    srv.cmd("gamemode survival LvSwim");
    srv.cmd("effect give LvSwim minecraft:regeneration 30 4 true");

    // Simulate entering lava with a steep fall velocity (like falling 13 blocks).
    srv.tp("LvSwim", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    srv.player_mut("LvSwim").delta.y = -0.9657;
    c.clear_journal();

    // Swim steadily upward in lava while taking multiple lava damage ticks.
    let eid = srv.eid("LvSwim");
    let mut y = 201.0;
    for _ in 0..25 {
        y += 0.035;
        c.move_to(&mut srv, 0.5, y, 0.5, false);
    }

    let lava_motions: Vec<f64> = c
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|m| m.id == eid)
        .map(|m| m.movement.y)
        .collect();
    assert!(
        !lava_motions.is_empty(),
        "expected lava damage to emit velocity sync packets"
    );
    for &vy in &lava_motions {
        assert!(
            vy >= -0.05,
            "lava damage velocity sync must not slam swimming player down with stale fall velocity; got {lava_motions:?}"
        );
    }

    // Now jump upward out of the top of the lava pool into air while on fire.
    c.clear_journal();
    let mut jump_y = 203.9;
    let jump_steps = [0.30, 0.22, 0.14, 0.06];
    for step in jump_steps {
        jump_y += step;
        c.move_to(&mut srv, 0.5, jump_y, 0.5, false);
    }
    let exit_motions: Vec<f64> = c
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|m| m.id == eid)
        .map(|m| m.movement.y)
        .collect();
    for &vy in &exit_motions {
        assert!(
            vy >= -0.08,
            "fire/lava tick while jumping out of lava must not slam player with phantom free-fall; got {exit_motions:?}"
        );
    }
}
