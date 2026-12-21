//! Presentation-only skin masking (`skin-mask.set-skin-hidden`): a
//! masked player's outgoing player-info entries carry no `textures`
//! property (to existing viewers on the refresh, and to later joiners
//! from the join path), the authoritative profile is untouched, the
//! reveal restores the real textures, and repeating the current state
//! sends nothing.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use uuid::Uuid;

/// `(name, value)` properties of the LAST player-info entry `client`
/// received for `uuid`.
fn latest_props(client: &FakeClient, uuid: Uuid) -> Vec<(String, String)> {
    client
        .all::<wp::PlayerInfoUpdate>()
        .iter()
        .flat_map(|u| u.entries.iter())
        .filter(|e| e.profile_id == uuid)
        .filter_map(|e| e.profile.as_ref())
        .last()
        .map(|p| {
            p.properties
                .iter()
                .map(|pr| (pr.name.clone(), pr.value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn has_textures(props: &[(String, String)], value: &str) -> bool {
    props.iter().any(|(n, v)| n == "textures" && v == value)
}

#[test]
fn skin_mask_suppresses_textures_until_revealed() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut subject = FakeClient::connect(&mut srv, "MaskSubject");
    subject.sync(&mut srv, 8);
    let uuid = srv.player("MaskSubject").identity.uuid;
    // Give the subject an authoritative textures property (as a login
    // or a proxy skin update would), BEFORE any observer joins.
    srv.server
        .players_mut()
        .players
        .values_mut()
        .find(|p| p.identity.uuid == uuid)
        .expect("subject online")
        .identity
        .properties
        .push(mc_protocol::item::ProfileProperty {
            name: "textures".to_string(),
            value: "dGV4dHVyZQ==".to_string(),
            signature: None,
        });

    // An observer joining now sees the real textures.
    let mut observer = FakeClient::connect(&mut srv, "MaskObserver");
    observer.sync(&mut srv, 8);
    assert!(
        has_textures(&latest_props(&observer, uuid), "dGV4dHVyZQ=="),
        "unmasked join entry carries the textures"
    );
    let removes_before = observer.all::<wp::PlayerInfoRemove>().len();

    // Mask: the refresh reaches the observer without the property.
    assert!(
        srv.server.set_player_skin_hidden(uuid, true),
        "first mask applies"
    );
    observer.sync(&mut srv, 4);
    assert_eq!(
        observer.all::<wp::PlayerInfoRemove>().len(),
        removes_before + 1,
        "masking re-broadcasts the entry once"
    );
    let masked = latest_props(&observer, uuid);
    assert!(
        !masked.iter().any(|(n, _)| n == "textures"),
        "masked entry omits textures: {masked:?}"
    );

    // Repeating the same state is a deduped no-op.
    assert!(
        !srv.server.set_player_skin_hidden(uuid, true),
        "duplicate mask is a no-op"
    );
    observer.sync(&mut srv, 4);
    assert_eq!(
        observer.all::<wp::PlayerInfoRemove>().len(),
        removes_before + 1,
        "a duplicate mask sends nothing"
    );

    // Reveal: the authoritative textures come back.
    assert!(
        srv.server.set_player_skin_hidden(uuid, false),
        "reveal applies"
    );
    observer.sync(&mut srv, 4);
    assert!(
        has_textures(&latest_props(&observer, uuid), "dGV4dHVyZQ=="),
        "revealed entry carries the real textures again"
    );

    // Masked again: a LATE joiner gets the masked entry from the join path.
    assert!(srv.server.set_player_skin_hidden(uuid, true));
    let mut late = FakeClient::connect(&mut srv, "MaskLate");
    late.sync(&mut srv, 8);
    let late_props = latest_props(&late, uuid);
    assert!(
        !late_props.iter().any(|(n, _)| n == "textures"),
        "late joiner gets the masked entry: {late_props:?}"
    );
}

#[test]
fn skin_mask_bypass_viewer_retains_real_textures() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();

    let mut subject = FakeClient::connect(&mut srv, "BypassSubject");
    subject.sync(&mut srv, 8);
    let subject_uuid = srv.player("BypassSubject").identity.uuid;
    srv.server
        .players_mut()
        .players
        .values_mut()
        .find(|p| p.identity.uuid == subject_uuid)
        .expect("subject online")
        .identity
        .properties
        .push(mc_protocol::item::ProfileProperty {
            name: "textures".to_string(),
            value: "c3BlY3RhdG9yLXJlYWw=".to_string(),
            signature: None,
        });

    let mut normal = FakeClient::connect(&mut srv, "NormalViewer");
    normal.sync(&mut srv, 8);
    let mut bypass = FakeClient::connect(&mut srv, "StaffBypass");
    bypass.sync(&mut srv, 8);
    let bypass_uuid = srv.player("StaffBypass").identity.uuid;

    // Mask the subject: both viewers initially omit textures.
    assert!(srv.server.set_player_skin_hidden(subject_uuid, true));
    normal.sync(&mut srv, 4);
    bypass.sync(&mut srv, 4);
    assert!(!latest_props(&normal, subject_uuid).iter().any(|(n, _)| n == "textures"));
    assert!(!latest_props(&bypass, subject_uuid).iter().any(|(n, _)| n == "textures"));

    let normal_removes = normal.all::<wp::PlayerInfoRemove>().len();
    let bypass_removes = bypass.all::<wp::PlayerInfoRemove>().len();

    // Grant bypass to StaffBypass: only StaffBypass receives the refresh with real textures.
    assert!(srv.server.set_player_skin_mask_bypass(bypass_uuid, true));
    assert!(!srv.server.set_player_skin_mask_bypass(bypass_uuid, true)); // duplicate no-op
    normal.sync(&mut srv, 4);
    bypass.sync(&mut srv, 4);
    assert_eq!(normal.all::<wp::PlayerInfoRemove>().len(), normal_removes);
    assert_eq!(bypass.all::<wp::PlayerInfoRemove>().len(), bypass_removes + 1);
    assert!(!latest_props(&normal, subject_uuid).iter().any(|(n, _)| n == "textures"));
    assert!(has_textures(
        &latest_props(&bypass, subject_uuid),
        "c3BlY3RhdG9yLXJlYWw="
    ));

    // A full reveal -> re-mask keeps the bypass viewer unmasked and the normal viewer masked.
    assert!(srv.server.set_player_skin_hidden(subject_uuid, false));
    assert!(srv.server.set_player_skin_hidden(subject_uuid, true));
    normal.sync(&mut srv, 4);
    bypass.sync(&mut srv, 4);
    assert!(!latest_props(&normal, subject_uuid).iter().any(|(n, _)| n == "textures"));
    assert!(has_textures(
        &latest_props(&bypass, subject_uuid),
        "c3BlY3RhdG9yLXJlYWw="
    ));

    // Revoking bypass sends the masked entry back to StaffBypass only.
    assert!(srv.server.set_player_skin_mask_bypass(bypass_uuid, false));
    normal.sync(&mut srv, 4);
    bypass.sync(&mut srv, 4);
    assert!(!latest_props(&bypass, subject_uuid).iter().any(|(n, _)| n == "textures"));
    assert!(!latest_props(&normal, subject_uuid).iter().any(|(n, _)| n == "textures"));
}
