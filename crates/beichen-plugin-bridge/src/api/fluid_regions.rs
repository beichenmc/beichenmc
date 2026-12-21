//! Host implementation of `beichenmc:fluid-regions@0.1.0` — temporary,
//! capability-gated regional fluid physics overrides.
//!
//! Requires `[fluid-regions] allow = true` in the plugin manifest.

use beichen_plugin_host::fluid_regions::beichenmc::fluid_regions::fluid_regions as fr;
use beichen_world::fluid_regions::FluidRegionRules;
use mc_data::math::BlockPos;

use super::super::ctx::ServerCtx;
use super::level_id_for;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

fn check_cap(ctx: &mut ServerCtx) -> bool {
    if ctx.state.fluid_regions {
        return true;
    }
    if !ctx.state.fluid_regions_warned {
        ctx.state.fluid_regions_warned = true;
        tracing::warn!(
            "[{}] fluid-regions call refused: manifest needs [fluid-regions] allow = true",
            ctx.plugin
        );
    }
    false
}

impl fr::Host for ServerCtx {
    fn put(
        &mut self,
        dimension: String,
        key: String,
        min: fr::Point,
        max: fr::Point,
        physics: fr::Rules,
        ticks: u32,
    ) -> R<Result<(), String>> {
        if !check_cap(self) {
            return Ok(Err("manifest needs [fluid-regions] allow = true".to_string()));
        }
        let owner = self.plugin.clone();
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &dimension) else {
            return Ok(Err(format!("unknown dimension: {dimension}")));
        };
        let now_tick = api.server.core().tick_count;
        let rules = FluidRegionRules {
            evaporate_water: physics.evaporate_water,
            lava_delay: physics.lava_delay,
            lava_drop: physics.lava_drop,
            lava_slope: physics.lava_slope,
            contain_lava: physics.contain_lava,
        };
        Ok(api.server.level_mut(level).fluid_regions.put(
            &owner,
            &key,
            BlockPos::new(min.x, min.y, min.z),
            BlockPos::new(max.x, max.y, max.z),
            rules,
            ticks,
            now_tick,
        ))
    }

    fn remove(&mut self, dimension: String, key: String) -> R<bool> {
        if !check_cap(self) {
            return Ok(false);
        }
        let owner = self.plugin.clone();
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &dimension) else {
            return Ok(false);
        };
        Ok(api.server.level_mut(level).fluid_regions.remove(&owner, &key))
    }
}
