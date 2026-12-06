//! `WrittenBookItem` (`WrittenBookItem`) — `use` resolves the
//! book's pages (`WrittenBookContent.resolveForItem`,
//! `WrittenBookContent` — the "resolveBookComponents" of older
//! mappings) and sends `ClientboundOpenBookPacket`
//! (`ServerPlayer.openItemGui`, `ServerPlayer`); an
//! edit-book packet with a title signs the writable book
//! (`ServerGamePacketListenerImpl.signBook`): author = the
//! player's plain-text name, generation 0, pages as literal components,
//! `resolved = true`.

use beichen_server::gameplay::book;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::{DataComponent, Filterable, ItemStack, WrittenBookContent};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::{Text, TextContent};

const N: &str = "SgnBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn written_of(stack: &ItemStack) -> WrittenBookContent {
    match stack.patch.get_named("written_book_content") {
        Some(DataComponent::WrittenBookContent(w)) => w.clone(),
        other => panic!("missing written_book_content: {other:?}"),
    }
}

fn slot_stack(srv: &TestServer, flat: usize) -> ItemStack {
    srv.player(N).inventory.slots[flat].0.clone().expect("book stack")
}

#[test]
fn signing_and_resolve_book_components_on_open() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);

    // Resolve on open: an *unresolved* written book gets its pages resolved
    // (`ComponentUtils.resolve`, `ComponentUtils`) and marked
    // resolved — a score page collapses to the empty component
    // (`ScoreContents.resolve` — this server's scoreboard has no
    // objectives, vanilla's `getObjective == null` fall-through).
    srv.give(N, "written_book", 1);
    let flat2 = c.hold(&mut srv, "written_book") as usize;
    c.sync(&mut srv, 2);
    {
        let p = srv.player_mut(N);
        let stack = p.inventory.slots[flat2].0.as_mut().expect("given written book");
        stack.patch.set_named(
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable { raw: "T".into(), filtered: None },
                author: "cmd".into(),
                generation: 0,
                pages: vec![
                    Filterable { raw: Text::literal("hi"), filtered: None },
                    Filterable {
                        raw: Text {
                            content: TextContent::Score {
                                name: N.to_string(),
                                objective: "obj".into(),
                                value: None,
                            },
                            style: Default::default(),
                            extra: vec![],
                        },
                        filtered: None,
                    },
                ],
                resolved: false,
            }),
        );
    }
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(c.all::<wp::OpenBook>().len(), 1, "one open packet per use");
    assert_eq!(c.all::<wp::OpenBook>()[0].hand, 0, "InteractionHand.MAIN_HAND");
    let w = written_of(&slot_stack(&srv, flat2));
    assert!(w.resolved, "resolveForItem marks the book resolved");
    assert_eq!(w.pages[0].raw.content, TextContent::Text("hi".into()), "literal pages copy");
    assert_eq!(w.pages[1].raw.content, TextContent::Text(String::new()), "score resolves to empty (no objectives)");

    // Sign: the edit packet's title turns the writable book into a written
    // one (`transmuteCopy(Items.WRITTEN_BOOK)` minus the writable content).
    srv.give(N, "writable_book", 1);
    let flat = c.hold(&mut srv, "writable_book") as usize;
    let vslot = (flat - 36) as i32;
    c.sync(&mut srv, 2);
    book::handle_edit_book(&mut srv.server, eid, vslot, vec!["line one".into()], Some("My Book".into()));
    let stack = slot_stack(&srv, flat);
    assert_eq!(stack.item.name(), "minecraft:written_book", "transmuteCopy to the written book");
    assert!(stack.patch.get_named("writable_book_content").is_none(), "writable content removed");
    let w = written_of(&stack);
    assert_eq!(w.title.raw, "My Book");
    assert_eq!(w.author, N, "author = getPlainTextName");
    assert_eq!(w.generation, 0);
    assert!(w.resolved, "signed pages are resolved");
    assert_eq!(w.pages.len(), 1);
    assert_eq!(w.pages[0].raw.content, TextContent::Text("line one".into()), "pages are literal components");

    // Opening the signed book (already resolved → `resolveForItem` reports
    // no change) still sends the open packet.
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert_eq!(c.all::<wp::OpenBook>().len(), 2, "the signed book opens too");
}
