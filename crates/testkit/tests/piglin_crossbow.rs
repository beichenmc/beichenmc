//! `CrossbowAttack` on a piglin (`CrossbowAttack`): a piglin holding a crossbow charges a full
//! pull (25 ticks, `CrossbowItem` charge duration), waits `20 + nextInt(20)` ticks in CHARGED, fires, and
//! starts over while its target stays visible and in range. It writes no attack cooldown, so the piglin
//! keeps firing rather than stopping after one shot.

use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "PiglinXbowT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn arrows(srv: &TestServer) -> HashSet<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:arrow")
        .map(|e| e.eid)
        .collect()
}

#[test]
fn a_crossbow_piglin_fires_repeatedly_with_a_charge_and_delay_between_shots() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:piglin 5.5 201.0 0.5 {equipment:{mainhand:{id:\"minecraft:crossbow\",count:1}}}");
    srv.tick_n(2);
    let mut known = arrows(&srv);
    let mut shots: Vec<u64> = Vec::new();
    for t in 0..240u64 {
        srv.tick_n(1);
        let now = arrows(&srv);
        for _ in now.difference(&known) {
            shots.push(t);
        }
        known = now;
    }
    assert!(shots.len() >= 2, "a crossbow piglin keeps firing: {} shots in 240 ticks", shots.len());
    for pair in shots.windows(2) {
        // A cycle is 25 ticks of pull, 20..=39 ticks of attack delay (`CrossbowAttack`), and two
        // transition ticks, so at least 47. The old one-shot-then-melee-cooldown gap was 45: this separates them.
        assert!(
            pair[1] - pair[0] >= 47,
            "shots {} and {} are a full cycle apart (charge 25 + delay 20..39): {shots:?}",
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn crossbow_piglin_emits_loading_sounds_use_flags_and_charged_projectiles() {
    use beichen_player::entity::living::{MobVariant, SLOT_MAINHAND};
    use beichen_player::entity::store::EntData;
    use mc_protocol::item::{DataComponent, SoundEvent};
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let piglin = srv.summon_eid(
        "minecraft:piglin",
        5.5,
        201.0,
        0.5,
        r#"{IsImmuneToZombification:1b,equipment:{mainhand:{id:"minecraft:crossbow",count:1}}}"#,
    );
    srv.tick_n(2);
    c.pump(&mut srv);

    let mut saw_charging_meta = false;
    let mut saw_hand_active = false;
    let mut saw_loaded_projectile = false;
    let mut saw_cleared_after_shot = false;
    let mut arrows_before = arrows(&srv);

    for _ in 0..160 {
        srv.tick_n(1);
        c.pump(&mut srv);
        if let Some(e) = srv.server.entity_of(piglin) {
            if let EntData::Mob(m) = &e.data {
                if matches!(m.variant, MobVariant::Piglin { charging_crossbow: true, .. }) {
                    saw_charging_meta = true;
                }
                if (m.living.living_flags & 1) != 0 {
                    saw_hand_active = true;
                }
                let stack = &m.living.equipment[SLOT_MAINHAND];
                let loaded = matches!(
                    stack.patch.get(mc_data::components::CHARGED_PROJECTILES),
                    Some(DataComponent::ItemStackTemplates(t)) if !t.is_empty()
                );
                if loaded {
                    saw_loaded_projectile = true;
                }
                let now_arrows = arrows(&srv);
                if now_arrows.len() > arrows_before.len() {
                    arrows_before = now_arrows;
                    if !loaded {
                        saw_cleared_after_shot = true;
                    }
                }
            }
        }
    }

    let heard = |name: &str| {
        let want = SoundEvent::named(name);
        assert_ne!(want, SoundEvent::Reference(0), "{name} resolves in sound_event registry");
        c.all::<wp::Sound>().iter().any(|p| p.sound == want)
    };

    assert!(saw_charging_meta, "piglin must set DATA_IS_CHARGING_CROSSBOW while pulling");
    assert!(saw_hand_active, "piglin must set DATA_LIVING_ENTITY_FLAGS hand-active bit while pulling");
    assert!(saw_loaded_projectile, "piglin crossbow must carry minecraft:charged_projectiles when loaded");
    assert!(saw_cleared_after_shot, "piglin crossbow must clear minecraft:charged_projectiles after firing");
    assert!(heard("minecraft:item.crossbow.loading_start"), "expected loading_start sound");
    assert!(heard("minecraft:item.crossbow.loading_middle"), "expected loading_middle sound");
    assert!(heard("minecraft:item.crossbow.loading_end"), "expected loading_end sound");
    assert!(heard("minecraft:item.crossbow.shoot"), "expected crossbow shoot sound");
}
