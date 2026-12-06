//! `/seed` on the live server (vanilla `SeedCommand`): the world seed in `chat.square_brackets`, as a
//! green copy-to-clipboard value (`ComponentUtils.copyOnClickText`, ComponentUtils). The player line is
//! `sendSuccess(..., false)`, so it reaches the sender only.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::{ClickEvent, Text, TextArg, TextContent};

#[test]
fn seed_prints_the_world_seed_in_brackets() {
    let mut srv = TestServer::with_profile_seed("vanilla", 0x5EED_1234).expect("boot vanilla");
    let seed = srv.server.overworld().world.level_dat.seed;
    assert_eq!(srv.cmd("seed"), format!("Seed: [{seed}]"));
}

#[test]
fn seed_for_a_player_is_a_copy_on_click_value() {
    let mut srv = TestServer::with_profile_seed("vanilla", 0x5EED_1234).expect("boot vanilla");
    srv.setup_platform();
    let seed = srv.server.overworld().world.level_dat.seed;
    let mut c = FakeClient::connect(&mut srv, "SeedA");
    c.sync(&mut srv, 3);
    // `/seed` needs LEVEL_GAMEMASTERS (SeedCommand via Commands on a dedicated server).
    srv.cmd("op SeedA");
    c.command(&mut srv, "seed");
    c.until(&mut srv, "seed reply", 60, |c| {
        c.all::<up::SystemChat>().iter().any(|l| matches!(&l.content.content, TextContent::Translatable { key, .. } if key == "commands.seed.success"))
    });

    let reply = c
        .all::<up::SystemChat>()
        .into_iter()
        .find(|l| matches!(&l.content.content, TextContent::Translatable { key, .. } if key == "commands.seed.success"))
        .expect("seed reply")
        .content;
    let TextContent::Translatable { args, .. } = &reply.content else { panic!("not translatable") };
    let [TextArg::Component(bracketed)] = args.as_slice() else { panic!("one bracketed argument") };
    let TextContent::Translatable { key, args, .. } = &bracketed.content else { panic!("brackets") };
    assert_eq!(key, "chat.square_brackets");
    let [TextArg::Component(number)] = args.as_slice() else { panic!("number argument") };
    assert_eq!(number.content, TextContent::Text(seed.to_string()));
    assert_eq!(number.style.click_event, Some(ClickEvent::CopyToClipboard(seed.to_string())));
    let _: Text = reply;
}
