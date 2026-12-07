//! Legacy `&`/`§` colour codes as a styled [`Text`] line. Shared by the host
//! (vanilla `TeamMsgCommand` formatting of a team's prefix and suffix) and by
//! the `chat` guest (LuckPerms Chat line formats), so both read one parser.
//!
//! Vanilla anchors: `StringUtil` (`§` is never chat text, enforced
//! by the callers), Bukkit's legacy-code translation (one running style across
//! every segment, a colour code clears the decorations, `&r` clears everything).

use mc_protocol::text::{Style, Text, TextColor, TextContent, LEGACY_COLORS};

/// Which colour codes a piece of text may carry.
#[derive(Clone, Copy)]
pub struct CodeSet {
    /// `&0-9a-fk-or` (and `§`) — `lpc.colorcodes` for the message.
    pub legacy: bool,
    /// `&#rrggbb` — `lpc.rgbcodes` for the message.
    pub rgb: bool,
}

/// Format strings and LuckPerms meta are written by operators, so they are
/// always code-aware.
pub const TRUSTED: CodeSet = CodeSet { legacy: true, rgb: true };

/// One parsed legacy or hex code, applied to a [`Line`] by `apply`.
enum Code {
    /// `&0-9a-f` → `LEGACY_COLORS` index; resets the decorations.
    Colour(usize),
    /// `&#rrggbb`; resets the decorations.
    Rgb(u32),
    /// `&k-o` → one decoration flag, colour kept.
    Decoration(fn(&mut Style)),
    /// `&r`.
    Reset,
}

/// Parse the code at the start of `rest` (which begins with `&` or `§`).
/// Returns the bytes it spans and the code, or `None` when it is not a code.
/// Pure: nothing is applied until the caller has emitted the text before it.
fn parse_code(rest: &str, set: CodeSet) -> Option<(usize, Code)> {
    let mut chars = rest.chars();
    let marker = chars.next()?;
    let code = chars.next()?;
    let mlen = marker.len_utf8();
    if set.rgb && code == '#' {
        let hex = rest.get(mlen + 1..mlen + 7)?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return Some((mlen + 7, Code::Rgb(u32::from_str_radix(hex, 16).ok()?)));
    }
    if set.rgb && code.eq_ignore_ascii_case(&'x') {
        let mut off = mlen + 1;
        let mut digits = [0u8; 6];
        let mut ok = true;
        for slot in &mut digits {
            if !rest[off..].starts_with(marker) {
                ok = false;
                break;
            }
            off += mlen;
            match rest.as_bytes().get(off).copied() {
                Some(b) if b.is_ascii_hexdigit() => {
                    *slot = b;
                    off += 1;
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let hex = std::str::from_utf8(&digits).ok()?;
            return Some((off, Code::Rgb(u32::from_str_radix(hex, 16).ok()?)));
        }
    }
    if !set.legacy {
        return None;
    }
    let parsed = match code.to_ascii_lowercase() {
        c @ ('0'..='9' | 'a'..='f') => Code::Colour(c.to_digit(16)? as usize),
        'k' => Code::Decoration(|s| s.obfuscated = Some(true)),
        'l' => Code::Decoration(|s| s.bold = Some(true)),
        'm' => Code::Decoration(|s| s.strikethrough = Some(true)),
        'n' => Code::Decoration(|s| s.underlined = Some(true)),
        'o' => Code::Decoration(|s| s.italic = Some(true)),
        'r' => Code::Reset,
        _ => return None,
    };
    Some((mlen + code.len_utf8(), parsed))
}

/// Accumulates one styled line the way Bukkit's legacy-code translation
/// does: one running style across every segment, a colour code clears the
/// decorations, `&r` clears everything.
#[derive(Default)]
pub struct Line {
    nodes: Vec<Text>,
    style: Style,
}

impl Line {
    /// Literal text in the running style.
    pub fn plain(&mut self, s: &str) {
        if !s.is_empty() {
            self.nodes.push(Text {
                content: TextContent::Text(s.to_string()),
                style: self.style.clone(),
                extra: Vec::new(),
            });
        }
    }

    /// A pre-built component — styling it carries is its own; the running line
    /// style is not merged over it, exactly like `ChatRenderer` replacing the
    /// source display name component.
    pub fn node(&mut self, text: Text) {
        self.nodes.push(text);
    }

    /// Text that may carry legacy and hex codes, applied per `set`. A code
    /// changes the style for the text after it only: the pending run is
    /// emitted with the style it was written under, before the code applies.
    pub fn coded(&mut self, s: &str, set: CodeSet) {
        if !set.legacy && !set.rgb {
            self.plain(s);
            return;
        }
        let mut run = 0;
        let mut i = 0;
        while let Some(c) = s[i..].chars().next() {
            if c == '&' || c == '§' {
                if let Some((n, code)) = parse_code(&s[i..], set) {
                    self.plain(&s[run..i]);
                    self.apply(code);
                    i += n;
                    run = i;
                    continue;
                }
            }
            i += c.len_utf8();
        }
        self.plain(&s[run..]);
    }

    fn apply(&mut self, code: Code) {
        match code {
            Code::Colour(idx) => self.set_colour(idx),
            Code::Rgb(rgb) => self.style = Style { color: Some(TextColor::Rgb(rgb)), ..Style::default() },
            Code::Decoration(set) => set(&mut self.style),
            Code::Reset => self.style = Style::default(),
        }
    }

    /// A colour code: `ChatFormatting` index `idx` (`0..16`).
    pub fn set_colour(&mut self, idx: usize) {
        let (name, value) = LEGACY_COLORS[idx];
        self.style = Style { color: Some(TextColor::Named(name, value)), ..Style::default() };
    }

    pub fn finish(self) -> Text {
        Text { content: TextContent::Text(String::new()), style: Style::default(), extra: self.nodes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(text, colour)` for every leaf, colour as the leaf's own style.
    fn leaves(t: &Text) -> Vec<(String, Option<TextColor>)> {
        let mut out = Vec::new();
        collect(t, &mut out);
        out
    }

    fn collect(t: &Text, out: &mut Vec<(String, Option<TextColor>)>) {
        if let TextContent::Text(s) = &t.content {
            if !s.is_empty() {
                out.push((s.clone(), t.style.color));
            }
        }
        for child in &t.extra {
            collect(child, out);
        }
    }

    fn plain(t: &Text) -> String {
        leaves(t).into_iter().map(|(s, _)| s).collect()
    }

    #[test]
    fn legacy_colour_resets_decorations_and_reset_clears_all() {
        let mut line = Line::default();
        line.coded("&l&cA&lB&rC", TRUSTED);
        let got = leaves(&line.finish());
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].0, "A");
        assert_eq!(got[0].1, TextColor::named("red"));
        assert_eq!(got[1].0, "B");
        assert_eq!(got[1].1, TextColor::named("red"));
        assert_eq!(got[2].0, "C");
        assert_eq!(got[2].1, None);
    }

    #[test]
    fn section_sign_and_ampersand_are_both_legacy_markers() {
        let mut line = Line::default();
        line.coded("§aX&9Y", TRUSTED);
        let t = line.finish();
        assert_eq!(plain(&t), "XY");
        let got = leaves(&t);
        assert_eq!(got[0].1, TextColor::named("green"));
        assert_eq!(got[1].1, TextColor::named("blue"));
    }

    #[test]
    fn hex_codes_need_the_rgb_set() {
        let mut line = Line::default();
        line.coded("&#37CFECx", CodeSet { legacy: false, rgb: false });
        assert_eq!(plain(&line.finish()), "&#37CFECx");
        let mut line = Line::default();
        line.coded("&#37CFECx", CodeSet { legacy: false, rgb: true });
        let t = line.finish();
        assert_eq!(plain(&t), "x");
        assert_eq!(leaves(&t)[0].1, Some(TextColor::Rgb(0x37cfec)));

        let mut line = Line::default();
        line.coded("§#FF0000a&x&0&0&F&F&0&0b§x§0§0§0§0§f§fc", TRUSTED);
        let t = line.finish();
        assert_eq!(plain(&t), "abc");
        let got = leaves(&t);
        assert_eq!(got[0].1, Some(TextColor::Rgb(0xff0000)));
        assert_eq!(got[1].1, Some(TextColor::Rgb(0x00ff00)));
        assert_eq!(got[2].1, Some(TextColor::Rgb(0x0000ff)));
    }

    #[test]
    fn unknown_codes_stay_literal() {
        let mut line = Line::default();
        line.coded("&zq&", TRUSTED);
        assert_eq!(plain(&line.finish()), "&zq&");
    }
}
