//! Adversarial mount/vehicle edge cases from the UHC review, part 1: the
//! equipment→attribute diff for store mobs and fall damage reaching a rider.
//!
//! Vanilla anchors:
//! - `LivingEntity.detectEquipmentUpdates` → `collectEquipmentChanges`
//!   (`LivingEntity`): every `LivingEntity`, not just players,
//!   applies its equipment's `ItemAttributeModifiers` as transient modifiers,
//!   and `stopLocationBasedEffects` drops the previous stack's.
//! - `Item.Properties.horseArmor` (`Item`) builds horse armour
//!   with `material.createAttributes(ArmorType.BODY)` — `minecraft:armor`
//!   `+<body defense>` under `id "minecraft:armor.body"`, `slot "body"`
//!   (`ArmorMaterial`; iron = 5, `ArmorMaterials`).
//! - `Entity.propagateFallToPassengers` (`Entity`);
//!   `AbstractHorse.causeFallDamage` (`AbstractHorse`) plays
//!   `HORSE_LAND`/`HORSE_LAND_BABY` past one block then forwards the fall;
//!   `Llama.causeFallDamage` (`Llama`) damages only at
//!   `fallDistance >= 6.0` and plays no landing sound.

use beichen_player::entity::living::SLOT_BODY;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer, IO_WAIT_TICKS};
use mc_protocol::item::ItemStack;

const N: &str = "MountEq";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // Night, so the zombie fixture cannot burn: a zombie is
    // `#burn_in_daylight` (`Mob`) and these tests tick
    // their mob enough (including the entity-ticking wait) that daytime sun
    // could kill it mid-test. The clock is part of the fixture, not the
    // behaviour under test.
    srv.server.overworld_mut().world.level_dat.time_of_day = 18_000;
    (srv, c)
}

/// The live eid of the single `kind` entity carrying `tag`.
///
/// Resolved by TAG, not by the summon-time eid: the platform chunks' entity
/// reads land asynchronously and RE-ADD their entities under fresh entity
/// ids, so an eid captured right after `/summon` can be gone a tick later
/// while the mob itself is still alive under a new id. That was this file's
/// flake. `harness::setup_platform` waits for the boot reads; this covers the
/// summon's own chunk write.
fn find_tagged(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} tagged {tag} missing"))
}

fn find(srv: &TestServer, kind: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing"))
}

/// Tick until `eid`'s chunk is entity-ticking, so the mob's `LivingEntity.tick`
/// (and with it `detectEquipmentUpdates`) actually runs.
///
/// `ServerLevel.tick` skips an entity whose chunk is outside the entity-ticking
/// range (`ServerLevel`, `ChunkLevel.isEntityTicking`), and a
/// freshly summoned mob's chunk only reaches that state once the chunk io pool
/// has promoted it. `tick_n` runs ticks back to back with no wall time at all,
/// so under parallel load the promotion sometimes had not happened yet and the
/// equipment diff never ran — the source of this test's 2-of-4 flake. Waiting
/// on the gate is the fix; the assertion below is unchanged.
/// Tick until the chunk holding the `kind` entity tagged `tag` is
/// entity-ticking, and return the eid it currently has.
fn wait_for_tagged_ticking(srv: &mut TestServer, kind: &str, tag: &str) -> i32 {
    srv.tick_until("the mob's chunk is entity-ticking", IO_WAIT_TICKS, |s| {
        s.overworld()
            .entities
            .iter()
            .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
            .map(|e| {
                let cp = mc_data::math::ChunkPos::new(
                    e.pos.x.floor() as i32 >> 4,
                    e.pos.z.floor() as i32 >> 4,
                );
                s.level(e.level).world.is_entity_ticking(cp)
            })
            .unwrap_or(false)
    });
    find_tagged(srv, kind, tag)
}

fn wait_entity_ticking(srv: &mut TestServer, eid: i32) {
    let cp = {
        let e = srv.server.entity_of(eid).expect("mob");
        mc_data::math::ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4)
    };
    srv.tick_until("the mob's chunk is entity-ticking", IO_WAIT_TICKS, |s| {
        let lvl = s.entity_of(eid).expect("mob").level;
        s.level(lvl).world.is_entity_ticking(cp)
    });
}

/// The mob's live `armor` attribute (`getAttributeValue(Attributes.ARMOR)`).
fn mob_armor(srv: &TestServer, eid: i32) -> f64 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.attributes.value_now("armor"),
        _ => panic!("not a mob"),
    }
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

fn item(name: &str) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(name).expect(name),
        count: 1,
        patch: Default::default(),
    }
}

/// Put `name` in the BODY slot, or clear it with an empty name.
fn put_body(srv: &mut TestServer, eid: i32, name: &str) {
    let stack = if name.is_empty() {
        ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() }
    } else {
        item(name)
    };
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("mob").data {
        m.living.equipment[SLOT_BODY] = stack;
    }
}

/// `collectEquipmentChanges` for a store mob: putting iron horse armour on a
/// horse raises its `armor` attribute to the item's `minecraft:armor.body` +5
/// (`ArmorMaterials.IRON` body defense), and taking it off drops it back.
///
/// Before the fix the mob attribute map was built once at spawn and never
/// revisited, so the horse read `armor` 0 with the armour on.
#[test]
fn horse_armor_reaches_the_mob_attribute() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:horse 0.5 201.0 3.5 {NoAI:1b,Tame:1b}");
    assert!(out.contains("Summoned"), "summon horse: {out}");
    let horse = find(&srv, "minecraft:horse");
    wait_entity_ticking(&mut srv, horse);
    srv.tick_n(2);
    assert_eq!(mob_armor(&srv, horse), 0.0, "a bare horse has no armour attribute");

    put_body(&mut srv, horse, "minecraft:iron_horse_armor");
    srv.tick_n(3);
    assert_eq!(
        mob_armor(&srv, horse),
        5.0,
        "iron horse armour's body defense (+5, ArmorMaterials.IRON) reaches the mob"
    );

    // `stopLocationBasedEffects`: removing the stack removes the
    // modifier, not just stops adding it.
    put_body(&mut srv, horse, "");
    srv.tick_n(3);
    assert_eq!(mob_armor(&srv, horse), 0.0, "unequipping drops the modifier again");

    // Swapping to a different material replaces the `minecraft:armor.body`
    // entry instead of stacking a second one.
    put_body(&mut srv, horse, "minecraft:diamond_horse_armor");
    srv.tick_n(3);
    assert_eq!(
        mob_armor(&srv, horse),
        11.0,
        "diamond horse armour is +11 (ArmorMaterials.DIAMOND body), never 5 + 11"
    );
}

/// The same diff on a humanoid mob: an iron chestplate on a zombie raises its
/// `armor` from the zombie's own 2.0 base by the chestplate's 6
/// (`ArmorMaterials.IRON` chest defense, `ArmorType.CHESTPLATE`).
#[test]
fn zombie_chestplate_reaches_the_mob_attribute() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:zombie 0.5 201.0 3.5 {NoAI:1b,Tags:[\"eq\"]}");
    assert!(out.contains("Summoned"), "summon zombie: {out}");
    // Wait on the ticking gate first, then resolve the eid by tag: the chunk's
    // entity write lands under a NEW eid, so a summon-time id can be stale.
    wait_for_tagged_ticking(&mut srv, "minecraft:zombie", "eq");
    let zombie = find_tagged(&srv, "minecraft:zombie", "eq");
    srv.tick_n(2);
    assert_eq!(mob_armor(&srv, zombie), 2.0, "Zombie.createAttributes ARMOR 2.0");

    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(zombie).expect("zombie").data {
        m.living.equipment[beichen_player::entity::living::SLOT_CHEST] =
            item("minecraft:iron_chestplate");
    }
    srv.tick_n(3);
    assert_eq!(
        mob_armor(&srv, zombie),
        8.0,
        "2.0 base + 6 chestplate = 8 armour"
    );
}

/// The armour attribute is what `hurt_mob` feeds the damage pipeline, so an
/// armoured mob takes less from the same hit. 10 damage on a bare zombie
/// (armor 2) lands harder than on one in an iron chestplate + leggings + boots
/// + helmet (full iron, armor 2 + 15 = 17).
#[test]
fn armoured_zombie_takes_less_damage() {
    let (mut srv, _c) = boot();
    for (x, tag) in [(0.5, "bare"), (5.5, "iron")] {
        let out = srv.cmd(&format!(
            "summon minecraft:zombie {x} 201.0 0.5 {{NoAI:1b,Tags:[\"{tag}\"]}}"
        ));
        assert!(out.contains("Summoned"), "summon {tag}: {out}");
    }
    // Resolve by tag, after the ticking gate: positional `eids_of` indexing
    // picked whichever zombies happened to sort first, including one whose
    // eid the chunk's entity read had already replaced.
    wait_for_tagged_ticking(&mut srv, "minecraft:zombie", "bare");
    wait_for_tagged_ticking(&mut srv, "minecraft:zombie", "iron");
    let bare = find_tagged(&srv, "minecraft:zombie", "bare");
    let iron = find_tagged(&srv, "minecraft:zombie", "iron");
    {
        let e = srv.server.entity_of_mut(iron).expect("iron zombie");
        let EntData::Mob(m) = &mut e.data else { panic!("mob") };
        m.living.equipment[beichen_player::entity::living::SLOT_HEAD] = item("minecraft:iron_helmet");
        m.living.equipment[beichen_player::entity::living::SLOT_CHEST] =
            item("minecraft:iron_chestplate");
        m.living.equipment[beichen_player::entity::living::SLOT_LEGS] =
            item("minecraft:iron_leggings");
        m.living.equipment[beichen_player::entity::living::SLOT_FEET] = item("minecraft:iron_boots");
    }
    srv.tick_n(3);
    assert_eq!(mob_armor(&srv, iron), 17.0, "full iron = 15 + the zombie's 2");

    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    let h0b = mob_health(&srv, bare);
    let h0i = mob_health(&srv, iron);
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, bare, &src, 10.0, None);
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, iron, &src, 10.0, None);
    let dmg_bare = h0b - mob_health(&srv, bare);
    let dmg_iron = h0i - mob_health(&srv, iron);
    assert!(
        dmg_iron < dmg_bare,
        "armour must reduce the hit: bare {dmg_bare}, iron {dmg_iron}"
    );
}

/// `AbstractHorse.causeFallDamage` + `Entity.propagateFallToPassengers`
/// : a horse carrying a passenger off a 10-block drop lands the
/// same fall on that passenger.
///
/// A MOB passenger is used deliberately: a mob-ridden horse still runs the
/// server-side `travel` (only a PLAYER-ridden horse goes client-authoritative,
/// `LivingEntity.travelRidden`), so the drop is real physics and
/// the assertion covers the production fall path rather than a synthetic call.
#[test]
fn a_passenger_takes_the_mount_fall() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:horse 0.5 201.0 3.5 {Tame:1b}");
    assert!(out.contains("Summoned"), "summon horse: {out}");
    let horse = find(&srv, "minecraft:horse");
    let out = srv.cmd("summon minecraft:cow 0.5 201.0 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon cow: {out}");
    let cow = find(&srv, "minecraft:cow");
    srv.tick_n(2);
    // `ride <target> mount <vehicle>` — the same `Entity.startRiding` the
    // boat/pig tests use.
    let out = srv.cmd("ride @e[type=cow,limit=1] mount @e[type=horse,limit=1]");
    assert!(!out.contains("failed"), "ride: {out}");
    let mounted = srv
        .server
        .entity_of(horse)
        .expect("horse")
        .passengers
        .contains(&cow);
    assert!(mounted, "the cow rides the horse: {out}");

    let cow_hp0 = mob_health(&srv, cow);
    let horse_hp0 = mob_health(&srv, horse);
    // Drop the pair. `e.pos` is the box CENTER, so 211 puts the feet at ~210.
    {
        let e = srv.server.entity_of_mut(horse).expect("horse");
        e.pos = mc_data::math::Vec3::new(0.5, 211.0, 3.5);
        e.on_ground = false;
        e.vel = mc_data::math::Vec3::default();
    }
    srv.tick_n(80);

    let cow_hp1 = mob_health(&srv, cow);
    assert!(
        cow_hp1 < cow_hp0,
        "the passenger takes the mount's fall (Entity.propagateFallToPassengers): \
         {cow_hp0} -> {cow_hp1}; horse {horse_hp0} -> {}",
        mob_health(&srv, horse)
    );
    assert!(
        mob_health(&srv, horse) > 0.0,
        "the horse survives a 10-block fall (SAFE_FALL_DISTANCE 6, multiplier 0.5)"
    );
}

/// `Llama.causeFallDamage` (`Llama`): under 6 blocks the llama and
/// its passenger take nothing.
#[test]
fn llama_fall_damage_needs_six_blocks() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:llama 0.5 201.0 3.5 {Tame:1b}");
    assert!(out.contains("Summoned"), "summon llama: {out}");
    let llama = find(&srv, "minecraft:llama");
    let out = srv.cmd("summon minecraft:cow 0.5 201.0 3.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon cow: {out}");
    let cow = find(&srv, "minecraft:cow");
    srv.tick_n(2);
    let out = srv.cmd("ride @e[type=cow,limit=1] mount @e[type=llama,limit=1]");
    assert!(!out.contains("failed"), "ride: {out}");
    let llama_hp0 = mob_health(&srv, llama);
    let cow_hp0 = mob_health(&srv, cow);

    // Feet at ~205.2 from a centre of 206: a 4-block drop, under the 6.0 gate.
    {
        let e = srv.server.entity_of_mut(llama).expect("llama");
        e.pos = mc_data::math::Vec3::new(0.5, 206.0, 3.5);
        e.on_ground = false;
        e.vel = mc_data::math::Vec3::default();
    }
    srv.tick_n(60);
    assert_eq!(
        mob_health(&srv, llama),
        llama_hp0,
        "a sub-6-block llama fall hurts nobody (Llama)"
    );
    assert_eq!(
        mob_health(&srv, cow),
        cow_hp0,
        "the passenger is spared below the 6.0 gate too"
    );
}

/// `AbstractHorse.causeFallDamage` plays `HORSE_LAND` past one block even when
/// the damage floors to zero ( runs before the damage roll). No `NoAI`
/// here: that flag skips `travel` entirely, so the horse would never fall.
#[test]
fn horse_plays_the_landing_sound() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // Right above the player (and inside `broadcast_sound`'s 6-block radius)
    // so the landing sound reaches this client.
    let out = srv.cmd("summon minecraft:horse 0.5 205.0 3.0 {}");
    assert!(out.contains("Summoned"), "summon horse: {out}");
    let horse = find(&srv, "minecraft:horse");
    c.sync(&mut srv, 4);
    c.clear_journal();
    // `c.sync` (not `srv.tick_n`) — the sound packet only reaches the journal
    // when the client is pumped.
    c.sync(&mut srv, 60);
    assert_eq!(
        mob_health(&srv, horse),
        53.0,
        "a 4-block horse fall is inside SAFE_FALL_DISTANCE 6.0 and free"
    );
    let land = mc_protocol::item::SoundEvent::named("minecraft:entity.horse.land");
    let sounds: Vec<mc_protocol::item::SoundEvent> = c
        .all::<mc_protocol::packets::play_clientbound_world::Sound>()
        .into_iter()
        .map(|s| s.sound)
        .collect();
    assert!(
        sounds.contains(&land),
        "HORSE_LAND plays on a >1.0 fall, got {sounds:?}"
    );
}
