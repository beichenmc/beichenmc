//! Runtime metadata writes for mobs whose index the 26.2 client validates by
//! serializer (`SynchedEntityData.assignValue`, `SynchedEntityData`).
//! Each write must land on the vanilla index of its type
//! (`crates/data/assets/entity_data.json`). A wrong index disconnects the client,
//! and the `push_meta` debug guard panics before the packet is built.
//!
//! - Wolf `DATA_COLLAR_COLOR`: index 21, INT (`Wolf`).
//! - Cat `DATA_COLLAR_COLOR`: index 23, INT (`Cat`).
//! - Slime `ID_SIZE`: index 18, INT (`AbstractCubeMob`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::wither;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "MetaWriteT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    // TAG + type: all three summons carry `t`, so the tag alone would be
    // ambiguous and the type alone can pick up a foreign mob. See
    // `mobs_camel::find` for the full note.
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .or_else(|| {
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| e.kind.type_name() == kind && !e.removed)
        })
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} (tag {tag:?}) missing"))
}

/// Like [`find`] but without the type-only fallback: a test that asserts on a
/// *specific* entity must fail loudly when its tag is missing rather than silently
/// assert against its sibling (a 1-in-30 stress failure did exactly that when two
/// zombie villagers stood in the same level).
fn find_tagged(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} with tag {tag:?} missing"))
}

/// The `Owner` int array (`[I;…]`) of the connected player's UUID: a tame mob
/// owned by this client (`pets::is_tame_of_player` compares the server identity).
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    let w = [(u >> 96) as u32, (u >> 64) as u32, (u >> 32) as u32, u as u32];
    format!("[I;{},{},{},{}]", w[0] as i32, w[1] as i32, w[2] as i32, w[3] as i32)
}

/// The values of metadata `index` in every `set_entity_data` this client got for `eid`.
fn received(c: &FakeClient, eid: i32, index: u8) -> Vec<EntityDataValue> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .collect()
}

/// Dyeing a tamed wolf or cat sends its collar colour at the vanilla index, as
/// INT. Blue (11) differs from the spawn default (red, 14), so the packet must
/// carry the dye write itself.
#[test]
fn collar_dye_writes_collar_color_at_the_vanilla_index() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let owner = owner_nbt(&srv);
    let out = srv.cmd(&format!("summon minecraft:wolf 2.5 201.0 0.5 {{Tags:[\"t\"],Owner:{owner}}}"));
    assert!(out.contains("Summoned"), "wolf summon: {out}");
    let out = srv.cmd(&format!("summon minecraft:cat 3.5 201.0 0.5 {{Tags:[\"t\"],Owner:{owner}}}"));
    assert!(out.contains("Summoned"), "cat summon: {out}");
    let wolf = find(&srv, "minecraft:wolf", "t");
    let cat = find(&srv, "minecraft:cat", "t");
    c.sync(&mut srv, 2);

    srv.give(N, "blue_dye", 2);
    c.until(&mut srv, "blue dye in inventory", 3000, |c| c.inv_slot("blue_dye").is_some());
    c.set_held(&mut srv, 0);
    c.sync(&mut srv, 2);
    for eid in [wolf, cat] {
        c.interact_entity(&mut srv, eid, 0);
    }
    c.sync(&mut srv, 4);

    // DyeColor.BLUE = 11 (`DyeColor`).
    match &srv.server.entity_of(wolf).expect("wolf").data {
        EntData::Mob(m) => assert!(matches!(m.variant, MobVariant::Wolf { collar: 11, .. }), "wolf collar not dyed"),
        _ => panic!("wolf is not a mob"),
    }
    match &srv.server.entity_of(cat).expect("cat").data {
        EntData::Mob(m) => assert!(matches!(m.variant, MobVariant::Cat { collar: 11, .. }), "cat collar not dyed"),
        _ => panic!("cat is not a mob"),
    }
    // Wolf → index 21; Cat → index 23; both INT.
    assert!(received(&c, wolf, 21).contains(&EntityDataValue::Int(11)), "wolf collar at index 21");
    assert!(received(&c, cat, 23).contains(&EntityDataValue::Int(11)), "cat collar at index 23");
}

/// A resized slime writes its size at `ID_SIZE` (index 18, INT). Index 16 is the
/// baby flag (BOOLEAN): an INT there is a serializer mismatch the client rejects.
#[test]
fn slime_resize_writes_id_size_at_index_18() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:slime 2.5 201.0 0.5 {Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "slime summon: {out}");
    let slime = find(&srv, "minecraft:slime", "t");
    c.sync(&mut srv, 2);

    let before = match &srv.server.entity_of(slime).expect("slime").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Slime { size, .. } => size,
            _ => panic!("slime variant"),
        },
        _ => panic!("slime is not a mob"),
    };
    // A size the spawn packet did not carry, so the packet must hold the write.
    let target = if before == 4 { 2 } else { 4 };
    beichen_server::gameplay::mobs::slime::set_size(&mut srv.server, slime, target);
    c.sync(&mut srv, 4);

    match &srv.server.entity_of(slime).expect("slime").data {
        EntData::Mob(m) => assert!(matches!(m.variant, MobVariant::Slime { size, .. } if size == target), "slime not resized"),
        _ => panic!("slime is not a mob"),
    }
    assert!(received(&c, slime, 18).contains(&EntityDataValue::Int(target)), "size {target} at index 18");
    assert!(
        !received(&c, slime, 16).iter().any(|v| matches!(v, EntityDataValue::Int(_))),
        "no INT at index 16 (the baby flag is BOOLEAN)"
    );
}

/// `Villager.setUnhappy` writes `DATA_UNHAPPY_COUNTER` (index 18, INT;
/// `AbstractVillager`, `Villager.setUnhappy`
/// `Villager`) and `Villager.tick` re-writes it every tick while
/// it runs down (`Villager`). Both used to mutate the stored field
/// with no `set_entity_data` at all: every client kept the pairing packet's 0,
/// so the villager never shook its head and a 40-tick counter was invisible.
#[test]
fn villager_unhappy_counter_is_synced_and_decays() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:villager 2.5 201.0 0.5 {Tags:[\"t\"],Age:-24000}");
    assert!(out.contains("Summoned"), "villager summon: {out}");
    let v = find(&srv, "minecraft:villager", "t");
    c.sync(&mut srv, 2);
    // `DATA_UNHAPPY_COUNTER` is 0, the value `AbstractVillager.defineSynchedData`
    // registers (`AbstractVillager`): pairing omits it
    // (`ServerEntity` sends non-defaults only), so the client keeps
    // its own 0.
    assert!(
        received(&c, v, 18).is_empty(),
        "the default counter is not a pairing slot"
    );

    // A baby villager's click runs `setUnhappy()` (`Villager`).
    // `sync(4)` clears the tracker's per-entity send interval (3 ticks for a
    // mob), so the pushed slot has actually left the server.
    c.interact_entity(&mut srv, v, 0);
    c.sync(&mut srv, 4);
    let seen: Vec<i32> = received(&c, v, 18)
        .into_iter()
        .filter_map(|value| match value {
            EntityDataValue::Int(i) => Some(i),
            _ => None,
        })
        .collect();
    assert!(seen.contains(&40), "setUnhappy pushes 40 at index 18, saw {seen:?}");
    assert!(
        seen.iter().any(|&i| i < 40),
        "the per-tick decrement reaches the client (`Villager`), saw {seen:?}"
    );
}

/// `WitherBoss.setAlternativeTarget` (`WitherBoss`) writes
/// `DATA_TARGETS.get(headIndex)` — 16 main, 17 and 18 for the side heads
///  — from `customServerAiStep`. The AI used to
/// mutate the stored fields with no push at all, so every client kept the pairing
/// packet's zeros and the wither's heads never turned toward their targets.
#[test]
fn wither_alternative_targets_reach_the_client() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // `NoAI` keeps the head loop from overwriting the writes under test (`Mob.aiStep`), and
    // `Invul:0` clears the invulnerable window in which `customServerAiStep` returns early
    // (`WitherBoss`).
    let out = srv.cmd("summon minecraft:wither 3.5 201.0 0.5 {Tags:[\"t\"],Invul:0,NoAI:1b}");
    assert!(out.contains("Summoned"), "wither summon: {out}");
    let w = find(&srv, "minecraft:wither", "t");
    c.sync(&mut srv, 2);

    // The three heads write their own slot (16, 17, 18), as `setAlternativeTarget(i, id)` does;
    // `set` only dirties a changed slot (`SynchedEntityData`), so a repeated value is
    // not re-sent (the main head is rewritten every tick).
    for (head, index) in [(0usize, 16u8), (1, 17), (2, 18)] {
        wither::set_alternative_target(&mut srv.server, w, head, 1000 + head as i32);
        wither::set_alternative_target(&mut srv.server, w, head, 1000 + head as i32);
        // Delivery barrier, as in the zombie test above: a 4-tick pump can end before the
        // async socket has handed over the frame the server sent in the same window.
        c.sync_settled(&mut srv, 4);
        let seen = received(&c, w, index);
        assert_eq!(
            seen.iter().filter(|v| **v == EntityDataValue::Int(1000 + head as i32)).count(),
            1,
            "head {head} target reaches index {index} once, saw {seen:?}"
        );
    }
}

/// `Panda.tick`'s unhappy counter (`Panda`) counts down one per tick and re-syncs
/// each value; `Panda.PandaBreedGoal.canUse` raises it to 32. The counter used to be
/// emitted and saved but never written, so the head-shake animation (`UNHAPPY_COUNTER > 0`) never
/// played.
#[test]
fn panda_unhappy_counter_reaches_the_client_and_decays() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:panda 2.5 201.0 0.5 {Tags:[\"t\"],UnhappyCounter:40}");
    assert!(out.contains("Summoned"), "panda summon: {out}");
    let p = find(&srv, "minecraft:panda", "t");
    c.sync(&mut srv, 2);
    // The pairing packet is the first `set_entity_data` for the entity and carries the stored 40;
    // every tick after it pushes the decremented value.
    assert_eq!(
        received(&c, p, 18).first(),
        Some(&EntityDataValue::Int(40)),
        "the pairing packet carries 40"
    );

    srv.tick_n(3);
    c.sync(&mut srv, 2);
    let seen: Vec<i32> = received(&c, p, 18)
        .into_iter()
        .filter_map(|value| match value {
            EntityDataValue::Int(i) => Some(i),
            _ => None,
        })
        .collect();
    assert!(seen.iter().any(|&i| i < 40 && i > 0), "the per-tick decrement reaches the client, saw {seen:?}");
}

/// `Panda.EAT_COUNTER` (20) is `isEating()` (`Panda`): a sitting panda holding food
/// starts eating on a 1-in-80 roll and the counter rises every tick (`handleEating`).
/// The emit used to be a constant 0, so the eating animation never played on any client.
#[test]
fn panda_eat_counter_reaches_the_client() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:panda 2.5 201.0 0.5 {Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "panda summon: {out}");
    let p = find(&srv, "minecraft:panda", "t");
    // `sit(true)` is flag bit 8 (`Panda`) and the panda must hold food
    // (`handleEating`).
    let bamboo = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:bamboo").expect("bamboo"),
        count: 1,
        patch: Default::default(),
    };
    match &mut srv.server.entity_of_mut(p).expect("panda").data {
        EntData::Mob(mob) => {
            if let MobVariant::Panda { flags, .. } = &mut mob.variant {
                *flags |= 8;
            }
            mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = bamboo;
        }
        _ => panic!("panda is not a mob"),
    }
    // A 1-in-80 roll per tick: 800 ticks of the panda's own seeded stream always contain one.
    let mut eat = 0;
    for _ in 0..800 {
        srv.tick_n(1);
        eat = match &srv.server.entity_of(p).expect("panda").data {
            EntData::Mob(mob) => match &mob.variant {
                MobVariant::Panda { eat_counter, .. } => *eat_counter,
                _ => panic!("a panda"),
            },
            _ => panic!("a mob"),
        };
        if eat > 0 {
            break;
        }
    }
    assert!(eat > 0, "the panda started eating");
    c.sync(&mut srv, 4);
    let seen: Vec<i32> = received(&c, p, 20)
        .into_iter()
        .filter_map(|value| match value {
            EntityDataValue::Int(i) => Some(i),
            _ => None,
        })
        .collect();
    assert!(seen.iter().any(|&i| i > 0), "EAT_COUNTER (index 20) rises on the client, saw {seen:?}");
}

/// `Tadpole.defineSynchedData` defines `AGE_LOCKED` (17) after `AbstractFish.FROM_BUCKET` (16)
/// and `readAdditionalSaveData` restores NBT `AgeLocked` (`Tadpole`); the
/// emit used to be a constant `false`, so a locked tadpole aged up on the client's screen.
#[test]
fn tadpole_age_locked_reaches_the_client() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:tadpole 2.5 201.0 0.5 {Tags:[\"t\"],AgeLocked:1b}");
    assert!(out.contains("Summoned"), "tadpole summon: {out}");
    let locked = find(&srv, "minecraft:tadpole", "t");
    // Delivery, not game time: the metadata frame crosses the socket on its own clock (see `zombie_villager_finalized`).
    c.sync_settled(&mut srv, 2);
    assert_eq!(
        received(&c, locked, 17).last(),
        Some(&EntityDataValue::Boolean(true)),
        "AGE_LOCKED (index 17) carries the NBT flag"
    );
}

/// `ZombieVillager.DATA_VILLAGER_DATA_FINALIZED` (22 in 26.4; 26.4's
/// `DATA_FROSTBITE_CONVERSION_ID` at 19 shifted the zombie-family slots +1,
/// so 21 is now `DATA_VILLAGER_DATA`) is `getVillagerDataFinalized`
/// (`ZombieVillager`), saved as `VillagerDataFinalized` and also derived from a
/// present `VillagerData` on load. The emit used to be a constant, so a client kept
/// the "not finalized" state of a zombie villager that carries a rolled type.
#[test]
fn zombie_villager_finalized_flag_reaches_the_client() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        "summon minecraft:zombie_villager 2.5 201.0 0.5 {Tags:[\"t\"],VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:farmer\",level:2}}",
    );
    assert!(out.contains("Summoned"), "zombie villager summon: {out}");
    let with_data = find_tagged(&srv, "minecraft:zombie_villager", "t");
    let out = srv.cmd("summon minecraft:zombie_villager 4.5 201.0 0.5 {Tags:[\"u\"]}");
    assert!(out.contains("Summoned"), "plain zombie villager summon: {out}");
    let plain = find_tagged(&srv, "minecraft:zombie_villager", "u");
    // Delivery, not game time: the pairing bundle leaves the tick after the add
    // (`ChunkMap` pairs and calls `sendChanges` in the same pass), but the
    // testkit inbox is fed by an async socket reader, so a fixed `sync(2)` pumps a
    // wall-clock race — one 1-in-30 stress failure asserted while the frame was still in
    // flight. `sync_settled` adds the pong barrier, which proves the journal holds every
    // packet the server sent before it.
    c.sync_settled(&mut srv, 2);

    assert_eq!(
        received(&c, with_data, 22).last(),
        Some(&EntityDataValue::Boolean(true)),
        "a zombie villager loaded with `VillagerData` is finalized (`ZombieVillager`); \
         saw {:?}, pairing arrived: {}",
        received(&c, with_data, 22),
        c.entities.contains_key(&with_data)
    );
    // A fresh zombie villager is not finalized, and `false` is the serializer
    // default, so a client that receives no slot at all holds exactly that value.
    assert!(
        matches!(received(&c, plain, 22).last(), None | Some(EntityDataValue::Boolean(false))),
        "a fresh zombie villager is not finalized, saw {:?}",
        received(&c, plain, 22)
    );
}

/// `LivingEntity.die` ends with `setPose(Pose.DYING)` (`LivingEntity`), so a killed mob's
/// `set_entity_data` carries the pose item (index 6, `Pose.DYING` = 7) with its 0-health float in the
/// same tick. The packet-diff `uhc-harm` row (the splash kills the cow) showed the oracle sending that
/// `{pose, float}` record and this server sending none.
#[test]
fn a_killed_mob_sends_the_dying_pose_with_its_zero_health() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "DyingPoseT");
    srv.tp("DyingPoseT", 0.5, 201.0, 0.5);
    let cow = srv.summon_plain("minecraft:cow", 3.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd("kill @e[type=minecraft:cow]");
    c.sync(&mut srv, 8);
    let items: Vec<_> = c
        .all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == cow)
        .flat_map(|m| m.items)
        .collect();
    assert!(
        items.iter().any(|it| it.index == 6
            && matches!(it.value, EntityDataValue::Pose(p) if p == beichen_player::pose::DYING)),
        "a killed cow never sent Pose.DYING on index 6, saw {items:?}"
    );
    assert!(
        items.iter().any(|it| it.index == 9 && matches!(it.value, EntityDataValue::Float(h) if h <= 0.0)),
        "a killed cow never sent its 0-health float on index 9, saw {items:?}"
    );
}
