//! The registry-typed `StatType` counters end to end: each vanilla category
//! gets its own map, its award at the vanilla call site, its `stats/<uuid>.json`
//! entry and its `ClientboundAwardStats` pair, and a
//! `minecraft.<stat_type>:<entry>` objective tracks the award live.
//!
//! Vanilla anchors: `Stats` (the nine `StatType`s),
//! `ServerStatsCounter` (the dispatched codec: one JSON object per
//! category) (`sendStats`). The award sites:
//!
//! | stat | site |
//! |---|---|
//! | `killed` | `Player.killedEntity` (`Player`) |
//! | `killed_by` | `ServerPlayer.die` (`ServerPlayer`) |
//! | `mined` | `Block.playerDestroy` (`Block`) |
//! | `crafted` | `ItemStack.onCraftedBy` (`ItemStack`) |
//! | `used` | `KnowledgeBookItem.use` (`KnowledgeBookItem`) |
//! | `broken` | `ServerPlayer.onEquippedItemBroken` (`ServerPlayer`) |
//! | `picked_up` | `ItemEntity.playerTouch` (`ItemEntity`) |
//! | `dropped` | `ServerPlayer.drop` (`ServerPlayer`) |
//!
//! `ObjectiveCriteria.byName`'s fallback (`ObjectiveCriteria`) is
//! what makes `minecraft.killed:minecraft.zombie` an objective at all.

use beichen_server::gameplay::statistics;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::stats::StatCategory;
use mc_data::math::BlockPos;

const N: &str = "StatCat";

/// `minecraft:stat_type` protocol ids (`registries.json`).
const MINED: i32 = 0;
const USED: i32 = 2;
const PICKED_UP: i32 = 4;
const DROPPED: i32 = 5;
const KILLED: i32 = 6;

/// `minecraft:item` / `minecraft:block` / `minecraft:entity_type` protocol ids
/// (`registries.json`).
const ITEM_KNOWLEDGE_BOOK: i32 = 1458;
const ITEM_DIRT: i32 = 55;
const BLOCK_STONE: i32 = 1;
const ENTITY_ZOMBIE: i32 = 154;

/// The eid of a freshly summoned mob. The reply is vanilla's
/// `commands.summon.success` ("Summoned new <name>",
/// `SummonCommand`), which carries no id, so the id comes from the
/// store (`TestServer::summon_eid`). `what` is "<type> <x> <y> <z>".
fn summon_eid(srv: &mut TestServer, what: &str) -> i32 {
    let parts: Vec<&str> = what.split_whitespace().collect();
    let (kind, coords) = parts.split_first().expect("summon_eid needs a type");
    let [x, y, z] = coords else {
        panic!("summon_eid needs \"<type> <x> <y> <z>\", got {what:?}");
    };
    srv.summon_eid(
        kind,
        x.parse().expect("x"),
        y.parse().expect("y"),
        z.parse().expect("z"),
        // `{}` skips `finalizeSpawn`; the stats tests kill the mob and count the
        // damage/death it reports, which a rolled variant would change.
        "{}",
    )
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Every category is its own counter map: awarding one never touches another,
/// and each is persisted under its own `"minecraft:<category>"` object in
/// `stats/<uuid>.json` (`ServerStatsCounter`'s dispatched codec).
#[test]
fn each_category_is_its_own_counter_map_and_file_object() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    statistics::award_stat(&mut srv.server, eid, StatCategory::MINED, "minecraft:stone", 3);
    statistics::award_stat(&mut srv.server, eid, StatCategory::USED, "minecraft:stone", 1);
    statistics::award_stat(&mut srv.server, eid, StatCategory::KILLED, "minecraft:zombie", 2);
    statistics::award_stat(&mut srv.server, eid, StatCategory::DROPPED, "minecraft:dirt", 4);

    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(stats.get_stat(StatCategory::MINED, "minecraft:stone"), 3);
    assert_eq!(
        stats.get_stat(StatCategory::USED, "minecraft:stone"),
        1,
        "the same entry in two categories is two counters"
    );
    assert_eq!(stats.get_stat(StatCategory::KILLED, "minecraft:zombie"), 2);
    assert_eq!(stats.get_stat(StatCategory::DROPPED, "minecraft:dirt"), 4);
    assert_eq!(stats.get_stat(StatCategory::KILLED_BY, "minecraft:zombie"), 0);

    let json = stats.to_json();
    for cat in ["mined", "used", "killed", "dropped"] {
        let key = format!("\"minecraft:{cat}\"");
        assert!(json.contains(&key), "{cat} is its own object in the file: {json}");
    }
    // A round trip keeps every counter (`ServerStatsCounter.parse`).
    let again = beichen_world::stats::ServerStatsCounter::from_json(&json);
    assert_eq!(&again, stats, "every category survives the file");
}

/// `ClientboundAwardStats` carries the registry-typed pairs: the stat type's
/// protocol id in `StatEntry.stat_type` and the entry's own registry id in
/// `StatEntry.value` (`Stats`).
#[test]
fn award_stats_carries_each_category_with_its_own_protocol_ids() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    statistics::award_stat(&mut srv.server, eid, StatCategory::MINED, "minecraft:stone", 2);
    statistics::award_stat(&mut srv.server, eid, StatCategory::USED, "minecraft:knowledge_book", 1);
    statistics::award_stat(&mut srv.server, eid, StatCategory::KILLED, "minecraft:zombie", 1);
    c.request_stats(&mut srv);
    c.until(&mut srv, "the mined counter on the wire", 40, |c| {
        c.stat_entry(MINED, BLOCK_STONE) == Some(2)
    });

    assert_eq!(
        c.stat_entry(MINED, BLOCK_STONE),
        Some(2),
        "mined: minecraft:block/stone under stat_type 0"
    );
    assert_eq!(
        c.stat_entry(USED, ITEM_KNOWLEDGE_BOOK),
        Some(1),
        "used: minecraft:item/knowledge_book under stat_type 2"
    );
    assert_eq!(
        c.stat_entry(KILLED, ENTITY_ZOMBIE),
        Some(1),
        "killed: minecraft:entity_type/zombie under stat_type 6"
    );
}

/// `ObjectiveCriteria.byName`'s fallback (`ObjectiveCriteria`): an
/// objective named `minecraft.killed:minecraft.zombie` is accepted at all, and
/// it tracks the stat live — the award writes the objective's score without any
/// per-tick scan.
#[test]
fn a_stat_objective_is_accepted_and_updates_on_the_award() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let out = srv.cmd("scoreboard objectives add zombieKills minecraft.killed:minecraft.zombie");
    assert!(
        !out.contains("Unknown criterion") && !out.to_lowercase().contains("invalid"),
        "a stat criterion must be accepted, got {out:?}"
    );
    let listed = srv.cmd("scoreboard objectives list");
    assert!(
        listed.contains("zombieKills"),
        "the objective exists: {listed}"
    );

    statistics::award_stat(&mut srv.server, eid, StatCategory::KILLED, "minecraft:zombie", 1);
    let score = srv.cmd(&format!("scoreboard players get {N} zombieKills"));
    assert!(
        score.contains("has 1"),
        "the kill award writes the objective (got {score:?})"
    );
    // The score mirrors the counter, so a second award is 2 — never 3.
    statistics::award_stat(&mut srv.server, eid, StatCategory::KILLED, "minecraft:zombie", 1);
    let score = srv.cmd(&format!("scoreboard players get {N} zombieKills"));
    assert!(
        score.contains("has 2"),
        "the objective mirrors the counter, not the award count (got {score:?})"
    );
    // A different entity never touches this objective.
    statistics::award_stat(&mut srv.server, eid, StatCategory::KILLED, "minecraft:creeper", 5);
    let score = srv.cmd(&format!("scoreboard players get {N} zombieKills"));
    assert!(score.contains("has 2"), "a creeper kill is a different entry ({score:?})");
    // The wire still agrees with the count. `request_stats` answers from the
    // dirty set, so wait for the frame instead of assuming one `sync`.
    c.request_stats(&mut srv);
    c.until(&mut srv, "the kill counter on the wire", 40, |c| {
        c.stat_entry(KILLED, ENTITY_ZOMBIE) == Some(2)
    });
    assert_eq!(c.stat_entry(KILLED, ENTITY_ZOMBIE), Some(2));
}

/// Breaking a block on the platform awards `mined` for that block
/// (`Block.playerDestroy`, `Block`) and the packet carries it.
#[test]
fn breaking_a_block_awards_mined_for_that_block() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let pos = BlockPos::new(3, 200, 0);
    srv.cmd("setblock 3 200 0 minecraft:stone");
    srv.give(N, "diamond_pickaxe", 1);
    c.hold(&mut srv, "diamond_pickaxe");
    c.sync(&mut srv, 4);
    // `ServerPlayerGameMode.destroyBlock` over the wire: START_DESTROY_BLOCK,
    // enough ticks to pass the destroy speed, then STOP.
    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 4);

    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::MINED, "minecraft:stone"),
        1,
        "one stone mined"
    );
    c.request_stats(&mut srv);
    c.until(&mut srv, "the mined counter on the wire", 40, |c| {
        c.stat_entry(MINED, BLOCK_STONE) == Some(1)
    });
    assert_eq!(c.stat_entry(MINED, BLOCK_STONE), Some(1));
}

/// Picking an item up awards `picked_up` for the amount actually taken
/// (`ItemEntity.playerTouch`, `ItemEntity`), and dropping one from the
/// hand awards `dropped` (`ServerPlayer.drop`, `ServerPlayer`).
#[test]
fn picking_up_and_dropping_award_their_own_counters() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    // A dirt stack on the player's own tile: the pickup is immediate.
    srv.cmd("summon minecraft:item 0.5 201 0.5 {Item:{id:\"minecraft:dirt\",count:3},PickupDelay:0}");
    srv.tick_n(4);
    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::PICKED_UP, "minecraft:dirt"),
        3,
        "the whole stack's count is awarded, not one per pickup tick"
    );

    // Drop one from the hand: the Q-key path is `thrownFromHand`.
    srv.give(N, "dirt", 2);
    c.sync(&mut srv, 4);
    // `PlayerAction` 4 = DROP_ITEM (`ServerboundPlayerActionPacket`, the Q
    // key): `handle_drop_items(.., all = false)`.
    c.drop_item_action(&mut srv, false);
    c.sync(&mut srv, 4);
    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::DROPPED, "minecraft:dirt"),
        1,
        "Q drops one item"
    );
    c.request_stats(&mut srv);
    c.until(&mut srv, "the pickup and drop counters on the wire", 40, |c| {
        c.stat_entry(PICKED_UP, ITEM_DIRT) == Some(3) && c.stat_entry(DROPPED, ITEM_DIRT) == Some(1)
    });
    assert_eq!(c.stat_entry(PICKED_UP, ITEM_DIRT), Some(3), "picked_up on the wire");
    assert_eq!(c.stat_entry(DROPPED, ITEM_DIRT), Some(1), "dropped on the wire");
}

/// `Player.killedEntity` → `Stats.ENTITY_KILLED` (`Player`) and
/// `ServerPlayer.die` → `Stats.ENTITY_KILLED_BY` (`ServerPlayer`):
/// the killer banks the victim's entity type, the dead player banks the
/// killer's, and the two never share a counter.
#[test]
fn killing_a_mob_banks_its_type_and_dying_banks_the_killers() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    c.sync(&mut srv, 8);

    // Kill a zombie with the sword: `killed: minecraft:zombie` on the killer.
    let zombie = summon_eid(&mut srv, "minecraft:zombie 0.5 201 2.5");
    c.sync(&mut srv, 4);
    for _ in 0..3 {
        c.sync(&mut srv, 15);
        // `LivingEntity.hurtServer`'s immunity window must be open again.
        for _ in 0..40 {
            let open = srv.server.entity_of(zombie).is_some_and(|e| match &e.data {
                beichen_player::entity::store::EntData::Mob(m) => m.living.damage_cooldown_time <= 10,
                _ => false,
            });
            if open {
                break;
            }
            srv.tick();
        }
        c.look_at(&mut srv, mc_data::math::Vec3::new(0.5, 202.0, 2.5));
        c.attack(&mut srv, zombie);
        let dead = srv.server.entity_of(zombie).is_none_or(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => m.living.health <= 0.0,
            _ => true,
        });
        if dead {
            break;
        }
    }
    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::KILLED, "minecraft:zombie"),
        1,
        "the zombie kill is banked under its own entity type"
    );
    assert_eq!(
        stats.get_stat(StatCategory::KILLED_BY, "minecraft:zombie"),
        0,
        "a kill is not a death"
    );
    c.request_stats(&mut srv);
    c.until(&mut srv, "the kill counter on the wire", 40, |c| {
        c.stat_entry(KILLED, ENTITY_ZOMBIE) == Some(1)
    });
    assert_eq!(c.stat_entry(KILLED, ENTITY_ZOMBIE), Some(1));

    // Now the player dies to a creeper: `ServerPlayer.die` banks the CAUSING
    // entity's type (`ServerPlayer`), which for a mob melee is the
    // creeper itself, not the `explosion` damage type.
    let creeper = summon_eid(&mut srv, "minecraft:creeper 0.5 201 1.5");
    c.sync(&mut srv, 2);
    let src = mc_rules::damage::DamageSource {
        ty: mc_rules::damage::damage_type("minecraft:explosion").expect("explosion"),
        causing: beichen_server::gameplay::entities::entity_query(&srv.server, creeper),
        causing_is_living_non_player: true,
        ..Default::default()
    };
    beichen_server::gameplay::health::hurt_player(&mut srv.server, eid, src, 1000.0, None);
    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::KILLED_BY, "minecraft:creeper"),
        1,
        "the death banks the causing entity's type"
    );
    assert_eq!(
        stats.get_stat(StatCategory::KILLED, "minecraft:zombie"),
        1,
        "dying does not touch the kill counter"
    );
}

/// `ItemStack.onCraftedBy` → `Stats.ITEM_CRAFTED` (`ItemStack`): the
/// crafting result take banks the crafted item with its count, through
/// `ResultSlot.checkTakeAchievements` (`ResultSlot`). Furnace and
/// smithing takes ride the same `onCraftedBy` (`FurnaceResultSlot`,
/// `SmithingMenu`).
#[test]
fn taking_a_crafting_result_awards_crafted_with_its_count() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("clear {N}"));
    srv.give(N, "oak_log", 3);
    c.until(&mut srv, "logs in the mirror", 3000, |c| c.inv_slot("oak_log").is_some());
    let src = c.inv_slot("oak_log").expect("logs in inv") as i16;
    // Move the whole log stack into grid slot 1 (the 2x2 inventory grid).
    c.click(&mut srv, src);
    c.click(&mut srv, 1);
    // Take the result: 4 planks, one log consumed.
    c.click(&mut srv, 0);
    c.sync(&mut srv, 4);

    let stats = statistics::snapshot(&srv.server, eid).expect("stats");
    assert_eq!(
        stats.get_stat(StatCategory::CRAFTED, "minecraft:oak_planks"),
        4,
        "the take banks the crafted stack's count, not one per click"
    );
    assert_eq!(
        stats.get_stat(StatCategory::CRAFTED, "minecraft:oak_log"),
        0,
        "consumed ingredients are not crafted"
    );
    c.request_stats(&mut srv);
    let planks = mc_data::registry::protocol_id("minecraft:item", "minecraft:oak_planks")
        .expect("oak_planks id");
    c.until(&mut srv, "the crafted counter on the wire", 40, |c| {
        c.stat_entry(1, planks) == Some(4)
    });
    assert_eq!(c.stat_entry(1, planks), Some(4), "crafted on the wire under stat_type 1");
}

/// Packet ids are per protocol state (`ConnectionProtocol`):
/// `award_stats` carries play-state wire id 3, the same number the login state
/// gives `login_compression` (vanilla `reports/packets.json`, generated into
/// `mc_data::packets`: `play/clientbound/award_stats = 3`,
/// `login/clientbound/login_compression = 3`). A client that reads
/// a compression threshold out of *any* id-3 frame takes the reply's first
/// VarInt — a stat type — as that threshold, then re-frames its next packet
/// with `declared` below the server's 256 and the server drops a healthy
/// connection (`CompressionDecoder`, "badly compressed packet -
/// size of N is below server threshold of 256"). Vanilla installs compression
/// only from the LOGIN-state packet (`ServerLoginPacketListenerImpl`
/// → `Connection.setupCompression`, `Connection`), so the client's
/// codec must survive the play-state reply.
#[test]
fn an_award_stats_reply_keeps_the_compression_codec_installed() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    // One category, one counter: the first VarInt of the reply body is the
    // stat type (`DROPPED` = 5), which is exactly the value a state-blind
    // reader would install as its compression threshold.
    statistics::award_stat(&mut srv.server, eid, StatCategory::DROPPED, "minecraft:dirt", 1);
    c.request_stats(&mut srv);
    c.until(&mut srv, "the dropped counter on the wire", 40, |c| {
        c.stat_entry(DROPPED, ITEM_DIRT) == Some(1)
    });
    assert_eq!(c.stat_entry(DROPPED, ITEM_DIRT), Some(1));

    // The next client-to-server frame is the one a corrupted threshold
    // re-frames. A ping round trip only answers if the server decoded it.
    c.barrier(&mut srv);
    assert!(
        statistics::snapshot(&srv.server, eid).is_some(),
        "the connection is alive after an award_stats reply"
    );
    assert_eq!(c.kicked, None, "no disconnect in either direction");
}
