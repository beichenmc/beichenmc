//! A player blocking with a shield keeps the use-item state on the wire:
//! `LIVING_FLAGS` stays bit0 (`handActive`) with bit1 when the use is off-hand,
//! no `USE_ITEM_COMPLETE` (entity status 9) is emitted, and no `Cooldown` for
//! the shield is sent while the block is up. mineflayer's `usingHeldItem`
//! (the bot's `victim_blocking` check in `tools/bots/combat.js`) is cleared by
//! ANY `entity_status` or `set_cooldown` frame, so an extra one of either after
//! `use_item` reads as a dropped block.
//!
//! Vanilla (`LivingEntity.tick` → `updateUsingItem`, `LivingEntity`,
//! `Item.use` for a `blocks_attacks` item → `startUsingItem`,
//! `Item`; `LivingEntity.getUseItem` / `isBlocking` read
//! `useItem` + hand): a shield's `use_duration` is 72000 (`Item.Properties
//! .useDuration` default), so no completion fires, and the only packet the
//! server sends at the raise is the metadata flag — Vanilla sends
//! `ClientboundSetEntityDataPacket` with `DATA_LIVING_ENTITY_FLAGS` bit0/bit1
//! (`LivingEntity.startUsingItem`, `LivingEntity`) and nothing
//! else, from the stored byte `setLivingEntityFlag` writes.
//! `BlocksAttacks
//! .onBlockedAttack` is what starts the disable cooldown
//! (`BlocksAttacks`), i.e. only on a blocked hit.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "ShldA";
const V: &str = "ShldV";

fn setup() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    (srv, a, v)
}

/// Latest `LIVING_FLAGS` byte the victim's own client saw for itself.
fn living_flags(v: &FakeClient, eid: i32) -> Option<i8> {
    let mut last = None;
    for pkt in v.all::<wp::SetEntityData>() {
        if pkt.id != eid {
            continue;
        }
        for it in pkt.items {
            if it.index == mc_data::entity_data::LivingEntity::DATA_LIVING_ENTITY_FLAGS
                && let mc_protocol::metadata::EntityDataValue::Byte(b) = it.value
            {
                last = Some(b);
            }
        }
    }
    last
}

/// Every `USE_ITEM_COMPLETE` (entity status 9) the client saw, for any entity.
fn use_complete(v: &FakeClient) -> Vec<wp::EntityEvent> {
    v.all::<wp::EntityEvent>()
        .into_iter()
        .filter(|p| p.event_id == mc_data::entity_event::USE_ITEM_COMPLETE)
        .collect()
}

#[test]
fn blocking_with_a_shield_keeps_the_use_item_state() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);

    srv.give(V, "shield", 1);
    v.sync(&mut srv, 4);
    v.to_offhand(&mut srv, "shield");
    // `blockedByShield` checks the horizontal angle against the victim's
    // facing (`LivingEntity`), so face the attacker.
    v.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 0.5 });
    v.clear_journal();
    v.use_item(&mut srv, 1); // off-hand = 1 (`ServerboundUseItemPacket.hand`)
    v.sync(&mut srv, 6);

    // Server state: `useItem` is the shield and blocking reads it.
    assert!(
        srv.player(V).use_item_stack.is_some(),
        "the off-hand shield must be the use item after use_item"
    );

    // Wire: LIVING_FLAGS bit0 (handActive) + bit1 (usingOffhand) while the
    // block is up (`LivingEntity`).
    let flags = living_flags(&v, veid).expect("the raise must send LIVING_FLAGS");
    assert_eq!(flags & 0b11, 0b11, "LIVING_FLAGS {flags:#06b}: handActive + usingOffhand");

    // No completion, no cooldown: a shield never finishes its 72000-tick use
    // and `BlocksAttacks` only starts the disable cooldown on a BLOCKED hit
    // (`BlocksAttacks`).
    assert!(
        use_complete(&v).is_empty(),
        "a raised shield must not emit USE_ITEM_COMPLETE (entity status 9): {:?}",
        use_complete(&v)
    );
    assert!(
        v.all::<wp::Cooldown>().is_empty(),
        "raising a shield must not send a Cooldown: it disables on a blocked hit only"
    );

    // The state survives the next ticks (nothing re-sends a clearing update):
    // `use_duration` 72000 means `useItemRemaining` stays > 0.
    v.sync(&mut srv, 20);
    let flags = living_flags(&v, veid).expect("LIVING_FLAGS");
    assert_eq!(flags & 0b11, 0b11, "the block must survive 20 ticks: {flags:#06b}");
    assert!(srv.player(V).use_item_stack.is_some(), "server still using the shield");

    // And a melee hit is blocked to 0 (the vanilla `blocked_by_item` path),
    // while the block itself stays up: a blocked hit sends no disable.
    a.sync(&mut srv, 15);
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 2.5, y: 202.2, z: 0.5 });
    srv.player_mut(V).health = 20.0;
    srv.player(V).sync_health();
    let h0 = srv.health(V);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 12);
    let dealt = h0 - srv.health(V);
    assert!(dealt < 1.0, "a blocking shield must absorb the sword hit, took {dealt}");
    assert!(
        srv.player(V).use_item_stack.is_some(),
        "the sword (no disable_blocking_for_seconds) must not stop the block"
    );
}

#[test]
fn an_axe_hit_stops_the_block_and_disables_the_shield() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);

    srv.give(V, "shield", 1);
    v.sync(&mut srv, 4);
    v.to_offhand(&mut srv, "shield");
    v.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 0.5 });
    v.use_item(&mut srv, 1);
    v.sync(&mut srv, 6);
    assert!(srv.player(V).use_item_stack.is_some(), "blocking");

    srv.give(A, "diamond_axe", 1);
    a.sync(&mut srv, 4);
    a.hold(&mut srv, "diamond_axe");
    a.sync(&mut srv, 15);
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 2.5, y: 202.2, z: 0.5 });
    v.clear_journal();
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 12);

    // `BlocksAttacks.disable` → cooldown on the blocking stack's group, then
    // `stopUsingItem` (`BlocksAttacks`).
    assert!(
        srv.player(V).use_item_stack.is_none(),
        "an axe hit must disable the shield"
    );
    let cooldown = v.all::<wp::Cooldown>();
    assert_eq!(cooldown.len(), 1, "the disable sends exactly one Cooldown: {cooldown:?}");
    assert_eq!(cooldown[0].group.to_string(), "minecraft:shield");
    assert!(cooldown[0].duration_ticks > 0, "{}", cooldown[0].duration_ticks);

    // The flags drop on the stop (handActive clears, entity status 9 is never
    // involved in a disable). `stopUsingItem` clears ONLY bit 1
    // (`LivingEntity`): the off-hand bit an off-hand use set
    // (`startUsingItem`'s `setLivingEntityFlag(2, hand == OFF_HAND)`)
    // survives, so the stored byte stays 2 — the 26.3 oracle reports exactly
    // `axe_shield_flags = 2` (`tools/bots/results/baseline-vanilla/combat.json`).
    let flags = living_flags(&v, veid).expect("LIVING_FLAGS");
    assert_eq!(flags & 0b1, 0, "the disable clears handActive: {flags:#06b}");
    assert_eq!(
        flags & 0b10,
        0b10,
        "usingOffhand survives the stop (vanilla keeps bit 2): {flags:#06b}"
    );
    assert!(
        use_complete(&v).is_empty(),
        "a disabled shield never completes its use: {:?}",
        use_complete(&v)
    );
}

#[test]
fn all_axe_tiers_disable_a_raised_shield_and_block_reraise() {
    for axe in [
        "wooden_axe",
        "stone_axe",
        "iron_axe",
        "golden_axe",
        "diamond_axe",
        "netherite_axe",
        "copper_axe",
    ] {
        let (mut srv, mut a, mut v) = setup();
        let veid = srv.eid(V);

        srv.give(V, "shield", 1);
        v.sync(&mut srv, 4);
        v.to_offhand(&mut srv, "shield");
        v.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 0.5 });
        v.use_item(&mut srv, 1);
        v.sync(&mut srv, 6);
        assert!(srv.player(V).use_item_stack.is_some(), "{axe}: shield raised");

        srv.give(A, axe, 1);
        a.sync(&mut srv, 4);
        a.hold(&mut srv, axe);
        a.sync(&mut srv, 15);
        a.look_at(&mut srv, mc_data::math::Vec3 { x: 2.5, y: 202.2, z: 0.5 });
        v.clear_journal();
        a.attack(&mut srv, veid);
        v.sync(&mut srv, 4);

        assert!(
            srv.player(V).use_item_stack.is_none(),
            "{axe} must stop the raised shield block"
        );
        let cooldown = v.all::<wp::Cooldown>();
        assert_eq!(cooldown.len(), 1, "{axe}: expected one Cooldown packet, got {cooldown:?}");
        assert_eq!(cooldown[0].group.to_string(), "minecraft:shield", "{axe}: group");
        assert_eq!(cooldown[0].duration_ticks, 100, "{axe}: 5.0s * 20 = 100 ticks");
        let has_break_sound = v.all::<wp::Sound>().iter().any(|s| match &s.sound {
            mc_protocol::item::SoundEvent::Reference(id) => {
                mc_data::registry::entry_name("minecraft:sound_event", id - 1)
                    == Some("minecraft:item.shield.break")
            }
            mc_protocol::item::SoundEvent::Direct { name, .. } => {
                name.to_string() == "minecraft:item.shield.break"
            }
        });
        assert!(has_break_sound, "{axe}: expected shield.break sound");

        // Re-raising while on cooldown must be ignored.
        v.use_item(&mut srv, 1);
        v.sync(&mut srv, 2);
        assert!(
            srv.player(V).use_item_stack.is_none(),
            "{axe}: shield must not re-raise while on disable cooldown"
        );
    }

    // Wooden axe vs main-hand shield also disables cleanly.
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    srv.give(V, "shield", 1);
    v.sync(&mut srv, 4);
    v.hold(&mut srv, "shield");
    v.look_at(&mut srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 0.5 });
    v.use_item(&mut srv, 0);
    v.sync(&mut srv, 6);
    assert!(srv.player(V).use_item_stack.is_some(), "main-hand shield raised");

    srv.give(A, "wooden_axe", 1);
    a.sync(&mut srv, 4);
    a.hold(&mut srv, "wooden_axe");
    a.sync(&mut srv, 15);
    a.look_at(&mut srv, mc_data::math::Vec3 { x: 2.5, y: 202.2, z: 0.5 });
    v.clear_journal();
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 4);
    assert!(
        srv.player(V).use_item_stack.is_none(),
        "wooden_axe must disable a main-hand shield"
    );
    let cooldown = v.all::<wp::Cooldown>();
    assert_eq!(cooldown.len(), 1);
    assert_eq!(cooldown[0].group.to_string(), "minecraft:shield");
    assert_eq!(cooldown[0].duration_ticks, 100);
}

/// A non-fully-blocked shield hit (`!fully_blocked`) runs `blockedByItem` with
/// knockback strength `0.5` directed *away* from the attacker on both X and Z axes.
/// Before the sign fix, `blocked_by_item` passed `(victim - attacker)` instead of
/// `(attacker - victim)`, reducing/inverting the knockback from `+0.65` to `+0.15`
/// (or `-0.5` before the follow-up `0.4` hit).
#[test]
fn partially_blocked_shield_hit_knocks_defender_away_on_x_and_z() {
    let cases = [
        ((0.5, 201.0, 0.5), (2.5, 201.0, 0.5), 1.0_f64, 0.0_f64),
        ((2.5, 201.0, 0.5), (0.5, 201.0, 0.5), -1.0_f64, 0.0_f64),
        ((0.5, 201.0, 0.5), (0.5, 201.0, 2.5), 0.0_f64, 1.0_f64),
        ((0.5, 201.0, 2.5), (0.5, 201.0, 0.5), 0.0_f64, -1.0_f64),
    ];
    for (att_pos, vic_pos, sx, sz) in cases {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut a = FakeClient::connect(&mut srv, A);
        let mut v = FakeClient::connect(&mut srv, V);
        srv.give(A, "diamond_sword", 1);
        a.hold(&mut srv, "diamond_sword");
        srv.tp(A, att_pos.0, att_pos.1, att_pos.2);
        srv.tp(V, vic_pos.0, vic_pos.1, vic_pos.2);
        srv.give(V, "shield", 1);
        a.sync(&mut srv, 4);
        v.sync(&mut srv, 4);
        v.to_offhand(&mut srv, "shield");
        v.look_at(&mut srv, mc_data::math::Vec3 { x: att_pos.0, y: att_pos.1 + 1.2, z: att_pos.2 });
        a.look_at(&mut srv, mc_data::math::Vec3 { x: vic_pos.0, y: vic_pos.1 + 1.2, z: vic_pos.2 });
        v.use_item(&mut srv, 1);
        v.sync(&mut srv, 6);
        assert!(srv.player(V).use_item_stack.is_some(), "shield raised for {att_pos:?}->{vic_pos:?}");

        // Fast-PvP hurt cooldown path: when a hit lands while `damage_cooldown_time > 10`
        // and `damage <= last_hurt`, `shield_disarmed_check` is true while `fully_blocked`
        // and `apply_knockback` remain false — isolating the `blocked_by_item` 0.5 KB vector.
        {
            let vp = srv.player_mut(V);
            vp.damage_cooldown_time = 20;
            vp.last_hurt = 7.0;
            vp.delta = mc_data::math::Vec3::ZERO;
        }
        let veid = srv.eid(V);
        a.attack(&mut srv, veid);
        let dv = srv.player(V).delta;
        if sx != 0.0 {
            assert!(
                dv.x * sx > 0.2,
                "expected away-from-attacker KB on X (sign {sx}) for {att_pos:?}->{vic_pos:?}, got {dv:?}"
            );
        } else {
            assert!(
                dv.z * sz > 0.2,
                "expected away-from-attacker KB on Z (sign {sz}) for {att_pos:?}->{vic_pos:?}, got {dv:?}"
            );
        }
    }
}
