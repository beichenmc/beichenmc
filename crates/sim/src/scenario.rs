//! Generic, data-driven external scenario runner (`--scenario-file <path.toml>`).
//!
//! Allows testing arbitrary external plugin stacks, custom manifests, seeded config
//! files, scripted gameplay/collision probes, hot-reloads, reboot persistence, and
//! 50-bot CPU hotspot profiling without hardcoding any game-mode or third-party
//! plugin knowledge inside `beichenmc`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use beichen_plugin_bridge::api::clock as virtual_clock;
use beichen_testkit::{FakeClient, TestServer, stage_empty_world, stage_world_copy};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::{
    play_clientbound_ui as cb, play_clientbound_world as wp, play_serverbound as sb,
};
use mc_protocol::text::Text;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::Deserialize;

use crate::oracles::{
    Violation, chat_since, check_chat_index_sanity, check_player_state_sanity, check_plugin_traps,
    check_sentinel_block, check_vanish_hidden, count_entities_by_kind, inventory_sync_mismatch,
    player_has_effect, player_item_count,
};
use crate::stacks::stage_stack_with_overrides;
use crate::suites::{
    PluginCpuRow, SIM_START_EPOCH_MS, SuiteClock, SuiteConfig, SuiteReport, VirtualClockGuard,
    run_player_cmd_capture,
};

const TRACKED_ENTITY_KINDS: &[&str] = &[
    "minecraft:text_display",
    "minecraft:item_display",
    "minecraft:block_display",
    "minecraft:armor_stand",
    "minecraft:marker",
    "minecraft:interaction",
    "minecraft:villager",
    "minecraft:mannequin",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ScenarioSpec {
    pub name: String,
    pub profile: String,
    #[serde(default)]
    pub profile_dir: Option<PathBuf>,
    #[serde(default)]
    pub empty_world: bool,
    pub bots: usize,
    pub op_bots: Vec<usize>,
    pub setup_platform: bool,
    pub gamerules: BTreeMap<String, String>,
    pub plugins: Vec<String>,
    pub manifests: BTreeMap<String, PathBuf>,
    pub seed_files: BTreeMap<String, String>,
    #[serde(default)]
    pub copy_files: BTreeMap<String, PathBuf>,
    pub steps: Vec<StepSpec>,
    pub reboot: RebootSpec,
    pub scale: ScaleSpec,
}

impl Default for ScenarioSpec {
    fn default() -> Self {
        Self {
            name: "custom-scenario".into(),
            profile: "vanilla".into(),
            profile_dir: None,
            empty_world: false,
            bots: 4,
            op_bots: vec![0],
            setup_platform: true,
            gamerules: BTreeMap::new(),
            plugins: Vec::new(),
            manifests: BTreeMap::new(),
            seed_files: BTreeMap::new(),
            copy_files: BTreeMap::new(),
            steps: Vec::new(),
            reboot: RebootSpec::default(),
            scale: ScaleSpec::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RebootSpec {
    pub enabled: bool,
    pub verify_steps: Vec<StepSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ScaleSpec {
    pub enabled: bool,
    pub bots: usize,
    pub ticks: u32,
    pub p95_budget_ms: f64,
    pub p99_budget_ms: f64,
    pub setup_steps: Vec<StepSpec>,
    pub loop_cmds: Vec<String>,
}

impl Default for ScaleSpec {
    fn default() -> Self {
        Self {
            enabled: false,
            bots: 50,
            ticks: 200,
            p95_budget_ms: 25.0,
            p99_budget_ms: 45.0,
            setup_steps: Vec::new(),
            loop_cmds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum StepSpec {
    Console {
        cmd: String,
        #[serde(default)]
        expect_contains: Option<String>,
        #[serde(default)]
        forbid_contains: Option<String>,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    BotCmd {
        bot: usize,
        cmd: String,
        #[serde(default)]
        expect_gui: bool,
        #[serde(default)]
        expect_dialog: bool,
        #[serde(default)]
        click_slot: Option<i16>,
        #[serde(default = "default_true")]
        close_gui: bool,
        #[serde(default)]
        expect_contains: Option<String>,
        #[serde(default)]
        forbid_contains: Option<String>,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
        #[serde(default)]
        label: Option<String>,
    },
    BotChat {
        bot: usize,
        message: String,
        /// When set, checks every online bot received `marker` exactly once
        /// (catches dual-formatter double broadcasts AND accidental drops).
        #[serde(default)]
        check_delivery_marker: Option<String>,
        /// Optional list of bot indices expected to receive `check_delivery_marker`
        /// (defaults to all connected bots when omitted).
        #[serde(default)]
        expected_receivers: Option<Vec<usize>>,
        /// Optional list of bot indices that MUST NOT receive `check_delivery_marker`
        /// (catches private-channel / vanished-chat leaks).
        #[serde(default)]
        forbid_receivers: Option<Vec<usize>>,
        /// Optional substring that MUST NOT appear in any received line containing
        /// `check_delivery_marker` (catches raw unparsed color codes leaking across formatters).
        #[serde(default)]
        forbid_substr: Option<String>,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    Tp {
        bot: usize,
        x: f64,
        y: f64,
        z: f64,
    },
    Give {
        bot: usize,
        item: String,
        #[serde(default = "default_one")]
        count: i32,
    },
    Dig {
        bot: usize,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        z: Option<i32>,
        /// When set (with x/y/z omitted), places this block 2 blocks ahead of the bot before digging.
        #[serde(default)]
        place_block: Option<String>,
        /// Optional item to hold before digging (e.g. `"diamond_pickaxe"`).
        #[serde(default)]
        hold_item: Option<String>,
        #[serde(default = "default_dig_ticks")]
        ticks: u32,
    },
    Attack {
        attacker: usize,
        target: usize,
        #[serde(default = "default_one_u32")]
        hits: u32,
    },
    Kill {
        bot: usize,
        #[serde(default = "default_true")]
        respawn: bool,
    },
    QuitReconnect {
        bot: usize,
        #[serde(default = "default_wait")]
        offline_ticks: u32,
    },
    AnvilRename {
        bot: usize,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        z: Option<i32>,
        name: String,
    },
    PluginMessage {
        bot: usize,
        channel: String,
        bytes: Vec<u8>,
    },
    CheckVanishHidden {
        viewer: usize,
        hidden: usize,
    },
    CheckBlock {
        x: i32,
        y: i32,
        z: i32,
        expected: String,
        #[serde(default = "default_block_label")]
        label: String,
    },
    MoveBot {
        bot: usize,
        x: f64,
        y: f64,
        z: f64,
        #[serde(default)]
        yaw: Option<f32>,
        #[serde(default)]
        pitch: Option<f32>,
        #[serde(default)]
        look_at_bot: Option<usize>,
        #[serde(default = "default_true")]
        on_ground: bool,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    UseItem {
        bot: usize,
        #[serde(default)]
        slot: Option<i16>,
        #[serde(default)]
        look_at_bot: Option<usize>,
        #[serde(default)]
        yaw: Option<f32>,
        #[serde(default)]
        pitch: Option<f32>,
        /// When set, right-clicks this block position (`place_from_here`) instead of air (`use_item`).
        #[serde(default)]
        block_pos: Option<[i32; 3]>,
        #[serde(default = "default_one_u8")]
        face: u8,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    Sneak {
        bot: usize,
        sneaking: bool,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    ToggleFlight {
        bot: usize,
        #[serde(default = "default_true")]
        flying: bool,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    ClickDialog {
        bot: usize,
        action_id: String,
        #[serde(default)]
        payload_str: BTreeMap<String, String>,
        #[serde(default)]
        payload_bool: BTreeMap<String, bool>,
        #[serde(default)]
        payload_float: BTreeMap<String, f32>,
        /// When true, asserts the server sent a NEW `ShowDialog` packet in response.
        #[serde(default)]
        expect_dialog: bool,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
        #[serde(default)]
        label: Option<String>,
    },
    CheckPlayer {
        bot: usize,
        #[serde(default)]
        hp_min: Option<f32>,
        #[serde(default)]
        hp_max: Option<f32>,
        #[serde(default)]
        max_hp_eq: Option<f64>,
        #[serde(default)]
        max_hp_min: Option<f64>,
        #[serde(default)]
        max_hp_max: Option<f64>,
        #[serde(default)]
        scale_min: Option<f64>,
        #[serde(default)]
        scale_max: Option<f64>,
        #[serde(default)]
        has_effect: Option<String>,
        #[serde(default)]
        forbid_effect: Option<String>,
        #[serde(default)]
        world_eq: Option<String>,
        #[serde(default)]
        world_ne: Option<String>,
        #[serde(default)]
        has_item: Option<String>,
        #[serde(default)]
        forbid_item: Option<String>,
        #[serde(default)]
        skin_hidden: Option<bool>,
        #[serde(default)]
        skin_mask_bypass: Option<bool>,
        #[serde(default)]
        gamemode: Option<i32>,
        #[serde(default)]
        y_min: Option<f64>,
        #[serde(default)]
        y_max: Option<f64>,
        #[serde(default)]
        alive: Option<bool>,
        #[serde(default = "default_player_label")]
        label: String,
    },
    CheckDamage {
        attacker: usize,
        target: usize,
        #[serde(default = "default_one_u32")]
        hits: u32,
        /// `"zero"` (must deal no damage), `"positive"` (must deal > 0 damage), or `"any"`.
        #[serde(default = "default_any_str")]
        expect: String,
        #[serde(default = "default_damage_label")]
        label: String,
    },
    CheckSkinWire {
        viewer: usize,
        target: usize,
        expect_masked: bool,
        #[serde(default = "default_skin_label")]
        label: String,
    },
    CheckChatHover {
        sender: usize,
        message: String,
        marker: String,
        #[serde(default)]
        expect_hover_bots: Vec<usize>,
        #[serde(default)]
        forbid_hover_bots: Vec<usize>,
        /// Bots whose received line containing `marker` must NOT contain `forbid_text`.
        #[serde(default)]
        forbid_text_bots: Vec<usize>,
        #[serde(default)]
        forbid_text: Option<String>,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
        #[serde(default = "default_chat_hover_label")]
        label: String,
    },
    CheckDrop {
        item: String,
        x: i32,
        y: i32,
        z: i32,
        #[serde(default = "default_drop_radius")]
        radius: f64,
        #[serde(default = "default_true")]
        expect_present: bool,
        #[serde(default)]
        forbid_item: Option<String>,
        #[serde(default = "default_drop_label")]
        label: String,
    },
    CheckInventorySync {
        #[serde(default)]
        bots: Vec<usize>,
        #[serde(default = "default_inv_label")]
        label: String,
    },
    SwapOffhand {
        bot: usize,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    DropItem {
        bot: usize,
        #[serde(default)]
        all: bool,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    InteractEntity {
        bot: usize,
        target_bot: usize,
        #[serde(default)]
        sneak: bool,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    GiveSafe {
        bot: usize,
        item: String,
        #[serde(default = "default_one")]
        count: i32,
        #[serde(default = "default_wait")]
        wait_ticks: u32,
    },
    Chaos {
        #[serde(default = "default_chaos_ticks")]
        ticks: u32,
        #[serde(default)]
        seed_salt: u64,
        #[serde(default = "default_chaos_check_every")]
        check_every: u32,
        #[serde(default = "default_chaos_radius")]
        arena_radius: f64,
        #[serde(default = "default_chaos_y")]
        arena_y: f64,
        #[serde(default)]
        cmds: Vec<String>,
        #[serde(default)]
        banned_items: Vec<String>,
        #[serde(default)]
        forbid_spec_effects: Vec<String>,
        #[serde(default)]
        allow_kill: bool,
        #[serde(default = "default_true")]
        allow_quit_reconnect: bool,
        #[serde(default = "default_true")]
        allow_dig: bool,
        #[serde(default)]
        allow_mobs: bool,
        #[serde(default = "default_true")]
        allow_clock_advance: bool,
        #[serde(default = "default_chaos_label")]
        label: String,
    },
    CheckEntityCount {
        kind: String,
        #[serde(default)]
        min_count: Option<usize>,
        #[serde(default)]
        max_count: Option<usize>,
        #[serde(default = "default_entity_label")]
        label: String,
    },
    PluginReload {
        plugin: String,
    },
    AdvanceClockMs {
        ms: i64,
    },
    Tick {
        ticks: u32,
    },
}

fn default_one_u8() -> u8 {
    1
}
fn default_player_label() -> String {
    "player".into()
}
fn default_entity_label() -> String {
    "entity".into()
}
fn default_any_str() -> String {
    "any".into()
}
fn default_damage_label() -> String {
    "damage".into()
}
fn default_skin_label() -> String {
    "skin".into()
}
fn default_chat_hover_label() -> String {
    "chat_hover".into()
}
fn default_drop_label() -> String {
    "drop".into()
}
fn default_drop_radius() -> f64 {
    6.0
}
fn default_inv_label() -> String {
    "inv_sync".into()
}
fn default_chaos_ticks() -> u32 {
    400
}
fn default_chaos_check_every() -> u32 {
    25
}
fn default_chaos_radius() -> f64 {
    8.0
}
fn default_chaos_y() -> f64 {
    201.0
}
fn default_chaos_label() -> String {
    "chaos".into()
}

fn text_has_hover(t: &Text) -> bool {
    if t.style.hover_event.is_some() {
        return true;
    }
    t.extra.iter().any(text_has_hover)
}

fn canonical_id(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

fn default_wait() -> u32 {
    3
}
fn default_true() -> bool {
    true
}
fn default_one() -> i32 {
    1
}
fn default_one_u32() -> u32 {
    1
}
fn default_dig_ticks() -> u32 {
    25
}
fn default_block_label() -> String {
    "block".into()
}

pub fn load_scenario(path: &Path) -> Result<ScenarioSpec> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("read scenario file {}", path.display()))?;
    let mut spec: ScenarioSpec =
        toml::from_str(&raw).with_context(|| format!("parse scenario TOML {}", path.display()))?;
    // Resolve relative paths relative to the scenario file's parent directory.
    if let Some(base) = path.parent() {
        if let Some(pd) = spec.profile_dir.as_mut()
            && pd.is_relative()
        {
            *pd = base.join(&*pd);
        }
        for p in spec.manifests.values_mut() {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        }
        for p in spec.copy_files.values_mut() {
            if p.is_relative() {
                *p = base.join(&*p);
            }
        }
    }
    Ok(spec)
}

struct ScenarioBot {
    name: String,
    is_op: bool,
    client: FakeClient,
}

fn seed_plugin_files(
    plugins_dir: &Path,
    seed_files: &BTreeMap<String, String>,
    copy_files: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    for (rel, content) in seed_files {
        let target = plugins_dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, content)
            .with_context(|| format!("write seeded file {}", target.display()))?;
    }
    for (rel, src) in copy_files {
        let target = plugins_dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, &target)
            .with_context(|| format!("copy {} -> {}", src.display(), target.display()))?;
    }
    Ok(())
}

fn connect_bots(
    srv: &mut TestServer,
    sc: &mut SuiteClock,
    count: usize,
    op_bots: &[usize],
    tp_to_platform: bool,
) -> Vec<ScenarioBot> {
    let mut bots = Vec::with_capacity(count);
    for i in 0..count {
        let name = if i == 0 {
            "sim_host".to_string()
        } else {
            format!("sim_p{i:02}")
        };
        let is_op = op_bots.contains(&i);
        let mut c = FakeClient::connect(srv, &name);
        if tp_to_platform {
            let x = 2.5 + (i as f64) * 2.5;
            srv.tp(&name, x, 65.0, 2.5);
        }
        sc.step(srv, 2);
        c.pump(srv);
        if let Some(eid) = srv.server.find_player(&name)
            && let Some(p) = srv.server.players.players.get(&eid)
        {
            c.pos = p.pos;
        }
        if is_op {
            srv.cmd(&format!("op {name}"));
            sc.step(srv, 2);
            c.pump(srv);
        }
        bots.push(ScenarioBot {
            name,
            is_op,
            client: c,
        });
    }
    sc.step(srv, 3);
    for b in &mut bots {
        b.client.pump(srv);
    }
    bots
}

fn ensure_alive_and_loaded(srv: &mut TestServer, sc: &mut SuiteClock, bot: &mut ScenarioBot) {
    bot.client.pump(srv);
    if srv.server.find_player(&bot.name).is_some() && srv.health(&bot.name) <= 0.0 {
        bot.client.respawn(srv);
        sc.step(srv, 4);
        bot.client.pump(srv);
    }
}

fn execute_steps(
    srv: &mut TestServer,
    sc: &mut SuiteClock,
    bots: &mut [ScenarioBot],
    steps: &[StepSpec],
    loaded_plugins: &[String],
    base_seed: u64,
    checks_passed: &mut Vec<String>,
    violations: &mut Vec<Violation>,
    notes: &mut Vec<String>,
) {
    for (idx, step) in steps.iter().enumerate() {
        match step {
            StepSpec::Console {
                cmd,
                expect_contains,
                forbid_contains,
                wait_ticks,
            } => {
                let out = srv.cmd(cmd);
                sc.step(srv, *wait_ticks);
                for b in bots.iter_mut() {
                    b.client.pump(srv);
                }
                if let Some(needle) = expect_contains {
                    if out.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()) {
                        checks_passed.push(format!("step{idx}:console_expect({cmd})"));
                    } else {
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_console_expect".into(),
                            detail: format!("console `{cmd}` expected '{needle}', got: {out}"),
                        });
                    }
                }
                if let Some(bad) = forbid_contains
                    && out.to_ascii_lowercase().contains(&bad.to_ascii_lowercase())
                {
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_console_forbid".into(),
                        detail: format!("console `{cmd}` matched forbidden '{bad}': {out}"),
                    });
                }
            }
            StepSpec::BotCmd {
                bot,
                cmd,
                expect_gui,
                expect_dialog,
                click_slot,
                close_gui,
                expect_contains,
                forbid_contains,
                wait_ticks,
                label,
            } => {
                let Some(b) = bots.get_mut(*bot) else {
                    continue;
                };
                ensure_alive_and_loaded(srv, sc, b);
                let reply = run_player_cmd_capture(srv, sc, &mut b.client, cmd, *wait_ticks);
                let tag = label.as_deref().unwrap_or(cmd);
                if *expect_gui {
                    if b.client.has_open_menu() {
                        checks_passed.push(format!("gui_open:{tag}"));
                    } else {
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_gui_open".into(),
                            detail: format!(
                                "`/{cmd}` by {} did not open a GUI (reply: {})",
                                b.name,
                                reply.replace('\n', " | ")
                            ),
                        });
                    }
                }
                if *expect_dialog {
                    if b.client.last_dialog().is_some() {
                        checks_passed.push(format!("dialog_open:{tag}"));
                    } else {
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_dialog_open".into(),
                            detail: format!(
                                "`/{cmd}` by {} did not open a Dialog (reply: {})",
                                b.name,
                                reply.replace('\n', " | ")
                            ),
                        });
                    }
                }
                if let Some(slot) = click_slot
                    && b.client.has_open_menu()
                {
                    b.client.click_open(srv, *slot);
                    sc.step(srv, 2);
                    b.client.pump(srv);
                }
                if *close_gui && b.client.has_open_menu() {
                    b.client.close_menu(srv);
                    sc.step(srv, 2);
                    b.client.pump(srv);
                }
                if let Some(needle) = expect_contains {
                    if reply.to_ascii_lowercase().contains(&needle.to_ascii_lowercase()) {
                        checks_passed.push(format!("cmd_ok:{tag}"));
                    } else {
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_cmd_expect".into(),
                            detail: format!(
                                "`/{cmd}` by {} expected '{needle}', got: {}",
                                b.name,
                                reply.replace('\n', " | ")
                            ),
                        });
                    }
                }
                if let Some(bad) = forbid_contains
                    && reply.to_ascii_lowercase().contains(&bad.to_ascii_lowercase())
                {
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_cmd_forbid".into(),
                        detail: format!(
                            "`/{cmd}` by {} matched forbidden '{bad}': {}",
                            b.name,
                            reply.replace('\n', " | ")
                        ),
                    });
                }
                // Log command outputs with errors/refusals as diagnostic notes
                if reply.to_ascii_lowercase().contains("incorrect argument")
                    || reply.to_ascii_lowercase().contains("unknown")
                {
                    notes.push(format!(
                        "cmd `{cmd}` by {}: {}",
                        b.name,
                        reply.replace('\n', " | ")
                    ));
                }
            }
            StepSpec::BotChat {
                bot,
                message,
                check_delivery_marker,
                expected_receivers,
                forbid_receivers,
                forbid_substr,
                wait_ticks,
            } => {
                let before_lens: Vec<usize> = bots.iter().map(|b| b.client.chat.len()).collect();
                if let Some(b) = bots.get_mut(*bot) {
                    b.client.chat_send(srv, message);
                }
                sc.step(srv, *wait_ticks);
                for b in bots.iter_mut() {
                    b.client.pump(srv);
                }
                if let Some(marker) = check_delivery_marker {
                    let receivers: Vec<usize> = expected_receivers
                        .clone()
                        .unwrap_or_else(|| {
                            if forbid_receivers.is_some() {
                                Vec::new()
                            } else {
                                (0..bots.len()).collect()
                            }
                        });
                    let mut all_exact = true;
                    for r_idx in receivers {
                        if let Some(rb) = bots.get(r_idx) {
                            let new_lines = chat_since(&rb.client, before_lens[r_idx]);
                            let matching: Vec<&str> = new_lines
                                .lines()
                                .filter(|l| l.contains(marker.as_str()))
                                .collect();
                            let hits = matching.len();
                            if hits == 0 {
                                all_exact = false;
                                violations.push(Violation {
                                    tick: sc.tick,
                                    oracle: "chat_dropped".into(),
                                    detail: format!(
                                        "chat marker '{marker}' was dropped for recipient '{}' (chat pipeline mutual cancellation?)",
                                        rb.name
                                    ),
                                });
                            } else if hits > 1 {
                                all_exact = false;
                                violations.push(Violation {
                                    tick: sc.tick,
                                    oracle: "chat_double_delivery".into(),
                                    detail: format!(
                                        "chat marker '{marker}' delivered {hits}x to '{}' (dual chat formatter collision!): {}",
                                        rb.name,
                                        new_lines.replace('\n', " | ")
                                    ),
                                });
                            }
                            if let Some(bad) = forbid_substr {
                                for line in matching {
                                    if line.contains(bad.as_str()) {
                                        all_exact = false;
                                        violations.push(Violation {
                                            tick: sc.tick,
                                            oracle: "chat_format_leak".into(),
                                            detail: format!(
                                                "chat marker '{marker}' to '{}' leaked forbidden substring '{bad}': {line}",
                                                rb.name
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if let Some(forbidden) = forbid_receivers {
                        for &f_idx in forbidden {
                            if let Some(fb) = bots.get(f_idx) {
                                let new_lines = chat_since(&fb.client, before_lens[f_idx]);
                                let hits = new_lines
                                    .lines()
                                    .filter(|l| l.contains(marker.as_str()))
                                    .count();
                                if hits > 0 {
                                    all_exact = false;
                                    violations.push(Violation {
                                        tick: sc.tick,
                                        oracle: "chat_privacy_leak".into(),
                                        detail: format!(
                                            "chat marker '{marker}' leaked {hits}x to forbidden recipient '{}': {}",
                                            fb.name,
                                            new_lines.replace('\n', " | ")
                                        ),
                                    });
                                }
                            }
                        }
                    }
                    if all_exact {
                        checks_passed.push(format!("chat_delivery_exact:{marker}"));
                    }
                }
            }
            StepSpec::Tp { bot, x, y, z } => {
                if let Some(b) = bots.get_mut(*bot) {
                    srv.tp(&b.name, *x, *y, *z);
                    sc.step(srv, 2);
                    b.client.pump(srv);
                }
            }
            StepSpec::Give { bot, item, count } => {
                if let Some(b) = bots.get_mut(*bot) {
                    srv.give(&b.name, item, *count);
                    sc.step(srv, 1);
                    b.client.pump(srv);
                }
            }
            StepSpec::Dig {
                bot,
                x,
                y,
                z,
                place_block,
                hold_item,
                ticks,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    ensure_alive_and_loaded(srv, sc, b);
                    if srv.server.find_player(&b.name).is_none() || !srv.player(&b.name).has_client_loaded() {
                        continue;
                    }
                    if let Some(item) = hold_item {
                        let _ = b.client.hold(srv, item);
                        sc.step(srv, 1);
                        b.client.pump(srv);
                    }
                    let ppos = srv.player(&b.name).pos;
                    let target = match (*x, *y, *z) {
                        (Some(bx), Some(by), Some(bz)) => BlockPos::new(bx, by, bz),
                        _ => BlockPos::new(
                            ppos.x.floor() as i32 + 2,
                            ppos.y.floor() as i32,
                            ppos.z.floor() as i32,
                        ),
                    };
                    if let Some(blk) = place_block {
                        srv.cmd(&format!(
                            "setblock {} {} {} minecraft:stone",
                            target.x,
                            target.y - 1,
                            target.z
                        ));
                        srv.cmd(&format!(
                            "setblock {} {} {} {blk}",
                            target.x, target.y, target.z
                        ));
                        sc.step(srv, 2);
                    }
                    // Ensure bot is actually standing close enough (some game modes teleport players).
                    let live = srv.player(&b.name).pos;
                    let dx = live.x - (target.x as f64 + 0.5);
                    let dy = live.y - (target.y as f64 + 0.5);
                    let dz = live.z - (target.z as f64 + 0.5);
                    if dx * dx + dy * dy + dz * dz <= 16.0 {
                        b.client.pos = live;
                        b.client.dig_ticks(srv, target, 1, *ticks);
                        b.client.pump(srv);
                        sc.step(srv, 2);
                        let after = srv.block_name(target);
                        notes.push(format!(
                            "dig by {} at ({},{},{}): after='{after}'",
                            b.name, target.x, target.y, target.z
                        ));
                    } else {
                        notes.push(format!(
                            "dig skipped: {} at ({:.1},{:.1},{:.1}) out of reach of ({},{},{})",
                            b.name, live.x, live.y, live.z, target.x, target.y, target.z
                        ));
                    }
                }
            }
            StepSpec::Attack {
                attacker,
                target,
                hits,
            } => {
                if *attacker < bots.len() && *target < bots.len() && *attacker != *target {
                    let target_name = bots[*target].name.clone();
                    if let Some(target_eid) = srv.server.find_player(&target_name) {
                        for _ in 0..(*hits) {
                            bots[*attacker].client.attack(srv, target_eid);
                            sc.step(srv, 6);
                            bots[*attacker].client.pump(srv);
                            bots[*target].client.pump(srv);
                        }
                    }
                }
            }
            StepSpec::Kill { bot, respawn } => {
                if let Some(b) = bots.get_mut(*bot) {
                    let name = b.name.clone();
                    srv.cmd(&format!("kill {name}"));
                    sc.step(srv, 5);
                    b.client.pump(srv);
                    if *respawn && srv.server.find_player(&name).is_some() && srv.health(&name) <= 0.0 {
                        b.client.respawn(srv);
                        sc.step(srv, 5);
                        b.client.pump(srv);
                    }
                }
            }
            StepSpec::QuitReconnect { bot, offline_ticks } => {
                if let Some(b) = bots.get_mut(*bot) {
                    let name = b.name.clone();
                    let was_op = b.is_op;
                    b.client.quit(srv);
                    sc.step(srv, (*offline_ticks).max(2));
                    let mut fresh = FakeClient::connect(srv, &name);
                    sc.step(srv, 3);
                    fresh.pump(srv);
                    if was_op {
                        srv.cmd(&format!("op {name}"));
                        sc.step(srv, 2);
                    }
                    if srv.server.find_player(&name).is_some() && srv.health(&name) <= 0.0 {
                        fresh.respawn(srv);
                        sc.step(srv, 4);
                        fresh.pump(srv);
                    }
                    b.client = fresh;
                }
            }
            StepSpec::AnvilRename {
                bot,
                x,
                y,
                z,
                name,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    ensure_alive_and_loaded(srv, sc, b);
                    if srv.server.find_player(&b.name).is_none() {
                        continue;
                    }
                    let live0 = srv.player(&b.name).pos;
                    let pos = match (*x, *y, *z) {
                        (Some(ax), Some(ay), Some(az)) => BlockPos::new(ax, ay, az),
                        _ => BlockPos::new(
                            live0.x.floor() as i32 + 2,
                            live0.y.floor() as i32,
                            live0.z.floor() as i32,
                        ),
                    };
                    srv.cmd(&format!(
                        "setblock {} {} {} minecraft:stone",
                        pos.x,
                        pos.y - 1,
                        pos.z
                    ));
                    srv.cmd(&format!(
                        "setblock {} {} {} minecraft:anvil",
                        pos.x, pos.y, pos.z
                    ));
                    srv.give(&b.name, "iron_sword", 1);
                    srv.cmd(&format!("xp add {} 30 levels", b.name));
                    srv.tp(&b.name, pos.x as f64 - 1.5, pos.y as f64, pos.z as f64 + 0.5);
                    sc.step(srv, 3);
                    b.client.pump(srv);
                    let live = srv.player(&b.name).pos;
                    let dx = live.x - (pos.x as f64 + 0.5);
                    let dy = live.y - (pos.y as f64 + 0.5);
                    let dz = live.z - (pos.z as f64 + 0.5);
                    if dx * dx + dy * dy + dz * dz <= 16.0 {
                        b.client.pos = live;
                        b.client.set_held(srv, 8);
                        b.client.place(srv, pos, 1);
                        sc.step(srv, 3);
                        b.client.pump(srv);
                        if b.client.has_open_menu() {
                            if let Some(flat_sword) = b.client.inv_slot("iron_sword") {
                                let container_slot = if flat_sword >= 36 {
                                    (flat_sword - 36 + 30) as i16
                                } else if flat_sword >= 9 {
                                    (flat_sword - 9 + 3) as i16
                                } else {
                                    30
                                };
                                b.client.shift_click_open(srv, container_slot);
                                sc.step(srv, 2);
                            }
                            b.client.rename(srv, name);
                            sc.step(srv, 3);
                            b.client.close_menu(srv);
                            checks_passed.push("scenario:anvil_rename".into());
                        } else {
                            notes.push(format!("anvil_rename: anvil menu did not open for {}", b.name));
                        }
                    } else {
                        notes.push(format!(
                            "anvil_rename skipped: {} at ({:.1},{:.1},{:.1}) out of reach of ({},{},{})",
                            b.name, live.x, live.y, live.z, pos.x, pos.y, pos.z
                        ));
                    }
                }
            }
            StepSpec::PluginMessage {
                bot,
                channel,
                bytes,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    b.client.send_plugin_message(srv, channel, bytes);
                    sc.step(srv, 3);
                    b.client.pump(srv);
                }
            }
            StepSpec::CheckVanishHidden { viewer, hidden } => {
                if *viewer < bots.len() && *hidden < bots.len() {
                    let hidden_name = bots[*hidden].name.clone();
                    bots[*viewer].client.pump(srv);
                    let pre = violations.len();
                    check_vanish_hidden(&bots[*viewer].client, &hidden_name, sc.tick, violations);
                    if violations.len() == pre {
                        checks_passed.push(format!("vanish_hidden:{hidden_name}"));
                    }
                }
            }
            StepSpec::CheckBlock {
                x,
                y,
                z,
                expected,
                label,
            } => {
                let pre = violations.len();
                check_sentinel_block(
                    srv,
                    BlockPos::new(*x, *y, *z),
                    expected,
                    label,
                    sc.tick,
                    violations,
                );
                if violations.len() == pre {
                    checks_passed.push(format!("block_ok:{label}"));
                }
            }
            StepSpec::MoveBot {
                bot,
                x,
                y,
                z,
                yaw,
                pitch,
                look_at_bot,
                on_ground,
                wait_ticks,
            } => {
                let look_target = look_at_bot.and_then(|tidx| {
                    bots.get(tidx).and_then(|tb| {
                        srv.server
                            .find_player(&tb.name)
                            .and_then(|eid| srv.server.players.players.get(&eid))
                            .map(|p| Vec3::new(p.pos.x, p.pos.y + 1.0, p.pos.z))
                    })
                });
                if let Some(b) = bots.get_mut(*bot) {
                    if let Some(eid) = srv.server.find_player(&b.name)
                        && let Some(p) = srv.server.players.players.get(&eid)
                    {
                        b.client.pos = p.pos;
                    }
                    if let Some(target) = look_target {
                        b.client.move_to(srv, *x, *y, *z, *on_ground);
                        b.client.look_at(srv, target);
                    } else if let (Some(yw), Some(pt)) = (*yaw, *pitch) {
                        b.client.move_look_to(srv, *x, *y, *z, yw, pt, *on_ground);
                    } else {
                        b.client.move_to(srv, *x, *y, *z, *on_ground);
                    }
                    sc.step(srv, *wait_ticks);
                    for ob in bots.iter_mut() {
                        ob.client.pump(srv);
                    }
                }
            }
            StepSpec::UseItem {
                bot,
                slot,
                look_at_bot,
                yaw,
                pitch,
                block_pos,
                face,
                wait_ticks,
            } => {
                let look_target = look_at_bot.and_then(|tidx| {
                    bots.get(tidx).and_then(|tb| {
                        srv.server
                            .find_player(&tb.name)
                            .and_then(|eid| srv.server.players.players.get(&eid))
                            .map(|p| Vec3::new(p.pos.x, p.pos.y + 1.0, p.pos.z))
                    })
                });
                if let Some(b) = bots.get_mut(*bot) {
                    if let Some(eid) = srv.server.find_player(&b.name)
                        && let Some(p) = srv.server.players.players.get(&eid)
                    {
                        b.client.pos = p.pos;
                    }
                    if let Some(s) = *slot {
                        b.client.set_held(srv, s);
                    }
                    if let Some(target) = look_target {
                        b.client.look_at(srv, target);
                    } else if let (Some(yw), Some(pt)) = (*yaw, *pitch) {
                        let p = b.client.pos;
                        b.client.move_look_to(srv, p.x, p.y, p.z, yw, pt, true);
                    }
                    if let Some([bx, by, bz]) = *block_pos {
                        b.client.place_from_here(srv, BlockPos::new(bx, by, bz), *face);
                    } else {
                        b.client.use_item(srv, 0);
                    }
                    sc.step(srv, *wait_ticks);
                    for ob in bots.iter_mut() {
                        ob.client.pump(srv);
                    }
                }
            }
            StepSpec::Sneak {
                bot,
                sneaking,
                wait_ticks,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    b.client
                        .input_move(srv, false, false, false, false, false, *sneaking, false);
                    sc.step(srv, *wait_ticks);
                    b.client.pump(srv);
                }
            }
            StepSpec::ToggleFlight {
                bot,
                flying,
                wait_ticks,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    b.client.send(
                        sb::PlayerAbilities::ID,
                        &sb::PlayerAbilities { is_flying: *flying },
                    );
                    sc.step(srv, *wait_ticks);
                    for ob in bots.iter_mut() {
                        ob.client.pump(srv);
                    }
                }
            }
            StepSpec::ClickDialog {
                bot,
                action_id,
                payload_str,
                payload_bool,
                payload_float,
                expect_dialog,
                wait_ticks,
                label,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    let before_dlgs = b.client.all::<cb::ShowDialog>().len();
                    let mut owned: Vec<(String, mc_nbt::Tag)> = Vec::new();
                    for (k, v) in payload_str {
                        owned.push((k.clone(), mc_nbt::Tag::String(v.clone())));
                    }
                    for (k, v) in payload_bool {
                        owned.push((k.clone(), mc_nbt::Tag::Byte(if *v { 1 } else { 0 })));
                    }
                    for (k, v) in payload_float {
                        owned.push((k.clone(), mc_nbt::Tag::Float(*v)));
                    }
                    let refs: Vec<(&str, mc_nbt::Tag)> =
                        owned.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                    b.client.click_dialog(srv, action_id, &refs);
                    sc.step(srv, *wait_ticks);
                    b.client.pump(srv);
                    let tag = label.as_deref().unwrap_or(action_id);
                    if *expect_dialog {
                        let after_dlgs = b.client.all::<cb::ShowDialog>().len();
                        if after_dlgs > before_dlgs {
                            checks_passed.push(format!("dialog_open:{tag}"));
                        } else {
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "scenario_dialog_open".into(),
                                detail: format!(
                                    "dialog click `{action_id}` by {} did not open a new Dialog",
                                    b.name
                                ),
                            });
                        }
                    }
                }
            }
            StepSpec::CheckPlayer {
                bot,
                hp_min,
                hp_max,
                max_hp_eq,
                max_hp_min,
                max_hp_max,
                scale_min,
                scale_max,
                has_effect,
                forbid_effect,
                world_eq,
                world_ne,
                has_item,
                forbid_item,
                skin_hidden,
                skin_mask_bypass,
                gamemode,
                y_min,
                y_max,
                alive,
                label,
            } => {
                if let Some(b) = bots.get(*bot) {
                    let Some(eid) = srv.server.find_player(&b.name) else {
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: player '{}' not online", b.name),
                        });
                        continue;
                    };
                    let (
                        health,
                        max_hp,
                        scale,
                        gm_actual,
                        pos,
                        dead,
                        eff_keys,
                        level_id,
                        actual_skin_hidden,
                        actual_skin_bypass,
                    ) = {
                        let Some(p) = srv.server.players.players.get_mut(&eid) else {
                            continue;
                        };
                        (
                            p.health,
                            p.attributes.value("max_health"),
                            p.attributes.value("scale"),
                            p.gamemode,
                            p.pos,
                            p.dead,
                            p.effects.keys().copied().collect::<Vec<_>>(),
                            p.level,
                            p.skin_hidden,
                            p.skin_mask_bypass,
                        )
                    };
                    let dim_name = srv.server.level(level_id).dimension_name.clone();
                    let mut ok = true;
                    if let Some(min) = *hp_min
                        && health < min
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} hp={health:.2} < min {min:.2}", b.name),
                        });
                    }
                    if let Some(max) = *hp_max
                        && health > max
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} hp={health:.2} > max {max:.2}", b.name),
                        });
                    }
                    if let Some(expected_max) = *max_hp_eq
                        && (max_hp - expected_max).abs() > 0.05
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!(
                                "{label}: {} max_health={max_hp:.2}, expected {expected_max:.2}",
                                b.name
                            ),
                        });
                    }
                    if let Some(mmin) = *max_hp_min
                        && max_hp < mmin - 0.05
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} max_health={max_hp:.2} < min {mmin:.2}", b.name),
                        });
                    }
                    if let Some(mmax) = *max_hp_max
                        && max_hp > mmax + 0.05
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} max_health={max_hp:.2} > max {mmax:.2}", b.name),
                        });
                    }
                    if let Some(smin) = *scale_min
                        && scale < smin - 0.01
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} scale={scale:.3} < min {smin:.3}", b.name),
                        });
                    }
                    if let Some(smax) = *scale_max
                        && scale > smax + 0.01
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} scale={scale:.3} > max {smax:.3}", b.name),
                        });
                    }
                    if let Some(eff_name) = has_effect {
                        let canonical = canonical_id(eff_name);
                        let present = mc_data::registry::protocol_id("minecraft:mob_effect", &canonical)
                            .is_some_and(|id| eff_keys.contains(&(id as u16)));
                        if !present {
                            ok = false;
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "scenario_player_check".into(),
                                detail: format!(
                                    "{label}: {} missing effect '{canonical}' (active ids: {eff_keys:?})",
                                    b.name
                                ),
                            });
                        }
                    }
                    if let Some(eff_name) = forbid_effect {
                        let canonical = canonical_id(eff_name);
                        let present = mc_data::registry::protocol_id("minecraft:mob_effect", &canonical)
                            .is_some_and(|id| eff_keys.contains(&(id as u16)));
                        if present {
                            ok = false;
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "forbidden_effect_leak".into(),
                                detail: format!(
                                    "{label}: {} has forbidden effect '{canonical}' (dim={dim_name}, gm={gm_actual})",
                                    b.name
                                ),
                            });
                        }
                    }
                    if let Some(weq) = world_eq
                        && !dim_name.contains(weq.as_str())
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_world_check".into(),
                            detail: format!("{label}: {} dim='{dim_name}', expected to contain '{weq}'", b.name),
                        });
                    }
                    if let Some(wne) = world_ne
                        && dim_name.contains(wne.as_str())
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_world_check".into(),
                            detail: format!("{label}: {} dim='{dim_name}', expected NOT to contain '{wne}'", b.name),
                        });
                    }
                    if let Some(item) = has_item {
                        let cnt = player_item_count(srv, &b.name, item);
                        if cnt <= 0 {
                            ok = false;
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "scenario_item_check".into(),
                                detail: format!("{label}: {} missing required item '{item}'", b.name),
                            });
                        }
                    }
                    if let Some(item) = forbid_item {
                        let cnt = player_item_count(srv, &b.name, item);
                        if cnt > 0 {
                            ok = false;
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "banned_item_survival".into(),
                                detail: format!("{label}: {} still holds forbidden item '{item}' x{cnt}", b.name),
                            });
                        }
                    }
                    if let Some(want_hidden) = *skin_hidden
                        && actual_skin_hidden != want_hidden
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "skin_mask_state".into(),
                            detail: format!(
                                "{label}: {} skin_hidden={actual_skin_hidden}, expected {want_hidden}",
                                b.name
                            ),
                        });
                    }
                    if let Some(want_bypass) = *skin_mask_bypass
                        && actual_skin_bypass != want_bypass
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "skin_mask_bypass_state".into(),
                            detail: format!(
                                "{label}: {} skin_mask_bypass={actual_skin_bypass}, expected {want_bypass}",
                                b.name
                            ),
                        });
                    }
                    if let Some(gm) = *gamemode
                        && gm_actual != gm
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} gamemode={gm_actual}, expected {gm}", b.name),
                        });
                    }
                    if let Some(ymin) = *y_min
                        && pos.y < ymin
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} y={:.2} < min {ymin:.2}", b.name, pos.y),
                        });
                    }
                    if let Some(ymax) = *y_max
                        && pos.y > ymax
                    {
                        ok = false;
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "scenario_player_check".into(),
                            detail: format!("{label}: {} y={:.2} > max {ymax:.2}", b.name, pos.y),
                        });
                    }
                    if let Some(want_alive) = *alive {
                        let is_alive = !dead && health > 0.0;
                        if is_alive != want_alive {
                            ok = false;
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "scenario_player_check".into(),
                                detail: format!(
                                    "{label}: {} alive={is_alive} (hp={health:.2}, dead={dead}), expected {want_alive}",
                                    b.name
                                ),
                            });
                        }
                    }
                    if ok {
                        checks_passed.push(format!("player_ok:{label}"));
                    }
                }
            }
            StepSpec::CheckDamage {
                attacker,
                target,
                hits,
                expect,
                label,
            } => {
                if *attacker < bots.len() && *target < bots.len() && *attacker != *target {
                    let tname = bots[*target].name.clone();
                    let aname = bots[*attacker].name.clone();
                    let before = srv
                        .server
                        .find_player(&tname)
                        .and_then(|eid| srv.server.players.players.get(&eid))
                        .map(|p| (p.health, p.absorption));
                    if let (Some(target_eid), Some((bh, ba))) =
                        (srv.server.find_player(&tname), before)
                    {
                        for _ in 0..(*hits) {
                            bots[*attacker].client.attack_from_here(srv, target_eid);
                            sc.step(srv, 12);
                            bots[*attacker].client.pump(srv);
                            bots[*target].client.pump(srv);
                        }
                        let after = srv
                            .server
                            .find_player(&tname)
                            .and_then(|eid| srv.server.players.players.get(&eid))
                            .map(|p| (p.health, p.absorption))
                            .unwrap_or((0.0, 0.0));
                        let drop = (bh + ba) - (after.0 + after.1);
                        let ok = match expect.as_str() {
                            "zero" => drop <= 0.01,
                            "positive" => drop > 0.01,
                            _ => true,
                        };
                        if ok {
                            checks_passed.push(format!("damage_ok:{label}(drop={drop:.2})"));
                        } else {
                            violations.push(Violation {
                                tick: sc.tick,
                                oracle: "scenario_damage_invariant".into(),
                                detail: format!(
                                    "{label}: {aname} -> {tname} ({hits} hit(s)) dealt drop={drop:.2} ({bh:.2}+{ba:.2} -> {:.2}+{:.2}), expected '{expect}'",
                                    after.0, after.1
                                ),
                            });
                        }
                    }
                }
            }
            StepSpec::CheckSkinWire {
                viewer,
                target,
                expect_masked,
                label,
            } => {
                if let (Some(vb), Some(tb)) = (bots.get(*viewer), bots.get(*target)) {
                    let target_uuid = srv
                        .server
                        .find_player(&tb.name)
                        .and_then(|eid| srv.server.players.players.get(&eid))
                        .map(|p| p.identity.uuid);
                    if let Some(tid) = target_uuid {
                        let mut last_has_textures: Option<bool> = None;
                        for pkt in vb.client.all::<wp::PlayerInfoUpdate>() {
                            if !pkt.actions.contains(&wp::PlayerInfoAction::AddPlayer) {
                                continue;
                            }
                            for entry in pkt.entries {
                                if entry.profile_id == tid
                                    && let Some(prof) = entry.profile
                                {
                                    last_has_textures = Some(
                                        prof.properties.iter().any(|pr| pr.name == "textures"),
                                    );
                                }
                            }
                        }
                        if let Some(has_tex) = last_has_textures {
                            let is_masked = !has_tex;
                            if is_masked == *expect_masked {
                                checks_passed.push(format!("skin_wire_ok:{label}"));
                            } else {
                                violations.push(Violation {
                                    tick: sc.tick,
                                    oracle: "skin_wire_leak".into(),
                                    detail: format!(
                                        "{label}: viewer '{}' saw '{}' masked={is_masked} (has_textures={has_tex}), expected masked={expect_masked}",
                                        vb.name, tb.name
                                    ),
                                });
                            }
                        } else {
                            notes.push(format!("{label}: no AddPlayer packet seen by '{}' for '{}'", vb.name, tb.name));
                        }
                    }
                }
            }
            StepSpec::CheckChatHover {
                sender,
                message,
                marker,
                expect_hover_bots,
                forbid_hover_bots,
                forbid_text_bots,
                forbid_text,
                wait_ticks,
                label,
            } => {
                if *sender < bots.len() {
                    let before_counts: Vec<usize> = bots
                        .iter()
                        .map(|b| b.client.all::<cb::SystemChat>().len())
                        .collect();
                    let rendered = message.clone();
                    bots[*sender].client.chat_send(srv, &rendered);
                    sc.step(srv, (*wait_ticks).max(2));
                    for b in bots.iter_mut() {
                        b.client.pump(srv);
                    }
                    let mut ok = true;
                    for &idx in expect_hover_bots {
                        if let Some(rb) = bots.get(idx) {
                            let msgs = rb.client.all::<cb::SystemChat>();
                            let matches: Vec<&cb::SystemChat> = msgs
                                .iter()
                                .skip(before_counts[idx])
                                .filter(|m| m.content.to_plain().contains(marker.as_str()))
                                .collect();
                            if matches.is_empty() || !matches.iter().any(|m| text_has_hover(&m.content)) {
                                ok = false;
                                violations.push(Violation {
                                    tick: sc.tick,
                                    oracle: "chat_hover_missing".into(),
                                    detail: format!(
                                        "{label}: '{}' did not receive hover_event on marker '{marker}' (matched={})",
                                        rb.name,
                                        matches.len()
                                    ),
                                });
                            }
                        }
                    }
                    for &idx in forbid_hover_bots {
                        if let Some(rb) = bots.get(idx) {
                            let msgs = rb.client.all::<cb::SystemChat>();
                            let leaked = msgs
                                .iter()
                                .skip(before_counts[idx])
                                .filter(|m| m.content.to_plain().contains(marker.as_str()))
                                .any(|m| text_has_hover(&m.content));
                            if leaked {
                                ok = false;
                                violations.push(Violation {
                                    tick: sc.tick,
                                    oracle: "chat_hover_leak".into(),
                                    detail: format!(
                                        "{label}: '{}' received forbidden hover_event on marker '{marker}'",
                                        rb.name
                                    ),
                                });
                            }
                        }
                    }
                    if let Some(bad) = forbid_text {
                        for &idx in forbid_text_bots {
                            if let Some(rb) = bots.get(idx) {
                                let msgs = rb.client.all::<cb::SystemChat>();
                                for m in msgs.iter().skip(before_counts[idx]) {
                                    let plain = m.content.to_plain();
                                    if plain.contains(marker.as_str()) && plain.contains(bad.as_str()) {
                                        ok = false;
                                        violations.push(Violation {
                                            tick: sc.tick,
                                            oracle: "chat_identity_leak".into(),
                                            detail: format!(
                                                "{label}: '{}' saw forbidden text '{bad}' on marker '{marker}': {plain}",
                                                rb.name
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if ok {
                        checks_passed.push(format!("chat_hover_ok:{label}"));
                    }
                }
            }
            StepSpec::CheckDrop {
                item,
                x,
                y,
                z,
                radius,
                expect_present,
                forbid_item,
                label,
            } => {
                let want = canonical_id(item);
                let forbid = forbid_item.as_deref().map(canonical_id);
                let mut found_want = false;
                let mut found_forbid: Option<String> = None;
                let r2 = radius * radius;
                for lvl in &srv.server.worlds.levels {
                    for e in lvl.entities.iter() {
                        if e.removed {
                            continue;
                        }
                        let dx = e.pos.x - (*x as f64 + 0.5);
                        let dy = e.pos.y - (*y as f64 + 0.5);
                        let dz = e.pos.z - (*z as f64 + 0.5);
                        if dx * dx + dy * dy + dz * dz > r2 {
                            continue;
                        }
                        if let beichen_player::entity::store::EntData::Item { stack, .. } = &e.data {
                            let name = stack.item.name();
                            if name == want {
                                found_want = true;
                            }
                            if let Some(ref fb) = forbid
                                && name == fb.as_str()
                            {
                                found_forbid = Some(format!("{name} x{}", stack.count));
                            }
                        }
                    }
                }
                let mut ok = true;
                if found_want != *expect_present {
                    ok = false;
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_drop_invariant".into(),
                        detail: format!(
                            "{label}: drop '{want}' near ({x},{y},{z}) r={radius} present={found_want}, expected {expect_present}"
                        ),
                    });
                }
                if let Some(bad) = found_forbid {
                    ok = false;
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_drop_forbidden".into(),
                        detail: format!("{label}: forbidden drop {bad} found near ({x},{y},{z})"),
                    });
                }
                if ok {
                    checks_passed.push(format!("drop_ok:{label}"));
                }
            }
            StepSpec::CheckInventorySync { bots: who, label } => {
                let idxs: Vec<usize> = if who.is_empty() {
                    (0..bots.len()).collect()
                } else {
                    who.clone()
                };
                let mut ok = true;
                for idx in idxs {
                    if let Some(b) = bots.get_mut(idx) {
                        b.client.pump(srv);
                        if let Some(first) = inventory_sync_mismatch(&b.client, srv) {
                            sc.step(srv, 2);
                            b.client.pump(srv);
                            if let Some(second) = inventory_sync_mismatch(&b.client, srv) {
                                ok = false;
                                violations.push(Violation {
                                    tick: sc.tick,
                                    oracle: "inventory_mirror_desync".into(),
                                    detail: format!(
                                        "{label}: '{}' persisted inv desync (first='{first}', after_2t='{second}')",
                                        b.name
                                    ),
                                });
                            }
                        }
                    }
                }
                if ok {
                    checks_passed.push(format!("inv_sync_ok:{label}"));
                }
            }
            StepSpec::SwapOffhand { bot, wait_ticks } => {
                if let Some(b) = bots.get_mut(*bot) {
                    b.client.swap_offhand(srv);
                    sc.step(srv, (*wait_ticks).max(1));
                    b.client.pump(srv);
                }
            }
            StepSpec::DropItem {
                bot,
                all,
                wait_ticks,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    b.client.drop_item_action(srv, *all);
                    sc.step(srv, (*wait_ticks).max(1));
                    b.client.pump(srv);
                }
            }
            StepSpec::InteractEntity {
                bot,
                target_bot,
                sneak,
                wait_ticks,
            } => {
                if *bot < bots.len() && *target_bot < bots.len() && *bot != *target_bot {
                    let tname = bots[*target_bot].name.clone();
                    if let Some(teid) = srv.server.find_player(&tname) {
                        if *sneak {
                            bots[*bot].client.interact_entity_sneak_from_here(srv, teid, 0);
                        } else {
                            bots[*bot].client.interact_entity_from_here(srv, teid, 0);
                        }
                        sc.step(srv, (*wait_ticks).max(1));
                        bots[*bot].client.pump(srv);
                    }
                }
            }
            StepSpec::GiveSafe {
                bot,
                item,
                count,
                wait_ticks,
            } => {
                if let Some(b) = bots.get_mut(*bot) {
                    srv.give(&b.name, item, *count);
                    sc.step(srv, (*wait_ticks).max(1));
                    b.client.pump(srv);
                }
            }
            StepSpec::Chaos {
                ticks,
                seed_salt,
                check_every,
                arena_radius,
                arena_y,
                cmds,
                banned_items,
                forbid_spec_effects,
                allow_kill,
                allow_quit_reconnect,
                allow_dig,
                allow_mobs,
                allow_clock_advance,
                label,
            } => {
                let mut rng = StdRng::seed_from_u64(base_seed ^ *seed_salt ^ 0xC4A0_5B07_1234_5678);
                let mut ring: std::collections::VecDeque<String> =
                    std::collections::VecDeque::with_capacity(24);
                let mut push_act = |tick: u32, msg: String| {
                    if ring.len() == 24 {
                        ring.pop_front();
                    }
                    ring.push_back(format!("[t={tick}] {msg}"));
                };
                let interval = (*check_every).max(5);
                let viol_before = violations.len();
                let mut actions = 0usize;
                let mut inv_mismatches = 0usize;
                let mut last_spec_hp: BTreeMap<String, f32> = BTreeMap::new();
                let chat_pool = [
                    "gg",
                    "<rainbow>chaos</rainbow>",
                    "&c&ltest",
                    "@team push!",
                    "hello world 123",
                ];
                let dig_blocks = [
                    "minecraft:iron_ore",
                    "minecraft:gold_ore",
                    "minecraft:diamond_ore",
                    "minecraft:stone",
                    "minecraft:oak_leaves",
                ];
                let mobs = ["zombie", "skeleton", "creeper", "villager", "tnt"];

                for step_i in 0..(*ticks) {
                    sc.step(srv, 1);
                    if step_i % 3 == 0 && !bots.is_empty() {
                        let idx = rng.random_range(0..bots.len());
                        let bname = bots[idx].name.clone();
                        let online = srv.server.find_player(&bname);
                        let is_dead = online
                            .and_then(|eid| srv.server.players.players.get(&eid))
                            .is_some_and(|p| p.dead || p.health <= 0.0);
                        if online.is_none() {
                            let mut fresh = FakeClient::connect(srv, &bname);
                            if bots[idx].is_op {
                                srv.cmd(&format!("op {bname}"));
                            }
                            fresh.pump(srv);
                            bots[idx].client = fresh;
                            push_act(sc.tick, format!("reconnect {bname}"));
                            actions += 1;
                        } else if is_dead {
                            bots[idx].client.respawn(srv);
                            bots[idx].client.pump(srv);
                            push_act(sc.tick, format!("respawn {bname}"));
                            actions += 1;
                        } else {
                            let roll: u32 = rng.random_range(0..100);
                            if roll < 18 {
                                let nx = rng.random_range(-*arena_radius..*arena_radius);
                                let nz = rng.random_range(-*arena_radius..*arena_radius);
                                bots[idx].client.move_to(srv, nx, *arena_y, nz, true);
                                bots[idx].client.pump(srv);
                                push_act(sc.tick, format!("move {bname} ({nx:.1},{arena_y:.1},{nz:.1})"));
                            } else if roll < 34 {
                                let other = rng.random_range(0..bots.len());
                                if other != idx {
                                    let oname = bots[other].name.clone();
                                    if let Some(oeid) = srv.server.find_player(&oname) {
                                        let o_is_spec = srv
                                            .server
                                            .players
                                            .players
                                            .get(&oeid)
                                            .is_some_and(|p| p.gamemode == 3);
                                        let hp_before = srv
                                            .server
                                            .players
                                            .players
                                            .get(&oeid)
                                            .map(|p| p.health)
                                            .unwrap_or(0.0);
                                        bots[idx].client.attack_from_here(srv, oeid);
                                        bots[idx].client.pump(srv);
                                        bots[other].client.pump(srv);
                                        if o_is_spec
                                            && let Some(hp_after) = srv
                                                .server
                                                .players
                                                .players
                                                .get(&oeid)
                                                .map(|p| p.health)
                                            && hp_after + 0.01 < hp_before
                                        {
                                            violations.push(Violation {
                                                tick: sc.tick,
                                                oracle: "spectator_took_damage".into(),
                                                detail: format!(
                                                    "{label}: spectator '{oname}' lost HP {hp_before:.2} -> {hp_after:.2} when attacked by '{bname}'"
                                                ),
                                            });
                                        }
                                        push_act(sc.tick, format!("attack {bname}->{oname}"));
                                    }
                                }
                            } else if roll < 44 {
                                let hand = if rng.random_bool(0.5) { 0 } else { 1 };
                                bots[idx].client.use_item(srv, hand);
                                bots[idx].client.pump(srv);
                                push_act(sc.tick, format!("use_item {bname} hand={hand}"));
                            } else if roll < 51 {
                                bots[idx].client.swap_offhand(srv);
                                bots[idx].client.pump(srv);
                                push_act(sc.tick, format!("swap_offhand {bname}"));
                            } else if roll < 57 {
                                let all = rng.random_bool(0.3);
                                bots[idx].client.drop_item_action(srv, all);
                                bots[idx].client.pump(srv);
                                push_act(sc.tick, format!("drop {bname} all={all}"));
                            } else if roll < 64 && *allow_dig {
                                if let Some(eid) = online
                                    && let Some(p) = srv.server.players.players.get(&eid)
                                {
                                    let bx = p.pos.x.floor() as i32 + 1;
                                    let by = p.pos.y.floor() as i32;
                                    let bz = p.pos.z.floor() as i32;
                                    let blk = dig_blocks[rng.random_range(0..dig_blocks.len())];
                                    srv.cmd(&format!("setblock {bx} {} {bz} minecraft:stone", by - 1));
                                    srv.cmd(&format!("setblock {bx} {by} {bz} {blk}"));
                                    bots[idx].client.dig_ticks(srv, BlockPos::new(bx, by, bz), 1, 4);
                                    bots[idx].client.pump(srv);
                                    push_act(sc.tick, format!("dig {bname} {blk}"));
                                }
                            } else if roll < 76 && !cmds.is_empty() {
                                let cmd = cmds[rng.random_range(0..cmds.len())].clone();
                                let _ = run_player_cmd_capture(srv, sc, &mut bots[idx].client, &cmd, 1);
                                push_act(sc.tick, format!("cmd {bname} /{cmd}"));
                            } else if roll < 83 {
                                let msg = chat_pool[rng.random_range(0..chat_pool.len())].to_string();
                                bots[idx].client.chat_send(srv, &msg);
                                bots[idx].client.pump(srv);
                                push_act(sc.tick, format!("chat {bname}: {msg}"));
                            } else if roll < 87 && *allow_mobs {
                                let mob = mobs[rng.random_range(0..mobs.len())];
                                let mx = rng.random_range(-*arena_radius..*arena_radius);
                                let mz = rng.random_range(-*arena_radius..*arena_radius);
                                srv.cmd(&format!("summon minecraft:{mob} {mx:.1} {arena_y:.1} {mz:.1}"));
                                push_act(sc.tick, format!("summon {mob}"));
                            } else if roll < 91 && *allow_quit_reconnect {
                                bots[idx].client.quit(srv);
                                sc.step(srv, 2);
                                let mut fresh = FakeClient::connect(srv, &bname);
                                if bots[idx].is_op {
                                    srv.cmd(&format!("op {bname}"));
                                }
                                fresh.pump(srv);
                                if srv.server.find_player(&bname).is_some()
                                    && srv.health(&bname) <= 0.0
                                {
                                    fresh.respawn(srv);
                                    fresh.pump(srv);
                                }
                                bots[idx].client = fresh;
                                push_act(sc.tick, format!("quit_reconnect {bname}"));
                            } else if roll < 95 && *allow_kill {
                                srv.cmd(&format!("kill {bname}"));
                                sc.step(srv, 2);
                                bots[idx].client.pump(srv);
                                if srv.server.find_player(&bname).is_some()
                                    && srv.health(&bname) <= 0.0
                                {
                                    bots[idx].client.respawn(srv);
                                    bots[idx].client.pump(srv);
                                }
                                push_act(sc.tick, format!("kill_respawn {bname}"));
                            } else if roll < 98 && *allow_clock_advance {
                                virtual_clock::advance_virtual_millis(5_000);
                                push_act(sc.tick, "clock +5000ms".into());
                            } else {
                                let sneak = rng.random_bool(0.5);
                                let jump = rng.random_bool(0.5);
                                let sprint = rng.random_bool(0.5);
                                bots[idx]
                                    .client
                                    .input_move(srv, true, false, false, false, jump, sneak, sprint);
                                bots[idx].client.pump(srv);
                                push_act(sc.tick, format!("input {bname} s={sneak} j={jump} sp={sprint}"));
                            }
                            actions += 1;
                        }
                    }

                    if step_i % interval == interval - 1 || step_i + 1 == *ticks {
                        for b in bots.iter_mut() {
                            b.client.pump(srv);
                        }
                        if !loaded_plugins.is_empty() {
                            check_plugin_traps(srv, loaded_plugins, sc.tick, violations);
                        }
                        check_player_state_sanity(srv, sc.tick, violations);
                        for b in bots.iter() {
                            check_chat_index_sanity(&b.name, &b.client, sc.tick, violations);
                        }
                        // Non-panicking inventory mirror sync (allow 2 ticks to settle)
                        for b in bots.iter_mut() {
                            if let Some(first) = inventory_sync_mismatch(&b.client, srv) {
                                sc.step(srv, 2);
                                b.client.pump(srv);
                                if let Some(second) = inventory_sync_mismatch(&b.client, srv) {
                                    inv_mismatches += 1;
                                    if inv_mismatches <= 3 {
                                        violations.push(Violation {
                                            tick: sc.tick,
                                            oracle: "chaos_inventory_desync".into(),
                                            detail: format!(
                                                "{label}: '{}' inv desync (first='{first}', after_2t='{second}')",
                                                b.name
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                        // Banned items & spectator isolation
                        for b in bots.iter() {
                            let Some(eid) = srv.server.find_player(&b.name) else {
                                continue;
                            };
                            let (gm, hp) = match srv.server.players.players.get(&eid) {
                                Some(p) => (p.gamemode, p.health),
                                None => continue,
                            };
                            if gm != 1 {
                                for item in banned_items {
                                    let cnt = player_item_count(srv, &b.name, item);
                                    if cnt > 0 {
                                        violations.push(Violation {
                                            tick: sc.tick,
                                            oracle: "chaos_banned_item_survival".into(),
                                            detail: format!(
                                                "{label}: '{}' (gm={gm}) holds banned '{item}' x{cnt}",
                                                b.name
                                            ),
                                        });
                                    }
                                }
                            }
                            if gm == 3 {
                                if let Some(prev) = last_spec_hp.get(&b.name)
                                    && hp + 0.01 < *prev
                                {
                                    violations.push(Violation {
                                        tick: sc.tick,
                                        oracle: "spectator_hp_dropped".into(),
                                        detail: format!(
                                            "{label}: spectator '{}' HP dropped {prev:.2} -> {hp:.2}",
                                            b.name
                                        ),
                                    });
                                }
                                last_spec_hp.insert(b.name.clone(), hp);
                                for eff in forbid_spec_effects {
                                    if player_has_effect(srv, &b.name, eff) {
                                        violations.push(Violation {
                                            tick: sc.tick,
                                            oracle: "spectator_effect_leak".into(),
                                            detail: format!(
                                                "{label}: spectator '{}' has forbidden effect '{eff}'",
                                                b.name
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                let new_viols = violations.len() - viol_before;
                if new_viols == 0 {
                    checks_passed.push(format!("chaos_ok:{label}({actions}acts)"));
                } else {
                    notes.push(format!(
                        "{label} last actions on violation: {}",
                        ring.into_iter().rev().take(12).rev().collect::<Vec<_>>().join(" | ")
                    ));
                }
            }
            StepSpec::CheckEntityCount {
                kind,
                min_count,
                max_count,
                label,
            } => {
                let counts = count_entities_by_kind(srv);
                let actual = counts.get(kind.as_str()).copied().unwrap_or(0);
                let mut ok = true;
                if let Some(min) = *min_count
                    && actual < min
                {
                    ok = false;
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_entity_count".into(),
                        detail: format!("{label}: entity '{kind}' count={actual} < min {min}"),
                    });
                }
                if let Some(max) = *max_count
                    && actual > max
                {
                    ok = false;
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_entity_count".into(),
                        detail: format!("{label}: entity '{kind}' count={actual} > max {max}"),
                    });
                }
                if ok {
                    checks_passed.push(format!("entity_ok:{label}({actual})"));
                }
            }
            StepSpec::PluginReload { plugin } => {
                let before = count_entities_by_kind(srv);
                let out = srv.cmd(&format!("plugin reload {plugin}"));
                sc.step(srv, 4);
                for b in bots.iter_mut() {
                    b.client.pump(srv);
                }
                if out.to_ascii_lowercase().contains("failed")
                    || out.to_ascii_lowercase().contains("error")
                {
                    violations.push(Violation {
                        tick: sc.tick,
                        oracle: "scenario_hot_reload".into(),
                        detail: format!("`/plugin reload {plugin}` failed: {out}"),
                    });
                } else {
                    checks_passed.push(format!("reload_ok:{plugin}"));
                }
                let after = count_entities_by_kind(srv);
                for &kind in TRACKED_ENTITY_KINDS {
                    let b = before.get(kind).copied().unwrap_or(0);
                    let a = after.get(kind).copied().unwrap_or(0);
                    if a > b {
                        violations.push(Violation {
                            tick: sc.tick,
                            oracle: "hotreload_entity_duplication".into(),
                            detail: format!("after `/plugin reload {plugin}`, {kind} grew {b} -> {a}"),
                        });
                    }
                }
            }
            StepSpec::AdvanceClockMs { ms } => {
                virtual_clock::advance_virtual_millis(*ms);
                sc.step(srv, 2);
            }
            StepSpec::Tick { ticks } => {
                sc.step(srv, *ticks);
                for b in bots.iter_mut() {
                    b.client.pump(srv);
                }
            }
        }
    }
}

pub fn run_scenario_file(path: &Path, cfg: &SuiteConfig) -> Result<Vec<SuiteReport>> {
    let spec = load_scenario(path)?;
    let mut reports = Vec::new();
    reports.push(run_scenario_main(&spec, cfg)?);
    if spec.scale.enabled {
        reports.push(run_scenario_scale(&spec, cfg)?);
    }
    Ok(reports)
}

fn run_scenario_main(spec: &ScenarioSpec, cfg: &SuiteConfig) -> Result<SuiteReport> {
    let start = Instant::now();
    let _clock = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let wasm_dir = cfg
        .wasm_dir
        .as_deref()
        .context("scenario runner requires --wasm-dir (or auto-detected target dir)")?;
    let safe_name = spec.name.replace(['/', '\\', ' ', ':'], "_");
    let staged = stage_stack_with_overrides(
        &spec.plugins,
        wasm_dir,
        cfg.manifests_root.as_deref(),
        &spec.manifests,
        &format!("scen-{safe_name}-{:08x}", cfg.seed as u32),
    )?;
    seed_plugin_files(staged.dir(), &spec.seed_files, &spec.copy_files)?;
    let world = if spec.empty_world {
        stage_empty_world()?
    } else {
        stage_world_copy()?
    };

    let mut violations = Vec::new();
    let mut checks_passed = Vec::new();
    let mut notes = Vec::new();
    let mut sc = SuiteClock::new(512);

    let pre_reboot_entities: BTreeMap<String, usize>;
    let mut final_health;

    {
        let mut srv = if let Some(ref pdir) = spec.profile_dir {
            TestServer::with_profile_dir_over_world_plugins(
                &spec.profile,
                pdir,
                world.path(),
                staged.dir(),
                cfg.seed,
            )?
        } else {
            TestServer::with_profile_over_world_plugins(
                &spec.profile,
                world.path(),
                staged.dir(),
                cfg.seed,
            )?
        };
        srv.server.core.config.max_players = (spec.bots as i32).max(20) + 16;
        beichen_server::plugins::install(&mut srv.server);
        sc.step(&mut srv, 8);
        check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);

        if spec.setup_platform {
            srv.setup_platform();
        }
        for (rule, val) in &spec.gamerules {
            srv.cmd(&format!("gamerule {rule} {val}"));
        }
        sc.step(&mut srv, 4);

        let mut bots = connect_bots(
            &mut srv,
            &mut sc,
            spec.bots.max(2),
            &spec.op_bots,
            spec.setup_platform,
        );
        execute_steps(
            &mut srv,
            &mut sc,
            &mut bots,
            &spec.steps,
            &staged.loaded,
            cfg.seed,
            &mut checks_passed,
            &mut violations,
            &mut notes,
        );

        final_health = check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);
        check_player_state_sanity(&mut srv, sc.tick, &mut violations);
        for b in &bots {
            check_chat_index_sanity(&b.name, &b.client, sc.tick, &mut violations);
        }

        pre_reboot_entities = count_entities_by_kind(&srv);
        if spec.reboot.enabled {
            for b in &mut bots {
                b.client.quit(&mut srv);
            }
            sc.step(&mut srv, 4);
            srv.clean_shutdown();
        }
    }

    if spec.reboot.enabled {
        let mut srv2 = if let Some(ref pdir) = spec.profile_dir {
            TestServer::with_profile_dir_over_world_plugins(
                &spec.profile,
                pdir,
                world.path(),
                staged.dir(),
                cfg.seed ^ 0xBEEF,
            )?
        } else {
            TestServer::with_profile_over_world_plugins(
                &spec.profile,
                world.path(),
                staged.dir(),
                cfg.seed ^ 0xBEEF,
            )?
        };
        srv2.server.core.config.max_players = (spec.bots as i32).max(20) + 16;
        beichen_server::plugins::install(&mut srv2.server);
        sc.step(&mut srv2, 10);
        check_plugin_traps(&mut srv2, &staged.loaded, sc.tick, &mut violations);

        let mut bots2 = connect_bots(
            &mut srv2,
            &mut sc,
            spec.bots.max(2),
            &spec.op_bots,
            spec.setup_platform,
        );
        let post_reboot_entities = count_entities_by_kind(&srv2);
        let mut diffs = Vec::new();
        for &kind in TRACKED_ENTITY_KINDS {
            let b = pre_reboot_entities.get(kind).copied().unwrap_or(0);
            let a = post_reboot_entities.get(kind).copied().unwrap_or(0);
            if b > 0 || a > 0 {
                diffs.push(format!("{kind}:{b}->{a}"));
            }
            if a > b {
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "reboot_entity_duplication".into(),
                    detail: format!("{kind} grew across reboot: {b} -> {a}"),
                });
            }
        }
        if !diffs.is_empty() {
            notes.push(format!("reboot entity census: {}", diffs.join(", ")));
        }

        execute_steps(
            &mut srv2,
            &mut sc,
            &mut bots2,
            &spec.reboot.verify_steps,
            &staged.loaded,
            cfg.seed ^ 0xBEEF,
            &mut checks_passed,
            &mut violations,
            &mut notes,
        );

        final_health = check_plugin_traps(&mut srv2, &staged.loaded, sc.tick, &mut violations);
        check_player_state_sanity(&mut srv2, sc.tick, &mut violations);
        for b in &bots2 {
            check_chat_index_sanity(&b.name, &b.client, sc.tick, &mut violations);
        }
        checks_passed.push("scenario:reboot_clean".into());
    }

    let timing = sc.finish(start.elapsed().as_secs_f64() * 1000.0);
    Ok(SuiteReport {
        suite: format!("scenario:{}", spec.name),
        passed: violations.is_empty(),
        plugins_loaded: staged.loaded.clone(),
        plugins_missing: staged.missing.clone(),
        plugin_health: final_health,
        timing,
        checks_passed,
        violations,
        notes,
        cpu_profile: Vec::new(),
    })
}

fn run_scenario_scale(spec: &ScenarioSpec, cfg: &SuiteConfig) -> Result<SuiteReport> {
    let start = Instant::now();
    let _clock = VirtualClockGuard::start(SIM_START_EPOCH_MS);

    let wasm_dir = cfg
        .wasm_dir
        .as_deref()
        .context("scenario scale requires --wasm-dir (or auto-detected target dir)")?;
    let safe_name = spec.name.replace(['/', '\\', ' ', ':'], "_");
    let staged = stage_stack_with_overrides(
        &spec.plugins,
        wasm_dir,
        cfg.manifests_root.as_deref(),
        &spec.manifests,
        &format!("scen-scale-{safe_name}-{:08x}", cfg.seed as u32),
    )?;
    seed_plugin_files(staged.dir(), &spec.seed_files, &spec.copy_files)?;
    let scale_world = if spec.empty_world {
        Some(stage_empty_world()?)
    } else {
        None
    };

    let bot_count = spec.scale.bots.max(10);
    let measured_ticks = spec.scale.ticks.max(60);

    let mut srv = if let (Some(pdir), Some(w)) = (&spec.profile_dir, &scale_world) {
        TestServer::with_profile_dir_over_world_plugins(
            &spec.profile,
            pdir,
            w.path(),
            staged.dir(),
            cfg.seed,
        )?
    } else if let Some(w) = &scale_world {
        TestServer::with_profile_over_world_plugins(&spec.profile, w.path(), staged.dir(), cfg.seed)?
    } else {
        TestServer::with_profile_plugins_dir(&spec.profile, staged.dir(), cfg.seed)?
    };
    srv.server.core.config.max_players = (bot_count as i32) + 16;
    beichen_server::plugins::install(&mut srv.server);

    let mut violations = Vec::new();
    let mut checks_passed = Vec::new();
    let mut notes = Vec::new();
    let mut warmup = SuiteClock::new(256);

    warmup.step(&mut srv, 8);
    check_plugin_traps(&mut srv, &staged.loaded, 0, &mut violations);

    if spec.setup_platform {
        srv.setup_platform();
        srv.cmd("fill -30 64 -30 30 64 30 minecraft:stone");
        srv.cmd("fill -30 65 -30 30 68 30 minecraft:air");
    }
    for (rule, val) in &spec.gamerules {
        srv.cmd(&format!("gamerule {rule} {val}"));
    }
    warmup.step(&mut srv, 4);

    let mut bots: Vec<ScenarioBot> = Vec::with_capacity(bot_count);
    for i in 0..bot_count {
        let name = format!("sim_bot_{i:02}");
        let is_op = i == 0;
        let mut c = FakeClient::connect(&mut srv, &name);
        if spec.setup_platform {
            let angle = (i as f64) * std::f64::consts::TAU / (bot_count as f64);
            let radius = 4.0 + ((i % 5) as f64) * 3.0;
            let x = angle.cos() * radius;
            let z = angle.sin() * radius;
            srv.tp(&name, x, 65.0, z);
        }
        warmup.step(&mut srv, 1);
        c.pump(&mut srv);
        if let Some(eid) = srv.server.find_player(&name)
            && let Some(p) = srv.server.players.players.get(&eid)
        {
            c.pos = p.pos;
        }
        if is_op {
            srv.cmd(&format!("op {name}"));
        }
        bots.push(ScenarioBot {
            name,
            is_op,
            client: c,
        });
        if (i + 1) % 10 == 0 {
            warmup.step(&mut srv, 2);
            for b in &mut bots {
                b.client.pump(&mut srv);
            }
        }
    }
    warmup.step(&mut srv, 5);
    for b in &mut bots {
        b.client.pump(&mut srv);
        if let Some(eid) = srv.server.find_player(&b.name)
            && let Some(p) = srv.server.players.players.get(&eid)
        {
            b.client.pos = p.pos;
        }
    }

    if !spec.scale.setup_steps.is_empty() {
        execute_steps(
            &mut srv,
            &mut warmup,
            &mut bots,
            &spec.scale.setup_steps,
            &staged.loaded,
            cfg.seed,
            &mut checks_passed,
            &mut violations,
            &mut notes,
        );
        for b in &mut bots {
            b.client.pump(&mut srv);
            if let Some(eid) = srv.server.find_player(&b.name)
                && let Some(p) = srv.server.players.players.get(&eid)
            {
                b.client.pos = p.pos;
            }
        }
    }

    if let Some(g) = srv.server.services.game.as_deref_mut() {
        g.set_plugin_profiling(true);
        let _ = g.take_plugin_stats();
    }

    let mut sc = SuiteClock::new(measured_ticks as usize + 16);
    let mut rng = StdRng::seed_from_u64(cfg.seed ^ 0x5CA1_E999);
    let mut total_moves = 0usize;
    let mut total_chats = 0usize;
    let mut total_cmds = 0usize;
    let mut total_attacks = 0usize;

    for t in 0..measured_ticks {
        let stride = (t as usize * 7) % bot_count;
        for k in 0..(bot_count / 2) {
            let idx = (stride + k) % bot_count;
            let b = &mut bots[idx];
            if srv.server.find_player(&b.name).is_none() {
                continue;
            }
            let dx = rng.random_range(-0.35_f64..=0.35_f64);
            let dz = rng.random_range(-0.35_f64..=0.35_f64);
            let nx = (b.client.pos.x + dx).clamp(-24.0, 24.0);
            let nz = (b.client.pos.z + dz).clamp(-24.0, 24.0);
            let ny = b.client.pos.y;
            b.client.send(
                sb::MovePlayerPos::ID,
                &sb::MovePlayerPos {
                    x: nx,
                    y: ny,
                    z: nz,
                    on_ground: true,
                    horizontal_collision: false,
                },
            );
            b.client.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
            b.client.pos = Vec3 { x: nx, y: ny, z: nz };
            total_moves += 1;
        }

        if t % 5 == 0 {
            let speaker = (t as usize / 5) % bot_count;
            bots[speaker].client.send(
                sb::Chat::ID,
                &sb::Chat {
                    message: format!("scale msg tick {t} bot {speaker}"),
                    time_stamp: mc_protocol::Instant(0),
                    salt: 0,
                    signature: None,
                    last_seen_offset: 0,
                    last_seen_acknowledged: Default::default(),
                    last_seen_checksum: 0,
                },
            );
            total_chats += 1;
        }

        if t % 4 == 0 && !spec.scale.loop_cmds.is_empty() {
            let caller = (t as usize / 4) % bot_count;
            let cmd = &spec.scale.loop_cmds[(t as usize / 4) % spec.scale.loop_cmds.len()];
            bots[caller].client.send(
                sb::ChatCommand::ID,
                &sb::ChatCommand {
                    command: cmd.clone(),
                },
            );
            total_cmds += 1;
        }

        if t % 10 == 0 && bot_count >= 4 {
            let a = (t as usize / 10) % (bot_count - 1);
            let b = a + 1;
            if let Some(target_eid) = srv.server.find_player(&bots[b].name) {
                bots[a].client.attack_queued(target_eid);
                total_attacks += 1;
            }
        }

        sc.step(&mut srv, 1);

        if t % 10 == 9 {
            for b in &mut bots {
                b.client.pump(&mut srv);
                if srv.server.find_player(&b.name).is_some() && srv.health(&b.name) <= 0.0 {
                    b.client.respawn(&mut srv);
                }
            }
        }
    }

    let raw_stats = if let Some(g) = srv.server.services.game.as_deref_mut() {
        let s = g.take_plugin_stats();
        g.set_plugin_profiling(false);
        s
    } else {
        Vec::new()
    };

    let mut disconnected = 0usize;
    for b in &mut bots {
        b.client.pump(&mut srv);
        if srv.server.find_player(&b.name).is_none() {
            disconnected += 1;
            if disconnected <= 5 {
                violations.push(Violation {
                    tick: sc.tick,
                    oracle: "scale_bot_disconnected".into(),
                    detail: format!(
                        "bot '{}' disconnected during scale run (kicked={:?})",
                        b.name, b.client.kicked
                    ),
                });
            }
        }
    }

    let timing = sc.finish(start.elapsed().as_secs_f64() * 1000.0);

    let mut cpu_profile: Vec<PluginCpuRow> = raw_stats
        .into_iter()
        .map(|s| {
            let guest_cpu_ms = s.guest_cpu_ns as f64 / 1_000_000.0;
            let guest_wall_ms = s.guest_wall_ns as f64 / 1_000_000.0;
            let host_ms = s.host_ns as f64 / 1_000_000.0;
            let total_ns = s.guest_wall_ns.max(s.guest_cpu_ns) + s.host_ns;
            let total_ms = total_ns as f64 / 1_000_000.0;
            let us_per_tick = (total_ns as f64 / 1000.0) / (measured_ticks as f64);
            let top_entry = s
                .by_entry
                .iter()
                .max_by_key(|(_, (_, ns))| *ns)
                .map(|(k, (cnt, ns))| format!("{k}({cnt}x,{:.2}ms)", *ns as f64 / 1e6))
                .unwrap_or_else(|| "-".into());
            let top_import = s
                .by_import
                .iter()
                .max_by_key(|(_, (_, ns))| *ns)
                .map(|(k, (cnt, ns))| format!("{k}({cnt}x,{:.2}ms)", *ns as f64 / 1e6))
                .unwrap_or_else(|| "-".into());
            PluginCpuRow {
                name: s.name,
                calls: s.calls,
                guest_cpu_ms,
                guest_wall_ms,
                host_ms,
                total_ms,
                us_per_tick,
                top_entry,
                top_import,
            }
        })
        .collect();
    cpu_profile.sort_by(|a, b| {
        b.total_ms
            .partial_cmp(&a.total_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    notes.push(format!(
        "scale ({bot_count} bots x {measured_ticks} ticks): moves={total_moves}, chats={total_chats}, cmds={total_cmds}, attacks={total_attacks}"
    ));

    if timing.p95_ms <= spec.scale.p95_budget_ms {
        checks_passed.push(format!(
            "scale:p95_{:.2}ms_under_{:.0}ms",
            timing.p95_ms, spec.scale.p95_budget_ms
        ));
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "scale_p95_budget".into(),
            detail: format!(
                "{} at {bot_count} bots exceeded p95 budget: {:.2} ms > {:.1} ms",
                spec.name, timing.p95_ms, spec.scale.p95_budget_ms
            ),
        });
    }
    if timing.p99_ms <= spec.scale.p99_budget_ms {
        checks_passed.push(format!(
            "scale:p99_{:.2}ms_under_{:.0}ms",
            timing.p99_ms, spec.scale.p99_budget_ms
        ));
    } else {
        violations.push(Violation {
            tick: sc.tick,
            oracle: "scale_p99_budget".into(),
            detail: format!(
                "{} at {bot_count} bots exceeded p99 budget: {:.2} ms > {:.1} ms",
                spec.name, timing.p99_ms, spec.scale.p99_budget_ms
            ),
        });
    }

    let plugin_health = check_plugin_traps(&mut srv, &staged.loaded, sc.tick, &mut violations);
    check_player_state_sanity(&mut srv, sc.tick, &mut violations);
    for b in &bots {
        check_chat_index_sanity(&b.name, &b.client, sc.tick, &mut violations);
    }

    Ok(SuiteReport {
        suite: format!("scenario-scale:{}", spec.name),
        passed: violations.is_empty(),
        plugins_loaded: staged.loaded.clone(),
        plugins_missing: staged.missing.clone(),
        plugin_health,
        timing,
        checks_passed,
        violations,
        notes,
        cpu_profile,
    })
}
