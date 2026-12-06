//! Copper golem item transport (port of `TransportItemsBetweenContainers` with
//! `CopperGolemAi`'s interaction states).
//!
//! - A copper chest with items is picked from (at most 16, the
//!   `TRANSPORTED_ITEM_MAX_STACK_SIZE`), and the golem walks to a plain chest and
//!   deposits the stack.
//! - Each interaction runs 60 ticks: the chest opens at tick 1 (block event 1,
//!   open sound), the state's sound plays at tick 9, and the chest closes at 60
//!   (block event 0, close sound).
//! - With the destination blocked by a solid block above, no target matches
//!   and the golem enters the 140-tick transport cooldown.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "GolemT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Place a chest-family block with `items` (a `{id,count}` list) in its block
/// entity, the way a placed chest with contents is stored.
fn chest(srv: &mut TestServer, pos: BlockPos, block: &str, items: &str) {
    srv.cmd(&format!("setblock {} {} {} {block}", pos.x, pos.y, pos.z));
    let nbt = mc_nbt::snbt::parse_compound(&format!(
        "{{id:\"{block}\",x:{},y:{},z:{},Items:[{items}]}}",
        pos.x, pos.y, pos.z
    ))
    .expect("chest nbt");
    srv.server.overworld_mut().world.set_block_entity(pos, nbt);
}

fn items_at(srv: &TestServer, pos: BlockPos) -> Vec<(i8, String, i32)> {
    let Some(be) = srv.server.overworld().world.block_entity(pos) else { return Vec::new() };
    let Some(list) = be.get_list("Items") else { return Vec::new() };
    list.iter()
        .filter_map(|t| match t {
            mc_nbt::Tag::Compound(c) => {
                let slot = c.get_byte("Slot").unwrap_or(0);
                let id = c.get_str("id").unwrap_or("").to_string();
                let count = c.get_int("count").unwrap_or(0);
                Some((slot, id, count))
            }
            _ => None,
        })
        .collect()
}

fn total_of(srv: &TestServer, pos: BlockPos, id: &str) -> i32 {
    items_at(srv, pos).iter().filter(|(_, i, _)| i == id).map(|(_, _, c)| *c).sum()
}

/// `(hand stack id, hand count, transport cooldown, golem state)` of the golem.
fn golem(srv: &TestServer) -> Option<(String, i32, i32, u8)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.kind.type_name() == "minecraft:copper_golem" && !e.removed)?;
    let EntData::Mob(m) = &e.data else { return None };
    let hand = &m.living.equipment[0];
    let (cooldown, state) = match &m.variant {
        MobVariant::CopperGolem { transport_cooldown, state, .. } => (*transport_cooldown, *state),
        _ => return None,
    };
    Some((hand.item.name().to_string(), hand.count, cooldown, state))
}

fn summon(srv: &mut TestServer, x: f64, z: f64) {
    let out = srv.cmd(&format!(r#"summon minecraft:copper_golem {x} 201.0 {z} {{Tags:["t"]}}"#));
    assert!(out.contains("Summoned"), "golem summon: {out}");
}

fn heard(c: &FakeClient, name: &str) -> bool {
    let want = SoundEvent::named(name);
    c.all::<wp::Sound>().iter().any(|s| s.sound == want)
}

/// The copper chest gives up 16 apples, the golem walks over and deposits them.
#[test]
fn golem_takes_sixteen_from_a_copper_chest_and_deposits_in_a_chest() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let source = BlockPos::new(6, 201, 0);
    let dest = BlockPos::new(-4, 201, 0);
    chest(&mut srv, source, "minecraft:copper_chest", r#"{Slot:0b,id:"minecraft:apple",count:20}"#);
    chest(&mut srv, dest, "minecraft:chest", "");
    summon(&mut srv, 2.5, 0.5);
    c.sync(&mut srv, 2);

    // Drive to a SETTLED state instead of breaking on the first item landing in the
    // destination. The old loop stopped as soon as `total_of(dest) > 0`, which is a
    // mid-deposit tick: the hand may still hold the stack, and a later run of the
    // same loop observed neither the held 16 nor the second interaction state, so
    // `max_hand`/`saw_*_state` assertions raced the break. Settled means the deposit
    // has finished (destination holds all 16), the hand is empty again, and both
    // interaction states were seen at least once.
    let settled = |s: &TestServer| -> bool {
        let hand_empty = golem(s).is_some_and(|(id, _, _, _)| id.is_empty() || id == "minecraft:air");
        total_of(s, dest, "minecraft:apple") == 16 && hand_empty
    };
    let mut max_hand = 0;
    let mut saw_pickup_state = false;
    let mut saw_drop_state = false;
    for _ in 0..1200 {
        srv.tick();
        if let Some((id, count, _, state)) = golem(&srv) {
            if id == "minecraft:apple" {
                max_hand = max_hand.max(count);
            }
            if state == 1 {
                saw_pickup_state = true;
            }
            if state == 3 {
                saw_drop_state = true;
            }
        }
        if settled(&srv) && saw_pickup_state && saw_drop_state {
            break;
        }
    }
    // The sounds and block events cross the socket on their own clock: the barrier waits for the journal to hold them.
    c.sync_settled(&mut srv, 2);

    assert_eq!(max_hand, 16, "one pickup takes at most 16 items");
    assert_eq!(total_of(&srv, source, "minecraft:apple"), 4, "the copper chest keeps the remaining 4");
    assert_eq!(total_of(&srv, dest, "minecraft:apple"), 16, "the plain chest received the 16 apples");
    assert!(golem(&srv).is_some_and(|(id, _, _, _)| id.is_empty() || id == "minecraft:air"), "the hand is empty after depositing");
    assert!(saw_pickup_state, "GETTING_ITEM (state 1) was shown while picking up");
    assert!(saw_drop_state, "DROPPING_ITEM (state 3) was shown while depositing");

    assert!(heard(&c, "minecraft:entity.copper_golem.no_item_get"), "the pickup sound (COPPER_GOLEM_ITEM_GET)");
    assert!(heard(&c, "minecraft:entity.copper_golem.item_drop"), "the deposit sound (COPPER_GOLEM_ITEM_DROP)");
    assert!(heard(&c, "minecraft:block.copper_chest.open"), "the copper chest opened with its sound");
    assert!(heard(&c, "minecraft:block.chest.open"), "the plain chest opened with its sound");
    assert!(heard(&c, "minecraft:block.chest.close"), "the plain chest closed with its sound");

    let events = c.all::<wp::BlockEvent>();
    assert!(events.iter().any(|e| e.pos == source && e.b0 == 1 && e.b1 == 1), "copper chest open event");
    assert!(events.iter().any(|e| e.pos == source && e.b0 == 1 && e.b1 == 0), "copper chest close event");
    assert!(events.iter().any(|e| e.pos == dest && e.b0 == 1 && e.b1 == 1), "plain chest open event");
    assert!(events.iter().any(|e| e.pos == dest && e.b0 == 1 && e.b1 == 0), "plain chest close event");
}

/// A destination with a solid block above is blocked; with no other chest the
/// golem cools down for 140 ticks and carries nothing.
#[test]
fn blocked_destination_enters_the_one_hundred_forty_tick_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let source = BlockPos::new(6, 201, 0);
    let dest = BlockPos::new(-4, 201, 0);
    chest(&mut srv, source, "minecraft:copper_chest", r#"{Slot:0b,id:"minecraft:apple",count:5}"#);
    chest(&mut srv, dest, "minecraft:chest", "");
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", dest.x, dest.y + 1, dest.z));
    summon(&mut srv, 2.5, 0.5);
    c.sync(&mut srv, 2);

    let mut saw_cooldown = false;
    for _ in 0..1500 {
        srv.tick();
        if let Some((_, _, cooldown, _)) = golem(&srv) {
            if cooldown > 0 {
                saw_cooldown = true;
                break;
            }
        }
    }
    assert!(saw_cooldown, "the golem entered the transport cooldown");
    assert_eq!(total_of(&srv, dest, "minecraft:apple"), 0, "nothing was deposited into the blocked chest");
    let (_, count, cooldown, _) = golem(&srv).expect("golem");
    assert!(count == 0 || cooldown > 0, "a blocked destination is not used");
    assert!(cooldown <= 140, "the cooldown is the 140-tick idle cooldown ({cooldown})");
}
