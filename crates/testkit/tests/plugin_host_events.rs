//! Cancellable cosmetic host events through the real probe guest.

use beichen_testkit::{FakeClient, TestServer};
use beichen_player::entity::store::RemovalCause;
use beichen_server::gameplay::entities;

const NAME: &str = "HostEvents";

fn boot() -> Option<(TestServer, FakeClient)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let built = ["release", "debug"].into_iter().any(|p| {
        beichen_testkit::plugin_wasm_dir(&root).join(p).join("probe.wasm").is_file()
    });
    if !built {
        assert!(std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(), "build the probe guest");
        eprintln!("skipping: probe.wasm absent");
        return None;
    }
    let mut srv = TestServer::with_profile("probe").expect("probe profile");
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut client = FakeClient::connect(&mut srv, NAME);
    srv.tp(NAME, 0.5, 201.0, 0.5);
    client.sync(&mut srv, 3);
    Some((srv, client))
}

fn summon(srv: &mut TestServer, kind: &str) -> i32 {
    let before = srv.server.overworld().entities.eids();
    srv.cmd(&format!("summon {kind} 1 201 1 {{NoAI:1b,PersistenceRequired:1b}}"));
    srv.server.overworld().entities.iter().find(|e| !before.contains(&e.eid))
        .expect("summoned entity").eid
}

/// Paper's event is monitoring-only. Entity.setRemoved's single level callback
/// (`Entity`) runs once per removal.
/// A host call cannot re-enter its own guest: notification follows after return.
#[test]
fn entity_remove_covers_plugin_discard_kill_and_direct_store_paths_once() {
    let Some((mut srv, mut c)) = boot() else { return };
    for (cause, expected) in [(RemovalCause::Unload, "Unload"), (RemovalCause::Despawn, "Despawn"),
        (RemovalCause::DimensionChange, "DimensionChange"), (RemovalCause::Discard, "Discard")] {
        let id = summon(&mut srv, "pig");
        entities::remove_entity_with_cause(&mut srv.server, id, cause);
        entities::remove_entity_with_cause(&mut srv.server, id, cause);
        c.sync(&mut srv, 1);
        assert_eq!(srv.cmd(&format!("probe removals {id}")).trim(), format!("removals=EntityRemoveCause::{expected}"));
    }
    let id = summon(&mut srv, "pig");
    srv.cmd(&format!("probe remove {id}"));
    c.sync(&mut srv, 1);
    assert_eq!(srv.cmd(&format!("probe removals {id}")).trim(), "removals=EntityRemoveCause::Plugin");
    let id = summon(&mut srv, "pig");
    let uuid = srv.server.entity_of(id).unwrap().uuid;
    srv.cmd(&format!("kill {uuid}"));
    c.sync(&mut srv, 25);
    assert_eq!(srv.cmd(&format!("probe removals {id}")).trim(), "removals=EntityRemoveCause::Death");
    let id = summon(&mut srv, "pig");
    srv.server.overworld_mut().entities.remove(id);
    c.sync(&mut srv, 1);
    assert_eq!(srv.cmd(&format!("probe removals {id}")).trim(), "removals=EntityRemoveCause::Discard");
}

/// Cancellation leaves the server untouched and corrects the client's predicted
/// slots/cursor with the same full-content packet as vanilla's rejected click
/// (`ServerGamePacketListenerImpl`). The probe reads slots during
/// dispatch, not merely after a rollback.
#[test]
fn inventory_drag_is_precommit_cancellable_and_resynchronizes_the_client() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some((mut srv, mut c)) = boot() else { return };
    srv.player_mut(NAME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(NAME, "cobblestone", 8);
    c.sync(&mut srv, 2);
    c.click_honest(&mut srv, 36);
    c.sync(&mut srv, 1);
    let original = srv.player(NAME).inventory.carried.clone();
    srv.cmd("probe drag cancel");
    c.clear_journal();
    c.right_drag_honest(&mut srv, &[9, 10]);
    c.sync(&mut srv, 2);
    assert_eq!(srv.cmd("probe drag").trim(), "drags=slots=2 before=true");
    assert_eq!(srv.player(NAME).inventory.carried, original);
    assert!(srv.player(NAME).inventory.slots[9].0.is_none());
    assert!(srv.player(NAME).inventory.slots[10].0.is_none());
    let rollback = c.last::<wp::ContainerSetContent>().expect("rejected drag resync");
    assert_eq!(rollback.container_id, 0);
    assert_eq!(rollback.carried, original);
    assert!(rollback.items[9].0.is_none() && rollback.items[10].0.is_none());
    c.assert_inventory_synced(&srv);

    // The cancelled session was reset; a new drag is allowed and fires once.
    srv.cmd("probe drag allow");
    c.clear_journal();
    c.right_drag_honest(&mut srv, &[9, 10]);
    c.sync(&mut srv, 2);
    assert_eq!(srv.cmd("probe drag").trim(), "drags=slots=2 before=true");
    assert_eq!(srv.player(NAME).inventory.slots[9].0.as_ref().unwrap().count, 1);
    assert_eq!(srv.player(NAME).inventory.carried.0.as_ref().unwrap().count, 6);
    assert_eq!(c.count(wp::ContainerSetContent::ID), 0, "honest accepted drag needs no full rollback");
    c.assert_inventory_synced(&srv);
}

#[test]
fn entity_mount_veto_precedes_old_vehicle_detachment_and_passenger_packets() {
    use beichen_server::gameplay::passengers;
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some((mut srv, mut c)) = boot() else { return };
    let rider = summon(&mut srv, "pig");
    let old = summon(&mut srv, "pig");
    let new = summon(&mut srv, "pig");
    assert!(passengers::mount(&mut srv.server, rider, old));
    // Settle the successful mount's frames before the window, so the denied-mount count
    // sees only frames sent after the veto.
    c.sync_settled(&mut srv, 1);
    srv.cmd("probe entityevents cancel");
    c.clear_journal();
    assert!(!passengers::mount(&mut srv.server, rider, new));
    assert_eq!(srv.server.entity_of(rider).unwrap().vehicle, Some(old));
    assert_eq!(srv.server.entity_of(old).unwrap().passengers, vec![rider]);
    assert!(srv.server.entity_of(new).unwrap().passengers.is_empty());
    assert_eq!(srv.cmd("probe entityevents").trim(), format!("entityevents=mount:{rider}:before=true"));
    c.sync(&mut srv, 1);
    assert_eq!(c.count(wp::SetPassengers::ID), 0, "a denied mount sent no false link");
}

#[test]
fn player_leash_veto_keeps_the_lead_and_sends_the_previous_link() {
    use beichen_server::gameplay::leash;
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some((mut srv, mut c)) = boot() else { return };
    srv.player_mut(NAME).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let mob = summon(&mut srv, "pig");
    srv.give(NAME, "lead", 2);
    c.hold(&mut srv, "lead");
    c.sync(&mut srv, 1);
    let player = srv.player(NAME).eid;
    let before = srv.player(NAME).inventory.slots.clone();
    srv.cmd("probe entityevents cancel");
    c.clear_journal();
    leash::leash_interact(&mut srv.server, player, mob, 0);
    assert!(leash::leash_of(srv.server.entity_of(mob).unwrap()).is_none());
    assert_eq!(srv.player(NAME).inventory.slots, before);
    assert_eq!(srv.cmd("probe entityevents").trim(), format!("entityevents=leash:{mob}"));
    c.sync(&mut srv, 1);
    let correction = c.last::<wp::SetEntityLink>().expect("predicted leash corrected");
    assert_eq!(correction.dest_id, 0);
    srv.cmd("probe entityevents allow");
    leash::leash_interact(&mut srv.server, player, mob, 0);
    assert!(leash::leash_of(srv.server.entity_of(mob).unwrap()).is_some());
    assert_eq!(srv.cmd("probe entityevents").trim(), format!("entityevents=leash:{mob}"));
}

#[test]
fn mob_pickup_veto_keeps_ground_stack_and_equipment_unchanged() {
    use beichen_player::entity::{living::SLOT_MAINHAND, store::EntData};
    use mc_data::{item::Item, math::Vec3};
    use mc_protocol::item::ItemStack;
    let Some((mut srv, _c)) = boot() else { return };
    let mob = summon(&mut srv, "zombie");
    let stack = ItemStack { item: Item::from_name("minecraft:iron_sword").unwrap(), count: 1, patch: Default::default() };
    let item = entities::spawn_item_ctor(&mut srv.server, beichen_world::LevelId::OVERWORLD,
        Vec3::new(5.0, 201.0, 1.0), 0, stack.clone()).unwrap();
    srv.cmd("probe entityevents cancel");
    beichen_server::gameplay::mobs::equipment::pick_up_item(&mut srv.server, mob, item);
    let EntData::Item { stack: live, .. } = &srv.server.entity_of(item).unwrap().data else { panic!("item") };
    assert_eq!(live, &stack);
    let EntData::Mob(m) = &srv.server.entity_of(mob).unwrap().data else { panic!("mob") };
    assert!(m.living.equipment[SLOT_MAINHAND].is_empty());
    assert_eq!(srv.cmd("probe entityevents").trim(), format!("entityevents=pickup:{mob}:before=true"));
    srv.cmd("probe entityevents allow");
    beichen_server::gameplay::mobs::equipment::pick_up_item(&mut srv.server, mob, item);
    assert!(srv.server.entity_of(item).is_none());
    let EntData::Mob(m) = &srv.server.entity_of(mob).unwrap().data else { panic!("mob") };
    assert_eq!(m.living.equipment[SLOT_MAINHAND], stack);
}

#[test]
fn entity_drop_veto_prevents_item_creation() {
    use mc_data::item::Item;
    use mc_protocol::item::ItemStack;
    let Some((mut srv, _c)) = boot() else { return };
    let mob = summon(&mut srv, "pig");
    let stack = ItemStack { item: Item::from_name("minecraft:diamond").unwrap(), count: 1, patch: Default::default() };
    let before = srv.server.overworld().entities.len();
    srv.cmd("probe entityevents cancel");
    assert!(entities::spawn_at_location(&mut srv.server, mob, stack.clone()).is_none());
    assert_eq!(srv.server.overworld().entities.len(), before);
    assert_eq!(srv.cmd("probe entityevents").trim(), format!("entityevents=drop:{mob}"));
    srv.cmd("probe entityevents allow");
    assert!(entities::spawn_at_location(&mut srv.server, mob, stack).is_some());
    assert_eq!(srv.server.overworld().entities.len(), before + 1);
    assert_eq!(srv.cmd("probe entityevents").trim(), format!("entityevents=drop:{mob}"));
}

#[test]
fn projectile_impact_carries_its_own_id_for_ownerless_entity_and_block_hits() {
    let Some((mut srv, mut c)) = boot() else { return };
    srv.cmd("summon pig 3 202 0 {NoAI:1b,PersistenceRequired:1b}");
    let victim = srv.server.overworld().entities.iter().find(|e| e.kind.type_name() == "minecraft:pig").unwrap().eid;
    let before = srv.server.overworld().entities.eids();
    srv.cmd("summon snowball 0 202.5 0 {Motion:[1.0d,0.0d,0.0d],NoGravity:1b}");
    let projectile = srv.server.overworld().entities.iter()
        .find(|e| !before.contains(&e.eid)).unwrap().eid;
    c.sync(&mut srv, 8);
    let result = srv.cmd(&format!("probe impacts {projectile}"));
    assert_eq!(result.trim(),
        format!("impacts=projectile={projectile} shooter=None entity=Some({victim}) block=None before=true"));

    srv.cmd("fill 5 201 -1 5 205 1 minecraft:stone");
    let before = srv.server.overworld().entities.eids();
    srv.cmd("summon arrow 2 204 0 {Motion:[1.0d,0.0d,0.0d],NoGravity:1b}");
    let arrow = srv.server.overworld().entities.iter().find(|e| !before.contains(&e.eid)).unwrap().eid;
    c.sync(&mut srv, 8);
    let result = srv.cmd(&format!("probe impacts {arrow}"));
    assert!(result.contains(&format!("projectile={arrow} shooter=None entity=None block=Some(")), "{result}");
    assert!(result.contains("before=true"), "{result}");
    assert_eq!(result.matches("projectile=").count(), 1, "stuck arrow emits once: {result}");
}

#[test]
fn unloading_a_world_reports_each_stored_entity_once_before_tombstoning() {
    let Some((mut srv, mut c)) = boot() else { return };
    let level = srv.server.add_level("beichenmc:removal_fixture", None).unwrap();
    srv.cmd("execute in beichenmc:removal_fixture run summon pig 0 65 0 {NoAI:1b,PersistenceRequired:1b}");
    let id = srv.server.level(level).entities.iter().next().expect("level entity").eid;
    assert!(srv.server.remove_level(level));
    c.sync(&mut srv, 1);
    assert!(srv.server.level(level).entities.is_empty());
    assert_eq!(srv.cmd(&format!("probe removals {id}")).trim(), "removals=EntityRemoveCause::Unload");
}

/// The viewer's player id and uuid, as the guest sees them.
fn viewer(srv: &TestServer) -> (i32, String) {
    let (eid, p) = srv
        .server
        .players.players
        .iter()
        .find(|(_, p)| p.identity.name == NAME)
        .expect("the viewer is online");
    (*eid, p.identity.uuid.to_string())
}

/// `commands.hide-node`: the hidden path is recorded on the viewer alone, and the host
/// does not refuse the viewer's run of it (Bukkit leaves execution to the plugin, which
/// cancels in `on-command-preprocess`). `show-node` clears the record.
#[test]
fn hide_node_records_the_path_on_the_viewer_without_refusing_its_run() {
    let Some((mut srv, mut c)) = boot() else { return };
    let (eid, uuid) = viewer(&srv);
    let line = "team join red";
    let before = srv.server.run_command(Some(eid), NAME, line, 4);
    srv.cmd(&format!("probe hidenode {uuid} team join"));
    c.sync(&mut srv, 1);
    assert_eq!(
        srv.server.players.players[&eid].hidden_command_paths,
        vec![vec!["team".to_string(), "join".to_string()]]
    );
    assert_eq!(srv.server.run_command(Some(eid), NAME, line, 4), before, "hidden paths still run");
    srv.cmd(&format!("probe shownode {uuid} team join"));
    c.sync(&mut srv, 1);
    assert!(srv.server.players.players[&eid].hidden_command_paths.is_empty());
    assert_eq!(srv.server.run_command(Some(eid), NAME, line, 4), before);
}

/// `inventory-changed`: a stack given to the viewer adds a batch that names the
/// viewer, once per tick the slots changed in.
#[test]
fn inventory_changed_reports_the_viewers_changed_slots() {
    let Some((mut srv, mut c)) = boot() else { return };
    let (eid, uuid) = viewer(&srv);
    c.sync(&mut srv, 2);
    let before = srv.cmd("probe invchanges");
    srv.server.give_item(eid, "minecraft:stone", 3).expect("give stone");
    c.sync(&mut srv, 2);
    let after = srv.cmd("probe invchanges");
    assert!(after.contains(&uuid), "a batch names the viewer: {after}");
    assert!(after.len() > before.len(), "the give added a batch: {before} -> {after}");
}
