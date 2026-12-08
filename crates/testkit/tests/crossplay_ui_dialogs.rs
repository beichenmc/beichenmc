//! Crossplay UI parity: scoreboards, bossbars, titles/actionbars, worldborder, and ModalForm dialogs.

use beichen_bedrock::forms::{CustomForm, FormResponse, ModalForm, SimpleForm};
use beichen_testkit::{FakeBedrockClient, TestServer};

#[test]
fn scoreboards_bossbars_titles_and_worldborder_do_not_break_bedrock_session() {
    let mut srv = TestServer::new().expect("boot test server");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "UiBedrock", "2535400000004001")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 5).expect("pump spawn");

    // Exercise scoreboard, bossbar, title, actionbar, and worldborder commands.
    srv.cmd("scoreboard objectives add kills dummy \"Kills\"");
    srv.cmd("scoreboard objectives setdisplay sidebar kills");
    srv.cmd("scoreboard players set B_UiBedrock kills 7");
    srv.cmd("bossbar add test:bar \"Crossplay Bossbar\"");
    srv.cmd("bossbar set test:bar players @a");
    srv.cmd("title @a actionbar \"Actionbar Check\"");
    srv.cmd("title @a title \"Title Check\"");
    srv.cmd("worldborder set 200");

    bedrock.pump(&mut srv, 12).expect("pump UI updates");
    assert_eq!(
        srv.server.players.conn_eid.len(),
        1,
        "Bedrock session must stay connected across UI broadcasts"
    );

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}

#[test]
fn modal_form_builders_and_response_roundtrip() {
    // Verify SimpleForm, ModalForm, and CustomForm JSON schema + FormResponse::parse
    let simple_json = SimpleForm::new("Menu", "Choose an option")
        .button("Play")
        .button("Spectate")
        .to_json();
    assert!(simple_json.contains("\"type\":\"form\""));

    let modal_json = ModalForm::new("Confirm", "Proceed?", "Yes", "No").to_json();
    assert!(modal_json.contains("\"type\":\"modal\""));

    let custom_json = CustomForm::new("Settings")
        .label("Configure preferences")
        .toggle("Show Coordinates", true)
        .slider("Render Distance", 4.0, 16.0, 1.0, 8.0)
        .to_json();
    assert!(custom_json.contains("\"type\":\"custom_form\""));

    assert!(matches!(
        FormResponse::parse(Some("0")).expect("parse button"),
        FormResponse::Simple(0)
    ));
    assert!(matches!(
        FormResponse::parse(Some("true")).expect("parse modal"),
        FormResponse::Modal(true)
    ));
    assert!(matches!(
        FormResponse::parse(None).expect("parse cancel"),
        FormResponse::Closed
    ));

    let mut srv = TestServer::new().expect("boot test server");
    let (bridge, mut bedrock) =
        FakeBedrockClient::join_single(&mut srv, "FormBedrock", "2535400000004002")
            .expect("join bedrock client");

    bedrock.pump(&mut srv, 5).expect("pump");
    bedrock
        .send_modal_form_response(&srv, 1, Some("0"))
        .expect("send modal form response");
    bedrock
        .send_modal_form_response(&srv, 2, None)
        .expect("send modal form cancel");
    bedrock.pump(&mut srv, 5).expect("pump after forms");
    assert_eq!(srv.server.players.conn_eid.len(), 1);

    bedrock.disconnect(&srv);
    bridge.shutdown(&srv);
}
