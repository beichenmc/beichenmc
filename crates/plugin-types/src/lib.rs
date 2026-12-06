//! `beichen-plugin-types` — the plugin API vocabulary shared by the host
//! server (`beichen-server`) and the WASM guests (`plugins/`).
//!
//! [`host`] carries the types and constants the `GameHost` trait surface
//! uses (plugin host ports implemented by the server
//! and by the guests' host port); [`minimessage`] is the shared
//! MiniMessage → `Text` parser; [`items`] is the PDC-equivalent item-id
//! read/write the host uses to recognise plugin items. Pure types only: no
//! threads, `std::fs` or sockets, so the crate builds for `wasm32-wasip2`.

#![forbid(unsafe_code)]

pub mod host;
pub mod items;
pub mod minimessage;
pub mod legacy;
