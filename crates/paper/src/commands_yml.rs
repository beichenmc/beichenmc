//! Bukkit/Paper `commands.yml` alias loader and `$1`/`$$1`/`$1-`/`$$1-`
//! template expander (`org.bukkit.command.FormattedCommandAlias`).
//!
//! Pure, server-agnostic YAML parser and string expander — no game-mode or
//! plugin coupling.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// Parsed `commands.yml` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandsYml {
    /// Lowercase alias name (without leading `/`) → ordered target command templates.
    pub aliases: BTreeMap<String, Vec<String>>,
}

/// Errors produced when expanding a `commands.yml` alias template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AliasError {
    /// A required positional placeholder (`$$N` or `$$N-`) was not supplied.
    MissingRequiredArg(usize),
}

impl std::fmt::Display for AliasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingRequiredArg(n) => {
                write!(f, "Missing required argument #{n} for command alias")
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawAliasValue {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize, Default)]
struct RawCommandsYml {
    #[serde(default)]
    aliases: BTreeMap<String, RawAliasValue>,
}

/// Parse a `commands.yml` YAML string.
pub fn parse_commands_yml(text: &str) -> Result<CommandsYml, String> {
    if text.trim().is_empty() {
        return Ok(CommandsYml::default());
    }
    let raw: RawCommandsYml =
        serde_yaml::from_str(text).map_err(|e| format!("invalid commands.yml: {e}"))?;
    let mut aliases = BTreeMap::new();
    for (key, value) in raw.aliases {
        let name = key.trim().trim_start_matches('/').to_ascii_lowercase();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        {
            continue;
        }
        let raw_list = match value {
            RawAliasValue::One(s) => vec![s],
            RawAliasValue::Many(v) => v,
        };
        let list: Vec<String> = raw_list
            .into_iter()
            .map(|s| s.trim().trim_start_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !list.is_empty() {
            aliases.insert(name, list);
        }
    }
    Ok(CommandsYml { aliases })
}

/// Load `commands.yml` from disk. Returns `Ok(None)` if the file does not exist.
pub fn load_commands_yml(path: &Path) -> Result<Option<CommandsYml>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("reading {}: {e}", path.display()))?;
    parse_commands_yml(&text).map(Some)
}

/// Return the root command name of the first target template (lowercase, without
/// leading `/`), used to inherit default op-level visibility.
pub fn first_target_root(templates: &[String]) -> Option<String> {
    let first = templates.first()?;
    let cmd = first.trim().trim_start_matches('/').split_whitespace().next()?;
    if cmd.is_empty() {
        None
    } else {
        Some(cmd.to_ascii_lowercase())
    }
}

/// Expand every command template in an alias using Bukkit's
/// `FormattedCommandAlias.buildCommand` rules:
///
/// - `$N` (1-indexed): optional positional argument (empty string if omitted).
/// - `$$N`: required positional argument (`Err(MissingRequiredArg(N))` if omitted).
/// - `$N-`: optional slice from argument `N` through the end, joined by spaces.
/// - `$$N-`: required slice from argument `N` through the end (`Err` if fewer than `N` args).
pub fn expand_alias(templates: &[String], args: &[String]) -> Result<Vec<String>, AliasError> {
    let mut out = Vec::with_capacity(templates.len());
    for tpl in templates {
        let expanded = expand_one(tpl, args)?;
        let trimmed = expanded.trim().trim_start_matches('/').trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn expand_one(template: &str, args: &[String]) -> Result<String, AliasError> {
    let bytes = template.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        if bytes[i] == b'$' {
            let mut j = i + 1;
            let required = if j < len && bytes[j] == b'$' {
                j += 1;
                true
            } else {
                false
            };
            let digits_start = j;
            while j < len && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > digits_start {
                let idx: usize = template[digits_start..j].parse().unwrap_or(0);
                let rest = if j < len && bytes[j] == b'-' {
                    j += 1;
                    true
                } else {
                    false
                };
                if idx >= 1 {
                    let zero = idx - 1;
                    if zero < args.len() {
                        if rest {
                            out.push_str(&args[zero..].join(" "));
                        } else {
                            out.push_str(&args[zero]);
                        }
                    } else if required {
                        return Err(AliasError::MissingRequiredArg(idx));
                    }
                    i = j;
                    continue;
                }
            }
        }
        // Copy one full UTF-8 char safely.
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_paper_commands_yml_and_expands_placeholders() {
        let yaml = r#"
command-block-overrides: []
ignore-vanilla-permissions: false
aliases:
  icanhasbukkit:
  - version $1-
  c:
  - party chat
  inv:
  - invsee $$1
  freeze:
  - effect give $$1 minecraft:blindness infinite 1
  - 'tellraw $$1 {"text":"FROZEN","color":"red"}'
  single: "say hi $1"
"#;
        let parsed = parse_commands_yml(yaml).expect("valid yaml");
        assert_eq!(parsed.aliases.len(), 5);
        assert_eq!(
            first_target_root(&parsed.aliases["c"]).as_deref(),
            Some("party")
        );
        assert_eq!(
            expand_alias(&parsed.aliases["c"], &[]).unwrap(),
            vec!["party chat"]
        );
        assert_eq!(
            expand_alias(&parsed.aliases["icanhasbukkit"], &[]).unwrap(),
            vec!["version"]
        );
        assert_eq!(
            expand_alias(
                &parsed.aliases["icanhasbukkit"],
                &["ExamplePlugin".into(), "extra".into()]
            )
            .unwrap(),
            vec!["version ExamplePlugin extra"]
        );
        assert_eq!(
            expand_alias(&parsed.aliases["inv"], &[]),
            Err(AliasError::MissingRequiredArg(1))
        );
        assert_eq!(
            expand_alias(&parsed.aliases["freeze"], &["Alice".into()]).unwrap(),
            vec![
                "effect give Alice minecraft:blindness infinite 1",
                r#"tellraw Alice {"text":"FROZEN","color":"red"}"#,
            ]
        );
        assert_eq!(
            expand_alias(&parsed.aliases["single"], &["world".into()]).unwrap(),
            vec!["say hi world"]
        );
    }
}
