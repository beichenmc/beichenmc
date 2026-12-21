//! `Mob.getAmbientSound` with the state overrides: `Villager.getAmbientSound` (silent asleep, the trade sound while trading,
//! `Villager`), `Goat.getAmbientSound` (the screaming set), `ZombifiedPiglin.getAmbientSound` (the angry set while
//! `isAngry()`, `ZombifiedPiglin`, `NeutralMob`) and `Zoglin.getAmbientSound` (the angry set while the
//! brain holds an `ATTACK_TARGET`, `Zoglin`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::ambient::ambient_sound_for;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_ai::brain::{MemoryModuleType, MemoryValue};

const N: &str = "AmbientStateT";

const VILLAGER_NBT: &str = concat!(
    "{NoAI:1b,VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:librarian\",level:2},",
    "Offers:{Recipes:[{buy:{id:\"minecraft:paper\",count:24},",
    "sell:{id:\"minecraft:emerald\",count:1},maxUses:12,xp:7,priceMultiplier:0.05F}]}}"
);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Summons `kind` at the player's side with the complete compound `nbt` (empty means `{NoAI:1b}`) and returns its eid.
fn summon(srv: &mut TestServer, kind: &str, nbt: &str) -> i32 {
    let nbt = if nbt.is_empty() { "{NoAI:1b}" } else { nbt };
    srv.cmd(&format!("summon minecraft:{kind} 4.5 201.0 0.5 {nbt}"));
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == format!("minecraft:{kind}"))
        .map(|e| e.eid)
        .expect("mob summoned")
}

/// The ambient sound the mob would play now.
fn ambient_of(srv: &TestServer, eid: i32) -> Option<&'static str> {
    let game_time = srv.server.level(LevelId::OVERWORLD).world_ticks.game_time();
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => ambient_sound_for(&srv.server, eid, m, game_time, false),
        _ => panic!("not a mob"),
    }
}

/// Runs `f` on the mob's variant.
fn with_variant(srv: &mut TestServer, eid: i32, f: impl FnOnce(&mut MobVariant)) {
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("mob").data {
        f(&mut m.variant);
    }
}

#[test]
fn a_screaming_goat_has_its_own_ambient() {
    let (mut srv, _c) = boot();
    let goat = summon(&mut srv, "goat", "");
    assert_eq!(ambient_of(&srv, goat), Some("minecraft:entity.goat.ambient"), "a plain goat");
    with_variant(&mut srv, goat, |v| {
        if let MobVariant::Goat { screaming, .. } = v {
            *screaming = true;
        }
    });
    assert_eq!(ambient_of(&srv, goat), Some("minecraft:entity.goat.screaming.ambient"), "a screaming goat (Goat)");
}

#[test]
fn a_zombified_piglin_is_angry_while_its_anger_lasts() {
    let (mut srv, _c) = boot();
    let zp = summon(&mut srv, "zombified_piglin", "");
    assert_eq!(ambient_of(&srv, zp), Some("minecraft:entity.zombified_piglin.ambient"), "calm");
    let game_time = srv.server.level(LevelId::OVERWORLD).world_ticks.game_time();
    with_variant(&mut srv, zp, |v| {
        if let MobVariant::ZombifiedPiglin { anger_end_time, .. } = v {
            *anger_end_time = game_time + 500;
        }
    });
    assert_eq!(
        ambient_of(&srv, zp),
        Some("minecraft:entity.zombified_piglin.angry"),
        "angry while the anger end time is ahead (NeutralMob.isAngry)"
    );
}

#[test]
fn a_sleeping_villager_is_silent_and_an_awake_one_is_not() {
    let (mut srv, _c) = boot();
    let vid = summon(&mut srv, "villager", VILLAGER_NBT);
    assert_eq!(ambient_of(&srv, vid), Some("minecraft:entity.villager.ambient"), "awake, not trading");
    with_variant(&mut srv, vid, |v| {
        if let MobVariant::Villager { sleeping, .. } = v {
            *sleeping = true;
        }
    });
    assert_eq!(ambient_of(&srv, vid), None, "a sleeping villager plays no ambient (Villager)");
}

#[test]
fn a_villager_being_traded_with_plays_the_trade_sound() {
    let (mut srv, mut c) = boot();
    let vid = summon(&mut srv, "villager", VILLAGER_NBT);
    assert_eq!(ambient_of(&srv, vid), Some("minecraft:entity.villager.ambient"), "before the trade");
    c.interact_entity(&mut srv, vid, 0);
    srv.tick_n(2);
    assert_eq!(
        ambient_of(&srv, vid),
        Some("minecraft:entity.villager.trade"),
        "a player's merchant menu names this villager, so isTrading() is true (Villager)"
    );
}

#[test]
fn a_zoglin_is_angry_while_it_holds_an_attack_target() {
    let (mut srv, _c) = boot();
    let zoglin = summon(&mut srv, "zoglin", "");
    assert_eq!(ambient_of(&srv, zoglin), Some("minecraft:entity.zoglin.ambient"), "no attack target");
    let player = srv.eid(N);
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(zoglin).expect("zoglin").data {
        if let Some(brain) = m.ai.brain.as_mut() {
            brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(player));
        }
    }
    assert_eq!(
        ambient_of(&srv, zoglin),
        Some("minecraft:entity.zoglin.angry"),
        "an ATTACK_TARGET memory makes it angry (Zoglin)"
    );
}

fn with_state(srv: &mut TestServer, eid: i32, f: impl FnOnce(&mut beichen_player::entity::living::MobData)) {
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("mob").data {
        f(m);
    }
}

/// `Panda.getAmbientSound` (`Panda`): the gene variant decides aggressive and worried (`Panda.Gene`, `Panda`).
#[test]
fn a_panda_of_each_gene_variant_has_its_set() {
    let (mut srv, _c) = boot();
    let panda = summon(&mut srv, "panda", "");
    // main gene 6 (aggressive, dominant), 2 (worried), 0 (normal); a recessive brown (4) with a different hidden gene is normal.
    for (main, hidden, want) in [
        (6u8, 0u8, "minecraft:entity.panda.aggressive_ambient"),
        (2, 0, "minecraft:entity.panda.worried_ambient"),
        (0, 0, "minecraft:entity.panda.ambient"),
        (4, 0, "minecraft:entity.panda.ambient"),
        (4, 4, "minecraft:entity.panda.ambient"),
    ] {
        with_state(&mut srv, panda, |m| {
            if let MobVariant::Panda { main_gene, hidden_gene, .. } = &mut m.variant {
                *main_gene = main;
                *hidden_gene = hidden;
            }
        });
        assert_eq!(ambient_of(&srv, panda), Some(want), "main {main} hidden {hidden}");
    }
}

/// `Turtle.getAmbientSound` (`Turtle`): the land set only on an adult on the ground out of the water; otherwise `Mob`'s null.
#[test]
fn a_turtle_is_quiet_in_water() {
    let (mut srv, _c) = boot();
    let turtle = summon(&mut srv, "turtle", "");
    with_state(&mut srv, turtle, |m| m.ai.state.in_water = true);
    assert_eq!(ambient_of(&srv, turtle), None, "a turtle in water plays no ambient (Turtle)");
}

/// `Dolphin.getAmbientSound` and `Axolotl.getAmbientSound`: the water set in water, the air set out of it.
#[test]
fn dolphins_and_axolotls_have_water_and_air_sets() {
    let (mut srv, _c) = boot();
    let dolphin = summon(&mut srv, "dolphin", "");
    with_state(&mut srv, dolphin, |m| m.ai.state.in_water = true);
    assert_eq!(ambient_of(&srv, dolphin), Some("minecraft:entity.dolphin.ambient_water"));
    with_state(&mut srv, dolphin, |m| m.ai.state.in_water = false);
    assert_eq!(ambient_of(&srv, dolphin), Some("minecraft:entity.dolphin.ambient"));
    let axolotl = summon(&mut srv, "axolotl", "");
    with_state(&mut srv, axolotl, |m| m.ai.state.in_water = true);
    assert_eq!(ambient_of(&srv, axolotl), Some("minecraft:entity.axolotl.idle_water"));
    with_state(&mut srv, axolotl, |m| m.ai.state.in_water = false);
    assert_eq!(ambient_of(&srv, axolotl), Some("minecraft:entity.axolotl.idle_air"));
}

/// `Guardian.getAmbientSound` (`Guardian`): the water set in water, the land set out of it.
#[test]
fn a_guardian_has_a_land_set_out_of_water() {
    let (mut srv, _c) = boot();
    let guardian = summon(&mut srv, "guardian", "");
    with_state(&mut srv, guardian, |m| m.ai.state.in_water = true);
    assert_eq!(ambient_of(&srv, guardian), Some("minecraft:entity.guardian.ambient"));
    with_state(&mut srv, guardian, |m| m.ai.state.in_water = false);
    assert_eq!(ambient_of(&srv, guardian), Some("minecraft:entity.guardian.ambient_land"));
}

/// `Blaze.getAmbientSound` (`Blaze`) is `BLAZE_AMBIENT`. `BLAZE_BURN` is played only
/// on the client from `Blaze.aiStep` (`Blaze`), so no server packet carries it. The
/// packet_diff `uhc-blaze` scenario read `entity.blaze.burn` (soundId 175) on ours where the oracle
/// sends `entity.blaze.ambient` (174).
#[test]
fn a_blaze_ambient_is_blaze_ambient_not_the_client_only_burn() {
    let (mut srv, _c) = boot();
    let blaze = summon(&mut srv, "blaze", "");
    assert_eq!(ambient_of(&srv, blaze), Some("minecraft:entity.blaze.ambient"));
}

/// `Allay.getAmbientSound` (`Allay`): the with-item set while the main hand holds an item.
#[test]
fn an_allay_sings_with_its_item_in_hand() {
    let (mut srv, _c) = boot();
    let allay = summon(&mut srv, "allay", "");
    assert_eq!(ambient_of(&srv, allay), Some("minecraft:entity.allay.ambient_without_item"), "empty hand");
    with_state(&mut srv, allay, |m| {
        m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = mc_protocol::item::ItemStack {
            item: mc_data::item::Item::from_name("minecraft:amethyst_shard").expect("shard"),
            count: 1,
            patch: Default::default(),
        };
    });
    assert_eq!(ambient_of(&srv, allay), Some("minecraft:entity.allay.ambient_with_item"), "holding an item");
}

/// `Fox.getAmbientSound` (`Fox`): asleep is the sleep set; the screech is the caller's night roll; else the ambient.
#[test]
fn a_fox_sleeps_or_screeches_or_chirps() {
    let (mut srv, _c) = boot();
    let fox = summon(&mut srv, "fox", "");
    let game_time = srv.server.level(LevelId::OVERWORLD).world_ticks.game_time();
    let state = |srv: &TestServer, screech: bool| match &srv.server.entity_of(fox).expect("fox").data {
        EntData::Mob(m) => ambient_sound_for(&srv.server, fox, m, game_time, screech),
        _ => panic!("not a mob"),
    };
    assert_eq!(state(&srv, false), Some("minecraft:entity.fox.ambient"));
    assert_eq!(state(&srv, true), Some("minecraft:entity.fox.screech"));
    with_state(&mut srv, fox, |m| {
        if let MobVariant::Fox { sleeping, .. } = &mut m.variant {
            *sleeping = true;
        }
    });
    let game_time = srv.server.level(LevelId::OVERWORLD).world_ticks.game_time();
    let asleep = match &srv.server.entity_of(fox).expect("fox").data {
        EntData::Mob(m) => ambient_sound_for(&srv.server, fox, m, game_time, true),
        _ => panic!("not a mob"),
    };
    assert_eq!(asleep, Some("minecraft:entity.fox.sleep"), "asleep wins over the screech");
}

#[test]
fn a_piglin_brute_has_its_own_ambient() {
    let (mut srv, _c) = boot();
    let brute = summon(&mut srv, "piglin_brute", "");
    assert_eq!(ambient_of(&srv, brute), Some("minecraft:entity.piglin_brute.ambient"));
}
