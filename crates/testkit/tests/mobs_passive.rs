//! Passive-mob behaviour (plan M2/M5): breeding, shearing and temptation.
//!
//! Vanilla anchors:
//! - `Animal.mobInteract`'s feed flow (`Animal`) → `setInLove`
//!   `BreedGoal` (`BreedGoal`) →
//!   `Animal.spawnChildFromBreeding`: the child spawns with
//!   `AgeableMob.setAge(-24000)` (baby metadata 16) and both parents age to
//!   6000.
//! - `Sheep.mobInteract`'s shears branch (`Sheep`) →
//!   `Sheep.shear`: the `minecraft:shearing/sheep` table drops
//!   1-3 wool of the sheep's colour, `Sheared` flips and `DATA_WOOL_ID`
//!   (metadata 18) is re-synced.
//! - `TemptGoal` (`TemptGoal`): a mob holding no panic follows the
//!   player holding `#minecraft:cow_food` while inside `TEMPT_RANGE` (10.0).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "PasT";

/// Boot, platform, survival player at (0.5, 201, 0.5).
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// `/summon` a mob and return its eid (diffing eids — same-type mobs alive at
/// once would defeat a scan).
fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`: a plain sheep rolls its colour (the sheared
    // wool's name) and the farm animals roll a sound variant.
    srv.summon_plain(kind, x, y, z)
}

/// Column `(eid, age)` of every live mob of `kind`.
fn ages(srv: &TestServer, kind: &str) -> Vec<(i32, i32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Mob(m) if m.type_name() == kind && !m.living.dead => Some((e.eid, m.age)),
            _ => None,
        })
        .collect()
}

/// Euclidean distance between two points.
fn dist(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Feet position of a live store entity.
fn mob_pos(srv: &TestServer, eid: i32) -> Vec3 {
    let e = srv.server.entity_of(eid).expect("mob");
    let (_, h) = match &e.data {
        EntData::Mob(m) => m.dims(),
        _ => (0.6, 1.8),
    };
    Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z)
}

fn in_love(srv: &TestServer, eid: i32) -> bool {
    srv.server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.in_love > 0))
}

fn sheared(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Sheep { sheared: true, .. }))
    })
}

/// Ground item stacks (item entities) currently in the overworld.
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

/// Feed two cows wheat and let `BreedGoal` run the full cycle: the pair finds
/// each other, follows, breeds and `spawnChildFromBreeding` spawns the baby.
#[test]
fn breeding_two_cows_with_wheat_produces_a_baby() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    let a = summon(&mut srv, "cow", 3.5, 201.0, 0.5);
    let b = summon(&mut srv, "cow", 5.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    assert_eq!(ages(&srv, "minecraft:cow").len(), 2, "two adults summoned");

    srv.give(N, "wheat", 2);
    c.hold(&mut srv, "wheat");
    c.sync(&mut srv, 2);

    // `Animal.mobInteract`: food on an adult in love-eligibility → InLove 600
    // + entity event 18 (`Animal`).
    c.interact_entity(&mut srv, a, 0);
    assert!(in_love(&srv, a), "cow A must be in love after eating wheat");
    c.interact_entity(&mut srv, b, 0);
    assert!(in_love(&srv, b), "cow B must be in love after eating wheat");

    // `BreedGoal` (priority 2, speed 1.0): love_time must reach 60 with the
    // pair inside 3 blocks, then `breed()` → `spawnChildFromBreeding`.
    srv.tick_until("a baby cow exists", 1200, |s| {
        s.overworld().entities.iter().any(|e| match &e.data {
            EntData::Mob(m) if m.type_name() == "minecraft:cow" => {
                !m.living.dead && m.age < 0
            }
            _ => false,
        })
    });

    let cows = ages(&srv, "minecraft:cow");
    assert_eq!(cows.len(), 3, "parents + child, got {cows:?}");
    let baby = cows.iter().find(|(_, age)| *age < 0).expect("baby age < 0");
    assert_eq!(baby.1, -24000, "`AgeableMob.setAge(getBabyStartAge())`");
}

/// `Sheep.mobInteract` + `Sheep.shear`: shears drop the wool loot and flip
/// the `Sheared` flag.
#[test]
fn shears_shear_a_sheep_for_wool() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    let sheep = summon(&mut srv, "sheep", 2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    assert!(!sheared(&srv, sheep), "a fresh sheep is not sheared");

    srv.give(N, "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, sheep, 0);

    assert!(sheared(&srv, sheep), "the shears branch must set Sheared");
    let drops = item_drop_names(&srv);
    let wool = drops.iter().find(|n| n.ends_with("_wool"));
    assert!(wool.is_some(), "shearing must drop wool, got {drops:?}");
    // `minecraft:shearing/sheep`: uniform 1-3 of the sheep's colour.
    let count = drops.iter().filter(|n| n.ends_with("_wool")).count();
    assert!((1..=3).contains(&count), "1-3 wool drops, got {count}");
}

/// `TemptGoal`: a cow follows the player while wheat is held.
#[test]
fn tempt_goal_follows_held_wheat() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    srv.give(N, "wheat", 1);
    c.hold(&mut srv, "wheat");
    // Spawn the cow last and measure at once: a cow wanders while ticks pass,
    // and the hold's round trips take a varying number of them under load.
    let cow = summon(&mut srv, "cow", 6.5, 201.0, 0.5);

    let player = Vec3::new(0.5, 201.0, 0.5);
    let start = dist(mob_pos(&srv, cow), player);
    assert!(start > 5.0, "the cow starts out of melee range, got {start}");

    // `TemptGoal(1.25)`: the cow walks to the `stopDistance` (2.5) around the
    // tempting player. 100 ticks at 0.2 * 1.25 m/tick is ample for ~6 blocks.
    srv.tick_until("cow closes on the tempting player", 300, |s| {
        let Some(e) = s.entity_of(cow) else { return false };
        let (_, h) = match &e.data {
            EntData::Mob(m) => m.dims(),
            _ => (0.6, 1.8),
        };
        let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
        dist(feet, player) < start - 2.0
    });

    let moved = dist(mob_pos(&srv, cow), player);
    assert!(
        moved < start - 2.0,
        "cow must follow the wheat, went {start} → {moved}"
    );
}

/// `EntityType` loads
/// every registered modeled family through its constructor, not as opaque NBT.
/// Exercise `/summon`'s NBT path plus the shared persistence save/load path.
#[test]
fn every_ported_mob_summon_save_load_stays_live() {
    use beichen_player::entity::living::MobData;
    use beichen_player::entity::nbt::{EntityLoad, entity_from_nbt, entity_to_nbt};

    let mut srv = TestServer::new().expect("boot");
    let mut ported = 0;
    for id in 0..mc_data::entity::EntityType::count() {
        let name = mc_data::entity::EntityType(id as u16).name();
        let Some(defaults) = MobData::new(name) else { continue };
        ported += 1;
        // NoAI selects SummonCommand's loadEntityRecursive path and prevents
        // movement/combat from affecting the persistence assertions.
        let out = srv.cmd(&format!("summon {name} 0.5 201 0.5 {{NoAI:1b}}"));
        assert!(out.contains("Summoned"), "NBT summon {name} failed: {out}");
        let e = srv.server.overworld().entities.iter()
            .find(|e| e.kind.type_name() == name && !e.removed)
            .unwrap_or_else(|| panic!("{name} missing after summon"));
        let EntData::Mob(mob) = &e.data else { panic!("{name} is not a live mob") };
        assert_eq!(mob.type_id(), id as u16, "{name} type id");
        assert_eq!(mob.dims(), defaults.dims(), "{name} summon dimensions");
        let saved = entity_to_nbt(e);
        let EntityLoad::Live(loaded) = entity_from_nbt(&saved) else {
            panic!("{name} saved NBT reloaded as opaque/discarded");
        };
        let EntData::Mob(restored) = &loaded.data else {
            panic!("{name} reloaded with the wrong data kind");
        };
        assert_eq!(restored.type_name(), name);
        assert_eq!(restored.living.health, mob.living.health, "{name} health");
        assert_eq!(restored.dims(), mob.dims(), "{name} reloaded dimensions");
        assert!(restored.no_ai, "{name} NoAI survived persistence");
        assert_eq!(restored.age, mob.age, "{name} age");
        assert_eq!(loaded.pos, e.pos, "{name} persistence position");

        // Adding passive families must not accidentally make the existing
        // hostile classes AgeableMobs (Spider, Enderman,
        // Witch, cubemob/Slime — Slime is an
        // AbstractCubeMob→AgeableMob subclass since the 26.2 hoist but its
        // `canBeABaby()=false` keeps it non-ageable in behaviour —,
        // Phantom).
        let should_age = matches!(name,
            "minecraft:sheep" | "minecraft:cow" | "minecraft:mooshroom"
            | "minecraft:pig" | "minecraft:chicken" | "minecraft:rabbit"
            | "minecraft:wolf" | "minecraft:cat" | "minecraft:ocelot"
            | "minecraft:fox" | "minecraft:parrot" | "minecraft:goat"
            | "minecraft:frog" | "minecraft:axolotl" | "minecraft:armadillo"
            | "minecraft:turtle" | "minecraft:polar_bear" | "minecraft:panda"
            | "minecraft:squid" | "minecraft:glow_squid" | "minecraft:dolphin"
            // Nether Animals (Hoglin, Strider, HappyGhast);
            // Blaze/Ghast/AbstractPiglin/Zoglin are not AgeableMobs.
            | "minecraft:hoglin" | "minecraft:strider" | "minecraft:happy_ghast"
            // AbstractVillager extends AgeableMob (`AbstractVillager`).
            | "minecraft:villager" | "minecraft:wandering_trader"
            // The equine family (AbstractHorse extends Animal,
            // AbstractHorse) + the camel (Camel).
            | "minecraft:horse" | "minecraft:donkey" | "minecraft:mule"
            | "minecraft:skeleton_horse" | "minecraft:zombie_horse"
            | "minecraft:llama" | "minecraft:trader_llama" | "minecraft:camel"
            // Bee/Sniffer are Animals (`Bee`, `Sniffer`);
            // the nautilus family extends TamableAnimal → Animal
            // (`AbstractNautilus`); CamelHusk extends Camel.
            | "minecraft:bee" | "minecraft:sniffer"
            | "minecraft:nautilus" | "minecraft:zombie_nautilus"
            | "minecraft:camel_husk"
            // The sulfur cube IS a behavioural AgeableMob, unlike its slime
            // cousins: `SulfurCube extends AbstractCubeMob extends AgeableMob`
            // (`cubemob/SulfurCube`, `cubemob/AbstractCubeMob`)
            // and it keeps `canBeABaby()`'s default `true`
            // (`AgeableMob`) — `SulfurCube.setSize` flips the
            // baby at size 1 (`SulfurCube`) and split children
            // are `setBaby(true)`.
            | "minecraft:sulfur_cube"
        );
        assert_eq!(restored.is_ageable(), should_age, "{name} ageable hierarchy");
    }
    assert_eq!(
        ported, 89,
        "modeled mob types (53 + 9 illager family + 2 villagers + 8 equines + 16 wave-D + sulfur_cube)"
    );
}
