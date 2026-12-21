//! `beichen-plugin-bindings` — shared MIT WIT guest bindings for `beichenmc:plugin`.
//!
//! Generating the WIT component bindings in one shared crate keeps every WIT
//! record and trait identical across guest plugins and shared guest libraries
//! (a second `wit_bindgen::generate!` invocation would mint distinct Rust types).
//!
//! A guest implements [`Guest`] for its own type and invokes:
//! `beichen_plugin_bindings::bindings::export!(MyPlugin with_types_in beichen_plugin_bindings::bindings);`

pub mod bindings {
    wit_bindgen::generate!({
        world: "plugin",
        path: "../plugin-host/wit",
        pub_export_macro: true,
    });

    pub mod gui_context {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-gui-context",
        });

        pub use beichenmc::gui_context::gui_context::{current_instance, event_instance};
    }

    pub mod arena {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-arena",
        });

        pub use beichenmc::arena::arena::{
            RestoreStats, add_replay_participant, bake_schematic, drop_snapshot, finish_run_replay,
            is_creative_menu_item, poll_bake_schematic, record_run_replay_event,
            reset_warden_warning, restore_snapshot, set_chest_loot_table, set_end_gateway_exit,
            set_glowing, set_mob_persistent, set_villager_data, snapshot_region, spawn_item_frame,
            start_bake_schematic, start_match_replay, start_run_replay, start_world_replay,
        };
    }

    pub mod team_nametag {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-team-nametag",
        });

        pub use beichenmc::team_nametag::team_nametag::{NametagVisibility, set_nametag_visibility};
    }

    pub mod skin_mask {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-skin-mask",
        });

        pub use beichenmc::skin_mask::skin_mask::set_skin_hidden;
    }

    pub mod skin_mask_bypass {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-skin-mask-bypass",
        });

        pub use beichenmc::skin_mask_bypass::skin_mask_bypass::set_skin_mask_bypass;
    }

    pub mod udp {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-udp",
        });

        pub use beichenmc::udp::udp::{Datagram, bind, close, recv_batch, send_batch};
    }

    pub mod world_nbt {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-world-nbt",
        });

        pub use beichenmc::world_nbt::world_nbt::{
            BlockPos, EntityNbtInfo, ack_block_changes, delete_entity_by_uuid, get_block_entities,
            get_entity_nbt, get_section_block_entities, list_markers, merge_entity_nbt, set_biomes,
            set_block_entities, set_entity_passengers, set_movement_bypass, spawn_entity_nbt,
            tick_blocks,
        };
    }

    /// Optional host import (`beichenmc:biome-blocks@0.1.0`) for capability-gated
    /// per-block (1x1x1) biome painting in MC 26.4+.
    pub mod biome_blocks {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-biome-blocks",
        });

        pub use beichenmc::biome_blocks::biome_blocks::{BlockPos, set_biome_blocks};
    }

    /// Optional host import (`beichenmc:fluid-regions@0.1.0`) for capability-gated
    /// temporary regional fluid physics overrides.
    pub mod fluid_regions {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-fluid-regions",
        });

        pub use beichenmc::fluid_regions::fluid_regions::{Point, Rules, put, remove};
    }

    /// Optional guest export (`beichenmc:tick-batch@0.1.0`) for batched high-frequency
    /// `PlayerMove` + `ClientTickEnd` crossings (one WASM call per tick per opting-in
    /// guest). Guests opt in by implementing [`tick_batch::TickBatchGuest`] and invoking
    /// `bindings::tick_batch::export_tick_batch!(MyPlugin with_types_in bindings::tick_batch)`.
    pub mod tick_batch {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-tick-batch",
            pub_export_macro: true,
            export_macro_name: "export_tick_batch",
        });

        pub use exports::beichenmc::tick_batch::tick_batch::{
            Guest as TickBatchGuest, MoveBatchItem, MoveBatchVerdict, Vec3,
        };
    }

    /// Optional player damage receipts, after mitigation and before death handling.
    pub mod damage {
        wit_bindgen::generate!({
            world: "damage-extension",
            path: "../plugin-host/wit-damage",
            pub_export_macro: true,
            export_macro_name: "export_damage",
        });
        pub use exports::beichenmc::damage::damage::{Guest as DamageGuest, Receipt};
    }

    /// Optional guest export (`beichenmc:block-physics@0.1.0`) for synchronous
    /// world-physics protection hooks (`on-block-piston`, `on-block-from-to`,
    /// `on-block-spread`).
    pub mod block_physics {
        wit_bindgen::generate!({
            world: "block-physics-extension",
            path: "../plugin-host/wit-block-physics",
            pub_export_macro: true,
            export_macro_name: "export_block_physics",
        });

        pub use exports::beichenmc::block_physics::block_physics::{
            BlockPos, Guest as BlockPhysicsGuest,
        };
    }

    pub mod db_write {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-db-write",
        });
        pub use beichenmc::db_write::db_write::execute;
    }

    /// Optional host import (`beichenmc:item-meta@0.1.0`) for reading item
    /// display metadata on the host without loading `mc-data` in guest WASM.
    pub mod item_meta {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-item-meta",
        });

        pub use beichenmc::item_meta::item_meta::get_item_name;
    }

    /// Optional host import (`beichenmc:runtime-tuning@0.1.0`) for runtime
    /// view-distance / mob-cap tuning, container RAM limits, and pregen coverage.
    pub mod runtime_tuning {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-runtime-tuning",
        });

        pub use beichenmc::runtime_tuning::runtime_tuning::{
            PregenCoverage, get_pregen_coverage, max_mob_cap, max_view_distance, memory_limit_mb,
            mob_cap, set_mob_cap, set_view_distance, view_distance,
        };
    }

    /// Optional host import (`beichenmc:fast-batch@0.1.0`) for batched,
    /// lightweight player state, permission checks, inventory summaries, and
    /// per-handler listening toggles.
    pub mod fast_batch {
        wit_bindgen::generate!({
            world: "extension",
            path: "../plugin-host/wit-fast-batch",
        });

        pub use beichenmc::fast_batch::fast_host::{
            ItemSummary, LightPlayerState, get_item_summaries, has_permissions_batch,
            has_permissions_mask, online_player_states, set_handler_listening,
        };
    }

    /// Optional guest export (`beichenmc:hot-restart@0.1.0`) for preserving
    /// live in-memory plugin state across zero-drop server hot restarts
    /// (`on-hot-save` / `on-hot-restore`). Guests opt in by implementing
    /// [`hot_restart::HotRestartGuest`] and invoking
    /// `bindings::hot_restart::export_hot_restart!(MyPlugin with_types_in bindings::hot_restart)`.
    pub mod hot_restart {
        wit_bindgen::generate!({
            world: "hot-restart-extension",
            path: "../plugin-host/wit-hot-restart",
            pub_export_macro: true,
            export_macro_name: "export_hot_restart",
        });

        pub use exports::beichenmc::hot_restart::hot_restart::Guest as HotRestartGuest;
    }
}

pub use bindings::block_physics::BlockPhysicsGuest;
pub use bindings::damage::DamageGuest;
pub use bindings::hot_restart::HotRestartGuest;
pub use bindings::tick_batch::TickBatchGuest;
pub use bindings::Guest;
