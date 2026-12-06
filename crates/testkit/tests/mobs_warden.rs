//! Warden behaviour (port of `Warden` + `SonicBoom`).
//!
//! - `SonicBoom`'s damage type `minecraft:sonic_boom` is in
//!   `#minecraft:bypasses_armor` (vanilla data), so armour never reduces the
//!   10.0 boom damage — unlike an equal `mob_attack` hit on the same armour.
//! - The anger ramp (`AngerLevel`: angry at 80) makes the warden fight: the
//!   `FIGHT` activity's `SonicBoom` and `MeleeAttack` behaviours (`WardenAi:
//!   135-147`) run against the attack target.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::{ItemStack, Slot};

const N: &str = "WardenT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.server.core.config.difficulty = "normal".to_string();
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    // TAG + type — see the `Option` variant above.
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

/// Full iron armour in the player's four armour slots (feet 8, legs 7,
/// chest 6, head 5 — the `armor_pieces_for` mapping).
fn equip_iron_armor(srv: &mut TestServer) {
    let player = srv.eid(N);
    {
        let p = srv.player_mut(N);
        for (slot, item) in [(5usize, "minecraft:iron_helmet"), (6, "minecraft:iron_chestplate"), (7, "minecraft:iron_leggings"), (8, "minecraft:iron_boots")] {
            let item = mc_data::item::Item::from_name(item).expect("iron armour item");
            p.inventory.slots[slot] = Slot(Some(ItemStack { item, count: 1, patch: Default::default() }));
        }
    }
    // The armour *attribute* is derived from the equipment
    // (`refresh_attributes`), not read from the slots at damage time.
    beichen_server::gameplay::health::refresh_attributes(&mut srv.server, player);
}

/// The acceptance check: the sonic boom's damage bypasses the armour that an
/// equal melee hit is reduced by.
#[test]
fn sonic_boom_damage_bypasses_armor() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    equip_iron_armor(&mut srv);
    let out = srv.cmd(r#"summon minecraft:warden 6.5 201.0 0.5 {Tags:["t"],NoAI:1b}"#);
    assert!(out.contains("Summoned"), "warden summon: {out}");
    let warden = find(&srv, "minecraft:warden", "t");
    let player = srv.eid(N);
    c.sync(&mut srv, 2);

    // Control: an equal `mob_attack` hit is reduced by the armour.
    let before = srv.health(N);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    beichen_server::gameplay::health::hurt_player_with_attacker(
        &mut srv.server,
        player,
        src,
        10.0,
        None,
        Some(warden),
    );
    let melee_dealt = before - srv.health(N);
    assert!(
        melee_dealt > 0.0 && melee_dealt < 10.0,
        "full iron armour must reduce a 10.0 mob_attack hit ({melee_dealt})"
    );

    // The sonic boom on the same armour: full 10.0. The first hit's hurt
    // window must be cleared (`LivingEntity.invulnerableTime`).
    {
        let p = srv.player_mut(N);
        p.health = 20.0;
        p.damage_cooldown_time = 0;
        p.last_hurt = 0.0;
    }
    let before = srv.health(N);
    beichen_server::gameplay::mobs::warden::sonic_boom_hit(&mut srv.server, warden, player);
    let boom_dealt = before - srv.health(N);
    assert_eq!(
        boom_dealt, 10.0,
        "the sonic boom must bypass armour (armoured hit dealt {boom_dealt})"
    );
}

/// An angry warden fights a nearby player: the anger ramp (~80 ticks to anger
/// 80) → roar → `FIGHT`. The warden closes in and melees (vanilla: the
/// melee is not gated by the boom cooldown), so the first hit may be either
/// blow. The player takes damage from the warden within the window, and the
/// warden is angry when it does.
#[test]
fn angry_warden_fights_a_nearby_player() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:warden 10.5 201.0 0.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "warden summon: {out}");
    // A `/summon` with NBT skips `finalizeSpawn` (`SummonCommand`),
    // so the warden would start `Digging` on its first brain tick (no
    // `DIG_COOLDOWN`, `WardenAi`). A natural spawn arms it in
    // `finalizeSpawn` (`Warden`), before any tick: do the same here.
    let warden = find(&srv, "minecraft:warden", "t");
    beichen_server::gameplay::mobs::warden::finalize_spawn(&mut srv.server, warden, false);
    c.sync(&mut srv, 2);
    // The warden's anger comes from vibrations and attacks, not from a player's
    // proximity (`Warden`). The angry state is armed the way a sustained
    // vibration would leave it: `increaseAngerAt` to ANGRY (80).
    let player = srv.eid(N);
    beichen_server::gameplay::mobs::warden::increase_anger_at(&mut srv.server, warden, Some(player), 80, false);
    let before = srv.health(N);
    let mut lowest = before;
    for _ in 0..600 {
        srv.tick();
        lowest = lowest.min(srv.health(N));
        if lowest < before {
            break;
        }
    }
    assert!(lowest < before, "the angry warden fights the player ({before} -> {lowest})");
    // The fight only starts once the warden was angry: the anger value is at
    // least the angry threshold.
    let anger = srv
        .server
        .entity_of(find(&srv, "minecraft:warden", "t"))
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match &m.variant {
                beichen_player::entity::living::MobVariant::Warden { anger, .. } => {
                    Some(anger.get_active_anger(None))
                }
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(0);
    assert!(anger >= 80, "the warden reached the angry level (anger {anger})");
}

