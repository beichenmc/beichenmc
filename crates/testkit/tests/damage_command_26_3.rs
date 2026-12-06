//! `/damage` (`DamageCommand`): exactly one target
//! (`EntityArgument.entity()`), the amount as `floatArg(0.0F)`, the reply
//! `commands.damage.success` ("Applied %s damage to %s") or the refusal
//! `commands.damage.invulnerable` ("Target is invulnerable to the given damage type"),
//! and the command result 1 on success / 0 on the error.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const P: &str = "DmgP";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    // Keep the entity population to exactly what each test summons.
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, P);
    srv.tp(P, 0.5, 201.0, 0.5);
    srv.player_mut(P).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    // Clear any spawn/join hurt window so the first `/damage` is not swallowed by i-frames.
    srv.tick_n(30);
    (srv, c)
}

/// `DamageCommand.damage` (`DamageCommand`) on success:
/// `commands.damage.success` = "Applied %s damage to %s", the amount as Java
/// `Float.toString` (`3.0`, `5.0`) and the target's display name — the player's
/// username, the mob's type name (`entity.minecraft.zombie` = "Zombie").
#[test]
fn damage_success_names_the_amount_and_target() {
    let (mut srv, _c) = boot();
    srv.summon("minecraft:zombie", 3.5, 201.0, 0.5, "{}");
    assert_eq!(
        srv.cmd("damage @e[type=minecraft:zombie,limit=1] 3"),
        "Applied 3.0 damage to Zombie"
    );
    assert_eq!(srv.cmd("damage DmgP 5"), "Applied 5.0 damage to DmgP");
}

/// A bare token is a UUID first (`EntitySelectorParser.parseNameOrUUID`),
/// so `/damage <uuid>` names the player.
#[test]
fn damage_accepts_a_bare_uuid_target() {
    let (mut srv, _c) = boot();
    let uuid = srv.player(P).identity.uuid.to_string();
    assert_eq!(
        srv.cmd(&format!("damage {uuid} 2.5")),
        "Applied 2.5 damage to DmgP"
    );
}

/// `EntityArgument.entity()` (`DamageCommand`) is a single entity: a selector
/// that allows two is `argument.entity.toomany` = "Only one entity is allowed, but the
/// provided selector allows more than one". The parse-time form adds the command context
/// (`EntityArgument`; exact text in `command_errors.rs`).
#[test]
fn damage_with_a_selector_matching_two_is_the_toomany_error() {
    let (mut srv, _c) = boot();
    srv.summon("minecraft:zombie", 2.5, 201.0, 0.5, "{}");
    srv.summon("minecraft:zombie", 4.5, 201.0, 0.5, "{}");
    let out = srv.cmd("damage @e[type=minecraft:zombie] 1");
    assert!(
        out.starts_with("Only one entity is allowed, but the provided selector allows more than one"),
        "{out}"
    );
}

/// `ServerPlayer.hurtServer` (`ServerPlayer`) refuses a creative player, so
/// `DamageCommand.damage` throws `commands.damage.invulnerable`.
#[test]
fn damage_a_creative_player_is_invulnerable() {
    let (mut srv, _c) = boot();
    srv.player_mut(P).gamemode = beichen_player::GAMEMODE_CREATIVE;
    assert_eq!(
        srv.cmd("damage DmgP 5"),
        "Target is invulnerable to the given damage type"
    );
}

/// The amount is `FloatArgumentType.floatArg(0.0F)` (`DamageCommand`); a negative
/// amount is the parse error `argument.float.low` = "Float must not be less than %s: found %s".
#[test]
fn damage_a_negative_amount_is_a_parse_error() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("damage DmgP -1");
    assert!(
        out.contains("Float must not be less than 0.0: found -1.0"),
        "parse error: {out}"
    );
}

/// `Entity.isInvulnerableToBase` (`Entity`): `#is_fire && fireImmune()` refuses
/// the hit, so a blaze reports `commands.damage.invulnerable`.
#[test]
fn damage_a_fire_immune_mob_with_fire_is_invulnerable() {
    let (mut srv, _c) = boot();
    srv.summon("minecraft:blaze", 3.5, 201.0, 0.5, "{}");
    assert_eq!(
        srv.cmd("damage @e[type=minecraft:blaze,limit=1] 3 minecraft:on_fire"),
        "Target is invulnerable to the given damage type"
    );
}

/// `DamageCommand.damage` returns 1 on success and the refusal throws,
/// so `execute store result` reads 1 then 0.
#[test]
fn damage_reports_result_one_on_success_and_zero_when_refused() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add dmgres dummy");
    srv.cmd(&format!(
        "execute store result score {P} dmgres run damage {P} 1"
    ));
    assert_eq!(
        srv.server.players.scoreboard.score(P, "dmgres").map(|s| s.value),
        Some(1),
        "a landed hit reports result 1"
    );
    srv.player_mut(P).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd(&format!(
        "execute store result score {P} dmgres run damage {P} 1"
    ));
    assert_eq!(
        srv.server.players.scoreboard.score(P, "dmgres").map(|s| s.value),
        Some(0),
        "the refused hit reports result 0"
    );
}

/// `DamageCommand.damage` on an armor stand runs `ArmorStand.hurtServer`
/// (`ArmorStand`) through the same path a melee hit takes
/// (`gameplay/combat.rs:1695-1705`), not the mob pipeline. `minecraft:player_attack`
/// carries `can_break_armor_stand`, so the first hit only plays the
/// hit sound and a second hit within five ticks breaks the stand and
/// drops its item (`brokenByPlayer`).
#[test]
fn damage_applied_to_an_armor_stand_breaks_it() {
    let (mut srv, _c) = boot();
    let stand = srv.summon("minecraft:armor_stand", 3.5, 201.0, 0.5, "{}");
    assert!(alive(&srv, stand), "the stand is summoned");
    let before = dropped(&srv, "minecraft:armor_stand");

    let out = srv.cmd("damage @e[type=minecraft:armor_stand,limit=1] 1 minecraft:player_attack");
    assert_eq!(out, "Applied 1.0 damage to Armor Stand");
    assert!(
        alive(&srv, stand),
        "the first hit only plays the hit sound (ArmorStand)"
    );
    assert_eq!(dropped(&srv, "minecraft:armor_stand"), before, "no drop on the first hit");

    let out = srv.cmd("damage @e[type=minecraft:armor_stand,limit=1] 1 minecraft:player_attack");
    assert_eq!(out, "Applied 1.0 damage to Armor Stand");
    assert!(!alive(&srv, stand), "a second hit within five ticks breaks the stand");
    assert_eq!(
        dropped(&srv, "minecraft:armor_stand"),
        before + 1,
        "the stand item drops (brokenByPlayer)"
    );
}

/// `DamageCommand.damage` on an end crystal runs `EndCrystal.hurtServer`
/// (`EndCrystal`) through the same path a melee hit takes
/// (`gameplay/combat.rs:1677-1688`): the crystal is removed and a 6-block
/// `BLOCK` explosion fires, destroying a sand block next to it.
#[test]
fn damage_applied_to_an_end_crystal_explodes_it() {
    let (mut srv, _c) = boot();
    // Far enough that the 6-block blast does not reach the test player at 0.5 201 0.5.
    let sand = BlockPos::new(9, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:sand", sand.x, sand.y, sand.z));
    assert_eq!(srv.block_name(sand), "minecraft:sand", "the sand is placed");
    let crystal = beichen_server::gameplay::mobs::crystal::spawn_crystal(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        Vec3::new(10.0, 202.0, 0.5),
        false,
        None,
    );
    srv.tick_n(2);

    let out = srv.cmd("damage @e[type=minecraft:end_crystal,limit=1] 1");
    assert_eq!(out, "Applied 1.0 damage to End Crystal");
    assert!(
        !alive(&srv, crystal),
        "the crystal is destroyed (EndCrystal)"
    );
    assert_eq!(
        srv.block_name(sand),
        "minecraft:air",
        "the 6-block blast destroys the sand (EndCrystal)"
    );
}

/// Whether a store entity is present and not removed.
fn alive(srv: &TestServer, eid: i32) -> bool {
    srv.server.entity_of(eid).is_some_and(|e| !e.removed)
}

/// Live item entities whose stack is `item`.
fn dropped(srv: &TestServer, item: &str) -> usize {
    let want = mc_data::item::Item::from_name(item).expect("item");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item == want))
        .count()
}
