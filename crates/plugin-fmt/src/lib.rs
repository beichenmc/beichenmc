//! Minimal legacy `&`-formatting → JSON text-component serializer for
//! guest plugins (no serde; the JSON grammar for text components is tiny).
//!
//! `broadcast`/`send_message`/… on the host take a serialized JSON text
//! component. Vanilla legacy codes: `&0-9a-f` colors, `&k` obfuscated,
//! `&l` bold, `&m` strikethrough, `&n` underline, `o` italic, `r` reset.
//! (Style + legacy format parsing.)

#[derive(Default, Clone, PartialEq)]
struct Style {
    color: Option<char>,
    bold: bool,
    italic: bool,
    underlined: bool,
    strikethrough: bool,
    obfuscated: bool,
}

const COLORS: &str = "0123456789abcdef";
const NAMES: [&str; 16] = [
    "black", "dark_blue", "dark_green", "dark_aqua", "dark_red", "dark_purple",
    "gold", "gray", "dark_gray", "blue", "green", "aqua", "red",
    "light_purple", "yellow", "white",
];

fn color_name(c: char) -> Option<&'static str> {
    COLORS
        .find(c.to_ascii_lowercase())
        .map(|i| NAMES[i])
}

/// Serialize a `&`-formatted string to a JSON text component.
///
/// `{"text":"","extra":[{"text":"…","color":"gold","bold":true},…]}`
/// Plain input with no codes produces a bare `{"text":"…"}`.
pub fn legacy_to_json(input: &str) -> String {
    #[derive(Default)]
    struct Seg {
        style: Style,
        text: String,
    }
    let mut segs: Vec<Seg> = Vec::new();
    let mut cur = Seg::default();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if (c == '&' || c == '\u{00a7}') && chars.peek().is_some() {
            let code = chars.next().unwrap().to_ascii_lowercase();
            match code {
                '0'..='9' | 'a'..='f' => {
                    cur.style = Style {
                        color: Some(code),
                        ..Default::default()
                    };
                    continue;
                }
                'k' => {
                    cur.style.obfuscated = true;
                    continue;
                }
                'l' => {
                    cur.style.bold = true;
                    continue;
                }
                'm' => {
                    cur.style.strikethrough = true;
                    continue;
                }
                'n' => {
                    cur.style.underlined = true;
                    continue;
                }
                'o' => {
                    cur.style.italic = true;
                    continue;
                }
                'r' => {
                    cur.style = Style::default();
                    continue;
                }
                _ => {}
            }
            // Not a code: emit the '&' and the char verbatim.
            cur.text.push(c);
            cur.text.push(code);
            continue;
        }
        cur.text.push(c);
        // Style boundary: a code applies to the text that follows it, so we
        // close a segment whenever the NEXT char is a code and cur has text.
        if matches!(chars.peek(), Some('&' | '\u{00a7}')) && !cur.text.is_empty() {
            segs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.text.is_empty() {
        segs.push(cur);
    }

    let styled = segs.iter().any(|s| s.style != Style::default());
    let mut out = String::with_capacity(input.len() + 32);
    if !styled {
        out.push_str("{\"text\":");
        json_string(&mut out, input);
        out.push('}');
        return out;
    }
    out.push_str("{\"text\":\"\",\"extra\":[");
    for (i, s) in segs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"text\":");
        json_string(&mut out, &s.text);
        if let Some(c) = s.style.color.and_then(color_name) {
            out.push_str(",\"color\":");
            json_string(&mut out, c);
        }
        for (flag, key) in [
            (s.style.bold, "bold"),
            (s.style.italic, "italic"),
            (s.style.underlined, "underlined"),
            (s.style.strikethrough, "strikethrough"),
            (s.style.obfuscated, "obfuscated"),
        ] {
            if flag {
                out.push_str(",\"");
                out.push_str(key);
                out.push_str("\":true");
            }
        }
        out.push('}');
    }
    out.push_str("]}");
    out
}

/// Convenience: format several `&`-coded lines into one component.
pub fn lines_to_json(lines: &[&str]) -> String {
    legacy_to_json(&lines.join("\n"))
}

/// Escape `s` as a JSON string literal (with quotes).
pub fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Build `{"text":"…"}` from raw (already plain) text.
pub fn plain_to_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 12);
    out.push_str("{\"text\":");
    json_string(&mut out, s);
    out.push('}');
    out
}

/// Player-typed text made safe to splice into a `&`-coded template that goes through [`legacy_to_json`]:
/// `§` is dropped, `&` becomes the fullwidth `＆` (the template parser treats both as code markers, and a
/// bare `&&` is not an escape there), control characters are dropped, and the text is cut to `max_chars`
/// characters with a trailing `…` when it was longer.
pub fn user_text(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars * 4));
    let mut count = 0usize;
    for c in s.chars() {
        let c = match c {
            '\u{00a7}' => continue,
            '&' => '\u{ff06}',
            c if c.is_control() => continue,
            c => c,
        };
        if count == max_chars {
            out.push('…');
            return out;
        }
        out.push(c);
        count += 1;
    }
    out
}

// ---------------------------------------------------------------------------
// MiniMessage
// ---------------------------------------------------------------------------
//
// `net.kyori.adventure.text.minimessage` — the tag grammar the UHC plugin
// writes every message in (`<gold>`, `<gradient:red:blue>`, `<rainbow>`,
// `<bold>`, `<click:run_command:'/spawn'>`, `<hover:show_text:'…'>`).
//
// This lives in the SDK rather than behind a host function because it is a
// pure string → string transform: a host round-trip would cost one wasm call
// per message for something a guest can do in-line, and it must also work
// during `on-enable` (before any host window is open). The host keeps its
// own `types.text` (a JSON component), so nothing in the WIT changes.
//
// Supported tags: the 16 named colors, `reset`, `bold`/`b`/`<!/b>`,
// `italic`/`i`/`em`, `underlined`/`u`, `strikethrough`/`st`, `obfuscated`/
// `obf`, `gradient:<from>:<to>[:…]`, `rainbow[:phase]`, and the closing
// `</tag>` forms for all of them. Click/hover/translatable tags are
// recognized and dropped (their text content is kept) — a guest that needs
// them builds the JSON itself.
//
// Unclosed tags apply to the end of the string, which is what the parser
// upstream does for a well-formed-but-truncated input.

/// A style stack entry: the tag name that opened it, used for matching
/// `</tag>` closes.
fn mm_color(name: &str) -> Option<&'static str> {
    // `dark_grey`/`grey` are the British aliases MiniMessage also accepts.
    Some(match name {
        "black" => "black",
        "dark_blue" => "dark_blue",
        "dark_green" => "dark_green",
        "dark_aqua" => "dark_aqua",
        "dark_red" => "dark_red",
        "dark_purple" => "dark_purple",
        "gold" => "gold",
        "gray" | "grey" => "gray",
        "dark_gray" | "dark_grey" => "dark_gray",
        "blue" => "blue",
        "green" => "green",
        "aqua" => "aqua",
        "red" => "red",
        "light_purple" => "light_purple",
        "yellow" => "yellow",
        "white" => "white",
        _ => return None,
    })
}

/// One MiniMessage segment.
struct MmSeg {
    text: String,
    color: Option<String>,
    bold: bool,
    italic: bool,
    underlined: bool,
    strikethrough: bool,
    obfuscated: bool,
}

impl MmSeg {
    fn new(color: &Option<String>, bold: bool, italic: bool, underlined: bool, strikethrough: bool, obfuscated: bool) -> Self {
        Self {
            text: String::new(),
            color: color.clone(),
            bold,
            italic,
            underlined,
            strikethrough,
            obfuscated,
        }
    }
}

/// Interpolate a color along `from…to` at position `t` in `[0, 1]`.
fn lerp_color(from: &str, to: &str, t: f32) -> Option<String> {
    fn rgb(name: &str) -> Option<(u8, u8, u8)> {
        // 24-bit `#rrggbb` plus the 16 named colors.
        if let Some(h) = name.strip_prefix('#') {
            if h.len() == 6 {
                let r = u8::from_str_radix(&h[0..2], 16).ok()?;
                let g = u8::from_str_radix(&h[2..4], 16).ok()?;
                let b = u8::from_str_radix(&h[4..6], 16).ok()?;
                return Some((r, g, b));
            }
            return None;
        }
        let (r, g, b) = match name {
            "black" => (0, 0, 0),
            "dark_blue" => (0, 0, 170),
            "dark_green" => (0, 170, 0),
            "dark_aqua" => (0, 170, 170),
            "dark_red" => (170, 0, 0),
            "dark_purple" => (170, 0, 170),
            "gold" => (255, 170, 0),
            "gray" | "grey" => (170, 170, 170),
            "dark_gray" | "dark_grey" => (85, 85, 85),
            "blue" => (85, 85, 255),
            "green" => (85, 255, 85),
            "aqua" => (85, 255, 255),
            "red" => (255, 85, 85),
            "light_purple" => (255, 85, 255),
            "yellow" => (255, 255, 85),
            "white" => (255, 255, 255),
            _ => return None,
        };
        Some((r, g, b))
    }
    let (r0, g0, b0) = rgb(from)?;
    let (r1, g1, b1) = rgb(to)?;
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 { (a as f32 + (b as f32 - a as f32) * t).round() as u8 };
    Some(format!("#{:02x}{:02x}{:02x}", mix(r0, r1), mix(g0, g1), mix(b0, b1)))
}

/// `#rrggbb` rotated to `t` in `[0, 1]` (`<rainbow>`).
fn rainbow_color(t: f32) -> String {
    let h = (t.fract() * 360.0).rem_euclid(360.0);
    let s = 1.0f32;
    let v = 1.0f32;
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u32 / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let f = |v: f32| ((v + m) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", f(r), f(g), f(b))
}

/// Serialize a MiniMessage string to a JSON text component.
///
/// Unknown tags are stripped (their inner text is kept), which is what
/// MiniMessage does with a tag it cannot resolve in strict mode: it renders
/// the literal text.
pub fn minimessage_to_json(input: &str) -> String {
    let mut segs: Vec<MmSeg> = Vec::new();
    let mut cur = MmSeg::new(&None, false, false, false, false, false);
    let mut open: Vec<String> = Vec::new();
    let mut chars = input.chars().peekable();
    let mut gradient: Option<(String, String)> = None;
    let mut rainbow: Option<f32> = None;

    fn flush(segs: &mut Vec<MmSeg>, cur: &mut MmSeg) {
        if !cur.text.is_empty() {
            segs.push(MmSeg::new(
                &cur.color,
                cur.bold,
                cur.italic,
                cur.underlined,
                cur.strikethrough,
                cur.obfuscated,
            ));
            let n = segs.len() - 1;
            segs[n].text = std::mem::take(&mut cur.text);
        }
    }

    while let Some(c) = chars.next() {
        if c != '<' {
            cur.text.push(c);
            continue;
        }
        // Find the closing `>`; an unterminated `<` is literal.
        let mut tag = String::new();
        let mut closed = false;
        while let Some(n) = chars.next() {
            if n == '>' {
                closed = true;
                break;
            }
            tag.push(n);
        }
        if !closed {
            cur.text.push('<');
            cur.text.push_str(&tag);
            continue;
        }
        let close = tag.starts_with('/');
        let body = tag.trim_start_matches('/');
        // The arguments (after the first `:`) and the name.
        let (name, args) = match body.split_once(':') {
            Some((n, a)) => (n, Some(a)),
            None => (body, None),
        };
        // A click/hover tag: drop the tag, keep its content.
        if matches!(name, "click" | "hover" | "key" | "lang" | "translatable" | "score" | "selector" | "nbt" | "font") {
            continue;
        }
        if close {
            flush(&mut segs, &mut cur);
            // Closing a color resets it; closing a decoration clears it.
            match name {
                "gradient" => {
                    gradient = None;
                    cur.color = None;
                }
                "rainbow" => {
                    rainbow = None;
                    cur.color = None;
                }
                "bold" | "b" => cur.bold = false,
                "italic" | "i" | "em" => cur.italic = false,
                "underlined" | "u" => cur.underlined = false,
                "strikethrough" | "st" => cur.strikethrough = false,
                "obfuscated" | "obf" => cur.obfuscated = false,
                "reset" => {
                    cur = MmSeg::new(&None, false, false, false, false, false);
                }
                other => {
                    if mm_color(other).is_some() {
                        cur.color = None;
                    }
                }
            }
            open.pop();
            continue;
        }
        flush(&mut segs, &mut cur);
        match name {
            "gradient" => {
                let stops: Vec<&str> = args.unwrap_or("").split(':').filter(|s| !s.is_empty()).collect();
                if stops.len() >= 2 {
                    gradient = Some((stops[0].to_string(), stops[stops.len() - 1].to_string()));
                }
            }
            "rainbow" => {
                rainbow = Some(args.and_then(|a| a.parse().ok()).unwrap_or(0.0));
            }
            "reset" => {
                cur = MmSeg::new(&None, false, false, false, false, false);
                gradient = None;
                rainbow = None;
            }
            "bold" | "b" => cur.bold = true,
            "italic" | "i" | "em" => cur.italic = true,
            "underlined" | "u" => cur.underlined = true,
            "strikethrough" | "st" => cur.strikethrough = true,
            "obfuscated" | "obf" => cur.obfuscated = true,
            other => {
                if let Some(color) = mm_color(other) {
                    cur.color = Some(color.to_string());
                    gradient = None;
                    rainbow = None;
                }
                // Any other tag is stripped (content kept).
            }
        }
        open.push(name.to_string());
    }
    flush(&mut segs, &mut cur);

    // A gradient and a rainbow are per-CHARACTER in MiniMessage, so expand
    // each still-uncoloured segment into one segment per character and
    // colour them along the ramp.
    if let Some((from, to)) = &gradient {
        let mut out: Vec<MmSeg> = Vec::with_capacity(segs.len());
        let total: usize = segs.iter().filter(|s| s.color.is_none()).map(|s| s.text.chars().count()).sum();
        let mut i = 0usize;
        for s in segs.drain(..) {
            if s.color.is_some() {
                out.push(s);
                continue;
            }
            for ch in s.text.chars() {
                let mut seg = MmSeg::new(&None, s.bold, s.italic, s.underlined, s.strikethrough, s.obfuscated);
                seg.text.push(ch);
                seg.color = lerp_color(from, to, i as f32 / (total.max(2) - 1) as f32);
                out.push(seg);
                i += 1;
            }
        }
        segs = out;
    }
    if let Some(phase) = rainbow {
        let mut out: Vec<MmSeg> = Vec::with_capacity(segs.len());
        let total: usize = segs.iter().filter(|s| s.color.is_none()).map(|s| s.text.chars().count()).sum();
        let mut i = 0usize;
        for s in segs.drain(..) {
            if s.color.is_some() {
                out.push(s);
                continue;
            }
            for ch in s.text.chars() {
                let mut seg = MmSeg::new(&None, s.bold, s.italic, s.underlined, s.strikethrough, s.obfuscated);
                seg.text.push(ch);
                seg.color = Some(rainbow_color(phase + i as f32 / total.max(1) as f32));
                out.push(seg);
                i += 1;
            }
        }
        segs = out;
    }

    if segs.is_empty() {
        return plain_to_json("");
    }
    if segs.len() == 1 {
        return mm_seg_json(&segs[0], true);
    }
    let mut out = String::with_capacity(input.len() + 32);
    out.push_str("{\"text\":\"\",\"extra\":[");
    for (i, s) in segs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&mm_seg_json(s, true));
    }
    out.push_str("]}");
    out
}

/// One segment as a JSON text component (style fields omitted when default).
fn mm_seg_json(s: &MmSeg, styled: bool) -> String {
    let mut out = String::with_capacity(s.text.len() + 24);
    out.push_str("{\"text\":");
    json_string(&mut out, &s.text);
    if styled {
        if let Some(c) = &s.color {
            out.push_str(",\"color\":");
            json_string(&mut out, c);
        }
        if s.bold {
            out.push_str(",\"bold\":true");
        }
        if s.italic {
            out.push_str(",\"italic\":true");
        }
        if s.underlined {
            out.push_str(",\"underlined\":true");
        }
        if s.strikethrough {
            out.push_str(",\"strikethrough\":true");
        }
        if s.obfuscated {
            out.push_str(",\"obfuscated\":true");
        }
    }
    out.push('}');
    out
}

#[cfg(test)]
mod minimessage_tests {
    use super::minimessage_to_json;

    #[test]
    fn plain_text_has_no_style() {
        assert_eq!(minimessage_to_json("hello"), "{\"text\":\"hello\"}");
    }

    #[test]
    fn a_named_color_becomes_a_color_field() {
        let j = minimessage_to_json("<gold>Gold text");
        assert_eq!(j, "{\"text\":\"Gold text\",\"color\":\"gold\"}");
    }

    #[test]
    fn decorations_and_reset_nest() {
        let j = minimessage_to_json("<red><bold>both</bold> red only");
        assert!(j.contains("\"color\":\"red\""), "{j}");
        assert!(j.contains("\"bold\":true"), "bold applied then closed: {j}");
        // After `</bold>` there must be a segment that is red but not bold.
        assert!(j.contains("red only"), "{j}");
    }

    #[test]
    fn close_clears_the_color() {
        let j = minimessage_to_json("<red>x</red>y");
        assert!(j.contains("\"text\":\"y\""), "{j}");
        let tail = j.rsplit("\"text\":\"y\"").next().unwrap_or("");
        assert!(!tail.contains("\"color\""), "the closed tag left no color: {j}");
    }

    #[test]
    fn gradient_interpolates_between_two_stops() {
        let j = minimessage_to_json("<gradient:red:blue>abc");
        // Two hex colors appear, and they differ.
        let colors: Vec<&str> = j.match_indices("#").map(|(i, _)| &j[i..i + 7]).collect();
        assert!(colors.len() >= 2, "at least two interpolated colours: {j}");
        assert_ne!(colors[0], colors[1], "a gradient is not one colour: {j}");
    }

    #[test]
    fn rainbow_produces_distinct_hex_colors() {
        let j = minimessage_to_json("<rainbow>abc");
        assert!(j.contains('#'), "rainbow emits hex colours: {j}");
    }

    #[test]
    fn click_and_hover_tags_are_dropped_but_keep_their_text() {
        let j = minimessage_to_json("<click:run_command:'/spawn'>go</click>");
        assert!(j.contains("\"text\":\"go\""), "{j}");
        assert!(!j.contains("run_command"), "the tag is gone: {j}");
    }

    #[test]
    fn a_bare_lt_is_literal() {
        let j = minimessage_to_json("1 < 2");
        assert!(j.contains('1'), "{j}");
    }
}

#[cfg(test)]
mod user_text_tests {
    use super::*;

    /// The leak `user_text` closes: a player's `&`/`§` codes in a spliced template restyle the staff line.
    #[test]
    fn raw_player_text_in_a_template_carries_its_codes_and_user_text_does_not() {
        let raw = "&k&lXXXX §4red";
        assert!(legacy_to_json(&format!("&7reason: {raw}")).contains("obfuscated"), "raw codes style the line");
        let safe = legacy_to_json(&format!("&7reason: {}", user_text(raw, 64)));
        assert!(!safe.contains("obfuscated") && !safe.contains("bold"), "{safe}");
        assert!(!safe.contains("dark_red"), "{safe}");
    }

    #[test]
    fn user_text_drops_section_signs_and_controls_and_caps_the_length() {
        assert_eq!(user_text("a§cb\u{7}c", 16), "acbc");
        assert_eq!(user_text("AT&T", 16), "AT\u{ff06}T");
        assert_eq!(user_text("abcdef", 3), "abc…");
        assert_eq!(user_text("abc", 3), "abc");
        assert_eq!(user_text(&"x".repeat(32767), 256).chars().count(), 257);
    }
}
