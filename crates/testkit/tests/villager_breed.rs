//! Villager breeding (`VillagerMakeLove`,
//! `Villager.canBreed` `Villager`): food willingness + a free
//! bed (`takeVacantBed`) + the baby spawn.

use std::sync::{Arc, Mutex};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer;
use mc_data::item::Item;
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

const N: &str = "Vill";

#[derive(Debug)]
struct VillagerRow {
    _eid: i32,
    age: i32,
    food: i32,
    home: Option<(i32, i32, i32)>,
    kind: String,
    profession: String,
    finalized: bool,
    left_handed: bool,
}

fn villagers(srv: &TestServer) -> Vec<VillagerRow> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| {
            if e.removed {
                return None;
            }
            let EntData::Mob(mob) = &e.data else { return None };
            if mob.type_name() != "minecraft:villager" {
                return None;
            }
            let MobVariant::Villager { food_level, home, kind, profession, finalized, .. } = &mob.variant
            else {
                return None;
            };
            Some(VillagerRow {
                _eid: e.eid,
                age: mob.age,
                food: *food_level as i32,
                home: *home,
                kind: kind.clone(),
                profession: profession.clone(),
                finalized: *finalized,
                left_handed: mob.left_handed,
            })
        })
        .collect()
}

fn bed(srv: &mut TestServer, x: i32) {
    srv.cmd(&format!("setblock {x} 201 0 minecraft:red_bed[part=head,facing=south]"));
    srv.cmd(&format!("setblock {x} 201 -1 minecraft:red_bed[part=foot,facing=south]"));
}

/// Every `CreatureSpawn` the server fires, as `(type, SpawnReason, position)`.
///
/// `EntityType.create` runs the hook for every creature birth
/// (`gameplay::mobs::create_mob`), and `SpawnReason` is the reason the create
/// seam was handed: `"breeding"` for a `getBreedOffspring` child
/// (`Animal`, `VillagerMakeLove`), `"natural"` for anything
/// created through `summon_mob_raw` (`/summon`, a `spawn_mob_at` call).
type SpawnLog = Arc<Mutex<Vec<(String, String, Vec3)>>>;

struct SpawnRecorder(SpawnLog);

impl GameMode for SpawnRecorder {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY.with(EventKind::CreatureSpawn)
    }

    fn on_creature_spawn(
        &mut self,
        _server: &mut Server,
        _level: beichen_server::level::LevelId,
        mob: &str,
        pos: Vec3,
        reason: &str,
    ) -> bool {
        self.0
            .lock()
            .expect("spawn log")
            .push((mob.to_string(), reason.to_string(), pos));
        true
    }
}

/// The `minecraft:villager` reasons recorded within 4 blocks of `near` (the breed
/// column) — a world-gen village spawning somewhere loaded must not count.
fn recorded_villagers(log: &SpawnLog, near: Vec3) -> Vec<String> {
    log.lock()
        .expect("spawn log")
        .iter()
        .filter(|(mob, _, pos)| mob == "minecraft:villager" && block_distance(*pos, near) < 4.0)
        .map(|(_, reason, _)| reason.clone())
        .collect()
}

fn block_distance(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Stamp every biome cell of the section that holds `y = 201` in chunk (0, 0)
/// with `biome` — the spawn column this test breeds in (`villager_type.rs`
/// uses the same helper).
fn set_biome(srv: &mut TestServer, biome: &str) {
    let id = mc_data::synced::biome_id(biome).expect("biome registry id");
    let lc = srv
        .server
        .overworld_mut()
        .world
        .chunks
        .get_mut(&mc_data::math::ChunkPos::new(0, 0))
        .expect("spawn chunk loaded");
    let idx = lc.chunk.section_index(201).expect("section holding y 201");
    let section = lc.chunk.section_mut(idx).expect("section present");
    for qx in 0..4 {
        for qy in 0..4 {
            for qz in 0..4 {
                section.biomes.set(qx, qy, qz, id);
            }
        }
    }
}

#[test]
fn villagers_with_food_and_a_free_bed_breed() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The idle window (`villager_schedule.json`: idle 11000..12000) — the
    // breeding gate is the IDLE activity.
    srv.cmd("time set 11000");
    // Three beds: the two parents claim one each, the third stays vacant for
    // the child (`VillagerMakeLove.takeVacantBed`).
    for x in [4, 6, 8] {
        bed(&mut srv, x);
    }
    // Two adults with a full food store (`FoodLevel` 12 = `canBreed`).
    for x in [4, 6] {
        let out = srv.cmd(&format!(
            "summon minecraft:villager {x} 201 3 {{FoodLevel:12,VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
        ));
        assert!(out.contains("Summoned"), "summon failed: {out}");
    }
    srv.tick_n(40);
    let start = villagers(&srv);
    assert_eq!(start.len(), 2, "two adults");
    assert!(start.iter().all(|v| v.age == 0 && v.food == 12), "adults with food");
    assert!(
        start.iter().all(|v| v.home.is_some()),
        "both parents claim a bed ({:?})",
        start.iter().map(|v| v.home).collect::<Vec<_>>()
    );

    // `VillagerMakeLove`: the love window is `275 + r(50)` ticks, then the
    // birth (a vacant bed is required).
    srv.tick_n(600);
    let now = villagers(&srv);
    let babies: Vec<&VillagerRow> = now.iter().filter(|v| v.age < 0).collect();
    assert_eq!(babies.len(), 1, "exactly one baby villager ({now:?})");
    assert!(
        (-24000..0).contains(&babies[0].age),
        "the child spawns at age -24000 and ages up from there ({} ticks old)",
        -babies[0].age
    );
    assert!(
        babies[0].home.is_some(),
        "the child takes the vacant bed (`giveBedToChild`)"
    );
    // `eatAndDigestFood` (`Villager`): both parents pay 12 food.
    let parents: Vec<&VillagerRow> = now.iter().filter(|v| v.age > 0).collect();
    assert!(
        parents.iter().all(|v| v.food == 0),
        "both parents digested their food ({:?})",
        parents.iter().map(|v| v.food).collect::<Vec<_>>()
    );
    assert!(
        parents.iter().all(|v| v.age > 0 && v.age <= 6000),
        "the parents enter the breed cooldown (`setAge(6000)` then aging) ({:?})",
        parents.iter().map(|v| v.age).collect::<Vec<_>>()
    );
}

/// Bread in the villager's inventory (`countItem(BREAD)`).
fn bread(srv: &TestServer, eid: i32) -> i32 {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { inventory, .. } = &m.variant else { panic!("not a villager") };
    inventory.count_item(Item::from_name("minecraft:bread").expect("bread"))
}

#[test]
fn food_in_the_inventory_feeds_the_breeding() {
    // `Villager.canBreed` sums `foodLevel + countFoodPointsInInventory()`
    // (`Villager`): three bread are 12 food points, so
    // `FoodLevel` 0 is enough to breed. The birth then runs
    // `eatAndDigestFood`: `eatUntilFull` eats bread up to 12 and
    // `digestFood(12)` drops `foodLevel` back to 0, leaving the surplus in the
    // bag (12 - 12 = 0 net, so all three breads are consumed by the eat pass).
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("time set 11000");
    for x in [4, 6, 8] {
        bed(&mut srv, x);
    }
    for x in [4, 6] {
        let out = srv.cmd(&format!(
            "summon minecraft:villager {x} 201 3 {{FoodLevel:0,VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
        ));
        assert!(out.contains("Summoned"), "summon failed: {out}");
    }
    let ids: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .collect();
    assert_eq!(ids.len(), 2, "two adults live");
    for eid in &ids {
        let e = srv.server.entity_of_mut(*eid).expect("villager");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        if let MobVariant::Villager { inventory, .. } = &mut m.variant {
            inventory.add_item(&ItemStack {
                item: Item::from_name("minecraft:bread").expect("bread"),
                count: 3,
                patch: Default::default(),
            });
        }
    }
    srv.tick_n(40);
    assert!(ids.iter().all(|eid| bread(&srv, *eid) == 3), "the breads are in the bags");

    srv.tick_n(600);
    let now = villagers(&srv);
    let babies = now.iter().filter(|v| v.age < 0).count();
    assert_eq!(babies, 1, "the inventory food was enough to breed ({now:?})");
    // `eatAndDigestFood`: three breads = 12 points eaten to `canBreed`'s
    // threshold, then `digestFood(12)` takes `foodLevel` back to 0.
    for eid in now.iter().filter(|v| v.age > 0).map(|v| v._eid) {
        assert_eq!(bread(&srv, eid), 0, "the parents ate their bread");
    }
    let parents: Vec<&VillagerRow> = now.iter().filter(|v| v.age > 0).collect();
    assert!(
        parents.iter().all(|v| v.food == 0),
        "the parents digested back to 0 ({:?})",
        parents.iter().map(|v| v.food).collect::<Vec<_>>()
    );
}

/// Every live villager in the overworld as `(eid, row)`.
fn villager_rows(srv: &TestServer) -> Vec<(i32, VillagerRow)> {
    villagers(srv).into_iter().map(|v| (v._eid, v)).collect()
}

/// Adults with full food for the next breed round: `setAge(0)` (the 6000-tick
/// breed cooldown is over) plus the `FoodLevel` the pair spends again, no stale
/// `BREED_TARGET` (`VillagerMakeLove.stop`, `VillagerMakeLove`), and the
/// body back on its mark so 20 rounds of free walking cannot carry the pair out of
/// `InteractWith`'s 8-block pairing range (`VillagerGoalPackages`).
fn ready_to_breed(srv: &mut TestServer, eid: i32, feet: Vec3) {
    let e = srv.server.entity_of_mut(eid).expect("parent villager");
    let height = match &e.data {
        EntData::Mob(m) => f64::from(m.dims().1),
        _ => panic!("not a mob"),
    };
    e.pos = Vec3::new(feet.x, feet.y + height / 2.0, feet.z);
    e.vel = Vec3::ZERO;
    e.on_ground = true;
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    m.age = 0;
    if let MobVariant::Villager { food_level, .. } = &mut m.variant {
        *food_level = 12;
    }
    if let Some(brain) = m.ai.brain.as_mut() {
        brain.erase(mc_ai::brain::MemoryModuleType::BreedTarget);
    }
}

/// `VillagerMakeLove.breed` (`VillagerMakeLove`) creates the child
/// with `source.getBreedOffspring` (`Villager`: `new Villager(EntityTypes
/// .VILLAGER, level)`, the type roll, `setVillagerDataFinalized(true)`) and
/// `addFreshEntityWithPassengers` — `finalizeSpawn` never runs, so the child gets none
/// of `Mob.finalizeSpawn`'s rolls (`Mob`). Repeated 20 times.
///
/// The observable `finalizeSpawn` effect on a villager child is
/// `setLeftHanded(random.nextFloat() < 0.05F)` (`Mob`): the ageable baby
/// roll is off for villagers (`ageable_baby_chance_for`, `spawning.rs`, returns `None`
/// for `minecraft:villager`) and `finalizeVillagerType` (`Villager`) is a no-op
/// on a child `getBreedOffspring` already finalized, so 20 correctly-created children are
/// all right-handed (a wrongly finalized run is left-handed about 64 % of the time:
/// `1 - 0.95^20`). The spawn seam says the rest exactly and every round: the child is
/// created with `SpawnReason.BREEDING`, not the `"natural"` reason `/summon` and
/// `spawn_mob_at` hand to `EntityType.create`.
#[test]
fn a_bred_child_never_runs_finalize_spawn() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("time set 11000");
    set_biome(&mut srv, "minecraft:desert");
    for x in [4, 6, 8] {
        bed(&mut srv, x);
    }
    // Experiment knob: `PARTNER_INTERVAL=1` restores a partner search every tick.
    if let Some(v) = std::env::var("PARTNER_INTERVAL").ok().and_then(|v| v.parse().ok()) {
        beichen_server::gameplay::mobs::villagers::set_partner_list_interval(v);
    }
    let spawns: SpawnLog = SpawnLog::default();
    srv.server.set_game(Box::new(SpawnRecorder(spawns.clone())));

    // Two adults of different types: the child's roll (`Villager`) takes
    // the biome's type (desert, 50 %), the mother's (taiga, 25 %) or the father's
    // (jungle, 25 %).
    let marks: Vec<(i32, Vec3)> = [(4.5, "taiga"), (6.5, "jungle")]
        .iter()
        .map(|(x, kind)| {
            let eid = srv.summon_eid(
                "minecraft:villager",
                *x,
                201.0,
                3.5,
                &format!(
                    "{{FoodLevel:12,VillagerData:{{type:\"minecraft:{kind}\",profession:\"minecraft:none\",level:1}},VillagerDataFinalized:1b}}"
                ),
            );
            (eid, Vec3::new(*x, 201.0, 3.5))
        })
        .collect();
    let parent_ids: Vec<i32> = marks.iter().map(|(eid, _)| *eid).collect();
    srv.tick_n(40);
    assert_eq!(villager_rows(&srv).len(), 2, "two adults live");

    // One vacant bed stays for the children (`takeVacantBed`, `VillagerMakeLove`);
    // each child's bed is handed back after its round so the next breed finds one.
    for round in 0..20 {
        // The idle window again: `srv.tick` advances the day time out of it.
        srv.cmd("time set 11000");
        for (eid, mark) in &marks {
            ready_to_breed(&mut srv, *eid, *mark);
        }
        spawns.lock().expect("spawn log").clear();
        let before: Vec<i32> = villager_rows(&srv).into_iter().map(|(eid, _)| eid).collect();
        let mut born: Option<(i32, VillagerRow)> = None;
        for waited in 0..600 {
            // The breeding gate is the IDLE activity: `time set` moves the day back onto
            // the idle window every 100 ticks, so a slow pairing cannot drift past 12000.
            if waited % 100 == 0 {
                srv.cmd("time set 11000");
            }
            srv.tick();
            born = villager_rows(&srv)
                .into_iter()
                .find(|(eid, row)| row.age < 0 && !before.contains(eid));
            if born.is_some() {
                break;
            }
        }
        let Some((child, row)) = born else {
            let now = srv.server.level(Default::default()).world_ticks.game_time();
            let mut state = String::new();
            for &p in &parent_ids {
                let e = srv.server.entity_of(p).expect("parent");
                let EntData::Mob(m) = &e.data else { panic!("mob") };
                let MobVariant::Villager { breed_birth_at, food_level, sleeping, home, .. } = &m.variant else {
                    panic!("villager")
                };
                let target = m.ai.brain.as_ref().and_then(|b| b.get_entity(mc_ai::brain::MemoryModuleType::BreedTarget));
                state.push_str(&format!(
                    "\n  parent {p}: feet=({:.2},{:.2},{:.2}) age={} food={food_level} sleeping={sleeping} home={home:?} breed_target={target:?} birth_at={breed_birth_at} (now {now})",
                    e.feet_pos().x, e.feet_pos().y, e.feet_pos().z, m.age
                ));
            }
            panic!("round {round}: no child within 600 ticks{state}");
        };

        // `EntityType.create(level, BREEDING)` (`Villager`): the create seam sees
        // the breeding reason. `spawn_mob_at` would say `natural`.
        let bred = recorded_villagers(&spawns, Vec3::new(5.5, 201.0, 3.5));
        assert_eq!(
            bred,
            vec!["breeding".to_string()],
            "round {round}: the child is created through the breeding seam"
        );

        assert!(row.age < 0, "round {round}: the child is a baby (age {})", row.age);
        assert!(row.finalized, "round {round}: `getBreedOffspring` finalizes the child");
        assert_eq!(row.profession, "minecraft:none", "round {round}: the child is unemployed");
        assert!(
            ["minecraft:desert", "minecraft:taiga", "minecraft:jungle"].contains(&row.kind.as_str()),
            "round {round}: the child's type is the biome's or a parent's ({})",
            row.kind
        );
        assert!(
            !row.left_handed,
            "round {round}: `Mob.finalizeSpawn`'s 5 % left-handed roll never runs on a bred child"
        );
        assert!(row.home.is_some(), "round {round}: `giveBedToChild` gave the child the vacant bed");

        // Hand the bed back and take the child out, so the next round has a vacant bed
        // inside `takeVacantBed`'s 48-block range (`Villager`).
        if let Some((x, y, z)) = row.home {
            srv.server
                .level_mut(beichen_server::level::LevelId::OVERWORLD)
                .poi
                .release(mc_data::math::BlockPos::new(x, y, z));
        }
        srv.server.entity_of_mut(child).expect("child villager").removed = true;
        srv.tick_n(1);
    }

    // Both parents are still the same two villagers, so 20 births came from the
    // production breed path and not from something the test respawned.
    let grown = villager_rows(&srv);
    assert_eq!(grown.len(), 2, "only the two parents remain ({grown:?})");
    let mut ids: Vec<i32> = grown.iter().map(|(eid, _)| *eid).collect();
    let mut want = parent_ids.clone();
    ids.sort_unstable();
    want.sort_unstable();
    assert_eq!(ids, want, "the same two adults bred 20 times");
    assert!(grown.iter().all(|(_, row)| row.age >= 0), "both parents are adults again");
}
