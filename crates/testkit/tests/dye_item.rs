//! `DyeItem` (`DyeItem`) — the sign applicator
//! (`tryApplyToSign` via `SignBlock.useItemOn`) and, as the B2
//! reconcile noted, shulker-box dyeing, which vanilla does as a crafting
//! `TransmuteRecipe` group `shulker_box_dye`
//! (`RecipeProvider`), not an item use. Sheep dyeing
//! (`DyeItem.interactLivingEntity`) is the pre-existing
//! `mobs::interact::try_dye_sheep` path.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "DyeBot";
const SIGN: BlockPos = BlockPos::new(2, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // NORTH of the sign: the placed default state is `rotation = 8`
    // (`StandingSignBlock`) whose front (`getYRotationDegrees`)
    // points north.
    srv.tp(N, 2.5, 201.0, -2.5);
    (srv, c)
}

fn sign_color(srv: &TestServer, pos: BlockPos, side: &str) -> Option<String> {
    let level = srv.server.overworld().id;
    let be = srv.server.level(level).world.block_entity(pos)?;
    be.get_compound(side)?
        .get_str("color")
        .map(|s| s.to_string())
}

/// `DyeItem.tryApplyToSign`: a dye used on a sign recolours the side the
/// player faces, consumes one (`SignBlock`) and a second use of
/// the same colour changes nothing (`SignText.setColor` returns `this` →
/// `updateText` false, `SignBlockEntity`).
#[test]
fn dye_recolors_the_facing_sign_side_once() {
    let (mut srv, mut c) = boot();
    let level = srv.server.overworld().id;
    srv.cmd("setblock 2 201 0 minecraft:oak_sign");
    srv.tick_n(2);
    assert!(
        srv.server.level(level).world.block_state(SIGN).block().name().contains("sign"),
        "sign placed"
    );
    // Text on both faces (the `canApplyToSign`/`hasMessage` gate needs a
    // non-empty line) via the real `ServerboundSignUpdate` write.
    // The real `ServerboundSignUpdate` path: the right click first makes this
    // player the sign's allowed editor (`SignBlockEntity.updateSignText`
    // refuses anyone else), then the packet writes the text.
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 2);
    c.send(
        mc_protocol::packets::play_serverbound::SignUpdate::ID,
        &mc_protocol::packets::play_serverbound::SignUpdate {
            pos: SIGN,
            lines: ["hi".to_string(), String::new(), String::new(), String::new()],
            slot: 1,
        },
    );
    c.sync(&mut srv, 2);
    assert_eq!(sign_color(&srv, SIGN, "front_text").as_deref(), Some("black"));

    // The player stands on the default (rotation-8) sign's front half
    // (`SignBlockEntity.isFacingFrontText`).
    srv.give(N, "red_dye", 8);
    c.hold(&mut srv, "red_dye");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "red_dye");
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(sign_color(&srv, SIGN, "front_text").as_deref(), Some("red"));
    assert_eq!(srv.count_item(N, "red_dye"), before - 1, "one dye consumed");

    // Same colour again: `updateText` reports no change — no write, no
    // consume (`DyeItem`, `SignBlockEntity`).
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item(N, "red_dye"), before - 1, "same colour consumes nothing");

    // A different colour recolours again (front, still).
    srv.give(N, "lime_dye", 8);
    c.hold(&mut srv, "lime_dye");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "lime_dye");
    c.place(&mut srv, SIGN, 1);
    c.sync(&mut srv, 4);
    assert_eq!(sign_color(&srv, SIGN, "front_text").as_deref(), Some("lime"));
    assert_eq!(srv.count_item(N, "lime_dye"), before - 1);
}

/// Shulker-box dyeing is the crafting `TransmuteRecipe` group
/// `shulker_box_dye` (`RecipeProvider`): any shulker box +
/// one dye in the grid transmutes to the dyed box keeping its contents
/// (`TransmuteRecipe` copies the input's components).
#[test]
fn dye_transmutes_a_shulker_box_in_crafting() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    srv.cmd(&format!("clear {N}"));
    srv.give(N, "shulker_box", 2);
    srv.give(N, "red_dye", 2);
    c.until(&mut srv, "items in inv", 3000, |c| {
        c.inv_slot("shulker_box").is_some() && c.inv_slot("red_dye").is_some()
    });
    // 2x2 grid: slot 1 = shulker box, slot 2 = dye (`InventoryMenu` slots
    // 1..4, result 0).
    let s = c.inv_slot("shulker_box").expect("shulker in inv") as i16;
    c.click(&mut srv, s);
    c.click(&mut srv, 1);
    let d = c.inv_slot("red_dye").expect("dye in inv") as i16;
    c.click(&mut srv, d);
    c.click(&mut srv, 2);
    let result = c.inv[0].0.as_ref().expect("result slot shows the dyed box");
    assert_eq!(result.item.name(), "minecraft:red_shulker_box");
}
