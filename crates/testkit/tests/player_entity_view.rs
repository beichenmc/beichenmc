//! `data get entity <player>` prints the player's save view: `NbtPredicate.getEntityTagToCompare` (`NbtPredicate`)
//! runs `entity.saveWithoutId` and adds `SelectedItem`. The playerdata file holds the same keys
//! (`ServerPlayer.addAdditionalSaveData`). The expected key sets below follow vanilla's conditions, cited per key.

use beichen_testkit::{FakeClient, TestServer};
use mc_nbt::Compound;
use std::collections::BTreeSet;

const ALEX: &str = "ViewAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    srv.player_mut(ALEX).op_level = 4;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The compound `data get entity <player>` prints (`EntityDataAccessor.getPrintSuccess`).
fn view(srv: &mut TestServer) -> Compound {
    let out = srv.cmd(&format!("data get entity {ALEX}"));
    let body = out.split_once("entity data: ").unwrap_or_else(|| panic!("no query line: {out}")).1;
    mc_nbt::snbt::parse_compound(body.trim()).unwrap_or_else(|e| panic!("not a compound ({e:?}): {out}"))
}

fn keys(c: &Compound) -> BTreeSet<String> {
    c.iter().map(|(k, _)| k.to_string()).collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// The keys every player has, with no conditional key set. Entity.saveWithoutId writes the first ten
/// (Entity); LivingEntity the next eight (LivingEntity; `Brain` is always
/// written); Player the next fifteen (Player, `DataVersion` from `NbtUtils.addCurrentDataVersion`);
/// ServerPlayer the last seven (ServerPlayer, `post_effects` is unconditional).
const BASE: &[&str] = &[
    // Entity.saveWithoutId
    "Pos",
    "Motion",
    "Rotation",
    "fall_distance",
    "Fire",
    "Air",
    "OnGround",
    "Invulnerable",
    "PortalCooldown",
    "UUID",
    // LivingEntity.addAdditionalSaveData
    "Health",
    "HurtTime",
    "DeathTime",
    "AbsorptionAmount",
    "current_impulse_context_reset_grace_time",
    "attributes",
    "FallFlying",
    "Brain",
    // Player.addAdditionalSaveData
    "DataVersion",
    "SelectedItemSlot",
    "SleepTimer",
    "XpP",
    "XpLevel",
    "XpTotal",
    "XpSeed",
    "Score",
    "foodLevel",
    "foodTickTimer",
    "foodSaturationLevel",
    "foodExhaustionLevel",
    "abilities",
    "EnderItems",
    "Inventory",
    // ServerPlayer.addAdditionalSaveData
    "warden_spawn_tracker",
    "playerGameType",
    "seenCredits",
    "Dimension",
    "spawn_extra_particles_on_fall",
    "post_effects",
    "recipeBook",
];

/// A fresh player: exactly the unconditional keys. The conditional ones (`TicksFrozen`, `invulnerable_time`, `Tags`,
/// `active_effects`, `LastDeathLocation`, `respawn`, `previousPlayerGameType`, `RootVehicle`, `ender_pearls`,
/// `SelectedItem`, …) are absent, because their vanilla conditions do not hold.
#[test]
fn fresh_player_view_has_exactly_the_vanilla_keys() {
    let (mut srv, _c) = boot();
    let c = view(&mut srv);
    assert_eq!(keys(&c), set(BASE), "data get entity keys");
}

/// The conditional keys appear when their vanilla condition holds: a tag (`Entity`),
/// an active effect (`LivingEntity`).
#[test]
fn conditional_keys_appear_with_their_state() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("tag {ALEX} add mytag"));
    srv.cmd(&format!("effect give {ALEX} speed 300 1"));
    let c = view(&mut srv);
    let mut want = set(BASE);
    want.insert("Tags".into());
    want.insert("active_effects".into());
    assert_eq!(keys(&c), want, "data get entity keys with state");
    let tags = c.get_list("Tags").expect("Tags");
    assert_eq!(tags.len(), 1, "Tags holds one tag");
}

/// The playerdata file holds the same keys as the view it is written from, and a rejoined player prints the same
/// key set (the save and the load agree).
#[test]
fn playerdata_file_and_rejoined_view_match_the_view_keys() {
    let dir = std::env::temp_dir().join(format!("beichen-player-view-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let before;
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = FakeClient::connect(&mut srv, ALEX);
        srv.player_mut(ALEX).op_level = 4;
        c.sync(&mut srv, 2);
        before = keys(&view(&mut srv));
        srv.cmd("save-all flush");
        let file = beichen_world::playerdata::read_player_data(&dir, &beichen_net::offline_uuid(ALEX));
        assert_eq!(keys(&file.root), before, "playerdata keys");
        drop(c);
        drop(srv);
    }
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let _c = FakeClient::connect(&mut srv, ALEX);
        srv.player_mut(ALEX).op_level = 4;
        assert_eq!(keys(&view(&mut srv)), before, "rejoined keys");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
