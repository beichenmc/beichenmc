//! Bidirectional Text Component wire & schema translator across protocols `763 (1.20.1) ..= 777 (26.3)`.
//!
//! Three wire/schema regimes exist across `763..=777`:
//! - `1.20.1..=1.20.2` (`763..=764`): UTF-8 JSON string (max 262,144 chars), camelCase `clickEvent`/`hoverEvent`
//! - `1.20.3..=1.21.4` (`765..=769`): anonymous Network NBT, camelCase `clickEvent`/`hoverEvent`
//! - `1.21.5..=26.3` (`770..=777`): anonymous Network NBT, snake_case `click_event`/`hover_event`
//!
//! When both `src` and `dst` are in the same regime, every helper fast-paths with zero NBT/JSON
//! parsing overhead!

use mc_nbt::{Compound, Tag};

use crate::generated::ProtocolVersion;
use crate::wire::{
    copy_nbt, copy_opt_nbt, copy_str_max, read_bool, read_nbt, read_str_max, try_write_nbt,
    write_bool, write_str_max, WireResult,
};

/// Maximum UTF-8 character count for Minecraft JSON chat components (`262144`).
pub const MAX_JSON_TEXT_CHARS: usize = 262_144;

/// Returns `true` iff `src` and `dst` differ in text wire format (JSON vs NBT) or event schema
/// (`<= 1.21.4` camelCase vs `>= 1.21.5` snake_case).
#[inline]
pub fn needs_text_rewrite(src: ProtocolVersion, dst: ProtocolVersion) -> bool {
    (src.has_nbt_text() != dst.has_nbt_text())
        || ((src >= ProtocolVersion::V1_21_5) != (dst >= ProtocolVersion::V1_21_5))
}

/// Returns `true` iff `src` and `dst` straddle the `<= 1.21.4` <-> `>= 1.21.5` event-schema boundary.
#[inline]
pub fn needs_event_schema_rewrite(src: ProtocolVersion, dst: ProtocolVersion) -> bool {
    (src >= ProtocolVersion::V1_21_5) != (dst >= ProtocolVersion::V1_21_5)
}

/// Read a wire text component in `ver` (JSON string for `763..=764`, anonymous Network NBT for `765+`)
/// into a [`Tag`].
pub fn read_text_ver(r: &mut &[u8], ver: ProtocolVersion) -> WireResult<Tag> {
    if ver.has_nbt_text() {
        read_nbt(r)
    } else {
        let raw = read_str_max(r, MAX_JSON_TEXT_CHARS)?;
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(val) => Ok(mc_nbt::json_to_nbt(&val)),
            Err(_) => Ok(Tag::String(raw)),
        }
    }
}

/// Write a text component [`Tag`] in `ver`'s exact wire format (JSON string for `763..=764`,
/// anonymous Network NBT for `765+`).
pub fn write_text_ver(out: &mut Vec<u8>, tag: &Tag, ver: ProtocolVersion) -> WireResult<()> {
    if ver.has_nbt_text() {
        try_write_nbt(out, tag)
    } else {
        let val = text_nbt_to_json(tag, 0);
        let json = serde_json::to_string(&val).unwrap_or_else(|_| "\"\"".to_owned());
        write_str_max(out, &json, MAX_JSON_TEXT_CHARS);
        Ok(())
    }
}

/// Encode a plain text string in `ver`'s wire format (`{"text":"..."}` JSON for `763..=764`,
/// `Tag::String` Network NBT for `765+`).
pub fn write_plain_text_ver(out: &mut Vec<u8>, text: &str, ver: ProtocolVersion) {
    if ver.has_nbt_text() {
        let _ = try_write_nbt(out, &Tag::String(text.to_owned()));
    } else {
        let json = serde_json::json!({ "text": text }).to_string();
        write_str_max(out, &json, MAX_JSON_TEXT_CHARS);
    }
}

/// Normalize a decoded text [`Tag`] for `dst` and encode it in `dst`'s wire format.
pub fn write_normalized_text_ver(out: &mut Vec<u8>, tag: &Tag, dst: ProtocolVersion) {
    let mut owned = tag.clone();
    normalize_text_tag_for(&mut owned, dst);
    let _ = write_text_ver(out, &owned, dst);
}

/// Copy a wire text component from `r` (`src`) to `out` (`dst`), translating between JSON string,
/// legacy camelCase NBT, and modern snake_case NBT whenever required.
pub fn copy_text_nbt(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    if !needs_text_rewrite(src, dst) {
        return if src.has_nbt_text() {
            copy_nbt(r, out)
        } else {
            copy_str_max(r, out, MAX_JSON_TEXT_CHARS)
        };
    }
    let mut tag = read_text_ver(r, src)?;
    translate_text_tag(&mut tag, src, dst);
    write_text_ver(out, &tag, dst)
}

/// Copy an `Option<Text>` (`bool` + optional text component) from `src` to `dst`.
pub fn copy_opt_text_nbt(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    if !needs_text_rewrite(src, dst) && src.has_nbt_text() {
        return copy_opt_nbt(r, out);
    }
    let present = read_bool(r)?;
    write_bool(out, present);
    if present {
        copy_text_nbt(r, out, src, dst)?;
    }
    Ok(())
}

/// Rewrite a decoded NBT text component `Tag` in-place between `src` and `dst`.
pub fn translate_text_tag(tag: &mut Tag, src: ProtocolVersion, dst: ProtocolVersion) {
    if !needs_event_schema_rewrite(src, dst) {
        return;
    }
    let to_modern = dst >= ProtocolVersion::V1_21_5;
    rewrite_tag_inner(tag, to_modern, 0);
}

/// Convert a text component NBT [`Tag`] into a vanilla-1.20-compatible JSON [`serde_json::Value`],
/// converting NBT boolean style bytes (`bold`, `italic`, `underlined`, `strikethrough`,
/// `obfuscated`, `interpret`) back into JSON booleans so Gson's `Component.Serializer` accepts them.
pub fn text_nbt_to_json(tag: &Tag, depth: usize) -> serde_json::Value {
    if depth >= MAX_DEPTH {
        return serde_json::Value::String(String::new());
    }
    match tag {
        Tag::Compound(c) => {
            let mut map = serde_json::Map::with_capacity(c.len());
            for (k, v) in c.iter() {
                // `shadow_color` (1.21.4+) & `components` inside legacy show_item are stripped for 1.20.x JSON
                if k == "shadow_color" {
                    continue;
                }
                let jv = if matches!(
                    k,
                    "bold"
                        | "italic"
                        | "underlined"
                        | "strikethrough"
                        | "obfuscated"
                        | "interpret"
                ) {
                    match v {
                        Tag::Byte(b) => serde_json::Value::Bool(*b != 0),
                        Tag::Int(i) => serde_json::Value::Bool(*i != 0),
                        other => text_nbt_to_json(other, depth + 1),
                    }
                } else {
                    text_nbt_to_json(v, depth + 1)
                };
                map.insert(k.to_owned(), jv);
            }
            serde_json::Value::Object(map)
        }
        Tag::List(list) => serde_json::Value::Array(
            list.0
                .iter()
                .map(|item| text_nbt_to_json(item, depth + 1))
                .collect(),
        ),
        other => mc_nbt::nbt_to_json(other),
    }
}

/// Normalize a JSON-decoded NBT text component (whose origin version may be unknown, e.g. BungeeCord
/// `MessageRaw`) into the exact target schema required by `dst` (`1.21.4` vs `1.21.5+`).
pub fn normalize_text_tag_for(tag: &mut Tag, dst: ProtocolVersion) {
    rewrite_tag_inner(tag, dst >= ProtocolVersion::V1_21_5, 0);
}

const MAX_DEPTH: usize = 64;

fn rewrite_tag_inner(tag: &mut Tag, to_modern: bool, depth: usize) {
    if depth >= MAX_DEPTH {
        return;
    }
    match tag {
        Tag::List(list) => {
            for item in &mut list.0 {
                rewrite_tag_inner(item, to_modern, depth + 1);
            }
        }
        Tag::Compound(c) => {
            if to_modern {
                if let Some(Tag::Compound(ce)) = c.remove("clickEvent")
                    && let Some(converted) = click_1214_to_modern(ce)
                {
                    c.insert("click_event", Tag::Compound(converted));
                }
                if let Some(Tag::Compound(he)) = c.remove("hoverEvent")
                    && let Some(converted) = hover_1214_to_modern(he, depth + 1)
                {
                    c.insert("hover_event", Tag::Compound(converted));
                }
            } else {
                if let Some(Tag::Compound(ce)) = c.remove("click_event")
                    && let Some(converted) = click_modern_to_1214(ce)
                {
                    c.insert("clickEvent", Tag::Compound(converted));
                }
                if let Some(Tag::Compound(he)) = c.remove("hover_event")
                    && let Some(converted) = hover_modern_to_1214(he, depth + 1)
                {
                    c.insert("hoverEvent", Tag::Compound(converted));
                }
            }

            // Recurse into nested component fields (`extra`, `with`, `separator`, `fallback`)
            if let Some(Tag::List(extra)) = c.get_mut("extra") {
                for item in &mut extra.0 {
                    rewrite_tag_inner(item, to_modern, depth + 1);
                }
            }
            if let Some(Tag::List(with)) = c.get_mut("with") {
                for item in &mut with.0 {
                    rewrite_tag_inner(item, to_modern, depth + 1);
                }
            }
            if let Some(sep) = c.get_mut("separator") {
                rewrite_tag_inner(sep, to_modern, depth + 1);
            }
            if let Some(fb) = c.get_mut("fallback") {
                rewrite_tag_inner(fb, to_modern, depth + 1);
            }
        }
        _ => {}
    }
}

fn click_1214_to_modern(mut ce: Compound) -> Option<Compound> {
    let action = ce.get_str("action")?.to_owned();
    let val = ce.remove("value")?;
    let mut out = Compound::new();
    out.put_str("action", action.as_str());
    match action.as_str() {
        "open_url" => {
            out.insert("url", val);
        }
        "open_file" => {
            out.insert("path", val);
        }
        "run_command" | "suggest_command" => {
            out.insert("command", val);
        }
        "change_page" => {
            let page = match val {
                Tag::String(s) => s.trim().parse::<i32>().unwrap_or(1).max(1),
                Tag::Int(i) => i.max(1),
                Tag::Short(i) => i32::from(i).max(1),
                Tag::Byte(i) => i32::from(i).max(1),
                Tag::Long(i) => (i as i32).max(1),
                _ => 1,
            };
            out.put_int("page", page);
        }
        "copy_to_clipboard" => {
            out.insert("value", val);
        }
        _ => return None,
    }
    Some(out)
}

fn click_modern_to_1214(mut ce: Compound) -> Option<Compound> {
    let action = ce.get_str("action")?.to_owned();
    let mut out = Compound::new();
    out.put_str("action", action.as_str());
    match action.as_str() {
        "open_url" => {
            let v = ce.remove("url").or_else(|| ce.remove("value"))?;
            out.insert("value", v);
        }
        "open_file" => {
            let v = ce.remove("path").or_else(|| ce.remove("value"))?;
            out.insert("value", v);
        }
        "run_command" | "suggest_command" => {
            let v = ce.remove("command").or_else(|| ce.remove("value"))?;
            out.insert("value", v);
        }
        "change_page" => {
            let page_str = match ce.remove("page").or_else(|| ce.remove("value"))? {
                Tag::Int(i) => i.to_string(),
                Tag::Short(i) => i.to_string(),
                Tag::Byte(i) => i.to_string(),
                Tag::Long(i) => i.to_string(),
                Tag::String(s) => s,
                _ => "1".to_owned(),
            };
            out.put_str("value", page_str);
        }
        "copy_to_clipboard" => {
            let v = ce.remove("value")?;
            out.insert("value", v);
        }
        // 1.21.6+ actions (`show_dialog`, `custom`) do not exist in 1.21.4 and fail decoding!
        _ => return None,
    }
    Some(out)
}

fn hover_1214_to_modern(mut he: Compound, depth: usize) -> Option<Compound> {
    let action = he.get_str("action")?.to_owned();
    let mut out = Compound::new();
    out.put_str("action", action.as_str());
    match action.as_str() {
        "show_text" => {
            let mut val = he.remove("contents").or_else(|| he.remove("value"))?;
            rewrite_tag_inner(&mut val, true, depth);
            out.insert("value", val);
        }
        "show_item" => {
            match he.remove("contents") {
                Some(Tag::Compound(item)) => {
                    for (k, v) in item {
                        out.insert(k, v);
                    }
                }
                Some(Tag::String(id)) => {
                    out.put_str("id", id);
                }
                _ => return None,
            }
        }
        "show_entity" => {
            let Some(Tag::Compound(mut ent)) = he.remove("contents") else {
                return None;
            };
            let etype = ent.remove("type")?;
            let uuid = ent.remove("id")?;
            out.insert("id", etype);
            out.insert("uuid", uuid);
            if let Some(mut name) = ent.remove("name") {
                rewrite_tag_inner(&mut name, true, depth);
                out.insert("name", name);
            }
        }
        _ => return None,
    }
    Some(out)
}

fn hover_modern_to_1214(mut he: Compound, depth: usize) -> Option<Compound> {
    let action = he.get_str("action")?.to_owned();
    let mut out = Compound::new();
    out.put_str("action", action.as_str());
    match action.as_str() {
        "show_text" => {
            let mut val = he.remove("value").or_else(|| he.remove("contents"))?;
            rewrite_tag_inner(&mut val, false, depth);
            out.insert("contents", val);
        }
        "show_item" => {
            let mut contents = Compound::new();
            for (k, v) in he {
                if k != "action" {
                    contents.insert(k, v);
                }
            }
            if !contents.contains_key("id") {
                return None;
            }
            out.insert("contents", Tag::Compound(contents));
        }
        "show_entity" => {
            let etype = he.remove("id")?;
            let uuid = he.remove("uuid")?;
            let mut contents = Compound::new();
            contents.insert("type", etype);
            contents.insert("id", uuid);
            if let Some(mut name) = he.remove("name") {
                rewrite_tag_inner(&mut name, false, depth);
                contents.insert("name", name);
            }
            out.insert("contents", Tag::Compound(contents));
        }
        _ => return None,
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_click_and_hover_events_between_1_21_4_and_26_3() {
        // Modern 26.3 component with open_url, change_page, show_dialog (dropped on 1.21.4),
        // show_text, show_item, and show_entity inside `extra`
        let modern_json = serde_json::json!({
            "text": "Click ",
            "click_event": { "action": "open_url", "url": "https://play.example.com" },
            "hover_event": {
                "action": "show_text",
                "value": {
                    "text": "Open website",
                    "click_event": { "action": "run_command", "command": "/server main" }
                }
            },
            "extra": [
                {
                    "text": "Page 3",
                    "click_event": { "action": "change_page", "page": 3 },
                    "hover_event": { "action": "show_item", "id": "minecraft:diamond_sword", "count": 1 }
                },
                {
                    "text": "Dialog",
                    "click_event": { "action": "show_dialog", "dialog": "minecraft:test" },
                    "hover_event": {
                        "action": "show_entity",
                        "id": "minecraft:player",
                        "uuid": "2b0faf1f-2ad3-47a3-ab99-6ee4e68ff7c8",
                        "name": { "text": "PlayerOne" }
                    }
                }
            ]
        });

        let mut tag_1214 = mc_nbt::json_to_nbt(&modern_json);
        translate_text_tag(&mut tag_1214, ProtocolVersion::V26_3, ProtocolVersion::V1_21_4);

        let c = tag_1214.as_compound().unwrap();
        assert!(c.get("click_event").is_none());
        assert!(c.get("hover_event").is_none());
        let ce = c.get_compound("clickEvent").unwrap();
        assert_eq!(ce.get_str("action"), Some("open_url"));
        assert_eq!(ce.get_str("value"), Some("https://play.example.com"));

        let he = c.get_compound("hoverEvent").unwrap();
        assert_eq!(he.get_str("action"), Some("show_text"));
        let nested_ce = he
            .get_compound("contents")
            .unwrap()
            .get_compound("clickEvent")
            .unwrap();
        assert_eq!(nested_ce.get_str("action"), Some("run_command"));
        assert_eq!(nested_ce.get_str("value"), Some("/server main"));

        let extra = c.get_list("extra").unwrap();
        let p3 = extra.get_compound(0).unwrap();
        assert_eq!(p3.get_compound("clickEvent").unwrap().get_str("value"), Some("3"));
        assert_eq!(
            p3.get_compound("hoverEvent")
                .unwrap()
                .get_compound("contents")
                .unwrap()
                .get_str("id"),
            Some("minecraft:diamond_sword")
        );

        let dlg = extra.get_compound(1).unwrap();
        assert!(dlg.get("clickEvent").is_none(), "show_dialog must be stripped for 1.21.4");
        let ent = dlg
            .get_compound("hoverEvent")
            .unwrap()
            .get_compound("contents")
            .unwrap();
        assert_eq!(ent.get_str("type"), Some("minecraft:player"));
        assert_eq!(ent.get_str("id"), Some("2b0faf1f-2ad3-47a3-ab99-6ee4e68ff7c8"));

        // Now convert 1.21.4 -> 26.3 and verify modern schema is restored cleanly!
        let mut back = tag_1214.clone();
        translate_text_tag(&mut back, ProtocolVersion::V1_21_4, ProtocolVersion::V26_3);
        let bc = back.as_compound().unwrap();
        assert_eq!(
            bc.get_compound("click_event").unwrap().get_str("url"),
            Some("https://play.example.com")
        );
        assert_eq!(
            bc.get_list("extra")
                .unwrap()
                .get_compound(0)
                .unwrap()
                .get_compound("click_event")
                .unwrap()
                .get_int("page"),
            Some(3)
        );
        assert_eq!(
            bc.get_list("extra")
                .unwrap()
                .get_compound(0)
                .unwrap()
                .get_compound("hover_event")
                .unwrap()
                .get_str("id"),
            Some("minecraft:diamond_sword")
        );
        assert_eq!(
            bc.get_list("extra")
                .unwrap()
                .get_compound(1)
                .unwrap()
                .get_compound("hover_event")
                .unwrap()
                .get_str("uuid"),
            Some("2b0faf1f-2ad3-47a3-ab99-6ee4e68ff7c8")
        );
    }
}
