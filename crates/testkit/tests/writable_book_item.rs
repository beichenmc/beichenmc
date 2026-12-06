//! `WritableBookItem` (`WritableBookItem`) — `use` opens the
//! book editor (client-side for a writable book:
//! `ServerPlayer.openItemGui`, `ServerPlayer`, only acts on
//! `WRITTEN_BOOK_CONTENT`) and `ServerboundEditBookPacket` updates the
//! pages (`ServerGamePacketListenerImpl.updateBookContents`):
//! hotbar (0-8) and offhand (40) slots only, pages replace wholesale as
//! unfiltered `Filterable` strings (`filterableFromOutgoing`).

use beichen_server::gameplay::book;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::DataComponent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "WriBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn writable_pages(srv: &TestServer, flat: usize) -> Vec<String> {
    let p = srv.player(N);
    let stack = p.inventory.slots[flat].0.as_ref().expect("book stack");
    match stack.patch.get_named("writable_book_content") {
        Some(DataComponent::WritableBookContent(w)) => {
            w.pages.iter().map(|pg| pg.raw.clone()).collect()
        }
        other => panic!("not a writable book: {other:?}"),
    }
}

#[test]
fn edit_book_replaces_the_writable_book_pages() {
    let (mut srv, mut c) = boot();
    srv.give(N, "writable_book", 1);
    let flat = c.hold(&mut srv, "writable_book") as usize;
    let vslot = (flat - 36) as i32;
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);

    // `WritableBookItem.use` — SUCCESS with no server-side item change and
    // no `ClientboundOpenBookPacket` (that packet is written-book-only).
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);
    assert!(!c.saw::<wp::OpenBook>(), "a writable book opens client-side only");
    assert_eq!(srv.count_item(N, "writable_book"), 1, "use consumes nothing");

    // `handleEditBook` without a title → `updateBookContents`.
    book::handle_edit_book(&mut srv.server, eid, vslot, vec!["hello".into(), "world".into()], None);
    let pages = writable_pages(&srv, flat);
    assert_eq!(pages, ["hello", "world"], "pages replace wholesale");

    // Main-inventory slots are refused (`Inventory.isHotbarSlot(slot) ||
    // slot == 40`).
    book::handle_edit_book(&mut srv.server, eid, 20, vec!["nope".into()], None);
    assert_eq!(writable_pages(&srv, flat), ["hello", "world"], "main-inventory slots are refused");
}
