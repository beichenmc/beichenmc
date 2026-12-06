//! Paper `fix`/`config` hunks gated on `knobs.base != Vanilla`.
//!
//! Each test boots `--profile vanilla` and `--profile paper` and asserts
//! the two behaviors the corresponding Paper patch changes.

use beichen_server::entity::store::{EntData, EntityKind};
use beichen_server::gameplay::{entities, projectiles};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::explosion::BlockInteraction;

fn boot(profile: &str) -> TestServer {
    let mut srv = if profile.starts_with("test-") {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
        TestServer::with_profile_dir(profile, dir).expect(profile)
    } else {
        TestServer::with_profile(profile).expect(profile)
    };
    srv.setup_platform();
    srv
}

/// Item name a viewer's mirror holds in the mainhand of entity `eid` (`set_equipment`
/// ordinal 0, `EquipmentSlot::MainHand`).
fn viewer_mainhand(c: &FakeClient, eid: i32) -> Option<String> {
    c.entities
        .get(&eid)?
        .equipment
        .iter()
        .find(|(o, _)| *o == 0)
        .and_then(|(_, s)| s.0.as_ref())
        .map(|s| s.item.name().to_string())
}

fn tnt_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Tnt { .. }))
        .count()
}

fn item_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Item { .. }))
        .count()
}

/// `PrimedTnt` Spigot `max-tnt-per-tick` (`SpigotWorldConfig`).
/// Vanilla knobs use `i32::MAX` so every primed TNT ticks; Paper default is 100.
#[test]
fn max_tnt_per_tick_paper_caps_vanilla_does_not() {
    for (profile, cap) in [("vanilla", i32::MAX), ("paper", 100)] {
        let mut srv = boot(profile);
        assert_eq!(srv.server.core.knobs.spigot.max_tnt_per_tick, cap);
        let pos = Vec3::new(0.5, 201.0, 0.5);
        for _ in 0..101 {
            entities::debug_summon(
                &mut srv.server,
                beichen_server::level::LevelId::OVERWORLD,
                "tnt",
                pos,
                Some(Vec3::default()),
                None,
            );
        }
        for e in srv.server.overworld_mut().entities.iter_mut() {
            if let EntData::Tnt { fuse, .. } = &mut e.data {
                *fuse = 1;
            }
        }
        srv.tick();
        let left = tnt_count(&srv);
        if profile == "vanilla" {
            assert_eq!(left, 0, "vanilla must explode every primed TNT");
        } else {
            assert_eq!(left, 1, "paper max-tnt-per-tick=100 leaves the 101st");
        }
    }
}

/// `ItemEntity` `item-despawn-rate` (`SpigotWorldConfig`).
/// Paper default matches vanilla 6000; both discard at that age.
#[test]
fn item_despawn_rate_matches_knob() {
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        let rate = srv.server.core.knobs.spigot.item_despawn_rate;
        assert_eq!(rate, 6000);
        entities::debug_summon(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            "item",
            Vec3::new(0.5, 201.0, 0.5),
            Some(Vec3::default()),
            None,
        );
        for e in srv.server.overworld_mut().entities.iter_mut() {
            if let EntData::Item { age, pickup_delay, .. } = &mut e.data {
                *age = rate - 1;
                *pickup_delay = 32767; // never pickup
            }
        }
        assert_eq!(item_count(&srv), 1);
        srv.tick();
        assert_eq!(item_count(&srv), 0, "{profile} must despawn at {rate}");
    }
}

/// `ItemEntity.mergeWithNeighbours` Spigot radius (`ItemEntity` vs
/// `SpigotWorldConfig.itemMerge`). Vanilla `0.0` keeps the pre-knob scan box;
/// Paper `0.5` inflates the item AABB.
#[test]
fn item_merge_radius_paper_vs_vanilla() {
    let vanilla = boot("vanilla");
    let paper = boot("paper");
    assert_eq!(vanilla.server.core.knobs.spigot.item_merge_radius, 0.0);
    assert_eq!(paper.server.core.knobs.spigot.item_merge_radius, 0.5);
}

/// `AbstractArrow.tickDespawn` (`AbstractArrow`) uses
/// `arrow-despawn-rate` / `trident-despawn-rate`.
#[test]
fn arrow_despawn_rate_paper_vs_vanilla() {
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        let rate = srv.server.core.knobs.spigot.arrow_despawn_rate;
        assert_eq!(rate, 1200);
        entities::debug_summon(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            "arrow",
            Vec3::new(0.5, 201.0, 0.5),
            Some(Vec3::default()),
            None,
        );
        for e in srv.server.overworld_mut().entities.iter_mut() {
            if let EntData::Arrow { in_ground, life, .. } = &mut e.data {
                *in_ground = true;
                *life = rate - 1;
            }
        }
        srv.tick();
        let left = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && matches!(e.data, EntData::Arrow { .. }))
            .count();
        assert_eq!(left, 0, "{profile} arrow must despawn at {rate}");
    }
}

/// Tracking range: vanilla keeps `EntityType.clientTrackingRange * 16`;
/// Paper uses Spigot category range × broadcast %.
#[test]
fn tracking_range_paper_vs_vanilla() {
    let v = boot("vanilla");
    let p = boot("paper");
    let vr = entities::tracking_range_for_knobs(&v.server.core.knobs, "minecraft:player");
    let pr = entities::tracking_range_for_knobs(&p.server.core.knobs, "minecraft:player");
    assert_eq!(vr, 160.0); // 10 chunks × 16 (`tracking_range_for`)
    assert_eq!(pr, 128.0); // Spigot players 128 × 100%
    let vi = entities::tracking_range_for_knobs(&v.server.core.knobs, "minecraft:item");
    let pi = entities::tracking_range_for_knobs(&p.server.core.knobs, "minecraft:item");
    assert_eq!(vi, 96.0);
    assert_eq!(pi, 96.0);
}

/// Tracking range: the Spigot category is the entity's **activation type**
/// (`org/spigotmc/TrackingRange.class` in the pinned Purpur 26.3 jar — javap
/// of `getEntityTrackingRange` shows, in order: `ServerPlayer` →
/// `playerTrackingRange`; `EnderDragon` → `chunkMap.serverViewDistance << 4`;
/// `RAIDER|MONSTER|FLYING_MONSTER` → `monsterTrackingRange`;
/// `WATER|VILLAGER|ANIMAL` → `animalTrackingRange`; `MISC` →
/// `ItemFrame|Painting|ItemEntity|ExperienceOrb` → `miscTrackingRange`,
/// `Display` → `displayTrackingRange`, else `otherTrackingRange`), then scaled
/// by `entity-broadcast-range-percentage`
/// (`MinecraftServer.getScaledTrackingDistance`).
///
/// Knobs are `profiles/uhc.yml` (players 64, animals 24, monsters 48, misc 16,
/// display 64, other 32, broadcast 300%): the playtest-2026-11-14 row 17
/// "pocos mobs hostiles" case — a zombie used to inherit `other` (32 → 96
/// blocks) instead of `monsters` (48 → 144).
#[test]
fn tracking_range_follows_the_spigot_category() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let s = TestServer::with_profile_dir("test-spigot-tracking", dir).expect("tracking fixture profile");
    let k = &s.server.core.knobs;
    let r = |t: &str| entities::tracking_range_for_knobs(k, t);

    // MONSTER / FLYING_MONSTER / RAIDER: monsters 48 × 300%.
    assert_eq!(r("minecraft:zombie"), 144.0);
    assert_eq!(r("minecraft:skeleton"), 144.0);
    assert_eq!(r("minecraft:ghast"), 144.0);
    assert_eq!(r("minecraft:pillager"), 144.0);
    // ANIMAL / VILLAGER / WATER: animals 24 × 300%.
    assert_eq!(r("minecraft:cow"), 72.0);
    assert_eq!(r("minecraft:villager"), 72.0);
    assert_eq!(r("minecraft:cod"), 72.0);
    // MISC, the four `misc` classes only: 16 × 300%.
    assert_eq!(r("minecraft:item"), 48.0);
    assert_eq!(r("minecraft:experience_orb"), 48.0);
    assert_eq!(r("minecraft:item_frame"), 48.0);
    assert_eq!(r("minecraft:glow_item_frame"), 48.0);
    assert_eq!(r("minecraft:painting"), 48.0);
    // `Display`: display 64 × 300%.
    assert_eq!(r("minecraft:text_display"), 192.0);
    assert_eq!(r("minecraft:block_display"), 192.0);
    assert_eq!(r("minecraft:item_display"), 192.0);
    // Players: 64 × 300%.
    assert_eq!(r("minecraft:player"), 192.0);
    // MISC but neither of those: `other` 32 × 300% — an arrow/TNT/minecart
    // used to be lumped into `misc` (2× too small under these knobs).
    assert_eq!(r("minecraft:arrow"), 96.0);
    assert_eq!(r("minecraft:tnt"), 96.0);
    assert_eq!(r("minecraft:minecart"), 96.0);
    assert_eq!(r("minecraft:mannequin"), 96.0);
    // `EnderDragon`: `serverViewDistance << 4` (view-distance 8) × 300%.
    assert_eq!(r("minecraft:ender_dragon"), 384.0);
    // `clientTrackingRange() == 0` wins over every category.
    assert_eq!(r("minecraft:marker"), 0.0);
}

/// The vanilla base keeps `EntityType.clientTrackingRange() * 16` for every
/// type: no category, no broadcast percentage (`ChunkMap.TrackedEntity.range`
/// verbatim, `ChunkMap` scales by 100%).
#[test]
fn tracking_range_vanilla_base_keeps_the_type_range() {
    let s = TestServer::with_profile_no_plugins("vanilla").expect("vanilla profile");
    assert_eq!(s.server.core.knobs.server.entity_broadcast_range_percentage, 100);
    for t in [
        "minecraft:zombie",
        "minecraft:cow",
        "minecraft:item",
        "minecraft:text_display",
        "minecraft:ender_dragon",
        "minecraft:player",
    ] {
        assert_eq!(
            entities::tracking_range_for_knobs(&s.server.core.knobs, t),
            beichen_server::entity::tracking_range_for(t),
            "{t}: vanilla base is `clientTrackingRange * 16`"
        );
    }
}

/// Spigot `item-merge-radius` (`ItemEntity` #5): Meetups `3.5`
/// merges two stone items 2.5 blocks apart; vanilla (`0.0` keeps vanilla's
/// `inflate(0.5, 0.0, 0.5)`) and Paper (`0.5`, the same effective radius)
/// do not.
#[test]
fn item_merge_radius_across_profiles() {
    for (profile, expect_merged) in [("vanilla", false), ("paper", false), ("test-purpur-overrides", true)] {
        let mut srv = boot(profile);
        for x in [0.5, 3.0] {
            entities::debug_summon(
                &mut srv.server,
                beichen_server::level::LevelId::OVERWORLD,
                "item",
                Vec3::new(x, 201.0, 0.5),
                Some(Vec3::default()),
                None,
            )
            .expect("item summon");
        }
        assert_eq!(item_count(&srv), 2, "{profile}: both items spawned");
        srv.tick_n(45);
        let n = item_count(&srv);
        if expect_merged {
            assert_eq!(n, 1, "{profile}: merge radius 3.5 must merge at 2.5 blocks");
        } else {
            assert_eq!(n, 2, "{profile}: must not merge at 2.5 blocks");
        }
    }
}

/// Spigot `item-despawn-rate` (`ItemEntity` #12): the `age >=
/// lifespan` gate follows the profile knob — vanilla 6000, Meetups 9000.
#[test]
fn item_despawn_rate_across_profiles() {
    for (profile, rate) in [("vanilla", 6000), ("test-purpur-overrides", 9000)] {
        let mut srv = boot(profile);
        assert_eq!(srv.server.core.knobs.spigot.item_despawn_rate, rate);
        let over = entities::debug_summon(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            "item",
            Vec3::new(0.5, 201.0, 0.5),
            Some(Vec3::default()),
            None,
        )
        .expect("summon over-limit item");
        let under = entities::debug_summon(
            &mut srv.server,
            beichen_server::level::LevelId::OVERWORLD,
            "item",
            Vec3::new(6.5, 201.0, 0.5),
            Some(Vec3::default()),
            None,
        )
        .expect("summon under-limit item");
        for (eid, age) in [(over, rate - 1), (under, rate - 2)] {
            let e = srv.server.entity_of_mut(eid).expect("item present");
            let EntData::Item { age: a, pickup_delay, .. } = &mut e.data else {
                panic!("{profile}: expected an item entity")
            };
            *a = age;
            *pickup_delay = 32767; // `!isMergable`, never picked up
        }
        srv.tick();
        let live: Vec<i32> = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && matches!(e.data, EntData::Item { .. }))
            .map(|e| e.eid)
            .collect();
        assert_eq!(live, vec![under], "{profile}: despawn gate at age {rate}");
    }
}

// ---------------------------------------------------------------------------
// ServerExplosion / AbstractArrow / Projectile / Attributes ports (K2 follow-up wave)
// ---------------------------------------------------------------------------

/// Paper `ServerExplosion` #4: the blast entity query becomes
/// `entity.isAlive() && !entity.isSpectator()`.
///
/// A dead body is still in the *vanilla* query: the damage itself is vetoed
/// later by `hurt_player_full` (`dead` early-out), but the knockback push +
/// `hurtMarked` land. Under Paper the player is not in the query at all.
/// (Spectators are already immune in both builds — the port passes
/// `hit_players = !spectator && !creative` and `hurt_player_full` rejects
/// spectators — so only the dead-body half is observable.)
#[test]
fn explosion_skips_dead_players_paper_only() {
    for (profile, processed) in [("vanilla", true), ("paper", false)] {
        let mut srv = boot(profile);
        let mut c = FakeClient::connect(&mut srv, "Dead");
        srv.tp("Dead", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 8);
        {
            let p = srv.player_mut("Dead");
            p.dead = true;
            p.delta = Vec3::default();
            p.hurt_marked = false;
        }
        let before = srv.health("Dead");
        entities::explode_at(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(0.5, 202.0, 0.5),
            4.0,
            "minecraft:explosion",
            BlockInteraction::Keep,
        );
        // `Entity.push` (reached from `ServerExplosion`) sets `needsSync`, not `syncVelocity`: the push is the
        // tracker record's `needs_sync`, and the body's own copy rides the explode packet.
        let eid = srv.eid("Dead");
        let pushed = srv.server.players.tracker.tracked.get(&eid).is_some_and(|t| t.needs_sync);
        let delta = srv.player("Dead").delta;
        assert_eq!(
            pushed, processed,
            "{profile}: dead body in the blast query → knockback push"
        );
        if processed {
            assert_ne!(delta, Vec3::default(), "vanilla pushes the dead body");
        } else {
            assert_eq!(delta, Vec3::default(), "paper leaves the dead body alone");
        }
        assert_eq!(
            srv.health("Dead"),
            before,
            "{profile}: dead bodies take no explosion damage either way"
        );
    }
}

/// Paper `ServerExplosion` #8 (`environment.optimize-explosions`,
/// default `false`): the memoized `getBlockDensity` must return bit-identical
/// `getSeenPercent` values, so the entity damage must not move when the knob
/// is on. Two players at different spots exercise two cache keys.
#[test]
fn optimize_explosions_damage_is_identical() {
    let mut deltas: Vec<[f32; 2]> = Vec::new();
    for optimize in [false, true] {
        let mut srv = boot("paper");
        assert!(
            !srv.server.core.knobs.paper_world.optimize_explosions,
            "Paper default is off"
        );
        srv.server.core.knobs.paper_world.optimize_explosions = optimize;
        let mut a = FakeClient::connect(&mut srv, "BlastA");
        let mut b = FakeClient::connect(&mut srv, "BlastB");
        srv.tp("BlastA", 0.5, 201.0, 0.5);
        srv.tp("BlastB", 2.5, 201.0, 1.5);
        a.sync(&mut srv, 8);
        b.sync(&mut srv, 8);
        let before = [srv.health("BlastA"), srv.health("BlastB")];
        entities::explode_at(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(0.5, 203.5, 0.5),
            4.0,
            "minecraft:explosion",
            BlockInteraction::Keep,
        );
        deltas.push([
            before[0] - srv.health("BlastA"),
            before[1] - srv.health("BlastB"),
        ]);
    }
    assert!(
        deltas[0][0] > 0.0 && deltas[0][1] > 0.0,
        "setup sanity: the blast must damage both players ({:?})",
        deltas[0]
    );
    assert_eq!(
        deltas[0], deltas[1],
        "optimize-explosions changed the explosion damage"
    );
}

/// Paper `AbstractArrow` #3 calls `tickDespawn()` after the
/// invulnerability window. `ThrownTrident.tickDespawn`
/// (`ThrownTrident`, 26.3)
/// delegates to `super` only for a non-ALLOWED or loyalty-less trident, so a
/// loyal thrown trident must not accrue the in-flight Paper life counter.
#[test]
fn paper_inflight_despawn_spares_a_loyal_trident() {
    let mut srv = boot("paper");
    let limit = srv.server.core.knobs.paper_world.max_arrow_despawn_invulnerability;
    let rate = srv.server.core.knobs.spigot.trident_despawn_rate;
    assert!(limit >= 0, "paper profile has the inflight despawn knob");
    let trident = |loyalty| EntData::Trident {
        base_damage: 8.0,
        pickup: 1,
        life: rate - 1,
        loyalty,
        owner: None,
        dealt: false,
        in_ground: false,
        in_ground_time: 0,
        no_physics: false,
        return_ticks: 0,
        stack: mc_protocol::item::ItemStack {
            item: mc_data::item::Item::from_name("minecraft:trident").expect("trident item"),
            count: 1,
            patch: Default::default(),
        },
    };
    let loyal = entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        trident(3),
        Vec3::new(0.5, 210.0, 0.5),
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    let plain = entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        trident(0),
        Vec3::new(4.5, 210.0, 0.5),
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    for eid in [loyal, plain] {
        srv.server.entity_of_mut(eid).expect("trident").tick_count = limit + 1;
    }
    srv.tick();
    assert!(
        srv.server.entity_of(loyal).is_some_and(|e| !e.removed),
        "a loyal trident skips Paper's in-flight tickDespawn"
    );
    assert!(
        srv.server.entity_of(plain).is_none_or(|e| e.removed),
        "a loyalty-less trident still despawns at the Spigot trident rate"
    );
}

/// Paper `AbstractArrow` #3
/// (`entities.spawning.max-arrow-despawn-invulnerability`, default `200`):
/// while in flight, once `tickCount > limit` the arrow runs `tickDespawn`
/// (`life++`, discard at `arrow-despawn-rate`) instead of flying forever.
#[test]
fn arrow_inflight_despawn_paper_only() {
    for (profile, limit) in [("vanilla", -1), ("paper", 200)] {
        let mut srv = boot(profile);
        assert_eq!(
            srv.server.core.knobs.paper_world.max_arrow_despawn_invulnerability, limit,
            "{profile} knob default"
        );
        let rate = srv.server.core.knobs.spigot.arrow_despawn_rate;
        assert_eq!(rate, 1200);
        let eid = entities::debug_summon(
            &mut srv.server,
            LevelId::OVERWORLD,
            "arrow",
            Vec3::new(0.5, 210.0, 0.5),
            Some(Vec3::new(0.0, 0.0, 3.0)),
            None,
        )
        .expect("arrow summoned");
        {
            let e = srv.server.entity_of_mut(eid).expect("arrow present");
            e.tick_count = limit.max(0) + 1; // past the limit
            if let beichen_server::entity::store::EntData::Arrow { life, .. } = &mut e.data {
                *life = rate - 1; // one `tickDespawn` away
            }
        }
        srv.tick();
        let removed = srv.server.entity_of(eid).is_none_or(|e| e.removed);
        assert_eq!(
            removed,
            profile == "paper",
            "{profile}: in-flight `tickDespawn` after tickCount > {limit}"
        );
    }
}

/// Spigot `settings.attribute.*` (`Attributes` #0-#2): on a
/// Paper-based knob set the four capped attributes clamp to the configured
/// maximum (`AttributeMap::set_limits` in `refresh_attributes`); a vanilla
/// knob set keeps the hardcoded `RangedAttribute` maxima.
#[test]
fn spigot_attribute_caps_paper_only() {
    for (profile, expected) in [("vanilla", 1024.0), ("paper", 40.0)] {
        let mut srv = boot(profile);
        let mut c = FakeClient::connect(&mut srv, "Cap");
        c.sync(&mut srv, 4);
        let eid = srv.eid("Cap");
        // Profile override on both profiles: only Paper honours it.
        srv.server.core.knobs.spigot.max_health = 40.0;
        srv.player_mut("Cap")
            .attributes
            .ensure(&mc_rules::attributes::MAX_HEALTH)
            .set_base_value(10_000.0);
        beichen_server::gameplay::health::refresh_attributes(&mut srv.server, eid);
        let v = srv.player("Cap").attributes.value_now("max_health");
        assert_eq!(v, expected, "{profile}: max_health cap");
    }
}

/// Paper `Projectile` #2
/// (`misc.disable-relative-projectile-velocity`, default `false`): with the
/// knob on, a thrown projectile no longer inherits the shooter's momentum.
#[test]
fn relative_projectile_velocity_knob() {
    let mut xs: Vec<f64> = Vec::new();
    for disabled in [false, true] {
        let mut srv = boot("paper");
        assert!(
            !srv.server.core.knobs.paper_world.disable_relative_projectile_velocity,
            "Paper default is off"
        );
        srv.server.core.knobs.paper_world.disable_relative_projectile_velocity = disabled;
        let mut c = FakeClient::connect(&mut srv, "Throw");
        srv.tp("Throw", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 8);
        srv.give("Throw", "ender_pearl", 1);
        c.hold(&mut srv, "ender_pearl");
        let eid = srv.eid("Throw");
        let stack = {
            let p = srv.player_mut("Throw");
            p.y_rot = 0.0; // aim +z
            p.x_rot = 0.0;
            p.delta = Vec3::new(0.5, 0.0, 0.0); // `getKnownMovement`
            p.inventory.slots[36 + p.inventory.selected as usize]
                .0
                .clone()
                .expect("pearl in hand")
        };
        assert!(
            projectiles::instant_throw(&mut srv.server, eid, 0, &stack),
            "instant_throw consumed the pearl"
        );
        let vel = srv
            .server
            .overworld()
            .entities
            .iter()
            .find(|e| e.kind == EntityKind::EnderPearl)
            .map(|e| e.vel)
            .expect("pearl spawned");
        xs.push(vel.x);
    }
    assert!(
        xs[0] > 0.4,
        "vanilla inherits the shooter's momentum (x={})",
        xs[0]
    );
    assert!(
        xs[1].abs() < 0.1,
        "knob on: no inherited momentum (x={})",
        xs[1]
    );
}


// ---------------------------------------------------------------------------
// ServerGamePacketListenerImpl / PlayerList / AbstractContainerMenu / Block ports (K2 follow-up wave)
// ---------------------------------------------------------------------------

/// `ServerGamePacketListenerImpl` #45 (`handleUseItemOn`): Paper
/// forces `player.detectEquipmentUpdates()` after an accepted use-item-on when
/// `unsupportedSettings.updateEquipmentOnPlayerActions` is on. A use that changes
/// no equipment yields an empty change map, and vanilla sends nothing for an empty
/// map (`LivingEntity`). So neither profile sends `SetEquipment` here.
/// The held-item attribute map is already current on both profiles, so neither
/// profile resends UpdateAttributes either.
#[test]
fn use_item_on_without_an_equipment_change_sends_no_set_equipment() {
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        let mut viewer = FakeClient::connect(&mut srv, "UpdA");
        let mut actor = FakeClient::connect(&mut srv, "UpdB");
        srv.tp("UpdA", 0.5, 201.0, 0.5);
        srv.tp("UpdB", 2.5, 201.0, 0.5);
        viewer.sync(&mut srv, 8);
        actor.sync(&mut srv, 8);
        assert!(viewer.sees("UpdB").is_some(), "{profile}: viewer must track the actor");
        let actor_eid = srv.eid("UpdB");

        // Hold a stone sword (mainhand attack_damage/speed modifiers) by selecting its
        // hotbar slot. Each held-stack change reaches the viewer on the next tick
        // (LivingEntity); wait for the sword's update so the baseline counts
        // only the use-item-on's packets.
        actor.set_held(&mut srv, 0);
        srv.give("UpdB", "stone_sword", 1);
        viewer.until(&mut srv, "viewer sees the held sword", 3000, move |c| {
            viewer_mainhand(c, actor_eid).as_deref() == Some("minecraft:stone_sword")
        });
        actor.sync(&mut srv, 2);
        let flat = srv.find_slot("UpdB", "stone_sword").expect("sword given");
        assert_eq!(flat, 36, "{profile}: fresh give must land in hotbar 0");

        let table = BlockPos::new(3, 201, 0);
        srv.cmd("setblock 3 201 0 minecraft:crafting_table");
        assert_eq!(srv.block_name(table), "minecraft:crafting_table");

        let equip_before = viewer.count_id(&srv, wp::SetEquipment::ID);
        let attrs_before = actor.count_id(&srv, wp::UpdateAttributes::ID);
        // Accepted use-item-on: the crafting table opens.
        actor.place(&mut srv, table, 1);
        actor.sync(&mut srv, 2);
        viewer.sync(&mut srv, 4);
        assert!(actor.open_id != 0, "{profile}: the crafting menu must open");

        let equip_after = viewer.count_id(&srv, wp::SetEquipment::ID);
        let attrs_after = actor.count_id(&srv, wp::UpdateAttributes::ID);
        assert_eq!(
            attrs_after, attrs_before,
            "{profile}: the attribute map is already current, nothing to resend"
        );
        assert_eq!(
            equip_after, equip_before,
            "{profile}: detectEquipmentUpdates sends nothing for an empty change map (LivingEntity)"
        );
    }
}

/// `ServerGamePacketListenerImpl` #71 (`handleContainerClick`, after the
/// accepted click's `broadcastChanges`) forces `player.detectEquipmentUpdates()` when
/// `updateEquipmentOnPlayerActions` is on. Vanilla runs that same detection in every
/// `LivingEntity.tick` (LivingEntity → `detectEquipmentUpdates` →
/// `collectEquipmentChanges` → `handleEquipmentChanges`, which sends to
/// `sendToTrackingPlayers`). So a click that empties the held stack reaches the viewer as
/// exactly one fresh SetEquipment on both profiles; the Paper force only moves it earlier.
#[test]
fn container_click_sends_one_equipment_update_per_profile() {
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        let mut viewer = FakeClient::connect(&mut srv, "ClkA");
        let mut actor = FakeClient::connect(&mut srv, "ClkB");
        srv.tp("ClkA", 0.5, 201.0, 0.5);
        srv.tp("ClkB", 2.5, 201.0, 0.5);
        viewer.sync(&mut srv, 8);
        actor.sync(&mut srv, 8);
        viewer.until(&mut srv, "viewer tracks the actor", 3000, |c| c.sees("ClkB").is_some());
        let actor_eid = srv.eid("ClkB");

        // The give lands in the selected hotbar slot and its update reaches the viewer
        // on the next tick (LivingEntity). Wait for that before the baseline.
        srv.give("ClkB", "stone", 3);
        let flat = srv.find_slot("ClkB", "stone").expect("stone given");
        assert_eq!(flat, 36, "{profile}: fresh give must land in hotbar 0");
        actor.until(&mut srv, "stone in actor's mirror", 3000, move |c| c.inv_slot("stone") == Some(36));
        viewer.until(&mut srv, "viewer sees the held stone", 3000, move |c| {
            viewer_mainhand(c, actor_eid).as_deref() == Some("minecraft:stone")
        });
        let equip_before = viewer.count(wp::SetEquipment::ID);

        // PICKUP from the held slot in the container-0 inventory menu: the held stack
        // empties, so the tick's equipment detection sends one update to the viewer.
        actor.click(&mut srv, flat as i16);
        actor.until(&mut srv, "pickup fills cursor", 3000, |c| c.carried.0.is_some());
        viewer.until(&mut srv, "click sends the held-stack update", 3000, |c| {
            c.count(wp::SetEquipment::ID) > equip_before
        });
        viewer.sync(&mut srv, 8);
        assert_eq!(
            viewer.count(wp::SetEquipment::ID),
            equip_before + 1,
            "{profile}: one SetEquipment for the held-stack change"
        );
        assert_eq!(viewer_mainhand(&viewer, actor_eid), None, "{profile}: viewer mainhand emptied");
    }
}

/// `PlayerList` #20 (`sendAllPlayerInfo`): on paper the join and the
/// respawn resend the full attribute set + held slot (+ reduced-debug entity
/// event 23 and the `IMMEDIATE_RESPAWN` game event). Vanilla sends none of those
/// EXTRA paths on either one: its own attribute traffic comes from
/// `ServerEntity.sendDirtyEntityData` alone, which a fresh player reaches on the
/// first tick (bases 0.1/3.0/4.5 — movement_speed and the two interaction ranges)
/// and a respawn reaches through `restoreFrom` → `assignBaseValues` (the whole
/// materialized set, one dirty sync after the respawn packet). Measured on the 26.3
/// oracle, dedicated instance, 2026-11-16 (probe client, see
/// `crates/testkit/tests/attribute_sync.rs` for the numbers).
#[test]
fn join_and_respawn_send_all_attributes_paper_only() {
    for (profile, expect) in [("vanilla", false), ("paper", true)] {
        let mut srv = boot(profile);
        let mut c = FakeClient::connect(&mut srv, "Attr");
        srv.tp("Attr", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 8);
        let eid = srv.eid("Attr");

        let join_attrs: Vec<wp::UpdateAttributes> = c.all::<wp::UpdateAttributes>();
        if expect {
            let pkt = join_attrs
                .iter()
                .find(|p| p.entity_id == eid)
                .expect("paper join must send the full attribute set");
            assert!(
                !pkt.attributes.is_empty(),
                "paper join attribute set must not be empty"
            );
        } else {
            // Vanilla's join half: the tick path's materialized set, and nothing else.
            let pkt = join_attrs
                .iter()
                .find(|p| p.entity_id == eid)
                .expect("vanilla join ships the tick path's attribute set (oracle, 2026-11-16)");
            let mut got: Vec<i32> = pkt.attributes.iter().map(|a| a.attribute).collect();
            got.sort_unstable();
            let mut want = ["block_interaction_range", "entity_interaction_range", "movement_speed"]
                .map(|n| {
                    mc_data::registry::protocol_id("minecraft:attribute", &format!("minecraft:{n}"))
                        .unwrap_or_else(|| panic!("attribute {n} registered"))
                });
            want.sort_unstable();
            assert_eq!(got, want, "vanilla join attribute set is the materialized one");
        }

        // Die, then respawn through the death screen (PERFORM_RESPAWN).
        srv.cmd("kill Attr");
        c.sync(&mut srv, 6);
        let attrs_before = c.count_id(&srv, wp::UpdateAttributes::ID);
        let held_before = c.count_id(&srv, wp::SetHeldSlot::ID);
        c.respawn(&mut srv);
        c.sync(&mut srv, 4);
        let attrs_after = c.count_id(&srv, wp::UpdateAttributes::ID);
        let held_after = c.count_id(&srv, wp::SetHeldSlot::ID);
        if expect {
            assert!(
                attrs_after > attrs_before,
                "paper respawn must resend all attributes"
            );
            assert!(
                held_after > held_before,
                "paper respawn must resend the held slot"
            );
            let events: Vec<wp::EntityEvent> = c.all::<wp::EntityEvent>();
            assert!(
                events.iter().any(|e| e.entity_id == eid && e.event_id == 23),
                "paper respawn must send the full-debug entity event (23)"
            );
            let game_events: Vec<wp::GameEvent> = c.all::<wp::GameEvent>();
            assert!(
                game_events.iter().any(|g| g.event == 11),
                "paper respawn must send the IMMEDIATE_RESPAWN game event (11)"
            );
        } else {
            // Vanilla's respawn half: ONE more pack — `assignBaseValues` marks the whole
            // materialized set dirty and the next `sendDirtyEntityData` ships it — and
            // none of the Paper extras.
            assert!(
                attrs_after > attrs_before,
                "vanilla respawn ships the materialized set on the next dirty sync"
            );
            assert_eq!(
                held_after, held_before,
                "vanilla respawn must not send the held slot"
            );
            let events: Vec<wp::EntityEvent> = c.all::<wp::EntityEvent>();
            assert!(
                !events.iter().any(|e| e.entity_id == eid && e.event_id == 23),
                "the full-debug entity event is Paper-only"
            );
            let game_events: Vec<wp::GameEvent> = c.all::<wp::GameEvent>();
            assert!(
                !game_events.iter().any(|g| g.event == 11),
                "the IMMEDIATE_RESPAWN game event is Paper-only"
            );
        }
    }
}

/// `Block` #0 (`Block.isDestroyable()`): the permanent blocks are
/// refused by `Level.destroyBlock` on paper
/// (`unsupportedSettings.allowPermanentBlockBreakExploits` false) and the
/// player's refused break is reverted on the client; vanilla has no
/// protection list (`KnobBase::Vanilla` → the predicate is always true).
#[test]
fn bedrock_break_refused_on_paper_only() {
    for (profile, expect_broken) in [("vanilla", true), ("paper", false)] {
        let mut srv = boot(profile);
        let mut c = FakeClient::connect(&mut srv, "Miner");
        srv.tp("Miner", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 8);

        let pos = BlockPos::new(1, 200, 1);
        srv.cmd("setblock 1 200 1 minecraft:bedrock");
        assert_eq!(srv.block_name(pos), "minecraft:bedrock");
        let bedrock = srv.server.overworld().world.block_state(pos).block();
        assert_eq!(
            beichen_server::level::is_destroyable(&srv.server.core.knobs, bedrock),
            expect_broken,
            "{profile}: `Block.isDestroyable()` predicate"
        );

        // `Level.destroyBlock` (the break path's tail).
        let destroyed = srv.server.destroy_block(LevelId::OVERWORLD, pos, true, None);
        assert_eq!(
            destroyed, expect_broken,
            "{profile}: destroy_block must {} the bedrock",
            if expect_broken { "accept" } else { "refuse" }
        );
        if expect_broken {
            assert_eq!(srv.block_name(pos), "minecraft:air");
        } else {
            assert_eq!(srv.block_name(pos), "minecraft:bedrock");
        }

        // Player path: the refused break re-sends the block so the client's
        // predicted air reverts (`ServerPlayerGameMode.destroyAndAck`).
        //
        // Bedrock never accumulates destroy progress
        // (`getDestroyProgress` returns 0 for `destroySpeed == -1`,
        // `BlockBehaviour`), so the real client loop cannot break
        // it on the VANILLA profile either — that profile's destroy is the
        // direct `destroy_block` call asserted above, which is exactly what a
        // `/setblock air`-style removal does. The player path here only
        // checks the refusal (paper) and the corrective re-send.
        if !expect_broken {
            srv.cmd("setblock 1 200 1 minecraft:bedrock");
            c.dig(&mut srv, pos, 1);
        }
        // Client mirror: the refusal re-sends the block — wait for the client
        // to see bedrock again, tick-bounded (the corrective packet races the
        // socket ferry under load).
        if !expect_broken {
            c.until(&mut srv, "block state after dig", 3000, |c| {
                c.block_at(pos) == Some("minecraft:bedrock")
            });
        }
        if expect_broken {
            assert_eq!(
                srv.block_name(pos),
                "minecraft:air",
                "{profile}: vanilla destroys bedrock today"
            );
        } else {
            assert_eq!(
                srv.block_name(pos),
                "minecraft:bedrock",
                "{profile}: paper must protect bedrock"
            );
        }
    }
}

/// `Block` #5 (`playerDestroy(..., dropItems, dropExperience)`)
/// regression guard: threading the flags must not change today's numbers —
/// a player break still drops the item and still applies the 0.005 food
/// exhaustion (`FoodConstants.EXHAUSTION_MINE`).
#[test]
fn player_break_still_drops_and_exhausts() {
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        let mut c = FakeClient::connect(&mut srv, "Dig");
        srv.tp("Dig", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 8);
        srv.cmd("gamemode survival Dig");

        let pos = BlockPos::new(1, 200, 1);
        srv.cmd("setblock 1 200 1 minecraft:dirt");
        let exhaustion_before = srv.player("Dig").exhaustion;
        c.dig(&mut srv, pos, 1);
        c.sync(&mut srv, 5);

        assert_eq!(
            srv.block_name(pos),
            "minecraft:air",
            "{profile}: dirt must still break"
        );
        assert!(
            !srv.item_entities().is_empty(),
            "{profile}: the dirt drop must still spawn"
        );
        let exhaustion_after = srv.player("Dig").exhaustion;
        assert!(
            (exhaustion_after - (exhaustion_before + 0.005)).abs() < 1e-6,
            "{profile}: exhaustion {exhaustion_before} -> {exhaustion_after} must be +0.005"
        );
    }
}

/// `AbstractContainerMenu` #9 (CraftBukkit SPIGOT-4556 +
/// `!isAlive()` gate): the carried stack comes back to the inventory on close
/// instead of being dropped on the ground while the player is alive.
#[test]
fn carried_stack_returns_to_inventory_on_close() {
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        let mut c = FakeClient::connect(&mut srv, "Close");
        srv.cmd("setblock 1 201 0 minecraft:crafting_table");
        c.sync(&mut srv, 3);
        srv.tp("Close", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 3);
        c.place(&mut srv, BlockPos::new(1, 201, 0), 1);
        c.until(&mut srv, "crafting menu", 3000, |c| c.open_id != 0 && !c.open_items.is_empty());

        srv.give("Close", "stone", 64);
        c.sync(&mut srv, 6);
        let flat = c.wait_inv_slot(&mut srv, "stone");
        assert_eq!(srv.find_slot("Close", "stone"), Some(flat as usize));
        // Menu wire slot for a flat inventory slot: player slots start at 10
        // (`add_player_slots`, flat 9 → wire 10).
        c.click_open(&mut srv, flat + 1);
        // Cursor state is mirror-driven (SetCursorItem): wait for it.
        c.until(&mut srv, "pickup fills cursor", 3000, |c| c.carried.0.is_some());
        assert_eq!(
            srv.count_item("Close", "stone"),
            0,
            "{profile}: the stack is carried, not in the inventory"
        );
        let drops_before = srv.item_entities().len();

        c.close_menu(&mut srv);
        // The return is a server-side inventory update the client mirrors one
        // frame later: wait for it instead of a fixed tick window.
        c.until(&mut srv, "carried stack back in inventory", 400, |c| c.inv_count("stone") == 64);
        assert_eq!(
            srv.count_item("Close", "stone"),
            64,
            "{profile}: the carried stack must land back in the inventory"
        );
        assert_eq!(
            srv.item_entities().len(),
            drops_before,
            "{profile}: nothing may be dropped on the ground on a live close"
        );
        c.until(&mut srv, "cursor cleared on close", 3000, |c| c.carried.0.is_none());
    }
}

/// All ten blocks Paper's `Block.isDestroyable()` protects
/// (`Block` #0: barrier, bedrock, end portal / frame / gateway, the
/// three command blocks, structure block, jigsaw) carry
/// `explosion_resistance` 3,600,000 (`crates/data/assets/blocks.json`). One
/// gather step subtracts `(resistance + 0.3) * 0.3` from the ray's power,
/// which starts at `radius * (0.7..1.3)` — at most 5.2 for TNT — so the ray
/// dies on the first such cell and never reaches the
/// `shouldBlockExplode && block.isDestroyable()` test that 26.2 moved into the
/// gather predicate (`ServerExplosion` #9).
///
/// This test pins that reasoning for `DESTROY` blasts: the resistance alone
/// keeps every permanent block out of the blast list, in BOTH profiles. It
/// fails if a future data refresh lowers one of those resistances — which
/// would make the predicate load-bearing for `DESTROY` too — or if the port's
/// own destroy-time `is_destroyable` guard starts admitting them. The
/// predicate is still observable, through a `TRIGGER` blast whose calculator
/// bypasses resistance for untagged blocks: see
/// `paper_filters_indestructible_blocks_at_the_trigger_gather_site` below.
#[test]
fn permanent_blocks_stay_out_of_the_blast_list_by_resistance_alone() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use beichen_server::gameplay::{EventKind, EventMask, GameMode};
    use beichen_server::server::Server;

    struct Recorder {
        blocks: Arc<Mutex<Vec<BlockPos>>>,
        calls: Arc<AtomicUsize>,
    }
    impl GameMode for Recorder {
        fn listens(&self) -> EventMask {
            EventMask::of(&[EventKind::Explode])
        }
        fn on_explode(
            &mut self,
            _server: &mut Server,
            _center: Vec3,
            _source: Option<i32>,
            blocks: &mut Vec<BlockPos>,
        ) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.blocks.lock().unwrap() = blocks.clone();
            true
        }
    }

    // Paper's `Block.isDestroyable()` list (`Block` #0).
    const PERMANENT: &[&str] = &[
        "minecraft:barrier",
        "minecraft:bedrock",
        "minecraft:end_portal_frame",
        "minecraft:end_portal",
        "minecraft:end_gateway",
        "minecraft:command_block",
        "minecraft:repeating_command_block",
        "minecraft:chain_command_block",
        "minecraft:structure_block",
        "minecraft:jigsaw",
    ];
    // The data every one of them must still carry, or the gather predicate
    // becomes reachable and must be ported.
    let assets = mc_data::block::Block::from_name("minecraft:bedrock").expect("bedrock");
    assert!(assets.default_state().physics().explosion_resistance >= 3_600_000.0);

    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        // A bedrock floor at y=200 and a stone ceiling at y=203: the blast at
        // y=201.5 has both a permanent and an ordinary block in reach.
        srv.cmd("fill -6 200 -6 6 200 6 minecraft:bedrock");
        srv.cmd("fill -6 203 -6 6 203 6 minecraft:stone");
        let blocks = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        srv.server.set_game(Box::new(Recorder {
            blocks: blocks.clone(),
            calls: calls.clone(),
        }));
        entities::explode_at(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(0.5, 201.5, 0.5),
            4.0,
            "minecraft:explosion",
            BlockInteraction::DestroyWithDecay,
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{profile}: EntityExplodeEvent fires");
        let listed = blocks.lock().unwrap().clone();
        assert!(!listed.is_empty(), "{profile}: the blast list is not empty");
        for pos in &listed {
            let name = srv.server.overworld().world.block_state(*pos).block().name();
            for bad in PERMANENT {
                assert_ne!(
                    name, *bad,
                    "{profile}: {bad} entered the blast list at {pos:?} — its explosion_resistance                      no longer stops the ray, so Paper's isDestroyable() gather predicate is now                      load-bearing and must be ported"
                );
            }
        }
        // The ordinary ceiling is still blown, so this is a selective result
        // and not an empty list.
        assert!(
            listed.iter().any(|p| srv.server.overworld().world.block_state(*p).is_air()),
            "{profile}: the stone ceiling must still be in the list ({} cells)",
            listed.len()
        );
    }
}

/// Paper `ServerExplosion` #9 applies `Block.isDestroyable()`
/// (`Block` #0) inside the gather predicate, and a `TRIGGER` blast
/// is where that filter is observable on a real block list: a
/// `SimpleExplosionDamageCalculator` with an `immuneBlocks` set answers
/// `Optional.empty()` — no resistance at all — for every block outside the
/// set (`SimpleExplosionDamageCalculator`; the wind-charge set is
/// `#minecraft:blocks_wind_charge_explosions`, which holds only barrier and
/// bedrock), while `shouldBlockExplode` stays true. A wind charge
/// therefore gathers every block its rays cross, permanent ones included:
/// vanilla keeps an end portal frame in `toBlow`, Paper removes it before the
/// `EntityExplodeEvent` block list is built. The port's destroy-time guard in
/// `explosion_block_hit` cannot see the difference — a `TRIGGER` blast
/// destroys nothing — which is why only plugins ever observed this.
///
/// MOVING_PISTON is NOT on Paper's `isDestroyable` list: Paper's separate
/// headless-piston rule *adds* the source piston base to the same set
/// (`ServerExplosion` #9), so a moving piston stays gathered in
/// both profiles and this test pins that too (the port does not run that
/// Paper-only addition; it is a separate change from this filter).
#[test]
fn paper_filters_indestructible_blocks_at_the_trigger_gather_site() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use beichen_server::gameplay::{EventKind, EventMask, GameMode};
    use beichen_server::server::Server;

    struct Recorder {
        blocks: Arc<Mutex<Vec<BlockPos>>>,
        calls: Arc<AtomicUsize>,
    }
    impl GameMode for Recorder {
        fn listens(&self) -> EventMask {
            EventMask::of(&[EventKind::Explode])
        }
        fn on_explode(
            &mut self,
            _server: &mut Server,
            _center: Vec3,
            _source: Option<i32>,
            blocks: &mut Vec<BlockPos>,
        ) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.blocks.lock().unwrap() = blocks.clone();
            true
        }
    }

    // `1..2` on x, `201..202` on y, `0..1` on z: one cell from the burst
    // centre, so a near-horizontal ray reaches it on its first step. The
    // moving piston sits on the opposite side, same reach.
    let frame = BlockPos::new(1, 201, 0);
    let piston = BlockPos::new(-1, 201, 0);
    let stone = BlockPos::new(0, 200, 0);
    for profile in ["vanilla", "paper"] {
        let mut srv = boot(profile);
        srv.cmd("setblock 1 201 0 minecraft:end_portal_frame");
        assert_eq!(
            srv.block_name(frame),
            "minecraft:end_portal_frame",
            "{profile}: the permanent block must be in place"
        );
        srv.cmd("setblock -1 201 0 minecraft:moving_piston");
        assert_eq!(
            srv.block_name(piston),
            "minecraft:moving_piston",
            "{profile}: the moving piston must be in place"
        );
        assert_eq!(
            srv.block_name(stone),
            "minecraft:stone",
            "{profile}: the platform must be in place"
        );

        let blocks = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        srv.server.set_game(Box::new(Recorder {
            blocks: blocks.clone(),
            calls: calls.clone(),
        }));
        // `WindCharge.explode` (`WindCharge`): radius 1.2,
        // `ExplosionInteraction.TRIGGER`, the wind-charge calculator.
        entities::explode_at_owned_with(
            &mut srv.server,
            LevelId::OVERWORLD,
            Vec3::new(0.5, 201.5, 0.5),
            1.2,
            "minecraft:explosion",
            mc_rules::projectile::WIND_CHARGE_INTERACTION,
            None,
            None,
            false,
            mc_rules::explosion::WIND_CHARGE_CALCULATOR,
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{profile}: EntityExplodeEvent fires once"
        );
        let listed = blocks.lock().unwrap().clone();
        assert!(
            listed.contains(&stone),
            "{profile}: the untagged stone under the burst is gathered ({listed:?})"
        );
        assert_eq!(
            listed.contains(&frame),
            profile == "vanilla",
            "{profile}: Paper's isDestroyable gather predicate must drop the end portal frame \
             from the block list; vanilla has no such filter ({listed:?})"
        );
        assert!(
            listed.contains(&piston),
            "{profile}: MOVING_PISTON is not on Paper's isDestroyable list, so it must stay \
             gathered in both profiles ({listed:?})"
        );
        // The filter must not touch ordinary blocks, and a `TRIGGER` blast
        // never destroys anything.
        assert_eq!(
            srv.block_name(frame),
            "minecraft:end_portal_frame",
            "{profile}: the trigger blast must not destroy the frame"
        );
        assert_eq!(
            srv.block_name(piston),
            "minecraft:moving_piston",
            "{profile}: the trigger blast must not destroy the moving piston"
        );
    }
}

/// Purpur `EnderpearlItem` +
/// `gameplay-mechanics.item.ender-pearl.{cooldown,creative-cooldown}`
/// (`PurpurWorldConfig`, default `20`/`20`): Purpur arms a
/// *second* `addCooldown` after the item's own `minecraft:use_cooldown`
/// component (`ender_pearl.json` — 1.0 s = 20 ticks), and the later insert
/// wins. Production Meetups keeps `20`, i.e. the same 20 ticks vanilla's
/// component already gives, so this port's job is to let the profile change
/// that number, not to introduce a cooldown vanilla lacks.
///
/// The test therefore pins the knob, not the presence of a cooldown: the
/// Purpur base arms 20, vanilla's component arms 20, and a profile override of
/// 5 arms exactly 5.
#[test]
fn ender_pearl_cooldown_knob_overrides_the_component() {
    // (profile, profile-level knob override in ticks, expected armed value)
    // `survival` is the Purpur-base profile (`features::
    // survival_profile_is_the_purpur_base`); there is no `purpur.toml`.
    for (profile, override_ticks, expected) in [
        ("vanilla", None, 20i32),
        ("survival", None, 20i32),
        ("survival", Some(5u32), 5i32),
    ] {
        let mut srv = boot(profile);
        if let Some(t) = override_ticks {
            srv.server.core.knobs.purpur.ender_pearl_cooldown = t;
        }
        let mut c = FakeClient::connect(&mut srv, "Throw");
        srv.tp("Throw", 0.5, 201.0, 0.5);
        c.sync(&mut srv, 8);
        srv.give("Throw", "ender_pearl", 2);
        c.hold(&mut srv, "ender_pearl");
        let eid = srv.eid("Throw");
        let stack = {
            let p = srv.player_mut("Throw");
            p.y_rot = 0.0;
            p.x_rot = 0.0;
            p.inventory.slots[36 + p.inventory.selected as usize]
                .0
                .clone()
                .expect("pearl in hand")
        };
        assert!(
            projectiles::instant_throw(&mut srv.server, eid, 0, &stack),
            "{profile}/{override_ticks:?}: instant_throw consumed the pearl"
        );
        let armed = srv
            .player_mut("Throw")
            .item_cooldowns
            .get("minecraft:ender_pearl")
            .copied();
        assert_eq!(
            armed,
            Some(expected),
            "{profile}/{override_ticks:?}: armed cooldown (`ItemCooldowns.addCooldown`)"
        );
    }
}

/// The armed pearl cooldown really blocks the next throw: `items::use_item`
/// returns early on `ItemCooldowns.isOnCooldown` (`items.rs:218-225`), so the
/// second right-click must not spawn a second pearl, and the window must
/// reopen when `ItemCooldowns.tick` (`health.rs:4041-4046`) expires it.
#[test]
fn ender_pearl_cooldown_blocks_the_second_throw() {
    let mut srv = boot("survival");
    let mut c = FakeClient::connect(&mut srv, "Throw");
    srv.tp("Throw", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.give("Throw", "ender_pearl", 4);
    c.hold(&mut srv, "ender_pearl");
    let pearls = |srv: &TestServer| {
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind == EntityKind::EnderPearl)
            .count()
    };
    c.use_item(&mut srv, 0);
    assert_eq!(pearls(&srv), 1, "first throw spawns one pearl");
    c.use_item(&mut srv, 0);
    assert_eq!(
        pearls(&srv),
        1,
        "second throw inside the 20-tick window is refused"
    );
    // Age the cooldown past its window: `ItemCooldowns.tick` decrements once
    // per player tick (`health.rs:4041-4046`) and drops the entry at zero, so
    // `isOnCooldown` is false again — that is the gate `use_item` reads.
    srv.tick_n(21);
    assert!(
        !srv
            .player_mut("Throw")
            .item_cooldowns
            .contains_key("minecraft:ender_pearl"),
        "the 20-tick window lapsed after 21 ticks"
    );
}
