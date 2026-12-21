//! Allay behaviour tests (port of `Allay` / `AllayAi`).
//!
//! The pickup half: the allay flies to a dropped item of a type it can carry and
//! absorbs it into the held stack (`equipment[MAINHAND]`), capped at 64 of one type.
//! The deposit half: a held item goes to the liked note block (above it) or the liked
//! player; the liked memories come from the give interaction and from hearing the
//! note block; the duplicate dance needs a dancing allay and an amethyst shard.

use beichen_player::entity::living::{MobVariant, SLOT_MAINHAND};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::advancements::{self, tree};
use beichen_server::gameplay::blocks;
use beichen_server::gameplay::mobs::allay;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "AllayT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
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

fn held(srv: &TestServer, eid: i32) -> Option<(String, i32)> {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => {
            let stack = &m.living.equipment[SLOT_MAINHAND];
            if stack.is_empty() {
                None
            } else {
                Some((stack.item.name().to_string(), stack.count))
            }
        }
        _ => None,
    })
}

/// The allay's one-slot inventory (`Allay.inventory`, `Allay`): what it collected.
fn carried(srv: &TestServer, eid: i32) -> Option<(String, i32)> {
    use beichen_player::entity::living::MobVariant;
    use beichen_server::world::list_container::ListBackedContainer as _;
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Allay { inventory, .. } => {
                let stack = inventory.get_item(0);
                (!stack.is_empty()).then(|| (stack.item.name().to_string(), stack.count))
            }
            _ => None,
        },
        _ => None,
    })
}

/// What `Allay.mobInteract` leaves in the main hand after a give.
fn set_hand(srv: &mut TestServer, eid: i32, name: &str) {
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.equipment[SLOT_MAINHAND] = ItemStack {
                item: mc_data::item::Item::from_name(name).expect(name),
                count: 1,
                patch: Default::default(),
            };
        }
    }
}

/// A pickable item entity (`pickup_delay` 0).
fn drop_stack(srv: &mut TestServer, name: &str, count: i32, at: Vec3) -> i32 {
    let eid = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId(0),
        EntData::Item {
            stack: ItemStack {
                item: mc_data::item::Item::from_name(name).expect(name),
                count,
                patch: Default::default(),
            },
            pickup_delay: 0,
            age: 0,
            thrower: None,
            target: None,
            health: 5,
        },
        at,
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    assert!(eid > 0, "item spawned");
    eid
}

/// `Allay.wantsToPickUp` (`Allay`): an allay holding an item flies to a matching dropped
/// item and absorbs it into its inventory (the dropped entity is consumed); the held stack is untouched.
#[test]
fn allay_picks_up_a_dropped_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:allay 0.5 201.0 4.5 {Tags:["t"]}"#);
    assert!(s.contains("Summoned"), "allay summon: {s}");
    let allay = find(&srv, "minecraft:allay", "t");
    set_hand(&mut srv, allay, "minecraft:diamond");
    // A dropped diamond four blocks away.
    let item_eid = drop_stack(&mut srv, "minecraft:diamond", 1, Vec3::new(0.5, 201.3, 8.5));
    c.sync(&mut srv, 2);
    assert_eq!(carried(&srv, allay), None, "the inventory starts empty");

    let mut picked = false;
    for _ in 0..300 {
        srv.tick();
        if carried(&srv, allay).is_some() {
            picked = true;
            break;
        }
    }
    assert!(picked, "the allay never picked up the diamond");
    assert_eq!(carried(&srv, allay), Some(("minecraft:diamond".to_string(), 1)), "the inventory holds one diamond");
    assert_eq!(held(&srv, allay), Some(("minecraft:diamond".to_string(), 1)), "the main hand is untouched");
    assert!(
        srv.server.entity_of(item_eid).is_none(),
        "the dropped item entity was absorbed"
    );
}

/// The note block the allay is sent to (within the 16-block hearing range of the allay
/// below, so the flight to its deposit cell takes several ticks).
const NOTE: BlockPos = BlockPos::new(12, 201, 0);

fn allay_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:allay" && !e.removed)
        .count()
}

fn variant_of(srv: &TestServer, eid: i32) -> Option<&MobVariant> {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => Some(&m.variant),
        _ => None,
    }
}

fn liked_noteblock(srv: &TestServer, eid: i32) -> Option<BlockPos> {
    match variant_of(srv, eid) {
        Some(MobVariant::Allay { liked_noteblock, .. }) => liked_noteblock.map(|(_, p)| p),
        _ => None,
    }
}

fn liked_player(srv: &TestServer, eid: i32) -> Option<uuid::Uuid> {
    match variant_of(srv, eid) {
        Some(MobVariant::Allay { liked_player, .. }) => *liked_player,
        _ => None,
    }
}

fn dancing(srv: &TestServer, eid: i32) -> bool {
    matches!(variant_of(srv, eid), Some(MobVariant::Allay { dancing: true, .. }))
}

fn can_duplicate(srv: &TestServer, eid: i32) -> bool {
    matches!(variant_of(srv, eid), Some(MobVariant::Allay { can_duplicate: true, .. }))
}

fn done(srv: &TestServer, eid: i32, id: &str) -> bool {
    let t = tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(&t, idx))
}

fn run_until(srv: &mut TestServer, c: &mut FakeClient, limit: u32, what: &str, cond: impl Fn(&TestServer) -> bool) {
    for _ in 0..limit {
        if cond(srv) {
            return;
        }
        c.sync(srv, 1);
    }
    assert!(cond(srv), "{what} was not reached within {limit} ticks");
}

/// Right-click `pos` with the held item through the production `use_item_on` path
/// (the note block test uses the same dispatch).
fn use_at(srv: &mut TestServer, pos: BlockPos) {
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos,
            direction: 1,
            cursor: Vec3::new(0.5, 1.0, 0.5),
            inside: false,
            world_border_hit: false,
        },
        1,
        0,
    );
}

/// `Allay.mobInteract` give → `AllayAi.onItemThrown` at a liked note block: the player
/// who gave the cake is the liked player, the note block is liked after the player plays
/// it (the allay hears `NOTE_BLOCK_PLAY` through its vibration listener), and the cake
/// thrown onto the block completes `husbandry/allay_deliver_cake_to_note_block`.
#[test]
fn an_allay_delivers_a_cake_to_a_note_block_and_completes_the_advancement() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("setblock 12 201 0 minecraft:note_block");
    let out = srv.cmd("summon minecraft:allay 1.5 201.0 2.5 {Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "allay summon: {out}");
    let allay_eid = find(&srv, "minecraft:allay", "t");
    c.sync(&mut srv, 2);

    // The player plays the note block; the allay 10 blocks away hears it and likes it.
    // The click itself must come from within the player's block reach, so the
    // player stands beside the note block for it and comes back for the give.
    srv.tp(N, 10.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    use_at(&mut srv, NOTE);
    run_until(&mut srv, &mut c, 200, "the allay likes the note block", |s| {
        liked_noteblock(s, allay_eid) == Some(NOTE)
    });
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 2);

    // The player gives a cake (`mobInteract`: one item in, LIKED_PLAYER set).
    srv.give(N, "cake", 1);
    c.hold(&mut srv, "cake");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, allay_eid, 0);
    c.barrier(&mut srv);
    assert_eq!(c.inv_count("cake"), 0, "the cake went to the allay");
    assert_eq!(liked_player(&srv, allay_eid), Some(srv.player(N).identity.uuid), "the giver is liked");
    assert_eq!(held(&srv, allay_eid), Some(("minecraft:cake".to_string(), 1)), "the allay holds one cake");
    // The delivered item is collected (`InventoryCarrier.pickUpItem`), not the given one: drop a second cake.
    drop_stack(&mut srv, "minecraft:cake", 1, Vec3::new(1.5, 201.3, 2.5));

    // The allay flies to the block and throws the cake; the advancement completes.
    let player_eid = srv.eid(N);
    run_until(&mut srv, &mut c, 900, "the cake is delivered", |s| {
        done(s, player_eid, "minecraft:husbandry/allay_deliver_cake_to_note_block")
    });
    assert_eq!(carried(&srv, allay_eid), None, "the cake left the allay's inventory");
}

/// `AllayAi.throwItem` → `BehaviorUtils.throwItem` (`BehaviorUtils`): the cake the allay hands
/// back is owned by the allay, so the liked player's pickup raises `thrown_item_picked_up_by_player`
/// with the allay as the entity, which completes `husbandry/allay_deliver_item_to_player`.
#[test]
fn an_allay_handing_an_item_back_to_its_liked_player_completes_the_advancement() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:allay 1.5 201.0 2.5 {Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "allay summon: {out}");
    let allay_eid = find(&srv, "minecraft:allay", "t");
    c.sync(&mut srv, 2);

    // The player gives a cake (`mobInteract`: the giver becomes the liked player). No note block is
    // liked, so the allay's deposit target is the liked player.
    srv.give(N, "cake", 1);
    c.hold(&mut srv, "cake");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, allay_eid, 0);
    c.barrier(&mut srv);
    assert_eq!(liked_player(&srv, allay_eid), Some(srv.player(N).identity.uuid), "the giver is liked");
    // `AllayAi.hasItemToThrow` is `!getInventory().isEmpty()` (`AllayAi`): the given cake never
    // leaves the hand, so a second cake is collected and handed back.
    drop_stack(&mut srv, "minecraft:cake", 1, Vec3::new(1.5, 201.3, 2.5));
    // No "still holding" check here: the liked player stands two blocks away, so the allay may throw the
    // cake back within the ticks the barrier ran. The advancement below proves the delivery.

    // The allay flies back to the player and throws the cake; the player picks it up.
    let player_eid = srv.eid(N);
    run_until(&mut srv, &mut c, 900, "the allay hands the cake back to its player", |s| {
        done(s, player_eid, "minecraft:husbandry/allay_deliver_item_to_player")
    });
    assert_eq!(carried(&srv, allay_eid), None, "the cake left the allay's inventory");
    assert_eq!(held(&srv, allay_eid), Some(("minecraft:cake".to_string(), 1)), "the given cake stays in the hand");
}

/// `Allay.mobInteract` duplication: a dancing allay (`setJukeboxPlaying`) takes an
/// amethyst shard (`#duplicates_allays`), spawns a copy and both start the 6000-tick
/// duplication cooldown.
#[test]
fn an_amethyst_shard_duplicates_a_dancing_allay() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:allay 1.5 201.0 2.5 {Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "allay summon: {out}");
    let allay_eid = find(&srv, "minecraft:allay", "t");
    c.sync(&mut srv, 2);

    // The dance check runs every 20 ticks (`Allay.aiStep`); start the window just after
    // one so the dance cannot stop between the jukebox event and the interaction.
    while srv.server.core.tick_count % 20 != 5 {
        c.sync(&mut srv, 1);
    }
    allay::jukebox_event(&mut srv.server, LevelId(0), BlockPos::new(2, 201, 0), true);
    assert!(dancing(&srv, allay_eid), "the allay dances for the jukebox in range");

    srv.give(N, "amethyst_shard", 1);
    c.hold(&mut srv, "amethyst_shard");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, allay_eid, 0);
    c.barrier(&mut srv);
    assert_eq!(allay_count(&srv), 2, "the shard duplicates the dancing allay");
    assert!(!can_duplicate(&srv, allay_eid), "the parent's duplication cooldown started");
    assert_eq!(c.inv_count("amethyst_shard"), 0, "the shard is consumed");
}

/// `Allay.duplicationCooldown` of an allay (`DuplicationCooldown`).
fn duplication_cooldown(srv: &TestServer, eid: i32) -> i64 {
    match variant_of(srv, eid) {
        Some(MobVariant::Allay { duplication_cooldown, .. }) => *duplication_cooldown,
        _ => panic!("not an allay"),
    }
}

fn persistence_required(srv: &TestServer, eid: i32) -> bool {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.persistence_required,
        _ => panic!("not a mob"),
    }
}

fn left_handed(srv: &TestServer, eid: i32) -> bool {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.left_handed,
        _ => panic!("not a mob"),
    }
}

fn feet_of(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").feet_pos()
}

fn block_distance(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// `Allay.duplicateAllay` (`Allay`) over 20 duplications: exactly one new
/// allay per shard, the copy takes `setPersistenceRequired`, `snapTo(this.position())`,
/// `resetDuplicationCooldown` (6000, `DATA_CAN_DUPLICATE` false) and neither side runs
/// `finalizeSpawn` (its 5 % `setLeftHanded` roll, `Mob`, would show on a copy).
///
/// The parent's cooldown is set back to 0 between rounds: vanilla needs 6000 ticks
/// (`Allay.setDuplicationCooldown`), which the state injection shortens. The dance is
/// re-armed each round just after the every-20-tick `shouldStopDancing` check
/// (`Allay.aiStep`), so it cannot lapse before the interaction.
#[test]
fn an_amethyst_shard_duplicates_the_dancing_allay_once_per_interaction() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("summon minecraft:allay 1.5 201.0 2.5 {NoAI:1b,Tags:[\"t\"]}");
    assert!(out.contains("Summoned"), "allay summon: {out}");
    let parent = find(&srv, "minecraft:allay", "t");
    c.sync(&mut srv, 2);
    assert_eq!(allay_count(&srv), 1, "one allay before the duplications");

    for round in 0..20 {
        srv.give(N, "amethyst_shard", 1);
        c.hold(&mut srv, "amethyst_shard");
        c.sync(&mut srv, 2);
        // `Allay.aiStep` stops the dance when no real jukebox plays, checked every 20
        // ticks: arm the event just after one of those checks so it cannot lapse in the
        // one or two ticks the interaction needs.
        while srv.server.core.tick_count % 20 != 5 {
            c.sync(&mut srv, 1);
        }
        allay::jukebox_event(&mut srv.server, LevelId(0), BlockPos::new(2, 201, 0), true);
        assert!(dancing(&srv, parent), "round {round}: the allay dances for the jukebox in range");
        // `Allay.setDuplicationCooldown(0)` between rounds.
        let e = srv.server.entity_of_mut(parent).expect("parent allay");
        let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
        let MobVariant::Allay { duplication_cooldown: cooldown, can_duplicate: ready, .. } = &mut m.variant else {
            panic!("not an allay")
        };
        *cooldown = 0;
        *ready = true;
        let before: Vec<i32> = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| e.kind.type_name() == "minecraft:allay" && !e.removed)
            .map(|e| e.eid)
            .collect();
        let parent_feet = feet_of(&srv, parent);

        c.interact_entity(&mut srv, parent, 0);
        c.barrier(&mut srv);

        assert_eq!(allay_count(&srv), before.len() + 1, "round {round}: one allay per shard");
        assert_eq!(c.inv_count("amethyst_shard"), 0, "round {round}: the shard is consumed");
        let live: Vec<i32> = srv
            .server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == "minecraft:allay")
            .map(|e| e.eid)
            .collect();
        let copy = *live.iter().find(|eid| !before.contains(eid)).expect("the duplicated allay");
        // `Allay.aiStep` decrements the cooldown every tick after the spawn, so the
        // barrier's ticks leave it a little below 6000.
        let copy_cooldown = duplication_cooldown(&srv, copy);
        assert!(
            (5000..=6000).contains(&copy_cooldown),
            "round {round}: the copy's 6000-tick cooldown started ({copy_cooldown})"
        );
        assert!(!can_duplicate(&srv, copy), "round {round}: the copy cannot duplicate yet");
        let parent_cooldown = duplication_cooldown(&srv, parent);
        assert!(
            (5000..=6000).contains(&parent_cooldown),
            "round {round}: the parent's 6000-tick cooldown restarted ({parent_cooldown})"
        );
        assert!(!can_duplicate(&srv, parent), "round {round}: the parent cannot duplicate yet");
        assert!(persistence_required(&srv, copy), "round {round}: the copy is persistence-required");
        assert!(
            !left_handed(&srv, copy),
            "round {round}: `finalizeSpawn`'s 5 % left-handed roll never runs on a copy"
        );
        let copy_feet = feet_of(&srv, copy);
        // `snapTo(this.position())`: the copy is created on the parent's feet. The copy is a
        // normal (AI) allay and hovers during the barrier's ticks, so the bound is two
        // blocks — enough to rule out a spawn anywhere else, tight enough to catch one.
        let drift = block_distance(copy_feet, parent_feet);
        assert!(
            drift < 2.0,
            "round {round}: the copy snaps to the parent's position ({drift} blocks off)"
        );
    }
    assert_eq!(allay_count(&srv), 21, "20 duplications make 21 allays");
}

/// `Allay.mobInteract` take-back (`Allay`): an empty main-hand interaction
/// clears the carried stack, plays `ALLAY_ITEM_TAKEN`, swings the main hand with the
/// item's interact animation (`SwingAnimation.DEFAULT`: WHACK / 6 in 26.3,
/// `DataComponents`), and the player gets the item back.
#[test]
fn an_empty_hand_takes_the_carried_item_back_with_the_default_swing() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:allay 1.5 201.0 2.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "allay summon: {out}");
    let allay_eid = find(&srv, "minecraft:allay", "t");
    // The given item sits in the main hand; a second diamond is collected into the inventory. With no liked
    // player the allay keeps what it absorbs (no deposit target), so the inventory stays for the take-back.
    set_hand(&mut srv, allay_eid, "minecraft:diamond");
    drop_stack(&mut srv, "minecraft:diamond", 1, Vec3::new(1.5, 201.3, 2.5));
    for _ in 0..200 {
        srv.tick();
        if carried(&srv, allay_eid).is_some() {
            break;
        }
    }
    assert_eq!(carried(&srv, allay_eid), Some(("minecraft:diamond".to_string(), 1)), "the inventory holds one diamond");
    c.sync(&mut srv, 2);

    c.clear_journal();
    c.interact_entity(&mut srv, allay_eid, 0);
    c.barrier(&mut srv);
    assert_eq!(held(&srv, allay_eid), None, "the allay gave the diamond back");
    assert_eq!(carried(&srv, allay_eid), None, "the inventory was thrown out (`removeAllItems`)");
    assert_eq!(c.inv_count("diamond"), 1, "the main-hand diamond returned to the player");
    let thrown = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:diamond"))
        .count();
    assert_eq!(thrown, 1, "the collected diamond was thrown out of the allay");
    let swings: Vec<wp::SwingAnimation> = c
        .all::<wp::SwingAnimation>()
        .into_iter()
        .filter(|s| s.entity_id == allay_eid)
        .collect();
    assert_eq!(swings.len(), 1, "one main-hand swing for the take-back");
    assert_eq!(swings[0].hand, 0, "the main hand");
    assert_eq!(swings[0].animation, wp::SWING_ANIMATION_WHACK, "the default interact animation");
    assert_eq!(swings[0].duration, wp::SWING_ANIMATION_DEFAULT_DURATION, "the default duration");
}
