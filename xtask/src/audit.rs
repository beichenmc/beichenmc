//! `cargo xtask audit-server-borrows` — mechanical Stage 1C / Stage 2 tracker
//! counting functions taking `&mut Server` and `&Server` per gameplay module.
//!
//! Scans `crates/server/src/gameplay` plus extracted gameplay crates
//! (`crates/beichen-combat/src`, `crates/beichen-gameplay-world/src`,
//! `crates/beichen-mobs/src`) whenever present, tokenizing Rust source so
//! multiline signatures, lifetimes (`&'a mut Server`), qualified paths
//! (`&mut crate::server::Server`), comments, strings, return types, and
//! lookalike types (`&mut ServerCore`, `&ServerPlayer`) are classified
//! accurately.

use std::fs;
use std::path::{Path, PathBuf};

use crate::{Ctx, Res};

/// Default source roots scanned for gameplay `&mut Server` / `&Server` borrows.
pub const DEFAULT_SCAN_ROOTS: &[&str] = &[
    "crates/server/src/gameplay",
    "crates/beichen-combat/src",
    "crates/beichen-gameplay-world/src",
    "crates/beichen-mobs/src",
];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AuditOpts {
    pub roots: Vec<PathBuf>,
    pub show_all: bool,
    pub max_mut: Option<usize>,
    pub json: bool,
}

fn usage_text() -> &'static str {
    concat!(
        "Usage: cargo xtask audit-server-borrows [OPTIONS]\n",
        "\n",
        "Options:\n",
        "  --root <dir>       Scan <dir> instead of the default gameplay roots (repeatable)\n",
        "  --all              Include modules with zero Server borrows in the table\n",
        "  --max-mut <N>      Exit 1 if total functions taking &mut Server exceed N\n",
        "  --json             Emit JSON instead of a human-readable table\n",
        "  -h, --help         Show this help\n",
    )
}

impl AuditOpts {
    /// Parse CLI arguments. Returns `Ok(None)` when `--help` was requested.
    pub fn parse(args: &[String]) -> Res<Option<Self>> {
        let mut opts = Self::default();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-h" | "--help" => return Ok(None),
                "--root" => {
                    let v = it.next().ok_or("--root needs a directory path")?;
                    opts.roots.push(PathBuf::from(v));
                }
                "--all" => opts.show_all = true,
                "--max-mut" => {
                    let v = it.next().ok_or("--max-mut needs a non-negative integer")?;
                    let n: usize = v
                        .parse()
                        .map_err(|_| format!("--max-mut must be a non-negative integer, got '{v}'"))?;
                    opts.max_mut = Some(n);
                }
                "--json" => opts.json = true,
                other => {
                    return Err(format!(
                        "unknown audit-server-borrows argument '{other}' (try --help)"
                    ));
                }
            }
        }
        Ok(Some(opts))
    }
}

/// Per-module borrow counts.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModuleAudit {
    pub module: String,
    pub mut_server_fns: usize,
    pub ref_server_fns: usize,
    pub total_fns: usize,
}

/// Aggregated audit result across all scanned modules.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AuditReport {
    pub scanned_roots: Vec<String>,
    pub modules: Vec<ModuleAudit>,
    pub total_files: usize,
    pub modules_with_borrows: usize,
    pub total_mut_server_fns: usize,
    pub total_ref_server_fns: usize,
    pub total_fns: usize,
}

/// Per-file raw counts returned by [`count_server_borrows`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FileCounts {
    pub mut_server_fns: usize,
    pub ref_server_fns: usize,
    pub total_fns: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Ident(String),
    Lifetime,
    Amp,
    ColonColon,
    LParen,
    RParen,
    LAngle,
    RAngle,
    Arrow,
    Other,
}

/// Lex Rust source into the minimal token stream needed to inspect `fn`
/// parameter lists while stripping comments, strings, raw strings, and char
/// literals cleanly.
fn tokenize(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        // Whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment: `// ...`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Nested block comment: `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i + 1 < len && depth > 0 {
                if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                i = len;
            }
            continue;
        }
        // Raw string literal: `r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`
        if let Some(next_i) = try_skip_raw_string(bytes, i) {
            i = next_i;
            tokens.push(Token::Other);
            continue;
        }
        // Byte/C string or byte char literal: `b"..."`, `c"..."`, `b'...'`
        if (b == b'b' || b == b'c') && i + 1 < len && bytes[i + 1] == b'"' {
            i = skip_quoted(bytes, i + 1, b'"');
            tokens.push(Token::Other);
            continue;
        }
        if b == b'b' && i + 1 < len && bytes[i + 1] == b'\'' {
            i = skip_quoted(bytes, i + 1, b'\'');
            tokens.push(Token::Other);
            continue;
        }
        // Normal string literal: `"..."`
        if b == b'"' {
            i = skip_quoted(bytes, i, b'"');
            tokens.push(Token::Other);
            continue;
        }
        // Raw identifier: `r#ident`
        if b == b'r'
            && i + 2 < len
            && bytes[i + 1] == b'#'
            && is_ident_start(bytes[i + 2])
        {
            i += 2;
            let start = i;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            tokens.push(Token::Ident(src[start..i].to_string()));
            continue;
        }
        // Char literal vs lifetime (`'x'`, `'\n'`, `'a`, `'static`, `'_`)
        if b == b'\'' {
            if let Some(after_char) = try_skip_char_literal(src, i) {
                i = after_char;
                tokens.push(Token::Other);
                continue;
            }
            // Lifetime token
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            tokens.push(Token::Lifetime);
            continue;
        }
        // Identifier / keyword
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            tokens.push(Token::Ident(src[start..i].to_string()));
            continue;
        }
        // Multi-char punctuation
        if b == b':' && i + 1 < len && bytes[i + 1] == b':' {
            tokens.push(Token::ColonColon);
            i += 2;
            continue;
        }
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'>' {
            tokens.push(Token::Arrow);
            i += 2;
            continue;
        }
        // Single-char punctuation
        let tok = match b {
            b'&' => Token::Amp,
            b'(' => Token::LParen,
            b')' => Token::RParen,
            b'<' => Token::LAngle,
            b'>' => Token::RAngle,
            _ => Token::Other,
        };
        tokens.push(tok);
        i += 1;
    }

    tokens
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_quoted(bytes: &[u8], open_idx: usize, quote: u8) -> usize {
    let mut i = open_idx + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == quote {
            return i + 1;
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn try_skip_raw_string(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if bytes[i] == b'b' || bytes[i] == b'c' {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'r' {
        return None;
    }
    i += 1;
    let mut hashes = 0usize;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && i + 1 + matched < bytes.len() && bytes[i + 1 + matched] == b'#'
            {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

fn try_skip_char_literal(src: &str, quote_idx: usize) -> Option<usize> {
    let rest = &src[quote_idx + 1..];
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if first == '\\' {
        // Escaped char literal (`'\n'`, `'\''`, `'\u{1234}'`, etc.): scan until closing `'`.
        let mut iter = rest.bytes().enumerate();
        while let Some((off, b)) = iter.next() {
            if b == b'\\' {
                iter.next();
            } else if b == b'\'' {
                return Some(quote_idx + 1 + off + 1);
            } else if b == b'\n' {
                return None;
            }
        }
        None
    } else if first != '\'' && first != '\n' {
        let (close_off, close_ch) = chars.next()?;
        if close_ch == '\'' {
            Some(quote_idx + 1 + close_off + 1)
        } else {
            None
        }
    } else {
        None
    }
}

/// Count functions in `src` whose parameter list borrows `&mut Server` and/or `&Server`.
pub fn count_server_borrows(src: &str) -> FileCounts {
    let tokens = tokenize(src);
    let mut counts = FileCounts::default();
    let mut i = 0usize;

    while i < tokens.len() {
        if !matches!(&tokens[i], Token::Ident(w) if w == "fn") {
            i += 1;
            continue;
        }
        // Require `fn <name>` so function-pointer types (`fn(&mut Server)`) are skipped.
        let Some(Token::Ident(_)) = tokens.get(i + 1) else {
            i += 1;
            continue;
        };
        let mut j = i + 2;
        // Skip optional generic parameter list `<...>`.
        if matches!(tokens.get(j), Some(Token::LAngle)) {
            let mut angle = 1usize;
            j += 1;
            while j < tokens.len() && angle > 0 {
                match tokens[j] {
                    Token::LAngle => angle += 1,
                    Token::RAngle => angle -= 1,
                    _ => {}
                }
                j += 1;
            }
        }
        if !matches!(tokens.get(j), Some(Token::LParen)) {
            i = j;
            continue;
        }
        // Extract balanced parameter list `(...)`.
        let params_start = j + 1;
        let mut paren = 1usize;
        j += 1;
        while j < tokens.len() && paren > 0 {
            match tokens[j] {
                Token::LParen => paren += 1,
                Token::RParen => paren -= 1,
                _ => {}
            }
            j += 1;
        }
        if paren != 0 {
            break;
        }
        let params = &tokens[params_start..j - 1];
        counts.total_fns += 1;

        let (has_mut, has_ref) = params_borrow_server(params);
        if has_mut {
            counts.mut_server_fns += 1;
        }
        if has_ref {
            counts.ref_server_fns += 1;
        }
        i = j;
    }

    counts
}

/// Inspect a function's parameter token slice for `&mut [path::]Server` and `&[path::]Server`.
fn params_borrow_server(params: &[Token]) -> (bool, bool) {
    let mut has_mut = false;
    let mut has_ref = false;
    let mut k = 0usize;

    while k < params.len() {
        if !matches!(params[k], Token::Amp) {
            k += 1;
            continue;
        }
        let mut p = k + 1;
        if matches!(params.get(p), Some(Token::Lifetime)) {
            p += 1;
        }
        let is_mut = if matches!(params.get(p), Some(Token::Ident(w)) if w == "mut") {
            p += 1;
            true
        } else {
            false
        };
        if matches!(params.get(p), Some(Token::ColonColon)) {
            p += 1;
        }
        let mut last_ident: Option<&str> = None;
        while let Some(Token::Ident(seg)) = params.get(p) {
            last_ident = Some(seg.as_str());
            p += 1;
            if matches!(params.get(p), Some(Token::ColonColon)) {
                p += 1;
            } else {
                break;
            }
        }
        // Only match bare/path-qualified `Server` (not `Server<T>` or `Server::Assoc`).
        if last_ident == Some("Server") && !matches!(params.get(p), Some(Token::LAngle)) {
            if is_mut {
                has_mut = true;
            } else {
                has_ref = true;
            }
        }
        k = p.max(k + 1);
    }

    (has_mut, has_ref)
}

fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) -> Res<()> {
    let rd = fs::read_dir(dir).map_err(|e| format!("readdir {}: {e}", dir.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let ty = entry
            .file_type()
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        if ty.is_dir() {
            walk_rs(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// Scan `roots` (relative to `repo_root` when relative) and build an [`AuditReport`].
pub fn audit_roots(repo_root: &Path, roots: &[PathBuf]) -> Res<AuditReport> {
    let mut report = AuditReport::default();
    let mut files = Vec::new();

    for rel_or_abs in roots {
        let full = if rel_or_abs.is_absolute() {
            rel_or_abs.clone()
        } else {
            repo_root.join(rel_or_abs)
        };
        if !full.exists() {
            continue;
        }
        let label = full
            .strip_prefix(repo_root)
            .unwrap_or(&full)
            .to_string_lossy()
            .replace('\\', "/");
        report.scanned_roots.push(label);
        if full.is_file() {
            if full.extension().is_some_and(|e| e == "rs") {
                files.push(full);
            }
        } else {
            walk_rs(&full, &mut files)?;
        }
    }

    files.sort();
    files.dedup();

    for path in files {
        let text =
            fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let counts = count_server_borrows(&text);
        let module = path
            .strip_prefix(repo_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        report.total_files += 1;
        report.total_mut_server_fns += counts.mut_server_fns;
        report.total_ref_server_fns += counts.ref_server_fns;
        report.total_fns += counts.total_fns;
        if counts.mut_server_fns > 0 || counts.ref_server_fns > 0 {
            report.modules_with_borrows += 1;
        }
        report.modules.push(ModuleAudit {
            module,
            mut_server_fns: counts.mut_server_fns,
            ref_server_fns: counts.ref_server_fns,
            total_fns: counts.total_fns,
        });
    }

    // Sort heaviest borrowers first, breaking ties deterministically by module path.
    report.modules.sort_by(|a, b| {
        b.mut_server_fns
            .cmp(&a.mut_server_fns)
            .then_with(|| b.ref_server_fns.cmp(&a.ref_server_fns))
            .then_with(|| a.module.cmp(&b.module))
    });

    Ok(report)
}

/// Format an [`AuditReport`] as a clean aligned ASCII table.
pub fn format_table(report: &AuditReport, show_all: bool) -> String {
    let rows: Vec<&ModuleAudit> = report
        .modules
        .iter()
        .filter(|m| show_all || m.mut_server_fns > 0 || m.ref_server_fns > 0)
        .collect();

    let total_label = format!(
        "TOTAL ({} files, {} with borrows)",
        report.total_files, report.modules_with_borrows
    );
    let col_w = rows
        .iter()
        .map(|r| r.module.len())
        .chain(std::iter::once("Module".len()))
        .chain(std::iter::once(total_label.len()))
        .max()
        .unwrap_or(20);

    let mut out = String::new();
    if !report.scanned_roots.is_empty() {
        out.push_str(&format!("Scanned: {}\n", report.scanned_roots.join(", ")));
    }
    let header = format!(
        "{:<col_w$}  {:>11}  {:>7}  {:>9}\n",
        "Module", "&mut Server", "&Server", "Total fns"
    );
    let rule_len = header.len().saturating_sub(1);
    out.push_str(&header);
    out.push_str(&"-".repeat(rule_len));
    out.push('\n');
    for r in &rows {
        out.push_str(&format!(
            "{:<col_w$}  {:>11}  {:>7}  {:>9}\n",
            r.module, r.mut_server_fns, r.ref_server_fns, r.total_fns
        ));
    }
    out.push_str(&"-".repeat(rule_len));
    out.push('\n');
    out.push_str(&format!(
        "{:<col_w$}  {:>11}  {:>7}  {:>9}\n",
        total_label, report.total_mut_server_fns, report.total_ref_server_fns, report.total_fns
    ));
    out
}

pub fn audit_server_borrows(args: &[String]) -> Res<i32> {
    let Some(opts) = AuditOpts::parse(args)? else {
        print!("{}", usage_text());
        return Ok(0);
    };
    let root = Ctx::new()?.root;
    let roots: Vec<PathBuf> = if opts.roots.is_empty() {
        DEFAULT_SCAN_ROOTS.iter().map(PathBuf::from).collect()
    } else {
        opts.roots.clone()
    };
    let report = audit_roots(&root, &roots)?;

    if opts.json {
        let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{json}");
    } else {
        print!("{}", format_table(&report, opts.show_all));
    }

    if let Some(limit) = opts.max_mut {
        if report.total_mut_server_fns > limit {
            eprintln!(
                "audit-server-borrows: FAIL ({} functions take &mut Server, exceeds --max-mut {limit})",
                report.total_mut_server_fns
            );
            return Ok(1);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_cli_options() {
        assert_eq!(AuditOpts::parse(&s(&["--help"])).unwrap(), None);
        let opts = AuditOpts::parse(&s(&[
            "--root",
            "crates/server/src/gameplay",
            "--root",
            "crates/beichen-mobs/src",
            "--all",
            "--max-mut",
            "42",
            "--json",
        ]))
        .unwrap()
        .expect("opts");
        assert_eq!(
            opts.roots,
            vec![
                PathBuf::from("crates/server/src/gameplay"),
                PathBuf::from("crates/beichen-mobs/src"),
            ]
        );
        assert!(opts.show_all);
        assert_eq!(opts.max_mut, Some(42));
        assert!(opts.json);
        assert!(AuditOpts::parse(&s(&["--max-mut", "nope"])).is_err());
        assert!(AuditOpts::parse(&s(&["--bogus"])).is_err());
    }

    #[test]
    fn counts_single_line_multiline_qualified_and_lifetimed_server_borrows() {
        let src = r##"
            pub fn plain(x: i32) -> i32 { x + 1 }

            pub fn mut_simple(server: &mut Server, eid: i32) {}

            pub fn ref_simple(server: &Server, eid: i32) -> bool { true }

            pub fn multiline_mut(
                server: &'a mut crate::server::Server,
                pos: BlockPos,
            ) -> Result<(), String> { Ok(()) }

            pub fn generic_ref<'a, T: Copy>(
                server: &'a ::beichen_server::Server,
                item: Option<Vec<T>>,
            ) -> &'a str { "" }

            // Lookalike types must NOT be counted as Server borrows.
            pub fn narrow_domains(core: &mut ServerCore, p: &ServerPlayer, ctx: &mut ServerCtx) {}

            // Return types and comments/strings must NOT be counted.
            pub fn returns_ref(holder: &Holder) -> &Server {
                // fn fake(server: &mut Server) {}
                /* nested /* fn nested_fake(s: &mut Server) {} */ comment */
                let _s = "fn str_fake(s: &mut Server) {}";
                let _r = r#"fn raw_fake(s: &Server) {}"#;
                let _ch = '&';
                let _esc = '\'';
                holder.server()
            }

            // Function pointer type aliases / struct fields must NOT count as `fn` items.
            type Hook = fn(&mut Server);
            struct Table { cb: fn(&Server) -> bool }
        "##;

        let counts = count_server_borrows(src);
        assert_eq!(counts.total_fns, 7, "only real fn items should be counted");
        assert_eq!(counts.mut_server_fns, 2, "mut_simple + multiline_mut");
        assert_eq!(counts.ref_server_fns, 2, "ref_simple + generic_ref");
    }

    #[test]
    fn audit_roots_walks_multiple_trees_and_formats_table() {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xtask-audit-test-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let gp = root.join("crates/server/src/gameplay");
        let mobs = root.join("crates/beichen-mobs/src");
        fs::create_dir_all(&gp).unwrap();
        fs::create_dir_all(&mobs).unwrap();

        fs::write(
            gp.join("combat.rs"),
            "pub fn hit(s: &mut Server) {}\npub fn range(s: &Server) {}\n",
        )
        .unwrap();
        fs::write(
            gp.join("pure.rs"),
            "pub fn math(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        fs::write(
            mobs.join("tick.rs"),
            "pub fn a(s: &mut Server) {}\npub fn b(s: &mut Server) {}\n",
        )
        .unwrap();

        let roots: Vec<PathBuf> = DEFAULT_SCAN_ROOTS.iter().map(PathBuf::from).collect();
        let report = audit_roots(&root, &roots).expect("audit_roots");
        let _ = fs::remove_dir_all(&root);

        // Missing roots (`beichen-combat`, `beichen-gameplay-world`) are skipped cleanly.
        assert_eq!(
            report.scanned_roots,
            vec!["crates/server/src/gameplay", "crates/beichen-mobs/src"]
        );
        assert_eq!(report.total_files, 3);
        assert_eq!(report.modules_with_borrows, 2);
        assert_eq!(report.total_mut_server_fns, 3);
        assert_eq!(report.total_ref_server_fns, 1);
        assert_eq!(report.total_fns, 5);
        // Sorted heaviest `&mut Server` first: mobs/tick.rs (2) before gameplay/combat.rs (1).
        assert_eq!(report.modules[0].module, "crates/beichen-mobs/src/tick.rs");
        assert_eq!(report.modules[1].module, "crates/server/src/gameplay/combat.rs");

        let compact = format_table(&report, false);
        assert!(compact.contains("crates/beichen-mobs/src/tick.rs"));
        assert!(compact.contains("crates/server/src/gameplay/combat.rs"));
        assert!(!compact.contains("pure.rs"), "zero-borrow module hidden without --all");
        assert!(compact.contains("TOTAL (3 files, 2 with borrows)"));

        let full = format_table(&report, true);
        assert!(full.contains("pure.rs"), "--all includes zero-borrow modules");
    }
}
