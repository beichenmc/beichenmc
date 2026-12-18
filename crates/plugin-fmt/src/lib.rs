//! Shared chat-formatting serializer for guest plugins (zero external deps).
//!
//! Converts legacy `&`/`§` codes (including `&#RRGGBB` and `&x&r&r&g&g&b&b`
//! 24-bit hex) and Adventure-style MiniMessage tags into Minecraft 1.21.5+ /
//! 26.4 JSON text components (`click_event` / `hover_event` snake_case).

#[derive(Default, Clone, PartialEq, Eq)]
struct LegacyStyle {
    /// Named color (`"gold"`) or lowercase `#rrggbb`.
    color: Option<String>,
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

fn is_legacy_prefix(c: char) -> bool {
    c == '&' || c == '\u{00a7}'
}

/// Try to consume `#RRGGBB` (6 ASCII hex digits) right after a `&`/`§` prefix.
/// Returns lowercase `"#rrggbb"` and advances `i` past the 7 chars on success.
fn try_parse_hash_hex(bytes: &[u8], i: usize) -> Option<(String, usize)> {
    if bytes.get(i) != Some(&b'#') || i + 7 > bytes.len() {
        return None;
    }
    let hex = &bytes[i + 1..i + 7];
    if !hex.iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = String::with_capacity(7);
    out.push('#');
    for &b in hex {
        out.push((b as char).to_ascii_lowercase());
    }
    Some((out, i + 7))
}

/// Try to consume `x&r&r&g&g&b&b` (Bungee/Spigot hex form, accepting either `&`
/// or `§` before each nibble and upper/lowercase `x` / hex digits) starting at
/// the `x`/`X` byte offset `i`.
fn try_parse_bungee_hex(s: &str, i: usize) -> Option<(String, usize)> {
    let mut chars = s[i..].char_indices();
    let (_, x) = chars.next()?;
    if x != 'x' && x != 'X' {
        return None;
    }
    let mut hex = String::with_capacity(7);
    hex.push('#');
    let mut end_rel = 0usize;
    for _ in 0..6 {
        let (_, sep) = chars.next()?;
        if !is_legacy_prefix(sep) {
            return None;
        }
        let (idx, d) = chars.next()?;
        if !d.is_ascii_hexdigit() {
            return None;
        }
        hex.push(d.to_ascii_lowercase());
        end_rel = idx + d.len_utf8();
    }
    Some((hex, i + end_rel))
}

/// Serialize a `&`/`§`-formatted string to a Minecraft JSON text component.
///
/// Supports vanilla `&0-9a-f` colors, `&k`/`&l`/`&m`/`&n`/`&o`/`&r` formats,
/// `&#RRGGBB` / `§#RRGGBB` and `&x&r&r&g&g&b&b` / `§x§r§r§g§g§b§b` 24-bit hex.
/// Unknown `&X` sequences are preserved verbatim with their original case
/// (e.g. `AT&T` stays `AT&T`). Plain input with no codes returns `{"text":"…"}`.
pub fn legacy_to_json(input: &str) -> String {
    struct Seg {
        style: LegacyStyle,
        text: String,
    }
    let mut segs: Vec<Seg> = Vec::new();
    let mut cur_style = LegacyStyle::default();
    let mut cur_text = String::new();

    let flush = |segs: &mut Vec<Seg>, style: &LegacyStyle, text: &mut String| {
        if text.is_empty() {
            return;
        }
        if let Some(last) = segs.last_mut() {
            if last.style == *style {
                last.text.push_str(text);
                text.clear();
                return;
            }
        }
        segs.push(Seg {
            style: style.clone(),
            text: std::mem::take(text),
        });
    };

    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        let next_i = i + ch.len_utf8();

        if is_legacy_prefix(ch) && next_i < bytes.len() {
            if let Some((hex, end)) = try_parse_hash_hex(bytes, next_i) {
                flush(&mut segs, &cur_style, &mut cur_text);
                cur_style = LegacyStyle {
                    color: Some(hex),
                    ..Default::default()
                };
                i = end;
                continue;
            }
            if let Some((hex, end)) = try_parse_bungee_hex(input, next_i) {
                flush(&mut segs, &cur_style, &mut cur_text);
                cur_style = LegacyStyle {
                    color: Some(hex),
                    ..Default::default()
                };
                i = end;
                continue;
            }

            let orig = input[next_i..].chars().next().unwrap();
            let code_end = next_i + orig.len_utf8();
            let code = orig.to_ascii_lowercase();
            match code {
                '0'..='9' | 'a'..='f' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style = LegacyStyle {
                        color: color_name(code).map(str::to_string),
                        ..Default::default()
                    };
                    i = code_end;
                    continue;
                }
                'k' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style.obfuscated = true;
                    i = code_end;
                    continue;
                }
                'l' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style.bold = true;
                    i = code_end;
                    continue;
                }
                'm' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style.strikethrough = true;
                    i = code_end;
                    continue;
                }
                'n' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style.underlined = true;
                    i = code_end;
                    continue;
                }
                'o' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style.italic = true;
                    i = code_end;
                    continue;
                }
                'r' => {
                    flush(&mut segs, &cur_style, &mut cur_text);
                    cur_style = LegacyStyle::default();
                    i = code_end;
                    continue;
                }
                _ => {
                    // Not a formatting code: preserve both chars with original case.
                    cur_text.push(ch);
                    cur_text.push(orig);
                    i = code_end;
                    continue;
                }
            }
        }

        cur_text.push(ch);
        i = next_i;
    }
    flush(&mut segs, &cur_style, &mut cur_text);

    let styled = segs.iter().any(|s| s.style != LegacyStyle::default());
    let mut out = String::with_capacity(input.len() + 32);
    if !styled {
        let mut combined = String::with_capacity(input.len());
        for s in &segs {
            combined.push_str(&s.text);
        }
        out.push_str("{\"text\":");
        json_string(&mut out, &combined);
        out.push('}');
        return out;
    }
    out.push_str("{\"text\":\"\",\"extra\":[");
    for (idx, s) in segs.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"text\":");
        json_string(&mut out, &s.text);
        if let Some(ref c) = s.style.color {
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
// MiniMessage -> Minecraft 1.21.5+ / 26.4 JSON Text Component serializer
// ---------------------------------------------------------------------------

const MAX_MM_DEPTH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
enum MmClick {
    RunCommand(String),
    SuggestCommand(String),
    OpenUrl(String),
    CopyToClipboard(String),
    ChangePage(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MmHover {
    /// Pre-serialized JSON text component for `hover_event.value`.
    ShowTextJson(String),
}

#[derive(Clone, Debug)]
enum MmGradSpec {
    Gradient {
        stops: Vec<(u8, u8, u8)>,
        phase: f32,
    },
    Rainbow {
        phase: f32,
        reverse: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MmStyle {
    color: Option<String>,
    grad_id: Option<usize>,
    bold: Option<bool>,
    italic: Option<bool>,
    underlined: Option<bool>,
    strikethrough: Option<bool>,
    obfuscated: Option<bool>,
    click: Option<MmClick>,
    hover: Option<MmHover>,
}

#[derive(Clone, Debug, Default)]
struct MmFrame {
    style: MmStyle,
    family: &'static str,
    tag_key: String,
}

#[derive(Clone, Debug)]
struct MmSegment {
    text: String,
    style: MmStyle,
}

/// Convert a MiniMessage string into a Minecraft 26.4 JSON text component.
///
/// Supports:
/// - 16 named colors (`grey`/`dark_grey` aliases included), `<#RRGGBB>`, and
///   `<color:#RRGGBB>` / `<color:name>` (`c`, `colour` aliases).
/// - Decorations (`bold`/`b`, `italic`/`i`/`em`, `underlined`/`u`,
///   `strikethrough`/`st`, `obfuscated`/`obf`), negated forms (`<!italic>`,
///   `<!bold>`, `<!i>`, `<!b>`, `<!u>`, `<!st>`, `<!obf>`, `<italic:false>`),
///   `<reset>`, and `<newline>`/`<br>`.
/// - Proper nested style stack so closing `</red>`, `</#RRGGBB>`, `</gradient>`,
///   etc. restores outer colors/decorations/events.
/// - Closed and unclosed multi-stop `<gradient:from:to[:...]>...</gradient>`
///   and `<rainbow[:phase]>...</rainbow>` emitting per-character hex colors.
/// - Quote-aware `<click:run_command|suggest_command|open_url|copy_to_clipboard|change_page:...>`
///   and recursive `<hover:show_text:...>` emitting MC 26.4 snake_case
///   `click_event` / `hover_event`.
/// - `\<`, `\>`, `\\` backslash escapes.
/// - Literal preservation of unknown tags such as `<player>`, `<world>`,
///   `<status|reload|clear>`, and `<status|reload|debug <player>>`.
pub fn minimessage_to_json(input: &str) -> String {
    minimessage_to_json_depth(input, 0)
}

fn minimessage_to_json_depth(input: &str, depth: usize) -> String {
    if depth > MAX_MM_DEPTH || !input.as_bytes().iter().any(|&b| b == b'<' || b == b'\\') {
        return plain_to_json(input);
    }

    let mut segs: Vec<MmSegment> = Vec::new();
    let mut stack: Vec<MmFrame> = vec![MmFrame::default()];
    let mut grads: Vec<MmGradSpec> = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut lit_start = 0usize;

    let push_text = |segs: &mut Vec<MmSegment>, style: &MmStyle, text: &str| {
        if text.is_empty() {
            return;
        }
        if let Some(last) = segs.last_mut() {
            if last.style == *style {
                last.text.push_str(text);
                return;
            }
        }
        segs.push(MmSegment {
            text: text.to_string(),
            style: style.clone(),
        });
    };

    while i < bytes.len() {
        // Backslash escapes: `\<`, `\>`, `\\`.
        if bytes[i] == b'\\' {
            if let Some(&next) = bytes.get(i + 1) {
                if matches!(next, b'<' | b'>' | b'\\') {
                    let cur_style = stack.last().unwrap().style.clone();
                    push_text(&mut segs, &cur_style, &input[lit_start..i]);
                    let escaped = match next {
                        b'<' => "<",
                        b'>' => ">",
                        _ => "\\",
                    };
                    push_text(&mut segs, &cur_style, escaped);
                    i += 2;
                    lit_start = i;
                    continue;
                }
            }
        }

        if bytes[i] == b'<' {
            // Find the closing `>`, honoring `'...'` and `"..."` quoted regions.
            // If another unquoted `<` appears before `>`, treat this `<` as literal
            // so inputs like `1 < 2 and <red>hi</red>` and
            // `/axiom <status|reload|debug <player>>` stay intact.
            let mut j = i + 1;
            let mut quote: Option<u8> = None;
            let mut nested_lt = false;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if b == q {
                        quote = None;
                    }
                } else {
                    match b {
                        b'\'' | b'"' => quote = Some(b),
                        b'<' => {
                            nested_lt = true;
                            break;
                        }
                        b'>' => break,
                        _ => {}
                    }
                }
                j += 1;
            }

            if nested_lt || j >= bytes.len() {
                i += 1;
                continue;
            }

            let raw = &input[i + 1..j];
            if raw.is_empty() {
                i += 1;
                continue;
            }

            let cur_style = stack.last().unwrap().style.clone();
            if i > lit_start {
                push_text(&mut segs, &cur_style, &input[lit_start..i]);
            }

            if let Some(close_raw) = raw.strip_prefix('/') {
                if !try_close_mm_tag(&mut stack, close_raw) {
                    // Unknown closing tag: preserve literally.
                    push_text(&mut segs, &cur_style, &input[i..=j]);
                }
            } else if !apply_open_mm_tag(raw, depth, &mut stack, &mut grads, &mut segs, &cur_style) {
                // Unknown opening tag: preserve literally (e.g. `<player>`, `<world>`).
                push_text(&mut segs, &cur_style, &input[i..=j]);
            }

            i = j + 1;
            lit_start = i;
            continue;
        }

        i += utf8_char_len(bytes[i]);
    }

    if lit_start < input.len() {
        let cur_style = stack.last().unwrap().style.clone();
        push_text(&mut segs, &cur_style, &input[lit_start..]);
    }

    // Expand gradient/rainbow spans into per-character hex-colored segments.
    if !grads.is_empty() {
        let mut totals = vec![0usize; grads.len()];
        for seg in &segs {
            if let Some(gid) = seg.style.grad_id {
                totals[gid] += seg.text.chars().count();
            }
        }
        let mut cursors = vec![0usize; grads.len()];
        let mut expanded: Vec<MmSegment> = Vec::with_capacity(segs.len());
        for seg in segs {
            if let Some(gid) = seg.style.grad_id {
                let total = totals[gid];
                let spec = &grads[gid];
                for ch in seg.text.chars() {
                    let mut st = seg.style.clone();
                    st.grad_id = None;
                    st.color = Some(sample_grad(spec, cursors[gid], total));
                    cursors[gid] += 1;
                    let mut text = String::with_capacity(ch.len_utf8());
                    text.push(ch);
                    expanded.push(MmSegment { text, style: st });
                }
            } else if let Some(last) = expanded.last_mut().filter(|l| l.style == seg.style) {
                last.text.push_str(&seg.text);
            } else {
                expanded.push(seg);
            }
        }
        segs = expanded;
    }

    if segs.is_empty() {
        return plain_to_json("");
    }
    if segs.len() == 1 {
        let mut out = String::with_capacity(segs[0].text.len() + 32);
        write_mm_segment_json(&mut out, &segs[0]);
        return out;
    }

    let mut out = String::with_capacity(input.len() + 64);
    out.push_str("{\"text\":\"\",\"extra\":[");
    for (idx, seg) in segs.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        write_mm_segment_json(&mut out, seg);
    }
    out.push_str("]}");
    out
}

/// Apply an opening tag. Returns `false` if the tag is unrecognized and should
/// be emitted verbatim as literal text.
fn apply_open_mm_tag(
    raw: &str,
    depth: usize,
    stack: &mut Vec<MmFrame>,
    grads: &mut Vec<MmGradSpec>,
    segs: &mut Vec<MmSegment>,
    cur_style: &MmStyle,
) -> bool {
    let (name_raw, rest) = match raw.split_once(':') {
        Some((n, r)) => (n.trim(), Some(r)),
        None => (raw.trim(), None),
    };
    let name_lc = name_raw.to_ascii_lowercase();

    let (negated, base_name) = match name_lc.strip_prefix('!') {
        Some(inner) => (true, inner),
        None => (false, name_lc.as_str()),
    };

    if negated {
        let val = Some(false);
        let (family, apply): (&'static str, fn(&mut MmStyle, Option<bool>)) = match base_name {
            "b" | "bold" => ("bold", |s, v| s.bold = v),
            "i" | "em" | "italic" => ("italic", |s, v| s.italic = v),
            "u" | "underlined" => ("underlined", |s, v| s.underlined = v),
            "st" | "strikethrough" => ("strikethrough", |s, v| s.strikethrough = v),
            "obf" | "obfuscated" => ("obfuscated", |s, v| s.obfuscated = v),
            _ => return false,
        };
        if rest.is_some() {
            return false;
        }
        let mut frame = stack.last().unwrap().clone();
        apply(&mut frame.style, val);
        frame.family = family;
        frame.tag_key = family.to_string();
        stack.push(frame);
        return true;
    }

    match base_name {
        "reset" => {
            if rest.is_some() {
                return false;
            }
            stack.truncate(1);
            true
        }
        "newline" | "br" => {
            if rest.is_some() {
                return false;
            }
            if let Some(last) = segs.last_mut() {
                if last.style == *cur_style {
                    last.text.push('\n');
                    return true;
                }
            }
            segs.push(MmSegment {
                text: "\n".to_string(),
                style: cur_style.clone(),
            });
            true
        }
        "b" | "bold" => push_decoration(stack, "bold", rest, |s, v| s.bold = v),
        "i" | "em" | "italic" => push_decoration(stack, "italic", rest, |s, v| s.italic = v),
        "u" | "underlined" => push_decoration(stack, "underlined", rest, |s, v| s.underlined = v),
        "st" | "strikethrough" => {
            push_decoration(stack, "strikethrough", rest, |s, v| s.strikethrough = v)
        }
        "obf" | "obfuscated" => {
            push_decoration(stack, "obfuscated", rest, |s, v| s.obfuscated = v)
        }
        "color" | "c" | "colour" => {
            let Some(r) = rest else { return false };
            let Some(col) = parse_mm_color(&unquote_mm_arg(r)) else {
                return false;
            };
            let mut frame = stack.last().unwrap().clone();
            frame.style.color = Some(col.clone());
            frame.style.grad_id = None;
            frame.family = "color";
            frame.tag_key = col;
            stack.push(frame);
            true
        }
        "gradient" => {
            let Some(r) = rest else { return false };
            let Some(spec) = parse_gradient(r) else {
                return false;
            };
            let gid = grads.len();
            grads.push(spec);
            let mut frame = stack.last().unwrap().clone();
            frame.style.color = None;
            frame.style.grad_id = Some(gid);
            frame.family = "gradient";
            frame.tag_key = "gradient".to_string();
            stack.push(frame);
            true
        }
        "rainbow" => {
            let spec = parse_rainbow(rest.unwrap_or(""));
            let gid = grads.len();
            grads.push(spec);
            let mut frame = stack.last().unwrap().clone();
            frame.style.color = None;
            frame.style.grad_id = Some(gid);
            frame.family = "rainbow";
            frame.tag_key = "rainbow".to_string();
            stack.push(frame);
            true
        }
        "click" => {
            let Some(r) = rest else { return false };
            let Some((action, val_raw)) = r.split_once(':') else {
                return false;
            };
            let val = unquote_mm_arg(val_raw);
            let click = match action.trim().to_ascii_lowercase().as_str() {
                "run_command" => MmClick::RunCommand(val),
                "suggest_command" => MmClick::SuggestCommand(val),
                "open_url" => MmClick::OpenUrl(val),
                "copy_to_clipboard" => MmClick::CopyToClipboard(val),
                "change_page" => match val.parse::<i32>() {
                    Ok(p) => MmClick::ChangePage(p),
                    Err(_) => return false,
                },
                _ => return false,
            };
            let mut frame = stack.last().unwrap().clone();
            frame.style.click = Some(click);
            frame.family = "click";
            frame.tag_key = "click".to_string();
            stack.push(frame);
            true
        }
        "hover" => {
            let Some(r) = rest else { return false };
            let Some((action, val_raw)) = r.split_once(':') else {
                return false;
            };
            if !action.trim().eq_ignore_ascii_case("show_text") {
                return false;
            }
            let val = unquote_mm_arg(val_raw);
            let hover_json = minimessage_to_json_depth(&val, depth + 1);
            let mut frame = stack.last().unwrap().clone();
            frame.style.hover = Some(MmHover::ShowTextJson(hover_json));
            frame.family = "hover";
            frame.tag_key = "hover".to_string();
            stack.push(frame);
            true
        }
        _ => {
            if rest.is_some() {
                return false;
            }
            let Some(col) = parse_mm_color(name_raw) else {
                return false;
            };
            let mut frame = stack.last().unwrap().clone();
            frame.style.color = Some(col.clone());
            frame.style.grad_id = None;
            frame.family = "color";
            frame.tag_key = col;
            stack.push(frame);
            true
        }
    }
}

fn push_decoration(
    stack: &mut Vec<MmFrame>,
    family: &'static str,
    rest: Option<&str>,
    apply: fn(&mut MmStyle, Option<bool>),
) -> bool {
    let val = match rest {
        None => true,
        Some(r) => match unquote_mm_arg(r).to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => return false,
        },
    };
    let mut frame = stack.last().unwrap().clone();
    apply(&mut frame.style, Some(val));
    frame.family = family;
    frame.tag_key = family.to_string();
    stack.push(frame);
    true
}

fn try_close_mm_tag(stack: &mut Vec<MmFrame>, close_raw: &str) -> bool {
    let trimmed = close_raw.trim();
    if trimmed.is_empty() {
        if stack.len() > 1 {
            stack.pop();
        }
        return true;
    }
    let name_raw = trimmed.split(':').next().unwrap_or("").trim();
    let name_lc = name_raw.to_ascii_lowercase();
    if name_lc == "reset" {
        stack.truncate(1);
        return true;
    }
    let (family, specific_key) = match mm_close_info(name_raw) {
        Some(info) => info,
        None => return false,
    };
    // Prefer an exact tag_key match (e.g. `</red>` finds `<red>`), then fall
    // back to the tag family (e.g. `</color>` closes any color frame).
    if let Some(key) = specific_key {
        if let Some(pos) = (1..stack.len()).rev().find(|&k| stack[k].family == family && stack[k].tag_key == key) {
            stack.truncate(pos);
            return true;
        }
    }
    if let Some(pos) = (1..stack.len()).rev().find(|&k| stack[k].family == family) {
        stack.truncate(pos);
    }
    true
}

fn mm_close_info(name_raw: &str) -> Option<(&'static str, Option<String>)> {
    let lc = name_raw.to_ascii_lowercase();
    let stripped = lc.strip_prefix('!').unwrap_or(&lc);
    match stripped {
        "b" | "bold" => Some(("bold", None)),
        "i" | "em" | "italic" => Some(("italic", None)),
        "u" | "underlined" => Some(("underlined", None)),
        "st" | "strikethrough" => Some(("strikethrough", None)),
        "obf" | "obfuscated" => Some(("obfuscated", None)),
        "click" => Some(("click", None)),
        "hover" => Some(("hover", None)),
        "gradient" => Some(("gradient", None)),
        "rainbow" => Some(("rainbow", None)),
        "color" | "c" | "colour" => Some(("color", None)),
        _ => parse_mm_color(name_raw).map(|col| ("color", Some(col))),
    }
}

fn parse_mm_color(raw: &str) -> Option<String> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(format!("#{}", hex.to_ascii_lowercase()));
        }
        return None;
    }
    let canonical = match s.to_ascii_lowercase().as_str() {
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
    };
    Some(canonical.to_string())
}

fn color_to_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim();
    if let Some(h) = s.strip_prefix('#') {
        if h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&h[0..2], 16).ok()?;
            let g = u8::from_str_radix(&h[2..4], 16).ok()?;
            let b = u8::from_str_radix(&h[4..6], 16).ok()?;
            return Some((r, g, b));
        }
        return None;
    }
    let rgb = match s.to_ascii_lowercase().as_str() {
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
    Some(rgb)
}

fn parse_gradient(raw: &str) -> Option<MmGradSpec> {
    let parts: Vec<&str> = raw
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 {
        return None;
    }
    let mut stops = Vec::with_capacity(parts.len());
    let mut phase = 0.0f32;
    for (idx, part) in parts.iter().enumerate() {
        if let Some(rgb) = color_to_rgb(part) {
            stops.push(rgb);
        } else if idx + 1 == parts.len() && stops.len() >= 2 {
            if let Ok(p) = part.parse::<f32>() {
                if p.is_finite() {
                    phase = p.clamp(-1.0, 1.0);
                    continue;
                }
            }
            return None;
        } else {
            return None;
        }
    }
    if stops.len() < 2 {
        return None;
    }
    Some(MmGradSpec::Gradient { stops, phase })
}

fn parse_rainbow(raw: &str) -> MmGradSpec {
    let s = raw.trim();
    let (reverse, rest) = match s.strip_prefix('!') {
        Some(r) => (true, r.trim()),
        None => (false, s),
    };
    let phase = if rest.is_empty() {
        0.0
    } else {
        rest.parse::<f32>().ok().filter(|p| p.is_finite()).unwrap_or(0.0)
    };
    MmGradSpec::Rainbow { phase, reverse }
}

fn sample_grad(spec: &MmGradSpec, index: usize, total: usize) -> String {
    match spec {
        MmGradSpec::Gradient { stops, phase } => {
            let base = if total <= 1 {
                0.0
            } else {
                index as f32 / (total - 1) as f32
            };
            let t = if *phase == 0.0 {
                base
            } else {
                (base + phase).rem_euclid(1.0)
            };
            let spans = (stops.len() - 1) as f32;
            let scaled = (t * spans).clamp(0.0, spans);
            let seg = (scaled.floor() as usize).min(stops.len() - 2);
            let local_t = scaled - seg as f32;
            let (r0, g0, b0) = stops[seg];
            let (r1, g1, b1) = stops[seg + 1];
            let mix = |a: u8, b: u8| -> u8 {
                (a as f32 + (b as f32 - a as f32) * local_t).round() as u8
            };
            format!("#{:02x}{:02x}{:02x}", mix(r0, r1), mix(g0, g1), mix(b0, b1))
        }
        MmGradSpec::Rainbow { phase, reverse } => {
            let frac = index as f32 / total.max(1) as f32;
            let pos = if *reverse { -frac } else { frac };
            rainbow_color(phase + pos)
        }
    }
}

/// `#rrggbb` rotated to `t` in `[0, 1]` (`<rainbow>`).
fn rainbow_color(t: f32) -> String {
    let h = (t.rem_euclid(1.0) * 360.0).rem_euclid(360.0);
    let c = 1.0f32;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 / 60 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let f = |v: f32| (v * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", f(r), f(g), f(b))
}

fn utf8_char_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

fn unquote_mm_arg(raw: &str) -> String {
    let s = raw.trim();
    let Some(quote) = s.chars().next().filter(|&c| c == '\'' || c == '"') else {
        return s.to_string();
    };
    if s.len() < 2 || !s.ends_with(quote) {
        return s.to_string();
    }
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                if next == quote || next == '\\' {
                    out.push(next);
                } else {
                    out.push('\\');
                    out.push(next);
                }
                continue;
            }
        }
        out.push(ch);
    }
    out
}

fn write_mm_segment_json(out: &mut String, seg: &MmSegment) {
    out.push_str("{\"text\":");
    json_string(out, &seg.text);
    if let Some(ref c) = seg.style.color {
        out.push_str(",\"color\":");
        json_string(out, c);
    }
    for (flag, key) in [
        (seg.style.bold, "bold"),
        (seg.style.italic, "italic"),
        (seg.style.underlined, "underlined"),
        (seg.style.strikethrough, "strikethrough"),
        (seg.style.obfuscated, "obfuscated"),
    ] {
        if let Some(v) = flag {
            out.push_str(",\"");
            out.push_str(key);
            out.push_str(if v { "\":true" } else { "\":false" });
        }
    }
    if let Some(ref click) = seg.style.click {
        out.push_str(",\"click_event\":{");
        match click {
            MmClick::RunCommand(cmd) => {
                out.push_str("\"action\":\"run_command\",\"command\":");
                json_string(out, cmd);
            }
            MmClick::SuggestCommand(cmd) => {
                out.push_str("\"action\":\"suggest_command\",\"command\":");
                json_string(out, cmd);
            }
            MmClick::OpenUrl(url) => {
                out.push_str("\"action\":\"open_url\",\"url\":");
                json_string(out, url);
            }
            MmClick::CopyToClipboard(val) => {
                out.push_str("\"action\":\"copy_to_clipboard\",\"value\":");
                json_string(out, val);
            }
            MmClick::ChangePage(page) => {
                out.push_str("\"action\":\"change_page\",\"page\":");
                out.push_str(&page.to_string());
            }
        }
        out.push('}');
    }
    if let Some(ref hover) = seg.style.hover {
        match hover {
            MmHover::ShowTextJson(val_json) => {
                out.push_str(",\"hover_event\":{\"action\":\"show_text\",\"value\":");
                out.push_str(val_json);
                out.push('}');
            }
        }
    }
    out.push('}');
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
        let tail = j.split("\"text\":\" red only\"").nth(1).unwrap_or("");
        assert!(tail.contains("\"color\":\"red\""), "red survives </bold>: {j}");
        assert!(!tail.contains("\"bold\":true"), "bold cleared after </bold>: {j}");
    }

    #[test]
    fn close_clears_the_color() {
        let j = minimessage_to_json("<red>x</red>y");
        assert!(j.contains("\"text\":\"y\""), "{j}");
        let tail = j.rsplit("\"text\":\"y\"").next().unwrap_or("");
        assert!(!tail.contains("\"color\""), "the closed tag left no color: {j}");
    }

    #[test]
    fn nested_colors_restore_outer_color_on_close() {
        let j = minimessage_to_json("<gold>[<red>WARN</red>]</gold>");
        assert!(j.contains("{\"text\":\"[\",\"color\":\"gold\"}"), "{j}");
        assert!(j.contains("{\"text\":\"WARN\",\"color\":\"red\"}"), "{j}");
        assert!(j.contains("{\"text\":\"]\",\"color\":\"gold\"}"), "{j}");
    }

    #[test]
    fn hex_and_color_tags_are_supported_and_nested() {
        let j = minimessage_to_json("<#31B0E6>Outer <color:#FF5500>Inner</color> Back</#31B0E6>");
        assert!(j.contains("{\"text\":\"Outer \",\"color\":\"#31b0e6\"}"), "{j}");
        assert!(j.contains("{\"text\":\"Inner\",\"color\":\"#ff5500\"}"), "{j}");
        assert!(j.contains("{\"text\":\" Back\",\"color\":\"#31b0e6\"}"), "{j}");

        let named = minimessage_to_json("<color:aqua>Hi</color>");
        assert_eq!(named, "{\"text\":\"Hi\",\"color\":\"aqua\"}");
    }

    #[test]
    fn unknown_tags_and_placeholders_are_preserved_literally() {
        assert_eq!(
            minimessage_to_json("<red>Usage: /tp <player> <world></red>"),
            "{\"text\":\"Usage: /tp <player> <world>\",\"color\":\"red\"}"
        );
        assert_eq!(
            minimessage_to_json("Usage: /axiom <status|reload|debug <player>>"),
            "{\"text\":\"Usage: /axiom <status|reload|debug <player>>\"}"
        );
        assert_eq!(
            minimessage_to_json("<yellow>Mode <status|reload|clear></yellow>"),
            "{\"text\":\"Mode <status|reload|clear>\",\"color\":\"yellow\"}"
        );
        assert_eq!(
            minimessage_to_json("1 < 2 and <green>ok</green>"),
            "{\"text\":\"\",\"extra\":[{\"text\":\"1 < 2 and \"},{\"text\":\"ok\",\"color\":\"green\"}]}"
        );
        assert_eq!(
            minimessage_to_json("keep </unknown> tag"),
            "{\"text\":\"keep </unknown> tag\"}"
        );
    }

    #[test]
    fn negated_decorations_emit_false() {
        let j = minimessage_to_json("<!italic><!bold><!underlined><!strikethrough><!obfuscated>Item");
        assert!(j.contains("\"italic\":false"), "{j}");
        assert!(j.contains("\"bold\":false"), "{j}");
        assert!(j.contains("\"underlined\":false"), "{j}");
        assert!(j.contains("\"strikethrough\":false"), "{j}");
        assert!(j.contains("\"obfuscated\":false"), "{j}");

        let short = minimessage_to_json("<!i><!b><!u><!st><!obf>Short");
        assert!(short.contains("\"italic\":false"), "{short}");
        assert!(short.contains("\"bold\":false"), "{short}");
        assert!(short.contains("\"underlined\":false"), "{short}");
        assert!(short.contains("\"strikethrough\":false"), "{short}");
        assert!(short.contains("\"obfuscated\":false"), "{short}");

        let nested = minimessage_to_json("<!italic>A <italic>B</italic> C");
        assert!(nested.contains("{\"text\":\"A \",\"italic\":false}"), "{nested}");
        assert!(nested.contains("{\"text\":\"B\",\"italic\":true}"), "{nested}");
        assert!(nested.contains("{\"text\":\" C\",\"italic\":false}"), "{nested}");
    }

    #[test]
    fn gradient_interpolates_between_two_stops() {
        let j = minimessage_to_json("<gradient:red:blue>abc");
        let colors: Vec<&str> = j.match_indices('#').map(|(i, _)| &j[i..i + 7]).collect();
        assert_eq!(colors.len(), 3, "one color per char: {j}");
        assert_ne!(colors[0], colors[1], "a gradient is not one colour: {j}");
        assert_ne!(colors[1], colors[2], "a gradient progresses: {j}");
    }

    #[test]
    fn closed_gradient_and_rainbow_emit_colors_and_restore_outer_color() {
        let j = minimessage_to_json("<gold>A<gradient:#ff0000:#0000ff>XY</gradient>B</gold>");
        assert!(j.contains("{\"text\":\"A\",\"color\":\"gold\"}"), "{j}");
        assert!(j.contains("{\"text\":\"X\",\"color\":\"#ff0000\"}"), "{j}");
        assert!(j.contains("{\"text\":\"Y\",\"color\":\"#0000ff\"}"), "{j}");
        assert!(j.contains("{\"text\":\"B\",\"color\":\"gold\"}"), "{j}");

        let r = minimessage_to_json("<rainbow>abc</rainbow>!");
        let colors: Vec<&str> = r.match_indices('#').map(|(i, _)| &r[i..i + 7]).collect();
        assert_eq!(colors.len(), 3, "closed rainbow still emits per-char hex: {r}");
        assert_ne!(colors[0], colors[1], "{r}");
        assert!(r.contains("{\"text\":\"!\"}"), "tail after </rainbow> is plain: {r}");
    }

    #[test]
    fn multi_stop_gradient_and_bold_inside_gradient() {
        let j = minimessage_to_json("<gradient:red:green:blue>A<bold>B</bold>C</gradient>");
        assert!(j.contains("\"text\":\"A\",\"color\":\"#ff5555\""), "{j}");
        assert!(j.contains("\"text\":\"B\",\"color\":\"#55ff55\",\"bold\":true"), "{j}");
        assert!(j.contains("\"text\":\"C\",\"color\":\"#5555ff\""), "{j}");
    }

    #[test]
    fn rainbow_produces_distinct_hex_colors() {
        let j = minimessage_to_json("<rainbow>abc");
        let colors: Vec<&str> = j.match_indices('#').map(|(i, _)| &j[i..i + 7]).collect();
        assert_eq!(colors.len(), 3, "rainbow emits hex colours: {j}");
        assert_ne!(colors[0], colors[1], "{j}");
    }

    #[test]
    fn click_and_hover_emit_mc264_snake_case_events() {
        let run = minimessage_to_json("<click:run_command:'/spawn'>go</click>");
        assert!(
            run.contains("\"click_event\":{\"action\":\"run_command\",\"command\":\"/spawn\"}"),
            "{run}"
        );
        let sug = minimessage_to_json("<click:suggest_command:'/msg Steve '>msg</click>");
        assert!(
            sug.contains("\"click_event\":{\"action\":\"suggest_command\",\"command\":\"/msg Steve \"}"),
            "{sug}"
        );
        let url = minimessage_to_json("<click:open_url:'https://beichen.uhce.top'>site</click>");
        assert!(
            url.contains("\"click_event\":{\"action\":\"open_url\",\"url\":\"https://beichen.uhce.top\"}"),
            "{url}"
        );
        let copy = minimessage_to_json("<click:copy_to_clipboard:'1234'>copy</click>");
        assert!(
            copy.contains("\"click_event\":{\"action\":\"copy_to_clipboard\",\"value\":\"1234\"}"),
            "{copy}"
        );
        let hov = minimessage_to_json("<hover:show_text:'<gray>Click to <aqua>TP</aqua></gray>'>[TP]</hover>");
        assert!(
            hov.contains("\"hover_event\":{\"action\":\"show_text\",\"value\":"),
            "{hov}"
        );
        assert!(hov.contains("\"text\":\"Click to \",\"color\":\"gray\""), "{hov}");
        assert!(hov.contains("\"text\":\"TP\",\"color\":\"aqua\""), "{hov}");
    }

    #[test]
    fn a_bare_lt_is_literal() {
        let j = minimessage_to_json("1 < 2");
        assert!(j.contains('1'), "{j}");
    }
}

#[cfg(test)]
mod legacy_tests {
    use super::legacy_to_json;

    #[test]
    fn hash_hex_and_bungee_hex_emit_hex_colors() {
        let j = legacy_to_json("&#31B0E6Hello &fWorld");
        assert_eq!(
            j,
            "{\"text\":\"\",\"extra\":[{\"text\":\"Hello \",\"color\":\"#31b0e6\"},{\"text\":\"World\",\"color\":\"white\"}]}"
        );

        let sec = legacy_to_json("§#00FF88Hi");
        assert_eq!(
            sec,
            "{\"text\":\"\",\"extra\":[{\"text\":\"Hi\",\"color\":\"#00ff88\"}]}"
        );

        let bx = legacy_to_json("&x&3&1&B&0&e&6Hex");
        assert_eq!(
            bx,
            "{\"text\":\"\",\"extra\":[{\"text\":\"Hex\",\"color\":\"#31b0e6\"}]}"
        );

        let sx = legacy_to_json("§x§A§A§B§B§C§CTest");
        assert_eq!(
            sx,
            "{\"text\":\"\",\"extra\":[{\"text\":\"Test\",\"color\":\"#aabbcc\"}]}"
        );
    }

    #[test]
    fn unknown_ampersand_preserves_original_case() {
        assert_eq!(legacy_to_json("AT&T"), "{\"text\":\"AT&T\"}");
        assert_eq!(
            legacy_to_json("&aAT&T"),
            "{\"text\":\"\",\"extra\":[{\"text\":\"AT&T\",\"color\":\"green\"}]}"
        );
        assert_eq!(legacy_to_json("&#12345"), "{\"text\":\"&#12345\"}");
        assert_eq!(legacy_to_json("&X&G&H"), "{\"text\":\"&X&G&H\"}");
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
