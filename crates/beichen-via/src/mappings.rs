//! Runtime-loaded Mojang-report mapping tables for protocols 763 (1.20.1) ..= 778 (26.4).
//!
//! Loaded once from `<data-dir>/via/mappings.bin.zlib` (or `BEICHEN_VIA_MAPPINGS`, or
//! in-memory bytes via [`ViaMappings::init_from_bytes`] for WASM hosts) into a global
//! `OnceLock<ViaMappings>` and pre-composed for O(1) lookups between any `(src, dst)`
//! protocol pair.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use flate2::read::ZlibDecoder;
use mc_nbt::{Compound, List, Tag};
use rustc_hash::FxHashMap;

use crate::generated::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, PlayClientbound,
    PlayServerbound, ProtocolVersion, RegistryKind,
};

static MAPPINGS_PATH: OnceLock<PathBuf> = OnceLock::new();
static INSTANCE: OnceLock<ViaMappings> = OnceLock::new();
static FALLBACK_INSTANCE: OnceLock<ViaMappings> = OnceLock::new();

/// Protocol phase for packet translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    Login,
    Configuration,
    Play,
}

/// Direction of a Minecraft packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Clientbound,
    Serverbound,
}

#[derive(Debug, Clone)]
pub struct SyncedRegistrySpec {
    pub name: String,
    /// `(entry_key, json_pool_index)` in canonical vanilla order.
    pub entries: Vec<(String, u32)>,
    pub key_to_pool: FxHashMap<String, u32>,
}

pub struct ViaMappings {
    /// `true` when loaded from full multi-version `via/mappings.bin.zlib` (`763..=777`);
    /// `false` when running in native MC 26.3 (`777`) passthrough-only fallback mode.
    multi_version: bool,
    /// `[table_idx][ver_idx][canonical_idx] -> raw packet id (-1 if absent)`
    pkt_canon_to_raw: Vec<Vec<Vec<i16>>>,
    /// `[table_idx][ver_idx][raw_id] -> canonical_idx (u16::MAX if unknown)`
    pkt_raw_to_canon: Vec<Vec<Vec<u16>>>,
    /// Adjacent hops `v -> v+1` (`block_up[v]`) and `v+1 -> v` (`block_down[v]`)
    block_up: Vec<Vec<u16>>,
    block_down: Vec<Vec<u16>>,
    /// Static registries: `[reg_idx][hop]`
    reg_up: Vec<Vec<Vec<i16>>>,
    reg_down: Vec<Vec<Vec<i16>>>,
    /// Per-version entry names for selected named registries
    named_id_to_name: FxHashMap<RegistryKind, Vec<Vec<String>>>,
    named_name_to_id: FxHashMap<RegistryKind, Vec<FxHashMap<String, i32>>>,
    /// Deduplicated JSON payloads for synced registries
    json_pool: Vec<String>,
    /// Synced registries per version `[ver_idx]`
    synced_by_ver: Vec<Vec<SyncedRegistrySpec>>,
    /// Quick lookup `(ver_idx, reg_name) -> index in synced_by_ver[ver_idx]`
    synced_index: Vec<FxHashMap<String, usize>>,
}

impl ViaMappings {
    /// Initialize global `ViaMappings` from an explicit `mappings.bin.zlib` file path.
    ///
    /// Idempotent once initialized.
    pub fn init(path: &Path) -> Result<(), String> {
        if INSTANCE.get().is_some() {
            return Ok(());
        }
        let _ = MAPPINGS_PATH.set(path.to_path_buf());
        let loaded = Self::load_from_path(path)?;
        let _ = INSTANCE.set(loaded);
        Ok(())
    }

    /// Initialize global `ViaMappings` directly from in-memory compressed `mappings.bin.zlib` bytes.
    ///
    /// Useful for WASM guests or embedded harnesses without filesystem access. Idempotent once initialized.
    pub fn init_from_bytes(compressed: &[u8]) -> Result<(), String> {
        if INSTANCE.get().is_some() {
            return Ok(());
        }
        let loaded = Self::load_from_bytes(compressed, "<memory>")?;
        let _ = INSTANCE.set(loaded);
        Ok(())
    }

    /// Initialize global `ViaMappings` by resolving [`Self::resolve_mappings_path`].
    ///
    /// Idempotent once initialized.
    pub fn init_from_env() -> Result<(), String> {
        let _ = Self::try_global()?;
        Ok(())
    }

    /// Resolve the active `mappings.bin.zlib` file path.
    ///
    /// Order:
    /// 1. Explicit path from [`Self::init`]
    /// 2. `BEICHEN_VIA_MAPPINGS` environment variable
    /// 3. `<data-dir>/via/mappings.bin.zlib` (via `mc_data::resolve_asset_path`)
    /// 4. Local `./vanilla-data/via/mappings.bin.zlib` (or workspace `vanilla-data/via/mappings.bin.zlib`)
    pub fn resolve_mappings_path() -> Result<PathBuf, String> {
        if let Some(p) = MAPPINGS_PATH.get() {
            return Ok(p.clone());
        }
        if let Ok(env_path) = std::env::var("BEICHEN_VIA_MAPPINGS") {
            let trimmed = env_path.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_file() {
                    return Ok(p);
                }
                return Err(format!(
                    "BEICHEN_VIA_MAPPINGS points to `{}` which does not exist or is not a file.",
                    p.display()
                ));
            }
        }
        if let Ok(env_dir) = std::env::var("BEICHEN_DATA_DIR") {
            let trimmed = env_dir.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed).join("via/mappings.bin.zlib");
                if p.is_file() {
                    return Ok(p);
                }
                return Err(format!(
                    "Missing optional multi-version `beichen-via` mappings (`{}`).\n\
                     Generate locally under the Minecraft EULA via:\n\
                     \tpython3 tools/via-gen/gen_mappings.py --accept-eula --out {}",
                    p.display(),
                    p.display(),
                ));
            }
        }
        match mc_data::resolve_asset_path("via/mappings.bin.zlib", None) {
            Ok(p) => Ok(p),
            Err(err) => {
                let cwd_local = PathBuf::from("vanilla-data/via/mappings.bin.zlib");
                if cwd_local.is_file() {
                    return Ok(cwd_local);
                }
                if let Some(ws_local) = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|r| r.join("vanilla-data/via/mappings.bin.zlib"))
                    && ws_local.is_file()
                {
                    return Ok(ws_local);
                }
                Err(format!(
                    "Missing optional runtime `beichen-via` mappings (`via/mappings.bin.zlib`): {err}\n\
                     Generate local 1.20–26.2 translation tables under the Minecraft EULA via:\n\
                     \tpython3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib\n\
                     or set `BEICHEN_VIA_MAPPINGS` / `BEICHEN_DATA_DIR`."
                ))
            }
        }
    }

    /// Returns `true` when full multi-version (`1.20–26.3`) translation tables were loaded
    /// from `via/mappings.bin.zlib` (as opposed to native MC 26.3 fallback mode).
    #[inline]
    pub fn is_multi_version(&self) -> bool {
        self.multi_version
    }

    /// Returns `true` if the global `ViaMappings` instance is initialized with full
    /// multi-version (`1.20–26.3`) tables.
    #[inline]
    pub fn has_multi_version() -> bool {
        INSTANCE.get().is_some_and(|m| m.multi_version)
    }

    /// Initialize global `ViaMappings` in native MC 26.3 (`protocol 777`) passthrough-only
    /// mode using the checked-in `mc-data` wire packet constants (zero Mojang assets).
    ///
    /// Idempotent: if full multi-version mappings were already loaded, keeps them.
    /// Unlike `INSTANCE`, calling [`Self::init`] or [`Self::init_from_bytes`] later cleanly
    /// upgrades from fallback mode to full multi-version mappings.
    pub fn init_native_26_3_fallback() -> &'static Self {
        if let Some(inst) = INSTANCE.get() {
            return inst;
        }
        FALLBACK_INSTANCE.get_or_init(Self::build_native_26_3_fallback)
    }

    /// Return the global `ViaMappings` instance, lazily loading from runtime assets if needed.
    #[inline]
    pub fn try_global() -> Result<&'static Self, String> {
        if let Some(inst) = INSTANCE.get() {
            return Ok(inst);
        }
        if let Some(fb) = FALLBACK_INSTANCE.get() {
            return Ok(fb);
        }
        let path = Self::resolve_mappings_path()?;
        let _ = MAPPINGS_PATH.set(path.clone());
        let loaded = Self::load_from_path(&path)?;
        let _ = INSTANCE.set(loaded);
        Ok(INSTANCE.get().expect("beichen-via INSTANCE just initialized"))
    }

    /// Return the global `ViaMappings` instance if full multi-version mappings are available
    /// (loading from disk if not yet initialized, even if native fallback was initialized first),
    /// or `Err` if absent.
    pub fn try_multi_version() -> Result<&'static Self, String> {
        if let Some(inst) = INSTANCE.get() {
            if inst.multi_version {
                return Ok(inst);
            }
            return Err("beichen-via INSTANCE is not multi-version".into());
        }
        let path = Self::resolve_mappings_path()?;
        let _ = MAPPINGS_PATH.set(path.clone());
        let loaded = Self::load_from_path(&path)?;
        let _ = INSTANCE.set(loaded);
        let inst = INSTANCE.get().expect("beichen-via INSTANCE just initialized");
        if inst.multi_version {
            Ok(inst)
        } else {
            Err("beichen-via is initialized in native MC 26.3 fallback mode (via/mappings.bin.zlib not loaded)".into())
        }
    }

    #[inline]
    pub fn global() -> &'static Self {
        Self::try_global().unwrap_or_else(|e| panic!("beichen-via: {e}"))
    }

    fn load_from_path(path: &Path) -> Result<Self, String> {
        let compressed = fs::read(path).map_err(|e| {
            format!(
                "beichen-via: failed to read mappings `{}`: {e}",
                path.display()
            )
        })?;
        Self::load_from_bytes(&compressed, &path.display().to_string())
    }

    fn load_from_bytes(compressed: &[u8], label: &str) -> Result<Self, String> {
        let mut decoder = ZlibDecoder::new(compressed);
        let mut raw = Vec::with_capacity(4 * 1024 * 1024);
        decoder.read_to_end(&mut raw).map_err(|e| {
            format!("beichen-via: failed to inflate `{label}`: {e}")
        })?;

        let mut cur = raw.as_slice();
        if cur.len() < 16 {
            return Err(format!(
                "beichen-via: `{label}` is truncated ({} bytes)",
                cur.len()
            ));
        }
        let magic = take_bytes(&mut cur, 8);
        if magic != b"BVIA0002" {
            return Err(format!("beichen-via: bad mappings archive magic in `{label}`"));
        }

        let n_vers = read_u32(&mut cur) as usize;
        if n_vers != ProtocolVersion::BASE_TABLE_COUNT && n_vers != ProtocolVersion::COUNT {
            return Err(format!(
                "beichen-via: version count mismatch in `{label}`: got {n_vers}, expected {} or {}",
                ProtocolVersion::BASE_TABLE_COUNT,
                ProtocolVersion::COUNT
            ));
        }
        Ok(Self::parse_body(cur, n_vers))
    }

    fn parse_body(mut cur: &[u8], n_vers: usize) -> Self {
        let n_tables = read_u32(&mut cur) as usize;

        let mut pkt_canon_to_raw = Vec::with_capacity(n_tables);
        let mut pkt_raw_to_canon = Vec::with_capacity(n_tables);
        for _ in 0..n_tables {
            let n_canon = read_u32(&mut cur) as usize;
            let mut per_v_c2r = Vec::with_capacity(n_vers);
            let mut per_v_r2c = Vec::with_capacity(n_vers);
            for _ in 0..n_vers {
                let mut c2r = Vec::with_capacity(n_canon);
                let mut max_raw: i16 = -1;
                for _ in 0..n_canon {
                    let id = read_i16(&mut cur);
                    if id > max_raw {
                        max_raw = id;
                    }
                    c2r.push(id);
                }
                let mut r2c = vec![u16::MAX; (max_raw + 1).max(0) as usize];
                for (ci, &raw_id) in c2r.iter().enumerate() {
                    if raw_id >= 0 {
                        r2c[raw_id as usize] = ci as u16;
                    }
                }
                per_v_c2r.push(c2r);
                per_v_r2c.push(r2c);
            }
            pkt_canon_to_raw.push(per_v_c2r);
            pkt_raw_to_canon.push(per_v_r2c);
        }

        let n_hops = n_vers - 1;
        let mut block_up = Vec::with_capacity(n_hops);
        let mut block_down = Vec::with_capacity(n_hops);
        for _ in 0..n_hops {
            let lu = read_u32(&mut cur) as usize;
            let mut up = Vec::with_capacity(lu);
            for _ in 0..lu {
                up.push(read_u16(&mut cur));
            }
            let ld = read_u32(&mut cur) as usize;
            let mut dn = Vec::with_capacity(ld);
            for _ in 0..ld {
                dn.push(read_u16(&mut cur));
            }
            block_up.push(up);
            block_down.push(dn);
        }

        let n_regs = read_u32(&mut cur) as usize;
        assert_eq!(n_regs, RegistryKind::COUNT, "registry count mismatch");
        let mut reg_up = Vec::with_capacity(n_regs);
        let mut reg_down = Vec::with_capacity(n_regs);
        for _ in 0..n_regs {
            let mut ups = Vec::with_capacity(n_hops);
            let mut dns = Vec::with_capacity(n_hops);
            for _ in 0..n_hops {
                let lu = read_u32(&mut cur) as usize;
                let mut u = Vec::with_capacity(lu);
                for _ in 0..lu {
                    u.push(read_i16(&mut cur));
                }
                let ld = read_u32(&mut cur) as usize;
                let mut d = Vec::with_capacity(ld);
                for _ in 0..ld {
                    d.push(read_i16(&mut cur));
                }
                ups.push(u);
                dns.push(d);
            }
            reg_up.push(ups);
            reg_down.push(dns);
        }

        let n_named = read_u32(&mut cur) as usize;
        let mut named_id_to_name = FxHashMap::default();
        let mut named_name_to_id = FxHashMap::default();
        for _ in 0..n_named {
            let rname = read_str(&mut cur);
            let kind = RegistryKind::from_name(&rname).expect("unknown named registry");
            let mut per_v_names = Vec::with_capacity(n_vers);
            let mut per_v_rev = Vec::with_capacity(n_vers);
            for _ in 0..n_vers {
                let cnt = read_u32(&mut cur) as usize;
                let mut arr = Vec::with_capacity(cnt);
                let mut rev = FxHashMap::default();
                for id in 0..cnt {
                    let s = read_str(&mut cur);
                    if !s.is_empty() {
                        rev.insert(s.clone(), id as i32);
                    }
                    arr.push(s);
                }
                per_v_names.push(arr);
                per_v_rev.push(rev);
            }
            named_id_to_name.insert(kind, per_v_names);
            named_name_to_id.insert(kind, per_v_rev);
        }

        // Repair downgrade fallbacks in any existing archive (generated before the
        // semantic rules below were added): item/block registry IDs by name work from
        // the embedded named tables alone; block-state IDs additionally use the 26.4
        // `mc-data` state table when it is available.
        for kind in [RegistryKind::Item, RegistryKind::Block] {
            if let (Some(names), Some(ids)) = (
                named_id_to_name.get(&kind),
                named_name_to_id.get(&kind),
            ) {
                repair_registry_fallbacks(kind, &mut reg_down, names, ids);
            }
        }
        if let (Some(names), Some(ids)) = (
            named_id_to_name.get(&RegistryKind::EntityType),
            named_name_to_id.get(&RegistryKind::EntityType),
        ) {
            repair_entity_fallbacks(&mut reg_down, names, ids);
        }
        if mc_data::is_initialized() || mc_data::init_from_env().is_ok() {
            if let Some(block_ids) = named_name_to_id.get(&RegistryKind::Block) {
                repair_block_state_fallbacks(&mut block_down, block_ids);
            }
        }

        let pool_len = read_u32(&mut cur) as usize;
        let mut json_pool = Vec::with_capacity(pool_len);
        for _ in 0..pool_len {
            json_pool.push(read_str(&mut cur));
        }

        let mut synced_by_ver = Vec::with_capacity(n_vers);
        let mut synced_index = Vec::with_capacity(n_vers);
        for _ in 0..n_vers {
            let n_sr = read_u32(&mut cur) as usize;
            let mut specs = Vec::with_capacity(n_sr);
            let mut idx_map = FxHashMap::default();
            for sidx in 0..n_sr {
                let name = read_str(&mut cur);
                let n_ent = read_u32(&mut cur) as usize;
                let mut entries = Vec::with_capacity(n_ent);
                let mut key_to_pool = FxHashMap::default();
                for _ in 0..n_ent {
                    let k = read_str(&mut cur);
                    let pidx = read_u32(&mut cur);
                    key_to_pool.insert(k.clone(), pidx);
                    entries.push((k, pidx));
                }
                idx_map.insert(name.clone(), sidx);
                specs.push(SyncedRegistrySpec { name, entries, key_to_pool });
            }
            synced_by_ver.push(specs);
            synced_index.push(idx_map);
        }

        debug_assert!(cur.is_empty(), "trailing bytes in mappings.bin");

        // Backward-compatibility: `BVIA0002` archives with 16 base versions (`1.20.1..=26.4`)
        // extend cleanly to `26.4.1` (slot 16) with identical tables and identity hop `15 <-> 16`.
        if n_vers == ProtocolVersion::BASE_TABLE_COUNT
            && ProtocolVersion::COUNT == ProtocolVersion::BASE_TABLE_COUNT + 1
        {
            let v264 = ProtocolVersion::V26_4.idx();
            for per_v in &mut pkt_canon_to_raw {
                let cloned = per_v[v264].clone();
                per_v.push(cloned);
            }
            for per_v in &mut pkt_raw_to_canon {
                let cloned = per_v[v264].clone();
                per_v.push(cloned);
            }
            let n_states = block_down
                .get(v264 - 1)
                .map_or(0, Vec::len);
            let ident_blocks: Vec<u16> = (0..n_states).map(|i| i as u16).collect();
            block_up.push(ident_blocks.clone());
            block_down.push(ident_blocks);
            for ridx in 0..n_regs {
                let n_ent = reg_down[ridx]
                    .get(v264 - 1)
                    .map_or(0, Vec::len);
                let ident_reg: Vec<i16> = (0..n_ent).map(|i| i as i16).collect();
                reg_up[ridx].push(ident_reg.clone());
                reg_down[ridx].push(ident_reg);
            }
            for per_v in named_id_to_name.values_mut() {
                let cloned = per_v[v264].clone();
                per_v.push(cloned);
            }
            for per_v in named_name_to_id.values_mut() {
                let cloned = per_v[v264].clone();
                per_v.push(cloned);
            }
            let specs_cloned = synced_by_ver[v264].clone();
            synced_by_ver.push(specs_cloned);
            let idx_cloned = synced_index[v264].clone();
            synced_index.push(idx_cloned);
        }

        Self {
            multi_version: true,
            pkt_canon_to_raw,
            pkt_raw_to_canon,
            block_up,
            block_down,
            reg_up,
            reg_down,
            named_id_to_name,
            named_name_to_id,
            json_pool,
            synced_by_ver,
            synced_index,
        }
    }

    /// Construct a lightweight native MC 26.4 (`protocol 778`) packet-ID table directly from
    /// `mc_data::packets` constants so `beichenmc-proxy` runs native 26.4 passthrough,
    /// Bedrock (`beichen-geyser`), Auth, Bans, and PlHide without requiring `via/mappings.bin.zlib`.
    fn build_native_26_3_fallback() -> Self {
        use mc_data::packets::{configuration, login, play};

        let n_vers = ProtocolVersion::COUNT;
        let v26 = ProtocolVersion::V26_4.idx();
        let n_hops = n_vers - 1;

        fn build_table(
            n_vers: usize,
            v26: usize,
            n_canon: usize,
            entries: &[(u16, i32)],
        ) -> (Vec<Vec<i16>>, Vec<Vec<u16>>) {
            let mut per_v_c2r = vec![vec![-1i16; n_canon]; n_vers];
            let mut per_v_r2c = vec![Vec::new(); n_vers];
            let max_raw = entries.iter().map(|&(_, raw)| raw).max().unwrap_or(-1);
            let mut r2c = vec![u16::MAX; (max_raw + 1).max(0) as usize];
            for &(canon, raw) in entries {
                if (canon as usize) < n_canon && raw >= 0 {
                    per_v_c2r[v26][canon as usize] = raw as i16;
                    r2c[raw as usize] = canon;
                }
            }
            per_v_r2c[v26] = r2c;
            // Share native 26.4 packet IDs with 26.4.1 (779) in zero-asset fallback mode.
            let v2641 = ProtocolVersion::V26_4_1.idx();
            if v2641 < n_vers {
                per_v_c2r[v2641] = per_v_c2r[v26].clone();
                per_v_r2c[v2641] = per_v_r2c[v26].clone();
            }
            (per_v_c2r, per_v_r2c)
        }

        let login_s2c_entries: &[(u16, i32)] = &[
            (LoginClientbound::ApplyOptions as u16, login::clientbound::APPLY_OPTIONS),
            (LoginClientbound::CookieRequest as u16, login::clientbound::COOKIE_REQUEST),
            (LoginClientbound::CustomQuery as u16, login::clientbound::CUSTOM_QUERY),
            (LoginClientbound::Key as u16, login::clientbound::KEY),
            (LoginClientbound::SetupCompression as u16, login::clientbound::SETUP_COMPRESSION),
            (LoginClientbound::LoginDisconnect as u16, login::clientbound::LOGIN_DISCONNECT),
            (LoginClientbound::LoginFinished as u16, login::clientbound::LOGIN_FINISHED),
        ];
        let login_c2s_entries: &[(u16, i32)] = &[
            (LoginServerbound::CookieResponse as u16, login::serverbound::COOKIE_RESPONSE),
            (LoginServerbound::CustomQueryAnswer as u16, login::serverbound::CUSTOM_QUERY_ANSWER),
            (LoginServerbound::Hello as u16, login::serverbound::HELLO),
            (LoginServerbound::Key as u16, login::serverbound::KEY),
            (LoginServerbound::LoginAcknowledged as u16, login::serverbound::LOGIN_ACKNOWLEDGED),
            (LoginServerbound::OptionsApplied as u16, login::serverbound::OPTIONS_APPLIED),
        ];
        let cfg_s2c_entries: &[(u16, i32)] = &[
            (ConfigClientbound::ClearDialog as u16, configuration::clientbound::CLEAR_DIALOG),
            (ConfigClientbound::CodeOfConduct as u16, configuration::clientbound::CODE_OF_CONDUCT),
            (ConfigClientbound::Commands as u16, configuration::clientbound::COMMANDS),
            (ConfigClientbound::CookieRequest as u16, configuration::clientbound::COOKIE_REQUEST),
            (ConfigClientbound::CustomPayload as u16, configuration::clientbound::CUSTOM_PAYLOAD),
            (ConfigClientbound::CustomReportDetails as u16, configuration::clientbound::CUSTOM_REPORT_DETAILS),
            (ConfigClientbound::Disconnect as u16, configuration::clientbound::DISCONNECT),
            (ConfigClientbound::FinishConfiguration as u16, configuration::clientbound::FINISH_CONFIGURATION),
            (ConfigClientbound::KeepAlive as u16, configuration::clientbound::KEEP_ALIVE),
            (ConfigClientbound::Ping as u16, configuration::clientbound::PING),
            (ConfigClientbound::PostEffects as u16, configuration::clientbound::POST_EFFECTS),
            (ConfigClientbound::RegistryData as u16, configuration::clientbound::REGISTRY_DATA),
            (ConfigClientbound::ResetChat as u16, configuration::clientbound::RESET_CHAT),
            (ConfigClientbound::ResourcePackPop as u16, configuration::clientbound::RESOURCE_PACK_POP),
            (ConfigClientbound::ResourcePackPush as u16, configuration::clientbound::RESOURCE_PACK_PUSH),
            (ConfigClientbound::SelectKnownPacks as u16, configuration::clientbound::SELECT_KNOWN_PACKS),
            (ConfigClientbound::ServerLinks as u16, configuration::clientbound::SERVER_LINKS),
            (ConfigClientbound::ShowDialog as u16, configuration::clientbound::SHOW_DIALOG),
            (ConfigClientbound::StoreCookie as u16, configuration::clientbound::STORE_COOKIE),
            (ConfigClientbound::Transfer as u16, configuration::clientbound::TRANSFER),
            (ConfigClientbound::UpdateEnabledFeatures as u16, configuration::clientbound::UPDATE_ENABLED_FEATURES),
            (ConfigClientbound::UpdateTags as u16, configuration::clientbound::UPDATE_TAGS),
        ];
        let cfg_c2s_entries: &[(u16, i32)] = &[
            (ConfigServerbound::AcceptCodeOfConduct as u16, configuration::serverbound::ACCEPT_CODE_OF_CONDUCT),
            (ConfigServerbound::ClientInformation as u16, configuration::serverbound::CLIENT_INFORMATION),
            (ConfigServerbound::CookieResponse as u16, configuration::serverbound::COOKIE_RESPONSE),
            (ConfigServerbound::CustomClickAction as u16, configuration::serverbound::CUSTOM_CLICK_ACTION),
            (ConfigServerbound::CustomPayload as u16, configuration::serverbound::CUSTOM_PAYLOAD),
            (ConfigServerbound::FinishConfiguration as u16, configuration::serverbound::FINISH_CONFIGURATION),
            (ConfigServerbound::KeepAlive as u16, configuration::serverbound::KEEP_ALIVE),
            (ConfigServerbound::Pong as u16, configuration::serverbound::PONG),
            (ConfigServerbound::ResourcePack as u16, configuration::serverbound::RESOURCE_PACK),
            (ConfigServerbound::SelectKnownPacks as u16, configuration::serverbound::SELECT_KNOWN_PACKS),
        ];
        let play_s2c_entries: &[(u16, i32)] = &[
            (PlayClientbound::AddEntity as u16, play::clientbound::ADD_ENTITY),
            (PlayClientbound::AddEntityMotion as u16, play::clientbound::ADD_ENTITY_MOTION),
            (PlayClientbound::AddTransientBlock as u16, play::clientbound::ADD_TRANSIENT_BLOCK),
            (PlayClientbound::Animate as u16, play::clientbound::ANIMATE),
            (PlayClientbound::AwardStats as u16, play::clientbound::AWARD_STATS),
            (PlayClientbound::BlockChangedAck as u16, play::clientbound::BLOCK_CHANGED_ACK),
            (PlayClientbound::BlockDestruction as u16, play::clientbound::BLOCK_DESTRUCTION),
            (PlayClientbound::BlockEntityData as u16, play::clientbound::BLOCK_ENTITY_DATA),
            (PlayClientbound::BlockEvent as u16, play::clientbound::BLOCK_EVENT),
            (PlayClientbound::BlockUpdate as u16, play::clientbound::BLOCK_UPDATE),
            (PlayClientbound::BossEvent as u16, play::clientbound::BOSS_EVENT),
            (PlayClientbound::BundleDelimiter as u16, play::clientbound::BUNDLE_DELIMITER),
            (PlayClientbound::ChangeDifficulty as u16, play::clientbound::CHANGE_DIFFICULTY),
            (PlayClientbound::ChunkBatchFinished as u16, play::clientbound::CHUNK_BATCH_FINISHED),
            (PlayClientbound::ChunkBatchStart as u16, play::clientbound::CHUNK_BATCH_START),
            (PlayClientbound::ChunksBiomes as u16, play::clientbound::CHUNKS_BIOMES),
            (PlayClientbound::ClearDialog as u16, play::clientbound::CLEAR_DIALOG),
            (PlayClientbound::ClearTitles as u16, play::clientbound::CLEAR_TITLES),
            (PlayClientbound::CommandSuggestions as u16, play::clientbound::COMMAND_SUGGESTIONS),
            (PlayClientbound::Commands as u16, play::clientbound::COMMANDS),
            (PlayClientbound::ContainerClose as u16, play::clientbound::CONTAINER_CLOSE),
            (PlayClientbound::ContainerSetContent as u16, play::clientbound::CONTAINER_SET_CONTENT),
            (PlayClientbound::ContainerSetData as u16, play::clientbound::CONTAINER_SET_DATA),
            (PlayClientbound::ContainerSetSlot as u16, play::clientbound::CONTAINER_SET_SLOT),
            (PlayClientbound::CookieRequest as u16, play::clientbound::COOKIE_REQUEST),
            (PlayClientbound::Cooldown as u16, play::clientbound::COOLDOWN),
            (PlayClientbound::CustomChatCompletions as u16, play::clientbound::CUSTOM_CHAT_COMPLETIONS),
            (PlayClientbound::CustomPayload as u16, play::clientbound::CUSTOM_PAYLOAD),
            (PlayClientbound::CustomReportDetails as u16, play::clientbound::CUSTOM_REPORT_DETAILS),
            (PlayClientbound::DamageEvent as u16, play::clientbound::DAMAGE_EVENT),
            (PlayClientbound::DebugBlockValue as u16, play::clientbound::DEBUG_BLOCK_VALUE),
            (PlayClientbound::DebugChunkValue as u16, play::clientbound::DEBUG_CHUNK_VALUE),
            (PlayClientbound::DebugEntityValue as u16, play::clientbound::DEBUG_ENTITY_VALUE),
            (PlayClientbound::DebugEvent as u16, play::clientbound::DEBUG_EVENT),
            (PlayClientbound::DebugSample as u16, play::clientbound::DEBUG_SAMPLE),
            (PlayClientbound::DeleteChat as u16, play::clientbound::DELETE_CHAT),
            (PlayClientbound::Disconnect as u16, play::clientbound::DISCONNECT),
            (PlayClientbound::DisguisedChat as u16, play::clientbound::DISGUISED_CHAT),
            (PlayClientbound::EntityEvent as u16, play::clientbound::ENTITY_EVENT),
            (PlayClientbound::EntityPositionSync as u16, play::clientbound::ENTITY_POSITION_SYNC),
            (PlayClientbound::Explode as u16, play::clientbound::EXPLODE),
            (PlayClientbound::ForgetLevelChunk as u16, play::clientbound::FORGET_LEVEL_CHUNK),
            (PlayClientbound::GameEvent as u16, play::clientbound::GAME_EVENT),
            (PlayClientbound::GameRuleValues as u16, play::clientbound::GAME_RULE_VALUES),
            (PlayClientbound::GameTestHighlightPos as u16, play::clientbound::GAME_TEST_HIGHLIGHT_POS),
            (PlayClientbound::HurtAnimation as u16, play::clientbound::HURT_ANIMATION),
            (PlayClientbound::InitializeBorder as u16, play::clientbound::INITIALIZE_BORDER),
            (PlayClientbound::KeepAlive as u16, play::clientbound::KEEP_ALIVE),
            (PlayClientbound::LevelChunkWithLight as u16, play::clientbound::LEVEL_CHUNK_WITH_LIGHT),
            (PlayClientbound::LevelEvent as u16, play::clientbound::LEVEL_EVENT),
            (PlayClientbound::LevelParticles as u16, play::clientbound::LEVEL_PARTICLES),
            (PlayClientbound::LightUpdate as u16, play::clientbound::LIGHT_UPDATE),
            (PlayClientbound::Login as u16, play::clientbound::LOGIN),
            (PlayClientbound::LowDiskSpaceWarning as u16, play::clientbound::LOW_DISK_SPACE_WARNING),
            (PlayClientbound::MapItemData as u16, play::clientbound::MAP_ITEM_DATA),
            (PlayClientbound::MerchantOffers as u16, play::clientbound::MERCHANT_OFFERS),
            (PlayClientbound::MountScreenOpen as u16, play::clientbound::MOUNT_SCREEN_OPEN),
            (PlayClientbound::MoveEntityPos as u16, play::clientbound::MOVE_ENTITY_POS),
            (PlayClientbound::MoveEntityPosRot as u16, play::clientbound::MOVE_ENTITY_POS_ROT),
            (PlayClientbound::MoveEntityRot as u16, play::clientbound::MOVE_ENTITY_ROT),
            (PlayClientbound::MoveMinecartAlongTrack as u16, play::clientbound::MOVE_MINECART_ALONG_TRACK),
            (PlayClientbound::MoveVehicle as u16, play::clientbound::MOVE_VEHICLE),
            (PlayClientbound::OpenBook as u16, play::clientbound::OPEN_BOOK),
            (PlayClientbound::OpenScreen as u16, play::clientbound::OPEN_SCREEN),
            (PlayClientbound::OpenSignEditor as u16, play::clientbound::OPEN_SIGN_EDITOR),
            (PlayClientbound::Ping as u16, play::clientbound::PING),
            (PlayClientbound::PlaceGhostRecipe as u16, play::clientbound::PLACE_GHOST_RECIPE),
            (PlayClientbound::PlayerAbilities as u16, play::clientbound::PLAYER_ABILITIES),
            (PlayClientbound::PlayerChat as u16, play::clientbound::PLAYER_CHAT),
            (PlayClientbound::PlayerCombatEnd as u16, play::clientbound::PLAYER_COMBAT_END),
            (PlayClientbound::PlayerCombatEnter as u16, play::clientbound::PLAYER_COMBAT_ENTER),
            (PlayClientbound::PlayerCombatKill as u16, play::clientbound::PLAYER_COMBAT_KILL),
            (PlayClientbound::PlayerInfoRemove as u16, play::clientbound::PLAYER_INFO_REMOVE),
            (PlayClientbound::PlayerInfoUpdate as u16, play::clientbound::PLAYER_INFO_UPDATE),
            (PlayClientbound::PlayerLookAt as u16, play::clientbound::PLAYER_LOOK_AT),
            (PlayClientbound::PlayerPosition as u16, play::clientbound::PLAYER_POSITION),
            (PlayClientbound::PlayerRotation as u16, play::clientbound::PLAYER_ROTATION),
            (PlayClientbound::PongResponse as u16, play::clientbound::PONG_RESPONSE),
            (PlayClientbound::PostEffects as u16, play::clientbound::POST_EFFECTS),
            (PlayClientbound::ProjectilePower as u16, play::clientbound::PROJECTILE_POWER),
            (PlayClientbound::RecipeBookAdd as u16, play::clientbound::RECIPE_BOOK_ADD),
            (PlayClientbound::RecipeBookRemove as u16, play::clientbound::RECIPE_BOOK_REMOVE),
            (PlayClientbound::RecipeBookSettings as u16, play::clientbound::RECIPE_BOOK_SETTINGS),
            (PlayClientbound::RemoveEntities as u16, play::clientbound::REMOVE_ENTITIES),
            (PlayClientbound::RemoveMobEffect as u16, play::clientbound::REMOVE_MOB_EFFECT),
            (PlayClientbound::ResetScore as u16, play::clientbound::RESET_SCORE),
            (PlayClientbound::ResourcePackPop as u16, play::clientbound::RESOURCE_PACK_POP),
            (PlayClientbound::ResourcePackPush as u16, play::clientbound::RESOURCE_PACK_PUSH),
            (PlayClientbound::Respawn as u16, play::clientbound::RESPAWN),
            (PlayClientbound::RotateHead as u16, play::clientbound::ROTATE_HEAD),
            (PlayClientbound::SectionBlocksUpdate as u16, play::clientbound::SECTION_BLOCKS_UPDATE),
            (PlayClientbound::SelectAdvancementsTab as u16, play::clientbound::SELECT_ADVANCEMENTS_TAB),
            (PlayClientbound::ServerData as u16, play::clientbound::SERVER_DATA),
            (PlayClientbound::ServerLinks as u16, play::clientbound::SERVER_LINKS),
            (PlayClientbound::SetActionBarText as u16, play::clientbound::SET_ACTION_BAR_TEXT),
            (PlayClientbound::SetBorderCenter as u16, play::clientbound::SET_BORDER_CENTER),
            (PlayClientbound::SetBorderLerpSize as u16, play::clientbound::SET_BORDER_LERP_SIZE),
            (PlayClientbound::SetBorderSize as u16, play::clientbound::SET_BORDER_SIZE),
            (PlayClientbound::SetBorderWarningDelay as u16, play::clientbound::SET_BORDER_WARNING_DELAY),
            (PlayClientbound::SetBorderWarningDistance as u16, play::clientbound::SET_BORDER_WARNING_DISTANCE),
            (PlayClientbound::SetCamera as u16, play::clientbound::SET_CAMERA),
            (PlayClientbound::SetChunkCacheCenter as u16, play::clientbound::SET_CHUNK_CACHE_CENTER),
            (PlayClientbound::SetChunkCacheRadius as u16, play::clientbound::SET_CHUNK_CACHE_RADIUS),
            (PlayClientbound::SetCursorItem as u16, play::clientbound::SET_CURSOR_ITEM),
            (PlayClientbound::SetDefaultSpawnPosition as u16, play::clientbound::SET_DEFAULT_SPAWN_POSITION),
            (PlayClientbound::SetDisplayObjective as u16, play::clientbound::SET_DISPLAY_OBJECTIVE),
            (PlayClientbound::SetEntityData as u16, play::clientbound::SET_ENTITY_DATA),
            (PlayClientbound::SetEntityLink as u16, play::clientbound::SET_ENTITY_LINK),
            (PlayClientbound::SetEntityMotion as u16, play::clientbound::SET_ENTITY_MOTION),
            (PlayClientbound::SetEquipment as u16, play::clientbound::SET_EQUIPMENT),
            (PlayClientbound::SetExperience as u16, play::clientbound::SET_EXPERIENCE),
            (PlayClientbound::SetHealth as u16, play::clientbound::SET_HEALTH),
            (PlayClientbound::SetHeldSlot as u16, play::clientbound::SET_HELD_SLOT),
            (PlayClientbound::SetObjective as u16, play::clientbound::SET_OBJECTIVE),
            (PlayClientbound::SetPassengers as u16, play::clientbound::SET_PASSENGERS),
            (PlayClientbound::SetPlayerInventory as u16, play::clientbound::SET_PLAYER_INVENTORY),
            (PlayClientbound::SetPlayerTeam as u16, play::clientbound::SET_PLAYER_TEAM),
            (PlayClientbound::SetScore as u16, play::clientbound::SET_SCORE),
            (PlayClientbound::SetSimulationDistance as u16, play::clientbound::SET_SIMULATION_DISTANCE),
            (PlayClientbound::SetSubtitleText as u16, play::clientbound::SET_SUBTITLE_TEXT),
            (PlayClientbound::SetTime as u16, play::clientbound::SET_TIME),
            (PlayClientbound::SetTitleText as u16, play::clientbound::SET_TITLE_TEXT),
            (PlayClientbound::SetTitlesAnimation as u16, play::clientbound::SET_TITLES_ANIMATION),
            (PlayClientbound::ShowDialog as u16, play::clientbound::SHOW_DIALOG),
            (PlayClientbound::Sound as u16, play::clientbound::SOUND),
            (PlayClientbound::SoundEntity as u16, play::clientbound::SOUND_ENTITY),
            (PlayClientbound::StartConfiguration as u16, play::clientbound::START_CONFIGURATION),
            (PlayClientbound::StopSound as u16, play::clientbound::STOP_SOUND),
            (PlayClientbound::StoreCookie as u16, play::clientbound::STORE_COOKIE),
            (PlayClientbound::SwingAnimation as u16, play::clientbound::SWING_ANIMATION),
            (PlayClientbound::SystemChat as u16, play::clientbound::SYSTEM_CHAT),
            (PlayClientbound::TabList as u16, play::clientbound::TAB_LIST),
            (PlayClientbound::TagQuery as u16, play::clientbound::TAG_QUERY),
            (PlayClientbound::TakeItemEntity as u16, play::clientbound::TAKE_ITEM_ENTITY),
            (PlayClientbound::TeleportEntity as u16, play::clientbound::TELEPORT_ENTITY),
            (PlayClientbound::TestInstanceBlockStatus as u16, play::clientbound::TEST_INSTANCE_BLOCK_STATUS),
            (PlayClientbound::TickingState as u16, play::clientbound::TICKING_STATE),
            (PlayClientbound::TickingStep as u16, play::clientbound::TICKING_STEP),
            (PlayClientbound::Transfer as u16, play::clientbound::TRANSFER),
            (PlayClientbound::UpdateAdvancements as u16, play::clientbound::UPDATE_ADVANCEMENTS),
            (PlayClientbound::UpdateAttributes as u16, play::clientbound::UPDATE_ATTRIBUTES),
            (PlayClientbound::UpdateMobEffect as u16, play::clientbound::UPDATE_MOB_EFFECT),
            (PlayClientbound::UpdateRecipes as u16, play::clientbound::UPDATE_RECIPES),
            (PlayClientbound::UpdateTags as u16, play::clientbound::UPDATE_TAGS),
            (PlayClientbound::Waypoint as u16, play::clientbound::WAYPOINT),
        ];
        let play_c2s_entries: &[(u16, i32)] = &[
            (PlayServerbound::AcceptTeleportation as u16, play::serverbound::ACCEPT_TELEPORTATION),
            (PlayServerbound::Attack as u16, play::serverbound::ATTACK),
            (PlayServerbound::BlockEntityTagQuery as u16, play::serverbound::BLOCK_ENTITY_TAG_QUERY),
            (PlayServerbound::BundleItemSelected as u16, play::serverbound::BUNDLE_ITEM_SELECTED),
            (PlayServerbound::ChangeDifficulty as u16, play::serverbound::CHANGE_DIFFICULTY),
            (PlayServerbound::ChangeGameMode as u16, play::serverbound::CHANGE_GAME_MODE),
            (PlayServerbound::Chat as u16, play::serverbound::CHAT),
            (PlayServerbound::ChatAck as u16, play::serverbound::CHAT_ACK),
            (PlayServerbound::ChatCommand as u16, play::serverbound::CHAT_COMMAND),
            (PlayServerbound::ChatCommandSigned as u16, play::serverbound::CHAT_COMMAND_SIGNED),
            (PlayServerbound::ChatSessionUpdate as u16, play::serverbound::CHAT_SESSION_UPDATE),
            (PlayServerbound::ChunkBatchReceived as u16, play::serverbound::CHUNK_BATCH_RECEIVED),
            (PlayServerbound::ClientCommand as u16, play::serverbound::CLIENT_COMMAND),
            (PlayServerbound::ClientInformation as u16, play::serverbound::CLIENT_INFORMATION),
            (PlayServerbound::ClientTickEnd as u16, play::serverbound::CLIENT_TICK_END),
            (PlayServerbound::CommandSuggestion as u16, play::serverbound::COMMAND_SUGGESTION),
            (PlayServerbound::ConfigurationAcknowledged as u16, play::serverbound::CONFIGURATION_ACKNOWLEDGED),
            (PlayServerbound::ContainerButtonClick as u16, play::serverbound::CONTAINER_BUTTON_CLICK),
            (PlayServerbound::ContainerClick as u16, play::serverbound::CONTAINER_CLICK),
            (PlayServerbound::ContainerClose as u16, play::serverbound::CONTAINER_CLOSE),
            (PlayServerbound::ContainerSlotStateChanged as u16, play::serverbound::CONTAINER_SLOT_STATE_CHANGED),
            (PlayServerbound::CookieResponse as u16, play::serverbound::COOKIE_RESPONSE),
            (PlayServerbound::CustomClickAction as u16, play::serverbound::CUSTOM_CLICK_ACTION),
            (PlayServerbound::CustomPayload as u16, play::serverbound::CUSTOM_PAYLOAD),
            (PlayServerbound::DebugSubscriptionRequest as u16, play::serverbound::DEBUG_SUBSCRIPTION_REQUEST),
            (PlayServerbound::EditBook as u16, play::serverbound::EDIT_BOOK),
            (PlayServerbound::EntityTagQuery as u16, play::serverbound::ENTITY_TAG_QUERY),
            (PlayServerbound::Interact as u16, play::serverbound::INTERACT),
            (PlayServerbound::JigsawGenerate as u16, play::serverbound::JIGSAW_GENERATE),
            (PlayServerbound::KeepAlive as u16, play::serverbound::KEEP_ALIVE),
            (PlayServerbound::LockDifficulty as u16, play::serverbound::LOCK_DIFFICULTY),
            (PlayServerbound::MovePlayerPos as u16, play::serverbound::MOVE_PLAYER_POS),
            (PlayServerbound::MovePlayerPosRot as u16, play::serverbound::MOVE_PLAYER_POS_ROT),
            (PlayServerbound::MovePlayerRot as u16, play::serverbound::MOVE_PLAYER_ROT),
            (PlayServerbound::MovePlayerStatusOnly as u16, play::serverbound::MOVE_PLAYER_STATUS_ONLY),
            (PlayServerbound::MoveVehicle as u16, play::serverbound::MOVE_VEHICLE),
            (PlayServerbound::PaddleBoat as u16, play::serverbound::PADDLE_BOAT),
            (PlayServerbound::PickItemFromBlock as u16, play::serverbound::PICK_ITEM_FROM_BLOCK),
            (PlayServerbound::PickItemFromEntity as u16, play::serverbound::PICK_ITEM_FROM_ENTITY),
            (PlayServerbound::PingRequest as u16, play::serverbound::PING_REQUEST),
            (PlayServerbound::PlaceRecipe as u16, play::serverbound::PLACE_RECIPE),
            (PlayServerbound::PlayerAbilities as u16, play::serverbound::PLAYER_ABILITIES),
            (PlayServerbound::PlayerAction as u16, play::serverbound::PLAYER_ACTION),
            (PlayServerbound::PlayerCommand as u16, play::serverbound::PLAYER_COMMAND),
            (PlayServerbound::PlayerInput as u16, play::serverbound::PLAYER_INPUT),
            (PlayServerbound::PlayerLoaded as u16, play::serverbound::PLAYER_LOADED),
            (PlayServerbound::Pong as u16, play::serverbound::PONG),
            (PlayServerbound::Punch as u16, play::serverbound::PUNCH),
            (PlayServerbound::RecipeBookChangeSettings as u16, play::serverbound::RECIPE_BOOK_CHANGE_SETTINGS),
            (PlayServerbound::RecipeBookSeenRecipe as u16, play::serverbound::RECIPE_BOOK_SEEN_RECIPE),
            (PlayServerbound::RenameItem as u16, play::serverbound::RENAME_ITEM),
            (PlayServerbound::ResourcePack as u16, play::serverbound::RESOURCE_PACK),
            (PlayServerbound::SeenAdvancements as u16, play::serverbound::SEEN_ADVANCEMENTS),
            (PlayServerbound::SelectTrade as u16, play::serverbound::SELECT_TRADE),
            (PlayServerbound::SetBeacon as u16, play::serverbound::SET_BEACON),
            (PlayServerbound::SetCarriedItem as u16, play::serverbound::SET_CARRIED_ITEM),
            (PlayServerbound::SetCommandBlock as u16, play::serverbound::SET_COMMAND_BLOCK),
            (PlayServerbound::SetCommandMinecart as u16, play::serverbound::SET_COMMAND_MINECART),
            (PlayServerbound::SetCreativeModeSlot as u16, play::serverbound::SET_CREATIVE_MODE_SLOT),
            (PlayServerbound::SetGameRule as u16, play::serverbound::SET_GAME_RULE),
            (PlayServerbound::SetJigsawBlock as u16, play::serverbound::SET_JIGSAW_BLOCK),
            (PlayServerbound::SetStructureBlock as u16, play::serverbound::SET_STRUCTURE_BLOCK),
            (PlayServerbound::SetTestBlock as u16, play::serverbound::SET_TEST_BLOCK),
            (PlayServerbound::SignUpdate as u16, play::serverbound::SIGN_UPDATE),
            (PlayServerbound::SpectatorAction as u16, play::serverbound::SPECTATOR_ACTION),
            (PlayServerbound::TeleportToEntity as u16, play::serverbound::TELEPORT_TO_ENTITY),
            (PlayServerbound::TestInstanceBlockAction as u16, play::serverbound::TEST_INSTANCE_BLOCK_ACTION),
            (PlayServerbound::UseItem as u16, play::serverbound::USE_ITEM),
            (PlayServerbound::UseItemOn as u16, play::serverbound::USE_ITEM_ON),
        ];

        let tables = [
            build_table(n_vers, v26, LoginClientbound::COUNT, login_s2c_entries),
            build_table(n_vers, v26, LoginServerbound::COUNT, login_c2s_entries),
            build_table(n_vers, v26, ConfigClientbound::COUNT, cfg_s2c_entries),
            build_table(n_vers, v26, ConfigServerbound::COUNT, cfg_c2s_entries),
            build_table(n_vers, v26, PlayClientbound::COUNT, play_s2c_entries),
            build_table(n_vers, v26, PlayServerbound::COUNT, play_c2s_entries),
        ];
        let mut pkt_canon_to_raw = Vec::with_capacity(tables.len());
        let mut pkt_raw_to_canon = Vec::with_capacity(tables.len());
        for (c2r, r2c) in tables {
            pkt_canon_to_raw.push(c2r);
            pkt_raw_to_canon.push(r2c);
        }

        Self {
            multi_version: false,
            pkt_canon_to_raw,
            pkt_raw_to_canon,
            block_up: vec![Vec::new(); n_hops],
            block_down: vec![Vec::new(); n_hops],
            reg_up: vec![vec![Vec::new(); n_hops]; RegistryKind::COUNT],
            reg_down: vec![vec![Vec::new(); n_hops]; RegistryKind::COUNT],
            named_id_to_name: FxHashMap::default(),
            named_name_to_id: FxHashMap::default(),
            json_pool: Vec::new(),
            synced_by_ver: vec![Vec::new(); n_vers],
            synced_index: vec![FxHashMap::default(); n_vers],
        }
    }

    #[inline]
    pub const fn table_idx(phase: Phase, dir: Direction) -> usize {
        match (phase, dir) {
            (Phase::Login, Direction::Clientbound) => LoginClientbound::TABLE_IDX,
            (Phase::Login, Direction::Serverbound) => LoginServerbound::TABLE_IDX,
            (Phase::Configuration, Direction::Clientbound) => ConfigClientbound::TABLE_IDX,
            (Phase::Configuration, Direction::Serverbound) => ConfigServerbound::TABLE_IDX,
            (Phase::Play, Direction::Clientbound) => PlayClientbound::TABLE_IDX,
            (Phase::Play, Direction::Serverbound) => PlayServerbound::TABLE_IDX,
        }
    }

    #[inline]
    pub fn raw_to_canonical(
        &self,
        phase: Phase,
        dir: Direction,
        ver: ProtocolVersion,
        raw_id: i32,
    ) -> Option<u16> {
        if raw_id < 0 {
            return None;
        }
        let table = &self.pkt_raw_to_canon[Self::table_idx(phase, dir)][ver.idx()];
        let c = *table.get(raw_id as usize)?;
        (c != u16::MAX).then_some(c)
    }

    #[inline]
    pub fn canonical_to_raw(
        &self,
        phase: Phase,
        dir: Direction,
        ver: ProtocolVersion,
        canonical: u16,
    ) -> Option<i32> {
        let table = &self.pkt_canon_to_raw[Self::table_idx(phase, dir)][ver.idx()];
        let id = *table.get(canonical as usize)?;
        (id >= 0).then_some(id as i32)
    }

    #[inline]
    pub fn remap_packet_id(
        &self,
        phase: Phase,
        dir: Direction,
        src: ProtocolVersion,
        dst: ProtocolVersion,
        raw_id: i32,
    ) -> Option<i32> {
        let canon = self.raw_to_canonical(phase, dir, src, raw_id)?;
        self.canonical_to_raw(phase, dir, dst, canon)
    }

    /// Total number of block states in protocol `ver` (0 if unavailable).
    #[inline]
    pub fn block_state_count(&self, ver: ProtocolVersion) -> usize {
        let v = ver.idx();
        if let Some(tbl) = self.block_up.get(v) {
            tbl.len()
        } else if v > 0 {
            self.block_down.get(v - 1).map_or(0, Vec::len)
        } else {
            0
        }
    }

    /// Map a block state ID across any `(src, dst)` pair in `763..=778`, returning `None`
    /// if `state_id` is out of range for `src`.
    #[inline]
    pub fn try_map_block_state(&self, src: ProtocolVersion, dst: ProtocolVersion, state_id: i32) -> Option<i32> {
        if state_id < 0 {
            return None;
        }
        if src == dst {
            let max = self.block_state_count(src);
            if max > 0 && (state_id as usize) >= max {
                return None;
            }
            return Some(state_id);
        }
        let mut cur = state_id as usize;
        let mut v = src.idx();
        let target = dst.idx();
        while v < target {
            let tbl = self.block_up.get(v)?;
            cur = *tbl.get(cur)? as usize;
            v += 1;
        }
        while v > target {
            let tbl = self.block_down.get(v - 1)?;
            cur = *tbl.get(cur)? as usize;
            v -= 1;
        }
        Some(cur as i32)
    }

    /// Map a block state ID across any `(src, dst)` pair in `763..=778`.
    #[inline]
    pub fn map_block_state(&self, src: ProtocolVersion, dst: ProtocolVersion, state_id: i32) -> i32 {
        if src == dst || state_id < 0 {
            return state_id;
        }
        let mut cur = state_id as usize;
        let mut v = src.idx();
        let target = dst.idx();
        while v < target {
            let tbl = &self.block_up[v];
            cur = tbl.get(cur).copied().unwrap_or(0) as usize;
            v += 1;
        }
        while v > target {
            let tbl = &self.block_down[v - 1];
            cur = tbl.get(cur).copied().unwrap_or(0) as usize;
            v -= 1;
        }
        cur as i32
    }

    /// Map a static registry ID across any `(src, dst)` pair in `763..=777`.
    /// Returns `None` if the entry does not exist and has no fallback in `dst`.
    #[inline]
    pub fn map_registry(
        &self,
        kind: RegistryKind,
        src: ProtocolVersion,
        dst: ProtocolVersion,
        raw_id: i32,
    ) -> Option<i32> {
        if raw_id < 0 {
            return None;
        }
        if src == dst {
            return Some(raw_id);
        }
        let mut cur = raw_id as usize;
        let mut v = src.idx();
        let target = dst.idx();
        let ridx = kind as usize;
        while v < target {
            let next = *self.reg_up[ridx][v].get(cur)?;
            if next < 0 {
                return None;
            }
            cur = next as usize;
            v += 1;
        }
        while v > target {
            let next = *self.reg_down[ridx][v - 1].get(cur)?;
            if next < 0 {
                return None;
            }
            cur = next as usize;
            v -= 1;
        }
        Some(cur as i32)
    }

    /// Total number of entries in static registry `kind` for protocol `ver`.
    #[inline]
    pub fn registry_len(&self, kind: RegistryKind, ver: ProtocolVersion) -> usize {
        let ridx = kind as usize;
        let v = ver.idx();
        if let Some(table) = self.reg_up.get(ridx).and_then(|hops| hops.get(v)) {
            table.len()
        } else if v > 0 {
            self.reg_down
                .get(ridx)
                .and_then(|hops| hops.get(v - 1))
                .map_or(0, Vec::len)
        } else {
            0
        }
    }

    #[inline]
    pub fn registry_name(&self, kind: RegistryKind, ver: ProtocolVersion, id: i32) -> Option<&str> {
        if id < 0 {
            return None;
        }
        if let Some(s) = self
            .named_id_to_name
            .get(&kind)
            .and_then(|v| v.get(ver.idx()))
            .and_then(|arr| arr.get(id as usize))
        {
            return (!s.is_empty()).then_some(s.as_str());
        }
        let id_native = if ver >= ProtocolVersion::V26_4 {
            Some(id)
        } else {
            self.map_registry(kind, ver, ProtocolVersion::V26_4, id)
        }?;
        if mc_data::is_initialized() || mc_data::init_from_env().is_ok() {
            if let Some(name) = mc_data::registry::entry_name(kind.name(), id_native) {
                return Some(name);
            }
        }
        if kind == RegistryKind::Menu {
            return v26_3_menu_name(id_native);
        }
        None
    }

    #[inline]
    pub fn registry_id_by_name(
        &self,
        kind: RegistryKind,
        ver: ProtocolVersion,
        name: &str,
    ) -> Option<i32> {
        if let Some(map) = self
            .named_name_to_id
            .get(&kind)
            .and_then(|v| v.get(ver.idx()))
        {
            if let Some(&id) = map.get(name) {
                return Some(id);
            }
            if !name.contains(':') {
                let prefixed = format!("minecraft:{name}");
                return map.get(&prefixed).copied();
            }
            return None;
        }
        let mut id_26_3 = None;
        if mc_data::is_initialized() || mc_data::init_from_env().is_ok() {
            id_26_3 = mc_data::registry::protocol_id(kind.name(), name).or_else(|| {
                (!name.contains(':')).then(|| {
                    let prefixed = format!("minecraft:{name}");
                    mc_data::registry::protocol_id(kind.name(), &prefixed)
                })?
            });
        }
        if id_26_3.is_none() && kind == RegistryKind::Menu {
            id_26_3 = v26_3_menu_id_by_name(name);
        }
        let id_native = id_26_3?;
        if ver >= ProtocolVersion::V26_4 {
            Some(id_native)
        } else {
            self.map_registry(kind, ProtocolVersion::V26_4, ver, id_native)
        }
    }

    #[inline]
    pub fn synced_registries(&self, ver: ProtocolVersion) -> &[SyncedRegistrySpec] {
        &self.synced_by_ver[ver.idx()]
    }

    pub fn synced_registry(&self, ver: ProtocolVersion, name: &str) -> Option<&SyncedRegistrySpec> {
        let key = if name.contains(':') {
            name.to_owned()
        } else {
            format!("minecraft:{name}")
        };
        let &idx = self.synced_index[ver.idx()].get(&key)?;
        self.synced_by_ver[ver.idx()].get(idx)
    }

    pub fn synced_entry_json(&self, pool_idx: u32) -> Option<&str> {
        self.json_pool.get(pool_idx as usize).map(String::as_str)
    }

    /// Convert a vanilla synced registry entry into exact network NBT for `ver`,
    /// preserving vanilla DFU `NbtOps` codec numeric tag types (`Int` for JSON integers,
    /// `Float` for JSON floats, `Double`/`Long` for known schema fields) rather than
    /// smallest-width `JsonOps -> NbtOps` narrowing.
    pub fn synced_entry_nbt(&self, ver: ProtocolVersion, reg_name: &str, entry_key: &str) -> Option<Tag> {
        let spec = self.synced_registry(ver, reg_name)?;
        let key = if entry_key.contains(':') {
            entry_key.to_owned()
        } else {
            format!("minecraft:{entry_key}")
        };
        let &pool_idx = spec.key_to_pool.get(&key)?;
        let json_str = self.synced_entry_json(pool_idx)?;
        let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
        Some(registry_json_to_nbt(reg_name, &val))
    }

    /// Extract vanilla `height` (in blocks, e.g. 384 or 256) for a `dimension_type` key.
    pub fn dimension_height(&self, ver: ProtocolVersion, dim_key: &str) -> Option<usize> {
        let spec = self.synced_registry(ver, "minecraft:dimension_type")?;
        let key = if dim_key.contains(':') {
            dim_key.to_owned()
        } else {
            format!("minecraft:{dim_key}")
        };
        let &pool_idx = spec.key_to_pool.get(&key)?;
        let json_str = self.synced_entry_json(pool_idx)?;
        let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
        val.get("height").and_then(|v| v.as_u64()).map(|h| h as usize)
    }

    /// Extract vanilla `min_y` (in blocks, e.g. -64 for overworld or 0 for nether/end) for a `dimension_type` key.
    pub fn dimension_min_y(&self, ver: ProtocolVersion, dim_key: &str) -> Option<i32> {
        let spec = self.synced_registry(ver, "minecraft:dimension_type")?;
        let key = if dim_key.contains(':') {
            dim_key.to_owned()
        } else {
            format!("minecraft:{dim_key}")
        };
        let &pool_idx = spec.key_to_pool.get(&key)?;
        let json_str = self.synced_entry_json(pool_idx)?;
        let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
        val.get("min_y").and_then(|v| v.as_i64()).map(|y| y as i32)
    }

    /// Quick helper for PlayClientbound enum → raw ID in `ver`.
    #[inline]
    pub fn play_s2c(&self, ver: ProtocolVersion, pkt: PlayClientbound) -> Option<i32> {
        self.canonical_to_raw(Phase::Play, Direction::Clientbound, ver, pkt as u16)
    }

    #[inline]
    pub fn play_c2s(&self, ver: ProtocolVersion, pkt: PlayServerbound) -> Option<i32> {
        self.canonical_to_raw(Phase::Play, Direction::Serverbound, ver, pkt as u16)
    }

    #[inline]
    pub fn config_s2c(&self, ver: ProtocolVersion, pkt: ConfigClientbound) -> Option<i32> {
        self.canonical_to_raw(Phase::Configuration, Direction::Clientbound, ver, pkt as u16)
    }

    #[inline]
    pub fn config_c2s(&self, ver: ProtocolVersion, pkt: ConfigServerbound) -> Option<i32> {
        self.canonical_to_raw(Phase::Configuration, Direction::Serverbound, ver, pkt as u16)
    }

    #[inline]
    pub fn login_s2c(&self, ver: ProtocolVersion, pkt: LoginClientbound) -> Option<i32> {
        self.canonical_to_raw(Phase::Login, Direction::Clientbound, ver, pkt as u16)
    }

    #[inline]
    pub fn login_c2s(&self, ver: ProtocolVersion, pkt: LoginServerbound) -> Option<i32> {
        self.canonical_to_raw(Phase::Login, Direction::Serverbound, ver, pkt as u16)
    }
}

/// Semantic downgrade fallback for a resource name missing in a destination version.
///
/// Mirrors the fallback rules in `tools/via-gen/gen_mappings.py` so an existing
/// `mappings.bin.zlib` archive gets the same fixes at load time without re-downloading
/// the 16 Mojang server reports.
fn semantic_fallback_name(name: &str, dst_has: &dyn Fn(&str) -> bool) -> Option<String> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    let try_c = |cand: &str| -> Option<String> {
        let full = if cand.starts_with("minecraft:") {
            cand.to_string()
        } else {
            format!("minecraft:{cand}")
        };
        dst_has(&full).then_some(full)
    };

    // 26.3 poplar wood set -> oak (before generic shape fallbacks so
    // `poplar_shelf` becomes `oak_shelf` where shelves exist).
    if short.contains("poplar_") {
        let cand = short.replace("poplar_", "oak_");
        if let Some(hit) = try_c(&cand) {
            return Some(hit);
        }
        if short.ends_with("_leaves") {
            if let Some(hit) = try_c("oak_leaves") {
                return Some(hit);
            }
        }
    }

    // 26.3 colored wool/concrete stairs & slabs -> their colored wool/concrete block.
    for (suffix, base) in [
        ("_wool_stairs", "_wool"),
        ("_wool_slab", "_wool"),
        ("_concrete_stairs", "_concrete"),
        ("_concrete_slab", "_concrete"),
    ] {
        if let Some(color) = short.strip_suffix(suffix) {
            if let Some(hit) = try_c(&format!("{color}{base}")) {
                return Some(hit);
            }
        }
    }
    // 26.3 colored cushions (items) -> matching colored wool.
    if let Some(color) = short.strip_suffix("_cushion") {
        if let Some(hit) = try_c(&format!("{color}_wool")) {
            return Some(hit);
        }
    }

    // 26.3 explorer maps -> filled_map.
    if short.ends_with("_map")
        && !matches!(short, "map" | "empty_map" | "filled_map")
        && let Some(hit) = try_c("filled_map")
    {
        return Some(hit);
    }

    // 26.2 cinnabar -> red sandstone family.
    const CINNABAR_RULES: &[(&str, &str)] = &[
        ("chiseled_cinnabar", "chiseled_red_sandstone"),
        ("cinnabar_brick_slab", "red_sandstone_slab"),
        ("cinnabar_brick_stairs", "red_sandstone_stairs"),
        ("cinnabar_brick_wall", "red_sandstone_wall"),
        ("cinnabar_bricks", "red_sandstone"),
        ("polished_cinnabar_slab", "smooth_red_sandstone_slab"),
        ("polished_cinnabar_stairs", "smooth_red_sandstone_stairs"),
        ("polished_cinnabar_wall", "red_sandstone_wall"),
        ("polished_cinnabar", "smooth_red_sandstone"),
        ("cinnabar_slab", "red_sandstone_slab"),
        ("cinnabar_stairs", "red_sandstone_stairs"),
        ("cinnabar_wall", "red_sandstone_wall"),
        ("cinnabar", "red_sandstone"),
    ];
    for &(from, to) in CINNABAR_RULES {
        if short == from && let Some(hit) = try_c(to) {
            return Some(hit);
        }
    }

    // 26.2 sulfur -> sandstone family (plus the item-only cube drops).
    const SULFUR_RULES: &[(&str, &str)] = &[
        ("potent_sulfur", "sandstone"),
        ("chiseled_sulfur", "chiseled_sandstone"),
        ("polished_sulfur_slab", "smooth_sandstone_slab"),
        ("polished_sulfur_stairs", "smooth_sandstone_stairs"),
        ("polished_sulfur_wall", "sandstone_wall"),
        ("polished_sulfur", "smooth_sandstone"),
        ("sulfur_brick_slab", "sandstone_slab"),
        ("sulfur_brick_stairs", "sandstone_stairs"),
        ("sulfur_brick_wall", "sandstone_wall"),
        ("sulfur_bricks", "sandstone"),
        ("sulfur_spike", "pointed_dripstone"),
        ("sulfur_slab", "sandstone_slab"),
        ("sulfur_stairs", "sandstone_stairs"),
        ("sulfur_wall", "sandstone_wall"),
        ("sulfur", "sandstone"),
        ("sulfur_cube_bucket", "bucket"),
        ("sulfur_cube_spawn_egg", "pig_spawn_egg"),
    ];
    for &(from, to) in SULFUR_RULES {
        if short == from && let Some(hit) = try_c(to) {
            return Some(hit);
        }
    }

    // 26.1/26.3 misc flora, beds and item-only drops.
    const MISC_RULES: &[(&str, &str)] = &[
        ("golden_dandelion", "dandelion"),
        ("potted_golden_dandelion", "potted_dandelion"),
        ("red_shrub", "crimson_roots"),
        ("shelf_mushroom", "brown_mushroom"),
        ("straw_bed", "yellow_bed"),
        ("brittle_ice", "frosted_ice"),
        ("ice_crystal", "amethyst_cluster"),
        ("icicle", "pointed_dripstone"),
        ("chiseled_soulshale", "soul_soil"),
        ("snow_brick_slab", "quartz_slab"),
        ("snow_brick_stairs", "quartz_stairs"),
        ("snow_brick_wall", "diorite_wall"),
        ("snow_bricks", "snow_block"),
        ("packed_ice_brick_slab", "prismarine_brick_slab"),
        ("packed_ice_brick_stairs", "prismarine_brick_stairs"),
        ("packed_ice_brick_wall", "prismarine_wall"),
        ("packed_ice_bricks", "packed_ice"),
        ("chiseled_packed_ice", "packed_ice"),
        ("calcite_pillar", "quartz_pillar"),
        ("polished_calcite_brick_slab", "polished_diorite_slab"),
        ("polished_calcite_brick_stairs", "polished_diorite_stairs"),
        ("polished_calcite_brick_wall", "diorite_wall"),
        ("polished_calcite_bricks", "calcite"),
        ("polished_calcite_slab", "polished_diorite_slab"),
        ("polished_calcite_stairs", "polished_diorite_stairs"),
        ("polished_calcite_wall", "diorite_wall"),
        ("polished_calcite", "calcite"),
        ("calcite_slab", "diorite_slab"),
        ("calcite_stairs", "diorite_stairs"),
        ("calcite_wall", "diorite_wall"),
        ("ice_ball", "snowball"),
        ("frostbite_spawn_egg", "stray_spawn_egg"),
    ];
    for &(from, to) in MISC_RULES {
        if short == from && let Some(hit) = try_c(to) {
            return Some(hit);
        }
    }
    // Copper gear, nugget & netherite horse armor (1.21.9+ / 1.21.11+): fall back to
    // iron/diamond gear so worn mob armor, held tools, and dropped nuggets never render as stone.
    const COPPER_GEAR_RULES: &[(&str, &str)] = &[
        ("copper_helmet", "iron_helmet"),
        ("copper_chestplate", "iron_chestplate"),
        ("copper_leggings", "iron_leggings"),
        ("copper_boots", "iron_boots"),
        ("copper_sword", "iron_sword"),
        ("copper_pickaxe", "iron_pickaxe"),
        ("copper_axe", "iron_axe"),
        ("copper_shovel", "iron_shovel"),
        ("copper_hoe", "iron_hoe"),
        ("copper_horse_armor", "iron_horse_armor"),
        ("netherite_horse_armor", "diamond_horse_armor"),
        ("copper_nugget", "iron_nugget"),
    ];
    for &(from, to) in COPPER_GEAR_RULES {
        if short == from && let Some(hit) = try_c(to) {
            return Some(hit);
        }
    }
    // Suffixed equipment/items mirrored from `tools/via-gen/gen_mappings.py`
    // (spears, harnesses, nautilus armor).
    for (suffix, fallback) in [
        ("_spear", "trident"),
        ("_harness", "saddle"),
        ("_nautilus_armor", "iron_horse_armor"),
    ] {
        if short.ends_with(suffix) && let Some(hit) = try_c(fallback) {
            return Some(hit);
        }
    }
    // Items whose block fallback does not exist as an item (e.g. frosted_ice).
    if short == "brittle_ice" && let Some(hit) = try_c("packed_ice") {
        return Some(hit);
    }
    if short.starts_with("music_disc_") && short != "music_disc_13" {
        if let Some(hit) = try_c("music_disc_13") {
            return Some(hit);
        }
    }
    if short.ends_with("_spawn_egg") && let Some(hit) = try_c("pig_spawn_egg") {
        return Some(hit);
    }
    None
}

/// Entity-type downgrade fallbacks mirrored from `tools/via-gen/gen_mappings.py`.
/// Boats keep their chest/passenger shape where the destination has a generic boat type;
/// version-specific mobs/projectiles use semantic stand-ins, with a final pig fallback
/// so a spawn packet never makes the entity vanish outright.
const ENTITY_DOWNGRADE_FALLBACKS: &[(&str, &str)] = &[
    ("minecraft:breeze", "minecraft:blaze"),
    ("minecraft:breeze_wind_charge", "minecraft:snowball"),
    ("minecraft:wind_charge", "minecraft:snowball"),
    ("minecraft:bogged", "minecraft:stray"),
    ("minecraft:armadillo", "minecraft:pig"),
    ("minecraft:ominous_item_spawner", "minecraft:armor_stand"),
    ("minecraft:creaking", "minecraft:iron_golem"),
    ("minecraft:creaking_transient", "minecraft:iron_golem"),
    ("minecraft:happy_ghast", "minecraft:ghast"),
    ("minecraft:copper_golem", "minecraft:iron_golem"),
    ("minecraft:mannequin", "minecraft:armor_stand"),
    ("minecraft:nautilus", "minecraft:squid"),
    ("minecraft:zombie_nautilus", "minecraft:squid"),
    ("minecraft:camel_husk", "minecraft:camel"),
    ("minecraft:parched", "minecraft:skeleton"),
    ("minecraft:sulfur_cube", "minecraft:slime"),
    ("minecraft:cushion", "minecraft:armor_stand"),
    ("minecraft:frostbite", "minecraft:stray"),
    ("minecraft:ice_ball", "minecraft:snowball"),
    ("minecraft:splash_potion", "minecraft:potion"),
    ("minecraft:lingering_potion", "minecraft:potion"),
];

fn entity_fallback_name(name: &str, dst_has: &dyn Fn(&str) -> bool) -> Option<String> {
    let try_c = |cand: &str| -> Option<String> { dst_has(cand).then(|| cand.to_string()) };
    if name.ends_with("_chest_boat") || name.ends_with("_chest_raft") {
        if let Some(hit) = try_c("minecraft:chest_boat") {
            return Some(hit);
        }
        if let Some(hit) = try_c("minecraft:oak_chest_boat") {
            return Some(hit);
        }
    }
    if name.ends_with("_boat") || name.ends_with("_raft") {
        if let Some(hit) = try_c("minecraft:boat") {
            return Some(hit);
        }
        if let Some(hit) = try_c("minecraft:oak_boat") {
            return Some(hit);
        }
    }
    for &(from, to) in ENTITY_DOWNGRADE_FALLBACKS {
        if name == from && let Some(hit) = try_c(to) {
            return Some(hit);
        }
    }
    try_c("minecraft:pig")
}

/// Patch `reg_down` transitions for entity-type IDs whose name is absent in the
/// destination version, matching the generator's entity downgrade table at load time
/// for archives generated before that table existed.
fn repair_entity_fallbacks(
    reg_down: &mut [Vec<Vec<i16>>],
    named_id_to_name: &[Vec<String>],
    named_name_to_id: &[FxHashMap<String, i32>],
) {
    let ridx = RegistryKind::EntityType as usize;
    if reg_down.len() <= ridx || named_name_to_id.len() != named_id_to_name.len() {
        return;
    }
    for hop in 0..named_name_to_id.len().saturating_sub(1) {
        let src_names = &named_id_to_name[hop + 1];
        let dst_map = &named_name_to_id[hop];
        if dst_map.is_empty() {
            continue;
        }
        let dst_has = |name: &str| dst_map.contains_key(name);
        for (src_id, name) in src_names.iter().enumerate() {
            if name.is_empty() || dst_map.contains_key(name.as_str()) {
                continue;
            }
            let Some(target) = entity_fallback_name(name, &dst_has) else {
                continue;
            };
            let Some(&dst_id) = dst_map.get(target.as_str()) else {
                continue;
            };
            if let Some(slot) = reg_down[ridx]
                .get_mut(hop)
                .and_then(|table| table.get_mut(src_id))
            {
                *slot = dst_id as i16;
            }
        }
    }
}

/// Patch `reg_down` transitions for Item/Block registry IDs whose name is absent in the
/// destination version, using [`semantic_fallback_name`].
fn repair_registry_fallbacks(
    kind: RegistryKind,
    reg_down: &mut [Vec<Vec<i16>>],
    named_id_to_name: &[Vec<String>],
    named_name_to_id: &[FxHashMap<String, i32>],
) {
    let ridx = kind as usize;
    if reg_down.len() <= ridx || named_name_to_id.len() != named_id_to_name.len() {
        return;
    }
    for hop in 0..named_name_to_id.len().saturating_sub(1) {
        let src_names = &named_id_to_name[hop + 1];
        let dst_map = &named_name_to_id[hop];
        if dst_map.is_empty() {
            continue;
        }
        let dst_has = |name: &str| dst_map.contains_key(name);
        for (src_id, name) in src_names.iter().enumerate() {
            if name.is_empty() || dst_map.contains_key(name.as_str()) {
                continue;
            }
            let Some(target) = semantic_fallback_name(name, &dst_has) else {
                continue;
            };
            let Some(&dst_id) = dst_map.get(target.as_str()) else {
                continue;
            };
            if let Some(slot) = reg_down[ridx]
                .get_mut(hop)
                .and_then(|table| table.get_mut(src_id))
            {
                *slot = dst_id as i16;
            }
        }
    }
}

fn map_state_down(block_down: &[Vec<u16>], from_ver: usize, to_ver: usize, mut state: usize) -> u16 {
    let mut v = from_ver;
    while v > to_ver {
        state = block_down
            .get(v - 1)
            .and_then(|table| table.get(state))
            .copied()
            .unwrap_or(0) as usize;
        v -= 1;
    }
    state as u16
}

/// Patch the adjacent block-state `down` hop where a 26.x block disappears from older
/// versions, redirecting its states (property-matched where the replacement block has the
/// same properties) to the semantic fallback block in that older version.
///
/// Uses `mc-data`'s 26.4 block-state table plus the archive's embedded named
/// `minecraft:block` registry to know each version's block names.
fn repair_block_state_fallbacks(
    block_down: &mut [Vec<u16>],
    named_blocks: &[FxHashMap<String, i32>],
) {
    let n_vers = named_blocks.len();
    if n_vers < 2 || block_down.len() != n_vers - 1 {
        return;
    }
    let v26 = n_vers - 1;
    let mut patches: Vec<(usize, usize, u16)> = Vec::new();
    let block_count = mc_data::block::Block::count();
    for b in 0..block_count {
        let block = mc_data::block::Block(b as u16);
        let name = block.name();
        // Oldest version that already has this block; the hop below it is where
        // the fallback mapping belongs.
        let mut m = v26;
        while m > 0 && named_blocks[m - 1].contains_key(name) {
            m -= 1;
        }
        if m == 0 {
            continue;
        }
        let dst_names = &named_blocks[m - 1];
        let dst_has = |n: &str| dst_names.contains_key(n);
        let Some(target_name) = semantic_fallback_name(name, &dst_has) else {
            continue;
        };
        let Some(target_block) = mc_data::block::Block::from_name(&target_name) else {
            continue;
        };
        for state_id in block.states() {
            let Some(src_state) = mc_data::block::BlockState::from_id(state_id) else {
                continue;
            };
            let props: Vec<(&str, &str)> = src_state
                .properties()
                .as_slice()
                .iter()
                .map(|&(k, v)| (k, v))
                .collect();
            let target_26 = mc_data::block::state_from_name_and_props(&target_name, &props)
                .unwrap_or_else(|| target_block.default_state());
            let src_at_m = map_state_down(block_down, v26, m, state_id as usize) as usize;
            let dst_at_lower =
                map_state_down(block_down, v26, m - 1, target_26.0 as usize);
            patches.push((m - 1, src_at_m, dst_at_lower));
        }
    }
    for (hop, src, dst) in patches {
        if let Some(slot) = block_down.get_mut(hop).and_then(|table| table.get_mut(src)) {
            *slot = dst;
        }
    }
}

/// Fallback `minecraft:menu` names in MC 26.3 protocol ID order for `mappings.bin.zlib` files
/// generated before `minecraft:menu` was added to `NAMED_REGISTRIES` when `mc_data` is uninitialized.
const V26_3_MENU_NAMES: [&str; 25] = [
    "minecraft:generic_9x1",
    "minecraft:generic_9x2",
    "minecraft:generic_9x3",
    "minecraft:generic_9x4",
    "minecraft:generic_9x5",
    "minecraft:generic_9x6",
    "minecraft:generic_3x3",
    "minecraft:crafter_3x3",
    "minecraft:anvil",
    "minecraft:beacon",
    "minecraft:blast_furnace",
    "minecraft:brewing_stand",
    "minecraft:crafting",
    "minecraft:enchantment",
    "minecraft:furnace",
    "minecraft:grindstone",
    "minecraft:hopper",
    "minecraft:lectern",
    "minecraft:loom",
    "minecraft:merchant",
    "minecraft:shulker_box",
    "minecraft:smithing",
    "minecraft:smoker",
    "minecraft:cartography_table",
    "minecraft:stonecutter",
];

fn v26_3_menu_name(id: i32) -> Option<&'static str> {
    usize::try_from(id).ok().and_then(|i| V26_3_MENU_NAMES.get(i).copied())
}

fn v26_3_menu_id_by_name(name: &str) -> Option<i32> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    V26_3_MENU_NAMES
        .iter()
        .position(|&entry| entry.strip_prefix("minecraft:") == Some(bare))
        .map(|i| i as i32)
}

fn take_bytes<'a>(cur: &mut &'a [u8], n: usize) -> &'a [u8] {
    let (h, t) = cur.split_at(n);
    *cur = t;
    h
}
fn read_u16(cur: &mut &[u8]) -> u16 {
    u16::from_le_bytes(take_bytes(cur, 2).try_into().unwrap())
}
fn read_i16(cur: &mut &[u8]) -> i16 {
    i16::from_le_bytes(take_bytes(cur, 2).try_into().unwrap())
}
fn read_u32(cur: &mut &[u8]) -> u32 {
    u32::from_le_bytes(take_bytes(cur, 4).try_into().unwrap())
}
fn read_str(cur: &mut &[u8]) -> String {
    let n = read_u32(cur) as usize;
    String::from_utf8(take_bytes(cur, n).to_vec()).expect("utf8")
}

/// Convert a synced registry entry's Mojang JSON payload into network NBT with
/// vanilla DFU `NbtOps` codec tag types (`TAG_Int` for integers, `TAG_Float` for
/// floats, and `TAG_Double`/`TAG_Long` for fields whose codecs emit doubles/longs).
///
/// Using `mc_nbt::json_to_nbt` (`JsonOps.convertTo(NbtOps)`) narrows small integers
/// like `height: 384` / `min_y: -64` into `Short`/`Byte` and turns floats like
/// `4.0` / `0.15` into `Byte(4)` / `Double(0.15)`, which strict NBT registry decoders
/// reject (`DimensionKindElement::height`, `LevelBasedValue`, `FloatProvider`).
pub(crate) fn registry_json_to_nbt(reg_name: &str, v: &serde_json::Value) -> Tag {
    let canon_reg = reg_name.strip_prefix("minecraft:").unwrap_or(reg_name);
    json_to_registry_nbt_inner(canon_reg, None, None, v)
}

fn json_to_registry_nbt_inner(
    canon_reg: &str,
    key: Option<&str>,
    parent_key: Option<&str>,
    v: &serde_json::Value,
) -> Tag {
    match v {
        serde_json::Value::Object(map) => {
            let mut c = Compound::new();
            for (k, val) in map {
                c.insert(k.clone(), json_to_registry_nbt_inner(canon_reg, Some(k), key, val));
            }
            Tag::Compound(c)
        }
        serde_json::Value::Array(items) => Tag::List(List(
            items
                .iter()
                .map(|el| json_to_registry_nbt_inner(canon_reg, key, parent_key, el))
                .collect(),
        )),
        serde_json::Value::Null => Tag::End,
        serde_json::Value::Bool(b) => Tag::Byte(i8::from(*b)),
        serde_json::Value::String(s) => Tag::String(s.clone()),
        serde_json::Value::Number(n) => {
            let lit = n.to_string();
            let is_float_lit = lit.contains('.') || lit.contains('e') || lit.contains('E');
            if !is_float_lit {
                if let Ok(iv) = lit.parse::<i64>() {
                    let is_long = matches!(key, Some("seed" | "fixed_time"));
                    if !is_long && let Ok(i) = i32::try_from(iv) {
                        return Tag::Int(i);
                    }
                    return Tag::Long(iv);
                }
            }
            let d = lit.parse::<f64>().unwrap_or(0.0);
            let is_double = match (canon_reg, key) {
                ("dimension_type", Some("coordinate_scale" | "offset")) => true,
                ("worldgen/biome", Some("offset" | "tick_chance")) => true,
                ("enchantment", Some("coordinate_scale" | "direction" | "offset")) => true,
                ("enchantment", Some("min" | "max")) => matches!(
                    parent_key,
                    Some(
                        "horizontal_speed"
                            | "fall_distance"
                            | "speed"
                            | "vertical_speed"
                            | "distance"
                            | "x"
                            | "y"
                            | "z"
                    )
                ),
                ("dispense_behavior", Some("scale" | "offset")) => true,
                ("sulfur_cube_archetype", Some("amount")) => true,
                ("worldgen/block_state_provider", Some("base_amplitude")) => true,
                _ => false,
            };
            if is_double {
                Tag::Double(d)
            } else {
                Tag::Float(d as f32)
            }
        }
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    #[test]
    fn runtime_entity_repair_maps_new_entities_to_semantic_fallbacks() {
        let n_vers = ProtocolVersion::COUNT;
        let mut names: Vec<Vec<String>> = vec![Vec::new(); n_vers];
        let mut ids: Vec<FxHashMap<String, i32>> = vec![FxHashMap::default(); n_vers];
        let v263 = ProtocolVersion::V26_3.idx();
        let v264 = ProtocolVersion::V26_4.idx();
        names[v263] = vec![
            "minecraft:pig".to_string(),
            "minecraft:stray".to_string(),
            "minecraft:armor_stand".to_string(),
            "minecraft:snowball".to_string(),
        ];
        ids[v263] = names[v263]
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i as i32))
            .collect();
        names[v264] = vec![
            "minecraft:pig".to_string(),
            "minecraft:stray".to_string(),
            "minecraft:armor_stand".to_string(),
            "minecraft:snowball".to_string(),
            "minecraft:frostbite".to_string(),
            "minecraft:mannequin".to_string(),
            "minecraft:ice_ball".to_string(),
        ];
        ids[v264] = names[v264]
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i as i32))
            .collect();

        let mut reg_down = vec![vec![vec![-1i16; 8]; n_vers - 1]; RegistryKind::COUNT];
        repair_entity_fallbacks(&mut reg_down, &names, &ids);
        let table = &reg_down[RegistryKind::EntityType as usize][v263];
        assert_eq!(table[4], 1, "frostbite -> stray");
        assert_eq!(table[5], 2, "mannequin -> armor_stand");
        assert_eq!(table[6], 3, "ice_ball -> snowball");
    }

    #[test]
    fn runtime_item_repair_maps_copper_and_equipment_fallbacks() {
        let n_vers = ProtocolVersion::COUNT;
        let mut names: Vec<Vec<String>> = vec![Vec::new(); n_vers];
        let mut ids: Vec<FxHashMap<String, i32>> = vec![FxHashMap::default(); n_vers];

        let base_items: &[&str] = &[
            "minecraft:air",
            "minecraft:stone",
            "minecraft:iron_helmet",
            "minecraft:iron_chestplate",
            "minecraft:iron_leggings",
            "minecraft:iron_boots",
            "minecraft:iron_sword",
            "minecraft:iron_pickaxe",
            "minecraft:iron_axe",
            "minecraft:iron_shovel",
            "minecraft:iron_hoe",
            "minecraft:iron_horse_armor",
            "minecraft:iron_nugget",
            "minecraft:trident",
            "minecraft:saddle",
        ];
        let harness_items: &[&str] = &["minecraft:blue_harness"];
        let copper_items: &[&str] = &[
            "minecraft:copper_helmet",
            "minecraft:copper_chestplate",
            "minecraft:copper_leggings",
            "minecraft:copper_boots",
            "minecraft:copper_sword",
            "minecraft:copper_pickaxe",
            "minecraft:copper_axe",
            "minecraft:copper_shovel",
            "minecraft:copper_hoe",
            "minecraft:copper_nugget",
        ];
        let v1_21_11_items: &[&str] = &[
            "minecraft:copper_horse_armor",
            "minecraft:copper_spear",
            "minecraft:iron_spear",
            "minecraft:golden_spear",
            "minecraft:iron_nautilus_armor",
        ];

        for v in 0..n_vers {
            let mut list: Vec<String> = base_items.iter().map(|s| (*s).to_string()).collect();
            if v >= ProtocolVersion::V1_21_6.idx() {
                list.extend(harness_items.iter().map(|s| (*s).to_string()));
            }
            if v >= ProtocolVersion::V1_21_9.idx() {
                list.extend(copper_items.iter().map(|s| (*s).to_string()));
            }
            if v >= ProtocolVersion::V1_21_11.idx() {
                list.extend(v1_21_11_items.iter().map(|s| (*s).to_string()));
            }
            ids[v] = list
                .iter()
                .enumerate()
                .map(|(i, n)| (n.clone(), i as i32))
                .collect();
            names[v] = list;
        }

        let max_len = names[ProtocolVersion::V26_4.idx()].len();
        // Start with identity for items present in both adjacent versions and stone (1) for missing ones.
        let mut reg_down = vec![vec![vec![1i16; max_len]; n_vers - 1]; RegistryKind::COUNT];
        let ridx = RegistryKind::Item as usize;
        for hop in 0..(n_vers - 1) {
            for (src_id, name) in names[hop + 1].iter().enumerate() {
                if let Some(&dst_id) = ids[hop].get(name) {
                    reg_down[ridx][hop][src_id] = dst_id as i16;
                }
            }
        }

        repair_registry_fallbacks(RegistryKind::Item, &mut reg_down, &names, &ids);

        let walk = |src: ProtocolVersion, dst: ProtocolVersion, item: &str| -> String {
            let mut cur = ids[src.idx()][item] as usize;
            let mut v = src.idx();
            while v > dst.idx() {
                cur = reg_down[ridx][v - 1][cur] as usize;
                v -= 1;
            }
            names[dst.idx()][cur].clone()
        };

        // 778 -> 771 (1.21.6): copper gear/nugget, spears, horse/nautilus armor map to non-stone gear;
        // blue_harness stays native because 1.21.6 has harnesses.
        for (src, expected) in [
            ("minecraft:copper_helmet", "minecraft:iron_helmet"),
            ("minecraft:copper_chestplate", "minecraft:iron_chestplate"),
            ("minecraft:copper_leggings", "minecraft:iron_leggings"),
            ("minecraft:copper_boots", "minecraft:iron_boots"),
            ("minecraft:copper_sword", "minecraft:iron_sword"),
            ("minecraft:copper_pickaxe", "minecraft:iron_pickaxe"),
            ("minecraft:copper_axe", "minecraft:iron_axe"),
            ("minecraft:copper_shovel", "minecraft:iron_shovel"),
            ("minecraft:copper_hoe", "minecraft:iron_hoe"),
            ("minecraft:copper_horse_armor", "minecraft:iron_horse_armor"),
            ("minecraft:copper_nugget", "minecraft:iron_nugget"),
            ("minecraft:copper_spear", "minecraft:trident"),
            ("minecraft:iron_spear", "minecraft:trident"),
            ("minecraft:golden_spear", "minecraft:trident"),
            ("minecraft:iron_nautilus_armor", "minecraft:iron_horse_armor"),
            ("minecraft:blue_harness", "minecraft:blue_harness"),
        ] {
            let got = walk(ProtocolVersion::V26_4, ProtocolVersion::V1_21_6, src);
            assert_eq!(got, expected, "778 -> 771 for {src}");
            assert_ne!(got, "minecraft:stone", "778 -> 771 must not map {src} to stone");
        }

        // 778 -> 770 (1.21.5): blue_harness falls back to saddle.
        assert_eq!(
            walk(ProtocolVersion::V26_4, ProtocolVersion::V1_21_5, "minecraft:blue_harness"),
            "minecraft:saddle"
        );

        // 778 -> 774 (1.21.11): native items stay untouched.
        for native in copper_items.iter().chain(v1_21_11_items).chain(harness_items) {
            assert_eq!(
                walk(ProtocolVersion::V26_4, ProtocolVersion::V1_21_11, native),
                *native,
                "778 -> 774 must keep native {native}"
            );
        }
    }

    #[test]
    fn archive_item_downgrade_maps_copper_and_spears_to_non_stone_gear() {
        let Ok(maps) = ViaMappings::try_multi_version() else {
            eprintln!("skipping archive test: optional runtime via/mappings.bin.zlib not present");
            return;
        };
        let check = |src_ver: ProtocolVersion, dst_ver: ProtocolVersion, item: &str, expected: &str| {
            let src_id = maps
                .registry_id_by_name(RegistryKind::Item, src_ver, item)
                .unwrap_or_else(|| panic!("missing {item} in {src_ver:?}"));
            let mapped = maps
                .map_registry(RegistryKind::Item, src_ver, dst_ver, src_id)
                .unwrap_or_else(|| panic!("no mapping for {item} {src_ver:?} -> {dst_ver:?}"));
            let got = maps
                .registry_name(RegistryKind::Item, dst_ver, mapped)
                .unwrap_or("<unknown>");
            assert_eq!(got, expected, "{src_ver:?} -> {dst_ver:?} for {item}");
            assert_ne!(got, "minecraft:stone");
        };

        for (item, expected) in [
            ("minecraft:copper_helmet", "minecraft:iron_helmet"),
            ("minecraft:copper_chestplate", "minecraft:iron_chestplate"),
            ("minecraft:copper_leggings", "minecraft:iron_leggings"),
            ("minecraft:copper_boots", "minecraft:iron_boots"),
            ("minecraft:copper_sword", "minecraft:iron_sword"),
            ("minecraft:copper_pickaxe", "minecraft:iron_pickaxe"),
            ("minecraft:copper_axe", "minecraft:iron_axe"),
            ("minecraft:copper_shovel", "minecraft:iron_shovel"),
            ("minecraft:copper_hoe", "minecraft:iron_hoe"),
            ("minecraft:copper_horse_armor", "minecraft:iron_horse_armor"),
            ("minecraft:copper_nugget", "minecraft:iron_nugget"),
            ("minecraft:iron_spear", "minecraft:trident"),
            ("minecraft:golden_spear", "minecraft:trident"),
            ("minecraft:copper_spear", "minecraft:trident"),
        ] {
            check(ProtocolVersion::V26_4, ProtocolVersion::V1_21_4, item, expected);
            check(ProtocolVersion::V26_4, ProtocolVersion::V1_21_6, item, expected);
            // 1.21.11 has native copper gear and spears.
            check(ProtocolVersion::V26_4, ProtocolVersion::V1_21_11, item, item);
        }

        // netherite_horse_armor was introduced in 1.21.11; <= 1.21.10 falls back to diamond_horse_armor.
        for dst_ver in ProtocolVersion::ALL {
            if dst_ver == ProtocolVersion::V26_4 {
                continue;
            }
            let expected = if dst_ver < ProtocolVersion::V1_21_11 {
                "minecraft:diamond_horse_armor"
            } else {
                "minecraft:netherite_horse_armor"
            };
            check(
                ProtocolVersion::V26_4,
                dst_ver,
                "minecraft:netherite_horse_armor",
                expected,
            );
        }

        // Exhaustive check: across all dst in V1_20..=V26_3, no V26_4 item other than
        // minecraft:stone itself may downgrade to minecraft:stone.
        let item_count = maps.registry_len(RegistryKind::Item, ProtocolVersion::V26_4) as i32;
        let mut unexpected_stone: Vec<(ProtocolVersion, String)> = Vec::new();
        for dst_ver in ProtocolVersion::ALL {
            if dst_ver == ProtocolVersion::V26_4 {
                continue;
            }
            for src_id in 0..item_count {
                let Some(src_name) =
                    maps.registry_name(RegistryKind::Item, ProtocolVersion::V26_4, src_id)
                else {
                    continue;
                };
                if src_name == "minecraft:stone" {
                    continue;
                }
                if let Some(mapped) =
                    maps.map_registry(RegistryKind::Item, ProtocolVersion::V26_4, dst_ver, src_id)
                    && maps.registry_name(RegistryKind::Item, dst_ver, mapped)
                        == Some("minecraft:stone")
                {
                    unexpected_stone.push((dst_ver, src_name.to_string()));
                }
            }
        }
        assert!(
            unexpected_stone.is_empty(),
            "unexpected V26_4 items downgraded to minecraft:stone: {unexpected_stone:?}"
        );
    }

    #[test]
    fn runtime_entity_repair_maps_split_potions_to_potion_on_1_21_4() {
        let n_vers = ProtocolVersion::COUNT;
        let mut names: Vec<Vec<String>> = vec![Vec::new(); n_vers];
        let mut ids: Vec<FxHashMap<String, i32>> = vec![FxHashMap::default(); n_vers];
        let v1_21_4 = ProtocolVersion::V1_21_4.idx();
        let v1_21_5 = ProtocolVersion::V1_21_5.idx();
        let v26_4 = ProtocolVersion::V26_4.idx();

        for v in 0..n_vers {
            let list: Vec<String> = if v <= v1_21_4 {
                vec!["minecraft:pig".to_string(), "minecraft:potion".to_string()]
            } else {
                vec![
                    "minecraft:pig".to_string(),
                    "minecraft:splash_potion".to_string(),
                    "minecraft:lingering_potion".to_string(),
                ]
            };
            ids[v] = list
                .iter()
                .enumerate()
                .map(|(i, n)| (n.clone(), i as i32))
                .collect();
            names[v] = list;
        }

        let mut reg_down = vec![vec![vec![0i16; 3]; n_vers - 1]; RegistryKind::COUNT];
        let ridx = RegistryKind::EntityType as usize;
        for hop in 0..(n_vers - 1) {
            for (src_id, name) in names[hop + 1].iter().enumerate() {
                if let Some(&dst_id) = ids[hop].get(name) {
                    reg_down[ridx][hop][src_id] = dst_id as i16;
                }
            }
        }
        repair_entity_fallbacks(&mut reg_down, &names, &ids);

        let walk = |src: usize, dst: usize, entity: &str| -> String {
            let mut cur = ids[src][entity] as usize;
            let mut v = src;
            while v > dst {
                cur = reg_down[ridx][v - 1][cur] as usize;
                v -= 1;
            }
            names[dst][cur].clone()
        };

        for entity in ["minecraft:splash_potion", "minecraft:lingering_potion"] {
            let got = walk(v26_4, v1_21_4, entity);
            assert_eq!(got, "minecraft:potion", "V26_4 -> V1_21_4 for {entity}");
            assert_ne!(got, "minecraft:pig", "V26_4 -> V1_21_4 must not map {entity} to pig");
            assert_eq!(walk(v26_4, v1_21_5, entity), entity, "V26_4 -> V1_21_5 keeps native {entity}");
        }

        if let Ok(maps) = ViaMappings::try_multi_version() {
            for entity in ["minecraft:splash_potion", "minecraft:lingering_potion"] {
                let src_id = maps
                    .registry_id_by_name(RegistryKind::EntityType, ProtocolVersion::V26_4, entity)
                    .unwrap_or_else(|| panic!("missing {entity} in V26_4"));
                let mapped = maps
                    .map_registry(
                        RegistryKind::EntityType,
                        ProtocolVersion::V26_4,
                        ProtocolVersion::V1_21_4,
                        src_id,
                    )
                    .unwrap_or_else(|| panic!("no mapping for {entity} V26_4 -> V1_21_4"));
                let got = maps
                    .registry_name(RegistryKind::EntityType, ProtocolVersion::V1_21_4, mapped)
                    .unwrap_or("<unknown>");
                assert_eq!(got, "minecraft:potion", "archive V26_4 -> V1_21_4 for {entity}");
                assert_ne!(got, "minecraft:pig");
            }
        }
    }

    #[test]
    fn native_26_3_fallback_populates_v26_3_packets() {
        let m = ViaMappings::build_native_26_3_fallback();
        assert!(!m.is_multi_version());
        assert_eq!(
            m.login_c2s(ProtocolVersion::V26_4, LoginServerbound::Hello),
            Some(mc_data::packets::login::serverbound::HELLO)
        );
        assert_eq!(
            m.login_s2c(ProtocolVersion::V26_4, LoginClientbound::LoginFinished),
            Some(mc_data::packets::login::clientbound::LOGIN_FINISHED)
        );
        assert_eq!(
            m.config_s2c(ProtocolVersion::V26_4, ConfigClientbound::FinishConfiguration),
            Some(mc_data::packets::configuration::clientbound::FINISH_CONFIGURATION)
        );
        assert_eq!(
            m.play_s2c(ProtocolVersion::V26_4, PlayClientbound::LevelChunkWithLight),
            Some(mc_data::packets::play::clientbound::LEVEL_CHUNK_WITH_LIGHT)
        );
        assert_eq!(
            m.play_c2s(ProtocolVersion::V26_4, PlayServerbound::ChatCommand),
            Some(mc_data::packets::play::serverbound::CHAT_COMMAND)
        );
        assert_eq!(
            m.raw_to_canonical(
                Phase::Play,
                Direction::Clientbound,
                ProtocolVersion::V26_4,
                mc_data::packets::play::clientbound::COMMANDS
            ),
            Some(PlayClientbound::Commands as u16)
        );
        // Non-native versions have no packet mappings in native fallback mode.
        assert_eq!(m.login_c2s(ProtocolVersion::V1_20, LoginServerbound::Hello), None);
    }
}
