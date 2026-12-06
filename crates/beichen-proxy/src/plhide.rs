//! Full Brigadier PlHide Pro command-graph filter, per-LuckPerms-group command lists,
//! subcommand / namespace wildcard blocking, and proxy-command announcer across ALL
//! protocols `1.21.4 (769) ..= 26.3 (777)` (both zero-copy passthrough AND translated paths).

use beichen_via::{rewrite_commands_tree, ProtocolVersion};

use crate::config::PlHideConfig;

/// Resolve the active `(mode, commands)` rule for a player based on their LuckPerms groups
/// (sorted in descending `weight.<N>` order), falling back to the global `[plhide]` rule.
pub fn resolve_plhide_rule<'a>(
    cfg: &'a PlHideConfig,
    user_groups_desc: &[(i32, String)],
) -> (&'a str, &'a [String]) {
    if !cfg.groups.is_empty() {
        for (_, grp) in user_groups_desc {
            if let Some((_, rule)) = cfg
                .groups
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(grp))
            {
                return (rule.mode.as_str(), rule.commands.as_slice());
            }
        }
    }
    (cfg.mode.as_str(), cfg.commands.as_slice())
}

/// Match a root literal command name against a PlHide pattern list (supports exact root,
/// namespace-stripped root, and namespace wildcards like `"bukkit:*"`).
fn root_matches_list(literal: &str, patterns: &[String]) -> bool {
    let raw = literal.trim().trim_start_matches('/').to_ascii_lowercase();
    let unqualified = raw.rsplit(':').next().unwrap_or(&raw);
    for pat in patterns {
        let p = pat.trim().trim_start_matches('/').to_ascii_lowercase();
        // Subcommand patterns (`"help plugins"`) do not hide the root literal itself
        if p.contains(' ') {
            continue;
        }
        if let Some(ns_prefix) = p.strip_suffix(":*") {
            if let Some((ns, _)) = raw.split_once(':')
                && ns == ns_prefix
            {
                return true;
            }
        } else if p == raw || p == unqualified {
            return true;
        }
    }
    false
}

/// Filter hidden root literal commands from `ClientboundCommands` using per-group rules
/// and inject missing proxy commands with `minecraft:ask_server` for live tab-completion!
pub fn filter_commands_packet_for(
    body: &[u8],
    client_ver: ProtocolVersion,
    cfg: &PlHideConfig,
    user_groups_desc: &[(i32, String)],
    bypass_plhide: bool,
    announce_proxy_cmds: bool,
    proxy_commands: &[&str],
) -> Option<Vec<u8>> {
    let do_filter = cfg.enabled && !bypass_plhide;
    if !do_filter && (!announce_proxy_cmds || proxy_commands.is_empty()) {
        return None;
    }

    let (mode, commands) = resolve_plhide_rule(cfg, user_groups_desc);
    let whitelist = mode.eq_ignore_ascii_case("whitelist");
    let add_roots: &[&str] = if announce_proxy_cmds {
        proxy_commands
    } else {
        &[]
    };

    rewrite_commands_tree(
        body,
        client_ver,
        |lit| {
            if !do_filter {
                return true;
            }
            let listed = root_matches_list(lit, commands);
            if whitelist { listed } else { !listed }
        },
        add_roots,
    )
    .ok()
}

/// Convenience wrapper using global PlHide rule (no per-group overrides).
pub fn filter_commands_packet(
    body: &[u8],
    client_ver: ProtocolVersion,
    cfg: &PlHideConfig,
    bypass_plhide: bool,
    announce_proxy_cmds: bool,
    proxy_commands: &[&str],
) -> Option<Vec<u8>> {
    filter_commands_packet_for(
        body,
        client_ver,
        cfg,
        &[],
        bypass_plhide,
        announce_proxy_cmds,
        proxy_commands,
    )
}

/// Check if an incoming command or tab-complete prefix is blocked by PlHide (honoring per-group rules,
/// namespace stripping like `bukkit:ver`, namespace wildcards like `bukkit:*`, AND subcommands like `"help plugins"`!).
pub fn is_command_blocked_for(
    cmd_line: &str,
    cfg: &PlHideConfig,
    user_groups_desc: &[(i32, String)],
) -> bool {
    if !cfg.enabled {
        return false;
    }
    let cleaned = cmd_line.trim().trim_start_matches('/').to_ascii_lowercase();
    let parts: Vec<&str> = cleaned.split_whitespace().collect();
    let Some(&root_raw) = parts.first() else {
        return false;
    };
    let root_unqualified = root_raw.rsplit(':').next().unwrap_or(root_raw);
    let second = parts.get(1).copied();

    let (mode, commands) = resolve_plhide_rule(cfg, user_groups_desc);
    let mut matched = false;
    for pat in commands {
        let p = pat.trim().trim_start_matches('/').to_ascii_lowercase();
        if let Some((p_root, p_sub)) = p.split_once(' ') {
            if (p_root == root_raw || p_root == root_unqualified)
                && second.is_some_and(|s| s == p_sub)
            {
                matched = true;
                break;
            }
        } else if let Some(ns_prefix) = p.strip_suffix(":*") {
            if let Some((ns, _)) = root_raw.split_once(':')
                && ns == ns_prefix
            {
                matched = true;
                break;
            }
        } else if p == root_raw || p == root_unqualified {
            matched = true;
            break;
        }
    }

    if mode.eq_ignore_ascii_case("whitelist") {
        !matched
    } else {
        matched
    }
}

/// Convenience wrapper using global PlHide rule.
pub fn is_command_blocked(cmd_line: &str, cfg: &PlHideConfig) -> bool {
    is_command_blocked_for(cmd_line, cfg, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PlHideGroupRule;
    use beichen_via::wire::{read_str, read_u8, read_varint, write_str, write_varint};
    use beichen_via::{RegistryKind, ViaMappings};

    #[test]
    fn filters_full_brigadier_tree_with_argument_nodes_and_injects_proxy_commands() {
        let ver = ProtocolVersion::V26_3;
        let maps = ViaMappings::try_global()
            .unwrap_or_else(|_| ViaMappings::init_native_26_3_fallback());
        let Some(int_id) = maps
            .registry_id_by_name(RegistryKind::CommandArgumentType, ver, "brigadier:integer")
        else {
            eprintln!("skipping plhide brigadier test: neither mc-data nor via/mappings.bin.zlib present");
            return;
        };

        let mut body = Vec::new();
        write_varint(&mut body, 4);
        body.push(0x00);
        write_varint(&mut body, 2);
        write_varint(&mut body, 1);
        write_varint(&mut body, 2);
        body.push(0x01 | 0x04);
        write_varint(&mut body, 1);
        write_varint(&mut body, 3);
        write_str(&mut body, "plugins");
        body.push(0x01 | 0x04);
        write_varint(&mut body, 0);
        write_str(&mut body, "help");
        body.push(0x02 | 0x04);
        write_varint(&mut body, 0);
        write_str(&mut body, "page");
        write_varint(&mut body, int_id);
        body.push(0x01);
        body.extend_from_slice(&1i32.to_be_bytes());
        write_varint(&mut body, 0);

        let cfg = PlHideConfig {
            enabled: true,
            mode: "blacklist".into(),
            commands: vec!["plugins".into()],
            bypass_permission: "beichen.plhide.bypass".into(),
            groups: Default::default(),
        };

        let rewritten =
            filter_commands_packet(&body, ver, &cfg, false, true, &["server", "glist"]).unwrap();

        let mut r = rewritten.as_slice();
        let n = read_varint(&mut r).unwrap() as usize;
        let mut root_children = Vec::new();
        let mut literals = std::collections::HashMap::new();
        let mut saw_ask_server = false;
        for idx in 0..n {
            let flags = read_u8(&mut r).unwrap();
            let nc = read_varint(&mut r).unwrap() as usize;
            let mut ch = Vec::new();
            for _ in 0..nc {
                ch.push(read_varint(&mut r).unwrap() as usize);
            }
            if idx == 0 {
                root_children = ch;
            }
            if flags & 0x08 != 0 {
                let _ = read_varint(&mut r).unwrap();
            }
            let nt = flags & 0x03;
            if nt == 1 || nt == 2 {
                let nm = read_str(&mut r).unwrap();
                if nt == 1 {
                    literals.insert(idx, nm);
                }
            }
            if nt == 2 {
                let pid = read_varint(&mut r).unwrap();
                let pname = maps
                    .registry_name(RegistryKind::CommandArgumentType, ver, pid)
                    .unwrap_or("");
                if pname == "brigadier:integer" {
                    let f = read_u8(&mut r).unwrap();
                    if f & 1 != 0 {
                        r = &r[4..];
                    }
                    if f & 2 != 0 {
                        r = &r[4..];
                    }
                } else if pname == "brigadier:string" {
                    let _ = read_varint(&mut r).unwrap();
                }
                if flags & 0x10 != 0 {
                    let st = read_str(&mut r).unwrap();
                    if st == "minecraft:ask_server" {
                        saw_ask_server = true;
                    }
                }
            }
        }
        let visible: Vec<String> = root_children
            .iter()
            .filter_map(|c| literals.get(c).cloned())
            .collect();
        assert!(!visible.contains(&"plugins".to_owned()), "visible={visible:?}");
        assert!(visible.contains(&"help".to_owned()), "visible={visible:?}");
        assert!(visible.contains(&"server".to_owned()), "visible={visible:?}");
        assert!(visible.contains(&"glist".to_owned()), "visible={visible:?}");
        assert!(saw_ask_server, "proxy command arg node must advertise minecraft:ask_server!");
    }

    #[test]
    fn enforces_per_group_plhide_subcommands_and_namespace_wildcards() {
        let mut cfg = PlHideConfig {
            enabled: true,
            mode: "blacklist".into(),
            commands: vec!["plugins".into(), "bukkit:*".into(), "help plugins".into()],
            bypass_permission: "beichen.plhide.bypass".into(),
            groups: Default::default(),
        };
        cfg.groups.insert(
            "staff".into(),
            PlHideGroupRule {
                mode: "blacklist".into(),
                commands: vec!["icanhasbukkit".into()],
            },
        );

        let default_groups = vec![(0, "default".to_owned())];
        let staff_groups = vec![(50, "staff".to_owned()), (0, "default".to_owned())];

        // Default player: blocked on plugins, bukkit:*, and `help plugins`, allowed on `help`!
        assert!(is_command_blocked_for("plugins", &cfg, &default_groups));
        assert!(is_command_blocked_for("bukkit:anything", &cfg, &default_groups));
        assert!(is_command_blocked_for("help plugins", &cfg, &default_groups));
        assert!(!is_command_blocked_for("help", &cfg, &default_groups));

        // Staff group rule overrides default -> allowed `plugins`, blocked only `icanhasbukkit`!
        assert!(!is_command_blocked_for("plugins", &cfg, &staff_groups));
        assert!(is_command_blocked_for("icanhasbukkit", &cfg, &staff_groups));
    }
}
