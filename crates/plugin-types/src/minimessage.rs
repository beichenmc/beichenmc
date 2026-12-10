//! MiniMessage → [`mc_protocol::text::Text`] parser covering the tag subset
//! used by the bundled kit YAMLs and `lang.yml` (ported template strings).
//!
//! Ports the relevant behavior of `util/TextBuilder.minimessage` (a
//! `MiniMessage.miniMessage().deserialize` call): named colors, `#hex`,
//! decorations (`<b>/<bold>`, `<i>/<em>/<italic>`, `<u>`, `<st>`, `<obf>`),
//! `<newline>`, `<click:run_command:'…'>` / `<click:open_url:'…'>` /
//! `<click:suggest_command:'…'>` / `<click:copy_to_clipboard:'…'>` /
//! `<click:change_page:'…'>`, `<hover:show_text:'…'>` (the hover value is
//! itself MiniMessage), `<lang:key>` (`StandardTags.lang` → a translatable
//! component), `<gradient:a:b[:…]>` (per-codepoint lerp across the
//! tag's literal span — Kyori `Gradient` semantics where the gradient
//! repaints child colors), `<head:name[:hat]>` (player-head `ObjectContents`
//! insertion), and `</>` / `</name>` closing tags. A tag this parser does not
//! know is emitted as **literal text** (`<jugador>` stays `<jugador>`), which
//! is what Adventure MiniMessage does when the tag is absent from the active
//! `TagResolver` (`MiniMessageParser` appends the original tag text for an
//! unresolved tag); player-controlled placeholders are escaped by the caller
//! (`\<`) when they must never open a tag.

use std::borrow::Cow;

use mc_protocol::Identifier;
use mc_protocol::item::ResolvableProfile;
use mc_protocol::text::{ClickEvent, HoverEvent, Style, Text, TextColor, TextContent};

/// Style + open-tag bookkeeping. A copy is pushed for every opening tag;
/// closing tags pop it. `family` lets a closing tag match its opening tag by
/// name (see [`tag_family`]). `gradient` records the span start so the close
/// can repaint the tag body codepoint-by-codepoint.
#[derive(Clone, Default)]
struct Frame {
    style: Style,
    /// Name family of the tag that opened this frame; empty for the root.
    family: Cow<'static, str>,
    /// `(colors, index into root.extra)` recorded by `<gradient:…>`.
    gradient: Option<(Vec<u32>, usize)>,
}

enum TagAction {
    /// Open a nested style frame (the edited clone of the parent).
    Push,
    /// Emit a finished sibling node (`<newline>`, `<head:…>`, `<lang:…>`).
    Emit(Text),
    /// Tag made no observable change (malformed argument, empty `<lang:>`).
    Noop,
}

/// Maximum recursion depth for nested `<hover:show_text:...>` tags.
const MAX_PARSE_DEPTH: usize = 32;

/// Parse a MiniMessage template into a [`Text`].
pub fn parse(input: &str) -> Text {
    parse_depth(input, 0)
}

fn parse_depth(input: &str, depth: usize) -> Text {
    if depth > MAX_PARSE_DEPTH {
        return Text::literal(input.to_string());
    }
    if !input.as_bytes().iter().any(|&b| b == b'<' || b == b'\\') {
        return Text::literal(input);
    }
    let mut root = Text::literal("");
    let mut stack: Vec<Frame> = vec![Frame::default()];
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut lit_start = 0usize;

    while i < bytes.len() {
        // `\<` — MiniMessage's backslash escape (`MiniMessage.miniMessage()
        // .escapeTags` renders a literal `<`). Emit the run so far plus the
        // escaped character as literal text and continue past both.
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'<') {
            let mut node = Text::literal(format!("{}<", &input[lit_start..i]));
            node.style = stack.last().unwrap().style.clone();
            root.extra.push(node);
            i += 2;
            lit_start = i;
            continue;
        }
        if bytes[i] == b'<' {
            // Closing '>' honoring single-quoted regions inside tags
            // (`<hover:show_text:'<white>x'>` contains '>' inside quotes).
            let mut j = i + 1;
            let mut in_quote = false;
            while j < bytes.len() {
                match bytes[j] {
                    b'\'' => in_quote = !in_quote,
                    b'>' if !in_quote => break,
                    _ => {}
                }
                j += 1;
            }
            if j >= bytes.len() {
                i += utf8_len(bytes[i]); // unterminated '<' — literal text
                continue;
            }
            let raw = &input[i + 1..j];
            if raw.is_empty() {
                i += 1;
                continue;
            }
            // Emit the pending literal run under the current frame's style.
            if i > lit_start {
                let mut node = Text::literal(input[lit_start..i].to_string());
                node.style = stack.last().unwrap().style.clone();
                root.extra.push(node);
            }
            if let Some(close) = raw.strip_prefix('/') {
                close_tag(&mut stack, &mut root.extra, close);
            } else {
                let name = tag_name(raw);
                if name.as_ref() == "reset" {
                    // `<reset>` closes every open tag (Kyori).
                    close_to(&mut stack, &mut root.extra, 1);
                } else {
                    let mut child = stack.last().unwrap().clone();
                    // A gradient belongs to the frame that opened it: a child frame
                    // must not repaint its parent's span when the child closes.
                    child.gradient = None;
                    child.family = tag_family_cow(name.as_ref());
                    match apply_tag_to(raw, name.as_ref(), &mut child, root.extra.len(), depth) {
                        TagAction::Push => stack.push(child),
                        TagAction::Emit(node) => root.extra.push(node),
                        TagAction::Noop => {}
                    }
                }
            }
            i = j + 1;
            lit_start = i;
        } else {
            i += utf8_len(bytes[i]); // whole UTF-8 codepoint
        }
    }
    if bytes.len() > lit_start {
        let mut node = Text::literal(input[lit_start..].to_string());
        node.style = stack.last().unwrap().style.clone();
        root.extra.push(node);
    }
    // Frames still open at end of input close implicitly (Kyori), repainting
    // their gradient spans.
    close_to(&mut stack, &mut root.extra, 1);
    root
}

/// `TablistNameService.deserializeLegacy`: `§`-coded text goes through the
/// section serializer, everything else through the ampersand one.
pub fn legacy(input: &str) -> Text {
    if input.contains('§') {
        legacy_section(input)
    } else {
        legacy_ampersand(input)
    }
}

/// Bukkit `&`-coded legacy text (`LegacyComponentSerializer.legacyAmpersand`,
/// the form LuckPerms prefixes/suffixes are stored in) → [`Text`]. Maps
/// `&0`-`&9`/`&a`-`&f` colors, `&k` `&l` `&m` `&n` `&o` decorations, `&#rrggbb`
/// hex shorthand, `&x&r&r&g&g&b&b` Bungee hex, and `&r` (`ChatFormatting.RESET`,
/// clearing colour and decorations). Any other `&?` sequence stays literal.
pub fn legacy_ampersand(input: &str) -> Text {
    legacy_codes(input, '&')
}

/// Bukkit `§`-coded legacy text (`LegacyComponentSerializer.legacySection`)
/// → [`Text`], same code map, hex forms, and `§r` reset as [`legacy_ampersand`].
pub fn legacy_section(input: &str) -> Text {
    legacy_codes(input, '§')
}

/// Parse a Bungee-style expanded hex sequence starting right after `<sigil>x`
/// (i.e. 6 repetitions of `<sigil><hexdigit>`). Returns `(consumed_bytes, hex6)`.
fn parse_bungee_hex(after_x: &str, sigil: char) -> Option<(usize, [u8; 6])> {
    let mut off = 0;
    let mut digits = [0u8; 6];
    let sigil_len = sigil.len_utf8();
    for slot in &mut digits {
        if !after_x[off..].starts_with(sigil) {
            return None;
        }
        off += sigil_len;
        let b = *after_x.as_bytes().get(off)?;
        if !b.is_ascii_hexdigit() {
            return None;
        }
        *slot = b;
        off += 1;
    }
    Some((off, digits))
}

fn legacy_codes(input: &str, sigil: char) -> Text {
    let has_mm = input.as_bytes().iter().any(|&b| b == b'<' || b == b'\\');
    if !has_mm {
        if !input.contains(sigil) {
            return Text::literal(input);
        }
        return legacy_codes_direct(input, sigil);
    }
    let mut out = String::with_capacity(input.len() + 16);
    let sigil_len = sigil.len_utf8();
    let mut i = 0;
    while let Some(c) = input[i..].chars().next() {
        if c == sigil {
            let after = &input[i + sigil_len..];
            // `&#rrggbb` / `§#rrggbb` shorthand hex color.
            if let Some(hex) = after.strip_prefix('#').and_then(|s| s.get(..6))
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                out.push_str("<#");
                out.push_str(hex);
                out.push('>');
                i += sigil_len + 1 + 6;
                continue;
            }
            if let Some(code) = after.chars().next() {
                let lower = code.to_ascii_lowercase();
                // `&x&r&r&g&g&b&b` / `§x§r§r§g§g§b§b` Bungee hex color.
                if lower == 'x'
                    && let Some((consumed, digits)) = parse_bungee_hex(&after[1..], sigil)
                {
                    out.push_str("<#");
                    if let Ok(hex) = std::str::from_utf8(&digits) {
                        out.push_str(hex);
                    }
                    out.push('>');
                    i += sigil_len + 1 + consumed;
                    continue;
                }
                if lower == 'r' {
                    // `ChatFormatting.RESET` → `Style.default()`: no colour, no
                    // decoration (`crates/server/src/chat.rs:186`). `<reset>`
                    // closes every open frame, which is the tag-level equivalent.
                    out.push_str("<reset>");
                    i += sigil_len + code.len_utf8();
                    continue;
                }
                if let Some(tag) = legacy_tag(lower) {
                    out.push_str(tag);
                    i += sigil_len + code.len_utf8();
                    continue;
                }
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    parse(&out)
}

/// Direct 1-pass legacy code parser avoiding intermediate MiniMessage string construction
/// and `Frame` stack allocation when input contains no MiniMessage delimiters (`<`/`\`).
fn legacy_codes_direct(input: &str, sigil: char) -> Text {
    let mut root = Text::literal("");
    let mut style = Style::default();
    let sigil_len = sigil.len_utf8();
    let mut i = 0usize;
    let mut lit_start = 0usize;

    while let Some(c) = input[i..].chars().next() {
        if c == sigil {
            let after = &input[i + sigil_len..];
            // `&#rrggbb` / `§#rrggbb` shorthand hex color.
            if let Some(hex) = after.strip_prefix('#').and_then(|s| s.get(..6))
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                && let Ok(rgb) = u32::from_str_radix(hex, 16)
            {
                if i > lit_start {
                    let mut node = Text::literal(&input[lit_start..i]);
                    node.style = style.clone();
                    root.extra.push(node);
                }
                style.color = Some(TextColor::rgb(rgb));
                i += sigil_len + 1 + 6;
                lit_start = i;
                continue;
            }
            if let Some(code) = after.chars().next() {
                let lower = code.to_ascii_lowercase();
                // `&x&r&r&g&g&b&b` / `§x§r§r§g§g§b§b` Bungee hex color.
                if lower == 'x'
                    && let Some((consumed, digits)) = parse_bungee_hex(&after[1..], sigil)
                    && let Ok(hex) = std::str::from_utf8(&digits)
                    && let Ok(rgb) = u32::from_str_radix(hex, 16)
                {
                    if i > lit_start {
                        let mut node = Text::literal(&input[lit_start..i]);
                        node.style = style.clone();
                        root.extra.push(node);
                    }
                    style.color = Some(TextColor::rgb(rgb));
                    i += sigil_len + 1 + consumed;
                    lit_start = i;
                    continue;
                }
                if lower == 'r' {
                    if i > lit_start {
                        let mut node = Text::literal(&input[lit_start..i]);
                        node.style = style.clone();
                        root.extra.push(node);
                    }
                    style = Style::default();
                    i += sigil_len + code.len_utf8();
                    lit_start = i;
                    continue;
                }
                if let Some(applied) = apply_legacy_style(&mut style, lower, i > lit_start) {
                    if let Some(prev_style) = applied {
                        let mut node = Text::literal(&input[lit_start..i]);
                        node.style = prev_style;
                        root.extra.push(node);
                    }
                    i += sigil_len + code.len_utf8();
                    lit_start = i;
                    continue;
                }
            }
        }
        i += c.len_utf8();
    }
    if input.len() > lit_start {
        if root.extra.is_empty() && style == Style::default() {
            return Text::literal(&input[lit_start..]);
        }
        let mut node = Text::literal(&input[lit_start..]);
        node.style = style;
        root.extra.push(node);
    }
    root
}

/// Apply one single-char legacy code (`0-9a-fk-o`) to `style`, returning `Some(Some(prev_style))`
/// when `need_prev` is true and the code matched, `Some(None)` when it matched without needing
/// `prev_style`, or `None` for an unknown code.
#[inline]
fn apply_legacy_style(style: &mut Style, code: char, need_prev: bool) -> Option<Option<Style>> {
    let color = match code {
        '0'..='9' | 'a'..='f' => {
            let idx = code.to_digit(16).unwrap() as usize;
            let (name, rgb) = mc_protocol::text::LEGACY_COLORS[idx];
            Some(TextColor::Named(name, rgb))
        }
        _ => None,
    };
    if let Some(c) = color {
        let prev = need_prev.then(|| style.clone());
        style.color = Some(c);
        return Some(prev);
    }
    match code {
        'k' => {
            let prev = need_prev.then(|| style.clone());
            style.obfuscated = Some(true);
            Some(prev)
        }
        'l' => {
            let prev = need_prev.then(|| style.clone());
            style.bold = Some(true);
            Some(prev)
        }
        'm' => {
            let prev = need_prev.then(|| style.clone());
            style.strikethrough = Some(true);
            Some(prev)
        }
        'n' => {
            let prev = need_prev.then(|| style.clone());
            style.underlined = Some(true);
            Some(prev)
        }
        'o' => {
            let prev = need_prev.then(|| style.clone());
            style.italic = Some(true);
            Some(prev)
        }
        _ => None,
    }
}

fn legacy_tag(code: char) -> Option<&'static str> {
    Some(match code {
        '0' => "<black>",
        '1' => "<dark_blue>",
        '2' => "<dark_green>",
        '3' => "<dark_aqua>",
        '4' => "<dark_red>",
        '5' => "<dark_purple>",
        '6' => "<gold>",
        '7' => "<gray>",
        '8' => "<dark_gray>",
        '9' => "<blue>",
        'a' => "<green>",
        'b' => "<aqua>",
        'c' => "<red>",
        'd' => "<light_purple>",
        'e' => "<yellow>",
        'f' => "<white>",
        'k' => "<obf>",
        'l' => "<b>",
        'm' => "<st>",
        'n' => "<u>",
        'o' => "<i>",
        _ => return None,
    })
}

fn utf8_len(b: u8) -> usize {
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

/// Apply the tag to `child` (already a clone of the open frame).
/// `sibling_len` = current length of `root.extra` — the gradient span start.
fn apply_tag_to(
    raw: &str,
    name: &str,
    child: &mut Frame,
    sibling_len: usize,
    depth: usize,
) -> TagAction {
    // Only the tag NAME is lower-cased (MiniMessage matches names
    // case-insensitively); the arguments keep their exact case, because
    // `<lang:block.minecraft.diamond_ore>` passes the key through to
    // `Component.translatable` verbatim (`TranslatableTag`, Adventure).
    let rest = raw.split_once(':').map(|(_, r)| r);
    match name {
        // 16 named colors.
        n @ ("black" | "dark_blue" | "dark_green" | "dark_aqua" | "dark_red" | "dark_purple"
        | "gold" | "gray" | "dark_gray" | "blue" | "green" | "aqua" | "red"
        | "light_purple" | "yellow" | "white") => {
            if let Some(c) = TextColor::named(match n {
                "black" => "black",
                "dark_blue" => "dark_blue",
                "dark_green" => "dark_green",
                "dark_aqua" => "dark_aqua",
                "dark_red" => "dark_red",
                "dark_purple" => "dark_purple",
                "gold" => "gold",
                "gray" => "gray",
                "dark_gray" => "dark_gray",
                "blue" => "blue",
                "green" => "green",
                "aqua" => "aqua",
                "red" => "red",
                "light_purple" => "light_purple",
                "yellow" => "yellow",
                _ => "white",
            }) {
                child.style.color = Some(c);
            }
            TagAction::Push
        }
        "b" | "bold" => {
            child.style.bold = Some(true);
            TagAction::Push
        }
        "i" | "em" | "italic" => {
            child.style.italic = Some(true);
            TagAction::Push
        }
        "u" | "underlined" => {
            child.style.underlined = Some(true);
            TagAction::Push
        }
        "st" | "strikethrough" => {
            child.style.strikethrough = Some(true);
            TagAction::Push
        }
        "obf" | "obfuscated" => {
            child.style.obfuscated = Some(true);
            TagAction::Push
        }
        "newline" | "br" => TagAction::Emit(Text::literal("\n")),
        "gradient" => {
            if let Some(r) = rest {
                if let Some(colors) = parse_gradient_colors(r) {
                    // The span takes the gradient: text under it has no colour
                    // of its own unless an inner colour tag sets one.
                    child.style.color = None;
                    child.gradient = Some((colors, sibling_len));
                }
            }
            TagAction::Push
        }
        "click" => {
            if let Some(r) = rest {
                let mut parts = r.splitn(2, ':');
                let action = parts.next().unwrap_or("");
                let arg = unquote(parts.next().unwrap_or(""));
                match action {
                    "run_command" => child.style.click_event = Some(ClickEvent::RunCommand(arg)),
                    "suggest_command" => {
                        child.style.click_event = Some(ClickEvent::SuggestCommand(arg))
                    }
                    "open_url" => child.style.click_event = Some(ClickEvent::OpenUrl(arg)),
                    "copy_to_clipboard" => {
                        child.style.click_event = Some(ClickEvent::CopyToClipboard(arg))
                    }
                    "change_page" => {
                        if let Ok(p) = arg.parse() {
                            child.style.click_event = Some(ClickEvent::ChangePage(p));
                        }
                    }
                    _ => {}
                }
            }
            TagAction::Push
        }
        "hover" => {
            if let Some(r) = rest {
                let mut parts = r.splitn(2, ':');
                let action = parts.next().unwrap_or("");
                let arg = unquote(parts.next().unwrap_or(""));
                if action == "show_text" {
                    let parsed = if depth >= MAX_PARSE_DEPTH {
                        Text::literal(arg)
                    } else {
                        parse_depth(&arg, depth + 1)
                    };
                    child.style.hover_event = Some(HoverEvent::ShowText(Box::new(parsed)));
                }
            }
            TagAction::Push
        }
        "sprite" => {
            // `<sprite[:atlas]:sprite>` — vanilla 1.21.9+ `AtlasSprite`
            // object contents (`AtlasSprite`). Adventure's tag spec:
            // `<sprite[:atlas]:sprite>` with the atlas defaulting to
            // `minecraft:blocks` (docs.papermc.io/adventure/minimessage/format/).
            match rest {
                Some(r) => match parse_sprite_tag(r) {
                    Some((atlas, sprite)) => TagAction::Emit(atlas_sprite(atlas, sprite)),
                    None => TagAction::Noop,
                },
                None => TagAction::Noop,
            }
        }
        "shadow" | "!shadow" => {
            // `<shadow:<color>[:<alpha>]>` / `<!shadow>` — `Style.shadow_color`
            // as a packed ARGB int (`Style` `shadow_color` field;
            // Adventure `ShadowColorTag`: named/`#RRGGBB` color plus an alpha
            // that defaults to 0.25 (`(int) (alpha * 0xff)`), while `#RRGGBBAA`
            // carries its own alpha; `<!shadow>` is `shadow_color = 0`).
            let argb = if name == "!shadow" {
                Some(0)
            } else {
                rest.and_then(parse_shadow_tag)
            };
            match argb {
                Some(v) => {
                    child.style.shadow_color = Some(v as i32);
                    TagAction::Push
                }
                None => TagAction::Noop,
            }
        }
        "head" => {
            // `<head:name[:hat]>` — player-head sprite (ObjectContents).
            match rest {
                Some(r) => {
                    let mut parts = r.splitn(2, ':');
                    let pname = unquote(parts.next().unwrap_or(""));
                    let hat = parts
                        .next()
                        .map(|v| v == "true" || v == "1")
                        .unwrap_or(false);
                    if pname.is_empty() {
                        TagAction::Noop
                    } else {
                        TagAction::Emit(head_sprite(&pname, hat))
                    }
                }
                None => TagAction::Noop,
            }
        }
        "lang" => {
            // `<lang:block.minecraft.diamond_ore>` — `StandardTags.lang`
            // (`TranslatableTag`): the argument is a translation key passed
            // unchanged to `Component.translatable`, so it keeps its case
            // (`TranslatableTag`, Adventure).
            match rest {
                Some(r) => TagAction::Emit(Text::translatable(unquote(r))),
                None => TagAction::Noop,
            }
        }
        _ => {
            // `<#rrggbb>` shorthand; `<color:red>` / `<c:#rrggbb>` — the Kyori
            // `color` tag (closed by `</color>` / `</c>`, see `tag_family`).
            if matches!(name, "color" | "c" | "colour") {
                if let Some(c) = rest.and_then(TextColor::parse) {
                    child.style.color = Some(c);
                    return TagAction::Push;
                }
            }
            if let Some(hex) = raw.strip_prefix('#') {
                if let Ok(v) = u32::from_str_radix(hex, 16) {
                    if v <= 0xffffff {
                        child.style.color = Some(TextColor::rgb(v));
                        return TagAction::Push;
                    }
                }
            }
            // Unknown tag: Adventure MiniMessage leaves a tag the active
            // `TagResolver` does not know as **literal text** —
            // `MiniMessageParser` appends the original `<…>` for the
            // unresolved name (`docs.papermc.io/adventure/minimessage/format/`,
            // "unknown tags"; `MiniMessageParser`). An unsubstituted
            // `<jugador>` therefore reaches the player instead of vanishing,
            // exactly as Java prints its `commands.*.usage` strings.
            TagAction::Emit(Text::literal(format!("<{raw}>")))
        }
    }
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// `<sprite[:atlas]:sprite>` arguments — Adventure splits on the first colon
/// when two keys are present, so an explicit atlas is `namespace:path` and the
/// sprite follows. Returns `(atlas, sprite)`.
fn parse_sprite_tag(rest: &str) -> Option<(Option<Identifier>, Identifier)> {
    // Split on colons that are NOT inside a quoted region, so
    // `"minecraft:items":"minecraft:item/clock_00"` keeps its two key parts.
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in rest.chars() {
        match (quote, ch) {
            (None, '\'' | '"') => {
                quote = Some(ch);
                cur.push(ch);
            }
            (Some(q), c) if c == q => {
                quote = None;
                cur.push(c);
            }
            (None, ':') => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    parts.push(cur);
    match parts.len() {
        // `<sprite:sprite>` — default atlas (`minecraft:blocks`).
        1 => Some((None, unquote(&parts[0]).parse().ok()?)),
        // `<sprite:atlas:sprite>`.
        2 => Some((
            Some(unquote(&parts[0]).parse().ok()?),
            unquote(&parts[1]).parse().ok()?,
        )),
        _ => None,
    }
}

/// `<shadow:<color>[:<alpha>]>` → packed ARGB (`0xAARRGGBB`, `ARGB.color`).
/// Default alpha 0.25, `#RRGGBBAA` keeps its own alpha.
fn parse_shadow_tag(rest: &str) -> Option<u32> {
    let mut parts = rest.split(':');
    let color = unquote(parts.next()?);
    let alpha = match parts.next() {
        Some(a) => unquote(a).parse::<f32>().ok()?,
        None => 0.25,
    };
    let (rgb, alpha_byte) = if let Some(hex) = color.strip_prefix('#') {
        match hex.len() {
            8 => {
                let v = u32::from_str_radix(hex, 16).ok()?;
                ((v >> 8) & 0xffffff, (v & 0xff) as u32)
            }
            6 => {
                let v = u32::from_str_radix(hex, 16).ok()?;
                (v & 0xffffff, (alpha * 255.0) as u32)
            }
            _ => return None,
        }
    } else {
        let named = TextColor::parse(&color)?;
        (named.value() & 0xffffff, (alpha * 255.0) as u32)
    };
    Some(((alpha_byte & 0xff) << 24) | (rgb & 0xffffff))
}

fn parse_gradient_colors(spec: &str) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for part in spec.split(':') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let rgb = if let Some(hex) = part.strip_prefix('#') {
            u32::from_str_radix(hex, 16).ok()?
        } else {
            TextColor::parse(part)?.value()
        };
        out.push(rgb);
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Pop frames down to `keep` entries, repainting each closed gradient over its
/// span. Innermost first, so an inner gradient keeps its colours when the outer
/// one closes over the same text.
fn close_to(stack: &mut Vec<Frame>, extra: &mut Vec<Text>, keep: usize) {
    while stack.len() > keep {
        if let Some((colors, start)) = stack.pop().unwrap().gradient {
            repaint_gradient(extra, start, &colors);
        }
    }
}

/// `</name>` closes the most recent open frame of that family and every frame
/// opened after it. `</>` closes only the innermost frame. A closing tag with
/// no matching open frame is ignored (Kyori).
fn close_tag(stack: &mut Vec<Frame>, extra: &mut Vec<Text>, close: &str) {
    if close.trim().is_empty() {
        let keep = stack.len().saturating_sub(1).max(1);
        close_to(stack, extra, keep);
        return;
    }
    let name = tag_name(close);
    let family = tag_family(name.as_ref());
    if let Some(k) = (1..stack.len()).rev().find(|&k| stack[k].family.as_ref() == family) {
        close_to(stack, extra, k);
    }
}

/// Lowercased tag name: `<click:run_command:'/x'>` → `click`.
/// Zero-alloc fast path when already lowercase ASCII.
#[inline]
fn tag_name(raw: &str) -> Cow<'_, str> {
    let part = raw.split(':').next().unwrap_or("").trim();
    if part.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(part.to_ascii_lowercase())
    } else {
        Cow::Borrowed(part)
    }
}

/// Name family used to match a closing tag to its opening tag. Aliases share a
/// family (`<b>`/`</bold>`, `<em>`/`</i>`, every colour tag with `</color>`,
/// `</c>` or `</colour>`). Any other name matches only itself.
fn tag_family(name: &str) -> &str {
    match name {
        "b" | "bold" => "bold",
        "i" | "em" | "italic" => "italic",
        "u" | "underlined" => "underlined",
        "st" | "strikethrough" => "strikethrough",
        "obf" | "obfuscated" => "obfuscated",
        "shadow" | "!shadow" => "shadow",
        "color" | "c" | "colour" => "color",
        "black" | "dark_blue" | "dark_green" | "dark_aqua" | "dark_red" | "dark_purple"
        | "gold" | "gray" | "dark_gray" | "blue" | "green" | "aqua" | "red" | "light_purple"
        | "yellow" | "white" => "color",
        other if other.starts_with('#') => "color",
        other => other,
    }
}

/// Static-borrowed tag family for `Frame.family`, avoiding per-tag heap allocation
/// for all standard MiniMessage tags.
#[inline]
fn tag_family_cow(name: &str) -> Cow<'static, str> {
    match name {
        "b" | "bold" => Cow::Borrowed("bold"),
        "i" | "em" | "italic" => Cow::Borrowed("italic"),
        "u" | "underlined" => Cow::Borrowed("underlined"),
        "st" | "strikethrough" => Cow::Borrowed("strikethrough"),
        "obf" | "obfuscated" => Cow::Borrowed("obfuscated"),
        "shadow" | "!shadow" => Cow::Borrowed("shadow"),
        "color" | "c" | "colour" => Cow::Borrowed("color"),
        "black" | "dark_blue" | "dark_green" | "dark_aqua" | "dark_red" | "dark_purple"
        | "gold" | "gray" | "dark_gray" | "blue" | "green" | "aqua" | "red" | "light_purple"
        | "yellow" | "white" => Cow::Borrowed("color"),
        "gradient" => Cow::Borrowed("gradient"),
        "click" => Cow::Borrowed("click"),
        "hover" => Cow::Borrowed("hover"),
        other if other.starts_with('#') => Cow::Borrowed("color"),
        other => Cow::Owned(other.to_owned()),
    }
}

/// Repaint `extra[start..]` codepoints with a left-to-right lerp over
/// `colors`, splitting literal runs into per-codepoint siblings so each
/// character gets its exact gradient color. Only text without a colour of its
/// own is repainted: a colour tag inside the span wins for its text, as in
/// Kyori. Nested style (bold, click) is preserved.
fn repaint_gradient(extra: &mut Vec<Text>, start: usize, colors: &[u32]) {
    if colors.is_empty() || start >= extra.len() {
        return;
    }
    let total: usize = extra[start..].iter().map(content_text_len).sum();
    if total == 0 {
        return;
    }
    let denom = (total.saturating_sub(1)).max(1) as f32;
    let mut offset = 0usize;
    let tail: Vec<Text> = extra.split_off(start);
    for run in tail {
        let n = content_text_len(&run);
        if n == 0 {
            extra.push(run);
            continue;
        }
        let own_color = run.style.color.is_some();
        match &run.content {
            TextContent::Text(s) if !own_color && s.chars().count() > 1 => {
                let base_style = run.style.clone();
                for (idx, ch) in s.chars().enumerate() {
                    let t = (offset + idx) as f32 / denom;
                    let mut node = Text::literal(ch.to_string());
                    node.style = base_style.clone();
                    node.style.color = Some(TextColor::rgb(lerp_gradient(colors, t)));
                    extra.push(node);
                }
            }
            _ => {
                let mut r = run;
                if !own_color {
                    r.style.color =
                        Some(TextColor::rgb(lerp_gradient(colors, offset as f32 / denom)));
                }
                // Still repaint nested children so deeper literals gradient too.
                repaint_gradient(&mut r.extra, 0, colors);
                extra.push(r);
            }
        }
        offset += n;
    }
}

fn content_text_len(t: &Text) -> usize {
    let mut n = match &t.content {
        TextContent::Text(s) => s.chars().count(),
        _ => 0,
    };
    for e in &t.extra {
        n += content_text_len(e);
    }
    n
}

fn lerp_gradient(colors: &[u32], t: f32) -> u32 {
    if colors.len() == 1 {
        return colors[0];
    }
    let t = t.clamp(0.0, 1.0);
    let pos = t * (colors.len() - 1) as f32;
    let i = pos.floor() as usize;
    let f = pos - i as f32;
    let a = colors[i.min(colors.len() - 1)];
    let b = colors[(i + 1).min(colors.len() - 1)];
    let ar = (a >> 16) & 0xff;
    let ag = (a >> 8) & 0xff;
    let ab = a & 0xff;
    let br = (b >> 16) & 0xff;
    let bg = (b >> 8) & 0xff;
    let bb = b & 0xff;
    let mix = |x: u32, y: u32| (x as f32 + (y as f32 - x as f32) * f).round() as u32;
    (mix(ar, br) << 16) | (mix(ag, bg) << 8) | mix(ab, bb)
}

/// Player-head `ObjectContents` for `<head:name:hat>` — the sprite rendered by
/// the stats sidebar entry (`score.stats_entry`) and the UHC teammate rows.
/// Vanilla `PlayerSprite` (`{player: <ResolvableProfile>, hat}`,
/// `vanilla-reference`).
pub fn head_sprite(name: &str, hat: bool) -> Text {
    Text {
        content: TextContent::ObjectPlayer {
            player: Box::new(ResolvableProfile::named(name)),
            hat,
            fallback: None,
        },
        ..Default::default()
    }
}

/// Atlas-sprite `ObjectContents` for `<sprite[:atlas]:sprite>` — the vanilla
/// 1.21.9 item/gui icons (`{atlas: "minecraft:items", sprite: "minecraft:item/clock_00"}`,
/// `AtlasSprite`; `atlas` omits the default `minecraft:blocks`).
pub fn atlas_sprite(atlas: Option<Identifier>, sprite: Identifier) -> Text {
    Text {
        content: TextContent::ObjectSprite {
            atlas: atlas.unwrap_or_else(mc_protocol::text::default_atlas),
            sprite,
            fallback: None,
        },
        ..Default::default()
    }
}

/// Escape MiniMessage tag delimiters (`<`) in untrusted placeholder values so
/// interpolated strings cannot inject `<click:...>` / `<hover:...>` tags.
pub fn escape_tags(value: &str) -> String {
    if !value.contains('<') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        if ch == '<' {
            out.push_str("\\<");
        } else {
            out.push(ch);
        }
    }
    out
}

/// Substitute `%key%` placeholders (escaping MiniMessage tags in values) then parse.
pub fn parse_with(template: &str, vars: &[(&str, &str)]) -> Text {
    let mut s = template.to_string();
    for (k, v) in vars {
        let escaped = escape_tags(v);
        s = s.replace(&format!("%{k}%"), &escaped);
    }
    parse(&s)
}

/// Flatten a [`Text`] tree to its literal contents (object contents render as
/// `<head>`; used by tests and plain-text fallbacks).
pub fn flatten(t: &Text) -> String {
    let mut s = String::new();
    flatten_into(t, &mut s);
    s
}
fn flatten_into(t: &Text, out: &mut String) {
    match &t.content {
        TextContent::Text(s) => out.push_str(s),
        TextContent::ObjectPlayer { .. } => out.push_str("<head>"),
        // Atlas sprites are decorative icons; the label after them is the text.
        TextContent::ObjectSprite { .. } => {}
        _ => {}
    }
    for e in &t.extra {
        flatten_into(e, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_collapses() {
        assert_eq!(flatten(&parse("hello")), "hello");
    }

    #[test]
    fn colored_bold_runs() {
        let t = parse("<red><b>AB</b></red> c");
        assert_eq!(flatten(&t), "AB c");
        assert_eq!(
            t.extra[0].style.color,
            Some(TextColor::named("red").unwrap())
        );
        assert_eq!(t.extra[0].style.bold, Some(true));
        assert!(
            matches!(&t.extra[1].content, mc_protocol::text::TextContent::Text(s) if s == " c")
        );
    }

    #[test]
    fn newline_and_click() {
        let t = parse("<a><click:run_command:'/meetups vote 1'>x</click><newline>tail");
        assert!(flatten(&t).contains("x\ntail"));
        let runs: Vec<&Text> = t
            .extra
            .iter()
            .filter(|r| matches!(r.style.click_event, Some(ClickEvent::RunCommand(_))))
            .collect();
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0].style.click_event,
            Some(ClickEvent::RunCommand("/meetups vote 1".into()))
        );
    }

    #[test]
    fn hover_show_text_parses_inner_minimessage() {
        let t = parse("<hover:show_text:'<white>hint'>H");
        let node = &t.extra[0];
        match &node.style.hover_event {
            Some(HoverEvent::ShowText(inner)) => assert_eq!(flatten(inner), "hint"),
            other => panic!("bad hover {other:?}"),
        }
    }

    #[test]
    fn gradient_repaints_per_codepoint() {
        let t = parse("<gradient:#FF0000:#0000FF>abc</gradient>");
        let colors = collect_colors(&t);
        assert_eq!(colors.len(), 3);
        assert_eq!(colors[0], 0xFF0000);
        assert_eq!(colors[2], 0x0000FF);
        assert!(colors[1] != colors[0] && colors[1] != colors[2]);
        assert_eq!(flatten(&t), "abc");
    }

    #[test]
    fn gradient_unclosed_repaints_to_end() {
        let t = parse("<gradient:gold:yellow>x<b>UHC Meetups");
        assert_eq!(flatten(&t), "xUHC Meetups");
        assert_eq!(collect_colors(&t).len(), 12);
    }

    fn collect_colors(t: &Text) -> Vec<u32> {
        let mut out = Vec::new();
        fn walk(t: &Text, out: &mut Vec<u32>) {
            if let Some(c) = t.style.color {
                out.push(c.value());
            }
            for e in &t.extra {
                walk(e, out);
            }
        }
        walk(t, &mut out);
        out
    }

    #[test]
    fn unicode_survives() {
        let t = parse("<red>¡Oé⚔➜❤");
        assert_eq!(flatten(&t), "¡Oé⚔➜❤");
    }

    /// An unknown tag is literal text, as in Adventure MiniMessage
    /// (`MiniMessageParser` keeps the original `<…>` for a tag the
    /// `TagResolver` does not know). A `%x%` placeholder is still substituted
    /// by the caller before parsing.
    #[test]
    fn unknown_tag_stays_literal() {
        assert_eq!(flatten(&parse("<jugador>")), "<jugador>");
        assert_eq!(flatten(&parse_with("hi %x%", &[("x", "bob")])), "hi bob");
    }

    /// `<lang:key>` is a translatable component and its key keeps its case
    /// (`TranslatableTag` passes it to `Component.translatable` verbatim).
    #[test]
    fn lang_tag_emits_translatable_with_case_intact() {
        let t = parse("<lang:block.minecraft.stone>");
        match &t.extra[0].content {
            TextContent::Translatable { key, .. } => {
                assert_eq!(key, "block.minecraft.stone");
            }
            other => panic!("bad content {other:?}"),
        }
        // Case is significant for a translation key.
        match &parse("<lang:MyPlugin.Messages.Welcome>").extra[0].content {
            TextContent::Translatable { key, .. } => assert_eq!(key, "MyPlugin.Messages.Welcome"),
            other => panic!("bad content {other:?}"),
        }
    }

    /// `<head:PlayerName>` keeps the argument's case (F-7); the head sprite's
    /// profile name is the exact string.
    #[test]
    fn tag_arguments_keep_their_case() {
        let t = parse("<head:PlayerName>");
        match &t.extra[0].content {
            TextContent::ObjectPlayer { player, .. } => {
                let mc_protocol::item::ProfileOrPartial::Partial(partial) = &player.profile else {
                    panic!("named head decodes as a partial profile");
                };
                assert_eq!(partial.name.as_deref(), Some("PlayerName"));
            }
            other => panic!("bad content {other:?}"),
        }
    }

    /// `&r` is `ChatFormatting.RESET`: it clears the colour and the
    /// decorations opened before it (`crates/server/src/chat.rs:181-194`), so
    /// `Y` after `&l&cX&r` is neither red nor bold.
    #[test]
    fn legacy_reset_clears_decorations() {
        let t = legacy_ampersand("&l&cX&rY");
        let [x, y] = t.extra.as_slice() else {
            panic!("two runs: {t:?}")
        };
        assert_eq!(x.style.bold, Some(true));
        assert_eq!(x.style.color, Some(TextColor::named("red").unwrap()));
        assert_eq!(y.style.bold, None, "`&r` clears bold");
        assert_eq!(y.style.color, None, "`&r` clears the colour too");
        assert_eq!(flatten(&t), "XY");
        // The section form behaves the same.
        let t = legacy_section("§l§cX§rY");
        assert_eq!(t.extra[1].style.bold, None);
        assert_eq!(t.extra[1].style.color, None);
    }

    #[test]
    fn head_sprite_emits_object_contents() {
        let t = parse("<head:steve:true>");
        match &t.extra[0].content {
            TextContent::ObjectPlayer { player, hat, .. } => {
                let mc_protocol::item::ProfileOrPartial::Partial(partial) = &player.profile else {
                    panic!("named head decodes as a partial profile");
                };
                assert_eq!(partial.name.as_deref(), Some("steve"));
                assert!(*hat);
            }
            other => panic!("bad content {other:?}"),
        }
    }

    #[test]
    fn bundled_lang_lines_parse() {
        for line in [
            "<gold><b>¡VOTACIONES!</b> <white>Haz clic para votar — cierre en 20s:",
            "<gradient:gold:yellow> ⚔ <b>UHC Meetups",
            "<dark_gray>⚔ <white>a <gray>➜ <white>b <red>10❤",
            "<gray>Mientras esperas, reta: <gold>/duels <jugador>",
            "<b><dark_gray>[<gradient:gold:yellow>UHC Meetups</gradient><dark_gray>]</b> <gray>➤ ",
            "<gray>%i%. <head:%name%:true> <white>%name% <gray>- <yellow>%count%",
        ] {
            let t = parse(line);
            assert!(!flatten(&t).is_empty(), "line failed: {line}");
        }
    }

    #[test]
    fn legacy_dispatches_on_section_sigil() {
        // `TablistNameService.deserializeLegacy`: `§` → section serializer,
        // otherwise the ampersand one.
        let amp = legacy("&c[Admin] ");
        let sec = legacy("§c[Admin] ");
        assert_eq!(flatten(&amp), "[Admin] ");
        assert_eq!(flatten(&sec), "[Admin] ");
        assert_eq!(amp.extra[0].style.color, sec.extra[0].style.color);
        assert_eq!(
            amp.extra[0].style.color,
            Some(TextColor::named("red").unwrap())
        );
        // Section text keeps `&` literal (the ampersand serializer is not used).
        assert_eq!(flatten(&legacy("§cx&lY")), "x&lY");
    }

    #[test]
    fn legacy_parses_hex_shorthand_and_bungee_hex() {
        // LuckPerms ampersand hex suffix (e.g. ` &#FF0000‡`).
        let amp = legacy(" &#FF0000‡");
        assert_eq!(flatten(&amp), " ‡");
        let glyph = amp.extra.iter().find(|c| flatten(c) == "‡").expect("glyph run");
        assert_eq!(glyph.style.color, Some(TextColor::rgb(0xff0000)));

        // Section hex shorthand.
        let sec = legacy("§#00ff88X");
        assert_eq!(flatten(&sec), "X");
        assert_eq!(sec.extra[0].style.color, Some(TextColor::rgb(0x00ff88)));

        // Bungee `&x&R&R&G&G&B&B` and `§x§R§R§G§G§B§B`.
        let bungee_amp = legacy("&x&3&7&C&F&E&C★");
        assert_eq!(flatten(&bungee_amp), "★");
        assert_eq!(bungee_amp.extra[0].style.color, Some(TextColor::rgb(0x37cfec)));

        let bungee_sec = legacy("§x§a§b§c§d§e§f★");
        assert_eq!(flatten(&bungee_sec), "★");
        assert_eq!(bungee_sec.extra[0].style.color, Some(TextColor::rgb(0xabcdef)));

        // Invalid or truncated hex stays literal (valid trailing legacy codes still apply).
        assert_eq!(flatten(&legacy("&#12345")), "&#12345");
        assert_eq!(flatten(&legacy("&#GGGGGG")), "&#GGGGGG");
        assert_eq!(flatten(&legacy("&x&z")), "&x&z");
        let trunc = legacy("&x&1&2&3ok");
        assert_eq!(flatten(&trunc), "&xok");
        assert_eq!(trunc.extra[1].style.color, Some(TextColor::named("dark_aqua").unwrap()));
        // Section mode still leaves `&`-hex literal.
        assert_eq!(flatten(&legacy("§#FF0000A&#00FF00B")), "A&#00FF00B");
    }

    /// The UHC prefix ends its own styles at `</b>`, which also closes the
    /// `<gradient>` and the `<dark_gray>` opened after the bold tag (Kyori:
    /// a closing tag closes every tag opened after its match). The message
    /// after the prefix therefore renders in its own colour, not bold.
    #[test]
    fn uhc_prefix_does_not_bleed_into_message() {
        let prefix = "<b><dark_gray>[<gradient:gold:yellow>UHC<dark_gray>]</b> <gray>➤ ";
        let t = parse(&format!("{prefix}<gray>x"));
        assert_eq!(flatten(&t), "[UHC] ➤ x");
        let uhc: Vec<&Text> = t
            .extra
            .iter()
            .filter(|n| matches!(&n.content, TextContent::Text(s) if matches!(s.as_str(), "U" | "H" | "C")))
            .collect();
        assert_eq!(uhc.len(), 3);
        assert!(
            uhc.iter()
                .all(|n| n.style.bold == Some(true) && n.style.color.is_some())
        );
        assert_ne!(
            uhc[0].style.color, uhc[2].style.color,
            "the gradient spans the prefix"
        );
        let x = t.extra.last().unwrap();
        assert!(matches!(&x.content, TextContent::Text(s) if s == "x"));
        assert_eq!(x.style.color, Some(TextColor::named("gray").unwrap()));
        assert_ne!(x.style.bold, Some(true));
    }

    /// `</b>` closes the bold frame and the `<red>` opened after it; the text
    /// after it is back to the plain style.
    #[test]
    fn closing_tag_closes_its_match_and_later_frames() {
        let t = parse("<b>a<red>b</b>c");
        assert_eq!(flatten(&t), "abc");
        let [a, b, c] = t.extra.as_slice() else {
            panic!("three runs")
        };
        assert_eq!(a.style.bold, Some(true));
        assert_eq!(b.style.bold, Some(true));
        assert_eq!(b.style.color, Some(TextColor::named("red").unwrap()));
        assert_ne!(c.style.bold, Some(true));
        assert_eq!(c.style.color, None);
    }

    /// A closing tag with no open frame of its name is ignored.
    #[test]
    fn unmatched_closing_tag_is_ignored() {
        let t = parse("<b>a</i>b</b>c");
        assert_eq!(flatten(&t), "abc");
        assert_eq!(t.extra[1].style.bold, Some(true));
        assert_ne!(t.extra[2].style.bold, Some(true));
    }

    /// A colour tag inside a gradient that is never closed still wins for its
    /// own text; the text after its close is back under the gradient.
    #[test]
    fn inner_color_overrides_gradient_span() {
        let t = parse("<gradient:#FF0000:#0000FF>a<red>b</red>c</gradient>");
        assert_eq!(flatten(&t), "abc");
        let [a, b, c] = t.extra.as_slice() else {
            panic!("three runs")
        };
        assert_eq!(a.style.color, Some(TextColor::rgb(0xFF0000)));
        assert_eq!(b.style.color, Some(TextColor::named("red").unwrap()));
        assert_eq!(c.style.color, Some(TextColor::rgb(0x0000FF)));
    }

    /// `<reset>` closes every open tag, so the gradient ends there.
    #[test]
    fn reset_closes_all_open_tags() {
        let t = parse("<gradient:gold:yellow><b>X<reset> Y");
        assert_eq!(flatten(&t), "X Y");
        assert_eq!(t.extra[0].style.bold, Some(true));
        let y = t.extra.last().unwrap();
        assert_eq!(y.style.color, None);
        assert_ne!(y.style.bold, Some(true));
    }

    /// `color:`/`c:` open a colour tag that the colour closers match.
    #[test]
    fn color_forms_match_colour_closers() {
        let t = parse("<c:red>a</color>b");
        assert_eq!(flatten(&t), "ab");
        assert_eq!(
            t.extra[0].style.color,
            Some(TextColor::named("red").unwrap())
        );
        assert_eq!(t.extra[1].style.color, None);
        let t = parse("<color:#00FF00>a</c>b");
        assert_eq!(t.extra[0].style.color, Some(TextColor::rgb(0x00FF00)));
        assert_eq!(t.extra[1].style.color, None);
    }
}

#[cfg(test)]
mod tag_tests {
    use super::*;

    /// `<sprite[:atlas]:sprite>` — Adventure spec: the atlas is optional and
    /// defaults to `minecraft:blocks` (docs.papermc.io/adventure/minimessage/format/);
    /// vanilla `AtlasSprite` (`AtlasSprite`) keeps the default out of
    /// the compound.
    #[test]
    fn sprite_tag_emits_atlas_sprite_contents() {
        let t = parse("<sprite:items:item/clock_00>");
        match &t.extra[0].content {
            TextContent::ObjectSprite { atlas, sprite, .. } => {
                assert_eq!(atlas.to_string(), "minecraft:items");
                assert_eq!(sprite.to_string(), "minecraft:item/clock_00");
            }
            other => panic!("bad content {other:?}"),
        }
        // No atlas argument → the default one.
        let t = parse("<sprite:block/bedrock>");
        match &t.extra[0].content {
            TextContent::ObjectSprite { atlas, sprite, .. } => {
                assert_eq!(atlas.to_string(), "minecraft:blocks");
                assert_eq!(sprite.to_string(), "minecraft:block/bedrock");
            }
            other => panic!("bad content {other:?}"),
        }
    }

    /// `<shadow:color[:alpha]>` sets `Style.shadow_color` to a packed ARGB int
    /// (`Style`), default alpha 0.25 (`(int) (0.25 * 0xff)` = 63) and
    /// `#RRGGBBAA` keeps its own alpha. `<!shadow>` disables it (0).
    #[test]
    fn shadow_tag_sets_the_packed_argb_shadow_color() {
        let t = parse("<shadow:#6B3FA0:0.6>x");
        assert_eq!(t.extra[0].style.shadow_color, Some(0x996B3FA0u32 as i32));
        let t = parse("<shadow:#22385E:0.8>x");
        assert_eq!(t.extra[0].style.shadow_color, Some(0xCC22385Eu32 as i32));
        let t = parse("<shadow:#000000>x");
        assert_eq!(
            t.extra[0].style.shadow_color,
            Some(0x3F000000u32 as i32),
            "default alpha 0.25"
        );
        let t = parse("<shadow:#000000FF>x");
        assert_eq!(
            t.extra[0].style.shadow_color,
            Some(0xFF000000u32 as i32),
            "hex alpha wins"
        );
        let t = parse("<shadow:red>x");
        // `NamedTextColor.RED` in the modern palette is #FF5555.
        assert_eq!(t.extra[0].style.shadow_color, Some(0x3FFF5555u32 as i32));
        let t = parse("<!shadow>x");
        assert_eq!(
            t.extra[0].style.shadow_color,
            Some(0),
            "`<!shadow>` = transparent black"
        );
        assert_eq!(
            flatten(&parse("<shadow:#6B3FA0:0.6><b>BeichenMC")),
            "BeichenMC"
        );
    }

    #[test]
    fn parse_with_escapes_injected_tags_and_hover_depth_is_capped() {
        let injected = parse_with(
            "<gray>%msg%</gray>",
            &[("msg", "<click:run_command:'/op evil'>click</click>")],
        );
        fn has_click(t: &Text) -> bool {
            t.style.click_event.is_some() || t.extra.iter().any(has_click)
        }
        assert!(
            !has_click(&injected),
            "placeholder values must not inject click_event tags"
        );

        let mut deep = "leaf".to_string();
        for _ in 0..80 {
            deep = format!("<hover:show_text:{deep}>x</hover>");
        }
        let parsed = parse(&deep);
        fn hover_depth(t: &Text) -> usize {
            let own = match &t.style.hover_event {
                Some(HoverEvent::ShowText(inner)) => 1 + hover_depth(inner),
                _ => 0,
            };
            let child = t.extra.iter().map(hover_depth).max().unwrap_or(0);
            own.max(child)
        }
        assert!(hover_depth(&parsed) <= MAX_PARSE_DEPTH + 1);
    }
}
