//! The WIT mirror vocabulary that the host and the guest-side ports both name:
//! the game-mode enum, the player snapshot, the effect, title, firework and
//! border specs, the fill ops, and the team and sidebar operations. This crate
//! holds value types only. The server serves the WIT surface in
//! `crates/plugin-host/wit`; the guest ports in `plugins/lib/minigame` implement
//! the `GameHost` trait over it.
//!
//! Positions use `mc_data::math::Vec3`/`BlockPos`; player names are the raw
//! profile names used for scoreboard-team entries.
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::text::Text;
use uuid::Uuid;

/// Player gamemode id — vanilla `GameType` ordinals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameMode {
    Survival,
    Creative,
    Adventure,
    Spectator,
}

/// A live player snapshot — what a minigame reads off `Player` per tick.
#[derive(Clone, Debug)]
pub struct PlayerSnapshot {
    pub uuid: Uuid,
    /// Profile name — scoreboard team entries, kill feed, stats keys.
    pub name: String,
    pub gamemode: GameMode,
    /// Feet position.
    pub pos: Vec3,
    pub health: f32,
    /// Absorption hearts (`Entity.absorptionAmount` — health_to_size reads
    /// `health + absorption`).
    pub absorption: f32,
    pub max_health: f32,
    pub food_level: i32,
    /// Currently selected hotbar index (`Inventory.selected`, 0..9).
    pub held_slot: i32,
    /// Main-hand stack — class-ability routing reads `custom_data` ids and
    /// enchant levels off it (wither sword, bane-of-arthropods checks).
    pub main_hand: Option<ItemStack>,
    /// Milliseconds ping (`HighPingReminder` >300 ms tip).
    pub ping_ms: i64,
    pub team: Option<String>,
    /// `player.isInWater()` (dolphin class / trident conditions).
    pub in_water: bool,
    /// Whether the player is currently in a duel (`DuelManager.isInDuel`) —
    /// the crate tracks this itself; the host mirrors it for snapshots.
    pub in_duel: bool,
    /// Host-permission holder (`meetups.host` — host tool + lobby drop rules).
    pub has_host_permission: bool,
    /// `meetups.staff` (afk-kick exempt, staff chat).
    pub is_staff: bool,
}

/// A potion effect application request (`PotionEffect` constructor args).
#[derive(Clone, Debug)]
pub struct EffectSpec {
    /// `minecraft:mob_effect` entry name (`strength`, `night_vision`, …).
    pub effect: String,
    /// Ticks; `-1` = infinite (`PotionEffect.INFINITE_DURATION`).
    pub duration_ticks: i32,
    pub amplifier: i32,
    pub ambient: bool,
    pub show_particles: bool,
    /// `PotionEffect.hasIcon()` (`MobEffectInstance`'s third flag).
    pub show_icon: bool,
}

/// Title times (`Title.Times`): fade-in / stay / fade-out, ticks.
#[derive(Clone, Debug)]
pub struct TitleSpec {
    pub title: Text,
    pub subtitle: Text,
    pub fade_in_ticks: i32,
    pub stay_ticks: i32,
    pub fade_out_ticks: i32,
}

/// `FireworkExplosion.Shape` (`FireworkExplosion`).
#[derive(Clone, Copy, Debug)]
#[repr(i32)]
pub enum FireworkShape {
    SmallBall = 0,
    LargeBall = 1,
    Star = 2,
    Creeper = 3,
    Burst = 4,
}

/// A rocket with one custom firework explosion, for victory/resolve effects.
#[derive(Clone, Debug)]
pub struct FireworkSpec {
    pub shape: FireworkShape,
    pub colors: Vec<i32>,
    pub fade_colors: Vec<i32>,
    pub trail: bool,
    pub flicker: bool,
    pub flight_duration: u8,
    pub lifetime_ticks: u16,
}

/// World border state (the `WorldBorder` fields the game sets).
#[derive(Clone, Copy, Debug)]
pub struct BorderSpec {
    pub center_x: f64,
    pub center_z: f64,
    /// Current diameter in blocks.
    pub size: f64,
    /// Damage per second per block outside (`damage-amount` ×1.5 = 0.3).
    pub damage_amount: f64,
    /// Safe-zone buffer in blocks (0 = damage starts at the wall).
    pub damage_buffer: f64,
    /// Red-vignette warning distance (5).
    pub warning_distance: i32,
    /// Warning time in ticks (`warning-seconds` × 20).
    pub warning_time_ticks: i32,
}

/// A block replacement inside the water-fill band (`ArenaPreparer.shouldReplace`
/// + `block.setType(fill, false)`). The host applies these without physics.
#[derive(Clone, Debug)]
pub struct FillOp {
    pub pos: BlockPos,
    pub state: BlockState,
}

/// Region for "clear dropped items" and duel-cell entity sweeps.
#[derive(Clone, Copy, Debug)]
pub struct BoundingBox {
    pub min: Vec3,
    pub max: Vec3,
}

/// `Team.OptionStatus` values the mode sets for the name tag
/// (`PlayerTeam.getNametagVisibility`, `TeamMananger.nameTagVisibility`
/// 2.3.96-B). `HideForOwnTeam` exists in vanilla but no mode
/// uses it, so it is not modelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NametagVisibility {
    /// `OptionStatus.ALWAYS` — the default.
    #[default]
    Always,
    /// `OptionStatus.NEVER` — Teams Reveal while the nicks are hidden.
    Never,
    /// `OptionStatus.FOR_OTHER_TEAMS` — Anonymous Deaths.
    ForOtherTeams,
}

/// Scoreboard-team mutation batch — the mode produces these; the host owns
/// the actual scoreboard object.
#[derive(Clone, Debug)]
pub enum TeamOp {
    /// `registerNewTeam` if absent + prefix/suffix/color/friendly-fire applied
    /// (`applyTeamIdentity` + `applyFriendlyFire`).
    Upsert {
        name: String,
        /// `§<legacy>[<LABEL>] ` prefix (legacy color code included).
        prefix: String,
        /// Named color (`NamedTextColor` — for the tablist row color).
        /// `Cow` so modes with dynamic palette colors (UHC's 32-entry RGB
        /// pool) can pass owned names without leaking.
        color: std::borrow::Cow<'static, str>,
        /// `allowFriendlyFire` — friendly-fire scenario flag.
        friendly_fire: bool,
        /// `getNametagVisibility()` — the floating name tag rule
        /// (`TeamMananger.syncTeam` carries it since 2.3.96-B).
        nametag: NametagVisibility,
    },
    /// `team.removeEntry`/`addEntry` by profile name.
    AddMember {
        team: String,
        entry: String,
    },
    RemoveMember {
        team: String,
        entry: String,
    },
    /// Remove every entry of a managed team (or the team entirely).
    Clear {
        name: String,
    },
}

/// Sidebar page — a `Sidebar`-equivalent batch (title + up to 15 lines).
#[derive(Clone, Debug)]
pub struct SidebarSpec {
    /// Objective name (`meetups_side` on the main scoreboard).
    pub objective: &'static str,
    pub title: Text,
    /// Lines top→bottom; each is a `Text` (blank number format server-side).
    pub lines: Vec<Text>,
}

/// One positional sidebar row — the left text plus an optional right-aligned
/// value that the host sends as the score's fixed number format
/// (`NumberFormat.fixed`, `UhcBoard.Line`, 2.3.109-B). The UHC board
/// needs this because the plain [`SidebarSpec`] carries one `Text` per line and
/// cannot express a second, independently styled column.
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarRow {
    /// Left-hand text (`Score.customName`).
    pub text: Text,
    /// Right-aligned value (`Score.numberFormat`), or `None` for the
    /// objective's blank format.
    pub value: Option<Text>,
}

/// A fixed-slot sidebar page: every slot is always present in `rows`, and a
/// `None` slot is an ABSENT row that the host removes (`Score.resetScore`)
/// instead of painting blank, so no entry ever changes its score
/// (`UhcBoard`, 2.3.117-B).
#[derive(Clone, Debug, PartialEq)]
pub struct SidebarLayout {
    /// Objective name (`uhc_score`).
    pub objective: &'static str,
    pub title: Text,
    /// Slots, top→bottom; index is the slot number.
    pub rows: Vec<Option<SidebarRow>>,
}

impl SidebarLayout {
    /// The row at `slot` (out of range reads as absent).
    pub fn row(&self, slot: usize) -> Option<&SidebarRow> {
        self.rows.get(slot).and_then(|r| r.as_ref())
    }
}

/// Diff state for [`SidebarLayout`] pages, kept per client: a client holds one
/// scoreboard, so a page is only meaningful against what that client already
/// shows. Mirrors `UhcBoard.applyLine` (2.3.109-B): each setter
/// only fires when the value actually changed, and an absent slot resets its
/// entry instead of painting blank.
///
/// Java hands every viewer the same `Scoreboard` object (`giveBoard` →
/// `player.setScoreboard`), so a client that joins late still receives the
/// whole board. Here the shared page is diffed once for every client that
/// shows it, and a client that does not (a joiner, or one leaving its
/// personal page) gets its own delta. The vanilla client throws on an `add`
/// for an objective it already has (`Scoreboard.addObjective`), so a client
/// is only ever sent `created_objective` from an empty state.
#[derive(Debug, Default)]
pub struct SidebarCache {
    /// The last shared page, `None` before the first one.
    shared: Option<CachedLayout>,
    /// Clients that show exactly `shared`.
    synced: std::collections::HashSet<Uuid>,
    /// Clients that show a personal page.
    personal: std::collections::HashMap<Uuid, CachedLayout>,
}

#[derive(Debug, Clone, Default)]
struct CachedLayout {
    objective: String,
    title: Option<Text>,
    rows: Vec<Option<SidebarRow>>,
}

impl CachedLayout {
    fn of(layout: &SidebarLayout) -> Self {
        CachedLayout {
            objective: layout.objective.to_string(),
            title: Some(layout.title.clone()),
            rows: layout.rows.clone(),
        }
    }
}

/// One score mutation the host must send for a [`SidebarLayout`] page.
#[derive(Debug, Clone, PartialEq)]
pub enum SidebarOp {
    /// `objective.resetScores(entry)` — the slot became absent.
    Reset { owner: String },
    /// `Score.customName` + `Score.numberFormat` + `Score.setScore`.
    Set {
        owner: String,
        score: i32,
        text: Text,
        value: Option<Text>,
    },
}

/// What a page changed: the objective definition (add/change/remove-and-add)
/// plus the row mutations. `None` from [`SidebarCache::diff`] means the page is
/// identical to the last one and the host must send nothing at all.
#[derive(Debug, Clone, Default)]
pub struct SidebarDelta {
    /// The objective was created (or re-created): `SetObjective::add` +
    /// `SetDisplayObjective` before the rows.
    pub created_objective: bool,
    /// The objective was replaced by a different name: remove the old one first.
    pub replaced_objective: Option<String>,
    /// `SetObjective::MS` change packet for a new display name.
    pub title_changed: bool,
    pub ops: Vec<SidebarOp>,
}

impl SidebarDelta {
    pub fn is_empty(&self) -> bool {
        !self.created_objective
            && self.replaced_objective.is_none()
            && !self.title_changed
            && self.ops.is_empty()
    }
}

/// The packets one shared page needs: `synced_delta` once for every client in
/// `synced` (they all showed the previous shared page, so one encoding serves
/// them all), and a delta of its own for each client in `others`.
#[derive(Debug, Default)]
pub struct SharedSidebarPlan {
    pub synced: Vec<Uuid>,
    pub synced_delta: Option<SidebarDelta>,
    pub others: Vec<(Uuid, SidebarDelta)>,
}

/// What a client showing `have` must receive to show `want`. `None` = nothing.
fn diff_layout(have: &CachedLayout, want: &CachedLayout) -> Option<SidebarDelta> {
    let mut delta = SidebarDelta::default();
    if have.objective != want.objective {
        if !have.objective.is_empty() {
            delta.replaced_objective = Some(have.objective.clone());
        }
        delta.created_objective = true;
    } else if have.title != want.title {
        delta.title_changed = true;
    }
    // A re-created objective starts with no scores on the client.
    let have_rows: &[Option<SidebarRow>] = if delta.created_objective {
        &[]
    } else {
        &have.rows
    };
    let count = want.rows.len().max(have_rows.len());
    for slot in 0..count {
        let wanted = want.rows.get(slot).and_then(|r| r.as_ref());
        let had = have_rows.get(slot).and_then(|r| r.as_ref());
        if wanted == had {
            continue;
        }
        let owner = format!("line_{slot}");
        match wanted {
            None => delta.ops.push(SidebarOp::Reset { owner }),
            Some(row) => delta.ops.push(SidebarOp::Set {
                owner,
                score: (want.rows.len() - 1 - slot) as i32,
                text: row.text.clone(),
                value: row.value.clone(),
            }),
        }
    }
    if delta.is_empty() { None } else { Some(delta) }
}

impl SidebarCache {
    /// A shared page: every client in `online` shows it afterwards.
    pub fn diff_shared(&mut self, online: &[Uuid], layout: &SidebarLayout) -> SharedSidebarPlan {
        let want = CachedLayout::of(layout);
        let empty = CachedLayout::default();
        let mut plan = SharedSidebarPlan {
            synced_delta: diff_layout(self.shared.as_ref().unwrap_or(&empty), &want),
            ..SharedSidebarPlan::default()
        };
        for &uuid in online {
            if self.synced.contains(&uuid) {
                plan.synced.push(uuid);
            } else if let Some(delta) =
                diff_layout(self.personal.get(&uuid).unwrap_or(&empty), &want)
            {
                plan.others.push((uuid, delta));
            }
        }
        self.personal.clear();
        self.synced.clear();
        self.synced.extend(online.iter().copied());
        self.shared = Some(want);
        plan
    }

    /// One client's personal page.
    pub fn diff_player(&mut self, player: Uuid, layout: &SidebarLayout) -> Option<SidebarDelta> {
        let have = match self.personal.remove(&player) {
            Some(page) => page,
            None if self.synced.remove(&player) => self.shared.clone().unwrap_or_default(),
            None => CachedLayout::default(),
        };
        let want = CachedLayout::of(layout);
        let delta = diff_layout(&have, &want);
        self.personal.insert(player, want);
        delta
    }

    /// A client that just joined has an empty scoreboard: it is sent the whole
    /// shared page (if there is one) and shows it from now on. A personal page
    /// from an earlier session is forgotten, so the next one goes out in full.
    /// Returns the objective name and title with the delta.
    pub fn join(&mut self, player: Uuid) -> Option<(String, Text, SidebarDelta)> {
        self.personal.remove(&player);
        self.synced.remove(&player);
        let shared = self.shared.as_ref()?;
        let delta = diff_layout(&CachedLayout::default(), shared)?;
        self.synced.insert(player);
        Some((
            shared.objective.clone(),
            shared.title.clone().unwrap_or_default(),
            delta,
        ))
    }
}

/// Tab-list header and footer (`TabManager` / `HeaderFooterAnimator`), already
/// placeholder-substituted and parsed.
#[derive(Clone, Debug, PartialEq)]
pub struct TabListSpec {
    pub header: Text,
    pub footer: Text,
}

/// Render type of the tab health column (`HealthDisplayType`: `HEALTH_BAR` →
/// `RenderType.HEARTS`, `NUMBERS` → `RenderType.INTEGER`;
/// `UhcGame.registerHealthObjectives`, 2.3.113-B).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HealthTabRender {
    /// `RenderType.HEARTS` — the hearts row (`HEALTH_BAR`).
    #[default]
    Hearts,
    /// `RenderType.INTEGER` — the numeric column (`NUMBERS`).
    Numbers,
}

/// Which health objectives are shown (`health-display.below-name` / `tab`,
/// `HealthDisplay.apply`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HealthDisplaySpec {
    pub below_name: bool,
    pub tab: bool,
    /// Tab column render type — `Hearts` unless the mode asks for `NUMBERS`.
    pub tab_render: HealthTabRender,
}

/// The UHC board's own `Criteria.HEALTH` objectives
/// (`UhcGame.registerHealthObjectives`, `UhcGame`): explicit
/// objective names (`hp` on the player list, `hp_belowname` below the name),
/// the tab column's render type and the `PLAYER_LIST_HEALTH_FORMAT` number
/// style. [`HealthDisplaySpec`] keeps the host's default names and an unstyled number
/// for every other mode, so a mode that names its own objectives uses this
/// instead of changing what Meetups sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthObjectivesSpec {
    pub below_name: bool,
    pub tab: bool,
    /// Below-name render type — `UhcGame.registerHealthObjectives` always
    /// renders `hp_belowname` as hearts (`Hearts`); Meetups keeps the integer
    /// render of its own objective.
    pub below_render: HealthTabRender,
    /// Tab column render type — `Hearts` unless the mode asks for `NUMBERS`.
    pub tab_render: HealthTabRender,
    /// Objective shown below the name (`hp_belowname`). Empty keeps the
    /// host's default name (`health_below`).
    pub below_objective: String,
    /// Objective shown on the player list (`hp`). Empty keeps the host's
    /// default name (`health_tab`).
    pub tab_objective: String,
    /// `NumberFormat.styled(Style.style(RED))` on the tab objective
    /// (`PLAYER_LIST_HEALTH_FORMAT`, `UhcGame`); the below-name
    /// objective never sets a number format.
    pub red_tab_number: bool,
}

impl Default for HealthObjectivesSpec {
    /// The host defaults: the Meetups objectives (integer below-name, hearts
    /// tab) with no names and no number format.
    fn default() -> Self {
        Self {
            below_name: false,
            tab: false,
            // `HEALTH_OBJECTIVES[0]` renders the below-name column integer.
            below_render: HealthTabRender::Numbers,
            tab_render: HealthTabRender::Hearts,
            below_objective: String::new(),
            tab_objective: String::new(),
            red_tab_number: false,
        }
    }
}

/// Which chat sink a message goes to.
#[derive(Clone, Copy, Debug)]
pub enum ChatScope {
    /// Broadcast to every online player (`ServerMessage.broadcast`).
    All,
    /// One player.
    Player(Uuid),
}

/// Item-spawn / entity-spawn requests for scenario world mutations —
/// the "spawnable" things the Java mode creates (`ArenaPreparer` fills use
/// `apply_fill`; block-level pedastal/chest/scenario writes use `set_block`).
#[derive(Clone, Debug)]
pub enum SpawnKind {
    /// `ExplosiveMinecart` (aerobombs) at a position.
    TntMinecart { pos: Vec3 },
    /// ArmorStand hologram: invisible, small, marker, no-gravity, named.
    Hologram { pos: Vec3, name: Text },
    /// Splash potion entity (armageddon `strong_harming` etc.) — `potion` is
    /// the `minecraft:potion` type name.
    SplashPotion { pos: Vec3, potion: String },
    /// Falling block (`dropItem=false`) — armageddon block rain and the
    /// Doomsday squid anchor. `cancel_drop` is `FallingBlock.setCancelDrop`:
    /// the entity is destroyed on landing instead of placing its block
    /// (`FallingBlockEntity`, 26.2 `.vanilla`). `world` names the
    /// target world like [`SpawnKind::Mob`] (`None` = the main world) — the
    /// Java `world.spawn(...)` is always called on a specific world.
    FallingBlock {
        pos: Vec3,
        block: String,
        cancel_drop: bool,
        world: Option<String>,
    },
    /// Projectile shot in a direction (witch fireball, …) — `velocity` is the
    /// launch vector.
    Projectile {
        kind: &'static str,
        pos: Vec3,
        velocity: Vec3,
    },
    /// An explosion (`world.createExplosion(power, setFire, breakBlocks)`).
    Explosion {
        pos: Vec3,
        power: f32,
        set_fire: bool,
        break_blocks: bool,
    },
    /// Dropped item entity at a position (`dropItemNaturally`).
    DroppedItem { pos: Vec3, stack: ItemStack },
    /// `place structure` — server-side jigsaw placement at a block
    /// position (`ArenaPreparer` normal-structure roll / special venues).
    Structure { id: String, pos: BlockPos },
    /// `world.spawn(location, <mob class>)` — a living mob
    /// (`PurgaScen` trap horses / zombie jefes,
    /// `VengefulSpiritScen` corpse spirits). `name` is the
    /// entity type name (`"minecraft:skeleton_horse"`);
    /// `world` names the target world (the death location's
    /// world), `None` for the main world.
    Mob {
        name: &'static str,
        pos: Vec3,
        world: Option<String>,
    },
    /// `world.spawn(location, ExperienceOrb.class, orb ->
    /// orb.setExperience(xp))` — an XP orb with an explicit value
    /// (`OreBlock` vein/ore drops).
    XpOrb { pos: Vec3, xp: i32 },
    /// `world.spawn(pos, OminousItemSpawner.class)` + `setItem(stack)` +
    /// `setSpawnItemAfterTicks(ticks)` (`InvokerItem.invokeItem`,
    /// `items/InvokerItem`) — the item shower that pops `stack`
    /// after `spawn_after_ticks`. `world` names the target world (`None` = the
    /// main world), like [`SpawnKind::Mob`].
    OminousItemSpawner {
        pos: Vec3,
        stack: ItemStack,
        spawn_after_ticks: i64,
        world: Option<String>,
    },
}

/// Every vanilla mob effect (`BuiltInRegistries.MOB_EFFECT`, 26.3), by
/// registry path — the default [`GameHost::clear_all_effects`] sweep.
pub const VANILLA_MOB_EFFECTS: [&str; 40] = [
    "speed",
    "slowness",
    "haste",
    "mining_fatigue",
    "strength",
    "instant_health",
    "instant_damage",
    "jump_boost",
    "nausea",
    "regeneration",
    "resistance",
    "fire_resistance",
    "water_breathing",
    "invisibility",
    "blindness",
    "night_vision",
    "hunger",
    "weakness",
    "poison",
    "wither",
    "health_boost",
    "absorption",
    "saturation",
    "glowing",
    "levitation",
    "luck",
    "unluck",
    "slow_falling",
    "conduit_power",
    "dolphins_grace",
    "bad_omen",
    "hero_of_the_village",
    "darkness",
    "trial_omen",
    "raid_omen",
    "wind_charged",
    "weaving",
    "oozing",
    "infested",
    "breath_of_the_nautilus",
];

/// Bukkit `World.Environment` — dimension identity of a loaded world.
/// Serde names match Bukkit (`NORMAL`, `NETHER`, `THE_END`, `CUSTOM`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Dimension {
    Normal,
    Nether,
    TheEnd,
    Custom,
}

impl Dimension {
    /// `World.getEnvironment().name()` (`"NORMAL"`, …) — persisted and
    /// log-feed text (`DimensionLogService.getDimensionText`).
    pub fn env_name(self) -> &'static str {
        match self {
            Dimension::Normal => "NORMAL",
            Dimension::Nether => "NETHER",
            Dimension::TheEnd => "THE_END",
            Dimension::Custom => "CUSTOM",
        }
    }
}

/// One loaded world — `(name, environment)` pair, mirroring what the
/// plugin reads off `Bukkit.getWorlds()`.
#[derive(Clone, Debug)]
pub struct WorldInfo {
    /// `World.getName()` (e.g. `"world"`, `"world_nether"`, `"uhcmundo_lobby"`).
    pub name: String,
    /// `World.getEnvironment()`.
    pub dimension: Dimension,
}

/// `World` weather snapshot — `hasStorm`/`isThundering`, the three duration
/// counters and the `advance_weather` gamerule
/// (`CustomWeatherScen.WeatherSnapshot`, `CustomWeatherScen`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WeatherState {
    pub storm: bool,
    pub thunder: bool,
    /// `getWeatherDuration()` — ticks until `setStorm` flips.
    pub weather_duration: i32,
    /// `getThunderDuration()` — ticks until `setThundering` flips.
    pub thunder_duration: i32,
    /// `getClearWeatherDuration()`.
    pub clear_weather_duration: i32,
    /// `getGameRuleValue(GameRules.ADVANCE_WEATHER)`.
    pub advance_weather: bool,
}

/// A world border's live state — `WorldBorder` fields the UHC services
/// read (`center`, `size`, damage buffer).
#[derive(Clone, Copy, Debug)]
pub struct WorldBorderSpec {
    pub center_x: f64,
    pub center_z: f64,
    /// Current diameter in blocks (`WorldBorder.getSize()` — animated: the
    /// in-flight interpolated size).
    pub size: f64,
    /// `border.setDamageBuffer` — UHC keeps this at 0.
    pub damage_buffer: f64,
    /// `border.setWarningDistance` — lobby/meetup configs change it.
    pub warning_distance: i32,
}

/// One animated border move — `WorldBorder.setSize(size, SECONDS, seconds)`.
/// The host interpolates `size` from the size at call time to `target_size`
/// over `seconds` of wall time.
#[derive(Clone, Copy, Debug)]
pub struct BorderMove {
    pub target_size: f64,
    pub seconds: u64,
    /// `setDamageBuffer` applied alongside (`worldPort.setBorderDamageBuffer(w, 0)`).
    pub damage_buffer: f64,
}

/// Bukkit `HeightMap` — which column height a `highest_block_y` query returns.
/// `WorldSurface` is Bukkit's default `getHighestBlockYAt(x, z)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeightMap {
    /// `HeightMap.WORLD_SURFACE` — highest block of any kind.
    WorldSurface,
    /// `HeightMap.MOTION_BLOCKING` — ignores plants/liquids.
    MotionBlocking,
    /// `HeightMap.OCEAN_FLOOR` — highest solid, fluids count as empty.
    OceanFloor,
}

/// `world.getBlockAt` result for a block query — state plus the properties
/// the ported services inspect (`isSolid`, `isPassable`, material name).
#[derive(Clone, Copy, Debug)]
pub struct BlockInfo {
    /// Registry id of the state (`"minecraft:bedrock"`).
    pub name: &'static str,
    /// `Block.isSolid` (`blocksMotion`-equivalent): full-collision block.
    pub solid: bool,
    /// `Block.isPassable` (`!isSolid && !isLiquid` — air, flowers, rails…).
    pub passable: bool,
    /// `Block.isLiquid` (water/lava).
    pub liquid: bool,
    /// `Material.LAVA` / `Material.FIRE` hazard flag used by `resolveSafeY`.
    pub lava_or_fire: bool,
    /// `Material.MAGMA_BLOCK` hazard flag (nether floor check).
    pub magma: bool,
    /// The state id itself (`Block.getId(state)`, the `data` of a
    /// `World.playEffect` level event such as `STEP_SOUND`).
    pub state: BlockState,
}

impl BlockInfo {
    /// Derive the flags from a block state (uses `mc-data`'s physics table).
    pub fn of(state: BlockState) -> Self {
        let name = state.block().name();
        let solid = state.is_face_sturdy(2) || !state.collision_shape().is_empty();
        let liquid = matches!(
            name,
            "minecraft:water" | "minecraft:lava" | "minecraft:bubble_column"
        );
        BlockInfo {
            name,
            solid,
            passable: !solid && !liquid,
            liquid,
            lava_or_fire: matches!(
                name,
                "minecraft:lava" | "minecraft:fire" | "minecraft:soul_fire"
            ),
            magma: name == "minecraft:magma_block",
            state,
        }
    }

    /// AIR for out-of-bounds/unloaded columns.
    pub const AIR: Self = BlockInfo {
        name: "minecraft:air",
        solid: false,
        passable: true,
        liquid: false,
        lava_or_fire: false,
        magma: false,
        state: BlockState::AIR,
    };
}

/// `level.getEntity(eid)` result for a `PlayerInteractEntityEvent`
/// — the entity's registry type name and physics-centre position
/// (`Entity.position()` minus the half-height). Carries exactly the
/// fields the scenario gates read; the server-side adapter builds it
/// from its own entity store.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityInfo {
    /// Entity type registry name (`"minecraft:end_crystal"`).
    pub type_name: String,
    /// Physics-centre position (`Kinematics` convention).
    pub pos: Vec3,
    /// Bukkit world name of the level the entity lives in (`Entity.getWorld().getName()`).
    pub world: String,
}

/// `Villager` summary for `VillagerNerf.reconcileVillager`
/// (`VillagerNerf`, 2.3.117-B): the identity of one loaded
/// villager, so the nerf can read its offers through
/// [`GameHost::villager_offers`] and write a reconciled list back with
/// [`GameHost::set_villager_offers`].
#[derive(Clone, Debug, PartialEq)]
pub struct VillagerInfo {
    /// `Villager.getEntityId()` — the handle the offer calls take.
    pub eid: i32,
    /// `Villager.getProfession()` — registry name (`"minecraft:librarian"`).
    pub profession: String,
    /// `Villager.getVillagerLevel()` (`1..=5`).
    pub level: i32,
}
