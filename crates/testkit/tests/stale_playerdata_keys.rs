//! `save_player_data` clears from the file every top-level key the live save view can write
//! (`Server::PLAYER_VIEW_KEYS`) before it lays the view over the file. A key the player no longer has (an explosion impact,
//! a raid omen, a respawn point, effects, a tag, a mount, a pearl, shoulder parrots, a recipe book) must not come back from
//! the previous save. Vanilla rewrites the player compound on each save (`Player`).

use beichen_testkit::{FakeClient, TestServer};
use mc_nbt::{Compound, Tag};

const ALEX: &str = "StaleKeyAlex";

/// Keys the file gets from an earlier session. The live player has none of them, so the view omits each one. `recipeBook`
/// is not here: the view writes it for a live player (a planted one came back overwritten), so it cannot test resurrection.
fn stale_state() -> Vec<(&'static str, Tag)> {
    let compound = || {
        let mut c = Compound::new();
        c.insert("x", Tag::Int(1));
        Tag::Compound(c)
    };
    let one_tag = || Tag::List(mc_nbt::List::from_vec(vec![Tag::String("stale".to_string())]));
    vec![
        ("Tags", one_tag()),
        ("active_effects", one_tag()),
        ("current_explosion_impact_pos", compound()),
        ("last_explosion_impact_pos", compound()),
        ("entered_nether_pos", compound()),
        ("raid_omen_position", compound()),
        ("respawn", compound()),
        ("ShoulderEntityLeft", compound()),
        ("ShoulderEntityRight", compound()),
        ("RootVehicle", compound()),
        ("ender_pearls", one_tag()),
    ]
}

#[test]
fn a_key_the_live_player_no_longer_has_is_not_resurrected_from_the_file() {
    let dir = std::env::temp_dir().join(format!("beichen-stale-playerdata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut srv = TestServer::over_world(&dir).expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    assert!(c.joined, "{ALEX} did not reach play: {:?}", c.kicked);
    c.sync(&mut srv, 2);
    let pid = srv.eid(ALEX);
    let uuid = beichen_net::offline_uuid(ALEX);

    // Every key a fresh player's view writes must be in the list `save_player_data` clears from the file.
    let view = srv.server.player_save_root(pid).expect("the player is online");
    for (key, _) in view.iter() {
        assert!(
            beichen_server::Server::PLAYER_VIEW_KEYS.contains(&key),
            "{key} is written by the save view but not listed in PLAYER_VIEW_KEYS"
        );
    }

    // A clean save, then the stale keys planted in the file as an earlier session left them.
    srv.server.save_player_data(pid);
    let mut pd = beichen_world::playerdata::read_player_data(&dir, &uuid);
    for (key, tag) in stale_state() {
        pd.root.insert(key, tag);
    }
    beichen_world::playerdata::write_player_data(&dir, &uuid, &pd).expect("plant stale keys");

    srv.server.save_player_data(pid);
    let root = beichen_world::playerdata::read_player_data(&dir, &uuid).root;
    for (key, _) in stale_state() {
        assert!(!root.contains_key(key), "{key} came back from the file though the player has no such state");
    }
    // The fields the view always writes are still there.
    assert!(root.contains_key("Pos") && root.contains_key("Inventory") && root.contains_key("DataVersion"));
}
