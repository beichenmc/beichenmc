//! Datapack function library (`FunctionLibrary`) and `/schedule` timer queue
//! (`TimerQueue`) — pure data + disk I/O with zero `Dispatcher`/`Server` dependency.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use mc_nbt::{Compound, Tag};
use mc_protocol::Identifier;

use crate::block_state_parse::lang_msg;

const MAX_LINE_LEN: usize = 2_000_000;

/// `ServerFunctionManager.TICK_FUNCTION_TAG`/`LOAD_FUNCTION_TAG`.
pub const TICK_TAG: &str = "minecraft:tick";
pub const LOAD_TAG: &str = "minecraft:load";

/// Nesting ceiling on the Rust stack (vanilla's queue is heap allocated and
/// bounded only by the command quota; the same quota applies here, this just
/// stops before the native stack runs out).
pub const MAX_DEPTH: u32 = 256;

// ---------------------------------------------------------------------------
// StringTemplate + CommandFunction
// ---------------------------------------------------------------------------

/// `StringTemplate` (`StringTemplate`): the literal segments between
/// `$(name)` variables plus the variable names, in order.
#[derive(Clone, Debug)]
pub struct StringTemplate {
    pub segments: Vec<String>,
    pub variables: Vec<String>,
}

impl StringTemplate {
    /// `StringTemplate.fromString`.
    pub fn from_string(input: &str) -> Result<Self, String> {
        let mut segments = Vec::new();
        let mut variables = Vec::new();
        let mut start = 0usize;
        let mut index = input.find('$');
        while let Some(i) = index {
            if input[i + 1..].starts_with('(') {
                segments.push(input[start..i].to_string());
                let Some(close) = input[i + 1..].find(')').map(|o| i + 1 + o) else {
                    return Err("Unterminated macro variable".into());
                };
                let name = &input[i + 2..close];
                if !is_valid_variable_name(name) {
                    return Err(format!("Invalid macro variable name '{name}'"));
                }
                variables.push(name.to_string());
                start = close + 1;
                index = input[start..].find('$').map(|o| start + o);
            } else {
                index = input[i + 1..].find('$').map(|o| i + 1 + o);
            }
        }
        if start == 0 {
            return Err("No variables in macro".into());
        }
        if start != input.len() {
            segments.push(input[start..].to_string());
        }
        Ok(Self { segments, variables })
    }

    /// `StringTemplate.substitute`.
    pub fn substitute(&self, arguments: &[String]) -> String {
        let mut out = String::new();
        for (i, segment) in self.segments.iter().take(self.variables.len()).enumerate() {
            out.push_str(segment);
            out.push_str(&arguments[i]);
        }
        if self.segments.len() > self.variables.len() {
            out.push_str(self.segments.last().map(String::as_str).unwrap_or(""));
        }
        out
    }
}

/// `StringTemplate.isValidVariableName`.
fn is_valid_variable_name(v: &str) -> bool {
    v.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// One body line (`MacroFunction.Entry`).
#[derive(Clone, Debug)]
pub enum FnLine {
    /// `MacroFunction.PlainTextEntry` — the command text as written.
    Plain(String),
    /// `MacroFunction.MacroEntry` — the parsed template plus the parameter
    /// indices each `$(var)` slot resolves to.
    Macro { template: StringTemplate, vars: Vec<usize> },
}

/// `CommandFunction` (`CommandFunction`): the parsed body of one
/// `.mcfunction` file.
#[derive(Clone, Debug)]
pub struct CommandFunction {
    pub id: Identifier,
    pub lines: Vec<FnLine>,
    /// `MacroFunction.parameters` — the distinct `$(var)` names in
    /// first-use order.
    pub params: Vec<String>,
}

impl CommandFunction {
    pub fn is_macro(&self) -> bool {
        !self.params.is_empty()
    }

    /// `CommandFunction.fromLines`. `valid` decides whether a plain
    /// line parses against the live command tree (vanilla `dispatcher.parse` +
    /// `Commands.validateParseResults`).
    pub fn from_lines(
        id: Identifier,
        lines: &[&str],
        valid: impl Fn(&str) -> bool,
    ) -> Result<Self, String> {
        let mut body: Vec<FnLine> = Vec::new();
        let mut params: Vec<String> = Vec::new();
        let mut i = 0usize;
        while i < lines.len() {
            let line_number = i + 1;
            let input_line = lines[i].trim();
            let mut line = input_line.to_string();
            if should_concatenate_next_line(input_line) {
                let mut builder = input_line.to_string();
                loop {
                    i += 1;
                    if i == lines.len() {
                        return Err("Line continuation at end of file".into());
                    }
                    builder.pop(); // `builder.deleteCharAt(builder.length() - 1)`
                    builder.push_str(lines[i].trim());
                    check_line_length(&builder)?;
                    if !should_concatenate_next_line(&builder) {
                        break;
                    }
                }
                line = builder;
            }
            check_line_length(&line)?;
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                i += 1;
                continue;
            }
            if trimmed.starts_with('/') {
                // .
                if trimmed.starts_with("//") {
                    return Err(format!(
                        "Unknown or invalid command '{line}' on line {line_number} (if you intended to make a comment, use '#' not '//')"
                    ));
                }
                let name: String = trimmed[1..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
                    .collect();
                return Err(format!(
                    "Unknown or invalid command '{line}' on line {line_number} (did you mean '{name}'? Do not use a preceding forwards slash.)"
                ));
            }
            if let Some(rest) = trimmed.strip_prefix('$') {
                //  — `addMacro(line.substring(1), lineNumber, …)`.
                let template = StringTemplate::from_string(rest)
                    .map_err(|e| format!("Can't parse function line {line_number}: '{rest}' ({e})"))?;
                let mut vars = Vec::with_capacity(template.variables.len());
                for v in &template.variables {
                    let idx = match params.iter().position(|p| p == v) {
                        Some(i) => i,
                        None => {
                            params.push(v.clone());
                            params.len() - 1
                        }
                    };
                    vars.push(idx);
                }
                body.push(FnLine::Macro { template, vars });
            } else {
                if !valid(trimmed) {
                    return Err(format!("Whilst parsing command on line {line_number}: {trimmed}"));
                }
                body.push(FnLine::Plain(trimmed.to_string()));
            }
            i += 1;
        }
        Ok(Self { id, lines: body, params })
    }

    /// `MacroFunction.instantiate` + `substituteAndParse`
    /// : the resolved command text of every body line.
    ///
    /// A macro instantiated without arguments is
    /// `commands.function.error.missing_arguments`; a missing parameter is
    /// `commands.function.error.missing_argument` — both surfaced as the
    /// `FunctionInstantiationException` message.
    pub fn instantiate(&self, args: Option<&Compound>) -> Result<Vec<String>, String> {
        if self.params.is_empty() {
            return Ok(Vec::new());
        }
        let Some(args) = args else {
            return Err(lang_msg(
                "commands.function.error.missing_arguments",
                &[&self.id.to_string()],
            ));
        };
        let mut values = Vec::with_capacity(self.params.len());
        for p in &self.params {
            let Some(v) = args.get(p) else {
                return Err(lang_msg(
                    "commands.function.error.missing_argument",
                    &[&self.id.to_string(), p],
                ));
            };
            values.push(stringify(v));
        }
        let mut out = Vec::with_capacity(self.lines.len());
        for line in &self.lines {
            match line {
                FnLine::Plain(s) => out.push(s.clone()),
                FnLine::Macro { template, vars } => {
                    let selected: Vec<String> = vars.iter().map(|&i| values[i].clone()).collect();
                    out.push(template.substitute(&selected));
                }
            }
        }
        Ok(out)
    }
}

fn should_concatenate_next_line(line: &str) -> bool {
    line.as_bytes().last() == Some(&b'\\')
}

/// `CommandFunction.checkCommandLineLength`.
fn check_line_length(line: &str) -> Result<(), String> {
    if line.chars().count() > MAX_LINE_LEN {
        return Err(format!("Command too long: {} characters", line.len()));
    }
    Ok(())
}



/// `MacroFunction.stringify`: numeric tags as plain decimals
/// (`DecimalFormat("#")` with at most 15 fraction digits), strings verbatim,
/// everything else through `Tag.toString()` (SNBT).
fn stringify(tag: &Tag) -> String {
    match tag {
        Tag::String(s) => s.clone(),
        Tag::Byte(_) | Tag::Short(_) | Tag::Int(_) | Tag::Long(_) => match tag.as_f64() {
            Some(v) => format!("{}", v as i64),
            None => tag.to_snbt(),
        },
        Tag::Float(_) | Tag::Double(_) => match tag.as_f64() {
            Some(v) => format_java_decimal(v),
            None => tag.to_snbt(),
        },
        other => other.to_snbt(),
    }
}

/// `DecimalFormat("#")` with `setMaximumFractionDigits(15)`.
fn format_java_decimal(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "NaN".into()
        } else if v > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let mut s = format!("{v:.15}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" {
        s = "0".into();
    }
    s
}

// ---------------------------------------------------------------------------
// FunctionLibrary (ServerFunctionLibrary)
// ---------------------------------------------------------------------------

/// One `data/<ns>/tags/function/*.json` entry (`TagEntry`).
struct TagEntry {
    id: Identifier,
    is_tag: bool,
    required: bool,
}

/// `ServerFunctionLibrary`: the loaded functions and their tags.
#[derive(Default)]
pub struct FunctionLibrary {
    /// `functions` — id-sorted so tag iteration is deterministic.
    pub functions: Vec<Arc<CommandFunction>>,
    index: HashMap<Identifier, usize>,
    /// `tags` — flattened, resolved tag contents in tag-file order.
    pub tags: HashMap<Identifier, Vec<Identifier>>,
    /// `ServerFunctionManager.ticking` — `#minecraft:tick` resolved at
    /// (re)load.
    pub ticking: Vec<Identifier>,
    /// `ServerFunctionManager.postReload` — `#minecraft:load` runs on the next
    /// tick.
    pub load_pending: bool,
}

impl FunctionLibrary {
    pub fn get(&self, id: &Identifier) -> Option<Arc<CommandFunction>> {
        self.index.get(id).map(|&i| self.functions[i].clone())
    }

    pub fn has(&self, id: &Identifier) -> bool {
        self.index.contains_key(id)
    }

    /// `ServerFunctionLibrary.getTag`: `tags.getOrDefault(id, [])`.
    pub fn tag(&self, id: &Identifier) -> &[Identifier] {
        self.tags.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn function_ids(&self) -> impl Iterator<Item = &Identifier> {
        self.functions.iter().map(|f| &f.id)
    }

    pub fn tag_ids(&self) -> Vec<Identifier> {
        let mut ids: Vec<Identifier> = self.tags.keys().cloned().collect();
        ids.sort_by_key(|id| id.to_string());
        ids
    }

    /// Walk `packs` (directories or `.zip` archives) in order (later packs win
    /// per function id), parse every `.mcfunction`, then resolve function tags.
    pub fn load_with_validator(packs: &[PathBuf], valid: impl Fn(&str) -> bool) -> Self {
        let stack = PackStack::open_lenient(packs);
        Self::load_from_stack(&stack, valid)
    }

    /// Load functions and function tags from an already-opened [`PackStack`]
    /// (supporting directories, `.zip` archives, overlays, and `filter.block`).
    pub fn load_from_stack(stack: &PackStack, valid: impl Fn(&str) -> bool) -> Self {
        const MAX_FUNCTION_BYTES: u64 = 4 * 1024 * 1024;
        let collected = stack.collect_latest_lenient("function", "mcfunction", MAX_FUNCTION_BYTES);
        let mut files: HashMap<Identifier, Vec<u8>> = HashMap::with_capacity(collected.entries.len());
        for (raw_id, bytes) in collected.entries {
            if let Ok(id) = raw_id.parse::<Identifier>() {
                files.insert(id, bytes);
            }
        }

        let collected_tags = stack.collect_layered_lenient("tags/function", "json", MAX_ENTRY_BYTES);
        let mut tag_files: HashMap<Identifier, Vec<Vec<u8>>> =
            HashMap::with_capacity(collected_tags.len());
        for (raw_id, docs) in collected_tags {
            if let Ok(id) = raw_id.parse::<Identifier>() {
                tag_files.insert(id, docs);
            }
        }

        let mut ids: Vec<Identifier> = files.keys().cloned().collect();
        ids.sort_by_key(|id| id.to_string());
        let mut functions = Vec::with_capacity(ids.len());
        let mut index = HashMap::with_capacity(ids.len());
        for id in ids {
            let Some(bytes) = files.remove(&id) else { continue };
            let text = match utf8_strip_bom(bytes) {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!("Failed to load function {id}: invalid UTF-8: {e}");
                    continue;
                }
            };
            let lines: Vec<&str> = text.lines().collect();
            match CommandFunction::from_lines(id.clone(), &lines, &valid) {
                Ok(f) => {
                    index.insert(id.clone(), functions.len());
                    functions.push(Arc::new(f));
                }
                Err(e) => tracing::error!("Failed to load function {id}: {e}"),
            }
        }

        // Per tag id, every pack's entries in pack order; `replace: true` clears
        // what came before.
        let mut raw: HashMap<Identifier, Vec<TagEntry>> = HashMap::new();
        for (id, docs) in &tag_files {
            let mut entries: Vec<TagEntry> = Vec::new();
            for bytes in docs {
                let Ok(text) = utf8_strip_bom(bytes.clone()) else { continue };
                let json: serde_json::Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::error!("Couldn't read tag list {id}: {e}");
                        continue;
                    }
                };
                if json.get("replace").and_then(|v| v.as_bool()).unwrap_or(false) {
                    entries.clear();
                }
                let Some(values) = json.get("values").and_then(|v| v.as_array()) else { continue };
                for v in values {
                    let (raw_id, required) = match v {
                        serde_json::Value::String(s) => (s.as_str(), true),
                        serde_json::Value::Object(o) => {
                            let Some(id) = o.get("id").and_then(|v| v.as_str()) else { continue };
                            (id, o.get("required").and_then(|v| v.as_bool()).unwrap_or(true))
                        }
                        _ => continue,
                    };
                    let (is_tag, name) = match raw_id.strip_prefix('#') {
                        Some(rest) => (true, rest),
                        None => (false, raw_id),
                    };
                    let Ok(parsed) = name.parse::<Identifier>() else { continue };
                    entries.push(TagEntry { id: parsed, is_tag, required });
                }
            }
            raw.insert(id.clone(), entries);
        }

        // `TagLoader.build`: resolve element and `#tag` references
        // (`DependencySorter` order — repeat until nothing new resolves); a tag
        // with an unresolved required reference is dropped with the vanilla
        // error.
        let mut tags: HashMap<Identifier, Vec<Identifier>> = HashMap::new();
        let mut pending: Vec<Identifier> = raw.keys().cloned().collect();
        pending.sort_by_key(|id| id.to_string());
        loop {
            let before = tags.len();
            let mut next: Vec<Identifier> = Vec::new();
            for id in pending {
                if tags.contains_key(&id) {
                    continue;
                }
                let mut out: Vec<Identifier> = Vec::new();
                let mut ok = true;
                for e in raw.get(&id).map(Vec::as_slice).unwrap_or(&[]) {
                    if e.is_tag {
                        match tags.get(&e.id) {
                            Some(list) => {
                                for f in list {
                                    if !out.contains(f) {
                                        out.push(f.clone());
                                    }
                                }
                            }
                            None if e.required => {
                                ok = false;
                                break;
                            }
                            None => {}
                        }
                    } else if index.contains_key(&e.id) {
                        if !out.contains(&e.id) {
                            out.push(e.id.clone());
                        }
                    } else if e.required {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    tags.insert(id, out);
                } else {
                    next.push(id);
                }
            }
            // No progress this pass: the rest reference something that never loads.
            if next.is_empty() || tags.len() == before {
                for id in &next {
                    tracing::error!("Couldn't load tag {id} as it is missing following references");
                }
                break;
            }
            pending = next;
        }

        let ticking = tags.get(&Identifier::vanilla("tick")).cloned().unwrap_or_default();
        Self { functions, index, tags, ticking, load_pending: true }
    }
}

// ---------------------------------------------------------------------------
// TimerQueue (scheduled events)
// ---------------------------------------------------------------------------

/// `TimerCallback` — the two `TimerCallbacks.SERVER_CALLBACKS` registrations
/// (`TimerCallbacks`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimerCallback {
    /// `minecraft:function` (`FunctionCallback`).
    Function(Identifier),
    /// `minecraft:function_tag` (`FunctionTagCallback`).
    FunctionTag(Identifier),
}

/// One `TimerQueue.Event` (`TimerQueue`).
#[derive(Clone, Debug)]
pub struct ScheduledEvent {
    pub trigger_time: i64,
    /// `sequentialId` — orders events firing on the same tick.
    pub sequential: u64,
    pub id: String,
    pub callback: TimerCallback,
}

/// `TimerQueue` (`TimerQueue`).
#[derive(Default)]
pub struct TimerQueue {
    events: Vec<ScheduledEvent>,
    next_sequential: u64,
    dirty: bool,
}

/// `<world>/data/minecraft/scheduled_events.dat`
/// (`LevelDatToSavedDataFileFix`).
const SCHEDULED_FILE: &str = "data/minecraft/scheduled_events.dat";

impl TimerQueue {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Open the queue for `world_dir`: the 26.2 saved-data file, else the 26.1
    /// `level.dat` list (`LevelDatToSavedDataPreparationFix`).
    pub fn load(world_dir: &Path) -> Self {
        let mut q = Self::default();
        if let Ok(bytes) = std::fs::read(world_dir.join(SCHEDULED_FILE)) {
            if let Ok((_n, root)) = mc_nbt::read_gzip_named(&bytes) {
                if let Some(data) = root.get_compound("data") {
                    q.read_events(data.get_list("events"));
                    // `SavedDataStorage.computeIfAbsent` -> `set(type, data)`
                    // marks the instance dirty (`SavedDataStorage`),
                    // so vanilla rewrites the file even when the list is empty.
                    // A clean queue left `scheduled_events.dat` absent from
                    // every world.
                    q.dirty = true;
                    return q;
                }
            }
        }
        if let Ok(bytes) = std::fs::read(world_dir.join("level.dat")) {
            if let Ok((_n, root)) = mc_nbt::read_gzip_named(&bytes) {
                if let Some(data) = root.get_compound("Data") {
                    let legacy: Vec<Compound> = data
                        .get_list("ScheduledEvents")
                        .map(|l| l.iter().filter_map(Tag::as_compound).cloned().collect())
                        .unwrap_or_default();
                    for c in &legacy {
                        let name = c.get_str("Name").unwrap_or_default();
                        let time = c.get_long("TriggerTime").unwrap_or(0);
                        let Some(cb) = c.get_compound("Callback") else { continue };
                        let ty = cb.get_str("Type").unwrap_or_default();
                        let Ok(id) = cb.get_str("Name").unwrap_or_default().parse::<Identifier>() else {
                            continue;
                        };
                        let callback = if ty.trim_start_matches("minecraft:") == "function_tag" {
                            TimerCallback::FunctionTag(id)
                        } else {
                            TimerCallback::Function(id)
                        };
                        q.push(name.to_string(), time, callback);
                    }
                }
            }
        }
        // No file at all: a fresh instance, dirty by the same rule.
        q.dirty = true;
        q
    }

    fn read_events(&mut self, list: Option<&mc_nbt::List>) {
        let Some(list) = list else { return };
        for e in list.iter() {
            let Some(c) = e.as_compound() else { continue };
            let time = c.get_long("trigger_time").unwrap_or(0);
            let id = c.get_str("id").unwrap_or_default().to_string();
            let Some(cb) = c.get_compound("callback") else { continue };
            let ty = cb.get_str("type").unwrap_or_default();
            let Some(cb_id) = cb.get_str("id").and_then(|s| s.parse::<Identifier>().ok()) else {
                continue;
            };
            let callback = if ty.trim_start_matches("minecraft:") == "function_tag" {
                TimerCallback::FunctionTag(cb_id)
            } else {
                TimerCallback::Function(cb_id)
            };
            self.push(id, time, callback);
        }
    }

    fn push(&mut self, id: String, time: i64, callback: TimerCallback) {
        self.next_sequential += 1;
        self.events.push(ScheduledEvent {
            trigger_time: time,
            sequential: self.next_sequential,
            id,
            callback,
        });
    }

    /// `TimerQueue.schedule`: a duplicate `(id, time)` is a no-op.
    pub fn schedule(&mut self, id: &str, time: i64, callback: TimerCallback) {
        if self.events.iter().any(|e| e.id == id && e.trigger_time == time) {
            return;
        }
        self.push(id.to_string(), time, callback);
        self.dirty = true;
    }

    /// `TimerQueue.remove`: the number of events removed.
    pub fn remove(&mut self, id: &str) -> usize {
        let before = self.events.len();
        self.events.retain(|e| e.id != id);
        let removed = before - self.events.len();
        if removed > 0 {
            self.dirty = true;
        }
        removed
    }

    /// `TimerQueue.getEventsIds`.
    pub fn ids(&self) -> Vec<String> {
        let mut out: Vec<String> = self.events.iter().map(|e| e.id.clone()).collect();
        out.sort();
        out.dedup();
        out
    }

    /// `TimerQueue.tick`, queue half: remove and return every event
    /// due at `now`, in `(trigger_time, sequentialId)` order. The caller fires
    /// them after the queue is released, so a callback may schedule more.
    pub fn take_due(&mut self, now: i64) -> Vec<ScheduledEvent> {
        if self.events.is_empty() {
            return Vec::new();
        }
        self.events.sort_by(|a, b| {
            a.trigger_time.cmp(&b.trigger_time).then(a.sequential.cmp(&b.sequential))
        });
        let due = self.events.partition_point(|e| e.trigger_time <= now);
        if due == 0 {
            return Vec::new();
        }
        self.dirty = true;
        self.events.drain(..due).collect()
    }

    /// `SavedDataStorage.save` for the dirty queue.
    pub fn save(&mut self, world_dir: &Path) {
        if !self.dirty {
            return;
        }
        let mut sorted = self.events.clone();
        sorted.sort_by(|a, b| {
            a.trigger_time.cmp(&b.trigger_time).then(a.sequential.cmp(&b.sequential))
        });
        let mut events = mc_nbt::List::new();
        for e in &sorted {
            let mut cb = Compound::new();
            match &e.callback {
                TimerCallback::Function(id) => {
                    cb.put_str("type", "minecraft:function");
                    cb.put_str("id", id.to_string());
                }
                TimerCallback::FunctionTag(id) => {
                    cb.put_str("type", "minecraft:function_tag");
                    cb.put_str("id", id.to_string());
                }
            }
            let mut c = Compound::new();
            c.put_long("trigger_time", e.trigger_time);
            c.put_str("id", e.id.clone());
            c.insert("callback", Tag::Compound(cb));
            events.push(Tag::Compound(c));
        }
        let mut data = Compound::new();
        data.insert("events", Tag::List(events));
        let mut root = Compound::new();
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        root.insert("data", Tag::Compound(data));
        let path = world_dir.join(SCHEDULED_FILE);
        match mc_nbt::write_gzip_named("", &root) {
            Ok(bytes) => {
                beichen_world::fswriter::write_atomic(path, bytes, "scheduled_events");
                self.dirty = false;
            }
            Err(e) => tracing::warn!("scheduled_events: encode failed: {e}"),
        }
    }
}

