//! Universal invariant oracles checked during and after simulation runs.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use serde::Serialize;

/// Parsed status of one loaded plugin from `plugin list`.
#[derive(Debug, Clone, Serialize)]
pub struct PluginHealthRow {
    pub name: String,
    pub enabled: bool,
    pub calls: u64,
    pub traps: u64,
}

/// One detected invariant violation with tick & context for deterministic reproduction.
#[derive(Debug, Clone, Serialize)]
pub struct Violation {
    pub tick: u32,
    pub oracle: String,
    pub detail: String,
}

/// Query `plugin list` via console command and parse every plugin's status/calls/traps.
pub fn query_plugin_health(srv: &mut TestServer) -> Vec<PluginHealthRow> {
    let out = srv.cmd("plugin list");
    parse_plugin_list(&out)
}

/// Parse lines of the form:
/// `- basics [enabled] (calls=42, traps=0, cmds=...)`
pub fn parse_plugin_list(output: &str) -> Vec<PluginHealthRow> {
    let mut rows = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix("- ") else {
            continue;
        };
        let Some((name_part, after_bracket)) = rest.split_once(" [") else {
            continue;
        };
        let Some((state_str, tail)) = after_bracket.split_once(']') else {
            continue;
        };
        let enabled = state_str.trim().eq_ignore_ascii_case("enabled");
        let calls = extract_u64(tail, "calls=").unwrap_or(0);
        let traps = extract_u64(tail, "traps=").unwrap_or(0);
        rows.push(PluginHealthRow {
            name: name_part.trim().to_string(),
            enabled,
            calls,
            traps,
        });
    }
    rows
}

fn extract_u64(haystack: &str, key: &str) -> Option<u64> {
    let idx = haystack.find(key)?;
    let rest = &haystack[idx + key.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Check that every staged plugin loaded cleanly, remains enabled, and has 0 traps.
pub fn check_plugin_traps(
    srv: &mut TestServer,
    expected_plugins: &[String],
    tick: u32,
    violations: &mut Vec<Violation>,
) -> Vec<PluginHealthRow> {
    let rows = query_plugin_health(srv);

    for expected in expected_plugins {
        if !rows.iter().any(|r| r.name.eq_ignore_ascii_case(expected)) {
            violations.push(Violation {
                tick,
                oracle: "plugin_loaded".into(),
                detail: format!("staged plugin '{expected}' is missing from `plugin list` (failed to load?)"),
            });
        }
    }

    for row in &rows {
        if row.traps > 0 {
            violations.push(Violation {
                tick,
                oracle: "zero_plugin_traps".into(),
                detail: format!(
                    "plugin '{}' recorded {} WASM trap(s) (enabled={}, calls={})",
                    row.name, row.traps, row.enabled, row.calls
                ),
            });
        }
        if !row.enabled {
            violations.push(Violation {
                tick,
                oracle: "plugin_enabled".into(),
                detail: format!(
                    "plugin '{}' became disabled during simulation (calls={}, traps={})",
                    row.name, row.calls, row.traps
                ),
            });
        }
    }

    rows
}

/// Protection invariant: sentinel block inside a protected region/claim must never be modified.
pub fn check_sentinel_block(
    srv: &TestServer,
    pos: BlockPos,
    expected_block: &str,
    label: &str,
    tick: u32,
    violations: &mut Vec<Violation>,
) {
    let actual = srv.block_name(pos);
    if actual != expected_block {
        violations.push(Violation {
            tick,
            oracle: format!("protection_{label}"),
            detail: format!(
                "protected block at ({}, {}, {}) changed from '{}' to '{}'",
                pos.x, pos.y, pos.z, expected_block, actual
            ),
        });
    }
}

/// Vanish secrecy invariant: a non-staff client must not see a vanished player entity.
pub fn check_vanish_hidden(
    viewer: &FakeClient,
    vanished_name: &str,
    tick: u32,
    violations: &mut Vec<Violation>,
) {
    if viewer.sees(vanished_name).is_some() {
        violations.push(Violation {
            tick,
            oracle: "vanish_secrecy".into(),
            detail: format!("non-staff viewer still sees vanished player entity '{vanished_name}'"),
        });
    }
}

/// Inventory sanity invariant: no player slot may have count <= 0 or exceed 99,
/// and no player health may be NaN or negative beyond 0.
pub fn check_player_state_sanity(
    srv: &TestServer,
    tick: u32,
    violations: &mut Vec<Violation>,
) {
    for p in srv.server.players.players.values() {
        if p.health.is_nan() || p.health.is_infinite() || p.health < 0.0 {
            violations.push(Violation {
                tick,
                oracle: "player_health_sanity".into(),
                detail: format!("player '{}' has invalid health {}", p.identity.name, p.health),
            });
        }
        if !p.pos.x.is_finite() || !p.pos.y.is_finite() || !p.pos.z.is_finite() {
            violations.push(Violation {
                tick,
                oracle: "player_pos_sanity".into(),
                detail: format!("player '{}' has non-finite position {:?}", p.identity.name, p.pos),
            });
        }
        for (slot_idx, slot) in p.inventory.slots.iter().enumerate() {
            if let Some(stack) = slot.0.as_ref() {
                if stack.count <= 0 || stack.count > 99 {
                    violations.push(Violation {
                        tick,
                        oracle: "inventory_stack_sanity".into(),
                        detail: format!(
                            "player '{}' slot {} ({}) has invalid stack count {}",
                            p.identity.name,
                            slot_idx,
                            stack.item.name(),
                            stack.count
                        ),
                    });
                }
            }
        }
    }
}

/// Count live non-drop, non-ambient plugin-relevant entities in the overworld
/// (text/item/block displays, armor stands, markers, interactions — excludes transient
/// dropped items and XP orbs so death drops do not masquerade as leaks).
pub fn count_overworld_entities(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && matches!(
                    e.kind.type_name(),
                    "minecraft:text_display"
                        | "minecraft:item_display"
                        | "minecraft:block_display"
                        | "minecraft:armor_stand"
                        | "minecraft:marker"
                        | "minecraft:interaction"
                )
        })
        .count()
}

/// Count live plugin-managed & NPC entities grouped by registry type name
/// (`text_display`, `item_display`, `block_display`, `armor_stand`, `marker`,
/// `interaction`, `villager`, `zombie`, `skeleton`, `pig`, `mannequin`, etc.).
/// Excludes ambient/dropped `item` and `experience_orb` entities.
pub fn count_entities_by_kind(srv: &TestServer) -> std::collections::BTreeMap<String, usize> {
    let mut map = std::collections::BTreeMap::new();
    for e in srv.server.overworld().entities.iter() {
        if e.removed {
            continue;
        }
        let kind = e.kind.type_name();
        if matches!(kind, "minecraft:item" | "minecraft:experience_orb") {
            continue;
        }
        *map.entry(kind.to_string()).or_insert(0) += 1;
    }
    map
}

/// Check that no client observed a `PlayerChat.globalIndex` gap (vanilla disconnects on any).
pub fn check_chat_index_sanity(
    name: &str,
    client: &FakeClient,
    tick: u32,
    violations: &mut Vec<Violation>,
) {
    if !client.chat_index_errors.is_empty() {
        violations.push(Violation {
            tick,
            oracle: "chat_index_sanity".into(),
            detail: format!(
                "client '{name}' saw PlayerChat.globalIndex gaps: {:?}",
                client.chat_index_errors
            ),
        });
    }
}

/// Concatenate all chat lines received by `client` starting from `start_idx`.
pub fn chat_since(client: &FakeClient, start_idx: usize) -> String {
    client
        .chat
        .iter()
        .skip(start_idx)
        .map(|(sender, msg)| format!("{sender}: {msg}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plugin_list_lines() {
        let sample = "\
Loaded plugins (2):
- basics [enabled] (calls=154, traps=0, cmds=spawn, home)
- broken [disabled] (calls=12, traps=3, cmds=foo)
";
        let rows = parse_plugin_list(sample);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "basics");
        assert!(rows[0].enabled);
        assert_eq!(rows[0].calls, 154);
        assert_eq!(rows[0].traps, 0);
        assert_eq!(rows[1].name, "broken");
        assert!(!rows[1].enabled);
        assert_eq!(rows[1].calls, 12);
        assert_eq!(rows[1].traps, 3);
    }
}
