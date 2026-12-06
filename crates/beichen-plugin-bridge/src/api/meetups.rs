//! `meetups` interface — the Meetups-only host calls: the arena block journal
//! and the tick-watchdog probes. Bodies moved from `extras.rs`; chunk pins,
//! the seeded RNG and the parked-death drain stay in `extras` (base).

use mc_data::math::{BlockPos, Vec3};

use beichen_plugin_types::host::BoundingBox;

use super::super::ctx::ServerCtx;
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl Api<'_> {
    /// Arena block journal — arm for the round cell (first-write originals
    /// of every block the round touches are kept).
    pub fn begin_block_journal(&mut self, region: BoundingBox) {
        let to_pos =
            |v: Vec3| BlockPos::new(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32);
        let region = beichen_world::journal::JournalRegion::from_corners(
            to_pos(region.min),
            to_pos(region.max),
        );
        self.server.overworld_mut().world.journal_begin(region);
    }

    /// Queue the journal restore: the originals are written back a bounded batch
    /// per server tick ([`Server::journal_restore_tick`]), which also sends the
    /// client updates. Returns how many originals were queued.
    pub fn restore_block_journal(&mut self, exclude: BoundingBox) -> usize {
        let to_pos =
            |v: Vec3| BlockPos::new(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32);
        let exclude = beichen_world::journal::JournalRegion::from_corners(
            to_pos(exclude.min),
            to_pos(exclude.max),
        );
        self.server
            .overworld_mut()
            .world
            .journal_restore_begin(exclude)
    }

    /// Originals still queued by [`Self::restore_block_journal`] (the per-tick batch has not
    /// written them yet). Zero once the restore has drained.
    pub fn journal_restore_pending(&self) -> usize {
        self.server.overworld().world.journal_restore_queue.len()
    }

    /// Profiler/watchdog tick section: the guest names the `on_tick`
    /// section it is entering; the label interns into a dynamic phase id
    /// (`tick::label`), so the watchdog probe, the phase ring and the
    /// sampler tags name it.
    pub fn tick_section(&mut self, label: String) {
        beichen_state::profile::section_on(self.server.tick_profile_mut(), &label);
    }

    /// Watchdog probe: the block being written by the dome drain.
    pub fn tick_block_pos(&mut self, pos: BlockPos) {
        beichen_state::tick_phase::set_pos(pos);
    }
}

fn wit_bbox(b: wt::BoundingBox) -> BoundingBox {
    BoundingBox {
        min: Vec3::new(b.min.x, b.min.y, b.min.z),
        max: Vec3::new(b.max.x, b.max.y, b.max.z),
    }
}

impl wit::meetups::Host for ServerCtx {
    fn begin_block_journal(&mut self, region: wt::BoundingBox) -> R<()> {
        let mut api = self.api()?;
        api.begin_block_journal(wit_bbox(region));
        Ok(())
    }

    fn restore_block_journal(&mut self, exclude: wt::BoundingBox) -> R<u32> {
        let mut api = self.api()?;
        Ok(api.restore_block_journal(wit_bbox(exclude)) as u32)
    }

    fn journal_restore_pending(&mut self) -> R<u32> {
        let api = self.api()?;
        Ok(api.journal_restore_pending() as u32)
    }

    fn tick_section(&mut self, label: String) -> R<()> {
        let _pc = beichen_plugin_host::stats::clock();
        {
            let mut api = self.api()?;
            api.tick_section(label);
        }
        beichen_plugin_host::stats::import(&self.plugin, "tick_section", _pc);
        Ok(())
    }

    fn tick_block_pos(&mut self, pos: wt::BlockPos) -> R<()> {
        let mut api = self.api()?;
        api.tick_block_pos(BlockPos::new(pos.x, pos.y, pos.z));
        Ok(())
    }
}
