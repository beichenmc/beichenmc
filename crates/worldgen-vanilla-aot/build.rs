//! Compile-time JSON -> Rust AOT transpiler for the vanilla 26.3 Overworld
//! and Nether density functions (`overworld/final_density`,
//! `overworld/preliminary_surface_level`, `overworld/ore_vein/*`, and
//! `nether` `final_density`).

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnaryKind {
    Abs, Square, Cube, Sqrt, HalfNegative, QuarterNegative,
    Reciprocal, Negate, Squeeze, Log, Sign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryKind { Add, Sub, Mul, Div, Min, Max }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis { X, Y, Z }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TilingMode { ClampToEdge, Repeat, MirroredRepeat }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShiftKind { Shift, ShiftA, ShiftB }

#[derive(Clone, Debug)]
struct Spline {
    coordinate: u32,
    locations: Vec<f32>,
    values: Vec<SplineValue>,
    derivatives: Vec<f32>,
}

#[derive(Clone, Debug)]
enum SplineValue {
    Constant(f32),
    Multi(Box<Spline>),
}

#[derive(Clone, Debug)]
enum Node {
    Constant(f32),
    Unary(UnaryKind, u32),
    Binary(BinaryKind, u32, u32),
    BinaryConst(BinaryKind, u32, f32, bool),
    Clamp { input: u32, min: f32, max: f32 },
    Lerp { alpha: u32, first: u32, second: u32 },
    Gradient {
        axis: Axis, tiling: TilingMode,
        from_coordinate: i32, to_coordinate: i32,
        from_value: f32, to_value: f32,
    },
    Slice { axis: Axis, coordinate: i32, input: u32 },
    Noise {
        noise_id: usize, xz_scale: f64, y_scale: f64,
        shift_x: Option<u32>, shift_z: Option<u32>,
    },
    Shift { kind: ShiftKind, noise_id: usize },
    BlendAlpha,
    BlendOffset,
    Beardifier,
    BlendDensity(u32),
    RangeChoice {
        input: u32, min_inclusive: f32, max_exclusive: f32,
        when_in_range: u32, when_out_of_range: u32,
    },
    IntervalSelect { input: u32, thresholds: Vec<f32>, functions: Vec<u32> },
    Spline(Box<Spline>),
    Cache(u32),
    Interpolated { input: u32, cell_size_xz: i32, cell_size_y: i32 },
    FindTopSurface { density: u32, upper_bound: u32, lower_bound: i32, cell_height: i32 },
    OldBlendedNoise { y_scale: f64, smear_scale_multiplier: f64 },
}

fn compute_normal_noise_range_max(v: &Value) -> f32 {
    let base_amplitude = v.get("base_amplitude").and_then(|x| x.as_f64()).unwrap_or(1.0);
    let base_octave = v.get("base_octave").and_then(|x| x.as_i64()).unwrap_or(0) as i32;
    let mods: Vec<f64> = v
        .get("amplitude_modifiers")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().map(|x| x.as_f64().unwrap()).collect())
        .unwrap_or_default();
    let octave_count = v
        .get("octave_count")
        .and_then(|x| x.as_i64())
        .map(|x| x as i32)
        .unwrap_or_else(|| if mods.is_empty() { 1 } else { mods.len() as i32 });
    let norm_mode = v.get("normalize").and_then(|x| x.as_str()).unwrap_or("enabled");

    let normalize = norm_mode != "disabled";
    let mut frequency = 2.0f64.powi(base_octave);
    let mut amplitude = base_amplitude;
    if normalize {
        amplitude *= 0.5f64.powf(-(octave_count as f64 - 1.0))
            / (0.5f64.powf(-(octave_count as f64)) - 1.0);
    }
    let mut octaves: Vec<(f64, f64)> = Vec::new();
    for i in 0..octave_count {
        let m = if mods.is_empty() { 1.0 } else { mods[i as usize] };
        if m != 0.0 {
            octaves.push((frequency, amplitude * m));
        }
        frequency *= 2.0;
        amplitude *= 0.5;
    }
    let target_amplitude: f64 = octaves.iter().map(|&(_, a)| a.abs()).sum();
    let mut variance = 0.0f64;
    for &(_, a) in &octaves {
        let dev = 0.2702247831245211 * a.abs();
        variance += dev * dev;
    }
    let input_dev = variance.sqrt();
    let mut norm_factor = if input_dev == 0.0 {
        0.0
    } else {
        (target_amplitude * 0.3333333333333333) / (input_dev * 2.0f64.sqrt())
    };
    if norm_mode == "legacy" && norm_factor != 0.0 {
        let (mut min_o, mut max_o) = (i32::MAX, i32::MIN);
        for i in 0..octave_count {
            let m = if mods.is_empty() { 1.0 } else { mods[i as usize] };
            if m != 0.0 {
                min_o = min_o.min(i);
                max_o = max_o.max(i);
            }
        }
        let span = max_o.wrapping_sub(min_o);
        let expected_dev = 0.1 * (1.0 + 1.0 / (span as f64 + 1.0));
        norm_factor = base_amplitude * 0.5 * 0.3333333333333333 / expected_dev;
    }
    let mut total = 0.0f32;
    for &(_, a) in &octaves {
        let vf = (norm_factor * a) as f32;
        total += 2.0f32 * vf.abs();
        total += 2.0f32 * vf.abs();
    }
    total
}

fn compute_blended_noise_range_max(y_scale: f64, smear_scale_multiplier: f64) -> f32 {
    let y_mult = 684.412 * y_scale;
    let fudge_base = y_mult * smear_scale_multiplier;
    let max_val = 0.9999847412109375f64;
    let mut sum_amp = 0.0f64;
    let mut a = 1.0f64;
    for _ in 0..16 { sum_amp += a; a *= 0.5; }
    let scale = max_val / sum_amp;
    let mut total = 0.0f32;
    let mut freq = 2.0f64.powi(-15);
    let mut amp = 1.0f64;
    for _ in 0..16 {
        let fudge = fudge_base * freq;
        let r = (fudge.abs() + 2.0) as f32;
        total += r * ((amp * scale) as f32).abs();
        freq *= 2.0;
        amp *= 0.5;
    }
    total
}

struct Graph {
    nodes: Vec<Node>,
    min_v: Vec<f32>,
    max_v: Vec<f32>,
    y_inv: Vec<bool>,
    root: u32,
}

struct Compiler<'a> {
    density_json: &'a BTreeMap<String, Value>,
    noise_ranges: &'a BTreeMap<String, f32>,
    noise_table: &'a mut Vec<String>,
    noise_ids: &'a mut HashMap<String, usize>,
    nodes: Vec<Node>,
    named: HashMap<String, u32>,
}

fn canon(id: &str) -> String {
    if id.contains(':') { id.to_string() } else { format!("minecraft:{id}") }
}

fn ty_name(t: &str) -> &str { t.strip_prefix("minecraft:").unwrap_or(t) }

fn is_zero_reference(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.strip_prefix("minecraft:").unwrap_or(s) == "zero",
        _ => false,
    }
}

impl<'a> Compiler<'a> {
    fn new(
        density_json: &'a BTreeMap<String, Value>,
        noise_ranges: &'a BTreeMap<String, f32>,
        noise_table: &'a mut Vec<String>,
        noise_ids: &'a mut HashMap<String, usize>,
    ) -> Self {
        Self {
            density_json, noise_ranges, noise_table, noise_ids,
            nodes: Vec::new(), named: HashMap::new(),
        }
    }

    fn push(&mut self, n: Node) -> u32 {
        let i = self.nodes.len() as u32;
        self.nodes.push(n);
        i
    }

    fn intern_noise(&mut self, v: &Value) -> usize {
        let id = canon(v.as_str().expect("noise id string"));
        if let Some(&idx) = self.noise_ids.get(&id) { return idx; }
        let idx = self.noise_table.len();
        self.noise_table.push(id.clone());
        self.noise_ids.insert(id, idx);
        idx
    }

    fn compile_named(&mut self, name: &str) -> u32 {
        let key = canon(name);
        if let Some(&idx) = self.named.get(&key) { return idx; }
        let json = self.density_json.get(&key).unwrap_or_else(|| panic!("unknown df {key}")).clone();
        let idx = self.compile_value(&json);
        self.named.insert(key, idx);
        idx
    }

    fn compile_value(&mut self, v: &Value) -> u32 {
        if let Some(n) = v.as_f64() { return self.push(Node::Constant(n as f32)); }
        if let Some(s) = v.as_str() { return self.compile_named(s); }
        let t = ty_name(v["type"].as_str().expect("density type"));
        match t {
            "constant" => self.push(Node::Constant(v["value"].as_f64().unwrap() as f32)),
            "abs" => self.unary(UnaryKind::Abs, v),
            "square" => self.unary(UnaryKind::Square, v),
            "cube" => self.unary(UnaryKind::Cube, v),
            "sqrt" => self.unary(UnaryKind::Sqrt, v),
            "half_negative" => self.unary(UnaryKind::HalfNegative, v),
            "quarter_negative" => self.unary(UnaryKind::QuarterNegative, v),
            "reciprocal" => self.unary(UnaryKind::Reciprocal, v),
            "negate" => self.unary(UnaryKind::Negate, v),
            "squeeze" => self.unary(UnaryKind::Squeeze, v),
            "log" => self.unary(UnaryKind::Log, v),
            "sign" => self.unary(UnaryKind::Sign, v),
            "add" => self.binary(BinaryKind::Add, v),
            "sub" => self.binary(BinaryKind::Sub, v),
            "mul" => self.binary(BinaryKind::Mul, v),
            "div" => self.binary(BinaryKind::Div, v),
            "min" => self.binary(BinaryKind::Min, v),
            "max" => self.binary(BinaryKind::Max, v),
            "clamp" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Clamp { input, min: v["min"].as_f64().unwrap() as f32, max: v["max"].as_f64().unwrap() as f32 })
            }
            "lerp" => {
                let alpha = self.compile_value(&v["alpha"]);
                let first = self.compile_value(&v["first"]);
                let second = self.compile_value(&v["second"]);
                self.push(Node::Lerp { alpha, first, second })
            }
            "gradient" => {
                let axis = match v["axis"].as_str().unwrap() { "x" => Axis::X, "y" => Axis::Y, "z" => Axis::Z, o => panic!("{o}") };
                let tiling = match v.get("tiling").and_then(|t| t.as_str()) {
                    None | Some("clamp_to_edge") => TilingMode::ClampToEdge,
                    Some("repeat") => TilingMode::Repeat,
                    Some("mirrored_repeat") => TilingMode::MirroredRepeat,
                    Some(o) => panic!("{o}"),
                };
                self.push(Node::Gradient {
                    axis, tiling,
                    from_coordinate: v["from_coordinate"].as_i64().unwrap() as i32,
                    to_coordinate: v["to_coordinate"].as_i64().unwrap() as i32,
                    from_value: v["from_value"].as_f64().unwrap() as f32,
                    to_value: v["to_value"].as_f64().unwrap() as f32,
                })
            }
            "slice" => {
                let input = self.compile_value(&v["input"]);
                let axis = match v["axis"].as_str().unwrap() { "x" => Axis::X, "y" => Axis::Y, "z" => Axis::Z, o => panic!("{o}") };
                self.push(Node::Slice { axis, coordinate: v["coordinate"].as_i64().unwrap() as i32, input })
            }
            "interpolated" => {
                let input = self.compile_value(&v["input"]);
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: v["cell_size_xz"].as_i64().unwrap() as i32,
                    cell_size_y: v["cell_size_y"].as_i64().unwrap() as i32,
                })
            }
            "upscale" => {
                let input = self.compile_value(&v["input"]);
                let cx = v["x"]["cell_size"].as_i64().unwrap() as i32;
                let cy = v["y"]["cell_size"].as_i64().unwrap() as i32;
                let cz = v["z"]["cell_size"].as_i64().unwrap() as i32;
                assert_eq!(cx, cz, "asymmetric upscale x/z cell_size unsupported in AOT");
                self.push(Node::Interpolated {
                    input,
                    cell_size_xz: cx,
                    cell_size_y: cy,
                })
            }
            "cache" => { let input = self.compile_value(&v["input"]); self.push(Node::Cache(input)) }
            "blend_alpha" => self.push(Node::BlendAlpha),
            "blend_offset" => self.push(Node::BlendOffset),
            "blend_density" => { let input = self.compile_value(&v["input"]); self.push(Node::BlendDensity(input)) }
            "beardifier" => self.push(Node::Beardifier),
            "noise" => {
                let noise_id = self.intern_noise(&v["noise"]);
                let xz_scale = v["xz_scale"].as_f64().unwrap();
                let y_scale = v["y_scale"].as_f64().unwrap();
                let shift_x = self.optional_shift(v.get("shift_x"));
                let shift_z = self.optional_shift(v.get("shift_z"));
                self.push(Node::Noise { noise_id, xz_scale, y_scale, shift_x, shift_z })
            }
            "shift" => { let noise_id = self.intern_noise(&v["noise"]); self.push(Node::Shift { kind: ShiftKind::Shift, noise_id }) }
            "shift_a" => { let noise_id = self.intern_noise(&v["noise"]); self.push(Node::Shift { kind: ShiftKind::ShiftA, noise_id }) }
            "shift_b" => { let noise_id = self.intern_noise(&v["noise"]); self.push(Node::Shift { kind: ShiftKind::ShiftB, noise_id }) }
            "range_choice" => {
                let input = self.compile_value(&v["input"]);
                let when_in_range = self.compile_value(&v["when_in_range"]);
                let when_out_of_range = self.compile_value(&v["when_out_of_range"]);
                self.push(Node::RangeChoice {
                    input,
                    min_inclusive: v["min_inclusive"].as_f64().unwrap() as f32,
                    max_exclusive: v["max_exclusive"].as_f64().unwrap() as f32,
                    when_in_range, when_out_of_range,
                })
            }
            "interval_select" => {
                let input = self.compile_value(&v["input"]);
                let thresholds = v["thresholds"].as_array().unwrap().iter().map(|t| t.as_f64().unwrap() as f32).collect();
                let functions = v["functions"].as_array().unwrap().iter().map(|f| self.compile_value(f)).collect();
                self.push(Node::IntervalSelect { input, thresholds, functions })
            }
            "spline" => { let s = self.compile_spline(&v["spline"]); self.push(Node::Spline(Box::new(s))) }
            "old_blended_noise" => self.push(Node::OldBlendedNoise {
                y_scale: v["y_scale"].as_f64().unwrap(),
                smear_scale_multiplier: v["smear_scale_multiplier"].as_f64().unwrap(),
            }),
            "find_top_surface" => {
                let density = self.compile_value(&v["density"]);
                let upper_bound = self.compile_value(&v["upper_bound"]);
                self.push(Node::FindTopSurface {
                    density, upper_bound,
                    lower_bound: v["lower_bound"].as_i64().unwrap() as i32,
                    cell_height: v["cell_height"].as_i64().unwrap() as i32,
                })
            }
            other => panic!("unsupported overworld AOT density type: {other}"),
        }
    }

    fn optional_shift(&mut self, v: Option<&Value>) -> Option<u32> {
        let v = v?;
        if is_zero_reference(v) { return None; }
        let idx = self.compile_value(v);
        match self.nodes[idx as usize] { Node::Constant(c) if c == 0.0 => None, _ => Some(idx) }
    }

    fn unary(&mut self, kind: UnaryKind, v: &Value) -> u32 {
        let input = self.compile_value(&v["input"]);
        self.push(Node::Unary(kind, input))
    }

    fn binary(&mut self, kind: BinaryKind, v: &Value) -> u32 {
        let (left_v, right_v) = (&v["left"], &v["right"]);
        match (left_v.as_f64(), right_v.as_f64()) {
            (Some(c), _) => {
                let other = self.compile_value(right_v);
                self.push(Node::BinaryConst(kind, other, c as f32, true))
            }
            (None, Some(c)) => {
                let other = self.compile_value(left_v);
                if kind == BinaryKind::Div {
                    return self.push(Node::BinaryConst(BinaryKind::Mul, other, 1.0 / c as f32, false));
                }
                self.push(Node::BinaryConst(kind, other, c as f32, false))
            }
            (None, None) => {
                let a = self.compile_value(left_v);
                let b = self.compile_value(right_v);
                self.push(Node::Binary(kind, a, b))
            }
        }
    }

    fn compile_spline(&mut self, v: &Value) -> Spline {
        let coordinate = self.compile_value(&v["coordinate"]);
        let (mut locations, mut values, mut derivatives) = (Vec::new(), Vec::new(), Vec::new());
        for p in v["points"].as_array().unwrap() {
            locations.push(p["location"].as_f64().unwrap() as f32);
            derivatives.push(p["derivative"].as_f64().unwrap() as f32);
            let val = &p["value"];
            if val.is_object() && val.get("coordinate").is_some() {
                values.push(SplineValue::Multi(Box::new(self.compile_spline(val))));
            } else {
                values.push(SplineValue::Constant(val.as_f64().unwrap() as f32));
            }
        }
        Spline { coordinate, locations, values, derivatives }
    }

    fn finish(self, root: u32) -> Graph {
        let n = self.nodes.len();
        let (mut min_v, mut max_v, mut y_inv) = (vec![0.0f32; n], vec![0.0f32; n], vec![false; n]);
        for i in 0..n {
            let (lo, hi) = compute_node_bounds(&self.nodes[i], &min_v, &max_v, self.noise_table, self.noise_ranges);
            min_v[i] = lo; max_v[i] = hi;
            y_inv[i] = compute_y_inv(&self.nodes[i], &y_inv);
        }
        Graph { nodes: self.nodes, min_v, max_v, y_inv, root }
    }
}

fn compute_y_inv(node: &Node, y_inv: &[bool]) -> bool {
    match node {
        Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset => true,
        Node::Gradient { axis, .. } => !matches!(axis, Axis::Y),
        Node::Slice { axis: Axis::Y, .. } => true,
        Node::Slice { input, .. } | Node::Cache(input) | Node::Unary(_, input)
        | Node::BinaryConst(_, input, _, _) | Node::Clamp { input, .. }
        | Node::BlendDensity(input) => y_inv[*input as usize],
        Node::Binary(_, a, b) => y_inv[*a as usize] && y_inv[*b as usize],
        Node::Lerp { alpha, first, second } => y_inv[*alpha as usize] && y_inv[*first as usize] && y_inv[*second as usize],
        Node::Noise { y_scale, shift_x, shift_z, .. } => {
            *y_scale == 0.0 && shift_x.map_or(true, |s| y_inv[s as usize]) && shift_z.map_or(true, |s| y_inv[s as usize])
        }
        Node::Shift { kind, .. } => !matches!(kind, ShiftKind::Shift),
        Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
            y_inv[*input as usize] && y_inv[*when_in_range as usize] && y_inv[*when_out_of_range as usize]
        }
        Node::IntervalSelect { input, functions, .. } => y_inv[*input as usize] && functions.iter().all(|&f| y_inv[f as usize]),
        Node::Spline(s) => spline_y_inv(s, y_inv),
        Node::Beardifier | Node::Interpolated { .. } | Node::FindTopSurface { .. } | Node::OldBlendedNoise { .. } => false,
    }
}

fn spline_y_inv(s: &Spline, y_inv: &[bool]) -> bool {
    y_inv[s.coordinate as usize] && s.values.iter().all(|v| match v {
        SplineValue::Constant(_) => true,
        SplineValue::Multi(inner) => spline_y_inv(inner, y_inv),
    })
}

fn unary_apply(kind: UnaryKind, input: f32) -> f32 {
    match kind {
        UnaryKind::Abs => input.abs(),
        UnaryKind::Square => input * input,
        UnaryKind::Cube => input * input * input,
        UnaryKind::Sqrt => input.sqrt(),
        UnaryKind::HalfNegative => if input > 0.0 { input } else { input * 0.5 },
        UnaryKind::QuarterNegative => if input > 0.0 { input } else { input * 0.25 },
        UnaryKind::Reciprocal => 1.0 / input,
        UnaryKind::Negate => -input,
        UnaryKind::Squeeze => { let c = input.clamp(-1.0, 1.0); c / 2.0 - c * c * c / 24.0 }
        UnaryKind::Log => if input > 0.0 { input.ln().max(0.0) } else { 0.0 },
        UnaryKind::Sign => if input == 0.0 { 0.0 } else if input > 0.0 { 1.0 } else { -1.0 },
    }
}

fn mul_bounds(min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    let lo = (min1 * min2).min(min1 * max2).min(max1 * min2).min(max1 * max2);
    let hi = (min1 * min2).max(min1 * max2).max(max1 * min2).max(max1 * max2);
    (lo, hi)
}

fn binary_bounds(kind: BinaryKind, min1: f32, max1: f32, min2: f32, max2: f32) -> (f32, f32) {
    match kind {
        BinaryKind::Add => (min1 + min2, max1 + max2),
        BinaryKind::Sub => (min1 - max2, max1 - min2),
        BinaryKind::Mul => mul_bounds(min1, max1, min2, max2),
        BinaryKind::Div => if min2 > 0.0 || max2 < 0.0 { mul_bounds(min1, max1, 1.0 / max2, 1.0 / min2) } else { (f32::NEG_INFINITY, f32::INFINITY) },
        BinaryKind::Min => (min1.min(min2), max1.min(max2)),
        BinaryKind::Max => (min1.max(min2), max1.max(max2)),
    }
}

fn spline_bounds(s: &Spline) -> (f32, f32) {
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for v in &s.values {
        let (a, b) = match v { SplineValue::Constant(c) => (*c, *c), SplineValue::Multi(inner) => spline_bounds(inner) };
        lo = lo.min(a); hi = hi.max(b);
    }
    (lo, hi)
}

fn compute_node_bounds(n: &Node, min_v: &[f32], max_v: &[f32], noise_table: &[String], noise_ranges: &BTreeMap<String, f32>) -> (f32, f32) {
    let inf = f32::INFINITY;
    match n {
        Node::Constant(c) => (*c, *c),
        Node::Unary(kind, input) => {
            let (lo, hi) = (min_v[*input as usize], max_v[*input as usize]);
            match kind {
                UnaryKind::Abs => { let (a, b) = (lo.abs(), hi.abs()); if lo <= 0.0 && hi >= 0.0 { (0.0, a.max(b)) } else { (a.min(b), a.max(b)) } }
                UnaryKind::Square => { let (a, b) = (lo * lo, hi * hi); if lo <= 0.0 && hi >= 0.0 { (0.0, a.max(b)) } else { (a.min(b), a.max(b)) } }
                UnaryKind::Cube => (lo * lo * lo, hi * hi * hi),
                UnaryKind::Sqrt => { let (a, b) = (lo.max(0.0).sqrt(), hi.max(0.0).sqrt()); (a.min(b), a.max(b)) }
                UnaryKind::HalfNegative => (lo.min(lo * 0.5), hi.max(hi * 0.5)),
                UnaryKind::QuarterNegative => (lo.min(lo * 0.25), hi.max(hi * 0.25)),
                UnaryKind::Reciprocal => (-inf, inf),
                UnaryKind::Negate => (-hi, -lo),
                UnaryKind::Squeeze => { let (a, b) = (unary_apply(UnaryKind::Squeeze, lo), unary_apply(UnaryKind::Squeeze, hi)); (a.min(b), a.max(b)) }
                UnaryKind::Log => (unary_apply(UnaryKind::Log, lo), unary_apply(UnaryKind::Log, hi)),
                UnaryKind::Sign => (-1.0, 1.0),
            }
        }
        Node::Binary(kind, a, b) => binary_bounds(*kind, min_v[*a as usize], max_v[*a as usize], min_v[*b as usize], max_v[*b as usize]),
        Node::BinaryConst(kind, other, c, value_is_left) => {
            let (min1, max1, min2, max2) = if *value_is_left { (*c, *c, min_v[*other as usize], max_v[*other as usize]) } else { (min_v[*other as usize], max_v[*other as usize], *c, *c) };
            binary_bounds(*kind, min1, max1, min2, max2)
        }
        Node::Clamp { input, min, max } => (min_v[*input as usize].max(*min).min(*max), max_v[*input as usize].max(*min).min(*max)),
        Node::Lerp { first, second, .. } => (min_v[*first as usize].min(min_v[*second as usize]), max_v[*first as usize].max(max_v[*second as usize])),
        Node::Gradient { from_value, to_value, .. } => (from_value.min(*to_value), from_value.max(*to_value)),
        Node::Slice { input, .. } | Node::BlendDensity(input) | Node::Cache(input) | Node::Interpolated { input, .. } => (min_v[*input as usize], max_v[*input as usize]),
        Node::Noise { noise_id, .. } => { let m = noise_ranges[&noise_table[*noise_id]]; (-m, m) }
        Node::Shift { noise_id, .. } => { let m = noise_ranges[&noise_table[*noise_id]] * 4.0; (-m, m) }
        Node::BlendAlpha => (0.0, 1.0),
        Node::BlendOffset | Node::Beardifier => (-inf, inf),
        Node::RangeChoice { when_in_range, when_out_of_range, .. } => (min_v[*when_in_range as usize].min(min_v[*when_out_of_range as usize]), max_v[*when_in_range as usize].max(max_v[*when_out_of_range as usize])),
        Node::IntervalSelect { functions, .. } => (functions.iter().map(|&f| min_v[f as usize]).fold(inf, f32::min), functions.iter().map(|&f| max_v[f as usize]).fold(f32::NEG_INFINITY, f32::max)),
        Node::Spline(s) => spline_bounds(s),
        Node::FindTopSurface { lower_bound, .. } => (*lower_bound as f32, inf),
        Node::OldBlendedNoise { y_scale, smear_scale_multiplier } => { let m = compute_blended_noise_range_max(*y_scale, *smear_scale_multiplier); (-m, m) }
    }
}

fn f32_lit(v: f32) -> String { format!("f32::from_bits({:#010x}_u32)", v.to_bits()) }
fn f64_lit(v: f64) -> String { format!("f64::from_bits({:#018x}_u64)", v.to_bits()) }

struct SliceCodegen<'a> {
    g: &'a Graph,
    yinv_slot: HashMap<u32, usize>,
    yvar_slot: HashMap<u32, usize>,
    col_noise_slot: HashMap<(usize, u64), usize>,
    col_noise_list: Vec<(usize, f64)>,
    has_blended: bool,
    fn_nodes: Vec<u32>,
}

impl<'a> SliceCodegen<'a> {
    fn analyze(g: &'a Graph, root: u32) -> Self {
        let mut ref_count = vec![0usize; g.nodes.len()];
        let mut visited = vec![false; g.nodes.len()];
        fn visit(g: &Graph, idx: u32, rc: &mut [usize], vis: &mut [bool]) {
            rc[idx as usize] += 1;
            if vis[idx as usize] { return; }
            vis[idx as usize] = true;
            match &g.nodes[idx as usize] {
                Node::Unary(_, a) | Node::BinaryConst(_, a, _, _) | Node::Clamp { input: a, .. }
                | Node::Slice { input: a, .. } | Node::BlendDensity(a) | Node::Cache(a)
                | Node::Interpolated { input: a, .. } => visit(g, *a, rc, vis),
                Node::Binary(_, a, b) => { visit(g, *a, rc, vis); visit(g, *b, rc, vis); }
                Node::Lerp { alpha, first, second } => { visit(g, *alpha, rc, vis); visit(g, *first, rc, vis); visit(g, *second, rc, vis); }
                Node::Noise { shift_x, shift_z, .. } => {
                    if let Some(sx) = shift_x { visit(g, *sx, rc, vis); }
                    if let Some(sz) = shift_z { visit(g, *sz, rc, vis); }
                }
                Node::RangeChoice { input, when_in_range, when_out_of_range, .. } => {
                    visit(g, *input, rc, vis); visit(g, *when_in_range, rc, vis); visit(g, *when_out_of_range, rc, vis);
                }
                Node::IntervalSelect { input, functions, .. } => {
                    visit(g, *input, rc, vis);
                    for &f in functions { visit(g, f, rc, vis); }
                }
                Node::Spline(s) => {
                    fn visit_sp(g: &Graph, s: &Spline, rc: &mut [usize], vis: &mut [bool]) {
                        visit(g, s.coordinate, rc, vis);
                        for v in &s.values { if let SplineValue::Multi(inner) = v { visit_sp(g, inner, rc, vis); } }
                    }
                    visit_sp(g, s, rc, vis);
                }
                Node::FindTopSurface { density, upper_bound, .. } => { visit(g, *density, rc, vis); visit(g, *upper_bound, rc, vis); }
                _ => {}
            }
        }
        visit(g, root, &mut ref_count, &mut visited);

        let (mut yinv_slot, mut yvar_slot) = (HashMap::new(), HashMap::new());
        let (mut col_noise_slot, mut col_noise_list) = (HashMap::new(), Vec::new());
        let mut has_blended = false;
        let mut fn_nodes = Vec::new();
        for i in 0..g.nodes.len() {
            if !visited[i] { continue; }
            let idx = i as u32;
            let node = &g.nodes[i];
            if matches!(node, Node::OldBlendedNoise { .. }) { has_blended = true; }
            if let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = node {
                if *y_scale != 0.0 {
                    let key = (*noise_id, xz_scale.to_bits());
                    if !col_noise_slot.contains_key(&key) {
                        col_noise_slot.insert(key, col_noise_list.len());
                        col_noise_list.push((*noise_id, *xz_scale));
                    }
                }
            }
            let is_trivial = matches!(node, Node::Constant(_) | Node::BlendAlpha | Node::BlendOffset | Node::Gradient { .. });
            if g.y_inv[i] && !is_trivial {
                if matches!(node, Node::Cache(_) | Node::Spline(_) | Node::Noise { .. } | Node::Shift { .. }) || ref_count[i] > 1 {
                    yinv_slot.insert(idx, yinv_slot.len());
                    fn_nodes.push(idx);
                }
            } else if !g.y_inv[i] && !is_trivial && (matches!(node, Node::Cache(_)) || ref_count[i] > 1) {
                yvar_slot.insert(idx, yvar_slot.len());
                fn_nodes.push(idx);
            }
        }
        Self { g, yinv_slot, yvar_slot, col_noise_slot, col_noise_list, has_blended, fn_nodes }
    }

    fn emit_struct(&self, struct_name: &str, root: u32, is_column_slice: bool, noises_trait: &str, out: &mut String) {
        let (nyi, nyv, ncn) = (self.yinv_slot.len(), self.yvar_slot.len(), self.col_noise_list.len());
        writeln!(out, "struct {struct_name}<'a, N: {noises_trait}> {{").unwrap();
        writeln!(out, "    noises: &'a N, x: i32, z: i32,").unwrap();
        if nyi > 0 { writeln!(out, "    yinv: [Option<f32>; {nyi}],").unwrap(); }
        if nyv > 0 { writeln!(out, "    yvar: [Option<f32>; {nyv}],").unwrap(); }
        if ncn > 0 { writeln!(out, "    ncols: [Option<N::Col>; {ncn}],").unwrap(); }
        if self.has_blended { writeln!(out, "    blended_col: Option<N::BlendedCol>,").unwrap(); }
        writeln!(out, "}}").unwrap();
        writeln!(out, "#[allow(clippy::all, unused_parens, unused_variables)]").unwrap();
        writeln!(out, "impl<'a, N: {noises_trait}> {struct_name}<'a, N> {{").unwrap();
        writeln!(out, "    #[inline] fn new(noises: &'a N, x: i32, z: i32) -> Self {{ Self {{ noises, x, z,").unwrap();
        if nyi > 0 { writeln!(out, "        yinv: [None; {nyi}],").unwrap(); }
        if nyv > 0 { writeln!(out, "        yvar: [None; {nyv}],").unwrap(); }
        if ncn > 0 { writeln!(out, "        ncols: [const {{ None }}; {ncn}],").unwrap(); }
        if self.has_blended { writeln!(out, "        blended_col: None,").unwrap(); }
        writeln!(out, "    }} }}").unwrap();
        if is_column_slice && nyv > 0 {
            writeln!(out, "    #[inline(always)] fn reset_y(&mut self) {{ self.yvar = [None; {nyv}]; }}").unwrap();
        }
        for (slot, &(noise_id, xz_scale)) in self.col_noise_list.iter().enumerate() {
            writeln!(out, "    #[inline] fn sample_ncol_{slot}(&mut self, y_scaled: f64) -> f32 {{").unwrap();
            writeln!(out, "        let col = self.ncols[{slot}].get_or_insert_with(|| self.noises.prepare_col({noise_id}, self.x as f64 * {}, self.z as f64 * {}));", f64_lit(xz_scale), f64_lit(xz_scale)).unwrap();
            writeln!(out, "        self.noises.sample_col({noise_id}, col, y_scaled)").unwrap();
            writeln!(out, "    }}").unwrap();
        }
        if self.has_blended {
            writeln!(out, "    #[inline] fn sample_blended(&mut self, y: i32) -> f32 {{").unwrap();
            writeln!(out, "        let col = self.blended_col.get_or_insert_with(|| self.noises.prepare_blended_col(self.x, self.z));").unwrap();
            writeln!(out, "        self.noises.sample_blended_col(col, y)").unwrap();
            writeln!(out, "    }}").unwrap();
        }
        let mut spline_fns = String::new();
        let mut spline_counter = 0usize;
        for &idx in &self.fn_nodes {
            let body = self.emit_node_body(idx, &mut spline_fns, &mut spline_counter);
            if let Some(&slot) = self.yinv_slot.get(&idx) {
                writeln!(out, "    #[inline] fn n_{idx}(&mut self) -> f32 {{ if let Some(v) = self.yinv[{slot}] {{ return v; }} let y = 0i32; let v = {body}; self.yinv[{slot}] = Some(v); v }}").unwrap();
            } else if let Some(&slot) = self.yvar_slot.get(&idx) {
                writeln!(out, "    #[inline] fn n_{idx}(&mut self, y: i32) -> f32 {{ if let Some(v) = self.yvar[{slot}] {{ return v; }} let v = {body}; self.yvar[{slot}] = Some(v); v }}").unwrap();
            }
        }
        let root_expr = self.emit_ref(root, &mut spline_fns, &mut spline_counter);
        out.push_str(&spline_fns);
        writeln!(out, "    #[inline(always)] fn eval_root(&mut self, y: i32) -> f32 {{ {root_expr} }}").unwrap();
        writeln!(out, "}}").unwrap();
    }

    fn emit_ref(&self, idx: u32, sf: &mut String, sc: &mut usize) -> String {
        if self.yinv_slot.contains_key(&idx) { return format!("self.n_{idx}()"); }
        if self.yvar_slot.contains_key(&idx) { return format!("self.n_{idx}(y)"); }
        self.emit_node_body(idx, sf, sc)
    }

    fn emit_node_body(&self, idx: u32, sf: &mut String, sc: &mut usize) -> String {
        match &self.g.nodes[idx as usize] {
            Node::Constant(c) => f32_lit(*c),
            Node::BlendAlpha => f32_lit(1.0),
            Node::BlendOffset | Node::Beardifier => f32_lit(0.0),
            Node::BlendDensity(inner) | Node::Cache(inner) => self.emit_ref(*inner, sf, sc),
            Node::Unary(kind, input) => emit_unary(*kind, &self.emit_ref(*input, sf, sc)),
            Node::Binary(kind, a, b) => emit_binary(*kind, &self.emit_ref(*a, sf, sc), &self.emit_ref(*b, sf, sc), Some((self.g.min_v[*b as usize], self.g.max_v[*b as usize]))),
            Node::BinaryConst(kind, other, c, left) => {
                let (eo, ec) = (self.emit_ref(*other, sf, sc), f32_lit(*c));
                if *left { emit_binary(*kind, &ec, &eo, None) } else { emit_binary(*kind, &eo, &ec, None) }
            }
            Node::Clamp { input, min, max } => format!("clamp_f32({}, {}, {})", self.emit_ref(*input, sf, sc), f32_lit(*min), f32_lit(*max)),
            Node::Lerp { alpha, first, second } => {
                let (ea, ef, es) = (self.emit_ref(*alpha, sf, sc), self.emit_ref(*first, sf, sc), self.emit_ref(*second, sf, sc));
                format!("{{ let a = {ea}; if a == 0.0f32 {{ {ef} }} else if a == 1.0f32 {{ {es} }} else {{ lerp_f32(a, {ef}, {es}) }} }}")
            }
            Node::Gradient { axis, tiling, from_coordinate, to_coordinate, from_value, to_value } => {
                let coord = match axis { Axis::X => "self.x", Axis::Y => "y", Axis::Z => "self.z" };
                emit_gradient(coord, *tiling, *from_coordinate, *to_coordinate, *from_value, *to_value)
            }
            Node::Slice { axis: Axis::Y, coordinate, input } => format!("{{ let y = {coordinate}i32; {} }}", self.emit_ref(*input, sf, sc)),
            Node::Slice { .. } => panic!("unexpected X/Z slice"),
            Node::Noise { noise_id, xz_scale, y_scale, shift_x, shift_z } => {
                if shift_x.is_none() && shift_z.is_none() && *y_scale != 0.0 {
                    let slot = self.col_noise_slot[&(*noise_id, xz_scale.to_bits())];
                    format!("self.sample_ncol_{slot}(y as f64 * {})", f64_lit(*y_scale))
                } else {
                    let sx = match shift_x { None => format!("self.x as f64 * {} + 0.0", f64_lit(*xz_scale)), Some(s) => format!("self.x as f64 * {} + ({}) as f64", f64_lit(*xz_scale), self.emit_ref(*s, sf, sc)) };
                    let sy = if *y_scale == 0.0 { "0.0f64".to_string() } else { format!("y as f64 * {}", f64_lit(*y_scale)) };
                    let sz = match shift_z { None => format!("self.z as f64 * {} + 0.0", f64_lit(*xz_scale)), Some(s) => format!("self.z as f64 * {} + ({}) as f64", f64_lit(*xz_scale), self.emit_ref(*s, sf, sc)) };
                    format!("self.noises.noise({noise_id}, {sx}, {sy}, {sz})")
                }
            }
            Node::Shift { kind, noise_id } => match kind {
                ShiftKind::Shift => format!("4.0f32 * self.noises.noise({noise_id}, self.x as f64 * 0.25, y as f64 * 0.25, self.z as f64 * 0.25)"),
                ShiftKind::ShiftA => format!("4.0f32 * self.noises.noise({noise_id}, self.x as f64 * 0.25, 0.0, self.z as f64 * 0.25)"),
                ShiftKind::ShiftB => format!("4.0f32 * self.noises.noise({noise_id}, self.z as f64 * 0.25, self.x as f64 * 0.25, 0.0)"),
            },
            Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } => {
                format!("{{ let v = {}; if v >= {} && v < {} {{ {} }} else {{ {} }} }}", self.emit_ref(*input, sf, sc), f32_lit(*min_inclusive), f32_lit(*max_exclusive), self.emit_ref(*when_in_range, sf, sc), self.emit_ref(*when_out_of_range, sf, sc))
            }
            Node::IntervalSelect { input, thresholds, functions } => {
                let mut s = format!("{{ let v = {}; ", self.emit_ref(*input, sf, sc));
                for (i, &t) in thresholds.iter().enumerate() {
                    let ef = self.emit_ref(functions[i], sf, sc);
                    if i == 0 { write!(s, "if v < {} {{ {ef} }} ", f32_lit(t)).unwrap(); }
                    else { write!(s, "else if v < {} {{ {ef} }} ", f32_lit(t)).unwrap(); }
                }
                write!(s, "else {{ {} }} }}", self.emit_ref(*functions.last().unwrap(), sf, sc)).unwrap();
                s
            }
            Node::Spline(sp) => self.emit_spline_fn(sp, sf, sc),
            Node::OldBlendedNoise { .. } => "self.sample_blended(y)".to_string(),
            Node::FindTopSurface { density, upper_bound, lower_bound, cell_height } => {
                let (eu, ed) = (self.emit_ref(*upper_bound, sf, sc), self.emit_ref(*density, sf, sc));
                format!("{{ let upper = {eu}; let top_y = floor_f32(upper / {}) * {cell_height}i32; if top_y <= {lower_bound}i32 {{ {} }} else {{ let mut probe_y = top_y; let mut found = {}; while probe_y >= {lower_bound}i32 {{ let y = probe_y; if {ed} > 0.0f32 {{ found = probe_y as f32; break; }} probe_y -= {cell_height}i32; }} found }} }}", f32_lit(*cell_height as f32), f32_lit(*lower_bound as f32), f32_lit(*lower_bound as f32))
            }
            Node::Interpolated { .. } => panic!("unexpected nested Interpolated"),
        }
    }

    fn emit_spline_fn(&self, sp: &Spline, sf: &mut String, sc: &mut usize) -> String {
        let id = *sc;
        *sc += 1;
        let val_exprs: Vec<String> = sp.values.iter().map(|sv| match sv {
            SplineValue::Constant(c) => f32_lit(*c),
            SplineValue::Multi(inner) => self.emit_spline_fn(inner, sf, sc),
        }).collect();
        let coord = self.emit_ref(sp.coordinate, sf, sc);
        let n = sp.locations.len();
        let mut body = format!("let inp = {coord}; ");
        let ext = |val: &str, d: f32, loc: f32| if d == 0.0 { val.to_string() } else { format!("({val}) + {} * (inp - {})", f32_lit(d), f32_lit(loc)) };
        if n == 1 {
            write!(body, "{}", ext(&val_exprs[0], sp.derivatives[0], sp.locations[0])).unwrap();
        } else {
            write!(body, "if inp < {} {{ {} }} ", f32_lit(sp.locations[0]), ext(&val_exprs[0], sp.derivatives[0], sp.locations[0])).unwrap();
            for k in 0..(n - 1) {
                let (x1, x2, d1, d2) = (sp.locations[k], sp.locations[k + 1], sp.derivatives[k], sp.derivatives[k + 1]);
                let (y1, y2) = (&val_exprs[k], &val_exprs[k + 1]);
                write!(body, "else if inp < {} {{ let t = (inp - {}) / ({} - {}); let y1 = {y1}; let y2 = {y2}; let a = {} * ({} - {}) - (y2 - y1); let b = {} * ({} - {}) + (y2 - y1); lerp_f32(t, y1, y2) + t * (1.0f32 - t) * lerp_f32(t, a, b) }} ",
                    f32_lit(x2), f32_lit(x1), f32_lit(x2), f32_lit(x1), f32_lit(d1), f32_lit(x2), f32_lit(x1), f32_lit(-d2), f32_lit(x2), f32_lit(x1)).unwrap();
            }
            write!(body, "else {{ {} }}", ext(&val_exprs[n - 1], sp.derivatives[n - 1], sp.locations[n - 1])).unwrap();
        }
        writeln!(sf, "    fn sp_{id}(&mut self, y: i32) -> f32 {{ {body} }}").unwrap();
        format!("self.sp_{id}(y)")
    }
}
fn emit_unary(kind: UnaryKind, a: &str) -> String {
    match kind {
        UnaryKind::Abs => format!("({a}).abs()"),
        UnaryKind::Square => format!("{{ let x = {a}; x * x }}"),
        UnaryKind::Cube => format!("{{ let x = {a}; x * x * x }}"),
        UnaryKind::Sqrt => format!("({a}).sqrt()"),
        UnaryKind::HalfNegative => format!("{{ let x = {a}; if x > 0.0f32 {{ x }} else {{ x * 0.5f32 }} }}"),
        UnaryKind::QuarterNegative => format!("{{ let x = {a}; if x > 0.0f32 {{ x }} else {{ x * 0.25f32 }} }}"),
        UnaryKind::Reciprocal => format!("(1.0f32 / ({a}))"),
        UnaryKind::Negate => format!("(-({a}))"),
        UnaryKind::Squeeze => format!("squeeze_f32({a})"),
        UnaryKind::Log => format!("{{ let x = {a}; if x > 0.0f32 {{ x.ln().max(0.0f32) }} else {{ 0.0f32 }} }}"),
        UnaryKind::Sign => format!("{{ let x = {a}; if x == 0.0f32 {{ 0.0f32 }} else if x > 0.0f32 {{ 1.0f32 }} else {{ -1.0f32 }} }}"),
    }
}

fn emit_binary(kind: BinaryKind, ea: &str, eb: &str, right_bounds: Option<(f32, f32)>) -> String {
    match kind {
        BinaryKind::Add => format!("(({ea}) + ({eb}))"),
        BinaryKind::Sub => format!("(({ea}) - ({eb}))"),
        BinaryKind::Mul => format!("{{ let l = {ea}; if l == 0.0f32 {{ 0.0f32 }} else {{ l * ({eb}) }} }}"),
        BinaryKind::Div => format!("{{ let l = {ea}; if l == 0.0f32 {{ 0.0f32 }} else {{ l / ({eb}) }} }}"),
        BinaryKind::Min => match right_bounds {
            Some((min_b, _)) if min_b.is_finite() => format!("{{ let l = {ea}; if l <= {} {{ l }} else {{ l.min({eb}) }} }}", f32_lit(min_b)),
            _ => format!("({ea}).min({eb})"),
        },
        BinaryKind::Max => match right_bounds {
            Some((_, max_b)) if max_b.is_finite() => format!("{{ let l = {ea}; if l >= {} {{ l }} else {{ l.max({eb}) }} }}", f32_lit(max_b)),
            _ => format!("({ea}).max({eb})"),
        },
    }
}

fn emit_gradient(coord: &str, tiling: TilingMode, from_c: i32, to_c: i32, from_v: f32, to_v: f32) -> String {
    let range = to_c - from_c;
    let factor = (to_v - from_v) / range as f32;
    match tiling {
        TilingMode::ClampToEdge => format!("({} + ({coord}.clamp({}i32, {}i32) - {from_c}i32) as f32 * {})", f32_lit(from_v), from_c.min(to_c), from_c.max(to_c), f32_lit(factor)),
        TilingMode::Repeat => format!("({} + ({coord} - {from_c}i32).rem_euclid({range}i32) as f32 * {})", f32_lit(from_v), f32_lit(factor)),
        TilingMode::MirroredRepeat => format!("{{ let rel = {coord} - {from_c}i32; let ti = rel.div_euclid({range}i32); let loc = rel - ti * {range}i32; if ti & 1 == 0 {{ {} + loc as f32 * {} }} else {{ {} + ({range}i32 - loc) as f32 * {} }} }}", f32_lit(from_v), f32_lit(factor), f32_lit(from_v), f32_lit(factor)),
    }
}

fn emit_cell_expr(g: &Graph, idx: u32, interp_map: &HashMap<u32, usize>, with_beardifier: bool) -> String {
    if let Some(&slot) = interp_map.get(&idx) { return format!("i{slot}[k]"); }
    match &g.nodes[idx as usize] {
        Node::Constant(c) => f32_lit(*c),
        Node::Beardifier => if with_beardifier { "beardifier(sx + bx, sy + by, sz + bz)".to_string() } else { f32_lit(0.0) },
        Node::Unary(kind, a) => emit_unary(*kind, &emit_cell_expr(g, *a, interp_map, with_beardifier)),
        Node::Binary(kind, a, b) => {
            let (ea, eb) = (emit_cell_expr(g, *a, interp_map, with_beardifier), emit_cell_expr(g, *b, interp_map, with_beardifier));
            if *kind == BinaryKind::Add && !with_beardifier && matches!(g.nodes[*b as usize], Node::Beardifier) {
                return format!("(({ea}) + 0.0f32)");
            }
            emit_binary(*kind, &ea, &eb, Some((g.min_v[*b as usize], g.max_v[*b as usize])))
        }
        Node::BinaryConst(kind, other, c, left) => {
            let (eo, ec) = (emit_cell_expr(g, *other, interp_map, with_beardifier), f32_lit(*c));
            if *left { emit_binary(*kind, &ec, &eo, None) } else { emit_binary(*kind, &eo, &ec, None) }
        }
        Node::Clamp { input, min, max } => format!("clamp_f32({}, {}, {})", emit_cell_expr(g, *input, interp_map, with_beardifier), f32_lit(*min), f32_lit(*max)),
        Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } => format!(
            "{{ let v = {}; if v >= {} && v < {} {{ {} }} else {{ {} }} }}",
            emit_cell_expr(g, *input, interp_map, with_beardifier), f32_lit(*min_inclusive), f32_lit(*max_exclusive),
            emit_cell_expr(g, *when_in_range, interp_map, with_beardifier), emit_cell_expr(g, *when_out_of_range, interp_map, with_beardifier)
        ),
        other => panic!("unexpected node above interpolators: {other:?}"),
    }
}

struct RangeNoiseColumn {
    y_min: i32, y_max: i32, noise_id: usize, xz_scale: f64, y_scale: f64,
    mul: Option<f32>, add: Option<f32>, out_const: f32,
}

fn match_range_noise_column(g: &Graph, idx: u32) -> Option<RangeNoiseColumn> {
    let Node::RangeChoice { input, min_inclusive, max_exclusive, when_in_range, when_out_of_range } = g.nodes[idx as usize] else { return None };
    let Node::Gradient { axis: Axis::Y, tiling: TilingMode::ClampToEdge, from_coordinate, to_coordinate, from_value, to_value } = g.nodes[input as usize] else { return None };
    if from_value != from_coordinate as f32 || to_value != to_coordinate as f32 || min_inclusive < from_value || max_exclusive > to_value { return None; }
    let Node::Constant(out_const) = g.nodes[when_out_of_range as usize] else { return None };
    let (mut cur, mut add, mut mul) = (when_in_range, None, None);
    if let Node::BinaryConst(BinaryKind::Add, other, c, false) = g.nodes[cur as usize] { add = Some(c); cur = other; }
    if let Node::BinaryConst(BinaryKind::Mul, other, c, false) = g.nodes[cur as usize] { mul = Some(c); cur = other; }
    let Node::Noise { noise_id, xz_scale, y_scale, shift_x: None, shift_z: None } = g.nodes[cur as usize] else { return None };
    Some(RangeNoiseColumn { y_min: min_inclusive.ceil() as i32, y_max: max_exclusive.ceil() as i32, noise_id, xz_scale, y_scale, mul, add, out_const })
}

fn collect_files(dir: &Path, root: &Path, out: &mut BTreeMap<String, Value>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() { collect_files(&path, root, out); }
        else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            println!("cargo:rerun-if-changed={}", path.display());
            let key = path.strip_prefix(root).unwrap().with_extension("").to_string_lossy().replace('\\', "/");
            out.insert(format!("minecraft:{key}"), serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap());
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=BEICHEN_DATA_DIR");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut candidates = Vec::new();
    if let Ok(dir) = env::var("BEICHEN_DATA_DIR")
        && !dir.trim().is_empty()
    {
        candidates.push(PathBuf::from(dir).join("worldgen/worldgen"));
    }
    candidates.push(manifest_dir.join("../../vanilla-data/worldgen/worldgen"));
    candidates.push(manifest_dir.join("../worldgen/assets/worldgen"));

    let assets_root = candidates
        .into_iter()
        .find(|p| p.join("density_function").is_dir())
        .unwrap_or_else(|| {
            panic!(
                "Missing locally extracted Minecraft worldgen assets in `vanilla-data/worldgen/worldgen/` \
                 (or `BEICHEN_DATA_DIR/worldgen/worldgen/` / `crates/worldgen/assets/worldgen/`).\n\
                 BeichenMC does not redistribute Mojang assets in git (Minecraft EULA compliance).\n\
                 Extract them locally first:\n\
                 \n\
                 \tcargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data\n"
            );
        });
    println!("cargo:rerun-if-changed={}", assets_root.join("noise_settings/overworld.json").display());
    println!("cargo:rerun-if-changed={}", assets_root.join("noise_settings/nether.json").display());

    let mut density_json = BTreeMap::new();
    collect_files(&assets_root.join("density_function"), &assets_root.join("density_function"), &mut density_json);
    let mut noise_json = BTreeMap::new();
    collect_files(&assets_root.join("noise"), &assets_root.join("noise"), &mut noise_json);
    let noise_ranges: BTreeMap<String, f32> = noise_json.iter().map(|(k, v)| (k.clone(), compute_normal_noise_range_max(v))).collect();

    let (mut noise_table, mut noise_ids) = (Vec::new(), HashMap::new());
    let final_graph = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut noise_table, &mut noise_ids);
        let root = c.compile_named("minecraft:overworld/final_density");
        c.finish(root)
    };
    let mut interps: Vec<(u32, u32)> = Vec::new();
    for (i, n) in final_graph.nodes.iter().enumerate() {
        if let Node::Interpolated { input, cell_size_xz, cell_size_y } = *n {
            assert_eq!((cell_size_xz, cell_size_y), (4, 8));
            interps.push((i as u32, input));
        }
    }
    assert_eq!(interps.len(), 5);
    let interp_map: HashMap<u32, usize> = interps.iter().enumerate().map(|(k, &(idx, _))| (idx, k)).collect();

    let prelim_graph = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut noise_table, &mut noise_ids);
        let root = c.compile_named("minecraft:overworld/preliminary_surface_level");
        c.finish(root)
    };

    let (ore_veininess_id, ore_vein_a_id, ore_vein_b_id, ore_gap_id) = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut noise_table, &mut noise_ids);
        (
            c.intern_noise(&Value::String("minecraft:ore_veininess".into())),
            c.intern_noise(&Value::String("minecraft:ore_vein_a".into())),
            c.intern_noise(&Value::String("minecraft:ore_vein_b".into())),
            c.intern_noise(&Value::String("minecraft:ore_gap".into())),
        )
    };

    let mut code = String::with_capacity(64 * 1024);
    writeln!(code, "// @generated by crates/worldgen-vanilla-aot/build.rs").unwrap();
    writeln!(code, "pub const OVERWORLD_NOISE_NAMES: &[&str] = &[").unwrap();
    for name in &noise_table { writeln!(code, "    {name:?},").unwrap(); }
    writeln!(code, "];").unwrap();
    writeln!(code, "pub const NOISE_ORE_VEININESS: usize = {ore_veininess_id};").unwrap();
    writeln!(code, "pub const NOISE_ORE_VEIN_A: usize = {ore_vein_a_id};").unwrap();
    writeln!(code, "pub const NOISE_ORE_VEIN_B: usize = {ore_vein_b_id};").unwrap();
    writeln!(code, "pub const NOISE_ORE_GAP: usize = {ore_gap_id};").unwrap();

    let cg0 = SliceCodegen::analyze(&final_graph, interps[0].1);
    cg0.emit_struct("FinalInterp0", interps[0].1, true, "OverworldNoises", &mut code);

    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "#[inline(always)] pub fn fill_overworld_final_slice<N: OverworldNoises>(noises: &N, x: i32, z: i32, y_start: i32, y_step: i32, out0: &mut [f32], out1: &mut [f32], out2: &mut [f32], out3: &mut [f32], out4: &mut [f32]) {{").unwrap();
    writeln!(code, "    let mut eval0 = FinalInterp0::new(noises, x, z);").unwrap();
    writeln!(code, "    for (i, dst) in out0.iter_mut().enumerate() {{").unwrap();
    if !cg0.yvar_slot.is_empty() { writeln!(code, "        eval0.reset_y();").unwrap(); }
    writeln!(code, "        *dst = eval0.eval_root(y_start + i as i32 * y_step);").unwrap();
    writeln!(code, "    }}").unwrap();
    for (slot, &(_, inner)) in interps.iter().enumerate().skip(1) {
        let pat = match_range_noise_column(&final_graph, inner).expect("noodle column pattern");
        writeln!(code, "    {{ let out = out{slot}; let len = out.len();").unwrap();
        writeln!(code, "      let lo = (0..len).position(|i| {{ let y = y_start + i as i32 * y_step; y >= {} && y < {} }}).unwrap_or(len);", pat.y_min, pat.y_max).unwrap();
        writeln!(code, "      let hi = (lo..len).position(|i| {{ let y = y_start + i as i32 * y_step; !(y >= {} && y < {}) }}).map_or(len, |d| lo + d);", pat.y_min, pat.y_max).unwrap();
        writeln!(code, "      out[..lo].fill({}); out[hi..].fill({});", f32_lit(pat.out_const), f32_lit(pat.out_const)).unwrap();
        writeln!(code, "      if lo < hi {{ noises.noise_column({}, x as f64 * {} + 0.0, z as f64 * {} + 0.0, y_start + lo as i32 * y_step, y_step, {}, &mut out[lo..hi]);", pat.noise_id, f64_lit(pat.xz_scale), f64_lit(pat.xz_scale), f64_lit(pat.y_scale)).unwrap();
        if let Some(m) = pat.mul {
            if let Some(a) = pat.add {
                writeln!(code, "        for v in &mut out[lo..hi] {{ let l = *v; let p = if l == 0.0f32 {{ 0.0f32 }} else {{ l * {} }}; *v = p + {}; }}", f32_lit(m), f32_lit(a)).unwrap();
            } else {
                writeln!(code, "        for v in &mut out[lo..hi] {{ let l = *v; *v = if l == 0.0f32 {{ 0.0f32 }} else {{ l * {} }}; }}", f32_lit(m)).unwrap();
            }
        } else if let Some(a) = pat.add {
            writeln!(code, "        for v in &mut out[lo..hi] {{ *v += {}; }}", f32_lit(a)).unwrap();
        }
        writeln!(code, "      }} }}").unwrap();
    }
    writeln!(code, "}}").unwrap();

    let expr_no_beard = emit_cell_expr(&final_graph, final_graph.root, &interp_map, false);
    let expr_with_beard = emit_cell_expr(&final_graph, final_graph.root, &interp_map, true);
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "#[inline(always)] pub fn fill_overworld_final_cell_no_beardifier(i0: &[f32], i1: &[f32], i2: &[f32], i3: &[f32], i4: &[f32], out: &mut [f32]) {{").unwrap();
    writeln!(code, "    let n = out.len(); assert!(i0.len() >= n && i1.len() >= n && i2.len() >= n && i3.len() >= n && i4.len() >= n);").unwrap();
    writeln!(code, "    for k in 0..n {{ out[k] = {expr_no_beard}; }}").unwrap();
    writeln!(code, "}}").unwrap();
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "pub fn fill_overworld_final_cell_with_beardifier<F: FnMut(i32, i32, i32) -> f32>(i0: &[f32], i1: &[f32], i2: &[f32], i3: &[f32], i4: &[f32], sx: i32, sy: i32, sz: i32, w: i32, h: i32, mut beardifier: F, out: &mut [f32]) {{").unwrap();
    writeln!(code, "    let n = (w * w * h) as usize; assert!(out.len() >= n && i0.len() >= n && i1.len() >= n && i2.len() >= n && i3.len() >= n && i4.len() >= n);").unwrap();
    writeln!(code, "    let mut k = 0usize; for by in (0..h).rev() {{ for bx in 0..w {{ for bz in 0..w {{ out[k] = {expr_with_beard}; k += 1; }} }} }}").unwrap();
    writeln!(code, "}}").unwrap();

    let cgp = SliceCodegen::analyze(&prelim_graph, prelim_graph.root);
    cgp.emit_struct("PrelimSurfaceEval", prelim_graph.root, false, "OverworldNoises", &mut code);
    writeln!(code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(code, "pub fn eval_overworld_preliminary_surface_level<N: OverworldNoises>(noises: &N, x: i32, z: i32) -> f32 {{ PrelimSurfaceEval::new(noises, x, z).eval_root(0) }}").unwrap();

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(out_dir.join("overworld_aot.rs"), code).unwrap();

    // ---- Vanilla 26.3 Nether ----
    let nether_settings: Value = serde_json::from_str(
        &fs::read_to_string(assets_root.join("noise_settings/nether.json")).unwrap(),
    ).unwrap();
    let (mut nether_noise_table, mut nether_noise_ids) = (Vec::new(), HashMap::new());
    let nether_final_graph = {
        let mut c = Compiler::new(&density_json, &noise_ranges, &mut nether_noise_table, &mut nether_noise_ids);
        let root = c.compile_value(&nether_settings["noise_router"]["final_density"]);
        c.finish(root)
    };
    assert!(nether_noise_table.is_empty(), "vanilla nether final_density uses no NoiseStack noises");
    let mut nether_interps: Vec<(u32, u32)> = Vec::new();
    for (i, n) in nether_final_graph.nodes.iter().enumerate() {
        if let Node::Interpolated { input, cell_size_xz, cell_size_y } = *n {
            assert_eq!((cell_size_xz, cell_size_y), (4, 8));
            nether_interps.push((i as u32, input));
        }
    }
    assert_eq!(nether_interps.len(), 1);
    let nether_interp_map: HashMap<u32, usize> = nether_interps.iter().enumerate().map(|(k, &(idx, _))| (idx, k)).collect();

    let mut nether_code = String::with_capacity(8 * 1024);
    writeln!(nether_code, "// @generated by crates/worldgen-vanilla-aot/build.rs").unwrap();
    let ncg0 = SliceCodegen::analyze(&nether_final_graph, nether_interps[0].1);
    ncg0.emit_struct("FinalNetherInterp0", nether_interps[0].1, true, "NetherNoises", &mut nether_code);

    writeln!(nether_code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(nether_code, "#[inline(always)] pub fn fill_nether_final_slice<N: NetherNoises>(noises: &N, x: i32, z: i32, y_start: i32, y_step: i32, out0: &mut [f32]) {{").unwrap();
    writeln!(nether_code, "    let mut eval0 = FinalNetherInterp0::new(noises, x, z);").unwrap();
    writeln!(nether_code, "    for (i, dst) in out0.iter_mut().enumerate() {{").unwrap();
    if !ncg0.yvar_slot.is_empty() { writeln!(nether_code, "        eval0.reset_y();").unwrap(); }
    writeln!(nether_code, "        *dst = eval0.eval_root(y_start + i as i32 * y_step);").unwrap();
    writeln!(nether_code, "    }}").unwrap();
    writeln!(nether_code, "}}").unwrap();

    let n_expr_no_beard = emit_cell_expr(&nether_final_graph, nether_final_graph.root, &nether_interp_map, false);
    let n_expr_with_beard = emit_cell_expr(&nether_final_graph, nether_final_graph.root, &nether_interp_map, true);
    writeln!(nether_code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(nether_code, "#[inline(always)] pub fn fill_nether_final_cell_no_beardifier(i0: &[f32], out: &mut [f32]) {{").unwrap();
    writeln!(nether_code, "    let n = out.len(); assert!(i0.len() >= n);").unwrap();
    writeln!(nether_code, "    for k in 0..n {{ out[k] = {n_expr_no_beard}; }}").unwrap();
    writeln!(nether_code, "}}").unwrap();
    writeln!(nether_code, "#[allow(clippy::all, unused_parens)]").unwrap();
    writeln!(nether_code, "pub fn fill_nether_final_cell_with_beardifier<F: FnMut(i32, i32, i32) -> f32>(i0: &[f32], sx: i32, sy: i32, sz: i32, w: i32, h: i32, mut beardifier: F, out: &mut [f32]) {{").unwrap();
    writeln!(nether_code, "    let n = (w * w * h) as usize; assert!(out.len() >= n && i0.len() >= n);").unwrap();
    writeln!(nether_code, "    let mut k = 0usize; for by in (0..h).rev() {{ for bx in 0..w {{ for bz in 0..w {{ out[k] = {n_expr_with_beard}; k += 1; }} }} }}").unwrap();
    writeln!(nether_code, "}}").unwrap();

    fs::write(out_dir.join("nether_aot.rs"), nether_code).unwrap();
}
