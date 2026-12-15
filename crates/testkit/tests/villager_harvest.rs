//! `HarvestFarmland` (`HarvestFarmland`), the farmer's WORK
//! behaviour, drawing from the villager's `SimpleContainer` (8 slots) inventory:
//!
//! - `checkExtraStartConditions`: `MOB_GRIEFING`, the FARMER profession
//!    and a valid cell in the 3×3×3 box — a max-age crop, or air over
//!   farmland (`validPos`);
//! - `tick`: `level.destroyBlock(pos, true, body)` on a ripe crop
//!   the replant of the bare cell from the first
//!   `#villager_plantable_seeds` stack (gated by
//!   `body.hasFarmSeeds()`), and the walk on once the crop is growing
//!   .
//!
//! Every plot here is a SINGLE valid cell, so `getValidFarmland`'s random pick
//!  is deterministic and the cell can be watched tick by tick. The
//! villager needs its WORK activity (tick-of-day 2000..9000), a `JOB_SITE`
//! (the composter beside the plot) and `SECONDARY_JOB_SITE`, which the farmer's
//! `SecondaryPoiSensor` fills from the farmland around it
//! (`SecondaryPoiSensor`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer;
use mc_data::block::BlockState;
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

const N: &str = "Farmer";

/// Ticks from tick-of-day 2100 to the end of the WORK window at 9000.
const WORK_SPAN_TICKS: u32 = 7000;

/// The one crop cell of the plot: directly above the villager, on farmland.
const CELL: BlockPos = BlockPos::new(2, 201, 0);

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// `(block name, age)` of the crop cell.
fn cell(srv: &TestServer) -> (String, Option<u32>) {
    let st = state_at(srv, CELL);
    (
        st.block().name().to_string(),
        st.property("age").and_then(|a| a.parse::<u32>().ok()),
    )
}

/// `Stacks` of `item` in the villager's inventory.
fn in_villager(srv: &TestServer, eid: i32, item: &str) -> i32 {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { inventory, .. } = &m.variant else { panic!("not a villager") };
    inventory.count_item(Item::from_name(item).expect("item"))
}

fn give(srv: &mut TestServer, eid: i32, item: &str, count: i32) {
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    if let MobVariant::Villager { inventory, .. } = &mut m.variant {
        inventory.add_item(&ItemStack {
            item: Item::from_name(item).expect("item"),
            count,
            patch: Default::default(),
        });
    }
}

/// Boots the platform, a composter `JOB_SITE` at (1,201,0), farmland at
/// (2,200,0) and — when `ripe` — a max-age wheat on it, then summons a villager
/// of `profession` at the crop cell with `seeds` wheat seeds in its bag.
fn plot(profession: &str, ripe: bool, seeds: i32) -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    // WORK is tick-of-day 2000..9000; start inside it.
    srv.cmd("time set 2100");
    srv.cmd("gamerule random_tick_speed 0");
    srv.cmd("gamerule mob_griefing true");
    srv.cmd("setblock 1 201 0 minecraft:composter");
    srv.cmd("setblock 2 200 0 minecraft:farmland");
    let crop = if ripe {
        "minecraft:wheat[age=7]"
    } else {
        "minecraft:air"
    };
    srv.cmd(&format!("setblock 2 201 0 {crop}"));
    let out = srv.cmd(&format!(
        "summon minecraft:villager 2 201 0 {{CanPickUpLoot:1b,VillagerData:{{type:\"minecraft:plains\",profession:\"{profession}\",level:1}},Xp:1}}"
    ));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .expect("villager live");
    if seeds > 0 {
        give(&mut srv, eid, "minecraft:wheat_seeds", seeds);
    }
    (srv, c, eid)
}

#[test]
fn a_farmer_reaps_a_ripe_crop_then_replants_it_from_the_inventory() {
    // Wheat age 7 is `CropBlock.MAX_AGE`, the cell is the only valid one, and
    // the villager stands on it, so the reap runs as soon as WORK starts.
    // Vanilla reads `blockState` before the destroy, so the bare
    // cell is replanted on the following tick (`setBlockAndUpdate`
    // + `shrink(1)`); the port keeps that cadence exactly.
    let (mut srv, _c, eid) = plot("minecraft:farmer", true, 4);
    assert_eq!(cell(&srv), ("minecraft:wheat".to_string(), Some(7)), "the plot starts ripe");
    assert_eq!(in_villager(&srv, eid, "minecraft:wheat_seeds"), 4, "four seeds in the bag");

    let mut saw_air = false;
    let mut replanted = false;
    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        match cell(&srv) {
            (name, _) if name == "minecraft:air" => saw_air = true,
            (name, age) if name == "minecraft:wheat" => {
                if saw_air && age == Some(0) {
                    replanted = true;
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(saw_air, "the ripe crop was destroyed ({} seeds in the bag)", in_villager(&srv, eid, "minecraft:wheat_seeds"));
    assert!(
        replanted,
        "a replanted age-0 wheat appeared at the reaped cell (now {:?})",
        cell(&srv)
    );
    assert!(
        in_villager(&srv, eid, "minecraft:wheat_seeds") < 4,
        "the replant spent one seed from the inventory ({} left)",
        in_villager(&srv, eid, "minecraft:wheat_seeds")
    );
}

/// The crop-breeder geometry: the farmer stands in the farmland cell
/// WEST of the ripe plot — Manhattan 1 from the crop block but centre
/// distance > 1, so it must walk INTO the ripe cell before
/// `HarvestFarmland`'s reach gate opens. The composter job site sits
/// behind it (west), so no stroll crosses the ripe cell for it. A
/// `MoveToTargetSink` that calls Manhattan 1 "reached" (close 1)
/// erases the harvest walk target on the spot and the crop stands
/// forever; the vanilla centre-distance test walks the farmer in.
#[test]
fn a_farmer_west_of_the_ripe_crop_walks_in_and_reaps_it() {
    // Same boot as `plot`, but the farmland strip runs west→east
    // (1,200,0)→(2,200,0), the ripe wheat is the east cell (2,201,0)
    // and the farmer is summoned standing on the west cell.
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    // WORK is tick-of-day 2000..9000; start inside it.
    srv.cmd("time set 2100");
    srv.cmd("gamerule random_tick_speed 0");
    srv.cmd("gamerule mob_griefing true");
    srv.cmd("setblock 0 201 0 minecraft:composter");
    srv.cmd("setblock 1 200 0 minecraft:farmland");
    srv.cmd("setblock 2 200 0 minecraft:farmland");
    srv.cmd("setblock 2 201 0 minecraft:wheat[age=7]");
    let out = srv.cmd(
        "summon minecraft:villager 1.5 201 0.5 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:1},Xp:1}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .expect("villager live");
    assert_eq!(cell(&srv), ("minecraft:wheat".to_string(), Some(7)), "the plot starts ripe");

    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        if cell(&srv) != ("minecraft:wheat".to_string(), Some(7)) {
            // The crop left by a harvest, not by trampling: the
            // farmland under the ripe cell is intact.
            assert_eq!(
                state_at(&srv, BlockPos::new(2, 200, 0)).block().name(),
                "minecraft:farmland",
                "the ripe crop was reaped while the farmland stayed intact (now {:?})",
                cell(&srv)
            );
            return;
        }
    }
    panic!(
        "the ripe crop was never reaped from the west cell (farmer at {:?}, now {:?})",
        srv.server.entity_of(eid).map(|e| e.pos),
        cell(&srv)
    );
}

#[test]
fn a_seedless_farmer_never_places_a_crop() {
    // `body.hasFarmSeeds()` is the replant gate. The plot starts as
    // bare air over farmland — a valid cell — and the farmer has no
    // seeds, so no crop may ever appear. (A reaped crop cannot probe this: the
    // harvest drops wheat seeds, which the farmer picks up as
    // `#villager_plantable_seeds` and then replants with, exactly as vanilla.)
    let (mut srv, _c, eid) = plot("minecraft:farmer", false, 0);
    assert_eq!(cell(&srv).0, "minecraft:air", "the plot starts bare");
    let mut placed = None;
    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        let (name, age) = cell(&srv);
        if name != "minecraft:air" {
            placed = Some((name, age));
            break;
        }
    }
    assert_eq!(placed, None, "no crop was placed on the bare cell");
    assert_eq!(in_villager(&srv, eid, "minecraft:wheat_seeds"), 0, "the bag has no seeds");
}

#[test]
fn a_reaped_crop_drops_wheat_and_seeds_the_farmer_picks_up() {
    // `level.destroyBlock(pos, true, body)` drops the max-age wheat loot
    // (`wheat.json`: wheat plus wheat seeds) at the villager's feet, and
    // `Villager.wantsToPickUp` (`Villager`) takes it — wheat and
    // wheat seeds are both in the farmer's `requestedItems`
    // (`VillagerProfession`), and wheat seeds are also in
    // `#minecraft:villager_picks_up`. The bag therefore grows from an empty
    // start. (Whether the farmer goes on to replant with those picked-up seeds
    // is not asserted here: after the reap it may stroll off its single-cell
    // plot and drop it from `validFarmlandAroundVillager`. The pre-stocked
    // test above pins the replant itself.)
    let (mut srv, _c, eid) = plot("minecraft:farmer", true, 0);
    assert_eq!(cell(&srv), ("minecraft:wheat".to_string(), Some(7)), "the plot starts ripe");
    let mut picked = false;
    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        let seeds = in_villager(&srv, eid, "minecraft:wheat_seeds");
        let wheat = in_villager(&srv, eid, "minecraft:wheat");
        if seeds > 0 || wheat > 0 {
            picked = true;
            break;
        }
    }
    assert!(
        picked,
        "the harvest drop entered the farmer's bag ({} seeds, {} wheat)",
        in_villager(&srv, eid, "minecraft:wheat_seeds"),
        in_villager(&srv, eid, "minecraft:wheat")
    );
}

#[test]
fn mob_griefing_off_stops_the_harvest() {
    // `checkExtraStartConditions` returns false without `MOB_GRIEFING`
    // (`HarvestFarmland`): the crop stands for the whole window.
    let (mut srv, _c, _eid) = plot("minecraft:farmer", true, 4);
    srv.cmd("gamerule mob_griefing false");
    srv.tick_n(WORK_SPAN_TICKS / 4);
    assert_eq!(
        cell(&srv),
        ("minecraft:wheat".to_string(), Some(7)),
        "the crop is untouched without mob griefing"
    );
}

#[test]
fn a_non_farmer_never_harvests_the_plot() {
    // The profession gate (`HarvestFarmland`). A harvest takes the crop while its farmland stays farmland
    // (`HarvestFarmland`). The librarian is in range with `mob_griefing` on, so it can also trample the
    // plot: a jump that lands on the farmland turns it to dirt (`FarmlandBlock.fallOn`, `FarmlandBlock`),
    // and the crop then goes with its loot (`Block.updateOrDestroy`, `Block`). That landing is a random
    // walk, so the test does not assert the crop stands. It asserts what the gate decides: whenever the cell empties or
    // loot appears at the plot, the farmland must already be dirt.
    let (mut srv, _c, _eid) = plot("minecraft:librarian", true, 4);
    assert_eq!(cell(&srv), ("minecraft:wheat".to_string(), Some(7)), "the plot starts ripe");
    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        // Loot of a harvest or of a trampled crop spawns at the crop cell. Items further off are not the plot's: an
        // unrelated ground item loads with the chunks around the origin (seen at (-8.5, 64, -9.5)).
        let plot_loot = srv.server.overworld().entities.iter().filter(|e| e.kind.type_name() == "minecraft:item").any(|e| {
            (e.pos.x - 2.5).abs() <= 3.0 && (e.pos.y - 201.5).abs() <= 3.0 && (e.pos.z - 0.5).abs() <= 3.0
        });
        if plot_loot || cell(&srv).0 == "minecraft:air" {
            assert_eq!(
                state_at(&srv, BlockPos::new(2, 200, 0)).block().name(),
                "minecraft:dirt",
                "the crop was harvested: its cell emptied while the farmland was intact"
            );
        }
    }
}
