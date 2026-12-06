//! `UseBonemeal` (`UseBonemeal`), a WORK behaviour of EVERY profession:
//! - `VillagerGoalPackages`: the WORK `RunOne` carries `UseBonemeal`
//!   for every profession; the weights (4 farmer / 7 otherwise) are the only
//!   difference, and the behaviour itself has no profession gate;
//! - `checkExtraStartConditions`: every 10th tick, at most one session per
//!   160 ticks, bone meal in the inventory (`countItem(BONE_MEAL)`) and a target
//!   crop picked from the 3x3x3 cube;
//! - `start` / `tick`: walk to the crop, grow it with
//!   `BoneMealItem.growCrop` (which takes one bone meal from the inventory) and
//!   the level event 1505;
//! - the session is cut off after its 60-tick window (`Behavior` default).
//!
//! The villager needs its WORK activity (tick 6040 is inside `ADULT_SCHEDULE`'s
//! Work window) and a `JOB_SITE`, so a composter sits beside the plot. WORK runs
//! over tick-of-day 2000..9000; the clock starts at 2100 so the whole span is
//! available. Strolls around the JOB_SITE re-issue WALK_TARGET between sessions,
//! so the farmer test runs the full span and exits early on growth. The player
//! stands outside `SetLookAndInteract(PLAYER, 4)`'s range: a player inside 4
//! blocks holds LOOK_TARGET and blocks `UseBonemeal`'s ValueAbsent precondition.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::list_container::ListBackedContainer;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

const N: &str = "Farmer";

/// Ticks from tick-of-day 2100 to the end of the WORK window at 9000,
/// with headroom for the start gates (6900 ticks; 7000 is the cap).
const WORK_SPAN_TICKS: u32 = 7000;

/// Bone meal the villager starts with in its inventory.
const STOCK: i32 = 16;

/// Boots the platform, a composter JOB_SITE at (1,201,0) and a 3×3 wheat plot
/// (age 0) on farmland at x 2..=4, then summons a villager of `profession` at
/// (2,201,0) with `STOCK` bone meal in its inventory.
fn plot_with_villager(profession: &str) -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    c.sync(&mut srv, 4);
    // WORK is tick-of-day 2000..9000; start inside it.
    srv.cmd("time set 2100");
    // Random ticks would grow wheat on their own; only bone meal may move it.
    srv.cmd("gamerule random_tick_speed 0");
    srv.cmd("setblock 1 201 0 minecraft:composter");
    // A librarian's own JOB_SITE: WORK is gated on `JOB_SITE: VALUE_PRESENT`
    // (`VillagerGoalPackages`), and only a lectern is acquirable by
    // that profession (`VillagerProfession.LIBRARIAN`).
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    srv.cmd("setblock 1 200 2 minecraft:oak_fence");
    for x in 2..=4 {
        for z in -1..=1 {
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:farmland"));
            srv.cmd(&format!("setblock {x} 201 {z} minecraft:wheat[age=0]"));
        }
    }
    let out = srv.cmd(&format!(
        "summon minecraft:villager 2 201 0 {{VillagerData:{{type:\"minecraft:plains\",profession:\"{profession}\",level:1}},Xp:1}}"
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
    let e = srv.server.entity_of_mut(eid).expect("villager");
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    if let MobVariant::Villager { inventory, .. } = &mut m.variant {
        inventory.add_item(&ItemStack {
            item: mc_data::item::Item::from_name("minecraft:bone_meal").expect("bone meal"),
            count: STOCK,
            patch: Default::default(),
        });
    }
    (srv, c, eid)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// Wheat ages across the 3×3 plot (x 2..=4, z -1..=1, y 201).
fn plot_ages(srv: &TestServer) -> Vec<i32> {
    let mut out = Vec::new();
    for x in 2..=4 {
        for z in -1..=1 {
            let st = state_at(srv, BlockPos::new(x, 201, z));
            if st.block().name() == "minecraft:wheat" {
                out.push(st.property("age").and_then(|a| a.parse().ok()).unwrap_or(-1));
            }
        }
    }
    out
}

/// Bone meal left in the villager's inventory (`countItem(BONE_MEAL)`).
fn bone_meal_left(srv: &TestServer, eid: i32) -> i32 {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { inventory, .. } = &m.variant else { panic!("not a villager") };
    inventory.count_item(mc_data::item::Item::from_name("minecraft:bone_meal").expect("bone meal"))
}

#[test]
fn a_farmer_bone_meals_the_crops_around_it() {
    let (mut srv, _c, eid) = plot_with_villager("minecraft:farmer");
    assert_eq!(plot_ages(&srv), vec![0; 9], "the plot starts at age 0");
    let mut grown = false;
    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        if plot_ages(&srv).iter().any(|a| *a > 0) {
            grown = true;
            break;
        }
    }
    assert!(grown, "the farmer bone-mealed a crop within the WORK window");
    // `growCrop` takes one bone meal from the inventory per grow on a valid crop.
    assert!(
        bone_meal_left(&srv, eid) < STOCK,
        "the grow consumed bone meal from the inventory ({} left)",
        bone_meal_left(&srv, eid)
    );
}

#[test]
fn a_non_farmer_also_bone_meals_the_plot() {
    // Same plot, same bone meal, same full WORK window. Vanilla registers
    // `UseBonemeal` on the WORK `RunOne` for every profession
    // (`VillagerGoalPackages`), only the weight differs
    // (4 for a farmer, 7 otherwise), so the librarian spends its stock too.
    let (mut srv, _c, eid) = plot_with_villager("minecraft:librarian");
    let mut grown = false;
    for _ in 0..WORK_SPAN_TICKS {
        srv.tick();
        if plot_ages(&srv).iter().any(|a| *a > 0) {
            grown = true;
            break;
        }
    }
    assert!(grown, "the librarian bone-mealed a crop within the WORK window");
    assert!(
        bone_meal_left(&srv, eid) < STOCK,
        "the grow consumed the librarian's bone meal ({} left)",
        bone_meal_left(&srv, eid)
    );
}
