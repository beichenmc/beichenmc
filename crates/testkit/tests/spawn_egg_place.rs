//! `SpawnEggItem.useOn` (`SpawnEggItem`): an egg on a block that has no collision shape spawns in the clicked
//! cell, otherwise beside the clicked face (one block up for the top face), via `EntityType.spawn` with
//! `SPAWN_ITEM_USE`; one egg is consumed in survival. `SpawnEggItem.use`: an egg used on a water source
//! spawns in the fluid cell.

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::ambient::tick_ambient;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "EggPlaceBot";
/// `SoundSource.NEUTRAL` ordinal (`SoundSource`): the `Entity.getSoundSource()` default an animal keeps.
const NEUTRAL: i32 = 6;

fn villagers(srv: &TestServer) -> Vec<(f64, f64, f64)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:villager")
        .map(|e| (e.pos.x, e.pos.y, e.pos.z))
        .collect()
}

/// The held egg stack count (`0` when the hand is empty).
fn held_count(srv: &TestServer) -> i32 {
    let p = srv.server.players.players.get(&srv.eid(N)).expect("player");
    let flat = 36 + p.inventory.selected as usize;
    p.inventory.slots[flat].0.as_ref().map(|s| s.count).unwrap_or(0)
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("clear {N}"));
    (srv, c)
}

#[test]
fn a_spawn_egg_on_a_block_spawns_the_mob_above_the_clicked_face_and_is_consumed() {
    let (mut srv, mut c) = boot();
    srv.give(N, "villager_spawn_egg", 2);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "villager_spawn_egg");
    c.sync(&mut srv, 2);
    let before = villagers(&srv).len();
    // The platform's top stone is at y 200; the top face spawns one cell up, at (0, 201, 0).
    c.place(&mut srv, BlockPos::new(0, 200, 0), 1);
    c.sync(&mut srv, 2);
    let spawned: Vec<_> = villagers(&srv);
    assert_eq!(spawned.len(), before + 1, "one villager spawned on the placed egg");
    let (x, y, z) = *spawned.last().expect("a villager");
    // The villager's brain may start a stroll in the two ticks after the spawn (about 1 in 30 runs it has
    // walked 1/16 of a block diagonally), so the check only tells this cell from its neighbours.
    assert!((x - 0.5).abs() < 0.25 && (z - 0.5).abs() < 0.25, "in the cell (0, 201, 0): ({x}, {y}, {z})");
    assert!((y - (201.0 + 0.975)).abs() < 0.01, "feet at y 201 (the cell above the face), centre at the half height: {y}");
    assert_eq!(held_count(&srv), 1, "survival: one egg is consumed of two");
}

#[test]
fn a_spawn_egg_used_on_water_spawns_in_the_fluid_cell() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 0 201 0 minecraft:water");
    srv.give(N, "villager_spawn_egg", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "villager_spawn_egg");
    c.sync(&mut srv, 2);
    srv.tp(N, 0.5, 203.0, 0.5);
    // `UseItem` carries the client's own rotation (`handleUseItem` applies it), and
    // `/tp` without a rotation keeps it (relative 0, 0), so the client itself looks
    // straight down at the water cell; a server-side `x_rot` alone never reaches it.
    c.look_at(&mut srv, Vec3::new(0.5, 201.5, 0.5));
    let before = villagers(&srv).len();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    let spawned = villagers(&srv);
    assert_eq!(spawned.len(), before + 1, "the egg on the water source spawns a villager");
    assert_eq!(held_count(&srv), 0, "the single egg is consumed");
}

// ---------------------------------------------------------------------------
// `EntityType.spawn` ends with `mob.playAmbientSound()` (`EntityType`) — the very same
// `Mob.playAmbientSound` (`Mob`) a ticking mob runs: `makeSound(getAmbientSound())`, i.e.
// `playSound(sound, getSoundVolume(), getVoicePitch())` (`LivingEntity`). So an egg's ambient
// carries the type's own volume (a cow's 0.4, `AbstractCow`) and the mob's `getVoicePitch`
// (`LivingEntity`: `(nextFloat() - nextFloat()) * 0.2 + base` on `Entity.random`, 1.5 base while
// `isBaby()`), never a fixed 1.0/1.0.
// ---------------------------------------------------------------------------

/// `getVoicePitch` packets named `name` this client heard.
fn sounds_named(c: &FakeClient, name: &str) -> Vec<wp::Sound> {
    let wanted = mc_protocol::item::SoundEvent::named(name);
    c.all::<wp::Sound>().into_iter().filter(|s| s.sound == wanted).collect()
}

/// Stamp the held slot-0 stack's `entity_data` component (`TypedEntityData`). `EntityType.create`'s post-spawn
/// processor loads it after `finalizeSpawn` (`EntityType`), so it wins over the rolled age/`Silent`.
fn stamp_held_entity_data(srv: &mut TestServer, entity: &str, tag: mc_nbt::Compound) {
    use mc_protocol::item::DataComponent;
    let entity_type = mc_data::registry::protocol_id("minecraft:entity_type", entity).expect("entity type id");
    let p = srv.player_mut(N);
    let flat = 36 + p.inventory.selected as usize;
    let stack = p.inventory.slots[flat].0.as_mut().expect("the held egg");
    stack.patch.set_named("entity_data", DataComponent::EntityData { entity_type, tag });
}

/// Give, hold and use one spawn egg on the platform's top face, optionally stamping its `entity_data`, and
/// return the eid of the mob it spawned (the one `type_name` eid that was not there before the use).
fn spawn_egg_mob(
    srv: &mut TestServer,
    c: &mut FakeClient,
    egg: &str,
    kind: &str,
    type_name: &str,
    tag: Option<mc_nbt::Compound>,
) -> i32 {
    srv.give(N, egg, 1);
    c.sync(srv, 4);
    c.hold(srv, egg);
    c.sync(srv, 2);
    if let Some(tag) = tag {
        stamp_held_entity_data(srv, kind, tag);
    }
    let before = srv.eids_of(type_name);
    c.place(srv, BlockPos::new(0, 200, 0), 1);
    c.sync(srv, 2);
    let new: Vec<i32> = srv.eids_of(type_name).into_iter().filter(|e| !before.contains(e)).collect();
    assert_eq!(new.len(), 1, "the {egg} spawned exactly one {type_name}: {new:?}");
    new[0]
}

/// Is `pitch` one `getVoicePitch` draw of some per-entity stream? `setup_platform` pins `Entity.random` to
/// `GameRng::stream(rng_base, index)` (`entities::entity_random_stream`), so a `makeSound` pitch sits at a
/// consecutive draw pair of one stream, scaled by the type's override (`Bat` ×0.95, else 1). The stream index
/// is not observable from the test and the spawn may have taken a few draws first, so the scan covers both; a
/// fixed, reused or unscaled pitch matches no pair.
fn voice_pitch_matches_stream(srv: &TestServer, pitch: f32, base: f32, scale: f32) -> bool {
    let rng_base = srv.server.rng_base();
    (0..20_000u64).any(|index| {
        (0..=8).any(|offset| {
            let mut rng = mc_random::GameRng::stream(rng_base, index);
            for _ in 0..offset {
                rng.next_f32();
            }
            ((rng.next_f32() - rng.next_f32()) * 0.2 + base) * scale == pitch
        })
    })
}

/// The mob's own `Entity.random` (`NonPlayerEntity.random`) snapshot.
fn entity_random(srv: &TestServer, eid: i32) -> mc_random::GameRng {
    srv.server.entity_of(eid).expect("the mob").random.clone()
}

#[test]
fn a_spawn_egg_ambient_is_a_make_sound_at_the_mobs_voice_pitch() {
    let (mut srv, mut c) = boot();
    // `Age:0` pins an adult: without `entity_data`, `AgeableMob.finalizeSpawn` (`AgeableMob`) rolls
    // the 5% baby from a null group data.
    let mut tag = mc_nbt::Compound::new();
    tag.insert("Age", mc_nbt::Tag::Int(0));
    spawn_egg_mob(&mut srv, &mut c, "cow_spawn_egg", "minecraft:cow", "minecraft:cow", Some(tag));
    let ambient = sounds_named(&c, "minecraft:entity.cow.ambient").pop().expect("the egg's playAmbientSound is heard");
    assert_eq!(ambient.source, NEUTRAL, "Entity.getSoundSource for an Animal is NEUTRAL");
    assert!((ambient.volume - 0.4).abs() < 1e-6, "makeSound passes getSoundVolume(), a cow's 0.4: got {}", ambient.volume);
    assert!((ambient.pitch - 1.0).abs() <= 0.2 + 1e-6, "an adult getVoicePitch stays within 1.0 +/- 0.2: got {}", ambient.pitch);
    assert!(
        voice_pitch_matches_stream(&srv, ambient.pitch, 1.0, 1.0),
        "the ambient pitch must be the mob's own getVoicePitch draw: got {}",
        ambient.pitch
    );
}

#[test]
fn a_baby_spawn_egg_ambient_uses_the_baby_voice_pitch() {
    let (mut srv, mut c) = boot();
    let mut tag = mc_nbt::Compound::new();
    tag.insert("Age", mc_nbt::Tag::Int(-24000));
    spawn_egg_mob(&mut srv, &mut c, "cow_spawn_egg", "minecraft:cow", "minecraft:cow", Some(tag));
    let ambient = sounds_named(&c, "minecraft:entity.cow.ambient").pop().expect("the baby's playAmbientSound is heard");
    assert!(
        (ambient.pitch - 1.5).abs() <= 0.2 + 1e-6,
        "a baby getVoicePitch uses the 1.5 base (`LivingEntity`): got {}",
        ambient.pitch
    );
    assert!(
        voice_pitch_matches_stream(&srv, ambient.pitch, 1.5, 1.0),
        "the baby's ambient pitch must be its own getVoicePitch draw: got {}",
        ambient.pitch
    );
}

#[test]
fn a_silent_spawn_egg_mob_sends_no_ambient_sound() {
    let (mut srv, mut c) = boot();
    let mut tag = mc_nbt::Compound::new();
    tag.insert("Age", mc_nbt::Tag::Int(0));
    tag.insert("Silent", mc_nbt::Tag::Byte(1));
    let eid = spawn_egg_mob(&mut srv, &mut c, "cow_spawn_egg", "minecraft:cow", "minecraft:cow", Some(tag));
    assert!(srv.server.entity_of(eid).expect("the cow").silent, "entity_data Silent:1b reached the mob");
    assert!(
        sounds_named(&c, "minecraft:entity.cow.ambient").is_empty(),
        "Entity.playSound (`Entity`) sends nothing while isSilent()"
    );
}

/// Set the mob's `ambientSoundTime` counter.
fn set_ambient_counter(srv: &mut TestServer, eid: i32, value: i32) {
    match &mut srv.server.entity_of_mut(eid).expect("the mob").data {
        EntData::Mob(m) => m.ambient_sound_time = value,
        _ => panic!("not a mob"),
    }
}

/// `Mob.baseTick`'s ambient roll outside the tick loop: raise `ambientSoundTime` so the
/// `nextInt(1000)` roll cannot fail, run [`tick_ambient`], and return the mob's `Entity.random`
/// snapshots before and after the call plus the sound packets it sent. No tick runs between the
/// call and the second snapshot, so the difference is exactly the roll's draws.
fn forced_ambient(
    srv: &mut TestServer,
    c: &mut FakeClient,
    eid: i32,
    sound: &str,
) -> (mc_random::GameRng, mc_random::GameRng, Vec<wp::Sound>) {
    set_ambient_counter(srv, eid, 5000);
    let before = entity_random(srv, eid);
    let heard = sounds_named(c, sound).len();
    tick_ambient(&mut srv.server, eid);
    let after = entity_random(srv, eid);
    c.sync(srv, 1);
    let mut sent = sounds_named(c, sound);
    (before, after, sent.split_off(heard))
}

/// The roll drew exactly `pitch_draws` f32s after its `nextInt(1000)` (`makeSound` draws none for a
/// happy ghast, and an overridden `playAmbientSound` may never reach it).
fn assert_roll_draws(before: &mc_random::GameRng, after: &mc_random::GameRng, pitch_draws: usize) {
    let mut predicted = before.clone();
    predicted.next_int(1000);
    for _ in 0..pitch_draws {
        predicted.next_f32();
    }
    let (mut a, mut b) = (predicted, after.clone());
    assert!(
        (0..4).all(|_| a.next_f32() == b.next_f32()),
        "the ambient must take exactly {pitch_draws} pitch f32 draw(s) after the roll"
    );
}

/// Replay an exact sequence of RNG operations (including `nextInt` rejection behavior) and require
/// the mob's post-call stream to continue it exactly.
fn assert_random_after(before: &mc_random::GameRng, after: &mc_random::GameRng, advance: impl FnOnce(&mut mc_random::GameRng)) {
    let mut predicted = before.clone();
    advance(&mut predicted);
    let (mut a, mut b) = (predicted, after.clone());
    assert!((0..4).all(|_| a.next_f32() == b.next_f32()), "the entity random advanced by exactly the replayed operations");
}

/// The pitch the roll sends for `base`/`scale`, computed from the pre-roll snapshot.
fn expected_pitch(before: &mc_random::GameRng, base: f32, scale: f32) -> f32 {
    let mut rng = before.clone();
    rng.next_int(1000);
    ((rng.next_f32() - rng.next_f32()) * 0.2 + base) * scale
}

fn set_bat_resting(srv: &mut TestServer, eid: i32, resting: bool) {
    let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("the bat").data else { panic!("not a mob") };
    if let MobVariant::Bat { resting: current } = &mut m.variant {
        *current = resting;
    }
}

/// The port's factory default stays awake; an awake bat always gets `BAT_AMBIENT` with no
/// `nextInt(4)` (`Bat` short-circuits while awake). `Bat.getVoicePitch` is the base
/// pair `* 0.95` (`Bat`) and `getSoundVolume` is 0.1 (`Bat`).
#[test]
fn a_bat_factory_defaults_awake_and_awake_ambient_draws_no_next_int() {
    let MobData { variant: MobVariant::Bat { resting }, .. } = MobData::new("minecraft:bat").expect("bat") else {
        panic!("not a bat");
    };
    assert!(!resting, "the port factory keeps its awake default");
    let (mut srv, mut c) = boot();
    let eid = spawn_egg_mob(&mut srv, &mut c, "bat_spawn_egg", "minecraft:bat", "minecraft:bat", None);
    let at_spawn = sounds_named(&c, "minecraft:entity.bat.ambient").pop().expect("an awake bat always chirps");
    assert!((at_spawn.volume - 0.1).abs() < 1e-6, "Bat.getSoundVolume is 0.1: got {}", at_spawn.volume);
    set_bat_resting(&mut srv, eid, false);
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.bat.ambient");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 2);
    assert_eq!(sent[0].pitch, expected_pitch(&before, 1.0, 0.95));
}

/// An NBT-loaded resting bat (`{BatFlagsb}`) keeps `Bat.getAmbientSound`'s `nextInt(4)` branch:
/// null on three rolls in four, chirp on one (`Bat`). The resting spawn/wake behavior
/// itself is a separate open slice.
#[test]
fn a_summoned_resting_bat_ambient_uses_next_int_4() {
    let (mut srv, mut c) = boot();
    let before_ids = srv.eids_of("minecraft:bat");
    srv.cmd("summon minecraft:bat 2.5 201.0 2.5 {BatFlags:1b}");
    let new: Vec<i32> = srv.eids_of("minecraft:bat").into_iter().filter(|e| !before_ids.contains(e)).collect();
    assert_eq!(new.len(), 1);
    let eid = new[0];
    set_bat_resting(&mut srv, eid, true);
    srv.server.entity_of_mut(eid).expect("the bat").random = mc_random::GameRng::from_seed(seed_for_int_roll(4, false));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.bat.ambient");
    assert!(sent.is_empty(), "nextInt(4) != 0 makes a resting bat silent");
    assert_random_after(&before, &after, |rng| {
        rng.next_int(1000);
        rng.next_int(4);
    });

    set_bat_resting(&mut srv, eid, true);
    srv.server.entity_of_mut(eid).expect("the bat").random = mc_random::GameRng::from_seed(seed_for_int_roll(4, true));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.bat.ambient");
    assert_eq!(sent.len(), 1, "nextInt(4) == 0 lets a resting bat chirp");
    assert_random_after(&before, &after, |rng| {
        rng.next_int(1000);
        rng.next_int(4);
        rng.next_f32();
        rng.next_f32();
    });
    let mut rng = before.clone();
    rng.next_int(1000);
    rng.next_int(4);
    let expected = ((rng.next_f32() - rng.next_f32()) * 0.2 + 1.0) * 0.95;
    assert_eq!(sent[0].pitch, expected);
}

/// `ZombieVillager.getVoicePitch` (`ZombieVillager`): the baby pair's base is `2.0`.
#[test]
fn a_baby_zombie_villager_spawn_egg_uses_the_2_0_pitch_base() {
    let (mut srv, mut c) = boot();
    let mut tag = mc_nbt::Compound::new();
    tag.insert("IsBaby", mc_nbt::Tag::Byte(1));
    let eid = spawn_egg_mob(&mut srv, &mut c, "zombie_villager_spawn_egg", "minecraft:zombie_villager", "minecraft:zombie_villager", Some(tag));
    let at_spawn = sounds_named(&c, "minecraft:entity.zombie_villager.ambient").pop().expect("the zombie villager's ambient");
    assert!(
        (1.8 - 1e-6..=2.2 + 1e-6).contains(&at_spawn.pitch),
        "a baby zombie villager draws on the 2.0 base: got {}",
        at_spawn.pitch
    );
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.zombie_villager.ambient");
    assert_eq!(sent.len(), 1, "the forced roll sends the zombie villager's ambient");
    assert_roll_draws(&before, &after, 2);
    assert_eq!(sent[0].pitch, expected_pitch(&before, 2.0, 1.0), "the baby base is 2.0");
}

/// `AgeableMob.isBaby()` is `canBeABaby() && age < 0` (`AgeableMob`), and `Frog.canBeABaby()`
/// is false (`Frog`): a group-rolled frog (age -24000) still uses the adult `getVoicePitch`.
#[test]
fn a_group_rolled_frog_spawn_egg_uses_the_adult_pitch() {
    let (mut srv, mut c) = boot();
    let mut tag = mc_nbt::Compound::new();
    tag.insert("Age", mc_nbt::Tag::Int(-24000));
    let eid = spawn_egg_mob(&mut srv, &mut c, "frog_spawn_egg", "minecraft:frog", "minecraft:frog", Some(tag));
    let age = match &srv.server.entity_of(eid).expect("the frog").data {
        EntData::Mob(m) => m.age,
        _ => panic!("the egg spawned a mob"),
    };
    assert!(age < 0, "the group spawn's baby age is on the mob: {age}");
    let at_spawn = sounds_named(&c, "minecraft:entity.frog.ambient").pop().expect("the frog's ambient");
    assert!(
        (0.8 - 1e-6..=1.2 + 1e-6).contains(&at_spawn.pitch),
        "Frog.canBeABaby() vetoes the 1.5 branch: got {}",
        at_spawn.pitch
    );
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.frog.ambient");
    assert_eq!(sent.len(), 1, "the forced roll sends the frog's ambient");
    assert_roll_draws(&before, &after, 2);
    assert_eq!(sent[0].pitch, expected_pitch(&before, 1.0, 1.0), "the adult 1.0 base, not the 1.5 one");
}

/// `Breeze.playAmbientSound` (`Breeze`) calls `level().playLocalSound(this, …)`, whose server
/// body is empty (`Level`): no sound and no `getVoicePitch` draw.
#[test]
fn a_breeze_spawn_egg_is_silent_and_draws_nothing() {
    let (mut srv, mut c) = boot();
    let eid = spawn_egg_mob(&mut srv, &mut c, "breeze_spawn_egg", "minecraft:breeze", "minecraft:breeze", None);
    assert!(
        sounds_named(&c, "minecraft:entity.breeze.idle_air").is_empty()
            && sounds_named(&c, "minecraft:entity.breeze.idle_ground").is_empty(),
        "the server never sends a breeze ambient"
    );
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.breeze.idle_air");
    assert!(sent.is_empty(), "the server never sends a breeze ambient");
    assert_roll_draws(&before, &after, 0);
}

/// `Shulker.playAmbientSound` (`Shulker`) returns while `isClosed()`
/// (`getRawPeekAmount() == 0`), which a freshly spawned shulker is.
#[test]
fn a_closed_shulker_spawn_egg_plays_no_ambient() {
    let (mut srv, mut c) = boot();
    let eid = spawn_egg_mob(&mut srv, &mut c, "shulker_spawn_egg", "minecraft:shulker", "minecraft:shulker", None);
    assert!(sounds_named(&c, "minecraft:entity.shulker.ambient").is_empty(), "a closed shulker is silent");
    // The AI opens the lid while it has a target (`SetShulkerPeek`); the egg's own ambient above ran
    // before any tick, on the spawn-time `peek == 0`. Pin that closed state for the forced roll.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("the shulker").data
        && let MobVariant::Shulker { peek, .. } = &mut m.variant
    {
        *peek = 0;
    }
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.shulker.ambient");
    assert!(sent.is_empty(), "the closed override sends nothing");
    assert_roll_draws(&before, &after, 0);
}

/// `Turtle.getAmbientSound` (`Turtle`) needs `!isInWater() && onGround() && !isBaby()`, and a
/// freshly spawned turtle is not on the ground: `makeSound(null)` sends nothing and draws nothing.
#[test]
fn a_turtle_spawn_egg_plays_no_ambient_before_it_lands() {
    let (mut srv, mut c) = boot();
    spawn_egg_mob(&mut srv, &mut c, "turtle_spawn_egg", "minecraft:turtle", "minecraft:turtle", None);
    assert!(
        sounds_named(&c, "minecraft:entity.turtle.ambient_land").is_empty(),
        "Turtle.getAmbientSound is null off the ground"
    );
}

/// `HappyGhast.getVoicePitch` (`HappyGhast`) is a constant `1.0` with **no draws**;
/// `getSoundVolume` is `4.0` for an adult (`HappyGhast`).
#[test]
fn a_happy_ghast_spawn_egg_ambient_is_a_constant_pitch_with_no_draws() {
    let (mut srv, mut c) = boot();
    let mut tag = mc_nbt::Compound::new();
    tag.insert("Age", mc_nbt::Tag::Int(0));
    let eid = spawn_egg_mob(&mut srv, &mut c, "happy_ghast_spawn_egg", "minecraft:happy_ghast", "minecraft:happy_ghast", Some(tag));
    let at_spawn = sounds_named(&c, "minecraft:entity.happy_ghast.ambient").pop().expect("the happy ghast's ambient");
    assert_eq!(at_spawn.pitch, 1.0, "HappyGhast.getVoicePitch is a constant");
    assert!((at_spawn.volume - 4.0).abs() < 1e-6, "an adult HappyGhast.getSoundVolume is 4.0: got {}", at_spawn.volume);
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.happy_ghast.ambient");
    assert_eq!(sent.len(), 1, "the forced roll sends the happy ghast's ambient");
    assert_roll_draws(&before, &after, 0);
    assert_eq!(sent[0].pitch, 1.0);
}

/// `HappyGhast` inherits `Animal.getAmbientSoundInterval` = 120 (`Animal`) and
/// multiplies it by 6 while `isVehicle()` (`HappyGhast`).
#[test]
fn a_happy_ghast_ambient_interval_is_120_or_720_with_a_passenger() {
    let (mut srv, mut c) = boot();
    let mut tag = mc_nbt::Compound::new();
    tag.insert("Age", mc_nbt::Tag::Int(0));
    let eid = spawn_egg_mob(&mut srv, &mut c, "happy_ghast_spawn_egg", "minecraft:happy_ghast", "minecraft:happy_ghast", Some(tag));
    set_ambient_counter(&mut srv, eid, 5000);
    tick_ambient(&mut srv.server, eid);
    let counter = |srv: &TestServer| match &srv.server.entity_of(eid).expect("the happy ghast").data {
        EntData::Mob(m) => m.ambient_sound_time,
        _ => panic!("not a mob"),
    };
    assert_eq!(counter(&srv), -120, "an unridden happy ghast uses Animal's 120 ticks");
    let player = srv.eid(N);
    assert!(beichen_server::gameplay::passengers::mount(&mut srv.server, player, eid));
    assert!(!srv.server.entity_of(eid).expect("the happy ghast").passengers.is_empty(), "the bot is aboard");
    set_ambient_counter(&mut srv, eid, 5000);
    tick_ambient(&mut srv.server, eid);
    assert_eq!(counter(&srv), -720, "a ridden happy ghast multiplies Animal's interval by 6");
}

/// A seed whose first two fox `getAmbientSound` rolls have the requested screech outcomes, after
/// the forced ambient's `nextInt(1000)` roll.
fn fox_seed(first_screech: bool, second_screech: bool) -> u64 {
    (0..100_000u64)
        .find(|seed| {
            let mut rng = mc_random::GameRng::from_seed(*seed);
            rng.next_int(1000);
            (rng.next_f32() < 0.1) == first_screech && (rng.next_f32() < 0.1) == second_screech
        })
        .expect("a seed with the requested fox rolls")
}

/// `Fox.playAmbientSound` (`Fox`) evaluates `getAmbientSound()` once itself. When that
/// is not `FOX_SCREECH`, `super.playAmbientSound()` evaluates it again: a second night roll and a
/// possible screech, this time through `makeSound` at the default volume 1.0.
#[test]
fn a_fox_ambient_evaluates_get_ambient_sound_twice_and_a_second_screech_uses_volume_1() {
    let (mut srv, mut c) = boot();
    let eid = spawn_egg_mob(&mut srv, &mut c, "fox_spawn_egg", "minecraft:fox", "minecraft:fox", None);
    // Spectators do not suppress the fox screech, but still receive its positional sound.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    srv.cmd("time set 18000");

    // First evaluation screeches: the override's literal 2.0 volume and no second evaluation.
    srv.server.entity_of_mut(eid).expect("the fox").random = mc_random::GameRng::from_seed(fox_seed(true, false));
    c.clear_journal();
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.fox.screech");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].volume, 2.0, "the first screech uses Fox.playAmbientSound's literal 2.0");
    assert_roll_draws(&before, &after, 3);

    // First evaluation is the ordinary ambient; the second screeches. That second result goes
    // through `super.playAmbientSound()` → `makeSound`, so its volume is `getSoundVolume()` = 1.0.
    srv.server.entity_of_mut(eid).expect("the fox").random = mc_random::GameRng::from_seed(fox_seed(false, true));
    c.clear_journal();
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.fox.screech");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].volume, 1.0, "the second screech is makeSound at the default volume");
    assert_roll_draws(&before, &after, 4);
}

/// A seed whose first `nextInt(bound)` after the forced ambient's `nextInt(1000)` is (or is not) zero.
fn seed_for_int_roll(bound: i32, zero: bool) -> u64 {
    (0..100_000u64)
        .find(|seed| {
            let mut rng = mc_random::GameRng::from_seed(*seed);
            rng.next_int(1000);
            (rng.next_int(bound) == 0) == zero
        })
        .expect("a seed with the requested integer roll")
}

/// `Cat.getAmbientSound` (`Cat`): stray when untamed; purr while a tame cat is in
/// love; otherwise one `nextInt(4)` chooses purreow (zero) or the ordinary ambient.
#[test]
fn a_cat_ambient_uses_its_tame_love_and_next_int_4_branches() {
    let (mut srv, mut c) = boot();
    let eid = spawn_egg_mob(&mut srv, &mut c, "cat_spawn_egg", "minecraft:cat", "minecraft:cat", None);
    let set_state = |srv: &mut TestServer, tame: bool, in_love: i32| {
        let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("the cat").data else { panic!("not a mob") };
        if let MobVariant::Cat { tame: is_tame, sound_variant, .. } = &mut m.variant {
            *is_tame = tame;
            *sound_variant = None;
        }
        m.in_love = in_love;
    };
    set_state(&mut srv, false, 0);
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.cat.stray_ambient");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 2);

    set_state(&mut srv, true, 10);
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.cat.purr");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 2);

    set_state(&mut srv, true, 0);
    srv.server.entity_of_mut(eid).expect("the cat").random = mc_random::GameRng::from_seed(seed_for_int_roll(4, true));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.cat.purreow");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 3);

    srv.server.entity_of_mut(eid).expect("the cat").random = mc_random::GameRng::from_seed(seed_for_int_roll(4, false));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.cat.ambient");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 3);
}

/// `Wolf.getAmbientSound` (`Wolf`): growl while angry (no roll); otherwise one
/// `nextInt(3)` chooses whine for a hurt tame wolf, pant for any other wolf, or the ambient.
#[test]
fn a_wolf_ambient_uses_anger_health_and_next_int_3_branches() {
    let (mut srv, mut c) = boot();
    let eid = spawn_egg_mob(&mut srv, &mut c, "wolf_spawn_egg", "minecraft:wolf", "minecraft:wolf", None);
    let set_state = |srv: &mut TestServer, tame: bool, health: f32, angry: bool| {
        let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("the wolf").data else { panic!("not a mob") };
        if let MobVariant::Wolf { tame: is_tame, anger_end_time, sound_variant, .. } = &mut m.variant {
            *is_tame = tame;
            *sound_variant = None;
            *anger_end_time = if angry { i64::MAX } else { 0 };
        }
        m.living.health = health;
    };
    set_state(&mut srv, false, 20.0, true);
    assert_eq!(beichen_server::gameplay::mobs::ambient::ambient_sound_now(&mut srv.server, eid), Some("minecraft:entity.wolf.growl"));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.wolf.growl");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 2);

    set_state(&mut srv, true, 10.0, false);
    srv.server.entity_of_mut(eid).expect("the wolf").random = mc_random::GameRng::from_seed(seed_for_int_roll(3, true));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.wolf.whine");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 3);

    set_state(&mut srv, false, 20.0, false);
    srv.server.entity_of_mut(eid).expect("the wolf").random = mc_random::GameRng::from_seed(seed_for_int_roll(3, true));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.wolf.pant");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 3);

    srv.server.entity_of_mut(eid).expect("the wolf").random = mc_random::GameRng::from_seed(seed_for_int_roll(3, false));
    let (before, after, sent) = forced_ambient(&mut srv, &mut c, eid, "minecraft:entity.wolf.ambient");
    assert_eq!(sent.len(), 1);
    assert_roll_draws(&before, &after, 3);
}
