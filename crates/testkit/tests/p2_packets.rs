//! P2 packet-diff findings, as in-process assertions.
//!
//! Each test fails before its fix and is the in-process counterpart of one
//! `tools/bots/packet_diff.js` scenario; the scenario proves the wire shape
//! against the vanilla oracle, these prove it without a server pair.
//!
//! 1. `melee` — a landed hit emits the `DAMAGE_INDICATOR` burst
//!    (`Player.damageStatsAndHearts`, `Player`) and, for a
//!    sweeping hit, the single `SWEEP_ATTACK` particle
//!    (`Player.doSweepAttack`, `Player`). Both go to players
//!    within 32 blocks on the level (vanilla's `ServerLevel.sendParticles`).
//! 2. `chest` — each new window gets one `ContainerSetContent`
//!    (`ServerPlayer.sendInitialData`, `ServerPlayer`).
//!    A raw second use closes and replaces the window; the bot scenario
//!    exercises the normal single-use path.
//!
//! The potion (`entity_velocity`) and gapple (`set_slot`) rows are covered by
//! `consumables.rs` and the potion scenario: the gapple's consume path was
//! already correct on this tree (fixed in the P1 wave), and the potion's
//! missing motion is a knockback from the splash damage, asserted below.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "P2A";
const V: &str = "P2V";

fn pair() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.cmd("gamerule natural_health_regeneration false");
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 0.5, 201.0, 1.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    (srv, a, v)
}

/// Every `level_particles` the client received, as `(particle type id, count)`.
/// `ParticleOptions` carries the `minecraft:particle_type` registry id, which is
/// the same key the server encodes, so the registry is the way to name it.
fn particles(c: &FakeClient) -> Vec<(i32, i32)> {
    c.all::<wp::LevelParticles>()
        .into_iter()
        .map(|p| (p.particle.particle_type, p.count))
        .collect()
}

fn particle_id(name: &str) -> i32 {
    mc_data::registry::protocol_id("minecraft:particle_type", name)
        .unwrap_or_else(|| panic!("no such particle: {name}"))
}

/// `Player.damageStatsAndHearts` (`Player`): a hit that costs the
/// victim more than 2.0 health emits `(int)(actualDamage * 0.5)`
/// `DAMAGE_INDICATOR` particles. A 1-damage attack emits none, which is what
/// makes the threshold assertable.
///
/// Fails before the fix: `combat.rs` never sent this burst, so the client saw
/// no damage indicator at all (packet_diff `melee`: `world_particles` missing).
#[test]
fn a_landed_hit_sends_the_damage_indicator_burst() {
    let (mut srv, mut a, mut v) = pair();
    // A diamond sword at full charge is well over 2 damage against an
    // unarmoured player, so the burst is due.
    let veid = srv.eid(V);
    a.look_at(&mut srv, Vec3::new(0.5, 201.5, 1.5));
    a.attack(&mut srv, veid);
    a.sync(&mut srv, 8);
    v.sync(&mut srv, 8);

    let seen = particles(&a);
    let want = particle_id("minecraft:damage_indicator");
    let indicator: Vec<&(i32, i32)> = seen.iter().filter(|(id, _)| *id == want).collect();
    assert!(
        !indicator.is_empty(),
        "a hit costing more than 2.0 health must send the DAMAGE_INDICATOR burst \
         (Player); the attacker saw {seen:?}"
    );
    // `(int)(actualDamage * 0.5)` — a diamond sword lands 7, so 3.
    assert!(
        indicator.iter().any(|(_, count)| *count >= 2),
        "the burst's count is (int)(actualDamage * 0.5): {indicator:?}"
    );
}

/// `Player.doSweepAttack` (`Player`): a sweeping hit sends ONE
/// `SWEEP_ATTACK` particle (count 0) one unit along the attacker's facing.
///
/// Fails before the fix: only the sweep SOUND was played.
#[test]
fn a_sweep_attack_sends_one_sweep_particle() {
    let (mut srv, mut a, mut v) = pair();
    srv.cmd(&format!("effect give {A} minecraft:regeneration 1 0 true"));
    // Full attack strength + a sweeping sword is the gate
    // (`Player.isSweepAttack`): let the strength ticker fill.
    a.sync(&mut srv, 25);
    let veid = srv.eid(V);
    a.look_at(&mut srv, Vec3::new(0.5, 201.5, 1.5));
    a.attack(&mut srv, veid);
    a.sync(&mut srv, 8);
    v.sync(&mut srv, 8);

    let seen = particles(&a);
    let want = particle_id("minecraft:sweep_attack");
    let sweeps: Vec<&(i32, i32)> = seen.iter().filter(|(id, _)| *id == want).collect();
    assert!(
        !sweeps.is_empty(),
        "a sweeping hit must send the SWEEP_ATTACK particle (Player); \
         the attacker saw {seen:?}"
    );
    assert_eq!(sweeps.len(), 1, "exactly one sweep particle per hit (rule 11): {sweeps:?}");
    assert_eq!(sweeps[0].1, 0, "the sweep particle's count is 0: {sweeps:?}");
}

/// `ServerLevel.sendParticles` has no entity argument, but the port's audience
/// already filters a hidden actor's entity and sound packets (`hides_entity`).
/// Combat particles belong to the attacker, so a viewer that cannot see a
/// vanished attacker must not receive their DAMAGE_INDICATOR/SWEEP_ATTACK.
#[test]
fn hidden_attackers_combat_particles_stay_hidden() {
    let (mut srv, mut a, mut v) = pair();
    let aeid = srv.eid(A);
    let veid = srv.eid(V);
    srv.server
        .players.players
        .get_mut(&veid)
        .expect("victim online")
        .hidden_entities
        .insert(aeid);
    // Full strength makes the hit a sweep; the sword costs the victim >2.
    a.sync(&mut srv, 25);
    a.clear_journal();
    v.clear_journal();
    a.look_at(&mut srv, Vec3::new(0.5, 201.5, 1.5));
    a.attack(&mut srv, veid);
    a.sync(&mut srv, 8);
    v.sync(&mut srv, 8);

    let unwanted = [particle_id("minecraft:damage_indicator"), particle_id("minecraft:sweep_attack")];
    let seen_by_victim = particles(&v);
    assert!(
        !seen_by_victim.iter().any(|(id, _)| unwanted.contains(id)),
        "a viewer hiding the attacker saw its combat particles: {seen_by_victim:?}"
    );
    let seen_by_attacker = particles(&a);
    assert!(
        seen_by_attacker.iter().any(|(id, _)| *id == unwanted[0]),
        "the attacker still sees its damage indicator: {seen_by_attacker:?}"
    );
    assert!(
        seen_by_attacker.iter().any(|(id, _)| *id == unwanted[1]),
        "the attacker still sees its sweep particle: {seen_by_attacker:?}"
    );
}

/// An open sends one `ContainerSetContent` via `ServerPlayer.sendInitialData`
/// (`ServerPlayer`). A second use
/// calls `openMenu` again (`ChestBlock`),
/// which closes the old menu before creating a new one (`ServerPlayer`).
#[test]
fn opening_a_chest_sends_one_container_content() {
    let (mut srv, mut a, _v) = pair();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    srv.cmd("item replace block 3 201 0 container.0 with minecraft:diamond 5");
    a.sync(&mut srv, 4);
    srv.tp(A, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    let chest = BlockPos::new(3, 201, 0);

    let dump = |c: &FakeClient| -> Vec<(i32, i32)> {
        c.all::<wp::ContainerSetContent>()
            .into_iter()
            .map(|p| (p.container_id, p.state_id))
            .collect()
    };
    a.place(&mut srv, chest, 1);
    a.sync(&mut srv, 6);
    let after_open = dump(&a);
    // Container 0 is the ALWAYS-OPEN player inventory, synced on login; the
    // chest's first content packet belongs to a different window.
    let opened: Vec<&(i32, i32)> = after_open.iter().filter(|(cid, _)| *cid != 0).collect();
    assert_eq!(
        opened.len(), 1,
        "opening a chest sends exactly one ContainerSetContent for its own \
         container, got {after_open:?} (container 0 is the login sync)"
    );
    let (chest_id, chest_state) = *opened[0];

    // Advance the old window's state so a copied counter cannot pass as fresh.
    a.click_open(&mut srv, 0);
    assert_ne!(a.open_state_id, chest_state);

    // A raw second use, not a click a stock client sends while a screen is open.
    a.clear_journal();
    a.place(&mut srv, chest, 1);
    a.sync(&mut srv, 6);
    let closes: Vec<_> = a.all::<wp::ContainerClose>().into_iter().map(|p| p.container_id).collect();
    assert_eq!(closes, [chest_id], "the old chest window closes once");
    let new_id = a.open_id;
    assert!(new_id != 0 && new_id != chest_id, "the second use opens a fresh window");
    let opened: Vec<_> = dump(&a).into_iter().filter(|(cid, _)| *cid != 0).collect();
    assert_eq!(opened, [(new_id, 1)], "one initial sync with a fresh per-window state id");
    assert_eq!(
        srv.server.worlds.chest_open_counts.get(&(LevelId::OVERWORLD, chest)),
        Some(&1),
        "reopening balances the old and new lid openers",
    );
}

// ---------------------------------------------------------------------------
// MOB victims. The tests above attack a second PLAYER, which is why they passed
// while the mob branch stayed broken: `Player.damageStatsAndHearts` and
// `Player.doSweepAttack` live in `Player.attack` and therefore apply to every
// victim kind, but this port had them only in the player-victim path
// (`attack_core`), not in `melee_hit_mob`. The packet_diff `melee` scenario
// attacks a zombie, and reported `world_particles` missing on both steps.
// ---------------------------------------------------------------------------

/// A ONE-client world with a pinned zombie: only the attacker's connection is
/// needed, and the burst goes to same-level players within 32 blocks.
fn zombie_pair() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.cmd("gamerule natural_health_regeneration false");
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    let z = srv.summon("minecraft:zombie", 0.5, 201.0, 1.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    a.sync(&mut srv, 6);
    (srv, a, z)
}

/// A hit on a MOB costing more than 2.0 health sends the DAMAGE_INDICATOR burst.
#[test]
fn a_landed_hit_on_a_mob_sends_the_damage_indicator_burst() {
    let (mut srv, mut a, z) = zombie_pair();
    a.clear_journal();
    a.attack(&mut srv, z);
    a.sync(&mut srv, 8);
    let seen = particles(&a);
    let want = particle_id("minecraft:damage_indicator");
    assert!(
        seen.iter().any(|(id, count)| *id == want && *count > 0),
        "a landed hit on a MOB over 2.0 health must send the DAMAGE_INDICATOR burst \
         (Player, the path every victim kind runs); got {seen:?}",
    );
}

/// The sweep particle also fires when the SWEPT victim is a mob: vanilla sends it
/// from `doSweepAttack` regardless of what the primary target was.
#[test]
fn a_sweep_attack_on_a_mob_still_sends_the_sweep_particle() {
    let (mut srv, mut a, z) = zombie_pair();
    // The sweep gate is `Player.isSweepAttack`: full strength, NOT a critical,
    // NOT knocking back, on the ground, moving slower than 2.5x the walk speed,
    // with a sword (`Player`). Sprinting would set
    // `knockbackAttack` and switch the sweep OFF, so the strength ticker must
    // fill instead — the same fixture the passing player-victim test uses.
    a.sync(&mut srv, 25);
    a.clear_journal();
    a.attack(&mut srv, z);
    a.sync(&mut srv, 8);
    let seen = particles(&a);
    let want = particle_id("minecraft:sweep_attack");
    assert!(
        seen.iter().any(|(id, _)| *id == want),
        "a sweep against a MOB must still send the SWEEP_ATTACK particle \
         (Player is in Player.attack, not the player-victim branch); got {seen:?}",
    );
}

/// A slot diff carries the NEXT state id, and the client that mirrors it never
/// has to be resynced.
///
/// `AbstractContainerMenu.broadcastChanges` sends one
/// `ClientboundContainerSetSlotPacket` per changed slot and never touches
/// `stateId`; the id comes from `ServerPlayer.sendSlotChange`
/// (`ServerPlayer`), which passes
/// `container.incrementStateId()` INTO the packet. A client tracks the last id
/// it was told (`window_items`/`set_slot`), so a server that stamps one id on
/// every slot and bumps once at the END leaves the client one behind, and its
/// next click reads as stale —
/// `fullResyncNeeded = packet.stateId() != containerMenu.getStateId()`
/// (`ServerGamePacketListenerImpl`) — which costs a whole
/// `ContainerSetContent`.
///
/// Fails before the fix: the second click was answered with a third
/// `window_items`, which is exactly the divergence packet_diff `chest`
/// reported (oracle 1, ours 3).
#[test]
fn a_click_after_a_slot_diff_does_not_resync_the_window() {
    let (mut srv, mut a, _v) = pair();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    srv.cmd("item replace block 3 201 0 container.0 with minecraft:diamond 5");
    srv.cmd("item replace block 3 201 0 container.1 with minecraft:emerald 3");
    a.sync(&mut srv, 4);
    srv.tp(A, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 4);

    let contents = |c: &FakeClient| -> usize {
        c.all::<wp::ContainerSetContent>()
            .into_iter()
            .filter(|p| p.container_id != 0)
            .count()
    };
    a.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    a.sync(&mut srv, 6);
    assert_eq!(contents(&a), 1, "the open sends one content for the chest menu");

    // Two clicks, each one's prediction accepted: pick the diamonds up, put them
    // in a hotbar slot. A client whose state id is current needs no resync.
    a.click_open(&mut srv, 0);
    a.sync(&mut srv, 4);
    a.click_open(&mut srv, 27);
    a.sync(&mut srv, 4);
    assert_eq!(
        contents(&a), 1,
        "neither click may cost a ContainerSetContent: each diff carries its own \
         incremented state id (ServerPlayer), so the client stays \
         current"
    );

    // And the ids themselves advance by one per packet, so a client that
    // receives two diffs in one broadcast is not left mid-sequence.
    let diffs: Vec<i32> = a
        .all::<wp::ContainerSetSlot>()
        .into_iter()
        .filter(|p| p.container_id != 0)
        .map(|p| p.state_id)
        .collect();
    assert!(!diffs.is_empty(), "the clicks must produce slot diffs");
    for pair in diffs.windows(2) {
        assert_eq!(
            pair[1],
            (pair[0] + 1) & 32767,
            "the ids advance by one per packet, got {diffs:?}"
        );
    }
}

/// Closing a chest must not re-send slots the client already has.
///
/// `ServerPlayer.doCloseContainer` calls
/// `inventoryMenu.transferState(containerMenu)` (`ServerPlayer`),
/// and `AbstractContainerMenu.transferState` copies the closed
/// menu's remotes onto the player inventory for the slots both share. Without
/// it the closing diff compares container 0 against remotes the chest's clicks
/// never updated and re-sends slots that did not change.
///
/// Fails before the fix: packet_diff `chest` reported `extra (ours only):
/// set_slot`.
#[test]
fn closing_a_chest_does_not_resend_slots_the_client_has() {
    let (mut srv, mut a, _v) = pair();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    srv.cmd("item replace block 3 201 0 container.0 with minecraft:diamond 5");
    a.sync(&mut srv, 4);
    srv.tp(A, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    a.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    a.sync(&mut srv, 6);
    // Take the diamonds into the cursor, put them in hotbar 0, close.
    a.click_open(&mut srv, 0);
    a.sync(&mut srv, 4);
    a.click_open(&mut srv, 27);
    a.sync(&mut srv, 4);

    a.clear_journal();
    a.close_menu(&mut srv);
    a.sync(&mut srv, 6);
    let resent: Vec<i16> = a
        .all::<wp::ContainerSetSlot>()
        .into_iter()
        .filter(|p| p.container_id == 0)
        .map(|p| p.slot)
        .collect();
    assert!(
        resent.is_empty(),
        "closing the chest must not re-send container-0 slots the client already \
         has (AbstractContainerMenu.transferState): got {resent:?}"
    );
}

/// A damage source with NO direction still sends the hurt motion.
///
/// `ServerEntity.sendChanges`'s `hurtMarked` tail (`ServerEntity`)
/// is outside the knockback block: any hurt that marked (`markHurt`,
/// `LivingEntity`) gets a `set_entity_motion` carrying whatever
/// delta the entity has at the next level tick — for a splash potion's magic
/// damage that is a gravity-only value. Our parser deferred the motion only when
/// `knockback_dir` existed, so directional-less sources never sent it, which is
/// the `entity_velocity` the `potion` scenario reported missing.
///
/// Fails before the fix: no `SetEntityMotion` at all for the victim.
#[test]
fn magic_damage_without_a_direction_still_sends_the_hurt_motion() {
    let (mut srv, mut a, _v) = pair();
    let a_eid = srv.eid(A);
    a.clear_journal();
    // `minecraft:magic` carries no source position and no direct projectile, so
    // `knockback_dir` is None; vanilla still flushes `hurtMarked`.
    srv.cmd(&format!("damage {A} 4 minecraft:magic"));
    // `sync` ticks AND pumps this client's frames into its journal.
    a.sync(&mut srv, 4);
    let motions: Vec<i32> = a
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert!(
        motions.contains(&a_eid),
        "a marked hurt must send SetEntityMotion even with no knockback direction \
         (ServerEntity): got {motions:?} for {a_eid}"
    );
}

/// A critical hit sends `Animate(victim, 1)`, and an enchantment-boosted one
/// `Animate(victim, 2)` (26.3 renumbered: `ClientboundAnimatePacket`).
///
/// `attackVisualEffects` (`Player`) calls `this.crit(entity)` /
/// `this.magicCrit(entity)`; `ServerPlayer.crit`/`magicCrit`
/// (`ServerPlayer`) send
/// `ClientboundAnimatePacket(entity, 1|2)` to the entity's viewers and the
/// attacker. The client draws the crit sparks from it, so a hit without it
/// looks like a plain hit — the `melee` scenario's `animation` row.
///
/// Fails before the fix: no `Animate` with action 1 or 2 (26.3 crit ids) was
/// ever sent; our `Animate` traffic carried only the pre-26.3 swing action 0,
/// which 26.3 removed (`ClientboundAnimatePacket`).
#[test]
fn a_critical_hit_sends_the_crit_animation() {
    let (mut srv, mut a, _v) = pair();
    let veid = srv.eid(V);
    // Full strength, and the crit gate needs the attacker airborne and falling
    // (`criticalAttack` = `fullStrength && !onGround && fallDistance > 0`): lift
    // it a block above the platform and let it drop onto the victim.
    // Fill the attack-strength ticker ON THE GROUND first: `isSweepAttack`
    // (and the crit gate) want `fullStrength`, which only accumulates while
    // standing.
    a.sync(&mut srv, 25);
    // Then get airborne mid-swing: `criticalAttack` = fullStrength &&
    // !onGround && fallDistance > 0, so the hit must land on the way down.
    // `fall_distance` accumulates from the client's own accepted MOVEMENT, not
    // from a teleport, so jump and swing at the top.
    srv.tp(A, 0.5, 203.0, 0.5);
    a.sync(&mut srv, 2);
    a.look_at(&mut srv, Vec3::new(0.5, 201.5, 1.5));
    // A move packet with a DOWNWARD delta (`Entity.checkFallDamage`,
    // `Entity`: `fallDistance -= ya`) is what arms
    // `fallDistance > 0`; a teleport does not.
    a.move_to(&mut srv, 0.5, 202.4, 0.5, false);
    a.sync(&mut srv, 2);
    a.clear_journal();
    a.attack(&mut srv, veid);
    a.sync(&mut srv, 8);

    let acts: Vec<u8> = a
        .all::<wp::Animate>()
        .into_iter()
        .filter(|p| p.id == veid)
        .map(|p| p.action)
        .collect();
    assert!(
        acts.contains(&1),
        "a critical hit must send Animate(victim, 1) (ServerPlayer): \
         got {acts:?}"
    );
}

/// `ServerPlayerGameMode.useItem` (`ServerPlayerGameMode`): an instant use (a thrown ender pearl, splash
/// potion or snowball) that leaves the player not using an item sends the whole inventory menu
/// (`sendAllDataToRemote`). The thrower gets one `ContainerSetContent` and no `ContainerSetSlot` for the hand it threw
/// from. The packet-diff oracle does this for `uhc-pearl` and `uhc-harm`; we sent a `set_slot` instead.
#[test]
fn an_instant_throw_resends_the_inventory_not_one_slot() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.give(A, "ender_pearl", 4);
    a.sync(&mut srv, 6);
    a.until(&mut srv, "the pearls in the hand", 300, |c| c.inv_count("ender_pearl") == 4);
    a.hold(&mut srv, "ender_pearl");
    a.clear_journal();
    a.use_item(&mut srv, 0);
    a.sync(&mut srv, 6);
    let full = a.all::<wp::ContainerSetContent>();
    let slots = a.all::<wp::ContainerSetSlot>();
    assert!(!full.is_empty(), "an instant throw must resend the inventory menu (sendAllDataToRemote)");
    assert!(
        slots.is_empty(),
        "an instant throw must not send a single set_slot for the hand (got {} set_slot)",
        slots.len()
    );
}

/// An enchantment-boosted hit sends `Animate(victim, 2)`, the 26.3 magic critical hit, even on the ground.
///
/// `Player.attack` (`Player`) sets `magicBoost = attackStrengthScale * (getEnchantedDamage - baseDamage)`;
/// `attackVisualEffects` (`Player`) calls `magicCrit(entity)` for any `magicBoost > 0`, independent of
/// the crit gate. A sharpness V sword at full strength therefore sends action 2 to the victim's viewers and the
/// attacker (`ServerPlayer`). The `uhc-enchants` scenario (`tools/bots/PACKET-DIFF.md`, "UHC PvP part
/// 4") shows the oracle sending it and we did not.
#[test]
fn a_sharpness_hit_sends_the_magic_critical_animation() {
    let (mut srv, mut a, _v) = pair();
    let veid = srv.eid(V);
    srv.cmd(&format!("enchant {A} sharpness 5"));
    // Full strength on the ground (`getAttackStrengthScale` needs the ticker filled), so no crit: only the magic
    // boost can send the animation.
    a.sync(&mut srv, 25);
    a.look_at(&mut srv, Vec3::new(0.5, 201.5, 1.5));
    a.clear_journal();
    a.attack(&mut srv, veid);
    a.sync(&mut srv, 8);

    let acts: Vec<u8> = a
        .all::<wp::Animate>()
        .into_iter()
        .filter(|p| p.id == veid)
        .map(|p| p.action)
        .collect();
    assert!(
        acts.contains(&2),
        "an enchantment-boosted hit must send Animate(victim, 2) (Player): got {acts:?}"
    );
}
