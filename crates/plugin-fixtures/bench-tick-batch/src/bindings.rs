//! Generated bindings for `beichenmc:plugin` + optional `beichenmc:tick-batch@0.1.0`.
wit_bindgen::generate!({
    world: "plugin",
    path: "../../plugin-host/wit",
});

pub mod tick_batch {
    wit_bindgen::generate!({
        world: "extension",
        path: "../../plugin-host/wit-tick-batch",
        pub_export_macro: true,
        export_macro_name: "export_tick_batch",
    });

    pub use exports::beichenmc::tick_batch::tick_batch::{
        Guest as TickBatchGuest, MoveBatchItem, MoveBatchVerdict,
    };
}
