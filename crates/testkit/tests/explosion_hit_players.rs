//! `ServerExplosion.hitPlayers` (`ServerExplosion`): a player inside the blast's 2-radius reach gets its
//! knockback vector in the `ClientboundExplodePacket` (`ServerLevel`), unless it is a spectator or a
//! creative player that is flying (`!player.isSpectator() && (!player.isCreative() || !player.getAbilities().flying)`).
//! A creative player that is NOT flying is in the set and gets the knockback.

use beichen_player::GAMEMODE_CREATIVE;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::Decode;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "XplHit";

/// Whether the last explode packet `client` received carries a player knockback. The body is
/// `center: Vec3, radius: f32, blockCount: i32, playerKnockback: Optional<Vec3>, ...` (`Explode::encode`).
fn explode_carries_knockback(client: &FakeClient) -> Option<bool> {
    let (_, body) = client.packets().into_iter().rev().find(|(id, _)| *id == wp::Explode::ID)?;
    // center (3 doubles) + radius (float) + blockCount (int), then the Optional's presence byte.
    let presence = 3 * 8 + 4 + 4;
    Some(body[presence] != 0)
}

/// Blow up a radius-4 explosion two blocks from the player and report whether its explode packet carried knockback.
fn blast_carries_knockback(creative: bool, flying: bool) -> Option<bool> {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    if creative {
        srv.player_mut(N).gamemode = GAMEMODE_CREATIVE;
    }
    srv.player_mut(N).is_flying = flying;
    c.sync(&mut srv, 2);
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 203.0, 0.5),
        4.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Destroy,
    );
    c.sync(&mut srv, 2);
    explode_carries_knockback(&c)
}

/// A walking creative player is in `hitPlayers`, so its explode packet carries a knockback vector.
#[test]
fn a_creative_player_that_is_not_flying_gets_the_blast_knockback() {
    let carried = blast_carries_knockback(true, false).expect("no explode packet reached the player");
    assert!(carried, "vanilla puts a creative, non-flying player in hitPlayers (ServerExplosion)");
}

/// A flying creative player is excluded from `hitPlayers`, so its explode packet carries no knockback.
#[test]
fn a_flying_creative_player_gets_no_blast_knockback() {
    let carried = blast_carries_knockback(true, true).expect("no explode packet reached the player");
    assert!(!carried, "a flying creative player is not in hitPlayers");
}

/// `ServerExplosion.hurtEntities` hurts the player with the `explosion` damage type, which is `no_knockback`
/// (`DamageTypeTagsProvider`). `hurtServer` then skips `dealDefaultKnockback`, and with it `indicateDamage`
/// (`LivingEntity`), so the victim is hurt (a damage event) but gets no hurt animation.
#[test]
fn an_explosion_hit_sends_the_victim_no_hurt_animation() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    c.clear_journal();
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 203.0, 0.5),
        4.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Destroy,
    );
    c.sync(&mut srv, 2);
    let seen = c.packets();
    assert!(seen.iter().any(|(id, _)| *id == wp::DamageEvent::ID), "the explosion did not hurt the player");
    assert!(
        !seen.iter().any(|(id, _)| *id == wp::HurtAnimation::ID),
        "a no_knockback explosion sends no hurt animation (indicateDamage runs only in dealDefaultKnockback)"
    );
}

/// Motions for `eid` that `client` has received so far.
fn motions_for(client: &FakeClient, eid: i32) -> usize {
    client.all::<wp::SetEntityMotion>().iter().filter(|p| p.id == eid).count()
}

/// `Entity.pushFromExplosion` → `push` sets `needsSync` (`Entity`), and `markHurt` sets `syncVelocity`
/// on the victim (`LivingEntity`). The tracker pass sends the victim's motion to each viewer on the
/// `needsSync` branch (`ServerEntity`) and again on the velocity tail (`ServerEntity`), so a
/// viewer gets two motions for the victim, and the victim gets one (its own tail copy). The 26.3 oracle records the same.
#[test]
fn an_explosion_hit_sends_the_victim_motion_twice_to_each_viewer() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut hit = FakeClient::connect(&mut srv, HIT);
    let mut watch = FakeClient::connect(&mut srv, WATCH);
    srv.tp(HIT, 2.5, 201.0, 0.5);
    srv.tp(WATCH, -2.5, 201.0, 0.5);
    hit.sync(&mut srv, 6);
    watch.sync(&mut srv, 6);
    let eid = srv.eid(HIT);
    hit.clear_journal();
    watch.clear_journal();
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 203.0, 0.5),
        4.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Destroy,
    );
    hit.sync(&mut srv, 1);
    watch.sync(&mut srv, 1);
    assert_eq!(motions_for(&watch, eid), 2, "a viewer gets the needsSync motion and the velocity tail");
    assert_eq!(motions_for(&hit, eid), 1, "the victim gets its own velocity tail copy");
}

const HIT: &str = "XplHitV";
const WATCH: &str = "XplWatch";

#[test]
fn nether_explosion_only_hits_players_in_the_nether() {
    let mut srv = TestServer::new().expect("boot");
    let _hit = FakeClient::connect(&mut srv, HIT);
    let _watch = FakeClient::connect(&mut srv, WATCH);
    let (hit, watch) = (srv.eid(HIT), srv.eid(WATCH));
    let nether = srv.server.level_by_dimension("minecraft:the_nether").expect("Nether");
    let center = Vec3::new(0.5, 100.5, 0.5);
    let feet = Vec3::new(4.5, 100.5, 0.5);
    for (eid, level) in [(hit, nether), (watch, LevelId::OVERWORLD)] {
        let player = srv.server.players.players.get_mut(&eid).unwrap();
        player.level = level;
        player.pos = feet;
        player.delta = Vec3::ZERO;
    }
    let hp = srv.server.players.players[&watch].health;
    entities::explode_at(
        &mut srv.server,
        nether,
        center,
        3.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Keep,
    );
    assert!(srv.server.players.players[&hit].health < hp, "the Nether player is in blast range");
    let overworld = &srv.server.players.players[&watch];
    assert_eq!(overworld.health, hp, "the explosion never queries Overworld players");
    assert_eq!(overworld.delta, Vec3::ZERO);
    assert!(overworld.current_explosion_impact_pos.is_none());
}

#[test]
fn tnt_creeper_and_fireball_report_the_direct_damage_entity() {
    // The oracle sends no cause for unowned TNT, the creeper as both ids,
    // and the projectile as both ids for an unattributed fireball.
    for (kind, xyz_nbt, feet_x, damage, self_attributed) in [
        ("tnt", "0.5 201 0.5 {fuse:2s}", 6.5, "explosion", false),
        ("creeper", "0.5 201 0.5 {NoAI:1b}", 4.5, "player_explosion", true),
        ("fireball", "6.5 201.5 0.5 {Motion:[-0.5d,0.0d,0.0d],power:[-0.1d,0.0d,0.0d]}", 2.5, "unattributed_fireball", true),
    ] {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let mut hit = FakeClient::connect(&mut srv, HIT);
        srv.player_mut(HIT).gamemode = beichen_player::GAMEMODE_SURVIVAL;
        srv.tp(HIT, feet_x, 201.0, 0.5);
        hit.sync(&mut srv, 6);
        // The blast source must be the entity this summon created. A `find` on
        // the kind alone also matches a natural spawn (the harness leaves
        // `spawn_mobs` on, and the cave layer below the platform spawns
        // zombies and creepers), and then the explosion happens far from the
        // player: 4 of 100 loaded runs exploded a cave creeper instead of the
        // summoned one and got no damage event.
        let kind_name = format!("minecraft:{kind}");
        let blast_eids = |srv: &TestServer| -> Vec<i32> {
            srv.server
                .level(LevelId::OVERWORLD)
                .entities
                .iter()
                .filter(|e| e.kind.type_name() == kind_name)
                .map(|e| e.eid)
                .collect()
        };
        let before = blast_eids(&srv);
        srv.cmd(&format!("summon minecraft:{kind} {xyz_nbt}"));
        let source = blast_eids(&srv)
            .into_iter()
            .find(|eid| !before.contains(eid))
            .expect("summoned blast source");
        if kind == "creeper" {
            beichen_server::gameplay::mobs::creeper::explode_creeper(&mut srv.server, source);
        }
        // Wait for the blast's damage event instead of a fixed window: a primed
        // TNT's fuse and a fireball's flight only advance on the ticks their
        // chunk is entity-ticking (`ServerLevel.tick`, `ServerLevel`
        // — `inEntityTickingRange`), and that promotion is paced by wall-clock
        // chunk io, so the old 10-tick window expired on a loaded host.
        let ty = mc_data::synced::entry_id("minecraft:damage_type", &format!("minecraft:{damage}")).unwrap() as i32;
        let hit_eid = srv.eid(HIT);
        let is_blast = move |id: i32, body: &[u8]| {
            id == wp::DamageEvent::ID
                && wp::DamageEvent::decode(&mut &body[..])
                    .is_ok_and(|p| p.entity_id == hit_eid && p.source_type == ty)
        };
        hit.until(&mut srv, "the blast damage event", 200, |c| {
            c.packets().into_iter().any(|(id, body)| is_blast(id, &body))
        });
        let event = hit.packets().into_iter()
            .filter(|(id, _)| *id == wp::DamageEvent::ID)
            .map(|(_, body)| wp::DamageEvent::decode(&mut &body[..]).expect("valid damage event"))
            .find(|p| p.entity_id == hit_eid && p.source_type == ty).expect("blast damage event");
        assert_eq!(event.source_direct_id, source, "{kind} direct id");
        assert_eq!(event.source_cause_id, if self_attributed { source } else { -1 }, "{kind} cause id");
    }
}

/// `ServerExplosion.hurtEntities` lists the blast's entities once, before any damage (`ServerExplosion`): the
/// death drops and XP orbs of a player the blast kills are new entities and survive that same blast.
#[test]
fn a_killing_blast_does_not_vaporize_the_victims_death_drops() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "XplDrops");
    srv.tp("XplDrops", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    srv.cmd("gamerule keep_inventory false");
    srv.cmd("difficulty hard");
    srv.give("XplDrops", "minecraft:diamond", 64);
    srv.cmd("xp set XplDrops 5 levels");
    c.sync(&mut srv, 4);
    assert_eq!(srv.count_item("XplDrops", "minecraft:diamond"), 64);

    let tnt = mc_rules::explosion::block_interaction(mc_rules::explosion::ExplosionInteraction::Tnt, true);
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.0, 0.5),
        8.0,
        "minecraft:explosion",
        tnt,
        None,
        None,
        false,
    );
    assert_eq!(srv.health("XplDrops"), 0.0, "the blast must kill the player");
    let dropped: i32 = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } if stack.item.name() == "minecraft:diamond" => {
                Some(stack.count)
            }
            _ => None,
        })
        .sum();
    assert_eq!(dropped, 64, "all 64 diamonds the killed player dropped must survive the blast that killed them");
    assert!(
        !srv.eids_of("minecraft:experience_orb").is_empty(),
        "the killed player's experience orbs must survive the blast that killed them"
    );
}
