//! C1: a player's saved file that cannot be read refuses the join and is left alone; a file that does not decode is copied
//! aside as `<uuid>_corrupted_<stamp>.dat` and the join answers from `<uuid>.dat_old` (`PlayerDataStorage.load`,
//! `PlayerDataStorage`). Before the fix an unreadable file joined as an empty player, and the next save replaced
//! the only copy; a corrupt file joined empty as well.

use beichen_testkit::{FakeClient, TestServer};
use mc_nbt::Compound;

fn data_dir(srv: &TestServer) -> std::path::PathBuf {
    srv.server.overworld().world.dir.join("players/data")
}

#[test]
fn an_unreadable_player_file_refuses_the_join_and_is_left_alone() {
    const NAME: &str = "UnreadableUna";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let uuid = beichen_net::offline_uuid(NAME);
    // A directory where the player's `.dat` should be: it exists, and `read` fails on it (EISDIR).
    let file = data_dir(&srv).join(format!("{uuid}.dat"));
    std::fs::create_dir_all(&file).unwrap();
    std::fs::write(file.join("sentinel"), b"keep").unwrap();

    let reason = FakeClient::connect_refused_at_join(&mut srv, NAME);
    assert!(
        reason.contains("player data could not be read"),
        "the refusal names the unreadable player data: {reason}"
    );
    assert!(srv.server.players.players.values().all(|p| p.identity.name != NAME), "{NAME} did not join");

    // A save cycle after the refusal must not replace the file or write a new one beside it.
    srv.cmd("save-all flush");
    beichen_world::fswriter::drain();
    assert!(file.is_dir(), "the unreadable player file is still in place");
    assert_eq!(std::fs::read(file.join("sentinel")).unwrap(), b"keep", "the unreadable player file is unchanged");
    assert!(!data_dir(&srv).join(format!("{uuid}.dat_old")).exists(), "no .dat_old was written for the refused player");
}

#[test]
fn a_corrupt_player_file_is_quarantined_and_the_saved_copy_answers_the_join() {
    const NAME: &str = "CorruptCora";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let uuid = beichen_net::offline_uuid(NAME);
    let dir = data_dir(&srv);
    std::fs::create_dir_all(&dir).unwrap();
    // The previous save's copy holds Health 9; the `.dat` the crash left behind does not decode.
    let mut old = Compound::new();
    old.insert("Health", mc_nbt::Tag::Float(9.0));
    std::fs::write(dir.join(format!("{uuid}.dat_old")), mc_nbt::write_gzip_named("", &old).unwrap()).unwrap();
    std::fs::write(dir.join(format!("{uuid}.dat")), b"not gzip at all").unwrap();

    let client = FakeClient::connect(&mut srv, NAME);
    assert!(client.joined, "{NAME} joins from the saved copy: {:?}", client.kicked);
    assert_eq!(srv.health(NAME), 9.0, "the join answers from {uuid}.dat_old");

    let quarantined: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with(&format!("{uuid}_corrupted_")) && n.ends_with(".dat")
        })
        .collect();
    assert_eq!(quarantined.len(), 1, "the corrupt file is copied aside: {quarantined:?}");
    assert_eq!(std::fs::read(&quarantined[0]).unwrap(), b"not gzip at all", "the quarantined copy holds the corrupt bytes");

    // The save after the join writes the restored player back to `<uuid>.dat`.
    srv.cmd("save-all flush");
    beichen_world::fswriter::drain();
    let saved = mc_nbt::read_gzip_named(&std::fs::read(dir.join(format!("{uuid}.dat"))).unwrap())
        .expect("the saved player file decodes")
        .1;
    assert_eq!(saved.get_float("Health"), Some(9.0), "the saved file holds the restored player");
    drop(client);
}
