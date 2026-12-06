//! Scenario registry. Each module is the port of one `tools/bots/*.js` script
//! and returns the harness-shaped result (`Ok(pass)`).

pub mod climb;
pub mod fall;
pub mod fluids;
pub mod kb_diff;
pub mod movement;
pub mod playtest;
pub mod proj;
pub mod walk;

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub rcon_port: u16,
    pub rcon_pass: String,
    pub out_dir: PathBuf,
}
