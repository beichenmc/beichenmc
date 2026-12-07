//! Lightweight, non-blocking plugin and core module update checker.
//!
//! Fetches a single JSON version manifest (default
//! `https://beichen.uhce.top/versions.json`) on a background thread/task,
//! compares installed versions against latest releases, logs notices to
//! console, and formats styled chat lines sent to operators on join.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use mc_protocol::text::{ClickEvent, HoverEvent, Style, Text, TextColor};
use serde::Deserialize;

/// Default public JSON manifest listing latest BeichenMC core, proxy, and MIT plugin versions.
pub const DEFAULT_VERSIONS_URL: &str = "https://beichen.uhce.top/versions.json";

/// One available update reported to console and OP players on join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateEntry {
    pub name: String,
    pub current: String,
    pub latest: String,
    pub url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RemoteVersion {
    pub version: String,
    #[serde(default)]
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct VersionsManifest {
    #[serde(default)]
    pub schema: u32,
    #[serde(default)]
    pub plugins: HashMap<String, RemoteVersion>,
    #[serde(default)]
    pub modules: HashMap<String, RemoteVersion>,
}

/// Thread-safe snapshot of currently available updates owned by `RuntimeServices`.
#[derive(Clone, Default)]
pub struct UpdateState {
    inner: Arc<RwLock<Vec<UpdateEntry>>>,
}

impl UpdateState {
    pub fn set(&self, entries: Vec<UpdateEntry>) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = entries;
    }

    pub fn snapshot(&self) -> Vec<UpdateEntry> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Parse a `major.minor.patch` semver prefix (ignoring leading `v`/`V` and pre-release/build suffix).
fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

/// Returns `true` when `latest` is strictly newer than `current`.
pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

fn lookup_plugin<'a>(
    plugins: &'a HashMap<String, RemoteVersion>,
    installed_name: &str,
) -> Option<(&'a str, &'a RemoteVersion)> {
    let lower = installed_name.trim().to_ascii_lowercase();
    if let Some((k, v)) = plugins.iter().find(|(k, _)| k.eq_ignore_ascii_case(&lower)) {
        return Some((k.as_str(), v));
    }
    let prefixed = format!("beichen-{lower}");
    if let Some((k, v)) = plugins.iter().find(|(k, _)| k.eq_ignore_ascii_case(&prefixed)) {
        return Some((k.as_str(), v));
    }
    if let Some(stripped) = lower.strip_prefix("beichen-")
        && let Some((k, v)) = plugins.iter().find(|(k, _)| k.eq_ignore_ascii_case(stripped))
    {
        return Some((k.as_str(), v));
    }
    None
}

/// Compare installed modules (`beichenmc`, `beichen-via`, ...) and plugins against `manifest`.
pub fn diff_updates(
    manifest: &VersionsManifest,
    installed_modules: &[(String, String)],
    installed_plugins: &[(String, String)],
) -> Vec<UpdateEntry> {
    let mut out = Vec::new();
    for (name, current) in installed_modules {
        if let Some((_, remote)) = manifest
            .modules
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            && is_newer(current, &remote.version)
        {
            out.push(UpdateEntry {
                name: name.clone(),
                current: current.clone(),
                latest: remote.version.clone(),
                url: remote.url.clone(),
            });
        }
    }
    for (name, current) in installed_plugins {
        if let Some((canonical, remote)) = lookup_plugin(&manifest.plugins, name)
            && is_newer(current, &remote.version)
        {
            out.push(UpdateEntry {
                name: canonical.to_string(),
                current: current.clone(),
                latest: remote.version.clone(),
                url: remote.url.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Plain console log lines for available updates.
pub fn format_console_lines(updates: &[UpdateEntry]) -> Vec<String> {
    updates
        .iter()
        .map(|u| {
            if u.url.is_empty() {
                format!(
                    "[{}] There is a newer version available: {} (current: {})",
                    u.name, u.latest, u.current
                )
            } else {
                format!(
                    "[{}] There is a newer version available: {} (current: {}) — {}",
                    u.name, u.latest, u.current, u.url
                )
            }
        })
        .collect()
}

fn colored(s: impl Into<String>, color: &'static str) -> Text {
    Text {
        content: mc_protocol::text::TextContent::Text(s.into()),
        style: Style {
            color: TextColor::named(color),
            ..Default::default()
        },
        extra: Vec::new(),
    }
}

/// Styled in-game chat lines sent to operators (OP level >= 2) on join.
pub fn format_chat_lines(updates: &[UpdateEntry]) -> Vec<Text> {
    let mut lines = Vec::with_capacity(updates.len());
    for u in updates {
        let mut line = colored("[", "gray");
        line.extra.push(colored(u.name.clone(), "gold"));
        line.extra.push(colored("] ", "gray"));
        line.extra.push(colored("New version available: ", "green"));
        line.extra.push(colored(u.latest.clone(), "yellow"));
        line.extra.push(colored(" (you're on: ", "green"));
        line.extra.push(colored(u.current.clone(), "aqua"));
        line.extra.push(colored(")", "green"));
        if !u.url.is_empty() {
            line.extra.push(colored(" ", "gray"));
            line.extra.push(Text {
                content: mc_protocol::text::TextContent::Text("[Download]".into()),
                style: Style {
                    color: TextColor::named("gold"),
                    underlined: Some(true),
                    click_event: Some(ClickEvent::OpenUrl(u.url.clone())),
                    hover_event: Some(HoverEvent::ShowText(Box::new(colored(
                        u.url.clone(),
                        "aqua",
                    )))),
                    ..Default::default()
                },
                extra: Vec::new(),
            });
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_prefixes_and_multidigit_versions() {
        assert!(is_newer("0.2.0", "0.2.1"));
        assert!(is_newer("0.2.9", "0.2.10"));
        assert!(is_newer("v0.2.0", "0.3.0"));
        assert!(is_newer("0.2.1", "1.0.0"));
        assert!(!is_newer("0.2.1", "0.2.1"));
        assert!(!is_newer("0.2.2", "0.2.1"));
        assert!(!is_newer("invalid", "0.2.1"));
    }

    #[test]
    fn diff_updates_matches_bare_and_beichen_prefixed_plugin_names() {
        let json = r#"{
            "schema": 1,
            "modules": {
                "beichenmc": { "version": "0.2.2", "url": "https://github.com/beichenmc/beichenmc/releases/tag/v0.2.2" },
                "beichen-via": { "version": "0.2.1", "url": "https://github.com/beichenmc/beichenmc/releases/latest" }
            },
            "plugins": {
                "beichen-gsit": { "version": "0.2.4", "url": "https://github.com/beichenmc/beichen-gsit/releases/tag/v0.2.4" },
                "beichen-worldedit": { "version": "0.2.0", "url": "https://github.com/beichenmc/beichen-worldedit/releases/tag/v0.2.0" }
            }
        }"#;
        let manifest: VersionsManifest = serde_json::from_str(json).unwrap();
        let updates = diff_updates(
            &manifest,
            &[
                ("beichenmc".into(), "0.2.1".into()),
                ("beichen-via".into(), "0.2.1".into()),
            ],
            &[
                ("gsit".into(), "0.2.3".into()),
                ("beichen-worldedit".into(), "0.2.0".into()),
            ],
        );
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].name, "beichen-gsit");
        assert_eq!(updates[0].current, "0.2.3");
        assert_eq!(updates[0].latest, "0.2.4");
        assert_eq!(updates[1].name, "beichenmc");
        assert_eq!(format_console_lines(&updates).len(), 2);
        assert_eq!(format_chat_lines(&updates).len(), 2);
    }
}
