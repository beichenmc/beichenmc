//! `ArmorStand.interact` / `swapItem` (`ArmorStand`): a right-click puts the held piece on the stand
//! (its equippable slot), takes the clicked piece off (`getClickedSlot`, by height), honours `disabledSlots`
//! (the mask bit is `EquipmentSlot.getFilterBit`, `EquipmentSlot`) and refuses a hand piece while
//! `ShowArms` is off (`isDisabled`).

use beichen_player::entity::living::{SLOT_HEAD, SLOT_MAINHAND};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "StandBot";
const STAND: f64 = 2.5;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("clear {N}"));
    (srv, c)
}

fn summon_stand(srv: &mut TestServer, nbt: &str) -> i32 {
    srv.summon_eid("minecraft:armor_stand", STAND, 201.0, 0.5, nbt)
}

/// The piece in a living equipment index, or `None` when the slot is empty.
fn piece(srv: &TestServer, eid: i32, idx: usize) -> Option<String> {
    let e = srv.server.entity_of(eid).expect("stand");
    let EntData::ArmorStand { equipment, .. } = &e.data else { panic!("not a stand") };
    (!equipment[idx].is_empty()).then(|| equipment[idx].item.name().to_string())
}

/// The name of the player's held item, or `None` when the hand is empty.
fn held(srv: &TestServer) -> Option<String> {
    let p = srv.server.players.players.get(&srv.eid(N)).expect("player");
    let flat = 36 + p.inventory.selected as usize;
    p.inventory.slots[flat].0.as_ref().map(|s| s.item.name().to_string())
}

#[test]
fn a_helmet_held_up_to_a_stand_goes_on_its_head() {
    let (mut srv, mut c) = boot();
    let stand = summon_stand(&mut srv, "{}");
    srv.give(N, "iron_helmet", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "iron_helmet");
    c.sync(&mut srv, 2);
    c.interact_entity_at(&mut srv, stand, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    assert_eq!(piece(&srv, stand, SLOT_HEAD).as_deref(), Some("minecraft:iron_helmet"), "the helmet goes on the head");
    assert_eq!(held(&srv), None, "a single piece leaves the hand empty");
}

#[test]
fn an_empty_hand_clicking_the_head_takes_the_helmet_off() {
    let (mut srv, mut c) = boot();
    let stand = summon_stand(&mut srv, "{equipment:{head:{id:\"minecraft:iron_helmet\",count:1}}}");
    assert_eq!(piece(&srv, stand, SLOT_HEAD).as_deref(), Some("minecraft:iron_helmet"), "the stand wears a helmet");
    c.sync(&mut srv, 2);
    // 1.7 blocks up: the head band (`ArmorStand.getClickedSlot`, y >= 1.6).
    c.interact_entity_at(&mut srv, stand, 0, Vec3 { x: 0.0, y: 1.7, z: 0.0 });
    assert_eq!(held(&srv).as_deref(), Some("minecraft:iron_helmet"), "the helmet comes off into the hand");
    assert_eq!(piece(&srv, stand, SLOT_HEAD), None, "the head is empty");
}

#[test]
fn a_disabled_head_slot_refuses_a_helmet() {
    let (mut srv, mut c) = boot();
    // `DisabledSlots` bit 4 is the head (`EquipmentSlot.HEAD` id 4): `1 << 4 = 16`.
    let stand = summon_stand(&mut srv, "{DisabledSlots:16}");
    srv.give(N, "iron_helmet", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "iron_helmet");
    c.sync(&mut srv, 2);
    c.interact_entity_at(&mut srv, stand, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    assert_eq!(piece(&srv, stand, SLOT_HEAD), None, "a disabled head takes no helmet");
    assert_eq!(held(&srv).as_deref(), Some("minecraft:iron_helmet"), "the helmet stays in the hand");
}

#[test]
fn a_held_sword_is_refused_while_the_arms_are_hidden() {
    let (mut srv, mut c) = boot();
    // `ShowArms` is off by default: the main hand is disabled (`ArmorStand.isDisabled`).
    let stand = summon_stand(&mut srv, "{}");
    srv.give(N, "iron_sword", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "iron_sword");
    c.sync(&mut srv, 2);
    c.interact_entity_at(&mut srv, stand, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    assert_eq!(piece(&srv, stand, SLOT_MAINHAND), None, "a hidden-arms stand takes no sword");
    assert_eq!(held(&srv).as_deref(), Some("minecraft:iron_sword"), "the sword stays in the hand");
}

#[test]
fn armor_stand_equip_set_equipment_excludes_body_and_saddle() {
    use mc_protocol::item::EquipmentSlot;
    use mc_protocol::packets::play_clientbound_world as wp;
    use mc_protocol::Decode;

    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("clear {N}"));
    let stand = summon_stand(&mut srv, "{}");
    srv.give(N, "iron_chestplate", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "iron_chestplate");
    c.sync(&mut srv, 2);
    c.clear_journal();

    c.interact_entity_at(&mut srv, stand, 0, Vec3 { x: 0.0, y: 1.0, z: 0.0 });
    c.sync(&mut srv, 2);

    let eq_packets: Vec<wp::SetEquipment> = c
        .packets()
        .into_iter()
        .filter(|(id, _)| *id == wp::SetEquipment::ID)
        .filter_map(|(_, body)| wp::SetEquipment::decode(&mut &body[..]).ok())
        .filter(|p| p.entity == stand)
        .collect();
    assert!(!eq_packets.is_empty(), "equipping armor stand must send SetEquipment");
    for pkt in &eq_packets {
        assert!(
            pkt.slots.iter().all(|entry| !matches!(entry.slot, EquipmentSlot::Body | EquipmentSlot::Saddle)),
            "armor stand SetEquipment must not contain Body or Saddle slots: {:?}",
            pkt.slots.iter().map(|e| e.slot).collect::<Vec<_>>()
        );
    }
    let last = eq_packets.last().unwrap();
    assert!(
        last.slots.iter().any(|entry| {
            entry.slot == EquipmentSlot::Chest
                && entry.stack.0.as_ref().is_some_and(|s| s.item.name() == "minecraft:iron_chestplate")
        }),
        "armor stand SetEquipment must carry the equipped iron chestplate"
    );
}
