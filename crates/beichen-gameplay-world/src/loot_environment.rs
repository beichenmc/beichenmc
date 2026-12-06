//! The server's [`mc_loot::EnvironmentAttributeLookup`]: the level's environment attribute as a loot
//! context reads it (`context.getLevel().environmentAttributes().getValue(context, attribute)`,
//! `EnvironmentAttributeValue`).
//!
//! This reads the dimension layer: the `attributes` block of the level's `dimension_type`
//! (`dimension_types.json`, `beichen_world::environment::dimension_type`). The biome and timeline
//! layers of `EnvironmentAttributeSystem` are not applied, so an attribute the dimension does not set
//! reads as unresolved (`None`). Only the chest-loot contexts pass this lookup so far.

use serde_json::Value;

/// The dimension-layer lookup for one level (`minecraft:overworld`, `minecraft:the_nether`, …).
pub struct DimensionAttributes<'a> {
    /// The level's dimension key (`Level.dimension()`).
    pub dimension: &'a str,
}

impl mc_loot::EnvironmentAttributeLookup for DimensionAttributes<'_> {
    fn value(&self, attribute: &str, _origin: Option<[f64; 3]>) -> Option<f32> {
        let def = beichen_world::environment::dimension_type(self.dimension)?;
        match def.get("attributes")?.get(attribute)? {
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Value::Number(n) => n.as_f64().map(|f| f as f32),
            _ => None,
        }
    }
}
