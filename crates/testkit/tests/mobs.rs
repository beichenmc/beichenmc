//! M0 mobs in-process: `/summon` visibility (AddEntity + health metadata),
//! sword damage/knockback/hurt animation, death drops + XP + removal, fire
//! damage and below-world removal.
//!
//! Vanilla anchors:
//! - `SummonCommand` (`SummonCommand`) + `LivingEntity`
//!   `defineSynchedData` health at metadata index 9
//!   (`LivingEntity`).
//! - `Player.attack` (`Player`) — full-cooldown diamond sword
//!   7.0 vs a zombie (attack_damage 7, zombie armor 2 → `CombatRules`).
//! - `LivingEntity.hurtServer` (`1176-1288`) + `die` (`1451-1482`) +
//!   `dropAllDeathLoot` (`1509-1529`) + `tickDeath` (`572-581`).
//! - `Entity.checkBelowWorld` (`Entity`) — y < minY - 64.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "MobA";

fn zombie_id() -> i32 {
    mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:zombie").expect("zombie")
}

/// Live mob of `type_name` (server-side), preferring one on the test platform.
///
/// The platform comes from the oracle world and carries mobs of its own; some
/// sit outside the simulation distance (one zombie lives at `(-41.5, 20.5)`,
/// three chunks out, so vanilla's gate rightly freezes it). A bare "first live
/// mob of this type" can therefore return that frozen leftover instead of the
/// entity the test just summoned — the damage tests then hit an entity that
/// cannot take damage and read 0. Tests summon at `(0.5, 201, 2.5)` or
/// `(0.5, 201, 0.5)`, so prefer a candidate inside the platform box and fall
/// back to the first live one.
fn live_mob(srv: &TestServer, type_name: &str) -> Option<i32> {
    let candidates = || {
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(move |e| !e.removed && e.kind.is_mob() && e.kind.type_name() == type_name)
    };
    candidates()
        .find(|e| {
            (-2.0..=3.0).contains(&e.pos.x)
                && (-2.0..=4.0).contains(&e.pos.z)
                && (200.0..=203.0).contains(&e.pos.y)
        })
        .or_else(|| candidates().next())
        .map(|e| e.eid)
}

fn mob_health(srv: &TestServer, eid: i32) -> Option<f32> {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.health),
        _ => None,
    })
}

fn mob_alive(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .entity_of(eid)
        .is_some_and(|e| !e.removed && matches!(e.data, EntData::Mob(_)))
}

/// Tick until the mob's hurt-immunity window is open again: `hurtServer`
/// ignores a same-or-smaller hit while `invulnerableTime > 10`
/// (`LivingEntity`), and nothing in this sample needs the
/// zombie mid-flash. Waits on the mob's own fields, so it holds whatever the
/// previous hit's tick alignment was; a timeout is a hard failure rather than
/// a silent skip.
fn wait_hurt_window(srv: &mut TestServer, eid: i32) {
    for _ in 0..40 {
        let open = srv.server.entity_of(eid).is_some_and(|e| match &e.data {
            EntData::Mob(m) => m.living.damage_cooldown_time <= 10,
            _ => false,
        });
        if open {
            return;
        }
        srv.tick();
    }
    let state = srv.server.entity_of(eid).map(|e| match &e.data {
        EntData::Mob(m) => (m.living.damage_cooldown_time, m.living.last_hurt),
        _ => (-1, 0.0),
    });
    panic!("mob never left its hurt-immunity window: {state:?}");
}

/// Summon a zombie on the test platform and return its eid.
///
/// `{NoAI:1b}` is the vanilla test practice for a stationary, unequipped
/// mob: the NBT arm of `SummonCommand.createEntity` skips `finalizeSpawn`
/// (`SummonCommand`), so the zombie cannot roll armor
/// (the bare 2.0 armor is pinned) and cannot walk out of the knockback/
/// attack geometry the moment AI is live.
///
/// Night: `Mob.aiStep`'s `burnUndead` (`Mob`) runs even for a
/// `NoAI` mob (vanilla — `NoAI` only skips `serverAiStep`), and the random
/// daylight ignition would inject 1.0 `on_fire` ticks whose
/// `invulnerableTime`/`lastHurt` window makes the next sword hit partial
/// (7.0 - 1.0 → 5.904 after armor, `LivingEntity.hurtServer`'s
/// partial-damage rule). Vanilla test worlds are covered; night is the
/// cheap equivalent here.
fn summon_zombie(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    srv.cmd("time set 18000");
    // The platform comes from the oracle world and already carries mobs of its
    // own (one zombie lives at `(-41.5, 20.5)`, three chunks out, so the
    // simulation gate rightly freezes it). `live_mob` returns the FIRST live
    // zombie, so it can hand back that frozen leftover instead of the one just
    // summoned — the damage tests then attack an entity outside the
    // simulation distance and see no health change. Identify the summon by
    // eid instead, which is what these fixtures mean by "the zombie".
    srv.summon("zombie", x, y, z, "{NoAI:1b}")
}

#[test]
fn summon_zombie_spawns_with_vanilla_health_metadata() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);

    let eid = summon_zombie(&mut srv, 0.5, 201.0, 3.5);
    assert_eq!(mob_health(&srv, eid), Some(20.0), "zombie max health");

    // Client-side: `add_entity` with the zombie type id + the health
    // metadata (index 9) at 20.0.
    c.until(&mut srv, "zombie add_entity", 3000, |c| {
        c.entities
            .get(&eid)
            .is_some_and(|e| e.entity_type == zombie_id())
    });
    c.until(&mut srv, "zombie health metadata", 3000, |c| {
        c.entities
            .get(&eid)
            .and_then(|e| e.health_meta)
            .is_some_and(|h| (h - 20.0).abs() < 0.001)
    });
}

/// `/summon <type> <pos> <nbt>` — `SummonCommand.createEntity`'s
/// `loadEntityRecursive` branch (`SummonCommand`): the compound
/// is applied and `finalize` is false, so no `finalizeSpawn` equipment roll
/// runs (the exact property the M0 damage tests rely on).
#[test]
fn summon_nbt_loads_the_compound_and_skips_finalize_spawn() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    let out = srv
        .cmd("summon minecraft:zombie 0.5 201 2.5 {NoAI:1b,Tags:[\"summon_nbt_probe\"]}");
    assert!(out.contains("Summoned"), "nbt summon failed: {out}");
    let eid = live_mob(&srv, "minecraft:zombie").expect("zombie missing after summon");
    let e = srv.server.entity_of(eid).expect("live zombie");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    assert!(mob.no_ai, "NoAI from the compound must land on the mob");
    assert!(
        e.tags.iter().any(|t| t == "summon_nbt_probe"),
        "Tags must load, got {:?}",
        e.tags
    );
    // Zombie.finalizeSpawn's `populateDefaultEquipmentSlots` /
    // `handleAttributes` draws must not have run.
    assert!(
        mob.living.equipment.iter().all(|s| s.is_empty()),
        "NBT summon must skip finalizeSpawn, got {:?}",
        mob.living.equipment
    );
}

/// Full-cooldown diamond-sword hits: 7.0 each against a zombie (armor 2
/// absorbs a bit? — vanilla `CombatRules.getDamageAfterAbsorb` with armor 2
/// leaves 7.0 at full strength because the attacker's weapon damage is the
/// sword's 7 and zombie armor 2 reduces it to `7 * (1 - 2/25)` = 6.44 →
/// the bot baseline in `tools/bots/results` records the exact oracle value).
#[test]
fn sword_hits_damage_knockback_and_animate() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 8);

    let eid = summon_zombie(&mut srv, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 4);

    // Full attack-strength cooldown (`attack_speed` 1.6 → 12.5 ticks).
    c.sync(&mut srv, 15);
    c.look_at(&mut srv, Vec3::new(0.5, 202.0, 2.5));
    let before = mob_health(&srv, eid).expect("health");
    c.attack(&mut srv, eid);

    let after = mob_health(&srv, eid).expect("health");
    let dealt = before - after;
    // Diamond sword attack_damage 7.0 through `CombatRules.getDamageAfterAbsorb`
    // with the zombie's ARMOR 2.0 (Zombie): toughness 2,
    // realArmor = clamp(2 - 7/2, 0.4, 20) = 0.4, fraction 0.016 →
    // 7 * (1 - 0.016) = 6.888.
    assert!(
        (dealt - 6.888).abs() < 0.01,
        "diamond sword full hit vs zombie armor 2 must deal 6.888, got {dealt}"
    );

    // Client mirror: the health metadata diff + the damage event (red flash
    // / hurt animation driver).
    c.until(&mut srv, "health metadata 13", 3000, |c| {
        c.entities
            .get(&eid)
            .and_then(|e| e.health_meta)
            .is_some_and(|h| (h - after).abs() < 0.001)
    });
    assert!(
        c.count_id(&srv, mc_protocol::packets::play_clientbound_world::DamageEvent::ID) >= 1,
        "damage_event must be broadcast to trackers on a landed hit"
    );

    // Knockback: the mob is pushed away from the attacker (source position
    // -x → +z here), so its velocity is nonzero after the hit.
    let vel = srv.server.entity_of(eid).map(|e| e.vel).expect("vel");
    assert!(
        vel.x.abs() > 0.01 || vel.z.abs() > 0.01,
        "post-hit knockback must move the mob, got {vel:?}"
    );
    assert!(vel.z > 0.0, "knockback pushes away from the attacker, got {vel:?}");
}

#[test]
fn killed_zombie_drops_loot_xp_and_is_removed_after_death_time() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 8);

    let eid = summon_zombie(&mut srv, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 4);

    // Three full-cooldown hits (7 each vs 20 health).
    //
    // Two clocks gate a repeat hit, and both must have expired or vanilla
    // silently drops it:
    //
    // 1. `LivingEntity.hurtServer`: `if (this.invulnerableTime > 10.0F &&
    //    !source.is(BYPASSES_COOLDOWN)) { if (damage <= this.lastHurt) return
    //    false; ... }` (`LivingEntity`). A landed hit sets
    //    `invulnerableTime = 20` and `lastHurt = damage`, and
    //    the field only decays one per `baseTick`. So the second
    //    hit needs >= 9 decaying ticks, not just a full attack cooldown: at
    //    `invulnerableTime` 17 with `lastHurt` already 7.0 the repeat is
    //    `damage <= lastHurt` and `hurtServer` returns false. That window is
    //    what this test used to lose to — a fixed `c.sync(15)` can be spent
    //    inside it whenever the previous hit's tick alignment is unlucky.
    // 2. `Player.getAttackStrengthScale` (`Player`): the sweep
    //    and crit arms ride the cooldown, which the test wants full.
    //
    // Waiting on the mob's own state — the port's clock, not a magic tick
    // count — makes the test independent of tick alignment.
    for _ in 0..3 {
        c.sync(&mut srv, 15);
        wait_hurt_window(&mut srv, eid);
        c.look_at(&mut srv, Vec3::new(0.5, 202.0, 2.5));
        c.attack(&mut srv, eid);
        if !mob_alive(&srv, eid) || mob_health(&srv, eid) == Some(0.0) {
            break;
        }
    }
    assert_eq!(mob_health(&srv, eid), Some(0.0), "zombie must be at 0 health");

    // Loot: the `minecraft:entities/zombie` table only ever yields rotten
    // flesh (1/3 of the time the `set_count` uniform 0-2 rolls 0, which
    // vanilla does not spawn either), iron ingot, carrot or potato.
    let drops = item_drop_names(&srv);
    assert!(
        drops.iter().all(|n| matches!(
            n.as_str(),
            "minecraft:rotten_flesh" | "minecraft:iron_ingot" | "minecraft:carrot" | "minecraft:potato"
        )),
        "zombie loot must come from its table, got {drops:?}"
    );

    // XP: `Zombie.getBaseExperienceReward` = 5 (no equipment bonus), paid
    // through `ExperienceOrb.awardWithDirection` (`ExperienceOrb`),
    // which SPLITS the lump by `getExperienceValue`: 5 becomes
    // 3 + 1 + 1, never one orb of 5. A merged orb keeps its `value` and carries
    // a `count` (`ExperienceOrb.merge`) that `playerTouch` spends
    // one per pickup, so an orb's whole worth is `value * count`.
    // The total is the invariant here; the split itself is pinned by
    // `xp_orbs::a_lump_of_xp_splits_into_bounded_orbs`.
    let orbs: Vec<(i32, i32)> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some((*value, *count)),
            _ => None,
        })
        .collect();
    let paid: i32 = orbs.iter().map(|(v, c)| v * c).sum();
    assert_eq!(
        paid, 5,
        "a killed zombie must award its 5 XP (as value*count over {orbs:?})"
    );
    assert!(
        orbs.iter().all(|(v, c)| *c == 1 || *v > 0),
        "a count only ever folds orbs of the same positive value, got {orbs:?}"
    );

    // `LivingEntity.tickDeath`: removal at deathTime >= 20 (the death
    // animation event 3 already fired). `deathTime` starts at 0 on the
    // killing blow, so exactly 20 ticks later the mob is gone.
    let start = {
        let e = srv.server.entity_of(eid).expect("corpse");
        match &e.data {
            EntData::Mob(m) => m.living.death_time,
            _ => panic!("not a mob"),
        }
    };
    let mut ticks = 0;
    while mob_alive(&srv, eid) && ticks < 40 {
        srv.tick();
        ticks += 1;
    }
    assert!(!mob_alive(&srv, eid), "mob must be removed after the death time");
    assert_eq!(
        start + ticks,
        20,
        "removal at exactly DEATH_DURATION 20 ticks after the killing blow"
    );
    assert!(
        c.count_id(&srv, mc_protocol::packets::play_clientbound_world::EntityEvent::ID) >= 1,
        "the death animation (EntityEvent 3/60) must reach trackers"
    );
}

/// Item-entity stack names currently on the ground.
fn item_drop_names(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(drop_eid, _)| srv.server.entity_of(*drop_eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

/// Sheep loot is deterministic (`minecraft:entities/sheep/white` → 1 white
/// wool), so it pins the entity loot-table wiring exactly.
#[test]
fn killed_sheep_drops_its_wool() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 8);

    // `{NoAI:1b}` keeps the sheep standing where it was summoned (and skips
    // the `finalizeSpawn` color roll) so both full-cooldown hits land.
    let out = srv.cmd("summon minecraft:sheep 0.5 201 2.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon sheep failed: {out}");
    let eid = live_mob(&srv, "minecraft:sheep").expect("sheep missing");
    assert_eq!(mob_health(&srv, eid), Some(8.0));

    // Sheep armor 0 → 7.0 per full hit; 8 health → the second hit kills.
    for _ in 0..2 {
        c.sync(&mut srv, 15);
        c.look_at(&mut srv, Vec3::new(0.5, 202.0, 2.5));
        c.attack(&mut srv, eid);
    }
    assert_eq!(mob_health(&srv, eid), Some(0.0), "sheep must die");
    let drops = item_drop_names(&srv);
    assert!(
        drops.iter().any(|n| n == "minecraft:white_wool"),
        "sheep must drop its wool, got {drops:?}"
    );
}

#[test]
fn zombie_on_fire_takes_fire_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let eid = summon_zombie(&mut srv, 0.5, 201.0, 0.5);

    // `Entity.baseTick` remaining-fire path: 1 damage every 20 ticks
    // (`Entity`); 160 % 20 == 0 → the first ticked tick hurts.
    {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        e.remaining_fire_ticks = 160;
    }
    srv.tick();
    // `minecraft:on_fire` is in `#minecraft:bypasses_armor`
    // (`data/minecraft/tags/damage_type/bypasses_armor.json`), so the raw
    // 1.0 lands whole: 20 - 1.0 = 19.0.
    let h = mob_health(&srv, eid).expect("health");
    assert!(
        (h - 19.0).abs() < 0.001,
        "on-fire 1.0 must bypass armor (tag), got {h}"
    );
}

#[test]
fn zombie_below_world_is_removed() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Feet below minY - 64 = -128.
    let eid = summon_zombie(&mut srv, 0.5, -128.5, 0.5);
    srv.tick_until("mob discarded below world", 4, |s| {
        s.entity_of(eid).is_none_or(|e| e.removed)
    });
    assert!(!mob_alive(&srv, eid), "mob below y=-128 must be discarded");
}

#[test]
fn summoned_farm_animals_have_vanilla_health() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    for (name, health) in [
        ("minecraft:cow", 10.0f32),
        ("minecraft:pig", 10.0),
        ("minecraft:sheep", 8.0),
        ("minecraft:creeper", 20.0),
        // Slime health is `size * size` for the size `finalizeSpawn` rolled
        // (1/2/4), so it is checked against the entity's own size below.
        ("minecraft:slime", -1.0),
    ] {
        let out = srv.cmd(&format!("summon {name} 0.5 201 0.5"));
        assert!(out.contains("Summoned"), "summon {name} failed: {out}");
        let eid = live_mob(&srv, name).unwrap_or_else(|| panic!("{name} missing"));
        if health < 0.0 {
            // `AbstractCubeMob.setSize` (`cubemob/AbstractCubeMob`,
            // hoisted from `Slime.setSize` in 26.2): `maxHealth = size * size`.
            let size = srv.server.entity_of(eid).and_then(|e| match &e.data {
                EntData::Mob(m) => match m.variant {
                    beichen_player::entity::living::MobVariant::Slime { size, .. } => Some(size),
                    _ => None,
                },
                _ => None,
            });
            let size = size.unwrap_or_else(|| panic!("{name} must carry a slime size"));
            assert!([1, 2, 4].contains(&size), "slime size {size} outside vanilla 1/2/4");
            assert_eq!(
                mob_health(&srv, eid),
                Some((size * size) as f32),
                "{name} max health must be size^2 for size {size}"
            );
            srv.cmd("kill @e[type=!player]");
            srv.tick_n(2);
            continue;
        }
        assert_eq!(mob_health(&srv, eid), Some(health), "{name} max health");
        srv.cmd("kill @e[type=!player]");
        srv.tick_n(2);
    }
}
