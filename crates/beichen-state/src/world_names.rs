//! Bukkit world names for level dimensions — `WorldLoadEvent`'s payload.

/// Name this server gives the overworld level (`Bukkit.getWorlds().get(0)`).
pub const MAIN_WORLD: &str = "world";
/// Name of the nether / end levels once they are loaded.
pub const NETHER_WORLD: &str = "world_nether";
pub const END_WORLD: &str = "world_the_end";

/// Bukkit world name for a level dimension id.
pub fn world_name_of(dimension: &mc_protocol::Identifier) -> String {
    match (dimension.namespace.as_str(), dimension.path.as_str()) {
        ("minecraft", "overworld") => MAIN_WORLD.to_string(),
        ("minecraft", "the_nether") => NETHER_WORLD.to_string(),
        ("minecraft", "the_end") => END_WORLD.to_string(),
        ("minecraft", path) => path.to_string(),
        (namespace, path) => format!("{namespace}_{path}"),
    }
}
