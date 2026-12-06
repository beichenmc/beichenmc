//! API 0.8.0 entity parts (R109-R114) through a LIVE server, read back through the `probe` guest
//! and the clientbound packets the test clients receive: hide/show for one viewer, `entity.teleport`
//! for a non-player, display entities (spawn, get, set with only the changed metadata), and the
//! `spawn-particle-radius` receiver radius.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const ME: &str = "ApiEnt";
const OTHER: &str = "ApiEntB";
const FAR: &str = "ApiEntC";

/// Whether the `probe` guest was built (see `plugin_api_v080.rs`).
fn probe_wasm_built() -> bool {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .any(|p| target.join(p).join("probe.wasm").is_file())
}

/// Boot the `probe` profile with its guest staged and connect the test player on the ground.
fn boot() -> Option<(TestServer, FakeClient)> {
    if !probe_wasm_built() {
        assert!(
            std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
            "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
             (cd plugins && cargo build --release -p probe)"
        );
        eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
        return None;
    }
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ME);
    srv.tp(ME, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(ME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// The `eid=<n>` a probe reply carries.
fn eid_in(out: &str) -> i32 {
    out.split("eid=")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("the reply carries no entity id: {out}"))
}

/// R113/R114 — `player.hide-entity` removes the entity from one viewer, keeps it hidden across
/// re-tracking, and `show-entity` pairs it again (Paper `Player#hideEntity` / `showEntity`).
#[test]
fn hiding_an_entity_removes_it_for_one_viewer_and_showing_restores_it() {
    let Some((mut srv, mut me)) = boot() else {
        return;
    };
    let mut other = FakeClient::connect(&mut srv, OTHER);
    srv.tp(OTHER, 2.5, 201.0, 0.5);
    other.sync(&mut srv, 3);
    me.sync(&mut srv, 3);
    let eid = eid_in(&srv.cmd(&format!("probe eidof {OTHER}")));

    me.clear_journal();
    let out = srv.cmd(&format!("probe hide {ME} {OTHER}"));
    assert!(out.contains("hide=true"), "the hide applied: {out}");
    me.sync(&mut srv, 3);
    let removed: Vec<i32> = me
        .all::<wp::RemoveEntities>()
        .into_iter()
        .flat_map(|r| r.entity_ids)
        .collect();
    assert!(removed.contains(&eid), "the hidden entity leaves the viewer's client: {removed:?}");

    // The viewer re-tracks by crossing chunks: the hidden entity must not be paired again.
    me.clear_journal();
    srv.tp(ME, 200.5, 201.0, 0.5);
    me.sync(&mut srv, 3);
    srv.tp(ME, 0.5, 201.0, 0.5);
    me.sync(&mut srv, 5);
    assert!(
        me.all::<wp::AddEntity>().iter().all(|a| a.id != eid),
        "a hidden entity is not paired again when the viewer re-tracks"
    );

    me.clear_journal();
    let out = srv.cmd(&format!("probe show {ME} {OTHER}"));
    assert!(out.contains("show=true"), "the show applied: {out}");
    me.sync(&mut srv, 3);
    assert!(
        me.all::<wp::AddEntity>().iter().any(|a| a.id == eid),
        "showing the entity pairs it with the viewer again"
    );
}

/// R110 — `entity.teleport` moves a non-player entity to the target (the probe's display reads back
/// the position the engine stores), and refuses a player.
#[test]
fn entity_teleport_moves_a_non_player_and_refuses_a_player() {
    let Some((mut srv, mut me)) = boot() else {
        return;
    };
    let eid = eid_in(&srv.cmd("probe dispspawn text 0.5 201 0.5"));
    me.sync(&mut srv, 2);
    let out = srv.cmd(&format!("probe tpent {eid} 100.5 201 0.5"));
    assert!(out.contains("tp=true"), "the display teleports: {out}");
    let read = srv.cmd(&format!("probe dispget {eid}"));
    assert!(read.contains("pos=100.5,201,0.5"), "the display is at the target: {read}");

    let me_eid = eid_in(&srv.cmd(&format!("probe eidof {ME}")));
    let out = srv.cmd(&format!("probe tpent {me_eid} 1 201 1"));
    assert!(out.contains("tp=false"), "a player is not moved by entity.teleport: {out}");
}

/// R111/R112/R113 — a text display spawns with its properties, reads them back, and a `set-display`
/// sends only the metadata entries whose value changed (`SynchedEntityData` semantics).
#[test]
fn display_entities_spawn_read_back_and_update_only_their_changed_metadata() {
    let Some((mut srv, mut me)) = boot() else {
        return;
    };
    let eid = eid_in(&srv.cmd("probe dispspawn text 0.5 201 0.5"));
    me.sync(&mut srv, 3);
    let read = srv.cmd(&format!("probe dispget {eid}"));
    for want in [
        "hello",
        "line=150",
        "bg=1090453504",
        "shadow=true",
        "align=left",
        "billboard=vertical",
        "scale=2,2,2",
        "light=15/7",
        "view=4.5",
    ] {
        assert!(read.contains(want), "the spawned display reads back {want}: {read}");
    }
    assert!(
        me.all::<wp::AddEntity>().iter().any(|a| a.id == eid),
        "the nearby viewer is paired with the display"
    );

    me.clear_journal();
    let out = srv.cmd(&format!("probe dispset {eid}"));
    assert!(out.contains("dispset=true"), "the set applied: {out}");
    me.sync(&mut srv, 3);
    let changed: Vec<u8> = me
        .all::<wp::SetEntityData>()
        .into_iter()
        .filter(|d| d.id == eid)
        .flat_map(|d| d.items.into_iter().map(|i| i.index))
        .collect();
    assert!(
        changed.contains(&15) && changed.contains(&12),
        "billboard (15) and scale (12) are sent: {changed:?}"
    );
    for untouched in [11u8, 13, 14, 17, 23] {
        assert!(
            !changed.contains(&untouched),
            "metadata {untouched} did not change and is not resent: {changed:?}"
        );
    }
    let read = srv.cmd(&format!("probe dispget {eid}"));
    assert!(
        read.contains("billboard=center") && read.contains("scale=3,3,3"),
        "the set is visible on read-back: {read}"
    );
}

/// R114 — `spawn-particle-radius` reaches a player inside the named radius and not one outside it
/// (`ParticleBuilder.receivers(distance)`): the far player is 45 blocks from the burst.
#[test]
fn receiver_radius_reaches_players_within_it_only() {
    let Some((mut srv, mut me)) = boot() else {
        return;
    };
    let mut far = FakeClient::connect(&mut srv, FAR);
    srv.tp(FAR, 45.5, 201.0, 0.5);
    far.sync(&mut srv, 3);
    me.sync(&mut srv, 2);

    far.clear_journal();
    srv.cmd("probe prad 0.5 201 0.5 48");
    far.sync(&mut srv, 3);
    let reached = far.all::<wp::LevelParticles>().len();
    assert!(reached >= 1, "a 48-block radius reaches a player 45 blocks away: {reached}");

    far.clear_journal();
    srv.cmd("probe prad 0.5 201 0.5 32");
    far.sync(&mut srv, 3);
    assert_eq!(
        far.all::<wp::LevelParticles>().len(),
        0,
        "a 32-block radius does not reach a player 45 blocks away"
    );

    far.clear_journal();
    srv.cmd("probe prad 0.5 201 0.5 512 true");
    far.sync(&mut srv, 3);
    assert!(far.all::<wp::LevelParticles>().iter().any(|p| p.override_limiter));
}

/// R115/R116 — the login's address and profile properties reach the guest as the engine holds them.
#[test]
fn the_login_profile_and_address_reach_the_guest() {
    let Some((mut srv, _c)) = boot() else {
        return;
    };
    let addr = srv.player(ME).identity.address;
    let out = srv.cmd(&format!("probe remote {ME}"));
    assert!(
        out.contains(&format!("remote={}:{}", addr.ip(), addr.port())),
        "the guest reads the login address: {out}"
    );
    let count = srv.player(ME).identity.properties.len();
    let out = srv.cmd(&format!("probe props {ME}"));
    assert!(
        out.contains(&format!("props={count} ")),
        "the guest reads the profile properties ({count}): {out}"
    );
}

/// R117: `Entity.setNoGravity` (`Entity`), inverted by Bukkit.
#[test]
fn gravity_setter_updates_state_and_metadata_without_disabling_block_collision() {
    let Some((mut srv, mut c)) = boot() else { return };
    // AI ON: `LivingEntity.aiStep` runs `travel` only for an effective-AI entity
    // (`LivingEntity`), and gravity lives in `travel`, so a
    // `{NoAI:1b}` mob would float whatever the flag says.
    let mob = srv.summon_eid("cat", 3.5, 205.0, 0.5, "{}");
    // Before the first tick: `setNoGravity` does not clear an existing fall
    // (`LivingEntity.travel` only drops the gravity term), so a mob that fell
    // for two ticks keeps sinking at 98 %/tick.
    assert!(srv.cmd(&format!("probe mobflag {mob} gravity false")).contains("mobflag=true"));
    c.clear_journal();
    c.sync(&mut srv, 3);
    assert!(srv.server.entity_of(mob).unwrap().no_gravity);
    assert!(c.all::<wp::SetEntityData>().iter().any(|p| p.id == mob && p.items.iter().any(|i| i.index == 5)));
    let before = srv.server.entity_of(mob).unwrap().feet_pos().y;
    srv.tick_n(5);
    assert!((srv.server.entity_of(mob).unwrap().feet_pos().y - before).abs() < 0.001);
    assert!(srv.cmd(&format!("probe mobflag {mob} gravity true")).contains("mobflag=true"));
    srv.tick_n(8);
    assert!(srv.server.entity_of(mob).unwrap().feet_pos().y < before);
    assert!(srv.cmd("probe mobflag -123 gravity true").contains("mobflag=false"));
}

/// R118: `Mob.setNoAi` (`Mob`); a non-mob is rejected.
#[test]
fn ai_setter_preserves_other_mob_flags() {
    let Some((mut srv, mut c)) = boot() else { return };
    let mob = srv.summon_eid("cat", 3.5, 201.0, 0.5, "{NoAI:1b,LeftHanded:1b}");
    assert!(srv.cmd(&format!("probe mobflag {mob} ai true")).contains("mobflag=true"));
    c.sync(&mut srv, 2);
    let beichen_player::entity::store::EntData::Mob(data) = &srv.server.entity_of(mob).unwrap().data else { panic!("mob") };
    assert!(!data.no_ai);
    assert_eq!(data.mob_flags_byte() & 2, 2);
    assert!(srv.cmd(&format!("probe mobflag {mob} ai false")).contains("mobflag=true"));
    let beichen_player::entity::store::EntData::Mob(data) = &srv.server.entity_of(mob).unwrap().data else { panic!("mob") };
    assert!(data.no_ai);
    let display = eid_in(&srv.cmd("probe dispspawn text 0.5 201 0.5"));
    assert!(srv.cmd(&format!("probe mobflag {display} ai true")).contains("mobflag=false"));
}

/// R119: Paper `LivingEntity#setCollidable` disables entity pushing on both
/// sides; it must not turn a pet into a no-clip entity.
#[test]
fn noncollidable_mobs_do_not_push_and_still_land_on_blocks() {
    let Some((mut srv, _c)) = boot() else { return };
    // AI ON for the drop: `travel` (gravity, block collision) runs only for an
    // effective-AI entity (`LivingEntity`), so a `{NoAI:1b}` pair
    // would hang at the summon height and the floor assertion would be a lie.
    let a = srv.summon_eid("cat", 3.5, 203.0, 0.5, "{}");
    let b = srv.summon_eid("cat", 3.6, 203.0, 0.5, "{}");
    srv.tick_n(30);
    for id in [a, b] {
        assert!(srv.server.entity_of(id).unwrap().on_ground, "the pair lands with AI on");
        // Park it: NoAI skips `travel` (`isEffectiveAi()`), which is exactly
        // vanilla's own gate, and `pushEntities` still runs for a NoAI mob
        // (`LivingEntity.aiStep`, before the gate), so the next window measures
        // the collidable flag and nothing else.
        assert!(srv.cmd(&format!("probe mobflag {id} ai false")).contains("mobflag=true"));
    }
    for (id, x) in [(a, 3.5), (b, 3.6)] {
        let e = srv.server.entity_of_mut(id).unwrap();
        let feet = mc_data::math::Vec3::new(x, 201.0, 0.5);
        e.pos = e.feet_to_center(feet);
        e.vel = mc_data::math::Vec3::ZERO;
        e.on_ground = true;
    }
    for id in [a, b] {
        assert!(srv.cmd(&format!("probe mobflag {id} collidable false")).contains("mobflag=true"));
    }
    srv.tick_n(35);
    for id in [a, b] {
        let e = srv.server.entity_of(id).unwrap();
        assert!(!e.collidable);
        assert!(e.on_ground, "block collision is retained: {:?}", e.feet_pos());
        assert!(e.vel.x.abs() < 1e-6 && e.vel.z.abs() < 1e-6, "no entity push: {:?}", e.vel);
        assert!(!beichen_server::gameplay::vehicle::is_pushable(&srv.server, id));
    }
    assert!(srv.cmd(&format!("probe mobflag {a} collidable true")).contains("mobflag=true"));
    assert!(srv.server.entity_of(a).unwrap().collidable);
}

/// R120: `AgeableMob.setAgeLocked` (`AgeableMob`); the age and
/// growth particles are untouched (unlike the player's growth-pause item).
#[test]
fn age_lock_setter_keeps_babies_young_without_resetting_age() {
    let Some((mut srv, mut c)) = boot() else { return };
    let cat = srv.summon_eid("cat", 3.5, 201.0, 0.5, "{NoAI:1b,Age:-50}");
    assert!(srv.cmd(&format!("probe mobflag {cat} age_lock true")).contains("mobflag=true"));
    let before = match &srv.server.entity_of(cat).unwrap().data {
        beichen_player::entity::store::EntData::Mob(m) => m.age,
        _ => panic!("mob"),
    };
    c.sync(&mut srv, 70);
    let beichen_player::entity::store::EntData::Mob(m) = &srv.server.entity_of(cat).unwrap().data else { panic!("mob") };
    assert!(m.age_locked);
    assert_eq!(m.age, before);
    assert_eq!(m.age_lock_particle_timer, 0);
    assert!(srv.cmd(&format!("probe mobflag {cat} age_lock false")).contains("mobflag=true"));
    let zombie = srv.summon_eid("zombie", 4.5, 201.0, 0.5, "{NoAI:1b}");
    assert!(srv.cmd(&format!("probe mobflag {zombie} age_lock true")).contains("mobflag=false"));
    // Paper Tadpole has the same setter despite not implementing Ageable.
    // `Tadpole.setAgeLocked` (`Tadpole`) is metadata 17.
    let tadpole = srv.summon_eid("tadpole", 5.5, 201.0, 0.5, "{NoAI:1b,Age:100}");
    assert!(srv.cmd(&format!("probe mobflag {tadpole} age_lock true")).contains("mobflag=true"));
    assert!(srv.server.entity_of(tadpole).unwrap().full_meta().iter().any(|item| {
        item.index == 17 && item.value == mc_protocol::metadata::EntityDataValue::Boolean(true)
    }));
}

/// R121: Paper `Pathfinder#moveTo(LivingEntity, 1.0)`, existing native
/// navigation, not a teleport. The configured cat walks toward the target.
#[test]
fn move_to_uses_native_navigation_and_rejects_non_mobs() {
    let Some((mut srv, mut c)) = boot() else { return };
    let cat = srv.summon_eid("cat", 5.5, 201.0, 0.5, "{Silent:1b}");
    let owner = srv.eid(ME);
    // Let the cat land and stand: `createPath` starts from the mob's node set,
    // and the host request refreshes the body from the live attributes.
    c.sync(&mut srv, 3);
    let before = srv.server.entity_of(cat).unwrap().feet_pos().x;
    assert!(srv.cmd(&format!("probe moveto {cat} {owner} 1")).contains("moveto=true"));
    c.sync(&mut srv, 35);
    assert!(srv.server.entity_of(cat).unwrap().feet_pos().x < before, "the native navigation advances");
    assert!(srv.cmd(&format!("probe moveto {owner} {cat} 1")).contains("moveto=false"));
    assert!(srv.cmd(&format!("probe moveto {cat} -123 1")).contains("moveto=false"));
}

/// `ParticleBuilder.force(true)` considers every world player, then the
/// vanilla `ServerLevel.sendParticles` gate (`ServerLevel`)
/// still limits delivery to 512 blocks.
#[test]
fn forced_particle_radius_does_not_reach_players_beyond_512_blocks() {
    let Some((mut srv, mut me)) = boot() else { return };
    let mut far = FakeClient::connect(&mut srv, FAR);
    srv.tp(FAR, 700.5, 201.0, 0.5);
    far.sync(&mut srv, 4);
    me.sync(&mut srv, 2);
    far.clear_journal();
    srv.cmd("probe prad 0.5 201 0.5 512 true");
    far.sync(&mut srv, 3);
    assert!(far.all::<wp::LevelParticles>().is_empty());
}

/// Every guest's on-disable runs in a live host-call window, not a null-server
/// context. Removing a real display from the probe must take effect at once.
#[test]
fn guest_disable_can_remove_entities_through_the_host() {
    let Some((mut srv, _c)) = boot() else { return };
    let display = eid_in(&srv.cmd("probe dispspawn text 0.5 201 0.5"));
    assert!(srv.server.entity_of(display).is_some());
    assert!(srv.cmd(&format!("probe removeondisable {display}")).contains("armed"));
    let mut game = srv.server.services.game.take().into_inner().expect("probe installed");
    game.on_shutdown(&mut srv.server);
    srv.server.services.game.set(game);
    assert!(srv.server.entity_of(display).is_none());
}
