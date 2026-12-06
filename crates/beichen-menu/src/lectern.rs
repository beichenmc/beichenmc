//! `LecternMenu` (`LecternMenu`): one book slot and one
//! page data slot. Unlike every other block menu it has no player-inventory slots
//! (`LecternMenu`), and quick-move returns empty.
//!
//! Button ids: `1` previous page, `2` next page, `3` take the book, and
//! `100 + n` jumps to page `n`. The take-book branch needs the player's gamemode and inventory,
//! so the server host runs it; this module only computes page results.
//!
//! The page itself lives in the block entity (`LecternBlockEntity.setPage`). The
//! menu's data slot mirrors it, and the host writes it back on flush.

use beichen_world::lectern::page_count;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

use crate::menus::finish_open;
use crate::{slot_item, to_slot, Menu, MenuKind, MenuSlot, SlotKind};

/// `LecternMenu.BUTTON_PREV_PAGE`.
pub const BUTTON_PREV_PAGE: i32 = 1;
/// `LecternMenu.BUTTON_NEXT_PAGE`.
pub const BUTTON_NEXT_PAGE: i32 = 2;
/// `LecternMenu.BUTTON_TAKE_BOOK`.
pub const BUTTON_TAKE_BOOK: i32 = 3;
/// `LecternMenu.BUTTON_PAGE_JUMP_RANGE_START`.
pub const BUTTON_PAGE_JUMP_RANGE_START: i32 = 100;

/// Local index of the book slot (`LecternBlockEntity.SLOT_BOOK`).
pub const BOOK_SLOT: usize = 0;

/// `new LecternMenu(containerId, bookAccess, dataAccess)`: the book slot, then the
/// page data slot. `book` is the lectern's book (empty when it has none), `page` its page.
pub fn lectern_menu(pos: BlockPos, id: i32, book: &ItemStack, page: i32) -> Menu {
    let mut menu = Menu::inventory();
    menu.slots.clear();
    menu.slots.push(MenuSlot::local_max(BOOK_SLOT, SlotKind::LecternBook, 1));
    finish_open(&mut menu, MenuKind::Lectern { pos }, id, 1, 1);
    if !book.is_empty() {
        menu.locals[BOOK_SLOT] = to_slot(book.clone());
    }
    menu.data[0] = page;
    menu
}

/// The book the menu shows (`LecternMenu.getBook`).
pub fn book_of(menu: &Menu) -> ItemStack {
    slot_item(&menu.locals[BOOK_SLOT])
}

/// `LecternBlockEntity.getPageCount` of the shown book.
pub fn page_count_of(menu: &Menu) -> i32 {
    page_count(&book_of(menu))
}

/// `LecternBlockEntity.setPage` clamp: `Mth.clamp(page, 0, pageCount - 1)`, kept
/// at 0 for an empty book (the `beichen_world` lectern model's rule).
pub fn clamped_page(menu: &Menu, page: i32) -> i32 {
    page.clamp(0, (page_count_of(menu) - 1).max(0))
}

/// The page a page-changing button sets (`LecternMenu.clickMenuButton`, :
/// `setData(0, …)` runs the block entity's clamp). `None` for the take-book button and for ids
/// this menu does not take.
pub fn page_for_button(menu: &Menu, button: i32) -> Option<i32> {
    let current = menu.data.first().copied().unwrap_or(0);
    match button {
        BUTTON_PREV_PAGE => Some(clamped_page(menu, current - 1)),
        BUTTON_NEXT_PAGE => Some(clamped_page(menu, current + 1)),
        b if b >= BUTTON_PAGE_JUMP_RANGE_START => Some(clamped_page(menu, b - BUTTON_PAGE_JUMP_RANGE_START)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written_book(pages: usize) -> ItemStack {
        use mc_protocol::item::{DataComponent, Filterable, WrittenBookContent};
        let mut stack = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:written_book").expect("written_book"),
            count: 1,
            patch: Default::default(),
        };
        let page = Filterable::raw(mc_protocol::text::Text::literal("p"));
        stack.patch.set_named(
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("t".to_string()),
                author: "a".into(),
                generation: 0,
                pages: vec![page; pages],
                resolved: true,
            }),
        );
        stack
    }

    #[test]
    fn page_buttons_clamp_into_the_book() {
        let menu = lectern_menu(BlockPos::new(0, 0, 0), 1, &written_book(3), 0);
        assert_eq!(page_for_button(&menu, BUTTON_PREV_PAGE), Some(0));
        assert_eq!(page_for_button(&menu, BUTTON_NEXT_PAGE), Some(1));
        assert_eq!(page_for_button(&menu, BUTTON_PAGE_JUMP_RANGE_START + 9), Some(2));
        assert_eq!(page_for_button(&menu, BUTTON_TAKE_BOOK), None);
        assert_eq!(page_for_button(&menu, 42), None);
    }

    #[test]
    fn the_menu_has_one_book_slot_and_no_player_slots() {
        let menu = lectern_menu(BlockPos::new(0, 0, 0), 1, &written_book(1), 0);
        assert_eq!(menu.slots.len(), 1);
        assert_eq!(book_of(&menu).count, 1);
    }
}
