//! `/summon` of the hanging family with a position and NBT: `SummonCommand.createEntity` loads the compound, then
//! `snapTo(pos)` (`SummonCommand`). For a block-attached entity that is `BlockAttachedEntity.setPos`
//! (`BlockAttachedEntity`): the attached cell becomes `BlockPos.containing(pos)`, and the box is then
//! recalculated from it (`HangingEntity.recalculateBoundingBox`, `HangingEntity`), so the stored position is
//! the box centre. `Facing` comes from the compound.

use beichen_player::entity::hanging::{box_of, center_of};
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

/// The first live entity matching `pred`, projected through `f` (the store data is not `Clone`).
fn first<T>(
    srv: &TestServer,
    pred: impl Fn(&EntData) -> bool,
    f: impl Fn(&EntData, mc_data::math::Vec3) -> T,
) -> Option<T> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && pred(&e.data))
        .map(|e| f(&e.data, e.pos))
}

#[test]
fn summoned_item_frame_takes_the_cell_of_its_position_and_its_facing() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("summon minecraft:item_frame 3.5 201.5 5.5 {Facing:4b,Item:{id:\"minecraft:apple\",count:1},ItemRotation:2b}");
    let (cell, facing, rotation, apple, centred) = first(
        &srv,
        |d| matches!(d, EntData::ItemFrame { glow: false, .. }),
        |d, pos| match d {
            EntData::ItemFrame { block_pos, facing, rotation, item, .. } => (
                *block_pos,
                *facing,
                *rotation,
                item.as_ref().is_some_and(|s| s.item.name() == "minecraft:apple"),
                pos == center_of(&box_of(d)),
            ),
            _ => unreachable!(),
        },
    )
    .expect("the frame is summoned");
    assert_eq!(cell, BlockPos::new(3, 201, 5), "the cell is BlockPos.containing(pos)");
    assert_eq!(facing, 4, "Facing from the compound (west)");
    assert_eq!(rotation, 2, "ItemRotation from the compound");
    assert!(apple, "Item from the compound");
    assert!(centred, "the stored position is the box centre (recalculateBoundingBox)");
}

#[test]
fn summoned_glow_item_frame_is_a_glow_frame_in_the_cell() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("summon minecraft:glow_item_frame 6.5 201.5 5.5 {Facing:3b}");
    let (cell, facing) = first(
        &srv,
        |d| matches!(d, EntData::ItemFrame { glow: true, .. }),
        |d, _| match d {
            EntData::ItemFrame { block_pos, facing, .. } => (*block_pos, *facing),
            _ => unreachable!(),
        },
    )
    .expect("the glow frame is summoned");
    assert_eq!(cell, BlockPos::new(6, 201, 5));
    assert_eq!(facing, 3, "Facing 3 (south) from the compound");
}

#[test]
fn summoned_painting_takes_the_cell_of_its_position() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("summon minecraft:painting 7.5 201.5 5.5 {facing:2b}");
    let (cell, facing, centred) = first(
        &srv,
        |d| matches!(d, EntData::Painting { .. }),
        |d, pos| match d {
            EntData::Painting { block_pos, facing, .. } => (*block_pos, *facing, pos == center_of(&box_of(d))),
            _ => unreachable!(),
        },
    )
    .expect("the painting is summoned");
    assert_eq!(cell, BlockPos::new(7, 201, 5), "the cell is BlockPos.containing(pos)");
    assert_eq!(facing, 2, "facing (2D legacy byte 2) is north");
    assert!(centred, "the stored position is the box centre");
}
