//! `MapDecorationTypes` (`MapDecorationTypes`):
//! the built-in `minecraft:map_decoration_type` registry, and
//! `MapBanner.getDecoration` (`MapBanner`), the dye-to-banner map.

/// `MapDecorationType(assetId, showOnItemFrame, trackCount)` (`MapDecorationType`, 26.3).
/// 26.3 dropped the 26.2 `mapColor` and `explorationMapElement` components: a map colour is no
/// longer read from the type, and the `StructureTags.ON_*_MAPS` tags decide what a map may
/// point at.
#[derive(Debug, PartialEq, Eq)]
pub struct MapDecorationType {
    /// Registry key, `minecraft:<name>` (`MapDecorationTypes.register`).
    pub name: &'static str,
    /// `assetId` path, `minecraft:<asset>`.
    pub asset: &'static str,
    /// `showOnItemFrame` (`MapDecorationType`).
    pub show_on_item_frame: bool,
    /// `trackCount`: counts against `TRACKED_DECORATION_LIMIT`.
    pub track_count: bool,
}

const fn plain(name: &'static str, asset: &'static str, show: bool, track: bool) -> MapDecorationType {
    MapDecorationType { name, asset, show_on_item_frame: show, track_count: track }
}

// `MapDecorationTypes` (and the five 26.3 additions below it), in declaration order,
// which is the registry id order (`generated/reports/registries.json`).
pub static PLAYER: MapDecorationType = plain("player", "player", false, true);
pub static FRAME: MapDecorationType = plain("frame", "frame", true, true);
pub static RED_MARKER: MapDecorationType = plain("red_marker", "red_marker", false, true);
pub static BLUE_MARKER: MapDecorationType = plain("blue_marker", "blue_marker", false, true);
pub static TARGET_X: MapDecorationType = plain("target_x", "target_x", true, false);
pub static TARGET_POINT: MapDecorationType = plain("target_point", "target_point", true, false);
pub static PLAYER_OFF_MAP: MapDecorationType = plain("player_off_map", "player_off_map", false, true);
pub static PLAYER_OFF_LIMITS: MapDecorationType =
    plain("player_off_limits", "player_off_limits", false, true);
pub static WOODLAND_MANSION: MapDecorationType = plain("mansion", "woodland_mansion", true, false);
pub static OCEAN_MONUMENT: MapDecorationType = plain("monument", "ocean_monument", true, false);
pub static WHITE_BANNER: MapDecorationType = plain("banner_white", "white_banner", true, true);
pub static ORANGE_BANNER: MapDecorationType = plain("banner_orange", "orange_banner", true, true);
pub static MAGENTA_BANNER: MapDecorationType = plain("banner_magenta", "magenta_banner", true, true);
pub static LIGHT_BLUE_BANNER: MapDecorationType =
    plain("banner_light_blue", "light_blue_banner", true, true);
pub static YELLOW_BANNER: MapDecorationType = plain("banner_yellow", "yellow_banner", true, true);
pub static LIME_BANNER: MapDecorationType = plain("banner_lime", "lime_banner", true, true);
pub static PINK_BANNER: MapDecorationType = plain("banner_pink", "pink_banner", true, true);
pub static GRAY_BANNER: MapDecorationType = plain("banner_gray", "gray_banner", true, true);
pub static LIGHT_GRAY_BANNER: MapDecorationType =
    plain("banner_light_gray", "light_gray_banner", true, true);
pub static CYAN_BANNER: MapDecorationType = plain("banner_cyan", "cyan_banner", true, true);
pub static PURPLE_BANNER: MapDecorationType = plain("banner_purple", "purple_banner", true, true);
pub static BLUE_BANNER: MapDecorationType = plain("banner_blue", "blue_banner", true, true);
pub static BROWN_BANNER: MapDecorationType = plain("banner_brown", "brown_banner", true, true);
pub static GREEN_BANNER: MapDecorationType = plain("banner_green", "green_banner", true, true);
pub static RED_BANNER: MapDecorationType = plain("banner_red", "red_banner", true, true);
pub static BLACK_BANNER: MapDecorationType = plain("banner_black", "black_banner", true, true);
pub static RED_X: MapDecorationType = plain("red_x", "red_x", true, false);
pub static DESERT_VILLAGE: MapDecorationType = plain("village_desert", "desert_village", true, false);
pub static PLAINS_VILLAGE: MapDecorationType = plain("village_plains", "plains_village", true, false);
pub static SAVANNA_VILLAGE: MapDecorationType = plain("village_savanna", "savanna_village", true, false);
pub static SNOWY_VILLAGE: MapDecorationType = plain("village_snowy", "snowy_village", true, false);
pub static TAIGA_VILLAGE: MapDecorationType = plain("village_taiga", "taiga_village", true, false);
pub static JUNGLE_TEMPLE: MapDecorationType = plain("jungle_temple", "jungle_temple", true, false);
pub static SWAMP_HUT: MapDecorationType = plain("swamp_hut", "swamp_hut", true, false);
pub static TRIAL_CHAMBERS: MapDecorationType = plain("trial_chambers", "trial_chambers", true, false);
pub static ABANDONED_CAMP: MapDecorationType = plain("abandoned_camp", "abandoned_camp", true, false);
pub static ANCIENT_CITY: MapDecorationType = plain("ancient_city", "ancient_city", true, false);
pub static DESERT_PYRAMID: MapDecorationType = plain("desert_pyramid", "desert_pyramid", true, false);
pub static MINESHAFT: MapDecorationType = plain("mineshaft", "mineshaft", true, false);
pub static OCEAN_RUIN_WARM: MapDecorationType = plain("ocean_ruin_warm", "warm_ocean_ruins", true, false);

/// Every built-in type, for registry-name lookup.
pub static ALL: [&MapDecorationType; 40] = [
    &PLAYER,
    &FRAME,
    &RED_MARKER,
    &BLUE_MARKER,
    &TARGET_X,
    &TARGET_POINT,
    &PLAYER_OFF_MAP,
    &PLAYER_OFF_LIMITS,
    &WOODLAND_MANSION,
    &OCEAN_MONUMENT,
    &WHITE_BANNER,
    &ORANGE_BANNER,
    &MAGENTA_BANNER,
    &LIGHT_BLUE_BANNER,
    &YELLOW_BANNER,
    &LIME_BANNER,
    &PINK_BANNER,
    &GRAY_BANNER,
    &LIGHT_GRAY_BANNER,
    &CYAN_BANNER,
    &PURPLE_BANNER,
    &BLUE_BANNER,
    &BROWN_BANNER,
    &GREEN_BANNER,
    &RED_BANNER,
    &BLACK_BANNER,
    &RED_X,
    &DESERT_VILLAGE,
    &PLAINS_VILLAGE,
    &SAVANNA_VILLAGE,
    &SNOWY_VILLAGE,
    &TAIGA_VILLAGE,
    &JUNGLE_TEMPLE,
    &SWAMP_HUT,
    &TRIAL_CHAMBERS,
    &ABANDONED_CAMP,
    &ANCIENT_CITY,
    &DESERT_PYRAMID,
    &MINESHAFT,
    &OCEAN_RUIN_WARM,
];

/// Registry lookup by `minecraft:<name>` key.
pub fn by_name(name: &str) -> Option<&'static MapDecorationType> {
    let key = name.strip_prefix("minecraft:").unwrap_or(name);
    ALL.iter().copied().find(|t| t.name == key)
}

/// The `minecraft:map_decoration_type` registry id of `ty`: its index in `ALL`, which
/// is the declaration order of `MapDecorationTypes` (registration order).
pub fn registry_id(ty: &MapDecorationType) -> i32 {
    ALL.iter().position(|t| t.name == ty.name).expect("every built-in type is in ALL") as i32
}

/// `MapBanner.getDecoration` (`MapBanner`): the decoration a banner
/// of dye colour `color` (`DyeColor` serialized name) draws as.
pub fn banner(color: &str) -> &'static MapDecorationType {
    match color {
        "orange" => &ORANGE_BANNER,
        "magenta" => &MAGENTA_BANNER,
        "light_blue" => &LIGHT_BLUE_BANNER,
        "yellow" => &YELLOW_BANNER,
        "lime" => &LIME_BANNER,
        "pink" => &PINK_BANNER,
        "gray" => &GRAY_BANNER,
        "light_gray" => &LIGHT_GRAY_BANNER,
        "cyan" => &CYAN_BANNER,
        "purple" => &PURPLE_BANNER,
        "blue" => &BLUE_BANNER,
        "brown" => &BROWN_BANNER,
        "green" => &GREEN_BANNER,
        "red" => &RED_BANNER,
        "black" => &BLACK_BANNER,
        // `white`, and the lenient codec's fallback (`MapBanner`).
        _ => &WHITE_BANNER,
    }
}

/// `DyeColor` serialized names, in `DyeColor` ordinal order.
pub const DYE_COLORS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

/// `DyeColor.CODEC` leniency: an unknown name reads as white.
pub fn normalize_dye(color: &str) -> &'static str {
    DYE_COLORS.iter().copied().find(|c| *c == color).unwrap_or("white")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_the_26_3_entries_with_their_flags() {
        // `MapDecorationTypes` + the five 26.3 additions; ids from
        // `generated/reports/registries.json` (`minecraft:map_decoration_type`).
        assert!(FRAME.show_on_item_frame && FRAME.track_count);
        assert!(!PLAYER.show_on_item_frame && PLAYER.track_count);
        assert!(WOODLAND_MANSION.show_on_item_frame && !WOODLAND_MANSION.track_count);
        assert!(TRIAL_CHAMBERS.show_on_item_frame && !TRIAL_CHAMBERS.track_count);
        assert_eq!(registry_id(&WOODLAND_MANSION), 8);
        assert_eq!(registry_id(&TRIAL_CHAMBERS), 34);
        assert_eq!(registry_id(&ABANDONED_CAMP), 35);
        assert_eq!(registry_id(&OCEAN_RUIN_WARM), 39);
        assert_eq!(OCEAN_RUIN_WARM.asset, "warm_ocean_ruins");
        assert_eq!(ALL.len(), 40);
    }

    #[test]
    fn names_resolve_and_banners_map_by_dye() {
        assert_eq!(by_name("minecraft:jungle_temple"), Some(&JUNGLE_TEMPLE));
        // Registry names, not asset names: the mansion type is `minecraft:mansion`.
        assert_eq!(by_name("minecraft:mansion"), Some(&WOODLAND_MANSION));
        assert_eq!(by_name("minecraft:woodland_mansion"), None);
        assert_eq!(by_name("minecraft:nope"), None);
        assert_eq!(banner("light_blue"), &LIGHT_BLUE_BANNER);
        assert_eq!(banner("chartreuse"), &WHITE_BANNER, "unknown dye reads as white");
        assert_eq!(normalize_dye("chartreuse"), "white");
    }
}
