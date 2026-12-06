//! `InstrumentItem` (goat horns) and the two `SimpleWaterloggedBlock`s that had
//! no behaviour recorded: `MangroveRootsBlock` and `HeavyCoreBlock`.
//!
//! `InstrumentItem.use` (`InstrumentItem`) against the `Instrument`
//! registry: with an `instrument`
//! component present it starts the toot-horn use, plays the instrument's
//! `sound_event` at `range / 16` volume on `SoundSource.RECORDS` to everyone
//! EXCEPT the player (`play`), applies a
//! `floor(useDuration * 20)` cooldown and fires `GameEvent.INSTRUMENT_PLAY`.
//! Without the component it FAILs.
//!
//! `MangroveRootsBlock.updateShape` and `HeavyCoreBlock.updateShape`
//!  only reschedule the water tick when waterlogged; placement reads
//! the replaced fluid (`getStateForPlacement`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "HornP";
const OBS: &str = "HornObs";

/// The registry name of a `SoundEvent` holder (`Sound` and `SoundEntity` both carry one);
/// resolved through mc-data.
fn sound_name(sound: &mc_protocol::item::SoundEvent) -> String {
    match sound {
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1).unwrap_or("<unknown>").to_string()
        }
        mc_protocol::item::SoundEvent::Direct { name, .. } => name.to_string(),
    }
}

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let mut o = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    o.sync(&mut srv, 6);
    (srv, c, o)
}

#[test]
fn a_goat_horn_plays_its_instrument_sound_and_takes_a_cooldown() {
    let (mut srv, mut c, mut o) = boot();
    let eid = srv.eid(N);
    srv.give(N, "goat_horn", 1);
    c.until(&mut srv, "horn in the mirror", 300, |c| c.inv_count("goat_horn") == 1);
    c.hold(&mut srv, "goat_horn");
    o.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);

    // `InstrumentItem.play` (`InstrumentItem`) → `Level.playSound(player, player, …)`: the
    // player is the SOURCE entity, so vanilla sends `ClientboundSoundEntityPacket` (`Level`,
    // `ServerLevel.playSeededSound`, `ServerLevel`) carrying the player's id, not a
    // positional `ClientboundSoundPacket`. A fresh `minecraft:goat_horn` ships
    // `instrument:"minecraft:ponder_goat_horn"` (`items.json`), whose sound is `item.goat_horn.sound.0`
    // with range 256.
    let horns: Vec<wp::SoundEntity> = o.all::<wp::SoundEntity>();
    let horn = horns
        .iter()
        .find(|s| sound_name(&s.sound) == "minecraft:item.goat_horn.sound.0")
        .unwrap_or_else(|| panic!("the observer hears the horn: {horns:?}"));
    assert_eq!(horn.entity_id, eid, "the horn's source entity is the player");
    // `SoundSource.RECORDS` (ordinal 2) and `range/16` = 16.
    assert_eq!(horn.source, 2, "RECORDS source");
    assert!((horn.volume - 16.0).abs() < 1e-3, "volume = range/16 = 16, got {}", horn.volume);
    assert!((horn.pitch - 1.0).abs() < 1e-3, "pitch 1.0");
    assert!(
        o.all::<wp::Sound>().iter().all(|s| sound_name(&s.sound) != "minecraft:item.goat_horn.sound.0"),
        "the horn is entity-sourced, not a positional sound"
    );
    // `playSound(player, …)` excludes the player itself.
    assert!(
        !c.all::<wp::SoundEntity>()
            .iter()
            .any(|s| sound_name(&s.sound) == "minecraft:item.goat_horn.sound.0"),
        "the player's own client plays its horn; the server sends it to the others only"
    );

    // The use started (TOOT_HORN animation is a 140-tick use) and the cooldown
    // `floor(7.0 * 20)` = 140 was applied on the item's group.
    assert!(srv.player(N).use_item_stack.is_some(), "the horn starts a use");
    c.sync(&mut srv, 4);
    let cd = c.all::<wp::Cooldown>();
    assert_eq!(cd.len(), 1, "one cooldown: {cd:?}");
    assert_eq!(cd[0].group.to_string(), "minecraft:goat_horn");
    assert_eq!(cd[0].duration_ticks, 140, "useDuration 7.0 s -> 140 ticks");
    let _ = eid;
}

#[test]
fn only_the_goat_horn_takes_the_instrument_path() {
    // `InstrumentItem.use` returns FAIL for a stack with no `instrument`
    // component (`InstrumentItem`). The only `InstrumentItem` is the
    // goat horn, and its shipped default always carries one
    // (`items.json`: `instrument:"minecraft:ponder_goat_horn"`), so the negative
    // case is a plain item: it must not play any horn sound or take the
    // 140-tick cooldown.
    let (mut srv, mut c, mut o) = boot();
    srv.give(N, "stick", 1);
    c.until(&mut srv, "stick in the mirror", 300, |c| c.inv_count("stick") == 1);
    c.hold(&mut srv, "stick");
    o.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    o.sync(&mut srv, 4);
    assert!(
        !o.all::<wp::Sound>()
            .iter()
            .any(|s| sound_name(&s.sound).starts_with("minecraft:item.goat_horn.sound.")),
        "a non-instrument item plays no horn sound"
    );
    assert!(
        !c.all::<wp::Cooldown>()
            .iter()
            .any(|cd| cd.group.to_string() == "minecraft:goat_horn"),
        "and takes no goat_horn cooldown"
    );
}

// ---------------------------------------------------------------------------
// Waterlogged blocks
// ---------------------------------------------------------------------------

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn water_tick_scheduled(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server
        .overworld()
        .world_ticks
        .fluids
        .has_scheduled(pos, beichen_world::fluid::FluidKind::WATER)
}

fn place_in_water(srv: &mut TestServer, c: &mut FakeClient, item: &str, at: BlockPos) -> BlockPos {
    // A stone shelf at `at`, a water source above it, then place onto the shelf's
    // top face so the waterlogged cell is the one the block lands in.
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", at.x, at.y, at.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:water", at.x, at.y + 1, at.z));
    srv.give(N, item, 8);
    c.hold(srv, item);
    c.sync(srv, 2);
    c.place(srv, at, 1);
    c.sync(srv, 4);
    BlockPos::new(at.x, at.y + 1, at.z)
}

#[test]
fn mangrove_roots_and_heavy_core_waterlog_on_placement_and_retick() {
    let (mut srv, mut c, _o) = boot();

    for (item, name, x) in [
        ("mangrove_roots", "minecraft:mangrove_roots", 4),
        ("heavy_core", "minecraft:heavy_core", 8),
    ] {
        let wet = place_in_water(&mut srv, &mut c, item, BlockPos::new(x, 200, 0));
        let st = state_at(&srv, wet);
        assert_eq!(st.block().name(), name, "{item} placed into the water cell");
        assert_eq!(st.property("waterlogged"), Some("true"), "{item} waterlogs on placement");
        assert!(st.physics().waterlogged, "{item} carries the water fluid");

        // A dry placement stays unwaterlogged (`getStateForPlacement`).
        let dry_at = BlockPos::new(x + 20, 200, 0);
        srv.cmd(&format!("setblock {} {} {} minecraft:stone", dry_at.x, dry_at.y, dry_at.z));
        c.sync(&mut srv, 2);
        srv.give(N, item, 8);
        c.hold(&mut srv, item);
        c.place(&mut srv, dry_at, 1);
        c.sync(&mut srv, 4);
        let dry = state_at(&srv, BlockPos::new(dry_at.x, dry_at.y + 1, dry_at.z));
        assert_eq!(dry.block().name(), name);
        assert_eq!(dry.property("waterlogged"), Some("false"), "{item} stays dry out of water");

        // `updateShape`: a waterlogged cell schedules the water tick
        // (`MangroveRootsBlock`, `HeavyCoreBlock`).
        // Drain the queue and call the shape update directly, so the assertion
        // does not race a live neighbour update that already fired.
        srv.server
            .overworld_mut()
            .world_ticks
            .fluids
            .clear_area(wet, wet);
        assert!(!water_tick_scheduled(&srv, wet), "tick queue drained for {item}");
        let level = srv.server.overworld().id;
        let east = state_at(&srv, BlockPos::new(wet.x + 1, wet.y, wet.z));
        let next = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            wet,
            st,
            beichen_world::blocks::dir::EAST,
            BlockPos::new(wet.x + 1, wet.y, wet.z),
            east,
        );
        assert_eq!(next.block().name(), name, "{item} lateral update keeps the block");
        assert!(
            water_tick_scheduled(&srv, wet),
            "{item} reschedules its water tick while waterlogged"
        );
    }
}
