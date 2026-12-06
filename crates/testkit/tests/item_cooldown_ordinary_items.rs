//! Item cooldowns start only for stacks that carry a `use_cooldown` (`UseCooldown.apply`,
//! `ItemStack.applyAfterUseComponentSideEffects`, `ItemStack`) or a vanilla cooldown
//! of their own (ender pearl, `ThrowableItemProjectile`). Ordinary items must leave
//! `item_cooldowns` empty when they are used, placed or eaten.
//!
//! Item defaults are read from the generated item table: `stick`, `oak_planks`, `diamond_sword`
//! and `apple` carry no `minecraft:use_cooldown`; `ender_pearl` carries `seconds: 1.0`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_data::item::Item;
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, Slot};
use mc_protocol::packets::play_serverbound::SetCreativeModeSlot;

const N: &str = "CdBot";
const UP: u8 = 1;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// Every armed cooldown group and its remaining ticks, sorted.
fn armed(srv: &mut TestServer) -> Vec<(String, i32)> {
    let mut v: Vec<(String, i32)> =
        srv.player_mut(N).item_cooldowns.iter().map(|(k, t)| (k.clone(), *t)).collect();
    v.sort();
    v
}

#[test]
fn using_a_stick_starts_no_item_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "stick", 1);
    c.hold(&mut srv, "stick");
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert_eq!(armed(&mut srv), Vec::new(), "a stick has no use_cooldown");
}

#[test]
fn placing_planks_starts_no_item_cooldown() {
    let (mut srv, mut c) = boot();
    srv.cmd("fill 2 200 2 8 200 8 minecraft:stone");
    srv.tick_n(2);
    c.sync(&mut srv, 4);
    srv.give(N, "oak_planks", 1);
    c.hold(&mut srv, "oak_planks");
    c.place(&mut srv, BlockPos::new(5, 200, 5), UP);
    srv.tick_n(2);
    assert_eq!(srv.count_item(N, "oak_planks"), 0, "the planks were placed");
    assert_eq!(armed(&mut srv), Vec::new(), "a block item has no use_cooldown");
}

#[test]
fn swinging_a_sword_starts_no_item_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert_eq!(armed(&mut srv), Vec::new(), "a sword has no use_cooldown");
}

#[test]
fn eating_an_apple_starts_no_item_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.player_mut(N).food_data.food_level = 10;
    srv.player_mut(N).food = 10;
    srv.give(N, "apple", 1);
    c.hold(&mut srv, "apple");
    c.use_item(&mut srv, 0);
    srv.tick_n(40);
    assert!(srv.player_mut(N).food > 10, "the apple was eaten");
    assert_eq!(armed(&mut srv), Vec::new(), "food has no use_cooldown");
}

/// The control: an item that does carry `use_cooldown` (ender pearl, 1.0 s = 20 ticks) still arms.
///
/// The use is handled by the next tick (`begin_use_item` sends it, and `tick` waits until the packet is queued on the
/// server before it runs the tick that handles it). That tick arms the group at 20, and the player tick of the same tick
/// decrements it once (`health.rs`, the `item_cooldowns.retain` in the player tick), so exactly 19 ticks remain. The
/// group expires after those 19 ticks. This does not wait for the ACK: its tick varies under load, which is what made
/// the earlier `use_item`-based count land anywhere from 13 to 20.
#[test]
fn throwing_an_ender_pearl_still_arms_its_cooldown() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "ender_pearl", 1);
    c.hold(&mut srv, "ender_pearl");
    c.begin_use_item(0);
    srv.tick();
    let cooldowns = armed(&mut srv);
    assert_eq!(cooldowns.len(), 1, "the pearl arms exactly one group: {cooldowns:?}");
    let (group, remaining) = cooldowns[0].clone();
    assert_eq!(group, "minecraft:ender_pearl", "the pearl's use_cooldown group");
    assert_eq!(remaining, 19, "a 20-tick group, decremented by the player tick of the tick that armed it");

    let mut more = 0;
    while !armed(&mut srv).is_empty() {
        srv.tick();
        more += 1;
        assert!(more <= 20, "the group is still armed 20 ticks after it should have expired");
    }
    assert_eq!(more, remaining, "the group expires once its remaining ticks have run");
}

/// The `ClientboundCooldownPacket`s the client received, as `(group, ticks)`, in arrival order.
fn cooldown_packets(c: &FakeClient) -> Vec<(String, i32)> {
    use mc_protocol::packets::play_clientbound_world::Cooldown;
    use mc_protocol::Decode as _;
    c.packets()
        .into_iter()
        .filter(|(id, _)| *id == Cooldown::ID)
        .map(|(_, body)| {
            let mut r: &[u8] = &body;
            let p = Cooldown::decode(&mut r).expect("a cooldown packet decodes");
            (p.group.to_string(), p.duration_ticks)
        })
        .collect()
}

/// `ItemCooldowns.tick` ends a group and `ServerItemCooldowns.onCooldownEnded` sends `ClientboundCooldownPacket(group, 0)`
/// (`ItemCooldowns`). The client gets the start (20 ticks, the pearl's `use_cooldown`) and then the end.
#[test]
fn the_pearl_cooldown_end_sends_group_zero() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "ender_pearl", 1);
    c.hold(&mut srv, "ender_pearl");
    c.clear_journal();
    c.begin_use_item(0);
    let mut ticks = 0;
    while !armed(&mut srv).is_empty() || ticks == 0 {
        c.sync(&mut srv, 1);
        ticks += 1;
        assert!(ticks <= 25, "the pearl's group never expired");
    }
    assert_eq!(
        cooldown_packets(&c),
        vec![("minecraft:ender_pearl".to_string(), 20), ("minecraft:ender_pearl".to_string(), 0)],
        "the start packet, then the end packet when the group runs out"
    );
}

/// BMC-44: the creative packet's validated stack codec must reject a
/// non-positive/non-finite `use_cooldown.seconds` before it can become
/// `i32::MIN` and underflow the player's cooldown countdown. On the vulnerable
/// build the packet is accepted; using the wind charge then panics in debug.
#[test]
fn creative_use_cooldown_nonfinite_is_rejected_before_it_can_overflow() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.player_mut(N).inventory.selected = 0;
    c.sync(&mut srv, 4);

    let mut patch = DataComponentPatch::default();
    assert!(patch.set_named(
        "use_cooldown",
        DataComponent::UseCooldown { seconds: f32::NEG_INFINITY, cooldown_group: None },
    ));
    let packet = SetCreativeModeSlot {
        slot_num: 36,
        item_stack: Slot(Some(ItemStack {
            item: Item::from_name("minecraft:wind_charge").unwrap(),
            count: 1,
            patch,
        })),
    };
    c.send(SetCreativeModeSlot::ID, &packet);
    c.sync(&mut srv, 4);

    if c.kicked.is_some() {
        assert_eq!(c.kicked.as_deref(), Some("disconnect.genericReason"));
        assert!(!srv.server.players.players.contains_key(&c.eid), "the invalid stack disconnects its sender");
        return;
    }

    // Fail-before path: prove the vulnerable server accepted the stack, then
    // exercise `UseCooldown.apply` and the debug overflow in `ItemCooldowns.tick`.
    let stack = srv.player(N).inventory.slots[36].0.as_ref().expect("invalid creative stack was accepted");
    assert!(matches!(
        stack.patch.get_named("use_cooldown"),
        Some(DataComponent::UseCooldown { seconds, .. }) if *seconds == f32::NEG_INFINITY
    ));
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    panic!("the invalid creative stack was accepted instead of rejected by validatedStreamCodec");
}
