//! `JukeboxBlock` + `JukeboxBlockEntity` + `JukeboxSongPlayer`
//! (`JukeboxBlock`, `JukeboxBlockEntity`, `JukeboxSongPlayer`,
//! `JukeboxSong`):
//! - insert (`JukeboxBlock.useItemOn` +
//!   `JukeboxPlayable.tryInsertIntoJukebox`): a
//!   `minecraft:jukebox_playable` stack is consumed one deep, `HAS_RECORD`
//!   flips, the song starts and level event 1010 carries the song's
//!   `minecraft:jukebox_song` registry id;
//! - eject (`JukeboxBlock.useWithoutItem` → `popOutTheItem`
//!   ): the record pops out as an `ItemEntity` and 1011 fires;
//! - the song timer (`JukeboxSongPlayer.tick`): the NOTE particle
//!   pulse every `PLAY_EVENT_INTERVAL_TICKS` (20) and the stop after
//!   `JukeboxSong.hasFinished` (length + 20);
//! - NBT save/load (`saveAdditional`/`loadAdditional`):
//!   `RecordItem` + `ticks_since_song_started`;
//! - break (`preRemoveSideEffects` + `setRemoved`).
//! NOT modelled (port-wide): redstone outputs (`JukeboxBlock`),
//! the `gameEvent` calls and `Stats.PLAY_RECORD`, and `setPlacedBy`'s
//! `BLOCK_ENTITY_DATA` restore.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::jukebox;
use mc_data::block::Block;
use mc_data::math::BlockPos;
use mc_data::item::Item;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "JukeBot";
/// `minecraft:music_disc_11` → `JukeboxSong` `minecraft:11`
/// (`length_in_seconds:71.0f` — 1420 ticks, `JukeboxSong`).
const DISC: &str = "music_disc_11";
const SONG: &str = "minecraft:11";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn named(name: &str) -> mc_data::block::BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: mc_data::block::BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn level_events(c: &FakeClient, event_type: i32) -> Vec<(BlockPos, i32)> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == event_type)
        .map(|e| (e.pos, e.data))
        .collect()
}

fn item_drops(srv: &TestServer, name: &str) -> i32 {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(*eid)?.data {
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.count),
            _ => None,
        })
        .sum()
}

fn record_drops(srv: &TestServer) -> i32 {
    item_drops(srv, "minecraft:music_disc_11")
}

/// Insert the disc through the real click path and return the fired 1010.
fn insert(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) -> (BlockPos, i32) {
    srv.give(N, DISC, 1);
    c.place(srv, pos, 1);
    // The 1010 is queued on the level and flushed by `LEVEL_EVENT_FLUSH` a
    // tick later.
    c.sync(srv, 2);
    let events = level_events(c, 1010);
    assert_eq!(events.len(), 1, "one 1010 play event, got {events:?}");
    events[0]
}

#[test]
fn insert_sets_has_record_consumes_the_disc_and_fires_1010() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));

    let (at, data) = insert(&mut srv, &mut c, pos);
    assert_eq!(at, pos, "1010 fires at the jukebox");
    let want = mc_data::synced::entry_id("minecraft:jukebox_song", SONG).expect("song id") as i32;
    assert_eq!(data, want, "1010 carries the jukebox_song registry id");

    // `consumeAndReturn(1, player)` (`JukeboxPlayable`).
    assert_eq!(srv.count_item(N, DISC), 0, "the disc is consumed");
    let world = &srv.server.overworld().world;
    let state = world.block_state(pos);
    assert_eq!(state.property("has_record"), Some("true"), "HAS_RECORD is set");
    let j = world.jukebox(pos).expect("jukebox BE");
    assert_eq!(j.item.item.name(), "minecraft:music_disc_11", "RecordItem slot holds the disc");
    assert!(j.player.is_playing(), "the song is playing");

    // A non-playable stack never inserts (`JukeboxPlayable`):
    // the loaded jukebox is `TRY_WITH_EMPTY_HAND` and the click ejects.
    let plays_before = level_events(&c, 1010).len();
    srv.give(N, "stone", 1);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 2);
    assert_eq!(
        level_events(&c, 1010).len(),
        plays_before,
        "a stone click on a loaded jukebox ejects instead of inserting"
    );
    assert_eq!(
        srv.server.overworld().world.block_state(pos).property("has_record"),
        Some("false"),
        "the stone click ejected the record"
    );
}

#[test]
fn empty_hand_eject_pops_the_record_fires_1011_and_drops_the_disc() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));
    insert(&mut srv, &mut c, pos);

    // The disc consumed left the hand empty — `useWithoutItem` ejects
    // (`JukeboxBlock`).
    c.place(&mut srv, pos, 1);
    assert_eq!(level_events(&c, 1011), vec![(pos, 0)], "1011 fires on eject");
    let world = &srv.server.overworld().world;
    assert_eq!(
        world.block_state(pos).property("has_record"),
        Some("false"),
        "HAS_RECORD clears"
    );
    assert!(world.jukebox(pos).expect("jukebox BE").item.is_empty(), "the slot is empty");
    c.sync(&mut srv, 2);
    assert_eq!(record_drops(&srv), 1, "the record pops out as one ItemEntity");
    assert_eq!(srv.count_item(N, DISC), 0, "the popped record is not back in the inventory");
}

#[test]
fn song_pulses_every_20_ticks_and_stops_at_length_plus_padding() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));
    insert(&mut srv, &mut c, pos);

    // `shouldEmitJukeboxPlayingEvent` (`JukeboxSongPlayer`) at
    // ticks 0 and 20 — the NOTE particle burst.
    let t0 = srv.server.overworld().world.jukebox(pos).expect("jukebox BE").player.ticks_since_song_started();
    c.sync(&mut srv, 25);
    assert!(
        c.seen_ids().contains(&wp::LevelParticles::ID),
        "the 20-tick music pulse sends NOTE particles"
    );
    let world = &srv.server.overworld().world;
    let j = world.jukebox(pos).expect("jukebox BE");
    assert_eq!(
        j.player.ticks_since_song_started() - t0,
        25,
        "the timer advanced one per tick"
    );

    // `JukeboxSong.hasFinished` (`JukeboxSong`): 1420 + 20 ticks
    // for `minecraft:11` (71 s).
    let song = jukebox::song(SONG).expect("song data");
    assert_eq!(song.length_in_ticks, 1420);
    assert!(!song.has_finished(1439), "one tick before the padding end is still playing");
    assert!(song.has_finished(1440), "length + 20 has finished");

    // Resume the song one tick before its end and watch the timer stop it
    // with 1011 (`JukeboxSongPlayer.tick`).
    srv.server
        .overworld_mut()
        .world
        .jukebox_mut(pos)
        .expect("jukebox BE")
        .player
        .set_song_without_playing(SONG, 1439);
    c.sync(&mut srv, 25);
    assert_eq!(level_events(&c, 1011), vec![(pos, 0)], "the finished song stops with 1011");
    let world = &srv.server.overworld().world;
    assert!(!world.jukebox(pos).expect("jukebox BE").player.is_playing(), "the song is gone");
}

#[test]
fn nbt_roundtrip_restores_the_record_and_song_timer() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));
    let world = &mut srv.server.overworld_mut().world;
    world.ensure_jukebox(pos);
    let item = Item::from_name("minecraft:music_disc_11").expect("disc");
    {
        let j = world.jukebox_mut(pos).expect("jukebox BE");
        j.set_the_item(ItemStack { item, count: 1, patch: Default::default() });
        for _ in 0..40 {
            j.player.tick();
        }
    }
    // `saveAdditional` (`JukeboxBlockEntity`) then a reload.
    let saved = world.jukebox(pos).expect("jukebox BE").clone();
    jukebox::persist(world, pos, &saved, "minecraft:jukebox");
    world.remove_jukebox(pos);
    world.ensure_jukebox(pos);
    let re = world.jukebox(pos).expect("reloaded jukebox BE");
    assert_eq!(re.item.item.name(), "minecraft:music_disc_11", "RecordItem survives");
    assert!(re.player.is_playing(), "the song resumes (`setSongWithoutPlaying`)");
    assert_eq!(
        re.player.ticks_since_song_started(),
        40,
        "ticks_since_song_started survives"
    );

    // `loadAdditional` drops a finished song.
    let mut tag = saved.to_nbt();
    tag.insert("ticks_since_song_started", mc_nbt::Tag::Long(1440));
    let gone = jukebox::Jukebox::from_nbt(&tag);
    assert!(!gone.player.is_playing(), "a finished song is not resumed");
}

#[test]
fn breaking_the_jukebox_pops_the_record_and_fires_1011() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));
    insert(&mut srv, &mut c, pos);

    // The section is already air when preRemoveSideEffects ejects the record,
    // so the jukebox state guard cannot overwrite it (LevelChunk,
    // JukeboxBlockEntity).
    c.dig(&mut srv, pos, 1);
    assert_eq!(name_at(&srv, pos), "minecraft:air", "the jukebox is gone");
    assert!(!level_events(&c, 1011).is_empty(), "1011 fires on removal");
    c.sync(&mut srv, 2);
    assert_eq!(record_drops(&srv), 1, "the record survives the break");
    assert_eq!(item_drops(&srv, "minecraft:jukebox"), 1, "one jukebox drops");
}

/// `BlockBehaviour.onExplosionHit` rolls block loot before `setBlockAndUpdate`
/// (`BlockBehaviour`); the block write ejects the record separately.
#[test]
fn exploding_the_jukebox_drops_one_jukebox_and_one_record() {
    use beichen_server::gameplay::entities;
    use beichen_server::level::LevelId;
    use mc_data::math::Vec3;
    use mc_rules::explosion::BlockInteraction;

    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));
    insert(&mut srv, &mut c, pos);
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(2.5, 201.5, 0.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Destroy,
    );
    assert_eq!(name_at(&srv, pos), "minecraft:air", "the blast removes the jukebox");
    srv.tick_n(1);
    assert_eq!(item_drops(&srv, "minecraft:jukebox"), 1, "one jukebox drops");
    assert_eq!(record_drops(&srv), 1, "one record drops");
}

/// `LevelChunk` skips the ejection for flag 256, but still
/// removes the block entity, firing `JukeboxBlockEntity`.
#[test]
fn silent_replacement_stops_the_jukebox_without_dropping_the_record() {
    use beichen_server::level::LevelId;
    use beichen_server::world::update::flags;

    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, pos, named("minecraft:jukebox"));
    insert(&mut srv, &mut c, pos);

    srv.server
        .set_block(
            LevelId::OVERWORLD,
            pos,
            named("minecraft:stone"),
            flags::UPDATE_CLIENTS | flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS,
        )
        .expect("the replacement writes");
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, pos), "minecraft:stone");
    assert_eq!(record_drops(&srv), 0, "ejection was skipped");
    assert_eq!(level_events(&c, 1011), vec![(pos, 0)], "setRemoved fired exactly once");
}
