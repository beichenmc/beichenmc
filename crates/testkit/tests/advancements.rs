//! Advancements on the live server: an API grant reaches the client as an update packet, the
//! completion announces in chat and fires the advancement event, the rewards are paid, and the
//! save file round-trips through join and quit.
//!
//! Vanilla: `PlayerAdvancements.award` / `flushDirty` / `save` (`PlayerAdvancements`),
//! `AdvancementRewards.grant` (`AdvancementRewards`).

use std::sync::{Arc, Mutex};

use beichen_server::gameplay::advancements::{self, tree};
use beichen_server::gameplay::{EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::{Text, TextArg, TextContent};

const N: &str = "AdvA";
type Log = Arc<Mutex<Vec<String>>>;

/// `GameMode` double that records every `on_advancement` (the `PlayerAdvancementDoneEvent` seam).
struct Recorder(Log);

impl GameMode for Recorder {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY.with(EventKind::Advancement)
    }

    fn on_advancement(&mut self, _server: &mut Server, _player: i32, advancement: &str) {
        self.0.lock().unwrap().push(advancement.to_owned());
    }
}

fn boot() -> (TestServer, FakeClient, Log) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    let log: Log = Arc::default();
    srv.server.set_game(Box::new(Recorder(log.clone())));
    (srv, c, log)
}

fn translation_key(t: &Text) -> Option<&str> {
    match &t.content {
        TextContent::Translatable { key, .. } => Some(key.as_str()),
        _ => None,
    }
}

#[test]
fn grant_reaches_the_client_and_fires_the_event() {
    let (mut srv, mut c, log) = boot();
    let eid = srv.eid(N);

    let out = advancements::award(&mut srv.server, eid, "minecraft:story/root", "crafting_table");
    assert!(out.granted && out.completed);
    assert!(!advancements::award(&mut srv.server, eid, "minecraft:story/root", "crafting_table").granted);
    // The tick flush sends the packet; the client reads it on a later pump. Wait for the packet
    // that adds the root: the join already sent one (a recipe unlocked on the first tick), so
    // `saw` would return before this grant's packet arrives.
    let is_root = |a: &mc_protocol::packets::play_clientbound_ui::AdvancementHolderEntry| {
        a.id.namespace == "minecraft" && a.id.path == "story/root"
    };
    c.until(&mut srv, "root update", 200, |c| {
        c.all::<up::UpdateAdvancements>().iter().any(|u| u.added.iter().any(|a| is_root(&a.holder)))
    });

    let updates = c.all::<up::UpdateAdvancements>();
    let u = updates
        .iter()
        .rev()
        .find(|u| u.added.iter().any(|a| is_root(&a.holder)))
        .expect("the tick flush sent an UpdateAdvancements that adds the root");
    let root = u.added.iter().map(|a| &a.holder).find(|a| is_root(a)).expect("a done root is added to the client");
    let display = root.value.display.as_ref().expect("root has a display");
    assert_eq!(translation_key(&display.title), Some("advancements.story.root.title"));
    assert_eq!(display.frame, 0, "task frame");
    assert_eq!(root.value.requirements, vec![vec!["crafting_table".to_string()]]);
    let (_, p) = u
        .progress
        .iter()
        .find(|(id, _)| id.path == "story/root")
        .expect("progress for the root");
    assert!(p.criteria.iter().any(|(n, c)| n == "crafting_table" && c.obtained.is_some()));

    assert_eq!(*log.lock().unwrap(), vec!["minecraft:story/root".to_string()], "one real advancement event");
}

#[test]
fn completion_announces_in_chat() {
    let (mut srv, mut c, log) = boot();
    let eid = srv.eid(N);
    // `story/mine_stone` announces (no `announce_to_chat: false`); the root does not.
    advancements::award(&mut srv.server, eid, "minecraft:story/mine_stone", "get_stone");
    c.until(&mut srv, "announcement", 200, |c| {
        c.all::<up::SystemChat>().iter().any(|l| translation_key(&l.content) == Some("chat.type.advancement.task"))
    });
    let lines = c.all::<up::SystemChat>();
    let line = lines
        .iter()
        .find(|l| translation_key(&l.content) == Some("chat.type.advancement.task"))
        .expect("the announcement is broadcast");
    let TextContent::Translatable { args, .. } = &line.content.content else { unreachable!() };
    assert_eq!(args.len(), 2, "player name and [advancement]");
    // `Advancement.name`: `[` + translated title (hover: title, newline, description) + `]`.
    let TextArg::Component(name) = &args[1] else { panic!("the advancement name is a component") };
    assert!(matches!(&name.content, TextContent::Text(s) if s == "["));
    let title = &name.extra[0];
    assert_eq!(translation_key(title), Some("advancements.story.mine_stone.title"));
    assert_eq!(log.lock().unwrap().len(), 1);

    // The gamerule silences the line, not the event.
    srv.server.core.gamerules.insert("show_advancement_messages".into(), 0);
    let before = c.all::<up::SystemChat>().len();
    advancements::award(&mut srv.server, eid, "minecraft:story/root", "crafting_table");
    c.sync(&mut srv, 20);
    assert_eq!(c.all::<up::SystemChat>().len(), before, "no line with show_advancement_messages off");
    assert_eq!(log.lock().unwrap().len(), 2, "the event still fires");
}

#[test]
fn rewards_pay_experience() {
    let (mut srv, _c, _log) = boot();
    let eid = srv.eid(N);
    let t = tree();
    let node = t
        .iter()
        .find(|n| n.advancement.rewards.experience > 0 && n.advancement.criteria.len() == 1)
        .expect("vanilla has single-criterion advancements with experience");
    let want = node.advancement.rewards.experience;
    let criterion = node.advancement.criteria.keys().next().unwrap().clone();
    let before = srv.player(N).xp_total;
    advancements::award(&mut srv.server, eid, &node.id, &criterion);
    assert_eq!(srv.player(N).xp_total - before, want, "AdvancementRewards.grant gives {want} xp");
}

#[test]
fn save_file_round_trips_through_quit_and_join() {
    let (mut srv, _c, _log) = boot();
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    advancements::award(&mut srv.server, eid, "minecraft:story/root", "crafting_table");
    advancements::award(&mut srv.server, eid, "minecraft:story/mine_stone", "get_stone");

    srv.server.save_player_data(eid);
    beichen_world::fswriter::drain();
    let path = srv.server.overworld().world.dir.join("players/advancements").join(format!("{uuid}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["DataVersion"], serde_json::json!(mc_data::DATA_VERSION));
    assert!(v["minecraft:story/root"]["criteria"]["crafting_table"].is_string());
    assert_eq!(v["minecraft:story/mine_stone"]["done"], serde_json::json!(true));

    // Quit (the state is dropped) and join again: the progress is loaded from the file.
    advancements::forget(&mut srv.server, uuid);
    assert!(advancements::state_of(&srv.server, eid).is_none());
    let dir = srv.server.overworld().world.dir.clone();
    let root = beichen_world::playerdata::read_player_data(&dir, &uuid).root;
    advancements::on_join(&mut srv.server, eid, None, &root);
    let t = tree();
    let state = advancements::state_of(&srv.server, eid).expect("state reloaded");
    assert!(state.is_done(&t, t.index_of("minecraft:story/root").unwrap()));
    assert!(state.is_done(&t, t.index_of("minecraft:story/mine_stone").unwrap()));
    assert!(!state.is_done(&t, t.index_of("minecraft:story/upgrade_tools").unwrap()));
}

/// A player a guest hid by default (a vanished staff member) is awarded the advancement (the award and its event
/// happen), but only the player sees its announcement, as in SuperVanish's HideAdvancementMessages.
/// Unvanishing restores the broadcast.
#[test]
fn a_vanished_players_advancement_announces_only_to_the_player() {
    let (mut srv, mut c, log) = boot();
    let mut observer = FakeClient::connect(&mut srv, "AdvWatcher");
    let eid = srv.eid(N);
    let uuid = srv.server.players.players.get(&eid).expect("AdvA is online").identity.uuid;
    srv.server.set_hidden_by_default(uuid, true);
    advancements::award(&mut srv.server, eid, "minecraft:story/mine_stone", "get_stone");
    let sees_announcement = |c: &FakeClient| {
        c.all::<up::SystemChat>().iter().any(|l| translation_key(&l.content) == Some("chat.type.advancement.task"))
    };
    c.until(&mut srv, "private announcement", 200, sees_announcement);
    observer.barrier(&mut srv);
    assert!(!sees_announcement(&observer), "another player saw a vanished player's advancement");
    assert_eq!(log.lock().unwrap().len(), 1, "the award still fires its event");

    srv.server.set_hidden_by_default(uuid, false);
    advancements::award(&mut srv.server, eid, "minecraft:story/upgrade_tools", "stone_pickaxe");
    observer.until(&mut srv, "public announcement after unvanish", 200, sees_announcement);
}

/// A spectator completing a display advancement still receives the private chat line
/// (so popups/feedback work) without broadcasting to survival bystanders.
#[test]
fn a_spectators_advancement_announces_only_to_the_player() {
    let (mut srv, mut spectator, log) = boot();
    let mut bystander = FakeClient::connect(&mut srv, "AdvSurvival");
    bystander.sync(&mut srv, 3);
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).expect("AdvA is online").gamemode =
        beichen_player::GAMEMODE_SPECTATOR;

    advancements::award(&mut srv.server, eid, "minecraft:story/mine_stone", "get_stone");
    let sees_announcement = |c: &FakeClient| {
        c.all::<up::SystemChat>().iter().any(|l| translation_key(&l.content) == Some("chat.type.advancement.task"))
    };
    spectator.until(&mut srv, "spectator private announcement", 200, sees_announcement);
    bystander.barrier(&mut srv);
    assert!(!sees_announcement(&bystander), "survival bystander saw a spectator's advancement");
    assert_eq!(log.lock().unwrap().len(), 1, "the award still fires its event");

    // Switching back to survival restores public broadcasts.
    srv.server.players.players.get_mut(&eid).expect("AdvA is online").gamemode = 0;
    advancements::award(&mut srv.server, eid, "minecraft:story/upgrade_tools", "stone_pickaxe");
    bystander.until(&mut srv, "public announcement after leaving spectator", 200, sees_announcement);
}

/// Completing an advancement with an XP reward (e.g. `minecraft:nether/explore_nether`,
/// "Hot Tourist Destinations", 500 XP) must immediately transmit `SetExperience` to the client.
#[test]
fn advancement_experience_reward_sends_set_experience_packet() {
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c, _log) = boot();
    let eid = srv.eid(N);
    c.sync(&mut srv, 4);
    c.clear_journal();

    for biome in [
        "minecraft:nether_wastes",
        "minecraft:soul_sand_valley",
        "minecraft:crimson_forest",
        "minecraft:warped_forest",
        "minecraft:basalt_deltas",
    ] {
        advancements::award(&mut srv.server, eid, "minecraft:nether/explore_nether", biome);
    }
    c.sync(&mut srv, 4);

    assert_eq!(srv.player(N).xp_total, 500, "Hot Tourist Destinations grants 500 XP");
    assert!(!srv.player(N).xp_dirty, "xp_dirty cleared after sync_xp");
    let xp_pkts: Vec<_> = c.all::<wp::SetExperience>();
    assert_eq!(
        xp_pkts.len(),
        1,
        "client must receive exactly one SetExperience packet (got {xp_pkts:?})"
    );
    assert_eq!(xp_pkts[0].total, 500);
    assert!(xp_pkts[0].level > 0);
}
