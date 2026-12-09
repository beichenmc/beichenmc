//! Host implementation for the additive `beichenmc:runtime-tuning@0.1.0` WIT interface.
//!
//! Exposes runtime view-distance / mob-cap tuning, container RAM limit inspection,
//! and zero-generation world pregen coverage queries without touching the frozen
//! `0.14.0` WIT package.

use beichen_plugin_host::runtime_tuning::beichenmc::runtime_tuning::runtime_tuning::{
    self as runtime_tuning_wit, PregenCoverage,
};

use super::level_id_for;
use crate::ctx::ServerCtx;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl runtime_tuning_wit::Host for ServerCtx {
    fn view_distance(&mut self) -> R<i32> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.view_distance");
        let api = self.api()?;
        Ok(api.server.core().config.view_distance)
    }

    fn max_view_distance(&mut self) -> R<i32> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.max_view_distance");
        let api = self.api()?;
        Ok(api.server.core().knobs.beichen.view_distance.max.clamp(2, 32))
    }

    fn set_view_distance(&mut self, chunks: i32) -> R<Result<i32, String>> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.set_view_distance");
        let api = self.api()?;
        let max_vd = api.server.core().knobs.beichen.view_distance.max.clamp(2, 32);
        if chunks < 2 {
            return Ok(Err(format!("View distance {chunks} must be at least 2.")));
        }
        if chunks > max_vd {
            return Ok(Err(format!(
                "View distance {chunks} exceeds configured maximum of {max_vd} (beichen.view-distance.max)."
            )));
        }
        let _ = api.server.set_view_distance(chunks);
        Ok(Ok(chunks))
    }

    fn mob_cap(&mut self, category: String) -> R<Option<i32>> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.mob_cap");
        let api = self.api()?;
        Ok(api.server.mob_cap(&category))
    }

    fn max_mob_cap(&mut self) -> R<i32> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.max_mob_cap");
        let api = self.api()?;
        Ok(api.server.core().knobs.beichen.mob_cap.max.clamp(0, 512))
    }

    fn set_mob_cap(&mut self, category: String, limit: i32) -> R<Result<i32, String>> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.set_mob_cap");
        let api = self.api()?;
        match api.server.set_mob_cap(&category, limit) {
            Ok((_old, new_limit)) => Ok(Ok(new_limit)),
            Err(err) => Ok(Err(err)),
        }
    }

    fn memory_limit_mb(&mut self) -> R<Option<u64>> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.memory_limit_mb");
        let _api = self.api()?;
        Ok(beichen_state::profiler::container_memory_limit_mb())
    }

    fn get_pregen_coverage(
        &mut self,
        world: String,
        center_x: i32,
        center_z: i32,
        radius_blocks: i32,
    ) -> R<Option<PregenCoverage>> {
        beichen_plugin_host::stats::name_host_call("runtime_tuning.get_pregen_coverage");
        let api = self.api()?;
        let Some(level_id) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let cov = api
            .server
            .level_mut(level_id)
            .world
            .pregen_coverage(center_x, center_z, radius_blocks);
        Ok(Some(PregenCoverage {
            total_chunks: cov.total_chunks,
            present_chunks: cov.present_chunks,
            complete: cov.complete,
        }))
    }
}
