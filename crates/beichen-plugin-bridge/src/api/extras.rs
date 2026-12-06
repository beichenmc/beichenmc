//! `extras` interface — the base `GameHost` methods with no Bukkit analogue:
//! chunk pregen pins, the seeded RNG and the parked-death drain. The
//! Meetups-only arena journal and tick probes live in `meetups.rs`.

use mc_data::math::ChunkPos;

use super::super::ctx::ServerCtx;
use super::{Api, ApiR};

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl ApiR<'_> {
    /// `ChunkPregen.isDone` — chunk is resident, promoted (`Full`), and non-halo
    /// (`World::is_ticking`), so arena fill / teleport never lands on an unpromoted
    /// or empty chunk (`MH-082`).
    pub fn chunk_ready(&self, cx: i32, cz: i32) -> bool {
        self.server
            .overworld()
            .world
            .is_ticking(ChunkPos::new(cx, cz))
    }
}

impl Api<'_> {
    /// Pregen batch — queue the load + pin so the unload sweep can't drop
    /// it (`ChunkPregen` force-load parity). The pin lives in
    /// `force_loaded_mode`, so `/forceload` never clears it and
    /// `release_chunk` never drops a user `/forceload`.
    pub fn request_chunk(&mut self, cx: i32, cz: i32) {
        let pos = ChunkPos::new(cx, cz);
        self.server
            .overworld_mut()
            .world
            .force_loaded_mode
            .insert(pos);
        self.shared.pinned.insert(pos);
        self.server.overworld_mut().world.request_load(pos);
    }

    /// Drop a pin this plugin took via `request_chunk`; the chunk unloads
    /// again once nothing else holds it. Chunks never pinned (user
    /// `/forceload` entries) are left alone.
    pub fn release_chunk(&mut self, cx: i32, cz: i32) {
        let pos = ChunkPos::new(cx, cz);
        self.shared.pinned.remove(&pos);
        self.server
            .overworld_mut()
            .world
            .force_loaded_mode
            .remove(&pos);
    }

    /// Deterministic RNG — one draw from the seeded per-server `StdRng`.
    pub fn rng_u64(&mut self) -> u64 {
        use rand::RngCore;
        self.shared.rng.next_u64()
    }
}

/// `DeathInfo` → the WIT `player-death-event` record, the same mapping the
/// bridge's `on_death_ctx` dispatch uses (`plugins/bridge.rs`) for a SYNCHRONOUS
/// death (a parked one builds [`parked_death_record`], whose `drops` are empty).
/// The parked replay only feeds the game's `on_death`, so `keep-drops`/
/// `show-death-message` are inert here.
pub(crate) fn death_record(
    server: &dyn beichen_state::hooks::HostOps,
    info: &beichen_state::hooks::DeathInfo,
) -> wit::events::PlayerDeathEvent {
    death_record_with(server, info, &info.drops)
}

/// [`death_record`] against an explicit drop list: a parked death passes an
/// empty slice, so the stacks are never encoded only to be discarded.
fn death_record_with(
    server: &dyn beichen_state::hooks::HostOps,
    info: &beichen_state::hooks::DeathInfo,
    stacks: &[mc_protocol::item::ItemStack],
) -> wit::events::PlayerDeathEvent {
    use super::super::ctx::{stack_to_bytes, text_to_json};
    wit::events::PlayerDeathEvent {
        player: server
            .players().players
            .get(&info.victim)
            .map(|p| p.identity.uuid.to_string())
            .unwrap_or_default(),
        killer: info
            .killer
            .and_then(|k| server.players().players.get(&k))
            .map(|p| p.identity.uuid.to_string()),
        cause: info.cause.to_string(),
        pos: wit::types::Vec3 {
            x: info.pos.x,
            y: info.pos.y,
            z: info.pos.z,
        },
        drops: stacks.iter().map(stack_to_bytes).collect(),
        keep_drops: true,
        // The host's vanilla-broadcast decision, so a replay can tell whether the line is already
        // out: the `show_death_messages` gamerule decides it, and a captured death
        // (`DeathInfo::deferred_line`) had its line suppressed for the replay to print
        // (`plugins/uhc/src/events_death.rs`).
        show_death_message: !info.deferred_line
            && beichen_world::gamerules::get_bool(
                &server.core().gamerules,
                beichen_world::gamerules::rules::SHOW_DEATH_MESSAGES,
            ),
        // R81 keeps its plain message for telemetry; the component retains the
        // translation key, arguments and styles for the chat feed.
        death_message: info.death_message.clone(),
        death_message_component: info.death_message_component.as_ref().map(text_to_json),
    }
}

/// The record a PARKED death hands a guest: [`death_record`] with an EMPTY
/// `drops` list, on both the captured delivery (`plugins/bridge.rs`
/// `on_death_ctx`) and this poll drain.
///
/// A parked death keeps `die`'s vanilla drop step (`gameplay/health.rs` step 5,
/// `Player.dropEquipment`, `Player`, `Inventory.dropAll`,
/// `Inventory`): the inventory is on the ground as item entities
/// before the replay runs. A guest that sinks `drops` into a death chest
/// (`SafeLootScen`, `GraveRobbersScen`, `TimeBombScen`,
/// `DeathLootSweeper`'s late-drop pass) would put a second copy of the same
/// stacks there. Nothing is lost by the empty list: every stack exists once, on
/// the ground. Consumers handle it: Safe Loot places its (empty) chest, Time
/// Bomb and Grave Robbers return early on an empty list, the sweeper answers
/// `true` and moves nothing.
pub(crate) fn parked_death_record(
    server: &dyn beichen_state::hooks::HostOps,
    info: &beichen_state::hooks::DeathInfo,
) -> wit::events::PlayerDeathEvent {
    death_record_with(server, info, &[])
}

impl wit::extras::Host for ServerCtx {
    fn chunk_ready(&mut self, cx: i32, cz: i32) -> R<bool> {
        let api = self.api()?;
        Ok(api.r().chunk_ready(cx, cz))
    }

    fn request_chunk(&mut self, cx: i32, cz: i32) -> R<()> {
        let mut api = self.api()?;
        api.request_chunk(cx, cz);
        Ok(())
    }

    fn release_chunk(&mut self, cx: i32, cz: i32) -> R<()> {
        let mut api = self.api()?;
        api.release_chunk(cx, cz);
        Ok(())
    }

    fn rng_u64(&mut self) -> R<u64> {
        let _pc = beichen_plugin_host::stats::clock();
        let out = {
            let mut api = self.api()?;
            api.rng_u64()
        };
        beichen_plugin_host::stats::import(&self.plugin, "rng_u64", _pc);
        Ok(out)
    }

    /// `Server.pending_death_events` take-and-clear — the drain the
    /// compiled mode runs at the top of its `on_tick`
    /// (`modes/meetups/mode_impl.rs`), ported for guests. Every entry is a
    /// parked death whose vanilla scatter already ran, so each record carries an
    /// empty `drops` list (`parked_death_record`).
    fn take_pending_deaths(&mut self) -> R<Vec<wit::events::PlayerDeathEvent>> {
        let api = self.api()?;
        let pending = std::mem::take(&mut api.server.players_mut().pending_death_events);
        Ok(pending
            .iter()
            .map(|info| parked_death_record(api.server, info))
            .collect())
    }
}
