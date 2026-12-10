//! Sandbox host for optional `beichenmc:anticheat@0.1.0` WASM behavioral anticheat guests.
//!
//! Domain-neutral MIT seam: loads any WASM component implementing `sentinel-guest`
//! (`wit-anticheat/anticheat.wit`) inside a memory-capped, epoch-interrupted Wasmtime store
//! with WASI preview 2 support. Traps disable only the guest and never crash the tick thread.

use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::Duration;

use wasmtime::component::{Component, Linker, ResourceTable};
use wasmtime::{Engine, Store, StoreLimits, StoreLimitsBuilder};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

pub mod bindings {
    wasmtime::component::bindgen!({
        world: "sentinel-guest",
        path: "wit-anticheat",
        imports: { default: trappable },
    });
}

pub use bindings::beichenmc::anticheat::host as ac_host;
pub use bindings::beichenmc::anticheat::types as ac_types;

/// Host-side callbacks backing `beichenmc:anticheat@0.1.0/host`.
pub trait AnticheatHostCtx: Send + 'static {
    fn get_net_telemetry(&mut self, player: &str) -> Option<ac_types::NetTelemetry>;
    fn set_player_policy(&mut self, player: &str, policy: ac_types::PlayerPolicy);
    fn spawn_decoy(&mut self, viewer: &str, spec: ac_types::DecoySpec) -> u32;
    fn despawn_decoy(&mut self, viewer: &str, decoy_id: u32);
    fn push_replay_marker(&mut self, tick: u32, kind: &str, label: &str);
    fn emit_alert(&mut self, player: &str, score: f64, summary: &str);
    fn record_enforcement(&mut self, player: &str, score: f64, reason: &str);
}

struct AcStoreData<C: AnticheatHostCtx> {
    ctx: C,
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
}

impl<C: AnticheatHostCtx> WasiView for AcStoreData<C> {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl<C: AnticheatHostCtx> ac_types::Host for AcStoreData<C> {}

impl<C: AnticheatHostCtx> ac_host::Host for AcStoreData<C> {
    fn get_net_telemetry(
        &mut self,
        player: String,
    ) -> wasmtime::Result<Option<ac_types::NetTelemetry>> {
        Ok(self.ctx.get_net_telemetry(&player))
    }

    fn set_player_policy(
        &mut self,
        player: String,
        policy: ac_types::PlayerPolicy,
    ) -> wasmtime::Result<()> {
        self.ctx.set_player_policy(&player, policy);
        Ok(())
    }

    fn spawn_decoy(
        &mut self,
        viewer: String,
        spec: ac_types::DecoySpec,
    ) -> wasmtime::Result<u32> {
        Ok(self.ctx.spawn_decoy(&viewer, spec))
    }

    fn despawn_decoy(&mut self, viewer: String, decoy_id: u32) -> wasmtime::Result<()> {
        self.ctx.despawn_decoy(&viewer, decoy_id);
        Ok(())
    }

    fn push_replay_marker(
        &mut self,
        tick: u32,
        kind: String,
        label: String,
    ) -> wasmtime::Result<()> {
        self.ctx.push_replay_marker(tick, &kind, &label);
        Ok(())
    }

    fn emit_alert(
        &mut self,
        player: String,
        score: f64,
        summary: String,
    ) -> wasmtime::Result<()> {
        self.ctx.emit_alert(&player, score, &summary);
        Ok(())
    }

    fn record_enforcement(
        &mut self,
        player: String,
        score: f64,
        reason: String,
    ) -> wasmtime::Result<()> {
        self.ctx.record_enforcement(&player, score, &reason);
        Ok(())
    }
}

/// Live sandboxed instance of a `beichenmc:anticheat@0.1.0` WASM guest.
pub struct AnticheatGuestHost<C: AnticheatHostCtx> {
    engine: Engine,
    store: Store<AcStoreData<C>>,
    instance: bindings::SentinelGuest,
    epoch_stop: Arc<AtomicBool>,
    in_guest: Arc<AtomicBool>,
    epoch_thread: Option<JoinHandle<()>>,
    epoch_ticks_per_call: u64,
    disabled: bool,
    /// Reusable scratch buffer for `&String` WIT type-alias arguments (zero per-call alloc).
    scratch_id: String,
}

impl<C: AnticheatHostCtx> AnticheatGuestHost<C> {
    /// Load a compiled `wasm32-wasip2` component file (`.cwasm` or `.wasm`) from disk.
    ///
    /// - If `path` is a `.cwasm`, verifies its SHA-256 against `<parent>/manifest.txt`
    ///   before deserializing via mmap (`Component::deserialize_file`).
    /// - If `path` is a `.wasm`, prefers a verified sibling `<stem>.cwasm` matching
    ///   `<parent>/manifest.txt`; otherwise compiles via a throwaway Cranelift engine
    ///   when `compiler` is enabled, or returns an actionable error pointing at
    ///   `beichen-plugin-compile`.
    pub fn load_file(path: &Path, ctx: C) -> wasmtime::Result<Self> {
        let cfg = crate::runtime_engine_config(&crate::EngineConfigOptions::anticheat())?;
        let engine = Engine::new(&cfg)?;
        let component = load_anticheat_component(&engine, path)?;
        Self::from_component(engine, component, ctx)
    }

    /// Load a compiled `wasm32-wasip2` component from raw `.wasm` bytes (16 MiB memory cap,
    /// 20 ms call deadline). Requires the `compiler` feature; in runtime-only builds,
    /// precompile to `.cwasm` with `beichen-plugin-compile --anticheat` and use [`Self::load_file`].
    pub fn load_bytes(wasm: &[u8], ctx: C) -> wasmtime::Result<Self> {
        #[cfg(feature = "compiler")]
        {
            let rt_cfg = crate::runtime_engine_config(&crate::EngineConfigOptions::anticheat())?;
            let engine = Engine::new(&rt_cfg)?;
            let compile_cfg =
                crate::compiler_engine_config(&crate::EngineConfigOptions::anticheat())?;
            let compile_engine = Engine::new(&compile_cfg)?;
            let compiled = compile_engine.precompile_component(wasm)?;
            drop(compile_engine);
            // SAFETY: `compiled` was just produced by a matching Wasmtime compiler engine.
            let component = unsafe { Component::deserialize(&engine, &compiled) }?;
            drop(compiled);
            crate::release_free_heap();
            Self::from_component(engine, component, ctx)
        }
        #[cfg(not(feature = "compiler"))]
        {
            let _ = (wasm, ctx);
            Err(wasmtime::Error::msg(
                "anticheat: cannot compile raw WASM bytes because this binary was built without Cranelift JIT (`compiler` feature disabled); precompile with `beichen-plugin-compile --anticheat --out-dir <dir> <guest.wasm>` and load the verified `.cwasm` via `AnticheatGuestHost::load_file`",
            ))
        }
    }

    fn from_component(engine: Engine, component: Component, ctx: C) -> wasmtime::Result<Self> {
        let epoch_stop = Arc::new(AtomicBool::new(false));
        let in_guest = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&epoch_stop);
        let active_flag = Arc::clone(&in_guest);
        let tick_engine = engine.clone();
        let epoch_thread = std::thread::Builder::new()
            .name("beichen-ac-epoch".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                    if active_flag.load(Ordering::Acquire) {
                        tick_engine.increment_epoch();
                    }
                }
            })?;

        let mut linker: Linker<AcStoreData<C>> = Linker::new(&engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)?;
        bindings::SentinelGuest::add_to_linker::<_, wasmtime::component::HasSelf<_>>(
            &mut linker,
            |s| s,
        )?;

        let limits = StoreLimitsBuilder::new()
            .memory_size(16 * 1024 * 1024)
            .build();
        let data = AcStoreData {
            ctx,
            wasi: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            limits,
        };
        let mut store = Store::new(&engine, data);
        store.limiter(|s| &mut s.limits);
        store.set_epoch_deadline(100); // generous instantiation window (500ms at 5ms ticks)

        let instance = {
            let _guest = crate::GuestGuard::enter(&in_guest);
            bindings::SentinelGuest::instantiate(&mut store, &component, &linker)?
        };
        Ok(Self {
            engine,
            store,
            instance,
            epoch_stop,
            in_guest,
            epoch_thread: Some(epoch_thread),
            epoch_ticks_per_call: 4, // 20ms per batched call at 5ms ticks
            disabled: false,
            scratch_id: String::with_capacity(40),
        })
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    pub fn ctx(&self) -> &C {
        &self.store.data().ctx
    }

    pub fn ctx_mut(&mut self) -> &mut C {
        &mut self.store.data_mut().ctx
    }

    fn arm_deadline(&mut self) {
        self.store.set_epoch_deadline(self.epoch_ticks_per_call);
    }

    pub fn on_host_violation(&mut self, ev: &ac_types::HostViolation) -> wasmtime::Result<()> {
        if self.disabled {
            return Ok(());
        }
        self.arm_deadline();
        let res = {
            let _guest = crate::GuestGuard::enter(&self.in_guest);
            self.instance.call_on_host_violation(&mut self.store, ev)
        };
        if let Err(err) = res {
            self.disabled = true;
            return Err(err);
        }
        Ok(())
    }

    pub fn on_combat_batch(&mut self, samples: &[ac_types::CombatSample]) -> wasmtime::Result<()> {
        if self.disabled || samples.is_empty() {
            return Ok(());
        }
        self.arm_deadline();
        let res = {
            let _guest = crate::GuestGuard::enter(&self.in_guest);
            self.instance.call_on_combat_batch(&mut self.store, samples)
        };
        if let Err(err) = res {
            self.disabled = true;
            return Err(err);
        }
        Ok(())
    }

    pub fn on_ore_mined(&mut self, sample: &ac_types::OreSample) -> wasmtime::Result<()> {
        if self.disabled {
            return Ok(());
        }
        self.arm_deadline();
        let res = {
            let _guest = crate::GuestGuard::enter(&self.in_guest);
            self.instance.call_on_ore_mined(&mut self.store, sample)
        };
        if let Err(err) = res {
            self.disabled = true;
            return Err(err);
        }
        Ok(())
    }

    pub fn on_decoy_hit(
        &mut self,
        viewer: &str,
        decoy_id: u32,
        tick: u64,
    ) -> wasmtime::Result<()> {
        if self.disabled {
            return Ok(());
        }
        self.arm_deadline();
        self.scratch_id.clear();
        self.scratch_id.push_str(viewer);
        let res = {
            let _guest = crate::GuestGuard::enter(&self.in_guest);
            self.instance
                .call_on_decoy_hit(&mut self.store, &self.scratch_id, decoy_id, tick)
        };
        if let Err(err) = res {
            self.disabled = true;
            return Err(err);
        }
        Ok(())
    }

    pub fn on_player_quit(&mut self, player: &str) -> wasmtime::Result<()> {
        if self.disabled {
            return Ok(());
        }
        self.arm_deadline();
        self.scratch_id.clear();
        self.scratch_id.push_str(player);
        let res = {
            let _guest = crate::GuestGuard::enter(&self.in_guest);
            self.instance
                .call_on_player_quit(&mut self.store, &self.scratch_id)
        };
        if let Err(err) = res {
            self.disabled = true;
            return Err(err);
        }
        Ok(())
    }
}

impl<C: AnticheatHostCtx> Drop for AnticheatGuestHost<C> {
    fn drop(&mut self) {
        self.epoch_stop.store(true, Ordering::Relaxed);
        let _ = &self.engine;
        if let Some(handle) = self.epoch_thread.take() {
            let _ = handle.join();
        }
    }
}

fn load_anticheat_component(engine: &Engine, path: &Path) -> wasmtime::Result<Component> {
    if path.extension().is_some_and(|x| x == "cwasm") {
        return crate::deserialize_verified_cwasm(engine, path, "anticheat");
    }

    let sibling = path.with_extension("cwasm");
    if sibling.is_file() {
        match crate::deserialize_verified_cwasm(engine, &sibling, "anticheat") {
            Ok(component) => return Ok(component),
            Err(err) => {
                #[cfg(not(feature = "compiler"))]
                return Err(err);
                #[cfg(feature = "compiler")]
                tracing::warn!(
                    artifact = %sibling.display(),
                    "anticheat precompiled sibling unusable ({err:#}); falling back to compiler"
                );
            }
        }
    }

    #[cfg(feature = "compiler")]
    {
        let wasm = std::fs::read(path)?;
        let compile_cfg = crate::compiler_engine_config(&crate::EngineConfigOptions::anticheat())?;
        let compile_engine = Engine::new(&compile_cfg)?;
        let compiled = compile_engine.precompile_component(&wasm)?;
        drop(compile_engine);
        // SAFETY: `compiled` was just produced by a matching Wasmtime compiler engine.
        let component = unsafe { Component::deserialize(engine, &compiled) }?;
        drop(compiled);
        crate::release_free_heap();
        Ok(component)
    }

    #[cfg(not(feature = "compiler"))]
    {
        Err(wasmtime::Error::msg(format!(
            "anticheat: cannot load raw WebAssembly file '{}' because this binary was built without Cranelift JIT (`compiler` feature disabled) and no verified sibling `.cwasm` matching `{}` was found; precompile with `beichen-plugin-compile --anticheat --out-dir <dir> {}`",
            path.display(),
            crate::MANIFEST_FILE,
            path.display(),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockHostCtx {
        policies: Vec<(String, ac_types::PlayerPolicy)>,
        decoys: Vec<(String, u32, ac_types::DecoySpec)>,
        markers: Vec<(u32, String, String)>,
        alerts: Vec<(String, f64, String)>,
        enforcements: Vec<(String, f64, String)>,
        next_decoy: u32,
    }

    impl AnticheatHostCtx for MockHostCtx {
        fn get_net_telemetry(&mut self, _player: &str) -> Option<ac_types::NetTelemetry> {
            Some(ac_types::NetTelemetry {
                kernel_rtt_us: Some(28_000),
                kernel_min_rtt_us: Some(25_000),
                kernel_rttvar_us: Some(2_000),
                kernel_total_retrans: 0,
                kernel_last_ack_age_us: Some(12_000),
                pong_rtt_us: 30_000,
                client_brand: Some("vanilla".into()),
            })
        }
        fn set_player_policy(&mut self, player: &str, policy: ac_types::PlayerPolicy) {
            self.policies.push((player.to_string(), policy));
        }
        fn spawn_decoy(&mut self, viewer: &str, spec: ac_types::DecoySpec) -> u32 {
            self.next_decoy += 1;
            self.decoys.push((viewer.to_string(), self.next_decoy, spec));
            self.next_decoy
        }
        fn despawn_decoy(&mut self, _viewer: &str, _decoy_id: u32) {}
        fn push_replay_marker(&mut self, tick: u32, kind: &str, label: &str) {
            self.markers.push((tick, kind.to_string(), label.to_string()));
        }
        fn emit_alert(&mut self, player: &str, score: f64, summary: &str) {
            self.alerts.push((player.to_string(), score, summary.to_string()));
        }
        fn record_enforcement(&mut self, player: &str, score: f64, reason: &str) {
            self.enforcements.push((player.to_string(), score, reason.to_string()));
        }
    }

    #[test]
    fn external_anticheat_wasm_guest_end_to_end_contract() {
        let Ok(path) = std::env::var("BEICHEN_TEST_ANTICHEAT_WASM") else {
            return;
        };
        let mut host = AnticheatGuestHost::load_file(Path::new(&path), MockHostCtx::default())
            .expect("load anticheat wasm guest");

        // 1. Legit combat batch -> 0 alerts, 0 policies, 0 enforcements.
        let human_dts_ms = [92u64, 141, 77, 166, 108, 85, 192, 115, 73, 148, 123, 88];
        let mut ts = 1_000_000u64;
        let mut legit_batch = Vec::new();
        for i in 0..48u64 {
            ts += human_dts_ms[(i as usize) % human_dts_ms.len()] * 1_000;
            legit_batch.push(ac_types::CombatSample {
                attacker: "11111111-1111-4111-8111-111111111111".into(),
                target: 2,
                tick: i * 3,
                timestamp_us: ts,
                hit_distance: 2.35 + (i % 5) as f64 * 0.11,
                aim_offset_deg: 6.2,
                yaw_delta_deg: 4.0,
                pitch_delta_deg: 1.4,
                target_strafe_delta_deg: 50.0,
                ms_since_reversal: 205,
                input_flags: 1 << 4,
                kb_ratio: 0.87,
                kernel_rtt_us: Some(30_000),
            });
        }
        host.on_combat_batch(&legit_batch).expect("legit batch");
        assert!(host.ctx().alerts.is_empty(), "legit batch must emit 0 alerts");
        assert!(host.ctx().policies.is_empty(), "legit batch must emit 0 policy overrides");

        // 2. Ghost-client batch -> triggers replay markers, alerts, and silent reach clamp policy.
        let mut gts = 5_000_000u64;
        let mut ghost_batch = Vec::new();
        for i in 0..48u64 {
            gts += 80_000;
            ghost_batch.push(ac_types::CombatSample {
                attacker: "22222222-2222-4222-8222-222222222222".into(),
                target: 3,
                tick: 200 + i * 2,
                timestamp_us: gts,
                hit_distance: if i % 2 == 0 { 3.06 } else { 2.99 },
                aim_offset_deg: 1.6,
                yaw_delta_deg: 6.5,
                pitch_delta_deg: 0.8,
                target_strafe_delta_deg: 60.0,
                ms_since_reversal: 55,
                input_flags: 0x01,
                kb_ratio: 0.80,
                kernel_rtt_us: Some(28_000),
            });
        }
        host.on_combat_batch(&ghost_batch).expect("ghost batch");
        assert!(!host.ctx().markers.is_empty(), "ghost batch must stamp replay markers");
        assert!(!host.ctx().alerts.is_empty(), "ghost batch must emit staff alerts");
        assert!(
            host.ctx().policies.iter().any(|(_, p)| p.silent_reach_clamp > 0.0),
            "ghost batch must activate silent reach clamp"
        );
        assert!(
            !host.ctx().enforcements.is_empty(),
            "sustained ghost cheat must queue enforcement"
        );

        // 3. Host violation + decoy spawn + decoy hit across live WIT boundary.
        let ka_player = "33333333-3333-4333-8333-333333333333".to_string();
        for step in 0..2u64 {
            host.on_host_violation(&ac_types::HostViolation {
                player: ka_player.clone(),
                check: "kill_aura".into(),
                vl: 25.0 + step as f64 * 10.0,
                severity: 10.0,
                expected: 1.0,
                actual: 3.0,
                pos: ac_types::Vec3 { x: 10.0, y: 64.0, z: 10.0 },
                tick: 400 + step * 5,
                timestamp_us: 9_000_000 + step * 250_000,
                kernel_rtt_us: Some(25_000),
                pong_rtt_us: 26_000,
                note: "multi-target same tick".into(),
            })
            .expect("host violation");
        }
        let decoy_id = host
            .ctx()
            .decoys
            .iter()
            .find(|(v, _, _)| v == &ka_player)
            .map(|(_, id, _)| *id)
            .expect("high-suspicion player must spawn targeted decoy");
        let enforcements_before = host.ctx().enforcements.len();
        host.on_decoy_hit(&ka_player, decoy_id, 412).expect("decoy hit");
        assert!(
            host.ctx().enforcements.len() > enforcements_before,
            "hitting invisible back-FOV decoy must immediately queue enforcement"
        );
        host.on_player_quit(&ka_player).expect("player quit");
        assert!(!host.is_disabled());
    }

    #[test]
    fn anticheat_rejects_unverified_and_tampered_cwasm() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-ac-cwasm-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cwasm = dir.join("sentinel.cwasm");
        crate::write_artifact(&cwasm, b"fake-cwasm-v1").unwrap();

        // Missing manifest -> refused before deserialize_file.
        let err = AnticheatGuestHost::load_file(&cwasm, MockHostCtx::default())
            .err()
            .expect("missing manifest must be refused");
        assert!(
            format!("{err:#}").contains("manifest.txt"),
            "unexpected error: {err:#}"
        );

        // Record hash, then tamper -> refused with SHA-256 mismatch.
        crate::record_manifest_artifact(&dir, &cwasm, b"fake-cwasm-v1").unwrap();
        crate::write_artifact(&cwasm, b"tampered-cwasm").unwrap();
        let err = AnticheatGuestHost::load_file(&cwasm, MockHostCtx::default())
            .err()
            .expect("tampered cwasm must be refused");
        assert!(
            format!("{err:#}").contains("SHA-256 mismatch"),
            "unexpected error: {err:#}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(feature = "compiler"))]
    #[test]
    fn anticheat_runtime_only_rejects_raw_wasm_with_actionable_error() {
        let dir = std::env::temp_dir().join(format!(
            "beichen-ac-raw-wasm-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("sentinel.wasm");
        std::fs::write(&raw, b"\0asm\x0d\x00\x01\x00").unwrap();

        let err = AnticheatGuestHost::load_file(&raw, MockHostCtx::default())
            .err()
            .expect("raw wasm must fail without compiler");
        assert!(
            format!("{err:#}").contains("beichen-plugin-compile"),
            "unexpected error: {err:#}"
        );

        let err = AnticheatGuestHost::load_bytes(b"\0asm\x0d\x00\x01\x00", MockHostCtx::default())
            .err()
            .expect("raw wasm bytes must fail without compiler");
        assert!(
            format!("{err:#}").contains("beichen-plugin-compile"),
            "unexpected error: {err:#}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
