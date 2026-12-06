//! Bundled level archives used by `world.create-level-from-bundle`.
//!
//! Legacy archives may contain a `DIM1/` tree intended for Paper's
//! `LegacyCraftBukkitWorldMigration` and its nested dimension layout.
//! This port has no such migration, so the unpack strips a top-level `DIM1/`
//! folder itself and writes the tree straight into
//! `<world>/dimensions/<namespace>/<path>`; the level-root `level.dat`,
//! `level.dat_old`, `uid.dat` and `paper-world.yml` are skipped (the dimension
//! under `dimensions/` has no `level.dat` of its own — the boot loop does the
//! same, `level.rs` `add_level_spec`).
//!
//! Only the plain ZIP shape a resource archive uses is read: stored (0) and
//! deflate (8) entries, no ZIP64 and no encryption. A malformed or ZIP64
//! archive answers `Err`, which both callers treat as "no bundle".
//!
//! Lives in `beichen-state` with zero `wasmtime` / `beichen-plugin-host`
//! dependency so `fuzz/fuzz_targets/zip_bundle.rs` can fuzz `plan_unpack`
//! under `beichen-server --no-default-features`.

use std::path::{Component, Path, PathBuf};

/// The archive entries skipped after the `DIM1/` strip: a level root's own
/// metadata, which does not belong to a `dimensions/<ns>/<path>` folder.
const SKIPPED_ROOT_FILES: &[&str] = &["level.dat", "level.dat_old", "uid.dat", "paper-world.yml"];

/// Validate that `seg` is a single safe filesystem path component (no `.`, `..`,
/// slashes, backslashes, or non-`Normal` components).
fn is_safe_single_component(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.contains('/') || seg.contains('\\') {
        return false;
    }
    let mut comps = Path::new(seg).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

/// Validate that `rel` is a non-empty relative path made solely of safe normal
/// segments (rejecting `.`, `..`, empty segments, leading/trailing `/`, and `\`).
fn is_safe_rel_segments(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') {
        return false;
    }
    let mut any = false;
    for seg in rel.split('/') {
        if !is_safe_single_component(seg) {
            return false;
        }
        any = true;
    }
    any && Path::new(rel)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

/// Reject any symlink component from `root` through `rel` (if present on disk).
pub fn reject_symlinks_under(root: &Path, rel: &Path) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(root)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing symlink root: {}", root.display()));
    }
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    return Err(format!("refusing symlink path: {}", cur.display()));
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(format!("unsafe relative path component in {}", rel.display()));
            }
        }
    }
    Ok(())
}

/// `<world>/dimensions/<namespace>/<path>` for a level key
/// (`Server::add_level_spec`'s folder). `None` for any key rejected by
/// `Identifier::parse` or containing `.`/`..`/unsafe path segments.
pub fn dimension_dir(world_dir: &Path, key: &str) -> Option<PathBuf> {
    let dim: mc_protocol::Identifier = key.parse().ok()?;
    if !is_safe_single_component(&dim.namespace) || !is_safe_rel_segments(&dim.path) {
        return None;
    }
    Some(
        world_dir
            .join("dimensions")
            .join(&dim.namespace)
            .join(&dim.path),
    )
}

/// Any `*.mca` in the folder or in a nested folder one level down (the legacy
/// `DIM1/region` layout included), ignoring symlinks.
pub fn has_region_data(dir: &Path) -> bool {
    fn scan(dir: &Path, depth: u32) -> bool {
        if let Ok(meta) = std::fs::symlink_metadata(dir)
            && meta.file_type().is_symlink()
        {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for e in entries.filter_map(|e| e.ok()) {
            let Ok(ft) = e.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = e.path();
            if ft.is_dir() {
                if depth > 0 && scan(&path, depth - 1) {
                    return true;
                }
                continue;
            }
            if ft.is_file() && path.extension().is_some_and(|x| x == "mca") {
                return true;
            }
        }
        false
    }
    scan(dir, 2)
}

/// The relative path an archive name unpacks to: `None` for a name that
/// escapes its root (the zip-slip guard `LobbyWorldService.installBundledWorld`
/// applies). Only normal components and `.` pass.
fn safe_rel(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\\') {
        return None;
    }
    let rel = Path::new(name);
    if rel
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(rel.to_path_buf())
}

/// The walk [`unpack_bundle`] writes with: each archive entry's `DIM1/` strip,
/// level-root skip and zip-slip guard, in archive order. `write` gets the
/// file's path relative to the destination and its bytes; a refusal stops the
/// walk with `Err`, after the files before it were written.
fn for_each_unpacked(
    entries: &[ZipEntry],
    mut write: impl FnMut(PathBuf, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    for entry in entries {
        let name = entry.name.strip_prefix("DIM1/").unwrap_or(&entry.name);
        if name.is_empty() || name.ends_with('/') {
            continue;
        }
        if !name.contains('/') && SKIPPED_ROOT_FILES.contains(&name) {
            continue;
        }
        let Some(rel) = safe_rel(name) else {
            return Err(format!("unsafe archive entry: {}", entry.name));
        };
        write(rel, entry.data.as_slice())?;
    }
    Ok(())
}

/// Unpack `zip` into `dest`, stripping a legacy top-level `DIM1/` folder and
/// skipping the level-root metadata (`LobbyWorldService.installBundledWorld`,
/// ). Returns whether region data is present in `dest` afterwards;
/// `false` means the archive held none and the level would stay empty.
pub fn unpack_bundle(zip: &Path, dest: &Path) -> Result<bool, String> {
    if let Ok(meta) = std::fs::symlink_metadata(zip)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing symlink archive: {}", zip.display()));
    }
    if let Ok(meta) = std::fs::symlink_metadata(dest)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing symlink destination: {}", dest.display()));
    }
    let bytes = std::fs::read(zip).map_err(|e| format!("{}: {e}", zip.display()))?;
    let entries = read_zip_entries(&bytes, MAX_ENTRIES)?;
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    for_each_unpacked(&entries, |rel, data| {
        reject_symlinks_under(dest, &rel)?;
        let destination = dest.join(&rel);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        reject_symlinks_under(dest, &rel)?;
        std::fs::write(&destination, data).map_err(|e| format!("{}: {e}", destination.display()))
    })?;
    Ok(has_region_data(dest))
}

/// Fuzzing seam (`fuzz/fuzz_targets/zip_bundle.rs`): the in-memory half of
/// [`unpack_bundle`]. It parses `bytes` with the same reader and walk, and
/// returns each file the unpack would write as (path relative to the
/// destination, byte count), touching no disk.
#[doc(hidden)]
pub fn plan_unpack(bytes: &[u8]) -> Result<Vec<(PathBuf, usize)>, String> {
    let entries = read_zip_entries(bytes, MAX_ENTRIES)?;
    let mut files = Vec::with_capacity(entries.len());
    for_each_unpacked(&entries, |rel, data| {
        files.push((rel, data.len()));
        Ok(())
    })?;
    Ok(files)
}

/// Install the bundled level into `dest` when it holds no region data yet
/// (`LobbyWorldService.installBundledWorld`). `entry` is either the
/// archive or an already-unpacked tree; both land in the same folder.
/// Returns whether region data is in place afterwards.
pub fn install_bundle(entry: &Path, dest: &Path) -> Result<bool, String> {
    if has_region_data(dest) {
        return Ok(true);
    }
    if entry.is_file() {
        return unpack_bundle(entry, dest);
    }
    if entry.is_dir() {
        return copy_tree(entry, dest).map(|()| has_region_data(dest));
    }
    Ok(false)
}

/// Recursive file copy (`copy_tree`, `lobby_world.rs`), skipping `session.lock`.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    copy_tree_over(from, to, None)
}

/// Recursive copy that only ever writes (`LobbyWorldService.restoreLobby`'s
/// walk): an existing target file is replaced and a file the
/// source does not hold stays where it is — no delete-first pass, so a copy
/// that fails half way leaves the previous tree's files in place, which is
/// the order the compiled `NativeLobbyFiles::restore` keeps. `session.lock`
/// is skipped, and so is `exclude` when given.
pub fn copy_tree_over(from: &Path, to: &Path, exclude: Option<&Path>) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(from)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing symlink source: {}", from.display()));
    }
    if let Ok(meta) = std::fs::symlink_metadata(to)
        && meta.file_type().is_symlink()
    {
        return Err(format!("refusing symlink destination: {}", to.display()));
    }
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let entries = std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
    for entry in entries.filter_map(|e| e.ok()) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let src = entry.path();
        if exclude == Some(src.as_path()) || entry.file_name() == "session.lock" {
            continue;
        }
        let target = to.join(entry.file_name());
        if let Ok(meta) = std::fs::symlink_metadata(&target)
            && meta.file_type().is_symlink()
        {
            return Err(format!("refusing symlink target: {}", target.display()));
        }
        if ft.is_dir() {
            copy_tree_over(&src, &target, exclude)?;
        } else if ft.is_file() {
            std::fs::copy(&src, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        }
    }
    Ok(())
}

/// Remove `root` and everything under it; a missing root or symlink is never followed.
pub fn delete_tree(root: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return;
    };
    if meta.file_type().is_symlink() {
        let _ = std::fs::remove_file(root);
        return;
    }
    if std::fs::remove_dir_all(root).is_err()
        && let Ok(entries) = std::fs::read_dir(root)
    {
        for e in entries.filter_map(|e| e.ok()) {
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let p = e.path();
            if ft.is_symlink() {
                let _ = std::fs::remove_file(&p);
            } else if ft.is_dir() {
                delete_tree(&p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
        let _ = std::fs::remove_dir(root);
    }
}

/// [`install_bundle`] without its "region data already present" gate: the
/// archive (or the already-unpacked tree) is always written over `dest`, so a
/// reset restores the bundle even when the folder still holds the previous
/// level's files.
pub fn install_bundle_over(entry: &Path, dest: &Path) -> Result<bool, String> {
    if entry.is_file() {
        return unpack_bundle(entry, dest);
    }
    if entry.is_dir() {
        return copy_tree(entry, dest).map(|()| has_region_data(dest));
    }
    Ok(false)
}

/// Most central-directory entries one bundle may hold (S14: a count bomb
/// otherwise sizes the `Vec` and the unpack loop on the tick thread).
#[doc(hidden)]
pub const MAX_ENTRIES: usize = 65_536;
/// Most uncompressed bytes one entry may inflate to: a region file is far
/// below this, and a deflate bomb stops here instead of exhausting memory.
#[doc(hidden)]
pub const MAX_ENTRY_BYTES: u64 = 512 << 20;
/// Most uncompressed bytes a whole bundle may inflate to (every entry is held
/// in memory until the unpack writes it out).
#[doc(hidden)]
pub const MAX_TOTAL_BYTES: u64 = 1 << 30;

/// One central-directory entry: the archive name and the (already inflated,
/// CRC-verified) file bytes.
struct ZipEntry {
    name: String,
    data: Vec<u8>,
}

/// Read a plain (non-ZIP64, unencrypted) archive: the end-of-central-directory
/// record, then each entry's local header and its stored or deflated bytes.
/// Every entry is bounded ([`MAX_ENTRY_BYTES`], [`MAX_TOTAL_BYTES`],
/// [`MAX_ENTRIES`]) and its CRC-32 must match the central directory.
fn read_zip_entries(bytes: &[u8], max_entries: usize) -> Result<Vec<ZipEntry>, String> {
    const EOCD: &[u8; 4] = b"PK\x05\x06";
    const CENTRAL: &[u8; 4] = b"PK\x01\x02";
    const LOCAL: &[u8; 4] = b"PK\x03\x04";
    let eocd = (0..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes.get(i..i + 4) == Some(&EOCD[..]))
        .ok_or_else(|| "not a zip archive (no end-of-central-directory record)".to_string())?;
    let u16_at = |at: usize| -> Result<usize, String> {
        let raw = bytes
            .get(at..at + 2)
            .ok_or_else(|| "truncated zip archive".to_string())?;
        Ok(u16::from_le_bytes([raw[0], raw[1]]) as usize)
    };
    let u32_at = |at: usize| -> Result<u32, String> {
        let raw = bytes
            .get(at..at + 4)
            .ok_or_else(|| "truncated zip archive".to_string())?;
        Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    };
    let count = u16_at(eocd + 10)?;
    if count > max_entries {
        return Err(format!("zip archive holds {count} entries (max {max_entries})"));
    }
    let mut at = u32_at(eocd + 16)? as usize;
    let mut out = Vec::with_capacity(count);
    let mut total = 0u64;
    for _ in 0..count {
        if bytes.get(at..at + 4) != Some(&CENTRAL[..]) {
            return Err("corrupt zip central directory".to_string());
        }
        let method = u16_at(at + 10)?;
        let crc = u32_at(at + 16)?;
        let compressed = u32_at(at + 20)? as usize;
        let declared = u64::from(u32_at(at + 24)?);
        let name_len = u16_at(at + 28)?;
        let extra_len = u16_at(at + 30)?;
        let comment_len = u16_at(at + 32)?;
        let local_at = u32_at(at + 42)? as usize;
        if compressed == u32::MAX as usize || local_at == u32::MAX as usize {
            return Err("ZIP64 archives are not supported".to_string());
        }
        let name = String::from_utf8_lossy(
            bytes
                .get(at + 46..at + 46 + name_len)
                .ok_or_else(|| "truncated zip archive".to_string())?,
        )
        .into_owned();
        if declared > MAX_ENTRY_BYTES {
            return Err(format!("zip entry {name} declares {declared} bytes (max {MAX_ENTRY_BYTES})"));
        }
        let body = local_entry_body(bytes, local_at, LOCAL, compressed)?;
        let data = match method {
            0 => {
                if body.len() as u64 > MAX_ENTRY_BYTES {
                    return Err(format!("zip entry {name} exceeds {MAX_ENTRY_BYTES} bytes"));
                }
                body.to_vec()
            }
            8 => {
                use std::io::Read as _;
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(body)
                    .take(MAX_ENTRY_BYTES + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("deflate {name}: {e}"))?;
                if out.len() as u64 > MAX_ENTRY_BYTES {
                    return Err(format!("zip entry {name} inflates past {MAX_ENTRY_BYTES} bytes"));
                }
                out
            }
            other => return Err(format!("unsupported zip compression method {other}")),
        };
        let mut sum = flate2::Crc::new();
        sum.update(&data);
        if sum.sum() != crc {
            return Err(format!("zip entry {name}: crc-32 mismatch"));
        }
        total += data.len() as u64;
        if total > MAX_TOTAL_BYTES {
            return Err(format!("zip archive inflates past {MAX_TOTAL_BYTES} bytes"));
        }
        out.push(ZipEntry { name, data });
        at += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

/// The compressed bytes of one entry: skip its local header (which repeats the
/// name and extra fields with its own lengths).
fn local_entry_body<'a>(
    bytes: &'a [u8],
    local_at: usize,
    signature: &[u8; 4],
    compressed: usize,
) -> Result<&'a [u8], String> {
    if bytes.get(local_at..local_at + 4) != Some(&signature[..]) {
        return Err("corrupt zip local header".to_string());
    }
    let u16_at = |at: usize| -> usize {
        bytes
            .get(at..at + 2)
            .map(|raw| u16::from_le_bytes([raw[0], raw[1]]) as usize)
            .unwrap_or(0)
    };
    let start = local_at + 30 + u16_at(local_at + 26) + u16_at(local_at + 28);
    bytes
        .get(start..start + compressed)
        .ok_or_else(|| "truncated zip entry".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_strips_dim1_and_skips_level_root_files() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/DIM1/region")).unwrap();
        std::fs::write(root.join("src/DIM1/region/r.0.0.mca"), b"region").unwrap();
        std::fs::write(root.join("src/level.dat"), b"root-level").unwrap();
        std::fs::write(root.join("src/uid.dat"), b"uid").unwrap();
        let zip = root.join("b.zip");
        write_zip(
            &zip,
            &[
                ("DIM1/region/r.0.0.mca", b"region".as_slice()),
                ("level.dat", b"root-level".as_slice()),
                ("uid.dat", b"uid".as_slice()),
            ],
        );
        let dest = root.join("out");
        assert_eq!(unpack_bundle(&zip, &dest), Ok(true), "region data is present");
        assert_eq!(std::fs::read(dest.join("region/r.0.0.mca")).unwrap(), b"region");
        assert!(!dest.join("DIM1").exists(), "the legacy folder is stripped");
        assert!(!dest.join("level.dat").exists(), "the level root metadata is skipped");
        assert!(!dest.join("uid.dat").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn region_data_is_detected_in_the_nested_layout() {
        let root = std::env::temp_dir().join(format!("beichen-bundle2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("region")).unwrap();
        assert!(!has_region_data(&root), "no region files yet");
        std::fs::write(root.join("region/r.0.0.mca"), b"x").unwrap();
        assert!(has_region_data(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = flate2::Crc::new();
        c.update(data);
        c.sum()
    }

    #[test]
    fn traversal_entry_is_refused() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-trav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("evil.zip");
        write_zip(&zip, &[("../escape.txt", b"pwned".as_slice())]);
        let dest = root.join("out");
        assert!(unpack_bundle(&zip, &dest).is_err());
        assert!(!root.join("escape.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn crc_mismatch_is_refused() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-crc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("bad.zip");
        write_zip(&zip, &[("region/r.0.0.mca", b"region".as_slice())]);
        let mut bytes = std::fs::read(&zip).unwrap();
        let data_at = 30 + "region/r.0.0.mca".len();
        bytes[data_at] ^= 0xff;
        let err = read_zip_entries(&bytes, MAX_ENTRIES).err().expect("refused");
        assert!(err.contains("crc-32 mismatch"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn entry_count_over_cap_is_refused() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-count-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("two.zip");
        write_zip(
            &zip,
            &[
                ("region/r.0.0.mca", b"a".as_slice()),
                ("region/r.0.1.mca", b"b".as_slice()),
            ],
        );
        let err = read_zip_entries(&std::fs::read(&zip).unwrap(), 1).err().expect("refused");
        assert!(err.contains("entries"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn entry_count_under_cap_is_accepted() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("two.zip");
        write_zip(
            &zip,
            &[
                ("region/r.0.0.mca", b"a".as_slice()),
                ("region/r.0.1.mca", b"b".as_slice()),
            ],
        );
        let entries = read_zip_entries(&std::fs::read(&zip).unwrap(), MAX_ENTRIES).expect("accepted");
        assert_eq!(entries.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn declared_size_over_entry_cap_is_refused() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("big.zip");
        write_zip(&zip, &[("region/r.0.0.mca", b"x".as_slice())]);
        let mut bytes = std::fs::read(&zip).unwrap();
        let central_at = bytes.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        let huge = (MAX_ENTRY_BYTES + 1) as u32;
        bytes[central_at + 24..central_at + 28].copy_from_slice(&huge.to_le_bytes());
        let err = read_zip_entries(&bytes, MAX_ENTRIES).err().expect("refused");
        assert!(err.contains("declares"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plan_applies_the_unpack_rules() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("plan.zip");
        write_zip(
            &zip,
            &[
                ("DIM1/region/r.0.0.mca", b"region".as_slice()),
                ("level.dat", b"root".as_slice()),
            ],
        );
        let planned = plan_unpack(&std::fs::read(&zip).unwrap()).expect("accepted");
        assert_eq!(planned, vec![(PathBuf::from("region/r.0.0.mca"), 6)]);
        for bad in ["../escape.txt", "/abs.txt", "a/../../x", "DIM1/../../x", "a\\b"] {
            write_zip(&zip, &[(bad, b"x".as_slice())]);
            assert!(plan_unpack(&std::fs::read(&zip).unwrap()).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn symlink_entry_unpacks_as_a_plain_file() {
        let root = std::env::temp_dir().join(format!("beichen-bundle-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip = root.join("link.zip");
        let target = b"../../etc/passwd";
        write_zip(&zip, &[("region/link.mca", target.as_slice())]);
        let mut bytes = std::fs::read(&zip).unwrap();
        let central_at = bytes.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        let mode = 0o120777u32 << 16;
        bytes[central_at + 38..central_at + 42].copy_from_slice(&mode.to_le_bytes());
        std::fs::write(&zip, &bytes).unwrap();
        assert_eq!(
            plan_unpack(&bytes).expect("accepted"),
            vec![(PathBuf::from("region/link.mca"), target.len())]
        );
        let dest = root.join("out");
        assert_eq!(unpack_bundle(&zip, &dest), Ok(true));
        let meta = std::fs::symlink_metadata(dest.join("region/link.mca")).unwrap();
        assert!(meta.file_type().is_file(), "not a symlink");
        assert_eq!(std::fs::read(dest.join("region/link.mca")).unwrap(), target);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let local_at = out.len();
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&[20, 0]);
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&crc32(data).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            central.extend_from_slice(b"PK\x01\x02");
            central.extend_from_slice(&[20, 0]);
            central.extend_from_slice(&[20, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&crc32(data).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0]);
            central.extend_from_slice(&[0, 0, 0, 0]);
            central.extend_from_slice(&(local_at as u32).to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let central_at = out.len();
        out.extend_from_slice(&central);
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&(central_at as u32).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        std::fs::write(path, out).unwrap();
    }

    #[test]
    fn dimension_dir_rejects_traversal_segments() {
        let root = Path::new("/tmp/world");
        for bad in [
            "a:../../../plugins/.compiled",
            "a:foo/../bar",
            "a:./bar",
            "..:foo",
            ".:foo",
            "a:..",
            "a:.",
        ] {
            assert!(
                dimension_dir(root, bad).is_none(),
                "traversal key {bad:?} must be rejected"
            );
        }
        assert_eq!(
            dimension_dir(root, "uhc:lobby/main"),
            Some(root.join("dimensions/uhc/lobby/main"))
        );
    }
}
