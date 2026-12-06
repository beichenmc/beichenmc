//! The testkit's test binaries.
//!
//! `crates/testkit/tests/domains.tsv` groups the testkit's test files into domain binaries. A domain
//! binary is `crates/testkit/tests/<binary>/main.rs`: one `#[path]` module per former top-level file,
//! so each file stays at `crates/testkit/tests/<module>.rs` and every test is named `<module>::<test>`.
//! One former file runs as `--test <binary> <module>::`. libtest filters match substrings, so that also selects
//! a module whose name ends in `<module>` (`budding_amethyst_block` for `amethyst_block`): a superset, which
//! precheck runs; the gate's exact-name reruns are unaffected.
//!
//! A row `<name>\t-` keeps the file as a binary of its own. Those files set process-global state
//! (env vars, global overrides, profiler and spawn statistics) and must not share a process with
//! other tests. `Cargo.toml` sets `autotests = false` and declares every binary, so a top-level file
//! is built only when the table names it: [`Layout::problems`] reports every file it does not.
//!
//! Precheck reads the table to select tests (`selector_for_path`, `sources`, `files`) and runs
//! `problems` as a step; `cargo xtask testkit layout` writes each domain's `main.rs`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Res;

/// The table, relative to the repo root.
pub const TABLE: &str = "crates/testkit/tests/domains.tsv";
/// The directory holding every testkit test source, relative to the repo root.
pub const TESTS: &str = "crates/testkit/tests";
/// The manifest that declares the binaries, relative to the repo root.
const MANIFEST: &str = "crates/testkit/Cargo.toml";

/// What a test selection names: a whole test binary, or one module of a domain binary.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Selector {
    pub binary: String,
    pub module: Option<String>,
}

impl Selector {
    /// The `cargo test` arguments that run this selection: `--test <binary>`, plus the
    /// `<module>::` filter when only one module is wanted.
    pub fn cargo_args(&self) -> Vec<String> {
        let mut args = vec!["--test".to_string(), self.binary.clone()];
        if let Some(module) = &self.module {
            args.push(format!("{module}::"));
        }
        args
    }

    /// The name precheck prints for this selection.
    pub fn label(&self) -> &str {
        self.module.as_deref().unwrap_or(&self.binary)
    }
}

/// One table row: a module of a domain binary, or a binary that is a single top-level file.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Module { binary: String, module: String },
    Single { binary: String },
}

/// The parsed table.
pub struct Layout {
    root: PathBuf,
    rows: Vec<Row>,
}

impl Layout {
    /// Reads `crates/testkit/tests/domains.tsv`. A checkout without the table (a branch from before the
    /// consolidation) has no rows: every test file is then a binary of its own, as it was.
    pub fn load(root: &Path) -> Res<Layout> {
        let path = root.join(TABLE);
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(Layout { root: root.to_path_buf(), rows: Vec::new() });
        };
        let mut rows = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim_end();
            if line.is_empty() || line.starts_with('#') || line == "binary\tmodule" {
                continue;
            }
            let mut fields = line.split('\t');
            match (fields.next(), fields.next(), fields.next()) {
                (Some(b), Some("-"), None) if !b.is_empty() => rows.push(Row::Single { binary: b.to_string() }),
                (Some(b), Some(m), None) if !b.is_empty() && !m.is_empty() && m != "-" => {
                    rows.push(Row::Module { binary: b.to_string(), module: m.to_string() })
                }
                _ => return Err(format!("{TABLE}:{}: want `<binary>\\t<module>` or `<binary>\\t-`, got {line:?}", i + 1)),
            }
        }
        Ok(Layout { root: root.to_path_buf(), rows })
    }

    /// The selection a changed path under `crates/testkit/tests/` runs. A top-level file runs its row's
    /// binary (a single file) or its module; `<binary>/main.rs` runs the whole domain binary. Anything
    /// else, and a top-level file the table does not name, is `None`.
    pub fn selector_for_path(&self, rel: &str) -> Option<Selector> {
        let rest = rel.strip_prefix(TESTS)?.strip_prefix('/')?;
        if let Some(binary) = rest.strip_suffix("/main.rs") {
            return self.binary_exists(binary).then(|| Selector { binary: binary.to_string(), module: None });
        }
        let stem = rest.strip_suffix(".rs")?;
        if stem.contains('/') {
            return None;
        }
        self.selector_named(stem)
    }

    /// The selection for a module of a domain binary, or a single-file binary, by its name.
    pub fn selector_named(&self, name: &str) -> Option<Selector> {
        self.rows.iter().find_map(|row| match row {
            Row::Module { binary, module } if module == name => {
                Some(Selector { binary: binary.clone(), module: Some(module.clone()) })
            }
            Row::Single { binary } if binary == name => Some(Selector { binary: binary.clone(), module: None }),
            _ => None,
        })
    }

    /// Every test source the table names, each with its selection (for the keyword scan).
    pub fn sources(&self) -> Vec<(Selector, PathBuf)> {
        let dir = self.root.join(TESTS);
        self.rows
            .iter()
            .map(|row| match row {
                Row::Module { binary, module } => (
                    Selector { binary: binary.clone(), module: Some(module.clone()) },
                    dir.join(format!("{module}.rs")),
                ),
                Row::Single { binary } => {
                    (Selector { binary: binary.clone(), module: None }, dir.join(format!("{binary}.rs")))
                }
            })
            .collect()
    }

    /// The source files a selection compiles: one module, one single-file binary, or every module of a
    /// domain binary.
    pub fn files(&self, sel: &Selector) -> Vec<PathBuf> {
        let dir = self.root.join(TESTS);
        match &sel.module {
            Some(module) => vec![dir.join(format!("{module}.rs"))],
            None if self.is_single(&sel.binary) => vec![dir.join(format!("{}.rs", sel.binary))],
            None => self.sources().into_iter().filter(|(s, _)| s.binary == sel.binary).map(|(_, p)| p).collect(),
        }
    }

    /// Whether the table names `binary` as a domain binary or a single-file binary.
    fn binary_exists(&self, binary: &str) -> bool {
        self.rows.iter().any(|row| match row {
            Row::Module { binary: b, .. } | Row::Single { binary: b } => b == binary,
        })
    }

    fn is_single(&self, binary: &str) -> bool {
        self.rows.iter().any(|row| matches!(row, Row::Single { binary: b } if b == binary))
    }

    /// Every domain binary the table names, each with its modules sorted.
    fn domains(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for row in &self.rows {
            let Row::Module { binary, module } = row else { continue };
            match out.iter_mut().find(|(b, _)| b == binary) {
                Some((_, modules)) => modules.push(module.clone()),
                None => out.push((binary.clone(), vec![module.clone()])),
            }
        }
        for (_, modules) in &mut out {
            modules.sort();
        }
        out.sort();
        out
    }

    /// Everything wrong with the layout, each as one line. Empty when the table, the module files, the
    /// generated `main.rs` files and the manifest's `[[test]]` entries agree. A checkout without the
    /// table has nothing to check.
    pub fn problems(&self) -> Res<Vec<String>> {
        if self.rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut problems = Vec::new();
        let mut seen = BTreeSet::new();
        for row in &self.rows {
            let file = match row {
                Row::Module { module, .. } => module,
                Row::Single { binary } => binary,
            };
            if file == "main" || !seen.insert(file.as_str()) {
                problems.push(format!("{TABLE}: `{file}` is listed twice, or is `main`"));
            }
            if !self.root.join(TESTS).join(format!("{file}.rs")).is_file() {
                problems.push(format!("{TABLE}: {TESTS}/{file}.rs is missing"));
            }
        }
        for (binary, modules) in self.domains() {
            let want = main_source(&binary, &modules);
            let path = self.root.join(TESTS).join(&binary).join("main.rs");
            if fs::read_to_string(&path).ok().as_deref() != Some(want.as_str()) {
                problems.push(format!("{} is stale; run `cargo xtask testkit layout`", path.display()));
            }
        }
        // Every top-level test file must be a row, or it is built by nothing.
        let dir = self.root.join(TESTS);
        let listed: BTreeSet<&str> = self
            .rows
            .iter()
            .map(|row| match row {
                Row::Module { module, .. } => module.as_str(),
                Row::Single { binary } => binary.as_str(),
            })
            .collect();
        for entry in fs::read_dir(&dir).map_err(|e| format!("readdir {}: {e}", dir.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            if !listed.contains(stem) {
                problems.push(format!("{TESTS}/{stem}.rs is not in {TABLE}, so no binary builds it; add a row"));
            }
        }
        problems.extend(self.manifest_problems()?);
        Ok(problems)
    }

    /// The `[[test]]` entries of the manifest must be exactly the table's binaries, and autotests off.
    fn manifest_problems(&self) -> Res<Vec<String>> {
        let path = self.root.join(MANIFEST);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let value: toml::Value = text.parse().map_err(|e| format!("{MANIFEST}: {e}"))?;
        let mut problems = Vec::new();
        if value.get("package").and_then(|p| p.get("autotests")).and_then(|v| v.as_bool()) != Some(false) {
            problems.push(format!("{MANIFEST}: [package] autotests must be false, or unlisted files build too"));
        }
        let declared: BTreeSet<(String, String)> = value
            .get("test")
            .and_then(|t| t.as_array())
            .map(|tests| {
                tests
                    .iter()
                    .filter_map(|t| {
                        Some((t.get("name")?.as_str()?.to_string(), t.get("path")?.as_str()?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut want = BTreeSet::new();
        for row in &self.rows {
            match row {
                Row::Module { binary, .. } => {
                    want.insert((binary.clone(), format!("tests/{binary}/main.rs")));
                }
                Row::Single { binary } => {
                    want.insert((binary.clone(), format!("tests/{binary}.rs")));
                }
            }
        }
        for (name, path) in want.difference(&declared) {
            problems.push(format!("{MANIFEST}: no [[test]] name = \"{name}\" path = \"{path}\""));
        }
        for (name, path) in declared.difference(&want) {
            problems.push(format!("{MANIFEST}: [[test]] name = \"{name}\" path = \"{path}\" is not in {TABLE}"));
        }
        Ok(problems)
    }

    /// Writes every domain binary's `main.rs` from the table.
    fn write_mains(&self) -> Res<Vec<PathBuf>> {
        let mut written = Vec::new();
        for (binary, modules) in self.domains() {
            let path = self.root.join(TESTS).join(&binary).join("main.rs");
            fs::create_dir_all(path.parent().unwrap_or(&self.root)).map_err(|e| e.to_string())?;
            fs::write(&path, main_source(&binary, &modules)).map_err(|e| format!("write {}: {e}", path.display()))?;
            written.push(path);
        }
        Ok(written)
    }
}

/// The generated `main.rs` of one domain binary: one `#[path]` module per former top-level file.
fn main_source(binary: &str, modules: &[String]) -> String {
    let mut text = format!(
        "//! Test binary `{binary}`: one module per former top-level test file. Generated by\n\
         //! `cargo xtask testkit layout` from `crates/testkit/tests/domains.tsv`; edit the table, not this file.\n\
         //! A test is named `<module>::<test>`: `cargo test -p beichen-testkit --test {binary} <module>::`.\n\n"
    );
    for module in modules {
        text.push_str(&format!("#[path = \"../{module}.rs\"]\nmod {module};\n"));
    }
    text
}

/// `cargo xtask testkit <cmd>`.
pub fn testkit(args: &[String]) -> Res<i32> {
    match args.first().map(String::as_str) {
        Some("layout") => layout(&args[1..]),
        _ => Err("usage: cargo xtask testkit layout [--check]".to_string()),
    }
}

/// `cargo xtask testkit layout`: writes every domain binary's `main.rs` from the table, then reports
/// every problem with the layout. `--check` writes nothing; it exits 1 when anything is wrong.
fn layout(args: &[String]) -> Res<i32> {
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err("usage: cargo xtask testkit layout [--check]".to_string()),
    };
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let layout = Layout::load(&root)?;
    if !check {
        for path in layout.write_mains()? {
            println!("testkit: wrote {}", path.display());
        }
    }
    let problems = layout.problems()?;
    for problem in &problems {
        println!("testkit: {problem}");
    }
    if problems.is_empty() {
        println!("testkit: layout OK ({} rows)", layout.rows.len());
    }
    Ok(if problems.is_empty() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(rows: Vec<Row>) -> Layout {
        Layout { root: PathBuf::from("/nonexistent"), rows }
    }

    fn module(binary: &str, module: &str) -> Row {
        Row::Module { binary: binary.into(), module: module.into() }
    }

    #[test]
    fn a_changed_path_selects_its_module_its_domain_or_its_single_binary() {
        let l = layout(vec![module("mobs", "anvil"), Row::Single { binary: "natural_spawning".into() }]);
        assert_eq!(
            l.selector_for_path("crates/testkit/tests/anvil.rs"),
            Some(Selector { binary: "mobs".into(), module: Some("anvil".into()) })
        );
        assert_eq!(
            l.selector_for_path("crates/testkit/tests/natural_spawning.rs"),
            Some(Selector { binary: "natural_spawning".into(), module: None })
        );
        assert_eq!(
            l.selector_for_path("crates/testkit/tests/mobs/main.rs"),
            Some(Selector { binary: "mobs".into(), module: None })
        );
        assert_eq!(l.selector_for_path("crates/testkit/tests/unlisted.rs"), None);
        assert_eq!(l.selector_for_path("crates/testkit/tests/fixtures/profiles/x.rs"), None);
        assert_eq!(l.selector_for_path("crates/testkit/src/harness.rs"), None);
    }

    #[test]
    fn a_module_selection_runs_its_filter_in_its_binary() {
        let anvil = Selector { binary: "mobs".into(), module: Some("anvil".into()) };
        assert_eq!(anvil.cargo_args(), ["--test", "mobs", "anvil::"]);
        assert_eq!(anvil.label(), "anvil");
        let whole = Selector { binary: "natural_spawning".into(), module: None };
        assert_eq!(whole.cargo_args(), ["--test", "natural_spawning"]);
    }

    #[test]
    fn main_lists_each_module_once_in_order_with_its_path() {
        let text = main_source("mobs", &["anvil".to_string(), "bee".to_string()]);
        assert!(text.ends_with("#[path = \"../anvil.rs\"]\nmod anvil;\n#[path = \"../bee.rs\"]\nmod bee;\n"));
        assert!(text.contains("--test mobs <module>::"));
    }
}
