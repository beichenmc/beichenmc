//! `NbtPathArgument.parse` (`commands/arguments/NbtPathArgument`): the grammar an NBT path argument is read with,
//! for its parse-time errors (`Invalid NBT path element`, `Expected '.'`, the index and SNBT errors). The handlers read the
//! path again with `mc_nbt::path::NbtPath::of`; this module only decides where the argument ends and what it rejects.

use mc_nbt::snbt;

/// `ERROR_INVALID_NODE` (`arguments.nbtpath.node.invalid`).
const INVALID_NODE: &str = "Invalid NBT path element";

/// A parse error: its message and its byte offset in the argument's text (relative to `text`'s start; see
/// [`path_extent`] for the one message that embeds absolute line positions instead).
pub(crate) type PathError = (String, usize);

/// The bytes of `text` that the path spans. Nodes are read until a space or the end of the text; a `{…}` compound inside a
/// node may hold spaces of its own, which is why the caller passes the argument's whole text.
///
/// `line_start` is the byte offset of `text` in the whole command line and `line_len` that line's byte length: the
/// grammar reads the path from a reader over the line, so a peek at the line's very end is the end of the line, not
/// merely of `text` (a trailing separator after `[` is still readable). Passing `0`/`text.len()` reads `text` as a
/// line of its own.
pub(crate) fn path_extent(text: &str, line_start: usize, line_len: usize) -> Result<usize, PathError> {
    let mut r = Reader { s: text, pos: 0, line_start, line_len };
    let mut first = true;
    while let Some(c) = r.peek() {
        if c == ' ' {
            break;
        }
        node(&mut r, first)?;
        first = false;
        // A node followed by anything but a space, `[` or `{` must be followed by a `.` before the next node.
        if matches!(r.peek(), Some(next) if !matches!(next, ' ' | '[' | '{')) {
            r.expect('.')?;
        }
    }
    Ok(r.pos)
}

struct Reader<'a> {
    s: &'a str,
    pos: usize,
    /// Byte offset of `s` in the whole command line.
    line_start: usize,
    /// Byte length of the whole command line.
    line_len: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    fn err(&self, message: impl Into<String>) -> PathError {
        (message.into(), self.pos)
    }

    /// `StringReader.expect`: the next character must be `want`.
    fn expect(&mut self, want: char) -> Result<(), PathError> {
        if self.peek() == Some(want) {
            self.pos += want.len_utf8();
            Ok(())
        } else {
            Err(self.err(format!("Expected '{want}'")))
        }
    }

    /// `TagParser.parseCompoundAsArgument`: an SNBT compound at the cursor, which must be a compound.
    fn compound(&mut self) -> Result<(), PathError> {
        let (tag, used) = snbt::parse_prefix(&self.s[self.pos..]).map_err(|e| (e.message, self.pos + e.pos))?;
        if !matches!(tag, mc_nbt::Tag::Compound(_)) {
            return Err(("Expected compound tag".to_string(), self.pos + used));
        }
        self.pos += used;
        Ok(())
    }
}

/// `parseNode`: one node at the cursor.
fn node(r: &mut Reader, first: bool) -> Result<(), PathError> {
    match r.peek() {
        Some(quote @ ('"' | '\'')) => {
            let name = quoted(r, quote)?;
            object_node(r, name)
        }
        Some('[') => {
            r.pos += 1;
            // Vanilla `parseNode` peeks at the character after `[` with no `canRead` guard (`StringReader.peek`
            // indexes the line unchecked): at the very end of the line that throws `StringIndexOutOfBounds`, which
            // the dispatcher surfaces verbatim as `Could not parse command: Index {line_len} out of bounds for
            // length {line_len}` at that cursor. A following character — a trailing space included — is readable,
            // so the index read below reports `Expected integer` instead.
            if r.peek().is_none() && r.line_start + r.pos == r.line_len {
                let at = r.line_start + r.pos;
                return Err((format!("Could not parse command: Index {at} out of bounds for length {}", r.line_len), r.pos));
            }
            match r.peek() {
                Some('{') => {
                    r.compound()?;
                    r.expect(']')
                }
                Some(']') => {
                    r.pos += 1;
                    Ok(())
                }
                _ => {
                    index(r)?;
                    r.expect(']')
                }
            }
        }
        Some('{') => {
            if !first {
                return Err(r.err(INVALID_NODE));
            }
            r.compound()
        }
        _ => {
            let name = unquoted_name(r)?;
            object_node(r, name)
        }
    }
}

/// `readObjectNode`: a name (an empty one is an error), then an optional compound pattern.
fn object_node(r: &mut Reader, name: String) -> Result<(), PathError> {
    if name.is_empty() {
        return Err(r.err(INVALID_NODE));
    }
    if r.peek() == Some('{') {
        r.compound()
    } else {
        Ok(())
    }
}

/// `StringReader.readString` on a quoted name (`readStringUntil`): backslash escapes the quote or a backslash.
fn quoted(r: &mut Reader, quote: char) -> Result<String, PathError> {
    r.pos += quote.len_utf8();
    let mut out = String::new();
    let mut escaped = false;
    while let Some(c) = r.peek() {
        let at = r.pos;
        r.pos += c.len_utf8();
        if escaped {
            if c != quote && c != '\\' {
                return Err((format!("Invalid escape sequence '{c}' in quoted string"), at));
            }
            out.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == quote {
            return Ok(out);
        } else {
            out.push(c);
        }
    }
    Err(r.err("Unclosed quoted string"))
}

/// `readUnquotedName`: the characters a bare node name may hold, at least one.
fn unquoted_name(r: &mut Reader) -> Result<String, PathError> {
    let start = r.pos;
    while let Some(c) = r.peek() {
        if matches!(c, ' ' | '"' | '\'' | '[' | ']' | '.' | '{' | '}') {
            break;
        }
        r.pos += c.len_utf8();
    }
    if r.pos == start {
        return Err(r.err(INVALID_NODE));
    }
    Ok(r.s[start..r.pos].to_string())
}

/// `StringReader.readInt`: digits, `.` and `-` are scanned, and the run must parse as an `int`.
fn index(r: &mut Reader) -> Result<i32, PathError> {
    let start = r.pos;
    while matches!(r.peek(), Some('0'..='9' | '.' | '-')) {
        r.pos += 1;
    }
    let number = &r.s[start..r.pos];
    if number.is_empty() {
        return Err(r.err("Expected integer"));
    }
    number.parse::<i32>().map_err(|_| (format!("Invalid integer '{number}'"), start))
}

#[cfg(test)]
mod tests {
    /// Reads `text` as a line of its own (start `0`, length `text.len()`); errors stay relative to `text`.
    fn path_extent(text: &str) -> Result<usize, (String, usize)> {
        super::path_extent(text, 0, text.len())
    }

    fn err(message: &str, at: usize) -> Result<usize, (String, usize)> {
        Err((message.to_string(), at))
    }

    /// The path ends at a space or the end, and a `{…}` pattern may hold spaces of its own.
    #[test]
    fn path_ends_at_a_space_outside_a_compound() {
        assert_eq!(path_extent("foo.bar[0][] x"), Ok(12));
        assert_eq!(path_extent("{a:1}.b"), Ok(7));
        assert_eq!(path_extent("foo{a: [1, 2]} x"), Ok(14));
    }

    /// A `{…}` node is only valid as the first node (`NbtPathArgument`), so `[]{…}` is an error at the brace.
    #[test]
    fn compound_node_only_first() {
        assert_eq!(path_extent("foo.bar[0][]{a:1}"), err("Invalid NBT path element", 12));
    }

    /// `StringReader.readInt` and `Brigadier` `expect`: the index and separator errors sit where vanilla reports them.
    #[test]
    fn index_and_separator_errors() {
        assert_eq!(path_extent("foo[ 0 ]"), err("Expected integer", 4));
        assert_eq!(path_extent("a[1.5]"), err("Invalid integer '1.5'", 2));
        assert_eq!(path_extent("a..b"), err("Invalid NBT path element", 2));
        assert_eq!(path_extent("a[1]x"), err("Expected '.'", 4));
    }

    /// Vanilla `parseNode` peeks after `[` with no `canRead` guard: at the very end of the line the peek throws
    /// `StringIndexOutOfBounds`, surfaced verbatim with the line's absolute index/length, at that cursor — for a
    /// `[` opening any node (first, after a name, after a dot, after a closed index).
    #[test]
    fn bracket_at_line_end_is_out_of_bounds() {
        assert_eq!(path_extent("foo["), err("Could not parse command: Index 4 out of bounds for length 4", 4));
        assert_eq!(path_extent("["), err("Could not parse command: Index 1 out of bounds for length 1", 1));
        assert_eq!(path_extent("foo.["), err("Could not parse command: Index 5 out of bounds for length 5", 5));
        assert_eq!(path_extent("foo[0]["), err("Could not parse command: Index 7 out of bounds for length 7", 7));
        // The message embeds absolute line positions while the returned offset stays relative to the text:
        // `foo[` is the suffix of a 62-byte line starting at byte 58.
        assert_eq!(
            super::path_extent("foo[", 58, 62),
            err("Could not parse command: Index 62 out of bounds for length 62", 4)
        );
    }

    /// The out-of-bounds peek fires only at the line's true end: anything readable after `[` (a space, a letter)
    /// is the index read's `Expected integer`, a text ending before the line's end is not the line's end, and a
    /// digits/compound node at the end keeps its `Expected ']'`.
    #[test]
    fn bracket_before_line_end_is_expected_integer() {
        assert_eq!(path_extent("foo[ x"), err("Expected integer", 4));
        assert_eq!(path_extent("foo[a]"), err("Expected integer", 4));
        assert_eq!(path_extent("foo[ "), err("Expected integer", 4));
        assert_eq!(super::path_extent("foo[", 58, 63), err("Expected integer", 4));
        assert_eq!(path_extent("foo[0"), err("Expected ']'", 5));
        assert_eq!(path_extent("foo[{a:1}"), err("Expected ']'", 9));
    }

    /// `StringReader.readStringUntil`: an unclosed quote runs to the end, a bad escape is reported at its character.
    #[test]
    fn quoted_names() {
        assert_eq!(path_extent("\"abc"), err("Unclosed quoted string", 4));
        assert_eq!(path_extent("\"a\\q\""), err("Invalid escape sequence 'q' in quoted string", 3));
        assert_eq!(path_extent("\"a\\\"b\".c"), Ok(8));
    }
}
