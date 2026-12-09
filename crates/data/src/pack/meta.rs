//! `pack.mcmeta` metadata, format compatibility, overlays, and resource filters.

use regex::{Regex, RegexBuilder};
use serde_json::Value;

/// A `(major, minor)` Minecraft data pack format version (e.g. `129.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackFormatVersion {
    pub major: u32,
    pub minor: u32,
}

impl PackFormatVersion {
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Parse `"129.0"` or `"129"` (matching [`crate::PACK_VERSION_DATA`]).
    pub fn parse_str(s: &str) -> Self {
        let s = s.trim();
        if let Some((maj, min)) = s.split_once('.') {
            Self {
                major: maj.parse().unwrap_or(0),
                minor: min.parse().unwrap_or(0),
            }
        } else {
            Self { major: s.parse().unwrap_or(0), minor: 0 }
        }
    }

    /// Current server data pack format version from [`crate::PACK_VERSION_DATA`].
    pub fn current_data() -> Self {
        Self::parse_str(crate::PACK_VERSION_DATA)
    }
}

/// One conditional overlay entry declared in `pack.mcmeta` `overlays.entries`.
#[derive(Debug, Clone)]
pub struct PackOverlay {
    /// Safe relative directory name inside the pack root (e.g. `"overlay_26"`).
    pub directory: String,
    pub min_format: PackFormatVersion,
    pub max_format: PackFormatVersion,
}

impl PackOverlay {
    pub fn matches(&self, target: PackFormatVersion) -> bool {
        target >= self.min_format && target <= self.max_format
    }
}

/// One compiled `filter.block` entry from `pack.mcmeta`.
#[derive(Debug, Clone)]
pub struct PackFilterPattern {
    pub namespace: Option<Regex>,
    pub path: Option<Regex>,
}

impl PackFilterPattern {
    /// Whether `(namespace, rel_path)` (where `rel_path` is relative to
    /// `data/<ns>/`, e.g. `"loot_table/blocks/stone.json"`) is blocked by this
    /// rule. Uses unanchored substring matching, matching `Pattern.asPredicate`.
    pub fn matches(&self, namespace: &str, rel_path: &str) -> bool {
        let ns_ok = self
            .namespace
            .as_ref()
            .is_none_or(|re| re.is_match(namespace));
        let path_ok = self.path.as_ref().is_none_or(|re| re.is_match(rel_path));
        ns_ok && path_ok
    }
}

/// Parsed `pack.mcmeta` metadata for a datapack.
#[derive(Debug, Clone, Default)]
pub struct PackMeta {
    pub description: String,
    pub min_format: Option<PackFormatVersion>,
    pub max_format: Option<PackFormatVersion>,
    pub overlays: Vec<PackOverlay>,
    pub filters: Vec<PackFilterPattern>,
}

/// Maximum compiled regex memory per `filter.block` pattern (64 KiB).
const FILTER_REGEX_SIZE_LIMIT: usize = 64 * 1024;

impl PackMeta {
    /// Parse a `pack.mcmeta` UTF-8 JSON document (stripping any UTF-8 BOM).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let root: Value =
            serde_json::from_str(text).map_err(|e| format!("invalid pack.mcmeta JSON: {e}"))?;
        let pack = root
            .get("pack")
            .and_then(Value::as_object)
            .ok_or("pack.mcmeta missing `pack` object")?;

        let description = match pack.get("description") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Object(map)) => map
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        };

        let (min_format, max_format) = parse_format_range(pack);

        let mut overlays = Vec::new();
        if let Some(entries) = root
            .get("overlays")
            .and_then(|o| o.get("entries"))
            .and_then(Value::as_array)
        {
            for entry in entries {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let Some(dir) = obj.get("directory").and_then(Value::as_str) else {
                    continue;
                };
                if !is_safe_overlay_dir(dir) {
                    tracing::warn!("pack.mcmeta: ignoring unsafe overlay directory `{dir}`");
                    continue;
                }
                let (min_f, max_f) = parse_overlay_range(obj);
                if let (Some(min_format), Some(max_format)) = (min_f, max_f) {
                    overlays.push(PackOverlay {
                        directory: dir.to_string(),
                        min_format,
                        max_format,
                    });
                }
            }
        }

        let mut filters = Vec::new();
        if let Some(blocks) = root
            .get("filter")
            .and_then(|f| f.get("block"))
            .and_then(Value::as_array)
        {
            for block in blocks {
                let Some(obj) = block.as_object() else {
                    continue;
                };
                let ns_re = match obj.get("namespace").and_then(Value::as_str) {
                    Some(pat) => match compile_filter_regex(pat) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            tracing::warn!("pack.mcmeta: ignoring invalid filter namespace regex `{pat}`: {e}");
                            continue;
                        }
                    },
                    None => None,
                };
                let path_re = match obj.get("path").and_then(Value::as_str) {
                    Some(pat) => match compile_filter_regex(pat) {
                        Ok(r) => Some(r),
                        Err(e) => {
                            tracing::warn!("pack.mcmeta: ignoring invalid filter path regex `{pat}`: {e}");
                            continue;
                        }
                    },
                    None => None,
                };
                if ns_re.is_some() || path_re.is_some() {
                    filters.push(PackFilterPattern {
                        namespace: ns_re,
                        path: path_re,
                    });
                }
            }
        }

        Ok(Self {
            description,
            min_format,
            max_format,
            overlays,
            filters,
        })
    }

    /// Whether `target` falls within the pack's declared format range (or true
    /// when no format bounds were specified).
    pub fn is_compatible(&self, target: PackFormatVersion) -> bool {
        let min_ok = self.min_format.is_none_or(|min| target >= min);
        let max_ok = self.max_format.is_none_or(|max| target <= max);
        min_ok && max_ok
    }

    /// Overlay directories active for `target`, in declared order.
    pub fn active_overlays(&self, target: PackFormatVersion) -> Vec<&str> {
        self.overlays
            .iter()
            .filter(|o| o.matches(target))
            .map(|o| o.directory.as_str())
            .collect()
    }

    /// Whether any `filter.block` rule in this pack blocks `(namespace, rel_path)`.
    pub fn blocks(&self, namespace: &str, rel_path: &str) -> bool {
        self.filters.iter().any(|f| f.matches(namespace, rel_path))
    }
}

fn compile_filter_regex(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .size_limit(FILTER_REGEX_SIZE_LIMIT)
        .dfa_size_limit(FILTER_REGEX_SIZE_LIMIT)
        .build()
}

fn is_safe_overlay_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir != "."
        && dir != ".."
        && !dir.contains('/')
        && !dir.contains('\\')
        && !dir.contains(':')
        && !dir.bytes().any(|b| b == 0)
}

fn parse_version_value(v: &Value, default_minor: u32) -> Option<PackFormatVersion> {
    match v {
        Value::Number(n) => n
            .as_u64()
            .and_then(|u| u32::try_from(u).ok())
            .map(|major| PackFormatVersion::new(major, default_minor)),
        Value::Array(arr) => {
            let major = arr.first()?.as_u64().and_then(|u| u32::try_from(u).ok())?;
            let minor = arr
                .get(1)
                .and_then(Value::as_u64)
                .and_then(|u| u32::try_from(u).ok())
                .unwrap_or(default_minor);
            Some(PackFormatVersion::new(major, minor))
        }
        _ => None,
    }
}

fn parse_inclusive_range(v: &Value) -> (Option<PackFormatVersion>, Option<PackFormatVersion>) {
    match v {
        Value::Number(_) => {
            let min = parse_version_value(v, 0);
            let max = parse_version_value(v, u32::MAX);
            (min, max)
        }
        Value::Array(arr) if arr.len() >= 2 => (
            parse_version_value(&arr[0], 0),
            parse_version_value(&arr[1], u32::MAX),
        ),
        Value::Object(obj) => (
            obj.get("min_inclusive").and_then(|x| parse_version_value(x, 0)),
            obj.get("max_inclusive")
                .and_then(|x| parse_version_value(x, u32::MAX)),
        ),
        _ => (None, None),
    }
}

fn parse_format_range(
    pack: &serde_json::Map<String, Value>,
) -> (Option<PackFormatVersion>, Option<PackFormatVersion>) {
    if pack.contains_key("min_format") || pack.contains_key("max_format") {
        let min = pack.get("min_format").and_then(|v| parse_version_value(v, 0));
        let max = pack
            .get("max_format")
            .and_then(|v| parse_version_value(v, u32::MAX));
        return (min, max);
    }
    if let Some(sup) = pack.get("supported_formats") {
        let range = parse_inclusive_range(sup);
        if range.0.is_some() || range.1.is_some() {
            return range;
        }
    }
    if let Some(pf) = pack.get("pack_format") {
        return (
            parse_version_value(pf, 0),
            parse_version_value(pf, u32::MAX),
        );
    }
    (None, None)
}

fn parse_overlay_range(
    entry: &serde_json::Map<String, Value>,
) -> (Option<PackFormatVersion>, Option<PackFormatVersion>) {
    if entry.contains_key("min_format") || entry.contains_key("max_format") {
        let min = entry
            .get("min_format")
            .and_then(|v| parse_version_value(v, 0));
        let max = entry
            .get("max_format")
            .and_then(|v| parse_version_value(v, u32::MAX));
        return (min, max);
    }
    if let Some(formats) = entry.get("formats") {
        return parse_inclusive_range(formats);
    }
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_26x_formats_overlays_and_filters() {
        let raw = r#"{
            "pack": {
                "description": {"text": "Custom Loot"},
                "min_format": [128, 0],
                "max_format": 130
            },
            "overlays": {
                "entries": [
                    { "directory": "ov_old", "formats": [48, 80] },
                    { "directory": "ov_new", "min_format": 120, "max_format": 135 },
                    { "directory": "../escape", "min_format": 1, "max_format": 200 }
                ]
            },
            "filter": {
                "block": [
                    { "namespace": "^minecraft$", "path": "^loot_table/blocks/dirt\\.json$" }
                ]
            }
        }"#;
        let meta = PackMeta::parse(raw).expect("parse pack.mcmeta");
        assert_eq!(meta.description, "Custom Loot");
        assert!(meta.is_compatible(PackFormatVersion::new(129, 0)));
        assert!(!meta.is_compatible(PackFormatVersion::new(127, 9)));
        assert_eq!(
            meta.active_overlays(PackFormatVersion::new(129, 0)),
            vec!["ov_new"]
        );
        assert!(meta.blocks("minecraft", "loot_table/blocks/dirt.json"));
        assert!(!meta.blocks("minecraft", "loot_table/blocks/stone.json"));
        assert!(!meta.blocks("custom", "loot_table/blocks/dirt.json"));
    }
}
