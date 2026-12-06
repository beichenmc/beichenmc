//! `AbstractFurnaceBlockEntity.awardUsedRecipesAndPopExperience`
//! (`AbstractFurnaceBlockEntity`): taking the result slot awards
//! the recipes the block used (`player.awardRecipes`, `Player`),
//! fires `recipe_crafted` per recipe with the block's own item list
//! (`Player.triggerRecipeCrafted`, `Player` →
//! `ServerPlayer`), and only then pops the stored XP and clears
//! `RecipesUsed`.
//!
//! The XP half had its own path; this file covers the recipe half, which was
//! missing (the take only popped XP).

use beichen_server::gameplay::advancements;
use beichen_server::gameplay::furnace;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "SmeltBot";

/// The furnace block the test uses: on the platform's stone.
const FURNACE: BlockPos = BlockPos { x: 2, y: 201, z: 0 };

/// `minecraft:iron_ingot`'s smelting recipe — the id `setRecipeUsed` records.
const RECIPE: &str = "minecraft:iron_ingot_from_smelting_raw_iron";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:furnace[facing=north]",
        FURNACE.x, FURNACE.y, FURNACE.z
    ));
    // A deterministic recipe book, so the unlock is observable.
    srv.cmd(&format!("recipe take {N} *"));
    c.sync(&mut srv, 2);
    c.clear_journal();
    assert!(
        beichen_menu::cooking::recipe_by_id(RECIPE).is_some(),
        "the fixture recipe resolves in the cooking table"
    );
    (srv, c)
}

/// The block entity with one recorded craft of `recipe` and the finished stack
/// in slot 2 — the state `setRecipeUsed` + a completed cook leaves
/// (`AbstractFurnaceBlockEntity`).
fn prime_furnace(srv: &mut TestServer, recipe: &str, output: &str) {
    srv.server.overworld_mut().world.ensure_furnace(FURNACE);
    let world = &mut srv.server.overworld_mut().world;
    let f = world.furnace_mut(FURNACE).expect("furnace BE");
    f.set_recipe_used(recipe);
    f.items[2] = ItemStack {
        item: mc_data::item::Item::from_name(output).expect("output item"),
        count: 1,
        patch: Default::default(),
    };
}

/// `award_taken_recipes` (the recipe half of the take) unlocks the block's
/// recipe, and `award_taken_xp` then clears `RecipesUsed`.
#[test]
fn taking_the_result_unlocks_the_blocks_recipe() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    assert!(!advancements::knows_recipe(&srv.server, eid, RECIPE));
    prime_furnace(&mut srv, RECIPE, "minecraft:iron_ingot");

    furnace::award_taken_recipes(&mut srv.server, eid, FURNACE);
    // `c.sync` pumps the client socket; `srv.tick` alone would leave the
    // `RecipeBookAdd` unpolled and the journal empty.
    c.sync(&mut srv, 4);
    c.until(&mut srv, "the recipe book add", 40, |c| {
        c.all::<up::RecipeBookAdd>().iter().any(|a| !a.replace && !a.entries.is_empty())
    });
    assert!(
        advancements::knows_recipe(&srv.server, eid, RECIPE),
        "the take unlocks the block's recipe (`player.awardRecipes`)"
    );
    // The recipe book delta reaches the client as a non-replace add.
    let adds = c.all::<up::RecipeBookAdd>();
    assert!(
        adds.iter().any(|a| !a.replace && !a.entries.is_empty()),
        "a `RecipeBookAdd` arrived for the unlock: {adds:?}"
    );
    // The award does not clear the map: vanilla clears it in the XP call
    // after the recipe loop.
    assert!(
        srv.server
            .overworld()
            .world
            .furnace(FURNACE)
            .map(|f| !f.recipes_used.is_empty())
            .unwrap_or(false),
        "`RecipesUsed` is still set after the recipe award"
    );

    furnace::award_taken_xp(&mut srv.server, eid, FURNACE);
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .overworld()
            .world
            .furnace(FURNACE)
            .map(|f| f.recipes_used.is_empty())
            .unwrap_or(false),
        "`RecipesUsed` is cleared after the XP pop"
    );
    // The XP the recipe was worth arrived as an orb (`createExperience`,
    // ): iron ingots are 0.1 XP, floored to 0, so assert the map
    // clear only — the XP-value path has its own coverage.
}

/// An id the cooking table no longer resolves is skipped, not awarded
/// (`level.recipeAccess().byKey(key).ifPresent`).
#[test]
fn an_unresolvable_recipe_id_awards_nothing() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    prime_furnace(&mut srv, "minecraft:no_such_smelting_recipe", "minecraft:iron_ingot");
    furnace::award_taken_recipes(&mut srv.server, eid, FURNACE);
    srv.tick_n(2);
    assert!(
        !advancements::knows_recipe(&srv.server, eid, "minecraft:no_such_smelting_recipe"),
        "an id the recipe table does not resolve is skipped"
    );
}

/// `createExperience` (`AbstractFurnaceBlockEntity`): ten crafts of
/// a 0.1-XP recipe (`minecraft:stone`, smelting cobblestone) pop
/// `floor(10 * 0.1) = 1` XP as an orb when the result is taken — the stored
/// `recipesUsed` count times the recipe's experience.
#[test]
fn taking_the_result_pops_the_stored_experience() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    prime_furnace(&mut srv, "minecraft:stone", "minecraft:stone");
    {
        let world = &mut srv.server.overworld_mut().world;
        let f = world.furnace_mut(FURNACE).expect("furnace BE");
        f.recipes_used[0].1 = 10;
    }

    furnace::award_taken_xp(&mut srv.server, eid, FURNACE);

    // The orb exists immediately (`ExperienceOrb.award`), before any tick can
    // attract it to the player.
    let xp: i32 = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Orb { value, count, .. } => Some(*value * *count),
            _ => None,
        })
        .sum();
    assert_eq!(xp, 1, "ten 0.1-XP crafts award exactly 1 XP");
}

fn smelt_two_iron(srv: &mut TestServer, pos: BlockPos) {
    let BlockPos { x, y, z } = pos;
    srv.cmd(&format!("setblock {x} {y} {z} minecraft:furnace"));
    srv.cmd(&format!("item replace block {x} {y} {z} container.0 with minecraft:raw_iron 2"));
    srv.cmd(&format!("item replace block {x} {y} {z} container.1 with minecraft:coal 1"));
    srv.tick_n(400);
    let furnace = srv.server.overworld().world.furnace(pos).expect("live furnace");
    assert_eq!(furnace.items[2].count, 2);
    assert_eq!(furnace.recipes_used, vec![(RECIPE.to_string(), 2)]);
}

fn loose_xp(srv: &TestServer) -> i32 {
    srv.server.overworld().entities.iter().filter_map(|e| match &e.data {
        beichen_player::entity::store::EntData::Orb { value, count, .. } if !e.removed => Some(value * count),
        _ => None,
    }).sum()
}

/// `AbstractFurnaceBlockEntity`: two 0.7-XP crafts pay 1 or 2.
/// The seeded stream exercises both sides of the fractional comparison.
#[test]
fn breaking_a_furnace_pays_its_fractional_stored_xp() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "iron_pickaxe", 1);
    c.hold(&mut srv, "iron_pickaxe");
    let eid = srv.eid(N);
    let seeds = [0, 16];
    let mut expected_total = 0;
    for seed in seeds {
        smelt_two_iron(&mut srv, FURNACE);
        let mut random = mc_random::LegacyRandomSource::new(seed);
        srv.server.overworld_mut().world_ticks.random = random;
        // Containers.dropContents visits all three slots, consuming XYZ
        // offsets even for the two empty slots. The two output ingots
        // split once, then the piece gets three triangular velocities.
        for _ in 0..9 {
            random.next_double();
        }
        random.next_int_bound(21);
        for _ in 0..6 {
            random.next_double();
        }
        expected_total += 1 + i32::from(random.next_float() < 0.4);
        let first_eid = srv.server.overworld().entities.iter().map(|e| e.eid).max().unwrap_or(0);
        beichen_server::gameplay::blocks::break_block(&mut srv.server, eid, FURNACE);
        assert_eq!(srv.block_name(FURNACE), "minecraft:air");
        let mut order = srv.server.overworld().entities.iter().filter_map(|e| {
            use beichen_player::entity::store::EntData;
            if e.eid <= first_eid {
                return None;
            }
            match &e.data {
                EntData::Orb { .. } => Some((e.eid, "xp")),
                EntData::Item { stack, .. } => Some((e.eid, stack.item.name())),
                _ => None,
            }
        }).collect::<Vec<_>>();
        order.sort_unstable();
        assert_eq!(order.first().unwrap().1, "minecraft:iron_ingot", "spill precedes break loot: {order:?}");
        assert_eq!(order.last().unwrap().1, "minecraft:furnace", "furnace item follows recipe XP: {order:?}");
        assert!(order[1..order.len() - 1].iter().all(|&(_, kind)| kind == "xp"));
        assert_eq!(loose_xp(&srv), expected_total, "recipe XP with seed {seed}");
        // Keep the first award where it spawned through the next cook.
        srv.tp(N, -12.5, 201.0, 0.5);
    }
    assert_eq!(expected_total, 3, "the seeds exercised both rounding outcomes");
}

/// `AbstractFurnaceBlockEntity`: taking the result clears the
/// recipe history, so a subsequent removal pays no second award.
#[test]
fn taking_the_result_leaves_no_xp_for_furnace_removal() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    smelt_two_iron(&mut srv, FURNACE);
    c.place(&mut srv, FURNACE, 1);
    c.sync(&mut srv, 2);
    assert_ne!(c.open_id, 0, "opened the furnace");
    c.shift_click_open(&mut srv, 2);
    assert!(srv.server.overworld().world.furnace(FURNACE).unwrap().recipes_used.is_empty());
    let before = loose_xp(&srv) + srv.player(N).xp_total;
    assert!((1..=2).contains(&before), "the result take paid the stored XP");
    let eid = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, eid, FURNACE);
    assert_eq!(srv.block_name(FURNACE), "minecraft:air");
    assert_eq!(loose_xp(&srv) + srv.player(N).xp_total, before);
}

/// The pre-removal hook pays stored recipe XP even without a player source.
#[test]
fn an_exploded_furnace_pays_its_stored_xp() {
    use beichen_server::{gameplay::entities, level::LevelId};
    use mc_data::math::Vec3;
    use mc_rules::explosion::BlockInteraction;

    let (mut srv, _c) = boot();
    srv.tp(N, -12.5, 201.0, 0.5);
    smelt_two_iron(&mut srv, FURNACE);
    entities::explode_at(&mut srv.server, LevelId::OVERWORLD, Vec3::new(2.5, 201.5, 0.5), 4.0, "minecraft:explosion", BlockInteraction::Destroy);
    assert_eq!(srv.block_name(FURNACE), "minecraft:air");
    let xp = loose_xp(&srv);
    assert!((1..=2).contains(&xp), "the blast paid {xp} stored XP");
}
