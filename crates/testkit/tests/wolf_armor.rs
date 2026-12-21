//! Wolf armour (`Wolf`): equipping a body armour
//! (`Wolf.mobInteract`), repairing it on a sitting wolf, absorbing hits with
//! the crackiness sound and particles (`Wolf.actuallyHurt`, `Crackiness`), shearing
//! it off through `Entity.interact` → `Mob.attemptToShearEquipment` (`Entity`,
//! `Mob`), the body slot reaching viewers, and `husbandry/repair_wolf_armor`.
//!
//! The wolf is tamed by the test player through its own bone roll (`Wolf.tryToTame`), so ownership
//! reads the real owner UUID. Hits go through `combat::handle_attack`, the call the Attack packet
//! handler makes.

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{advancements, combat};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, DataComponentPatch, EquipmentSlot, ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "WolfArmA";
const FEET_Y: f64 = 201.0;
const ARMOR: &str = "minecraft:wolf_armor";

fn boot() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let eid = srv.eid(N);
    (srv, c, eid)
}

fn wolves(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:wolf" && !e.removed)
        .map(|e| e.eid)
        .collect()
}

fn with_mob<T>(srv: &TestServer, eid: i32, f: impl FnOnce(&MobData) -> T) -> T {
    match &srv.server.entity_of(eid).expect("wolf").data {
        EntData::Mob(m) => f(m),
        _ => panic!("wolf {eid} is not a mob"),
    }
}

fn body(srv: &TestServer, eid: i32) -> ItemStack {
    with_mob(srv, eid, |m| m.living.equipment[SLOT_BODY].clone())
}

fn health(srv: &TestServer, eid: i32) -> f32 {
    with_mob(srv, eid, |m| m.living.health)
}

fn sitting(srv: &TestServer, eid: i32) -> bool {
    with_mob(srv, eid, |m| matches!(m.variant, MobVariant::Wolf { sitting: true, .. }))
}

/// The `damage` component of a stack (`ItemStack.getDamageValue`), 0 when absent.
fn damage_of(stack: &ItemStack) -> i32 {
    match stack.patch.get_named("damage") {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

fn held(srv: &TestServer) -> Option<ItemStack> {
    srv.player(N).inventory.main_hand().0.clone()
}

fn item_entities(srv: &TestServer) -> Vec<&'static str> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:item" && !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name()),
            _ => None,
        })
        .collect()
}

/// Every item entity of the overworld with the state that decides whether it is
/// still there a few ticks later: position, age, pickup delay, removal flag and
/// tick count. Used by the failure messages of the two load-sensitive assertions
/// (a drop that vanished must say *why*: never spawned, picked up, merged, or
/// culled by the chunk-unload sweep).
fn item_dump(srv: &TestServer) -> String {
    let mut out = format!("\n    tick_count={}", srv.server.core.tick_count);
    for (pid, p) in srv.server.players.players.iter() {
        let held: Vec<String> = p
            .inventory
            .slots
            .iter()
            .filter_map(|s| s.0.as_ref())
            .map(|s| format!("{}x{}", s.item.name(), s.count))
            .collect();
        out.push_str(&format!(
            "\n    player eid={pid} at ({:.3},{:.3},{:.3}) inventory=[{}]",
            p.pos.x,
            p.pos.y,
            p.pos.z,
            held.join(", ")
        ));
    }
    for e in srv.server.overworld().entities.iter() {
        let EntData::Item { stack, age, pickup_delay, .. } = &e.data else { continue };
        out.push_str(&format!(
            "\n    item eid={} {} x{} at ({:.3},{:.3},{:.3}) age={age} pickup_delay={pickup_delay} \
             ticks={} removed={}",
            e.eid,
            stack.item.name(),
            stack.count,
            e.pos.x,
            e.pos.y,
            e.pos.z,
            e.tick_count(),
            e.removed,
        ));
    }
    if !out.contains("item eid=") {
        out.push_str("\n    (no item entity at all in the overworld store)");
    }
    out
}

/// The sound packets the client received, one per line — the failure message of
/// the crack assertion (`a missing crack sound` must show what *was* sent).
fn sound_dump(c: &FakeClient) -> String {
    let mut out = String::new();
    for s in c.all::<wp::Sound>() {
        out.push_str(&format!("\n    sound {s:?}"));
    }
    if out.is_empty() {
        out.push_str("\n    (no sound packet received)");
    }
    out
}

/// Summons a NoAI wolf beside the player and tames it with the bones of the `Wolf.mobInteract`
/// roll (one in three per bone, `Wolf`).
fn tamed_wolf(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:wolf 1.5 {FEET_Y} 0.5 {{NoAI:1b}}"));
    assert!(out.contains("Summoned"), "summon wolf: {out}");
    let wolf = *wolves(srv).last().expect("the wolf is live");
    srv.give(N, "bone", 64);
    c.hold(srv, "bone");
    for _ in 0..64 {
        if with_mob(srv, wolf, |m| matches!(m.variant, MobVariant::Wolf { tame: true, .. })) {
            break;
        }
        c.interact_entity(srv, wolf, 0);
        srv.tick_n(1);
    }
    assert!(
        with_mob(srv, wolf, |m| matches!(m.variant, MobVariant::Wolf { tame: true, .. })),
        "the wolf tamed"
    );
    // `Wolf.tryToTame` ends with `setOrderedToSit(true)` (`Wolf`); these tests start from a standing
    // wolf, so the order is lifted here after being checked.
    assert!(sitting(srv, wolf), "a bone-tamed wolf is ordered to sit");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(wolf).expect("wolf").data
        && let MobVariant::Wolf { sitting, .. } = &mut m.variant
    {
        *sitting = false;
    }
    wolf
}

/// Puts a wolf armour with `damage` durability on the wolf's body slot.
fn wear_armour(srv: &mut TestServer, wolf: i32, damage: i32) {
    let mut stack = ItemStack {
        item: mc_data::item::Item::from_name(ARMOR).expect("wolf armor"),
        count: 1,
        patch: DataComponentPatch::default(),
    };
    if damage > 0 {
        stack.patch.set_named("damage", DataComponent::Int(damage));
    }
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(wolf).expect("wolf").data {
        m.living.equipment[SLOT_BODY] = stack;
    }
}

/// A bare-handed hit (1.0 damage) from the player on `wolf`, the Attack packet path.
fn punch(srv: &mut TestServer, wolf: i32, attacker: i32) {
    {
        let p = srv.server.players.players.get_mut(&attacker).expect("attacker");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.on_ground = true;
        p.delta = Vec3::default();
    }
    combat::handle_attack(&mut srv.server, attacker, wolf);
}

fn sound_seen(c: &FakeClient, name: &str) -> bool {
    c.all::<wp::Sound>().iter().any(|s| s.sound == SoundEvent::named(name))
}

fn done(srv: &TestServer, eid: i32, id: &str) -> bool {
    let t = advancements::tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(&t, idx))
}

fn criterion_done(srv: &TestServer, eid: i32, id: &str, criterion: &str) -> bool {
    advancements::state_of(&srv.server, eid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done(criterion))
}

/// `Wolf.mobInteract`'s equip branch (`Wolf`): an owned adult wolf takes one held wolf
/// armour onto its body slot, consumes that one item, guarantees the drop
/// (`Mob.setItemSlotAndDropWhenKilled`, `Mob`), and refuses a second piece.
#[test]
fn owned_adult_wolf_takes_one_wolf_armour_and_refuses_a_second() {
    let (mut srv, mut c, _) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    srv.give(N, "wolf_armor", 1);
    c.hold(&mut srv, "wolf_armor");
    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 4);

    assert_eq!(body(&srv, wolf).item.name(), ARMOR, "the armour is worn");
    assert!(held(&srv).is_none(), "the one armour is consumed from the hand");
    let drop = with_mob(&srv, wolf, |m| m.living.drop_chances[SLOT_BODY]);
    assert_eq!(drop, 2.0, "setGuaranteedDrop(BODY): the armour always drops");

    // A second piece is refused while one is worn: it stays in hand (`Wolf`).
    srv.give(N, "wolf_armor", 1);
    c.hold(&mut srv, "wolf_armor");
    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 4);
    assert_eq!(held(&srv).map(|s| s.item.name()), Some(ARMOR), "a second piece is kept in hand");
    assert_eq!(body(&srv, wolf).count, 1, "the worn copy is one item");
}

/// `Wolf.mobInteract`'s repair (`Wolf`): the armour recovers `(int)(64 · 0.125)` = 8
/// durability per scute, only on a sitting wolf. A click on a standing wolf passes to the owner's sit
/// toggle, so the second click on the same wolf is the one that repairs.
#[test]
fn sitting_wolf_repairs_its_armour_one_eighth_per_scute() {
    let (mut srv, mut c, _) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    wear_armour(&mut srv, wolf, 40);
    srv.give(N, "armadillo_scute", 1);
    c.hold(&mut srv, "armadillo_scute");
    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 4);

    assert_eq!(damage_of(&body(&srv, wolf)), 40, "a standing wolf is not repaired");
    assert!(sitting(&srv, wolf), "the same click toggles the owner's sit");

    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 4);
    assert_eq!(damage_of(&body(&srv, wolf)), 32, "40 - (int)(64 * 0.125) = 32");
    assert!(held(&srv).is_none(), "the scute is consumed");
}

/// `Wolf.actuallyHurt`'s armour branch (`Wolf`): the hit leaves health alone and wears
/// the armour by `Mth.ceil(damage)`; a 1-point hit on fresh armour is no crack change, so no crack
/// sound, and the hurt sound is the armour's (`Wolf.getHurtSound`, `Wolf`).
#[test]
fn a_hit_on_an_armoured_wolf_wears_the_armour_and_spares_its_health() {
    let (mut srv, mut c, player) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    wear_armour(&mut srv, wolf, 0);
    let hp0 = health(&srv, wolf);
    punch(&mut srv, wolf, player);
    c.sync(&mut srv, 2);

    assert_eq!(health(&srv, wolf), hp0, "the armour takes the hit, not the health");
    assert_eq!(damage_of(&body(&srv, wolf)), 1, "hurtAndBreak(ceil(1.0))");
    assert!(sound_seen(&c, "minecraft:item.wolf_armor.damage"), "getHurtSound is the armour's");
    assert!(!sound_seen(&c, "minecraft:item.wolf_armor.crack"), "63/64 remaining is still uncracked");
}

/// `Crackiness.WOLF_ARMOR` (`Crackiness`): the level changes at 0.95, 0.69 and 0.32 of
/// the durability left. Crossing 0.95 (4 of 64 worn, `60/64 = 0.9375`) plays the crack sound and the
/// scute particles at the wolf (`Wolf`).
#[test]
fn crossing_a_crack_threshold_plays_the_crack_sound_and_scute_particles() {
    let (mut srv, mut c, player) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    // 61/64 = 0.953 is still uncracked; one more point crosses 0.95.
    wear_armour(&mut srv, wolf, 3);
    punch(&mut srv, wolf, player);
    // `punch` dispatches `handle_attack` synchronously, so the wear is already applied; the
    // sound packets it queued travel through the loopback socket ferry, whose landing tick
    // depends on how loaded the machine is. Wait on the observable result (the packet in the
    // journal) with a tick bound instead of assuming a fixed tick budget: a `sync(2)` raced
    // the ferry and failed ~1 run in 100 under an 8-way load, while the server-side trace
    // showed the `SOUND_SEND … wolf_armor.crack` was always emitted on the hit tick.
    c.until(&mut srv, "the crack sound", 20, |c| sound_seen(c, "minecraft:item.wolf_armor.crack"));

    assert_eq!(damage_of(&body(&srv, wolf)), 4, "the armour wore by one");
    assert!(
        sound_seen(&c, "minecraft:item.wolf_armor.crack"),
        "the crack sound plays on the change (damage {}, body {:?}, sounds:{})",
        damage_of(&body(&srv, wolf)),
        body(&srv, wolf),
        sound_dump(&c),
    );
    assert!(c.seen_ids().contains(&wp::LevelParticles::ID), "the scute particles are sent");
}

/// `Mob.attemptToShearEquipment` through `Entity.interact` (`Entity`,
/// `Mob`): shears take the armour off the body slot and drop it at the passenger
/// attachment, the shears lose one durability, and `player_sheared_equipment` completes the
/// `remove_wolf_armor` criterion of `husbandry/remove_wolf_armor`.
#[test]
fn shears_take_the_armour_off_and_complete_remove_wolf_armor() {
    let (mut srv, mut c, eid) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    wear_armour(&mut srv, wolf, 0);
    srv.give(N, "shears", 1);
    c.hold(&mut srv, "shears");
    c.interact_entity(&mut srv, wolf, 0);
    // `interact_entity` barriers on the dispatch, so the body slot and the drop are already
    // applied server-side when it returns; the item entity is then read straight from the
    // store. Keep the read itself tick-bounded (the item spawns through the same dispatch and
    // a future async path must not silently pass) and dump the store on failure.
    let mut history = String::new();
    for i in 0..4 {
        if item_entities(&srv).contains(&ARMOR) {
            break;
        }
        c.sync(&mut srv, 1);
        history.push_str(&format!("\n  after {i} more tick(s):{}", item_dump(&srv)));
    }

    assert!(body(&srv, wolf).is_empty(), "the body slot is cleared{history}");
    assert!(
        item_entities(&srv).contains(&ARMOR),
        "the armour drops into the world (items:{}){history}",
        item_dump(&srv),
    );
    assert_eq!(held(&srv).map(|s| damage_of(&s)), Some(1), "the shears lose one durability");
    assert!(
        criterion_done(&srv, eid, "minecraft:husbandry/remove_wolf_armor", "remove_wolf_armor"),
        "player_sheared_equipment fires for the armour"
    );
}

/// `Mob.getBodyArmorItem` on the wire: a viewer receives the armour in the body slot of the wolf's
/// `SetEquipment` (`LivingEntity.handleEquipmentChanges`, `LivingEntity`).
#[test]
fn viewers_receive_the_worn_armour_in_the_body_slot() {
    let (mut srv, mut c, _) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    srv.give(N, "wolf_armor", 1);
    c.hold(&mut srv, "wolf_armor");
    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 4);

    let body_seen = c.all::<wp::SetEquipment>().iter().any(|m| {
        m.entity == wolf
            && m.slots.iter().any(|s| {
                s.slot == EquipmentSlot::Body && s.stack.0.as_ref().is_some_and(|st| st.item.name() == ARMOR)
            })
    });
    assert!(body_seen, "the wolf's SetEquipment carries the armour in the body slot");
}

/// `husbandry/repair_wolf_armor` (`repair_wolf_armor.json`): a scute repairs a sitting wolf's armour
/// to full durability, and the `player_interacted_with_entity` criterion sees the wolf's body armour
/// at `minecraft:damage: 0` with the scute in hand.
#[test]
fn repairing_wolf_armour_to_full_completes_repair_wolf_armor() {
    let (mut srv, mut c, eid) = boot();
    let wolf = tamed_wolf(&mut srv, &mut c);
    // One scute repairs 8, so 8 worn is full repair.
    wear_armour(&mut srv, wolf, 8);
    // The bone still in hand is neither food nor a collar dye, so this click toggles the sit.
    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 2);
    assert!(sitting(&srv, wolf), "the wolf sits");
    assert!(!done(&srv, eid, "minecraft:husbandry/repair_wolf_armor"), "fresh player");

    srv.give(N, "armadillo_scute", 1);
    c.hold(&mut srv, "armadillo_scute");
    c.interact_entity(&mut srv, wolf, 0);
    c.sync(&mut srv, 4);

    assert_eq!(damage_of(&body(&srv, wolf)), 0, "the armour is fully repaired");
    assert!(
        done(&srv, eid, "minecraft:husbandry/repair_wolf_armor"),
        "player_interacted_with_entity completes repair_wolf_armor"
    );
}

/// Summons an untamed NoAI wolf beside the player, gives the player `bones` bones and holds them.
fn untamed_wolf_and_bones(srv: &mut TestServer, c: &mut FakeClient, bones: i32, nbt: &str) -> i32 {
    let out = srv.cmd(&format!("summon minecraft:wolf 1.5 {FEET_Y} 0.5 {{NoAI:1b{nbt}}}"));
    assert!(out.contains("Summoned"), "summon wolf: {out}");
    let wolf = *wolves(srv).last().expect("the wolf is live");
    srv.give(N, "bone", bones);
    c.hold(srv, "bone");
    wolf
}

fn bones_held(srv: &TestServer) -> i32 {
    held(srv).filter(|s| s.item.name() == "minecraft:bone").map(|s| s.count).unwrap_or(0)
}

/// `Wolf.mobInteract` (`Wolf`): the bone branch needs `!this.isAngry()`. An angry wolf lets the bone fall
/// through to `super.mobInteract` — nothing is consumed and no tame roll is made — until the anger ends.
#[test]
fn an_angry_wolf_ignores_a_bone() {
    let (mut srv, mut c, _) = boot();
    let wolf = untamed_wolf_and_bones(&mut srv, &mut c, 40, "");
    let game_time = srv.server.level(Default::default()).world_ticks.game_time();
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(wolf).expect("wolf").data
        && let MobVariant::Wolf { anger_end_time, .. } = &mut m.variant
    {
        *anger_end_time = game_time + 2000;
    }
    for _ in 0..12 {
        c.interact_entity(&mut srv, wolf, 0);
    }
    assert_eq!(bones_held(&srv), 40, "an angry wolf consumed no bone");
    assert!(!with_mob(&srv, wolf, |m| matches!(m.variant, MobVariant::Wolf { tame: true, .. })), "an angry wolf tamed");

    // Anger over: the next bone is consumed and the tame roll is made.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(wolf).expect("wolf").data
        && let MobVariant::Wolf { anger_end_time, .. } = &mut m.variant
    {
        *anger_end_time = 0;
    }
    c.interact_entity(&mut srv, wolf, 0);
    assert_eq!(bones_held(&srv), 39, "a calm wolf takes the bone");
}

/// A wolf already tamed by someone else is `isTame()`: the bone never reaches the tame roll
/// (`Wolf` handles the tamed branch, is only its `else`), so it cannot be stolen with bones.
#[test]
fn a_wolf_tamed_by_someone_else_cannot_be_retamed_with_bones() {
    let (mut srv, mut c, _) = boot();
    let stranger = "[I;1,2,3,4]";
    let wolf = untamed_wolf_and_bones(&mut srv, &mut c, 40, &format!(",Tame:1b,Owner:{stranger}"));
    let owner_before = with_mob(&srv, wolf, |m| match &m.variant {
        MobVariant::Wolf { owner, .. } => *owner,
        _ => None,
    });
    assert!(owner_before.is_some(), "the wolf starts owned by a stranger");
    for _ in 0..12 {
        c.interact_entity(&mut srv, wolf, 0);
    }
    assert_eq!(bones_held(&srv), 40, "a bone was consumed on someone else's wolf");
    let owner_after = with_mob(&srv, wolf, |m| match &m.variant {
        MobVariant::Wolf { owner, .. } => *owner,
        _ => None,
    });
    assert_eq!(owner_after, owner_before, "the wolf kept its owner");
}
