//! World (`~`) and local (`^`) coordinate parsing and rotation projection.

use crate::lang_msg;

// ---------------------------------------------------------------------------
// Coordinate parsing (`Vec3Argument` / `WorldCoordinate` / `LocalCoordinates`)
// ---------------------------------------------------------------------------

/// One parsed coordinate token: `WorldCoordinate(boolean relative,
/// double value)` (`WorldCoordinate`). Local (`^`) tokens
/// are `LocalCoordinates` components instead — [`LocalCoord`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Coord {
    /// `~` or `~<offset>` — relative to the source coordinate.
    Relative(f64),
    /// Absolute (with the `vec3()` center correction applied for
    /// integer doubles — `WorldCoordinate.parseDouble`,
    /// `WorldCoordinate`).
    Absolute(f64),
    /// `^` or `^<offset>` — local coordinate against the source
    /// rotation (`LocalCoordinates`, `LocalCoordinates`).
    Local(f64),
}

impl Coord {
    /// `WorldCoordinate.get(double)` — resolve against the source
    /// value (`WorldCoordinate`). `Local` is a parse
    /// error here; local coordinates must go through
    /// [`local_to_world`].
    pub fn resolve(&self, base: f64) -> Result<f64, String> {
        match *self {
            Coord::Relative(off) => Ok(base + off),
            Coord::Absolute(v) => Ok(v),
            Coord::Local(_) => Err(lang_msg("argument.pos.mixed", &[])),
        }
    }
    /// `Coordinates.isXRelative()` (and y/z) — the `/tp` `Relative`
    /// set is built from these flags (`TeleportCommand.getRelatives`,
    /// `TeleportCommand`).
    pub fn is_relative(&self) -> bool {
        matches!(self, Coord::Relative(_))
    }
}

/// `WorldCoordinate.parseDouble(reader, center)` — one token of a
/// `vec3()`/`block_pos()` argument (`WorldCoordinate`):
/// `^` throws `ERROR_MIXED_TYPE`, `~` is relative, an absolute
/// double without `.` gets `+0.5` when `center` (the `vec3()`
/// center correction; `block_pos()` passes `false`).
pub fn parse_world_coord(tok: &str, center: bool) -> Result<Coord, String> {
    if tok.starts_with('^') {
        // `WorldCoordinate.parseDouble` throws `ERROR_MIXED_TYPE` on
        // `^` (`WorldCoordinate`) — local coordinates are
        // a different parser (`Vec3Argument.parse` dispatches on the
        // first char, `Vec3Argument`).
        return Err(lang_msg("argument.pos.mixed", &[]));
    }
    if let Some(off) = tok.strip_prefix('~') {
        let v = if off.is_empty() {
            0.0
        } else {
            off.parse::<f64>().map_err(|_| lang_msg("argument.pos.missing.double", &[]))?
        };
        if !v.is_finite() {
            return Err(lang_msg("argument.pos.missing.double", &[]));
        }
        return Ok(Coord::Relative(v));
    }
    let v = tok
        .parse::<f64>()
        .map_err(|_| lang_msg("argument.pos.missing.double", &[]))?;
    if !v.is_finite() {
        return Err(lang_msg("argument.pos.missing.double", &[]));
    }
    // `!number.contains(".") && !relative && center` → `value += 0.5`
    // (`WorldCoordinate`).
    let v = if !tok.contains('.') && center { v + 0.5 } else { v };
    Ok(Coord::Absolute(v))
}

/// `LocalCoordinates` triple: `(left, up, forwards)` against the
/// source rotation (`LocalCoordinates`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalCoord {
    pub left: f64,
    pub up: f64,
    pub forwards: f64,
}

/// `LocalCoordinates.readDouble` — one `^`-prefixed token
/// (`LocalCoordinates`).
fn parse_local_component(tok: &str) -> Result<f64, String> {
    let rest = tok
        .strip_prefix('^')
        .ok_or_else(|| lang_msg("argument.pos.mixed", &[]))?;
    let v = if rest.is_empty() {
        0.0
    } else {
        rest.parse::<f64>().map_err(|_| lang_msg("argument.pos.missing.double", &[]))?
    };
    if !v.is_finite() {
        return Err(lang_msg("argument.pos.missing.double", &[]));
    }
    Ok(v)
}

/// `LocalCoordinates.parse` — three `^` tokens
/// (`LocalCoordinates`).
pub fn parse_local(toks: &[&str]) -> Result<LocalCoord, String> {
    if toks.len() < 3 {
        return Err(lang_msg("argument.pos3d.incomplete", &[]));
    }
    Ok(LocalCoord {
        left: parse_local_component(toks[0])?,
        up: parse_local_component(toks[1])?,
        forwards: parse_local_component(toks[2])?,
    })
}

/// `LocalCoordinates.apply` (`LocalCoordinates`): rotate a local `(left, up, forwards)`
/// offset into world space using the source `(xRot, yRot)`, through the `Mth` sine table on float degrees.
pub fn apply_local_rotation(x_rot: f32, y_rot: f32, l: LocalCoord) -> (f64, f64, f64) {
    let deg = 0.017_453_292_f32;
    let y_cos = mc_rules::mth::cos(f64::from((y_rot + 90.0) * deg));
    let y_sin = mc_rules::mth::sin(f64::from((y_rot + 90.0) * deg));
    let x_cos = mc_rules::mth::cos(f64::from(-x_rot * deg));
    let x_sin = mc_rules::mth::sin(f64::from(-x_rot * deg));
    let x_cos_up = mc_rules::mth::cos(f64::from((-x_rot + 90.0) * deg));
    let x_sin_up = mc_rules::mth::sin(f64::from((-x_rot + 90.0) * deg));
    let (fx, fy, fz) = (
        y_cos as f64 * x_cos as f64,
        x_sin as f64,
        y_sin as f64 * x_cos as f64,
    );
    let (ux, uy, uz) = (
        y_cos as f64 * x_cos_up as f64,
        x_sin_up as f64,
        y_sin as f64 * x_cos_up as f64,
    );
    // `left = forwards.cross(up).scale(-1)` (Vec3).
    let (lx, ly, lz) = (
        -(fy * uz - fz * uy),
        -(fz * ux - fx * uz),
        -(fx * uy - fy * ux),
    );
    // `xa = forwards.x*direction.z + up.x*direction.y + left.x*direction.x`
    // (Vec3) — direction = (left, up, forwards).
    let xa = fx * l.forwards + ux * l.up + lx * l.left;
    let ya = fy * l.forwards + uy * l.up + ly * l.left;
    let za = fz * l.forwards + uz * l.up + lz * l.left;
    (xa, ya, za)
}

/// `LocalCoordinates.getPosition(source)` — local coordinates resolved
/// against the source's anchor-applied position and rotation
/// (`LocalCoordinates`). For players the anchor is FEET
/// (`CommandSourceStack` default anchor, `CommandSourceStack`).
pub fn local_position(
    x_rot: f32,
    y_rot: f32,
    src: (f64, f64, f64),
    l: LocalCoord,
) -> (f64, f64, f64) {
    let (dx, dy, dz) = apply_local_rotation(x_rot, y_rot, l);
    (src.0 + dx, src.1 + dy, src.2 + dz)
}
