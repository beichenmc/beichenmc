//! Bidirectional Text Component wire & schema translator across protocols `763 (1.20.1) ..= 778 (26.4)`.
//!
//! Three wire/schema regimes exist across `763..=778`:
//! - `1.20.1..=1.20.2` (`763..=764`): UTF-8 JSON string (max 262,144 chars), camelCase `clickEvent`/`hoverEvent`
//! - `1.20.3..=1.21.4` (`765..=769`): anonymous Network NBT, camelCase `clickEvent`/`hoverEvent`
//! - `1.21.5..=26.4` (`770..=778`): anonymous Network NBT, snake_case `click_event`/`hover_event`
//!
//! When both `src` and `dst` are in the same regime, every helper fast-paths with zero NBT/JSON
//! parsing overhead!

use mc_nbt::{Compound, Tag};

use crate::generated::{ProtocolVersion, RegistryKind};
use crate::mappings::ViaMappings;
use crate::wire::{
    copy_nbt, copy_opt_nbt, copy_str_max, read_bool, read_nbt, read_str_max, try_write_nbt,
    write_bool, write_str_max, WireResult,
};

/// Maximum UTF-8 character count for Minecraft JSON chat components (`262144`).
pub const MAX_JSON_TEXT_CHARS: usize = 262_144;

/// Returns `true` iff `src` and `dst` differ in text wire format (JSON vs NBT), event schema
/// (`<= 1.21.4` camelCase vs `>= 1.21.5` snake_case), or require version-specific downgrading
/// (`show_dialog`/`custom` click events, `1.21.9+` object/atlas components, `shadow_color`,
/// or `show_item`/`show_entity` hover sanitization).
#[inline]
pub fn needs_text_rewrite(src: ProtocolVersion, dst: ProtocolVersion) -> bool {
    src != dst
        && ((src.has_nbt_text() != dst.has_nbt_text())
            || ((src >= ProtocolVersion::V1_21_5) != (dst >= ProtocolVersion::V1_21_5))
            || dst < src
            || (src < ProtocolVersion::V1_20_5 && dst >= ProtocolVersion::V1_20_5))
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
    // Zero-alloc fast path: a bare TAG_String (0x08) network NBT text component has no events,
    // objects, or styles, so it is byte-identical across all NBT-text versions (1.20.3..=26.3).
    if src.has_nbt_text() && dst.has_nbt_text() && r.first() == Some(&0x08) {
        return copy_nbt(r, out);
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
    if !needs_text_rewrite(src, dst) {
        return;
    }
    rewrite_tag_versioned(tag, src, dst, 0);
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
    rewrite_tag_versioned(tag, ProtocolVersion::MAX, dst, 0);
}

const MAX_DEPTH: usize = 64;

fn rewrite_tag_versioned(tag: &mut Tag, src: ProtocolVersion, dst: ProtocolVersion, depth: usize) {
    if depth >= MAX_DEPTH {
        return;
    }
    let to_modern = dst >= ProtocolVersion::V1_21_5;
    match tag {
        Tag::List(list) => {
            for item in &mut list.0 {
                rewrite_tag_versioned(item, src, dst, depth + 1);
            }
        }
        Tag::Compound(c) => {
            if dst < ProtocolVersion::V1_21_4 {
                c.remove("shadow_color");
            }

            // 1.21.9+ `object` text components (`atlas`/`sprite` & `player` head) do not exist in <=1.21.8.
            if dst < ProtocolVersion::V1_21_9
                && (c.get_str("type") == Some("object")
                    || c.contains_key("object")
                    || c.contains_key("sprite")
                    || c.contains_key("atlas")
                    || (c.contains_key("player")
                        && !c.contains_key("text")
                        && !c.contains_key("translate")))
            {
                if c.get_str("type") == Some("object") {
                    c.remove("type");
                }
                c.remove("object");
                c.remove("atlas");
                c.remove("sprite");
                c.remove("player");
                c.remove("hat");
                if !c.contains_key("text")
                    && !c.contains_key("translate")
                    && !c.contains_key("keybind")
                    && !c.contains_key("score")
                    && !c.contains_key("selector")
                    && !c.contains_key("nbt")
                {
                    if let Some(Tag::String(fb)) = c.remove("fallback") {
                        c.put_str("text", fb);
                    } else {
                        c.put_str("text", "");
                    }
                }
            }

            if to_modern {
                if let Some(Tag::Compound(ce)) = c.remove("clickEvent")
                    && let Some(converted) = click_1214_to_modern(ce)
                {
                    c.insert("click_event", Tag::Compound(converted));
                }
                if let Some(Tag::Compound(he)) = c.remove("hoverEvent")
                    && let Some(converted) = hover_1214_to_modern(he, src, dst, depth + 1)
                {
                    c.insert("hover_event", Tag::Compound(converted));
                }
                // Strip 1.21.6+ click actions (`show_dialog`, `custom`) when targeting 1.21.5.
                if dst < ProtocolVersion::V1_21_6
                    && let Some(Tag::Compound(ce)) = c.get("click_event")
                    && matches!(ce.get_str("action"), Some("show_dialog" | "custom"))
                {
                    c.remove("click_event");
                }
                // Sanitize existing modern `hover_event` when src != dst.
                if let Some(Tag::Compound(he)) = c.remove("hover_event")
                    && let Some(sanitized) = sanitize_modern_hover(he, src, dst, depth + 1)
                {
                    c.insert("hover_event", Tag::Compound(sanitized));
                }
            } else {
                if let Some(Tag::Compound(ce)) = c.remove("click_event")
                    && let Some(converted) = click_modern_to_1214(ce)
                {
                    c.insert("clickEvent", Tag::Compound(converted));
                }
                if let Some(Tag::Compound(he)) = c.remove("hover_event")
                    && let Some(converted) = hover_modern_to_1214(he, src, dst, depth + 1)
                {
                    c.insert("hoverEvent", Tag::Compound(converted));
                }
                if let Some(Tag::Compound(he)) = c.remove("hoverEvent")
                    && let Some(sanitized) = sanitize_legacy_hover(he, src, dst, depth + 1)
                {
                    c.insert("hoverEvent", Tag::Compound(sanitized));
                }
            }

            // Recurse into nested component fields (`extra`, `with`, `separator`, `fallback`)
            if let Some(Tag::List(extra)) = c.get_mut("extra") {
                for item in &mut extra.0 {
                    rewrite_tag_versioned(item, src, dst, depth + 1);
                }
            }
            if let Some(Tag::List(with)) = c.get_mut("with") {
                for item in &mut with.0 {
                    rewrite_tag_versioned(item, src, dst, depth + 1);
                }
            }
            if let Some(sep) = c.get_mut("separator") {
                rewrite_tag_versioned(sep, src, dst, depth + 1);
            }
            if let Some(fb) = c.get_mut("fallback") {
                rewrite_tag_versioned(fb, src, dst, depth + 1);
            }
        }
        _ => {}
    }
}

fn sanitize_show_item_fields(item: &mut Compound, src: ProtocolVersion, dst: ProtocolVersion) -> bool {
    let Some(raw_id) = item.get_str("id").map(str::to_owned) else {
        return false;
    };
    let bare = raw_id.strip_prefix("minecraft:").unwrap_or(&raw_id);
    // 1.20.5+ ItemStack codec rejects `minecraft:air` and non-positive counts in show_item hover events.
    if dst >= ProtocolVersion::V1_20_5 && bare == "air" {
        return false;
    }
    if dst >= ProtocolVersion::V1_20_5 {
        let count_val = match item.get("count") {
            Some(Tag::Int(n)) => Some(*n),
            Some(Tag::Byte(n)) => Some(i32::from(*n)),
            Some(Tag::Short(n)) => Some(i32::from(*n)),
            Some(Tag::Long(n)) => Some(*n as i32),
            _ => None,
        };
        if let Some(n) = count_val
            && !(1..=99).contains(&n)
        {
            item.put_int("count", n.clamp(1, 99));
        }
    }
    // Remap item identifier across versions when full ViaMappings are loaded.
    if src != dst && ViaMappings::has_multi_version() {
        let maps = ViaMappings::global();
        if let Some(src_id) = maps.registry_id_by_name(RegistryKind::Item, src, &raw_id)
            && let Some(dst_id) = maps.map_registry(RegistryKind::Item, src, dst, src_id)
            && let Some(dst_name) = maps.registry_name(RegistryKind::Item, dst, dst_id)
        {
            if dst >= ProtocolVersion::V1_20_5 && dst_name == "minecraft:air" {
                return false;
            }
            if dst_name != raw_id {
                item.put_str("id", dst_name);
            }
        }
    }
    // Strip `components` when downgrading across component-schema boundaries so unknown/changed
    // data components inside hover_event never trigger DecoderException on older clients.
    if dst < src {
        let crosses_component_era = dst < ProtocolVersion::V1_20_5
            || (src >= ProtocolVersion::V1_21_5 && dst < ProtocolVersion::V1_21_5)
            || (src >= ProtocolVersion::V1_21_9 && dst < ProtocolVersion::V1_21_9)
            || (src >= ProtocolVersion::V1_21_11 && dst < ProtocolVersion::V1_21_11)
            || (src >= ProtocolVersion::V26_1 && dst < ProtocolVersion::V26_1)
            || (src >= ProtocolVersion::V26_3 && dst < ProtocolVersion::V26_3)
            || (src >= ProtocolVersion::V26_4 && dst < ProtocolVersion::V26_4);
        if crosses_component_era {
            item.remove("components");
        }
    }
    if dst >= ProtocolVersion::V1_20_5 {
        // 1.20.5+ hover show_item uses `components`, not legacy SNBT `tag`.
        item.remove("tag");
    }
    true
}

fn sanitize_show_entity_type(ent: &mut Compound, key: &str, src: ProtocolVersion, dst: ProtocolVersion) {
    if src == dst || !ViaMappings::has_multi_version() {
        return;
    }
    let Some(raw_ty) = ent.get_str(key).map(str::to_owned) else {
        return;
    };
    let maps = ViaMappings::global();
    if let Some(src_id) = maps.registry_id_by_name(RegistryKind::EntityType, src, &raw_ty)
        && let Some(dst_id) = maps.map_registry(RegistryKind::EntityType, src, dst, src_id)
        && let Some(dst_name) = maps.registry_name(RegistryKind::EntityType, dst, dst_id)
        && dst_name != raw_ty
    {
        ent.put_str(key, dst_name);
    }
}

fn sanitize_modern_hover(
    mut he: Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) -> Option<Compound> {
    let action = he.get_str("action")?.to_owned();
    match action.as_str() {
        "show_text" => {
            if let Some(val) = he.get_mut("value") {
                rewrite_tag_versioned(val, src, dst, depth);
            }
        }
        "show_item" => {
            if !sanitize_show_item_fields(&mut he, src, dst) {
                return None;
            }
        }
        "show_entity" => {
            sanitize_show_entity_type(&mut he, "id", src, dst);
            if let Some(name) = he.get_mut("name") {
                rewrite_tag_versioned(name, src, dst, depth);
            }
        }
        _ => return None,
    }
    Some(he)
}

fn sanitize_legacy_hover(
    mut he: Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) -> Option<Compound> {
    let action = he.get_str("action")?.to_owned();
    match action.as_str() {
        "show_text" => {
            if let Some(val) = he.get_mut("contents") {
                rewrite_tag_versioned(val, src, dst, depth);
            } else if let Some(val) = he.get_mut("value") {
                rewrite_tag_versioned(val, src, dst, depth);
            }
        }
        "show_item" => {
            if let Some(Tag::Compound(contents)) = he.get_mut("contents")
                && !sanitize_show_item_fields(contents, src, dst)
            {
                return None;
            }
        }
        "show_entity" => {
            if let Some(Tag::Compound(contents)) = he.get_mut("contents") {
                sanitize_show_entity_type(contents, "type", src, dst);
                if let Some(name) = contents.get_mut("name") {
                    rewrite_tag_versioned(name, src, dst, depth);
                }
            }
        }
        _ => return None,
    }
    Some(he)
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

fn hover_1214_to_modern(
    mut he: Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) -> Option<Compound> {
    let action = he.get_str("action")?.to_owned();
    let mut out = Compound::new();
    out.put_str("action", action.as_str());
    match action.as_str() {
        "show_text" => {
            let mut val = he.remove("contents").or_else(|| he.remove("value"))?;
            rewrite_tag_versioned(&mut val, src, dst, depth);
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
            if !sanitize_show_item_fields(&mut out, src, dst) {
                return None;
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
            sanitize_show_entity_type(&mut out, "id", src, dst);
            if let Some(mut name) = ent.remove("name") {
                rewrite_tag_versioned(&mut name, src, dst, depth);
                out.insert("name", name);
            }
        }
        _ => return None,
    }
    Some(out)
}

fn hover_modern_to_1214(
    mut he: Compound,
    src: ProtocolVersion,
    dst: ProtocolVersion,
    depth: usize,
) -> Option<Compound> {
    let action = he.get_str("action")?.to_owned();
    let mut out = Compound::new();
    out.put_str("action", action.as_str());
    match action.as_str() {
        "show_text" => {
            let mut val = he.remove("value").or_else(|| he.remove("contents"))?;
            rewrite_tag_versioned(&mut val, src, dst, depth);
            out.insert("contents", val);
        }
        "show_item" => {
            let mut contents = Compound::new();
            for (k, v) in he {
                if k != "action" {
                    contents.insert(k, v);
                }
            }
            if !sanitize_show_item_fields(&mut contents, src, dst) {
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
            sanitize_show_entity_type(&mut contents, "type", src, dst);
            if let Some(mut name) = he.remove("name") {
                rewrite_tag_versioned(&mut name, src, dst, depth);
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

    #[test]
    fn downgrades_atlas_object_dialog_click_and_sanitizes_item_hovers() {
        let modern_json = serde_json::json!({
            "text": "Status ",
            "shadow_color": 0x55000000i32,
            "click_event": { "action": "show_dialog", "dialog": "minecraft:test" },
            "hover_event": { "action": "show_item", "id": "minecraft:air", "count": 1 },
            "extra": [
                {
                    "object": "atlas",
                    "atlas": "minecraft:items",
                    "sprite": "minecraft:item/diamond",
                    "fallback": "[Diamond]"
                },
                {
                    "text": "Sword",
                    "click_event": { "action": "custom", "id": "my:action" },
                    "hover_event": {
                        "action": "show_item",
                        "id": "minecraft:diamond_sword",
                        "count": 0,
                        "components": { "minecraft:damage_resistant": "#minecraft:is_fire" }
                    }
                }
            ]
        });

        // 26.3 -> 1.21.5: drops show_dialog & custom, drops minecraft:air hover, clamps count 0->1,
        // strips 26.3 hover components, and degrades atlas object to fallback text "[Diamond]".
        let mut tag_1215 = mc_nbt::json_to_nbt(&modern_json);
        translate_text_tag(&mut tag_1215, ProtocolVersion::V26_3, ProtocolVersion::V1_21_5);
        let c = tag_1215.as_compound().unwrap();
        assert!(c.get("click_event").is_none(), "show_dialog must be stripped for 1.21.5");
        assert!(c.get("hover_event").is_none(), "minecraft:air show_item must be dropped for 1.20.5+");
        assert!(c.get("shadow_color").is_some(), "1.21.5 keeps shadow_color");

        let extra = c.get_list("extra").unwrap();
        let atlas = extra.get_compound(0).unwrap();
        assert!(atlas.get("object").is_none());
        assert!(atlas.get("atlas").is_none());
        assert!(atlas.get("sprite").is_none());
        assert_eq!(atlas.get_str("text"), Some("[Diamond]"));

        let sword = extra.get_compound(1).unwrap();
        assert!(sword.get("click_event").is_none(), "custom click action must be stripped for 1.21.5");
        let he = sword.get_compound("hover_event").unwrap();
        assert_eq!(he.get_int("count"), Some(1), "count=0 must be clamped to 1");
        assert!(he.get("components").is_none(), "cross-era hover components must be stripped");

        // 26.3 -> 1.21.2 also strips shadow_color
        let mut tag_1212 = mc_nbt::json_to_nbt(&modern_json);
        translate_text_tag(&mut tag_1212, ProtocolVersion::V26_3, ProtocolVersion::V1_21_2);
        assert!(tag_1212.as_compound().unwrap().get("shadow_color").is_none());
    }
}
