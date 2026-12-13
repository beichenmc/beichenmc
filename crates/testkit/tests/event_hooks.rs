//! K3 event-seam proofs (`docs/event-hooks.md`).
//!
//! A test `GameMode` that cancels `regain_health`, `item_consume` and
//! `item_damage` proves all three hooks are honored at their vanilla call sites:
//!
//! * `EntityRegainHealthEvent` (`LivingEntity`) — a cancelled heal
//!   drops the health write, from a direct `heal_player` call and from the
//!   regeneration-effect tick path;
//! * `PlayerItemConsumeEvent` (`LivingEntity`) — a cancelled
//!   consume applies nothing (no food, no effects), keeps the stack and
//!   resyncs the container (`forceHeldSlot`);
//! * `PlayerItemDamageEvent` (`ItemStack`) — a cancelled write
//!   leaves bows and crossbows undamaged, like every other hand wear path.
//!
//! The last test installs the same cancelling mode with
//! `EventMask::EMPTY`: `listens()` excluding both kinds means the call sites
//! never enter the hook at all (counters stay 0, vanilla behavior returns).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use beichen_server::gameplay::{EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};

/// Hook entries observed by the test body.
#[derive(Default)]
struct Counts {
    regain_health: AtomicUsize,
    item_consume: AtomicUsize,
    item_damage: AtomicUsize,
}

/// `GameMode` double: cancels the seam hooks when `cancel` is set, and
/// counts every entry so the mask test can prove the call sites stay shut.
struct SeamMode {
    cancel: bool,
    mask: EventMask,
    counts: Arc<Counts>,
}

impl GameMode for SeamMode {
    fn listens(&self) -> EventMask {
        self.mask
    }

    fn on_regain_health(&mut self, _server: &mut Server, _player: i32, _amount: f32) -> bool {
        self.counts.regain_health.fetch_add(1, Ordering::SeqCst);
        !self.cancel
    }

    fn on_item_consume_stack(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _stack: &mc_protocol::item::ItemStack,
    ) -> bool {
        self.counts.item_consume.fetch_add(1, Ordering::SeqCst);
        !self.cancel
    }

    fn on_item_damage(
        &mut self,
        _server: &mut Server,
        _player: i32,
        _item_name: &str,
        _amount: i32,
    ) -> bool {
        self.counts.item_damage.fetch_add(1, Ordering::SeqCst);
        !self.cancel
    }
}

fn boot() -> (TestServer, Arc<Counts>) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let counts = Arc::new(Counts::default());
    (srv, counts)
}

fn install(srv: &mut TestServer, cancel: bool, mask: EventMask, counts: &Arc<Counts>) {
    srv.server.set_game(Box::new(SeamMode {
        cancel,
        mask,
        counts: counts.clone(),
    }));
}

fn seam_mask() -> EventMask {
    EventMask::EMPTY
        .with(EventKind::RegainHealth)
        .with(EventKind::ItemConsume)
}

fn item_damage_mask() -> EventMask {
    EventMask::EMPTY.with(EventKind::ItemDamage)
}

/// `EntityRegainHealthEvent` — a cancelled `regain_health` drops the heal,
/// both from the raw entry point and from the regeneration-effect tick.
#[test]
fn cancelled_regain_health_blocks_regen() {
    let (mut srv, counts) = boot();
    install(&mut srv, true, seam_mask(), &counts);
    let mut c = FakeClient::connect(&mut srv, "SeamRegen");
    srv.tp("SeamRegen", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.cmd("damage SeamRegen 5 minecraft:generic");
    c.sync(&mut srv, 4);
    let hp0 = srv.health("SeamRegen");
    assert!(hp0 < 20.0, "setup damage never landed: {hp0}");

    // Direct call — the entry point every heal source funnels through.
    let eid = srv.eid("SeamRegen");
    beichen_server::gameplay::health::heal_player(&mut srv.server, eid, 3.0);
    assert_eq!(
        srv.health("SeamRegen"),
        hp0,
        "cancelled regain_health must not write health"
    );
    assert_eq!(counts.regain_health.load(Ordering::SeqCst), 1);

    // Real call site: `MobEffectInstance.tickServer` → `TickAction::Heal` →
    // `heal_player` (LivingEntity.tickEffects).
    srv.cmd("effect give SeamRegen minecraft:regeneration 30 3");
    c.sync(&mut srv, 140);
    assert_eq!(
        srv.health("SeamRegen"),
        hp0,
        "regeneration effect healed through a cancelled hook"
    );
    assert!(
        counts.regain_health.load(Ordering::SeqCst) > 1,
        "regen ticks must reach the hook"
    );
}

/// `PlayerItemConsumeEvent` — a cancelled consume applies nothing, keeps the
/// stack and resyncs the container.
#[test]
fn cancelled_item_consume_aborts_with_resync() {
    let (mut srv, counts) = boot();
    install(&mut srv, true, seam_mask(), &counts);
    let mut c = FakeClient::connect(&mut srv, "SeamEat");
    srv.tp("SeamEat", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.give("SeamEat", "golden_apple", 1);
    c.sync(&mut srv, 6);
    assert_eq!(c.inv_count("golden_apple"), 1, "give landed");
    c.hold(&mut srv, "golden_apple");
    let food0 = srv.food("SeamEat");
    let state0 = c.inv_state_id;

    c.consume(&mut srv);
    c.sync(&mut srv, 10);

    assert_eq!(counts.item_consume.load(Ordering::SeqCst), 1, "hook fired once");
    assert_eq!(
        c.inv_count("golden_apple"),
        1,
        "cancelled consume must keep the stack"
    );
    assert_eq!(srv.food("SeamEat"), food0, "cancelled consume must not eat");
    assert!(
        !c.effects.contains_key(&21),
        "cancelled consume must not apply absorption: {:?}",
        c.effects
    );
    assert_ne!(
        c.inv_state_id, state0,
        "cancel must resync the container (forceHeldSlot)"
    );
}

/// `PlayerItemDamageEvent` — a cancelled write stops bow and crossbow wear.
/// Both call the hand-explicit `items::hurt_hand`, so the cancel must reach
/// the same gate as melee/tool wear (`UnbreakableScen`).
#[test]
fn cancelled_item_damage_blocks_bow_and_crossbow_wear() {
    let (mut srv, counts) = boot();
    install(&mut srv, true, item_damage_mask(), &counts);
    let mut c = FakeClient::connect(&mut srv, "SeamWear");
    srv.tp("SeamWear", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let held_damage = |srv: &TestServer, flat: usize| {
        let p = srv.player("SeamWear");
        beichen_menu::damage(p.inventory.slots[flat].0.as_ref().expect("held stack"))
    };

    srv.give("SeamWear", "bow", 1);
    srv.give("SeamWear", "arrow", 1);
    c.hold(&mut srv, "bow");
    c.sync(&mut srv, 4);
    c.use_item(&mut srv, 0);
    srv.tick_n(25);
    c.release_use(&mut srv);
    srv.tick_n(4);
    assert_eq!(held_damage(&srv, 36), 0, "cancelled ItemDamage keeps a bow undamaged");

    srv.give("SeamWear", "crossbow", 1);
    srv.give("SeamWear", "arrow", 1);
    c.hold(&mut srv, "crossbow");
    c.sync(&mut srv, 4);
    c.use_item(&mut srv, 0);
    srv.tick_n(30);
    c.release_use(&mut srv);
    srv.tick_n(1);
    c.use_item(&mut srv, 0);
    srv.tick_n(2);
    assert_eq!(held_damage(&srv, 36), 0, "cancelled ItemDamage keeps a crossbow undamaged");
    assert!(
        counts.item_damage.load(Ordering::SeqCst) >= 2,
        "both the bow and the crossbow reached the ItemDamage hook"
    );
}

/// `ItemStack.isDamageableItem` (`ItemStack`) excludes
/// `UNBREAKABLE`; Paper's `processDurabilityChange` returns before building
/// `PlayerItemDamageEvent`. An unbreakable bow must not dispatch the hook.
#[test]
fn intrinsically_unbreakable_items_skip_item_damage_event() {
    let (mut srv, counts) = boot();
    install(&mut srv, false, item_damage_mask(), &counts);
    let mut c = FakeClient::connect(&mut srv, "SeamUnbreakable");
    srv.tp("SeamUnbreakable", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.give("SeamUnbreakable", "bow", 1);
    srv.give("SeamUnbreakable", "arrow", 1);
    c.hold(&mut srv, "bow");
    c.sync(&mut srv, 4);
    let eid = srv.eid("SeamUnbreakable");
    {
        let p = srv.server.players.players.get_mut(&eid).expect("player");
        let bow = p.inventory.slots[36].0.as_mut().expect("held bow");
        bow.patch.set_named("unbreakable", mc_protocol::item::DataComponent::Unit);
        p.inventory.dirty.insert(36);
    }
    c.use_item(&mut srv, 0);
    srv.tick_n(25);
    c.release_use(&mut srv);
    srv.tick_n(4);
    let bow = srv.player("SeamUnbreakable").inventory.slots[36]
        .0
        .clone()
        .expect("held bow");
    assert_eq!(beichen_menu::damage(&bow), 0, "unbreakable bow stays undamaged");
    assert_eq!(
        counts.item_damage.load(Ordering::SeqCst),
        0,
        "an intrinsically unbreakable stack never reaches PlayerItemDamageEvent"
    );
}

/// `listens()` excluding a hook means the call site never enters it — the
/// same cancelling mode with `EventMask::EMPTY` is vanilla again.
#[test]
fn masked_out_hooks_never_fire() {
    let (mut srv, counts) = boot();
    install(&mut srv, true, EventMask::EMPTY, &counts);
    let mut c = FakeClient::connect(&mut srv, "SeamMask");
    srv.tp("SeamMask", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.cmd("damage SeamMask 5 minecraft:generic");
    c.sync(&mut srv, 4);
    let hp0 = srv.health("SeamMask");
    let eid = srv.eid("SeamMask");
    beichen_server::gameplay::health::heal_player(&mut srv.server, eid, 3.0);
    assert!(
        srv.health("SeamMask") > hp0,
        "unmasked hook must not run: heal dropped"
    );
    assert_eq!(
        counts.regain_health.load(Ordering::SeqCst),
        0,
        "masked-out regain_health must never be entered"
    );

    srv.set_food("SeamMask", 16, 5.0);
    c.sync(&mut srv, 4);
    srv.give("SeamMask", "golden_apple", 1);
    c.sync(&mut srv, 6);
    c.hold(&mut srv, "golden_apple");
    c.consume(&mut srv);
    c.sync(&mut srv, 10);
    assert_eq!(
        c.inv_count("golden_apple"),
        0,
        "unmasked consume must go through"
    );
    assert_eq!(
        counts.item_consume.load(Ordering::SeqCst),
        0,
        "masked-out item_consume must never be entered"
    );
}

/// The damage component of `flat` on `name` (0 when absent).
fn damage_at(srv: &mut TestServer, name: &str, flat: usize) -> i32 {
    let stack = srv.player_mut(name).inventory.slots[flat].0.clone().expect("a stack in the slot");
    beichen_menu::damage(&stack)
}

/// `ItemStack.isDamageableItem` (`ItemStack`) gates `hurtAndBreak`/`processDurabilityChange`
/// (`ItemStack`): an unbreakable sword takes no melee wear and never reaches `PlayerItemDamageEvent`.
/// The control (the same stack once `unbreakable` is removed) proves the hits land and the hook is wired.
#[test]
fn unbreakable_sword_melee_skips_wear_and_item_damage_event() {
    let (mut srv, counts) = boot();
    install(&mut srv, false, item_damage_mask(), &counts);
    let name = "SeamSword";
    let mut c = FakeClient::connect(&mut srv, name);
    srv.tp(name, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(name, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    let eid = srv.eid(name);
    srv.server.players.players.get_mut(&eid).expect("player").inventory.slots[36]
        .0
        .as_mut()
        .expect("held sword")
        .patch
        .set_named("unbreakable", mc_protocol::item::DataComponent::Unit);
    // `{}` skips `finalizeSpawn`; NoAI keeps the zombie from fighting back or drifting out of reach.
    let zombie = srv.summon("minecraft:zombie", 2.0, 201.0, 0.5, "{NoAI:1b,PersistenceRequired:1b}");
    let hit = |srv: &mut TestServer, c: &mut FakeClient| {
        c.sync(srv, 15);
        c.look_at(srv, mc_data::math::Vec3 { x: 2.0, y: 202.0, z: 0.5 });
        c.attack(srv, zombie);
        c.sync(srv, 4);
    };
    hit(&mut srv, &mut c);
    assert_eq!(counts.item_damage.load(Ordering::SeqCst), 0, "an unbreakable sword never reaches PlayerItemDamageEvent");
    assert_eq!(damage_at(&mut srv, name, 36), 0, "an unbreakable sword takes no melee wear");
    // Control: the same sword without `unbreakable` wears once per hit.
    srv.server.players.players.get_mut(&eid).expect("player").inventory.slots[36]
        .0
        .as_mut()
        .expect("held sword")
        .patch
        .remove_named("unbreakable");
    hit(&mut srv, &mut c);
    assert_eq!(damage_at(&mut srv, name, 36), 1, "the control hit wears the breakable sword");
    assert_eq!(counts.item_damage.load(Ordering::SeqCst), 1, "the control hit reaches PlayerItemDamageEvent");
}

/// `LivingEntity.doHurtEquipment` wears only `isDamageableItem()` pieces (`LivingEntity`): an unbreakable
/// chestplate keeps damage 0 while the breakable helmet beside it wears.
#[test]
fn unbreakable_armor_takes_no_wear_when_hurt() {
    let (mut srv, counts) = boot();
    install(&mut srv, false, item_damage_mask(), &counts);
    let name = "SeamArmor";
    let mut c = FakeClient::connect(&mut srv, name);
    srv.tp(name, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let eid = srv.eid(name);
    {
        let p = srv.server.players.players.get_mut(&eid).expect("player");
        for (flat, item, unbreakable) in [(6usize, "minecraft:diamond_chestplate", true), (5, "minecraft:diamond_helmet", false)] {
            let item = mc_data::item::Item::from_name(item).expect("item");
            let mut stack = mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() };
            if unbreakable {
                stack.patch.set_named("unbreakable", mc_protocol::item::DataComponent::Unit);
            }
            p.inventory.slots[flat] = mc_protocol::item::Slot(Some(stack));
        }
        p.equipment_dirty = true;
    }
    srv.cmd(&format!("damage {name} 8 minecraft:mob_attack"));
    c.sync(&mut srv, 4);
    assert!(damage_at(&mut srv, name, 5) > 0, "control: the breakable helmet wears from the hit");
    assert_eq!(damage_at(&mut srv, name, 6), 0, "the unbreakable chestplate takes no armour wear");
    assert_eq!(
        counts.item_damage.load(Ordering::SeqCst),
        1,
        "only the breakable helmet reaches PlayerItemDamageEvent (armour wear fires it too, \
         like held/shield wear); the unbreakable chestplate's zero outcome never does"
    );
}

/// `PlayerItemDamageEvent` — a cancelled write stops BOTH armour wear
/// (`doHurtEquipment`, 1 point from the hit) and thorns wear
/// (`ChangeItemDamage`, 2 points on the same piece) on the victim, exactly
/// like held/shield wear. The control hit (same mode allowing) lands the
/// full 1 + 2, proving the cancel — not a missing thorns roll — held it at 0.
#[test]
fn cancelled_item_damage_blocks_armor_and_thorns_wear() {
    let (mut srv, counts) = boot();
    install(&mut srv, true, item_damage_mask(), &counts);
    let (a_name, v_name) = ("SeamThornA", "SeamThornV");
    let mut a = FakeClient::connect(&mut srv, a_name);
    let mut v = FakeClient::connect(&mut srv, v_name);
    srv.tp(a_name, 0.5, 201.0, 0.5);
    srv.tp(v_name, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    srv.give(a_name, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.cmd(&format!(
        "give {v_name} minecraft:diamond_chestplate[enchantments={{thorns:10}}] 1"
    ));
    v.sync(&mut srv, 4);
    v.equip_armor(&mut srv, "diamond_chestplate", 6);
    v.sync(&mut srv, 4);
    let held = 36 + srv.player_mut(a_name).inventory.selected as usize;
    let full_hit = |srv: &mut TestServer, a: &mut FakeClient, v: &mut FakeClient| {
        a.sync(srv, 15);
        a.look_at(
            srv,
            mc_data::math::Vec3 {
                x: 2.5,
                y: 202.2,
                z: 0.5,
            },
        );
        let veid = srv.eid(v_name);
        a.attack(srv, veid);
        v.sync(srv, 12);
        a.sync(srv, 4);
    };

    let chest0 = damage_at(&mut srv, v_name, 6);
    let sword0 = damage_at(&mut srv, a_name, held);
    full_hit(&mut srv, &mut a, &mut v);
    assert_eq!(
        damage_at(&mut srv, v_name, 6) - chest0,
        0,
        "cancelled armour + thorns wear keeps the chestplate undamaged"
    );
    assert_eq!(
        damage_at(&mut srv, a_name, held) - sword0,
        0,
        "cancelled held wear keeps the sword undamaged"
    );
    assert!(
        counts.item_damage.load(Ordering::SeqCst) >= 2,
        "armour wear and thorns wear both reached the ItemDamage hook"
    );

    // Control: the same hit allowing lands armour 1 + thorns 2 (no double
    // wear from the gate — the outcome is written exactly once).
    install(&mut srv, false, item_damage_mask(), &counts);
    let chest1 = damage_at(&mut srv, v_name, 6);
    let sword1 = damage_at(&mut srv, a_name, held);
    full_hit(&mut srv, &mut a, &mut v);
    assert_eq!(
        damage_at(&mut srv, v_name, 6) - chest1,
        3,
        "allowed armour (1) + thorns (2) wear lands once each"
    );
    assert_eq!(
        damage_at(&mut srv, a_name, held) - sword1,
        1,
        "allowed held wear lands once"
    );
}

/// `Item.mineBlock` → `hurtAndBreak(1)` (`ItemStack`): an unbreakable shovel keeps damage 0 and fires no
/// `PlayerItemDamageEvent` when it breaks a block; the control dig after removing `unbreakable` wears it by 1.
#[test]
fn unbreakable_tool_breaking_a_block_takes_no_wear_and_fires_no_event() {
    use mc_data::block::Block;
    use mc_data::math::BlockPos;
    let (mut srv, counts) = boot();
    install(&mut srv, false, item_damage_mask(), &counts);
    let name = "SeamTool";
    let mut c = FakeClient::connect(&mut srv, name);
    srv.tp(name, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(name, "iron_shovel", 1);
    c.hold(&mut srv, "iron_shovel");
    let eid = srv.eid(name);
    srv.server.players.players.get_mut(&eid).expect("player").inventory.slots[36]
        .0
        .as_mut()
        .expect("held shovel")
        .patch
        .set_named("unbreakable", mc_protocol::item::DataComponent::Unit);
    let dirt = Block::from_name("minecraft:dirt").expect("dirt").default_state();
    let (first, second) = (BlockPos::new(2, 201, 0), BlockPos::new(2, 201, 1));
    srv.server.overworld_mut().world.set_block(first, dirt);
    srv.server.overworld_mut().world.set_block(second, dirt);
    c.dig(&mut srv, first, 1);
    assert!(srv.server.overworld().world.block_state(first).is_air(), "the unbreakable shovel broke the dirt");
    assert_eq!(damage_at(&mut srv, name, 36), 0, "an unbreakable tool takes no wear on a block break");
    assert_eq!(counts.item_damage.load(Ordering::SeqCst), 0, "no PlayerItemDamageEvent for an unbreakable tool");
    srv.server.players.players.get_mut(&eid).expect("player").inventory.slots[36]
        .0
        .as_mut()
        .expect("held shovel")
        .patch
        .remove_named("unbreakable");
    c.dig(&mut srv, second, 1);
    assert_eq!(damage_at(&mut srv, name, 36), 1, "control: a breakable shovel wears by 1");
    assert_eq!(counts.item_damage.load(Ordering::SeqCst), 1, "control: the break reaches PlayerItemDamageEvent");
}
