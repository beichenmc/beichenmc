//! `SmithingTemplateItem` (`SmithingTemplateItem`): the class is a plain
//! `Item` on the server — everything it adds is client-side tooltip content
//! (`appendHoverText`, and the slot-icon lists). Its
//! server-visible behaviour is the smithing slot gate: the
//! `RecipePropertySet.SMITHING_TEMPLATE` / `SMITHING_BASE` / `SMITHING_ADDITION`
//! sets built from the loaded smithing recipes
//! (`SmithingMenu`; `recipes.rs::smithing_property_test`).
//!
//! - slot 0 (template) takes a template and rejects a non-template;
//! - a netherite upgrade template (+ diamond chestplate + netherite ingot)
//!   yields the netherite chestplate in the result slot (`SmithingTransformRecipe`).

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SmithBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Menu wire index of a flat inventory slot in the smithing menu (4 locals, then flat 9..44).
fn smithing_menu_idx(flat: i16) -> i16 {
    flat - 5
}

fn open_smithing(srv: &mut TestServer, c: &mut FakeClient) {
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 1 201 0 minecraft:smithing_table");
    c.sync(srv, 4);
    c.place(srv, mc_data::math::BlockPos::new(1, 201, 0), 1);
    c.until(srv, "smithing menu", 3000, |c| c.open_id != 0 && c.open_items.len() == 40);
}

/// Move `item` from the player inventory into menu slot `slot`.
fn put_in(srv: &mut TestServer, c: &mut FakeClient, item: &str, slot: i16) {
    let flat = c.wait_inv_slot(srv, item);
    c.click_open(srv, smithing_menu_idx(flat));
    c.click_open(srv, slot);
    srv.tick_n(2);
}

#[test]
fn the_template_slot_takes_templates_and_rejects_other_items() {
    let (mut srv, mut c) = boot();
    srv.give(N, "coast_armor_trim_smithing_template", 1);
    srv.give(N, "iron_ingot", 1);
    open_smithing(&mut srv, &mut c);

    // A plain item is not in the template property set, so slot 0 keeps it out.
    put_in(&mut srv, &mut c, "iron_ingot", 0);
    assert_eq!(c.open_slot_name(0), None, "slot 0 rejects a non-template item");

    // The template fits (`SlotKind::SmithingTemplate`).
    put_in(&mut srv, &mut c, "coast_armor_trim_smithing_template", 0);
    c.until(&mut srv, "template in slot 0", 3000, |c| {
        c.open_slot_name(0) == Some("minecraft:coast_armor_trim_smithing_template")
    });
    c.close_menu(&mut srv);
}

#[test]
fn a_netherite_upgrade_template_transforms_diamond_gear() {
    let (mut srv, mut c) = boot();
    srv.give(N, "netherite_upgrade_smithing_template", 1);
    srv.give(N, "diamond_chestplate", 1);
    srv.give(N, "netherite_ingot", 1);
    open_smithing(&mut srv, &mut c);
    put_in(&mut srv, &mut c, "netherite_upgrade_smithing_template", 0);
    put_in(&mut srv, &mut c, "diamond_chestplate", 1);
    put_in(&mut srv, &mut c, "netherite_ingot", 2);
    c.until(&mut srv, "netherite result", 3000, |c| {
        c.open_slot_name(3) == Some("minecraft:netherite_chestplate")
    });
}
