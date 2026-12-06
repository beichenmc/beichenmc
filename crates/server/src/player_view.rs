//! Re-exports [`PlayerView`] and [`TickContext`] from `beichen-state`, plus
//! convenience constructors on [`crate::server::Server`].

pub use beichen_state::player_view::*;

use crate::level::LevelId;

impl crate::server::Server {
    /// Build a read-only [`PlayerView`] for `level`.
    #[inline]
    pub fn player_view(&self, level: LevelId) -> PlayerView<'_> {
        PlayerView::from_domains(&self.players, self.level(level))
    }

    /// Build a read-only [`TickContext`] for `level`.
    #[inline]
    pub fn tick_context(&self, level: LevelId) -> TickContext<'_> {
        let lvl = self.level(level);
        TickContext::from_core(
            &self.core,
            level,
            lvl.world_ticks.game_time(),
            lvl.spec,
        )
    }
}
