//! `ZombieVillager` curing and the STRUCTURE job-site grant.
//!
//! - `ZombieVillager.mobInteract` (`ZombieVillager`): a golden
//!   apple on a WEAKNESS zombie villager starts `startConverting`
//!   which sets `DATA_CONVERTING_ID`, removes the weakness,
//!   adds STRENGTH for the duration and broadcasts entity event 16.
//! - `ZombieVillager.tick` counts the timer down by
//!   `getConversionProgress` and `finishConversion`
//!   swaps in the villager, carrying the gossips/offers/XP and applying
//!   `onReputationEvent(ZOMBIE_VILLAGER_CURED)` → MAJOR_POSITIVE 20 +
//!   MINOR_POSITIVE 25 (`Villager`), which
//!   `updateSpecialPrices` (`Villager`) turns into a price
//!   discount.
//! - `ZombieVillager.removeWhenFarAway` keeps a converting
//!   zombie villager alive through the despawn sweep.
//! - `AssignProfessionFromJobSite` (`AssignProfessionFromJobSite`):
//!   `!closerToCenterThan(pos, 2.0) && !assignProfessionWhenSpawned()` refuses
//!   the claim — so a struct-near villager that
//!   `Villager.finalizeSpawn(STRUCTURE)` flagged (`Villager`)
//!   takes a distant job site while a summoned one does not.

use beichen_player::entity::living::{MobData, MobVariant};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

/// Run the villager/zombie per-tick extras for one entity, the way the server
/// tick does: `post_travel` for the villager and the zombie family's
/// conversion tick.
fn tick_mob(srv: &mut TestServer, eid: i32, ticks: i32) {
    for _ in 0..ticks {
        let ty = srv
            .server
            .entity_of(eid)
            .map(|e| e.kind.type_name().to_string())
            .unwrap_or_default();
        match ty.as_str() {
            "minecraft:villager" => beichen_server::gameplay::mobs::villagers::post_travel(
                &mut srv.server,
                eid,
            ),
            "minecraft:zombie_villager" => {
                beichen_server::gameplay::mobs::zombie::conversion_tick(&mut srv.server, eid)
            }
            _ => {}
        }
    }
}

/// `ZombieVillager` + : golden apple on a weakened
/// zombie villager → `converting` → villager with a MAJOR_POSITIVE gossip for
/// the curing player and a discounted offer.
#[test]
fn golden_apple_cures_a_weakened_zombie_villager_and_discounts_its_offers() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // A lectern next to the cure site so the converted villager adopts a
    // profession and re-rolls offers at level 1 (`Villager.updateTrades`).
    srv.cmd("setblock 1 201 2 minecraft:lectern");
    let zv = srv.summon(
        "minecraft:zombie_villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    // `mobInteract` requires `hasEffect(WEAKNESS)`. `/effect give`
    // takes entity targets (`EffectCommands`), and a bare mob
    // type name resolves to the single matching entity.
    let out = srv.cmd("effect give @e[type=minecraft:zombie_villager,limit=1] minecraft:weakness 60 0 true");
    // `commands.effect.give.success.single` = "Applied effect %s to %s"
    // (`EffectCommands`); `/give`'s "Gave %s %s to %s" is a different
    // command and used to be asserted here by mistake.
    assert!(out.contains("Applied effect"), "the weakness applies: {out}");
    srv.give(N, "golden_apple", 1);
    c.hold(&mut srv, "golden_apple");
    c.interact_entity(&mut srv, zv, 0);

    // `startConverting`: the timer is in [3600, 6000) and the
    // weakness is gone.
    let (conversion_time, starter) = {
        let e = srv.server.entity_of(zv).expect("zombie villager");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        let MobVariant::ZombieVillager { conversion_time, conversion_starter, .. } = &mob.variant
        else {
            panic!("zombie villager")
        };
        (*conversion_time, *conversion_starter)
    };
    assert!(
        (3600..6000).contains(&conversion_time),
        "startConverting draws nextInt(2401) + 3600, saw {conversion_time}"
    );
    assert_eq!(
        starter,
        Some(srv.player(N).identity.uuid),
        "conversionStarter is the curing player"
    );
    {
        let e = srv.server.entity_of(zv).expect("zombie villager");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        assert!(
            !mob.living
                .effects
                .contains_key(&beichen_server::gameplay::health::effect_id("minecraft:weakness")),
            "startConverting removes the weakness"
        );
    }
    // `removeWhenFarAway`: a converting zombie villager never
    // despawns, even with no villager XP.
    {
        let e = srv.server.entity_of(zv).expect("zombie villager");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        assert!(
            !mob.remove_when_far_away(0, 0.0, false),
            "a converting zombie villager must not despawn"
        );
    }

    // Fast-forward the timer (`tick`); the progress per tick is
    // 1 unless the conversion-progress rolls fire, so a few extra ticks clear
    // any boost.
    {
        let e = srv.server.entity_of_mut(zv).expect("zombie villager");
        let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
        let MobVariant::ZombieVillager { conversion_time, .. } = &mut mob.variant else {
            panic!("zombie villager")
        };
        *conversion_time = 1;
    }
    tick_mob(&mut srv, zv, 2);

    let cured = srv.server.entity_of(zv).expect("entity still live");
    assert_eq!(
        cured.kind.type_name(),
        "minecraft:villager",
        "finishConversion swaps the zombie villager for a villager"
    );
    {
        let EntData::Mob(mob) = &cured.data else { panic!("mob") };
        let MobVariant::Villager { gossips, .. } = &mob.variant else {
            panic!("villager")
        };
        let uuid = srv.player(N).identity.uuid;
        let reputation = gossips.get_reputation(uuid, |_| true);
        assert!(
            reputation > 0,
            "onReputationEventFrom(ZOMBIE_VILLAGER_CURED) must raise the reputation (got {reputation})"
        );
    }
    // The converted villager keeps the level and re-rolls its offers; the
    // gossip discount then shows on `special_price_diff`
    // (`updateSpecialPrices`, `Villager`). `AcquirePoi` only
    // arms its scan on the first pass and claims 0..20 ticks later
    // (`AcquirePoi`), so the offers need a full arm + scan window
    // rather than a fixed handful of ticks (this was the gate-load flake).
    // `until_server` waits for the claim itself instead of guessing a count.
    c.until_server(&mut srv, "the cured villager adopts the lectern", 200, |s| {
        s.entity_of(zv).is_some_and(|e| match &e.data {
            EntData::Mob(mob) => matches!(
                &mob.variant,
                MobVariant::Villager { job_site: Some(_), .. }
            ),
            _ => false,
        })
    });
    srv.tick_n(4);
    let e = srv.server.entity_of(zv).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("mob") };
    let MobVariant::Villager { gossips, offers, profession, .. } = &mob.variant else {
        panic!("villager")
    };
    assert!(
        gossips.get_reputation(srv.player(N).identity.uuid, |_| true) > 0,
        "the cure reputation survives the conversion"
    );
    if profession != "minecraft:none" {
        assert!(!offers.0.is_empty(), "the adopted profession has offers");
    }
    // `Villager.updateSpecialPrices(player)` (`Villager`) runs
    // when the trade screen OPENS (`merchant.rs` calls it right before
    // `openMerchant`), so the discount is only observable through that path —
    // not on the stored offers.
    let eid = zv;
    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 2);
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("mob") };
    let MobVariant::Villager { offers, .. } = &mob.variant else {
        panic!("villager")
    };
    // `offer.addToSpecialPriceDiff(-Mth.floor(reputation *
    // getPriceMultiplier()))` (`Villager`): a POSITIVE
    // reputation writes a NEGATIVE diff, which is the cheaper cost.
    assert!(
        offers.0.iter().any(|o| o.special_price_diff < 0),
        "the cure's MAJOR_POSITIVE gossip cheapens the offers once the screen opens: {:?}",
        offers.0.iter().map(|o| o.special_price_diff).collect::<Vec<_>>()
    );
}

/// `AssignProfessionFromJobSite` (26.3): BOTH villagers must walk
/// within 2.0 blocks of the `POTENTIAL_JOB_SITE` before it becomes their
/// `JOB_SITE`. 26.3 deleted `Villager.assignProfessionWhenSpawned`, its NBT
/// key and the `&& !body.assignProfessionWhenSpawned()` half of this gate, so
/// a structure-spawned villager no longer adopts a job site across the room.
#[test]
fn both_villagers_walk_to_the_job_site_after_26_3_removed_the_structure_shortcut() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);

    // A lectern six blocks away from each villager: outside
    // `closerToCenterThan(pos, 2.0)`.
    srv.cmd("setblock 7 201 0 minecraft:lectern");
    let lectern = mc_data::math::BlockPos::new(7, 201, 0);

    // One villager summons with the OLD structure flag in its NBT; 26.3 no
    // longer has that field, so the tag is inert and both villagers behave
    // the same.
    let flagged = srv.summon(
        "minecraft:villager",
        -4.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}\
         ,VillagerDataFinalized:1b,AssignProfessionWhenSpawned:1b}",
    );
    let summoned = srv.summon(
        "minecraft:villager",
        -9.5,
        201.0,
        0.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}\
         ,VillagerDataFinalized:1b}",
    );

    // Give both a POTENTIAL_JOB_SITE on the distant lectern — exactly what
    // `AcquirePoi` writes after `poi.take` (`AcquirePoi`).
    for eid in [flagged, summoned] {
        let e = srv.server.entity_of_mut(eid).expect("villager");
        let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
        let MobVariant::Villager { potential_job_site, .. } = &mut mob.variant else {
            panic!("villager")
        };
        *potential_job_site = Some((lectern.x, lectern.y, lectern.z));
    }
    srv.tick_n(2);

    let has_site = |srv: &TestServer, eid: i32| {
        let e = srv.server.entity_of(eid).expect("villager");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        match &mob.variant {
            MobVariant::Villager { job_site, .. } => *job_site,
            _ => panic!("villager"),
        }
    };
    assert_eq!(
        has_site(&srv, flagged),
        None,
        "26.3 removed the structure shortcut: a distant job site is not adopted"
    );
    assert_eq!(
        has_site(&srv, summoned),
        None,
        "a summoned villager must walk within 2.0 blocks before it adopts"
    );
}

/// `ZombieVillager.removeWhenFarAway` for the three cases the
/// expression covers.
#[test]
fn zombie_villager_despawns_only_when_not_converting_and_without_xp() {
    let mut mob = MobData::new("minecraft:zombie_villager").expect("template");
    let MobVariant::ZombieVillager { conversion_time, xp, .. } = &mut mob.variant else {
        panic!("zombie villager")
    };
    assert!(*conversion_time < 0);
    assert_eq!(*xp, 0);
    assert!(
        mob.remove_when_far_away(0, 1024.0, false),
        "a plain zombie villager despawns like any other mob"
    );
    // `isConverting()` = `conversion_time >= 0`.
    let MobVariant::ZombieVillager { conversion_time, .. } = &mut mob.variant else {
        panic!("zombie villager")
    };
    *conversion_time = 10;
    assert!(
        !mob.remove_when_far_away(0, 1024.0, false),
        "a converting zombie villager must not despawn"
    );
    let MobVariant::ZombieVillager { conversion_time, xp, .. } = &mut mob.variant else {
        panic!("zombie villager")
    };
    *conversion_time = -1;
    *xp = 5;
    assert!(
        !mob.remove_when_far_away(0, 1024.0, false),
        "villager XP keeps the zombie villager alive"
    );
}

/// `ZombieVillager.finishConversion` (`ZombieVillager`): the reputation event goes to
/// `level.getPlayerByUUID(conversionStarter)` only when that is an online `ServerPlayer`. A starter who has logged out
/// (or a stored UUID no player holds) earns no MAJOR_POSITIVE/MINOR_POSITIVE gossip.
#[test]
fn an_offline_starter_earns_no_cure_reputation() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let zv = srv.summon(
        "minecraft:zombie_villager",
        2.5,
        201.0,
        2.5,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    );
    let offline = uuid::Uuid::from_u128(0x0ff1_14e);
    {
        let e = srv.server.entity_of_mut(zv).expect("zombie villager");
        let EntData::Mob(mob) = &mut e.data else { panic!("mob") };
        let MobVariant::ZombieVillager { conversion_time, conversion_starter, .. } = &mut mob.variant else {
            panic!("zombie villager")
        };
        *conversion_time = 1;
        *conversion_starter = Some(offline);
    }
    tick_mob(&mut srv, zv, 2);

    let cured = srv.server.entity_of(zv).expect("entity still live");
    assert_eq!(cured.kind.type_name(), "minecraft:villager", "the cure finished");
    let EntData::Mob(mob) = &cured.data else { panic!("mob") };
    let MobVariant::Villager { gossips, .. } = &mob.variant else { panic!("villager") };
    assert_eq!(gossips.get_reputation(offline, |_| true), 0, "no reputation for an offline starter");
    assert!(gossips.unpack().is_empty(), "no gossip entry at all: {:?}", gossips.unpack());
}
