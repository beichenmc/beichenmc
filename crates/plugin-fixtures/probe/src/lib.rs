//! probe — test fixture exercising the `world`/`entity` host interfaces.
//! Used by plugin-host tests and the plugin API e2e bot; never deploy.
//!
//! `/probe <sub> …` (player or console) replies with one-line
//! `<key>=<value>` diagnostics so tests can assert bridge behaviour:
//! `get`, `set`, `spawn`, `mount`, `dismount`, `pose`, `remove`, `whoami`,
//! `file`.
//! Malformed ids parse as 0 and missing arguments fall back to the usage
//! line; the guest never panics. `set` followed by `get` in the same call
//! returns the new state (immediate host effect).

mod bindings;

use bindings::beichenmc::plugin::clock;
use bindings::beichenmc::plugin::commands::{self, CommandSender, SenderKind};
use bindings::beichenmc::plugin::entity;
use bindings::beichenmc::plugin::events::{self, Event, EventKind, GuiKind, Hand, InteractAction};
use bindings::beichenmc::plugin::inventory;
use bindings::beichenmc::plugin::dialogs;
use bindings::beichenmc::plugin::recipes;
use bindings::beichenmc::plugin::gui;
use bindings::beichenmc::plugin::server;
use bindings::beichenmc::plugin::scoreboard::{self, SidebarValueLine, SidebarValueSpec};
use bindings::beichenmc::plugin::types::{
    AttributeModifier, AttributeOperation, BlockPos, ChatTarget, Difficulty, Flight, GuiItem,
    Location, Priority, SoundSource, SpawnKind, Vec3, WeatherState, WorldId,
};
use bindings::beichenmc::plugin::types::{ChatVisibility, MainHand, ParticleStatus};

/// A `display-spec` with every property unset: the base the display probes edit.
fn blank_spec(content: Option<entity::DisplayContent>) -> entity::DisplaySpec {
    entity::DisplaySpec {
        content,
        transform: None,
        billboard: None,
        brightness: None,
        view_range: None,
        shadow_radius: None,
        shadow_strength: None,
        width: None,
        height: None,
        glow_color: None,
        teleport_duration: None,
        interpolation_delay: None,
        interpolation_duration: None,
    }
}

fn billboard_name(b: Option<entity::Billboard>) -> &'static str {
    match b {
        Some(entity::Billboard::Fixed) => "fixed",
        Some(entity::Billboard::Vertical) => "vertical",
        Some(entity::Billboard::Horizontal) => "horizontal",
        Some(entity::Billboard::Center) => "center",
        None => "none",
    }
}

use bindings::beichenmc::plugin::types::{BoundingBox, EffectSpec};
use bindings::beichenmc::plugin::world;
use bindings::beichenmc::plugin::player;
use bindings::beichenmc::plugin::scheduler;
use bindings::beichenmc::plugin::spectator;
use bindings::beichenmc::plugin::egress;
use bindings::beichenmc::plugin::storage;
use bindings::beichenmc::plugin::types::ParticleData;
use bindings::Guest;

const USAGE: &str = "usage: /probe get|set|spawn|mount|dismount|pose|remove|whoami|slow|border|particle|recipe|level|typed|item|attr|equip|dialog|dialogshapes|mm|worlds|spawnloc|height|time|weather|difficulty|heightmap|pin|unpin|tp|where|vel|fall|absorb|flight|stat|sneak|played|cursor|cursorset|cursorclear|count|attrmod|attrrm|cooldown|guifree|guiopen|guiinfo|teamgui|teamitems|sidebarvals|particleto|soundin|entnew|spawnin|moveborder|gamerule|levelevent|dustparticle|dustparticleto|personalsidebar|resetattr|entcount|villager|rename|equipbody|natural|hat|text|fire|enchant|chestnamed|fallnodrop|offers|deathdrops|r7x|interact|bundlelevel|held|respawn|chatprefix|teamchat|debugtick|storageset|storagekeys|file|snapshot|snapshots|rmsnapshot|restore|resetfiles|http|unload";

fn target(sender: &CommandSender) -> ChatTarget {
    if sender.kind == SenderKind::Console {
        ChatTarget::Console
    } else {
        ChatTarget::Player(
            sender
                .player
                .clone()
                .unwrap_or_else(|| sender.name.clone()),
        )
    }
}

fn reply(sender: &CommandSender, line: &str) {
    server::send_chat(&target(sender), &beichen_plugin_fmt::legacy_to_json(line));
}

/// A dialog shape's common fields: a title, a plain body, inputs and the
/// after-action; pause and Escape keep their defaults.
fn common(
    title: &str,
    body: Vec<dialogs::DialogBody>,
    inputs: Vec<dialogs::DialogInput>,
    after: dialogs::AfterAction,
) -> dialogs::DialogCommon {
    dialogs::DialogCommon {
        title: beichen_plugin_fmt::legacy_to_json(title),
        external_title: None,
        can_close_with_escape: true,
        pause: true,
        after_action: after,
        body,
        inputs,
    }
}

/// One plain paragraph of a dialog body.
fn plain(text: &str) -> dialogs::DialogBody {
    dialogs::DialogBody::Plain(dialogs::PlainMessage {
        contents: beichen_plugin_fmt::legacy_to_json(text),
        width: 200,
    })
}

/// A dialog button: its label, width and action (none = no click packet).
fn button(label: &str, width: i32, action: Option<dialogs::DialogAction>) -> dialogs::DialogButton {
    dialogs::DialogButton {
        label: beichen_plugin_fmt::legacy_to_json(label),
        width,
        tooltip: None,
        action,
    }
}

/// A custom click with the given action id.
fn custom(id: &str) -> dialogs::DialogAction {
    dialogs::DialogAction::Custom(id.to_string())
}

/// Missing/malformed i32 argument → 0 (never panics).
fn i32_arg(args: &[String], index: usize) -> i32 {
    args.get(index).map(|s| s.parse().unwrap_or(0)).unwrap_or(0)
}

/// Missing/malformed f64 argument → 0.0 (never panics).
fn f64_arg(args: &[String], index: usize) -> f64 {
    args.get(index).and_then(|s| s.parse().ok()).unwrap_or(0.0)
}

/// The `http deliver <policy>` arm's six numbers: `max-attempts,
/// on-rate-limit, on-server-error, backoff-ms, max-retry-wait-ms,
/// max-total-wait-ms`, plus the request timeout (15 s, the compiled
/// integrations' bound). Anything missing or malformed is a usage refusal,
/// so the guest never panics on a test driver's typo.
struct HttpPolicy {
    wit: egress::HttpRetry,
    timeout_secs: u32,
}

fn http_policy(arg: Option<&str>) -> Result<HttpPolicy, String> {
    let fields: Vec<&str> = arg.unwrap_or("").split(',').collect();
    if fields.len() != 6 {
        return Err(
            "usage: http deliver <max-attempts>,<on-rate-limit>,<on-server-error>,\
             <backoff-ms>,<max-retry-wait-ms>,<max-total-wait-ms> <url…>"
                .to_string(),
        );
    }
    let num = |i: usize| fields[i].trim().parse::<u32>();
    Ok(HttpPolicy {
        wit: egress::HttpRetry {
            max_attempts: num(0).map_err(|e| format!("max-attempts: {e}"))?,
            on_rate_limit: bool_arg(fields[1], "on-rate-limit")?,
            on_server_error: bool_arg(fields[2], "on-server-error")?,
            backoff_ms: num(3).map_err(|e| format!("backoff-ms: {e}"))?,
            max_retry_wait_ms: num(4).map_err(|e| format!("max-retry-wait-ms: {e}"))?,
            max_total_wait_ms: num(5).map_err(|e| format!("max-total-wait-ms: {e}"))?,
        },
        timeout_secs: 15,
    })
}

fn bool_arg(field: &str, name: &str) -> Result<bool, String> {
    match field.trim() {
        "0" => Ok(false),
        "1" => Ok(true),
        other => Err(format!("{name}: expected 0 or 1, got {other:?}")),
    }
}

/// `server.env-var <name>`: the value the host's allow-list answers, or
/// `none` for a name outside it (the real host warns once per plugin and
/// name; the testkit cannot set process variables per plugin).
fn env_probe(sender: &CommandSender, name: &str) {
    let value = server::env_var(name);
    reply(
        sender,
        &format!("env={name}={}", value.unwrap_or_else(|| "none".to_string())),
    );
}

fn pos(args: &[String], at: usize) -> BlockPos {
    BlockPos {
        x: i32_arg(args, at),
        y: i32_arg(args, at + 1),
        z: i32_arg(args, at + 2),
    }
}

fn world_id(args: &[String], at: usize) -> WorldId {
    args.get(at).cloned().unwrap_or_default()
}

/// R94: what the last `gui-click`/`menu-close` carried — the GUI kind, the
/// item count and the first item's slot (`-1` when the grid was empty).
#[derive(Clone)]
struct GuiSeen {
    kind: &'static str,
    items: usize,
    first_slot: i32,
}

/// The wire name of a `gui-kind`.
fn gui_kind_name(kind: GuiKind) -> &'static str {
    match kind {
        GuiKind::Other => "other",
        GuiKind::Simple => "simple",
        GuiKind::Free => "free",
        GuiKind::TeamInventory => "team-inventory",
    }
}

/// The wire name of an `interact-action` (the Bukkit `Action` the event
/// carries), read back by `probe interact`.
fn interact_action_name(action: InteractAction) -> &'static str {
    match action {
        InteractAction::LeftClickBlock => "left-click-block",
        InteractAction::RightClickBlock => "right-click-block",
        InteractAction::LeftClickAir => "left-click-air",
        InteractAction::RightClickAir => "right-click-air",
        InteractAction::Physical => "physical",
    }
}

/// Lowercase hex of an encoded `item-stack` (empty string = the empty hand).
fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// [`hex`] in reverse: the `item-stack` wire bytes a test hands to
/// `probe invclickcursor`. `None` on an odd length or a non-hex byte.
fn unhex(text: &str) -> Option<Vec<u8>> {
    let raw = text.as_bytes();
    if raw.len() % 2 != 0 {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    raw.chunks_exact(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
}

/// Record a `gui-click`/`menu-close` event's kind, item count and first slot.
fn remember_gui(
    slot: &'static std::thread::LocalKey<std::cell::RefCell<Option<GuiSeen>>>,
    kind: GuiKind,
    items: &[GuiItem],
) {
    slot.with(|c| {
        *c.borrow_mut() = Some(GuiSeen {
            kind: gui_kind_name(kind),
            items: items.len(),
            first_slot: items.first().map(|i| i.slot).unwrap_or(-1),
        });
    });
}

thread_local! {
    /// `probe deathdrops …` arms the `entity-death` rewrite in `on_event`: one of the `DEATH_*` modes.
    static DEATH_MODE: std::cell::Cell<u8> = const { std::cell::Cell::new(DEATH_OFF) };
    /// R80/R81 (WIT-D2): what the last `entity-damage` / `player-death` record
    /// carried — `(direct entity type, death message)`, read back by
    /// `probe r7x`. Empty strings mean "the record carried none".
    static LAST_R7X: std::cell::RefCell<(String, String)> =
        const { std::cell::RefCell::new((String::new(), String::new())) };
    /// `entity-damage`: `victim=<entity-ref> amount=<f32>` of the last record the guest received,
    /// read back by `probe lastdamage`. Empty until the first record.
    static LAST_DAMAGE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static RECEIPTS: std::cell::Cell<(u32, f32, f32)> = const { std::cell::Cell::new((0, 0.0, 0.0)) };
    /// `resource-pack-status` the guest last received, read back by `probe rpstatus`.
    static LAST_RP_STATUS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// `plugin-message` records the guest received: `(count, last record)`, read back by `probe pmlast`.
    static PLUGIN_MESSAGES: std::cell::RefCell<(u32, String)> = const { std::cell::RefCell::new((0, String::new())) };
    /// R94: the last `gui-click` / `menu-close` record the guest received,
    /// read back by `probe guiinfo`.
    static LAST_GUI_CLICK: std::cell::RefCell<Option<GuiSeen>> =
        const { std::cell::RefCell::new(None) };
    static LAST_MENU_CLOSE: std::cell::RefCell<Option<GuiSeen>> =
        const { std::cell::RefCell::new(None) };
    /// R103 (API 0.8.0): the last `projectile-launch` record, `projectile=<eid> shooter=<uuid>
    /// kind=<type>`, read back by `probe projlaunch`.
    static LAST_LAUNCH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// `player-interact`: `action=… hand=… item=<hex>` for the last record the
    /// guest received, read back by `probe interact`. The host builds the
    /// record, so a bridge that drops or mislabels the hand fails here.
    static LAST_INTERACT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Arm one real host removal for the shutdown-context regression.
    static REMOVE_ON_DISABLE: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
    static REMOVALS: std::cell::RefCell<Vec<(i32, events::EntityRemoveCause)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static DRAG_CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DRAGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// `container-open` records (`<opener> <container> <candidates>`), read back by `probe containers`.
    static CONTAINER_OPENS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// `inventory-changed` records (`<player> <slot>:<after-length>,…`), read back by `probe invchanges`.
    static INVENTORY_CHANGES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// `probe narrow on`: keep only the opener in each `container-open` audience (the host applies the narrowing).
    static NARROW_OPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `probe craftgui on`: the `on-craft-item` handler opens a free GUI of its own, the
    /// regression for the host writing the craft result into the replacement menu.
    static CRAFT_GUI: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `probe invclickclear on`: clear `InventoryClickEvent.current` so the
    /// host must write the plugin's `None` back to the clicked slot.
    static INV_CLICK_CLEAR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Last `InventoryClickEvent.current` before `invclickclear` rewrites it,
    /// read back by `probe invclickclear` with no mode argument.
    static LAST_INV_CLICK: std::cell::RefCell<String> =
        const { std::cell::RefCell::new(String::new()) };
    /// `probe invclickcount <n>`: rewrite the clicked stack's count — the
    /// `setCurrentItem` a mode such as `MaceEnchantNerf` performs on a take
    /// that still consumes its inputs.
    static INV_CLICK_COUNT: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
    /// `probe invclickcursor <hex>`: a one-shot `setCursor` rewrite; the next
    /// `InventoryClickEvent` carries these `item-stack` wire bytes as the
    /// cursor.
    static INV_CLICK_CURSOR: std::cell::RefCell<Option<Vec<u8>>> =
        const { std::cell::RefCell::new(None) };
    static ENTITY_CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ENTITY_ACTIONS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static IMPACTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// `probe kickarm <join|move|task|off> <player>`: one guest kick from the
    /// named lifecycle site, plus the task id while a scheduled kick is pending.
    static KICK_MODE: std::cell::Cell<u8> = const { std::cell::Cell::new(KICK_OFF) };
    static KICK_TARGET: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static KICK_TASK: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// Kick attempts and delivered quit events, read back by `probe kicklog`.
    static KICK_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static QUIT_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}
const KICK_OFF: u8 = 0;
const KICK_JOIN: u8 = 1;
const KICK_MOVE: u8 = 2;
const KICK_TASK_MODE: u8 = 3;

/// Arm one kick, replacing any pending scheduled kick.
fn arm_kick(mode: u8, target: String) {
    if let Some(task) = KICK_TASK.replace(None) {
        scheduler::cancel_task(task);
    }
    KICK_TARGET.with(|t| *t.borrow_mut() = target);
    KICK_MODE.set(mode);
    if mode == KICK_TASK_MODE {
        KICK_TASK.set(Some(scheduler::run_task_later(1)));
    }
}

/// Kick only the armed player. Clear the arm before the host call: the terminal
/// disconnect may re-enter this guest with `PlayerQuit` after the socket closes.
fn kick_if_armed(player: &str, mode: u8, site: &str) {
    if KICK_MODE.get() != mode {
        return;
    }
    let target = KICK_TARGET.with(|t| t.borrow().clone());
    if target != player {
        return;
    }
    KICK_MODE.set(KICK_OFF);
    let reason = beichen_plugin_fmt::legacy_to_json("probe kick");
    player::kick(player, &reason);
    // The kick must not remove the player inside this guest call. A socket-only
    // disconnect leaves the record present until `Disconnected` is pumped.
    let online_after = server::get_player_info(player).is_some();
    KICK_LOG.with(|log| log.borrow_mut().push(format!("{site}:{player}:online_after={online_after}")));
}

fn kick_log() -> String {
    let kicks = KICK_LOG.with(|log| log.borrow().join(","));
    let quits = QUIT_LOG.with(|log| log.borrow().join(","));
    format!("kicks={kicks} quits={quits}")
}
const DEATH_OFF: u8 = 0;
const DEATH_REPLACE: u8 = 1;
const DEATH_NO_XP: u8 = 2;

struct Probe;

impl Guest for Probe {
    fn on_enable() {
        events::register(EventKind::AsyncChat, Priority::Normal, false);
        // `probe kickarm` exercises kicks while the host has `Server.game`
        // taken out for this guest call.
        events::register(EventKind::PlayerJoin, Priority::Normal, false);
        events::register(EventKind::PlayerQuit, Priority::Normal, false);
        events::register(EventKind::PlayerMove, Priority::Normal, false);
        events::register(EventKind::EntityDeath, Priority::Normal, false);
        // R80/R81: record what the damage and death records carry so
        // `probe r7x` can report them.
        events::register(EventKind::EntityDamage, Priority::Normal, false);
        events::register(EventKind::PlayerDeath, Priority::Normal, false);
        // `player-interact`: record action/hand/item so `probe interact`
        // reports what `plugins/bridge.rs` built (the hand is the packet's).
        events::register(EventKind::PlayerInteract, Priority::Normal, false);
        // `resource-pack-status` (`probe rpstatus` reads the last one).
        events::register(EventKind::ResourcePackStatus, Priority::Normal, false);
        // `plugin-message` (`probe pmlast` reads the last one). Channels are registered with `probe pmreg`.
        events::register(EventKind::PluginMessage, Priority::Normal, false);
        // The 0.6.0 kinds: `on_event` echoes every record unchanged, so a
        // host round trip proves the record survives encode and decode.
        for kind in [
            EventKind::PotionEffect,
            EventKind::CraftItem,
            EventKind::PrepareItemCraft,
            EventKind::ItemHeld,
            EventKind::PickupItem,
            EventKind::DropItem,
            EventKind::LeavesDecay,
            EventKind::ItemSpawn,
            EventKind::DimensionChange,
            EventKind::Attack,
            EventKind::EnchantItem,
            EventKind::PrepareAnvil,
            EventKind::RegainHealth,
            EventKind::FoodLevelChange,
            EventKind::Explode,
            EventKind::PotionSplash,
            EventKind::ItemDamage,
            EventKind::BlockDropItem,
            EventKind::Advancement,
            EventKind::VillagerInteract,
            EventKind::Trade,
            EventKind::Sneak,
            EventKind::GameModeChange,
            EventKind::EntityInteract,
            EventKind::Fish,
            EventKind::WeatherChange,
            EventKind::WorldLoad,
            EventKind::PortalCreate,
            EventKind::HopperPickup,
            EventKind::InventoryClick,
            EventKind::InventoryDrag,
            EventKind::BlockBreakExp,
            EventKind::VillagerAcquireTrade,
            EventKind::SpectateStart,
            // R78/R79 (WIT-D2): the combat seams, the fireball pair and the
            // menu close.
            EventKind::HotbarPacket,
            EventKind::ClientTickEnd,
            EventKind::AttackPacket,
            EventKind::AppliedSlotChange,
            EventKind::PvpHit,
            EventKind::ShieldDisarm,
            EventKind::MeleeHit,
            EventKind::FireballHit,
            EventKind::ExplosionPrime,
            EventKind::MenuClose,
            EventKind::PlayerLeashEntity,
            EventKind::EntityMount,
            EventKind::EntityPickupItem,
            EventKind::EntityDropItem,
            EventKind::ProjectileImpact,
            EventKind::ProjectileLaunch,
            EventKind::EntityRemove,
            EventKind::ContainerOpen,
            EventKind::InventoryChanged,
            // R94: `probe guiinfo` reads back the last click's kind and grid.
            EventKind::GuiClick,
        ] {
            events::register(kind, Priority::Normal, false);
        }
    }

    fn on_disable() {
        if let Some(entity) = REMOVE_ON_DISABLE.with(|id| id.take()) {
            entity::remove(entity);
        }
    }

    fn on_event(_handler: u32, event: Event) -> Event {
        // `entity-death` while armed: `replace` swaps the list for three diamonds, `xp` zeroes
        // `dropped-experience` (`setDroppedExp(0)`). Every other record echoes unchanged.
        match event {
            Event::PlayerJoin(e) => {
                kick_if_armed(&e.player, KICK_JOIN, "join");
                Event::PlayerJoin(e)
            }
            Event::PlayerMove(e) => {
                kick_if_armed(&e.player, KICK_MOVE, "move");
                Event::PlayerMove(e)
            }
            Event::PlayerQuit(e) => {
                QUIT_LOG.with(|log| log.borrow_mut().push(e.player.clone()));
                Event::PlayerQuit(e)
            }
            // R80: the direct entity's registry type, read through the host.
            Event::EntityDamage(e) => {
                let direct = e
                    .direct
                    .and_then(entity::get_entity_info)
                    .map(|i| i.kind)
                    .unwrap_or_default();
                LAST_R7X.with(|c| c.borrow_mut().0 = direct);
                LAST_DAMAGE.with(|c| *c.borrow_mut() = format!("victim={:?} amount={}", e.victim, e.amount));
                Event::EntityDamage(e)
            }
            // R81: the vanilla death message the record carries.
            Event::PlayerDeath(e) => {
                let message = e.death_message.clone().unwrap_or_default();
                LAST_R7X.with(|c| c.borrow_mut().1 = message);
                Event::PlayerDeath(e)
            }
            Event::EntityDeath(mut e) => {
                match DEATH_MODE.with(|m| m.get()) {
                    DEATH_REPLACE => {
                        if let Some(stack) = inventory::make_item("minecraft:diamond", 3) {
                            e.drops = vec![stack];
                        }
                    }
                    DEATH_NO_XP => e.dropped_experience = 0,
                    _ => {}
                }
                Event::EntityDeath(e)
            }
            // `craft-item` while armed: open a GUI of our own from inside the handler. The host must
            // not write the craft result into it (`craft_item_gate`'s still-active guard).
            Event::CraftItem(e) => {
                if CRAFT_GUI.with(|c| c.get()) {
                    gui::open_free(
                        &e.player,
                        &beichen_plugin_fmt::legacy_to_json("Craft"),
                        6,
                        &[],
                    );
                }
                Event::CraftItem(e)
            }
            Event::InventoryClick(mut e) => {
                let seen = format!(
                    "slot={},current={}",
                    e.slot,
                    e.current
                        .as_deref()
                        .map(|bytes| format!("some:{}", hex(bytes)))
                        .unwrap_or_else(|| "empty".to_string())
                );
                LAST_INV_CLICK.with(|last| *last.borrow_mut() = seen);
                if INV_CLICK_CLEAR.with(|c| c.get()) {
                    e.current = None;
                }
                // `setCurrentItem` with another count: the `item-stack` bytes
                // open with the count VarInt, a single byte below 0x80.
                if let Some(count) = INV_CLICK_COUNT.with(|c| c.get()) {
                    if let Some(first) = e.current.as_mut().and_then(|bytes| bytes.first_mut()) {
                        if *first < 0x80 {
                            *first = count;
                        }
                    }
                }
                // `setCursor`: one-shot, so the rewrite cannot leak into the
                // clicks that follow.
                if let Some(cursor) = INV_CLICK_CURSOR.with(|c| c.borrow_mut().take()) {
                    e.cursor = Some(cursor);
                }
                Event::InventoryClick(e)
            }
            // R94: the GUI kind and grid the event carries, read back by `probe guiinfo`.
            Event::GuiClick(e) => {
                remember_gui(&LAST_GUI_CLICK, e.kind, &e.items);
                Event::GuiClick(e)
            }
            Event::MenuClose(e) => {
                remember_gui(&LAST_MENU_CLOSE, e.kind, &e.items);
                Event::MenuClose(e)
            }
            Event::ProjectileImpact(e) => {
                let before = entity::get_entity_info(e.projectile).is_some();
                IMPACTS.with(|r| r.borrow_mut().push(format!(
                    "projectile={} shooter={:?} entity={:?} block={:?} before={before}",
                    e.projectile, e.shooter, e.hit_entity, e.hit_block.map(|b| (b.x, b.y, b.z)),
                )));
                Event::ProjectileImpact(e)
            }
            Event::PlayerLeashEntity(mut e) => {
                ENTITY_ACTIONS.with(|r| r.borrow_mut().push(format!("leash:{}", e.entity)));
                e.cancelled = ENTITY_CANCEL.with(|c| c.get());
                Event::PlayerLeashEntity(e)
            }
            Event::EntityMount(mut e) => {
                let before = entity::get_entity_info(e.entity).is_some_and(|i| i.vehicle != Some(e.vehicle));
                ENTITY_ACTIONS.with(|r| r.borrow_mut().push(format!("mount:{}:before={before}", e.entity)));
                e.cancelled = ENTITY_CANCEL.with(|c| c.get());
                Event::EntityMount(e)
            }
            Event::EntityPickupItem(mut e) => {
                let before = entity::get_entity_info(e.item).is_some();
                ENTITY_ACTIONS.with(|r| r.borrow_mut().push(format!("pickup:{}:before={before}", e.entity)));
                e.cancelled = ENTITY_CANCEL.with(|c| c.get());
                Event::EntityPickupItem(e)
            }
            Event::EntityDropItem(mut e) => {
                ENTITY_ACTIONS.with(|r| r.borrow_mut().push(format!("drop:{}", e.entity)));
                e.cancelled = ENTITY_CANCEL.with(|c| c.get());
                Event::EntityDropItem(e)
            }
            Event::InventoryDrag(mut e) => {
                let slots_untouched = e.new_items.iter().all(|(slot, new)| {
                    inventory::get_item(&e.player, *slot as u32) != Some(new.clone())
                });
                DRAGS.with(|r| r.borrow_mut().push(format!(
                    "slots={} before={slots_untouched}", e.new_items.len(),
                )));
                e.cancelled = DRAG_CANCEL.with(|c| c.get());
                Event::InventoryDrag(e)
            }
            Event::EntityRemove(e) => {
                REMOVALS.with(|r| r.borrow_mut().push((e.entity, e.cause)));
                Event::EntityRemove(e)
            }
            Event::ProjectileLaunch(e) => {
                LAST_LAUNCH.with(|c| {
                    *c.borrow_mut() = format!("projectile={} shooter={} kind={}", e.projectile, e.shooter, e.kind)
                });
                Event::ProjectileLaunch(e)
            }
            // `player-interact`: remember the action, the interacting hand and
            // the encoded item, read back by `probe interact`.
            Event::PlayerInteract(e) => {
                let hand = match e.hand {
                    Some(Hand::MainHand) => "main",
                    Some(Hand::OffHand) => "off",
                    None => "none",
                };
                LAST_INTERACT.with(|c| {
                    *c.borrow_mut() = format!(
                        "action={} hand={} item={}",
                        interact_action_name(e.action),
                        hand,
                        e.item.as_deref().map(hex).unwrap_or_default(),
                    );
                });
                Event::PlayerInteract(e)
            }
            // `container-open`: the opener, container and candidate audience, read back by `probe containers`.
            // `probe narrow on` answers with the opener alone: the narrowing the host applies to the lid,
            // sound and block event of that open.
            Event::ContainerOpen(mut e) => {
                CONTAINER_OPENS.with(|c| {
                    c.borrow_mut().push(format!("{} {} {}", e.opener, e.container, e.viewers.len()))
                });
                if NARROW_OPEN.with(|c| c.get()) {
                    let opener = e.opener.clone();
                    e.viewers.retain(|v| *v == opener);
                }
                Event::ContainerOpen(e)
            }
            // `inventory-changed`: one record per player per tick, `slot:after-length` per changed slot.
            Event::InventoryChanged(e) => {
                let slots = e
                    .changes
                    .iter()
                    .map(|c| format!("{}:{}", c.slot, c.after.len()))
                    .collect::<Vec<_>>()
                    .join(",");
                INVENTORY_CHANGES.with(|c| c.borrow_mut().push(format!("{} {}", e.player, slots)));
                Event::InventoryChanged(e)
            }
            Event::ResourcePackStatus(e) => {
                LAST_RP_STATUS.with(|c| *c.borrow_mut() = format!("player={} id={} status={:?}", e.player, e.id, e.status));
                Event::ResourcePackStatus(e)
            }
            Event::PluginMessage(e) => {
                PLUGIN_MESSAGES.with(|c| {
                    let mut c = c.borrow_mut();
                    c.0 += 1;
                    c.1 = format!("player={} channel={} data={}", e.player, e.channel, hex(&e.data));
                });
                Event::PluginMessage(e)
            }
            other => other,
        }
    }

    fn on_command(sender: CommandSender, label: String, args: Vec<String>) -> bool {
        // The typed tree (S8): the client parsed `player int greedy`, and the
        // guest sees the same tokens the greedy form would have delivered.
        if label.eq_ignore_ascii_case("probetyped") {
            reply(&sender, &format!("typed nargs={} args={}", args.len(), args.join("|")));
            return true;
        }
        if !label.eq_ignore_ascii_case("probe") {
            return false;
        }
        match args.first().map(String::as_str).unwrap_or("") {
            "get" => match args.get(1) {
                Some(world_name) => reply(
                    &sender,
                    &format!("block={}", world::get_block(world_name, pos(&args, 2))),
                ),
                None => reply(&sender, USAGE),
            },
            "set" => {
                if args.len() >= 6 {
                    let ok = world::set_block(
                        &world_id(&args, 1),
                        pos(&args, 2),
                        &args[5..].join(" "),
                    );
                    reply(&sender, &format!("set={ok}"));
                } else {
                    reply(&sender, USAGE);
                }
            }
            // set + get inside one on-command call: the read must see the
            // write (immediate host effect).
            "setget" => {
                if args.len() >= 6 {
                    let ok = world::set_block(
                        &world_id(&args, 1),
                        pos(&args, 2),
                        &args[5..].join(" "),
                    );
                    let now = world::get_block(&world_id(&args, 1), pos(&args, 2));
                    reply(&sender, &format!("set={ok} block={now}"));
                } else {
                    reply(&sender, USAGE);
                }
            }
            "spawn" => {
                let type_name = args.get(1).cloned().unwrap_or_default();
                let kind = SpawnKind::Mob((
                    type_name,
                    Vec3 {
                        x: 0.0,
                        y: 64.0,
                        z: 0.0,
                    },
                    Some("minecraft:overworld".to_string()),
                ));
                entity::spawn(&kind);
                reply(&sender, "spawned");
            }
            "summon" => {
                let type_name = args.get(1).cloned().unwrap_or_default();
                match entity::summon(
                    "minecraft:overworld",
                    &type_name,
                    Vec3 {
                        x: 0.0,
                        y: 64.0,
                        z: 0.0,
                    },
                ) {
                    Some(eid) => reply(&sender, &format!("spawn={eid}")),
                    None => reply(&sender, "spawn=none"),
                }
            }
            "mount" => {
                let ok = entity::mount(i32_arg(&args, 1), i32_arg(&args, 2));
                reply(&sender, &format!("mount={ok}"));
            }
            "dismount" => {
                entity::dismount(i32_arg(&args, 1));
                reply(&sender, "dismounted");
            }
            "pose" => {
                entity::set_pose(
                    i32_arg(&args, 1),
                    args.get(2).map(String::as_str).unwrap_or(""),
                );
                reply(&sender, "posed");
            }
            "remove" => {
                entity::remove(i32_arg(&args, 1));
                reply(&sender, "removed");
            }
            "whoami" => match server::get_player_info(&sender.name) {
                Some(info) => reply(&sender, &format!("eid={}", info.eid)),
                None => reply(&sender, "eid=none"),
            },
            // `world.get-world-border` — the full geometry record, so the
            // test asserts every field round-trips.
            "border" => {
                let b = world::get_world_border("minecraft:overworld");
                reply(
                    &sender,
                    &format!(
                        "border cx={} cz={} size={} dmg={} buf={} warn={} warnticks={}",
                        b.center_x, b.center_z, b.size, b.damage_amount,
                        b.damage_buffer, b.warning_distance, b.warning_time_ticks
                    ),
                );
            }
            // `server.spawn-particle` — a particle at the sender's level.
            "particle" => {
                let name = args.get(1).cloned().unwrap_or_else(|| "minecraft:flame".to_string());
                server::spawn_particle(
                    "minecraft:overworld",
                    Vec3 { x: 0.5, y: 201.0, z: 0.5 },
                    &name,
                    i32_arg(&args, 2),
                    Vec3 { x: 0.0, y: 0.0, z: 0.0 },
                    1.0,
                    false,
                );
                reply(&sender, &format!("particle={name}"));
            }
            // `gui.open-free`: a free-placement holder with `rows` rows and one
            // item at slot 0.
            "guifree" => {
                let player = sender.player.clone().unwrap_or_default();
                let items = inventory::make_item("minecraft:diamond", 1)
                    .map(|stack| vec![GuiItem { slot: 0, stack }])
                    .unwrap_or_default();
                gui::open_free(
                    &player,
                    &beichen_plugin_fmt::legacy_to_json("Libre"),
                    i32_arg(&args, 1),
                    &items,
                );
                reply(&sender, "guifree=ok");
            }
            "trap" => panic!("deliberate command trap"),
            // `gui.open`: a plain chest GUI, optionally with a display icon.
            "guiopen" => {
                let player = sender.player.clone().unwrap_or_default();
                let items = if args.get(2).is_some_and(|arg| arg == "icon") {
                    inventory::make_item("minecraft:diamond", 1)
                        .map(|stack| vec![GuiItem { slot: 0, stack }])
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                gui::open(
                    &player,
                    &beichen_plugin_fmt::legacy_to_json("Simple"),
                    i32_arg(&args, 1),
                    &items,
                );
                reply(&sender, "guiopen=ok");
            }
            // R94 — the last `gui-click` / `menu-close` record the guest saw.
            "guiinfo" => {
                let click = LAST_GUI_CLICK.with(|c| c.borrow().clone());
                let close = LAST_MENU_CLOSE.with(|c| c.borrow().clone());
                let fmt = |v: Option<GuiSeen>| match v {
                    Some(g) => format!("{},{},{}", g.kind, g.items, g.first_slot),
                    None => "none".to_string(),
                };
                reply(&sender, &format!("guiinfo click={} close={}", fmt(click), fmt(close)));
            }
            // `gui.open-team-inventory` for `team`, then `gui.team-inventory` reads it back.
            "teamgui" => {
                let player = sender.player.clone().unwrap_or_default();
                let team = args.get(1).cloned().unwrap_or_default();
                gui::open_team_inventory(
                    &player,
                    &team,
                    &beichen_plugin_fmt::legacy_to_json("Equipo"),
                    i32_arg(&args, 2),
                    &[],
                );
                reply(&sender, "teamgui=ok");
            }
            "teamitems" => {
                let team = args.get(1).cloned().unwrap_or_default();
                let items = gui::team_inventory(&team);
                reply(&sender, &format!("teamitems={}", items.len()));
            }
            // `player.set-open-menu-slot` on the sender's open menu: `probe setopenslot <slot> [item]` (no item clears).
            "setopenslot" => {
                let player = sender.player.clone().unwrap_or_default();
                let slot = args.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                let stack = match args.get(2) {
                    Some(item) => inventory::make_item(item.as_str(), 1).unwrap_or_default(),
                    None => Vec::new(),
                };
                let ok = player::set_open_menu_slot(&player, slot, &stack);
                reply(&sender, &format!("setopenslot={ok}"));
            }
            // `scoreboard.set-sidebar-values`: row 0 carries a value, row 1 is absent.
            "sidebarvals" => {
                let spec = SidebarValueSpec {
                    objective: "probe_side".to_string(),
                    title: beichen_plugin_fmt::legacy_to_json("Sidebar"),
                    rows: vec![
                        Some(SidebarValueLine {
                            text: beichen_plugin_fmt::legacy_to_json("Oro"),
                            value: Some(beichen_plugin_fmt::legacy_to_json("7")),
                        }),
                        None,
                    ],
                };
                scoreboard::set_sidebar_values(&spec);
                reply(&sender, "sidebarvals=ok");
            }
            // `server.spawn-particle-to` for one player (arg 1) and `server.play-sound-in`.
            "particleto" => {
                let player = args.get(1).cloned().unwrap_or_default();
                server::spawn_particle_to(
                    &player,
                    "minecraft:overworld",
                    Vec3 { x: 0.5, y: 201.0, z: 0.5 },
                    "minecraft:flame",
                    i32_arg(&args, 2),
                    Vec3 { x: 0.0, y: 0.0, z: 0.0 },
                    1.0,
                    false,
                );
                reply(&sender, "particleto=ok");
            }
            "soundin" => {
                server::play_sound_in(
                    "minecraft:overworld",
                    "minecraft:block.anvil.land",
                    Vec3 { x: 0.5, y: 201.0, z: 0.5 },
                    1.0,
                    1.0,
                );
                reply(&sender, "soundin=ok");
            }
            // Every 0.6.0 `entity` function once, in declaration order. The
            // host test reads the fake's call log, so each line proves the
            // guest reached the host with its arguments.
            "entnew" => {
                let v = |x: f64, y: f64, z: f64| Vec3 { x, y, z };
                let block = || BlockPos { x: 3, y: 64, z: 4 };
                let bbox = || BoundingBox { min: v(0.0, 0.0, 0.0), max: v(8.0, 128.0, 8.0) };
                let world = "minecraft:the_nether";
                let player = sender.player.clone().unwrap_or_default();
                let kind = SpawnKind::TntMinecart(v(1.0, 64.0, 2.0));
                entity::spawn_in(world, &kind);
                entity::spawn_tracked(world, &kind);
                entity::entities_of_kind(world, "minecraft:item");
                entity::get_entity_info(1);
                entity::set_entity_velocity(1, v(1.0, 64.0, 2.0));
                entity::set_custom_name(1, None, true);
                entity::set_mob_target(1, Some(2));
                entity::tame(1, &player);
                entity::add_mob_effect(
                    1,
                    &EffectSpec {
                        effect: "strength".to_string(),
                        duration_ticks: 200,
                        amplifier: 1,
                        ambient: false,
                        show_particles: true,
                        show_icon: true,
                    },
                );
                entity::set_invulnerable(1, true);
                entity::item_entities(world, bbox());
                entity::set_item_entity_stack(1, &[]);
                entity::remove_entities_of_kind(world, "minecraft:item", bbox());
                entity::break_block_naturally(world, block(), None);
                entity::set_sign_text(world, block(), &["Linea".to_string()], true);
                entity::swing_main_hand(&player);
                entity::villager_offers(1);
                entity::set_villager_offers(1, &[]);
                entity::roll_loot_table(
                    "minecraft:entities/zombie",
                    &entity::LootContext {
                        origin: None,
                        killer: None,
                        tool: None,
                        killed_by_lightning: false,
                    },
                );
                reply(&sender, "entnew=ok");
            }
            // R2: `entity.spawn-in` a TNT minecart into the named world at
            // (1, 64, 2). Replies with the host's verdict.
            "spawnin" => {
                let world = args.get(1).cloned().unwrap_or_default();
                let at = Vec3 { x: 1.0, y: 64.0, z: 2.0 };
                let ok = entity::spawn_in(&world, &SpawnKind::TntMinecart(at));
                reply(&sender, &format!("spawnin={ok}"));
            }
            // R58: `entity.count-in-world` of the named world.
            "entcount" => {
                let world = world_id(&args, 1);
                reply(&sender, &format!("entcount={}", entity::count_in_world(&world)));
            }
            // R59: `entity.villager-info` of one entity id.
            "villager" => match entity::villager_info(i32_arg(&args, 1)) {
                Some((profession, level)) => reply(&sender, &format!("villager={profession},{level}")),
                None => reply(&sender, "villager=none"),
            },
            // R60: the name text, then the visibility alone, on one entity.
            "rename" => {
                let eid = i32_arg(&args, 1);
                let named = entity::set_custom_name_text(eid, Some("{\"text\":\"Hi\"}"));
                let visible = entity::set_custom_name_visible(eid, false);
                reply(&sender, &format!("rename name={named} visible={visible}"));
            }
            // R61: the wolf armour slot (`body`) written, then read back.
            "equipbody" => {
                let eid = i32_arg(&args, 1);
                let Some(stack) = inventory::make_item("minecraft:wolf_armor", 1) else {
                    reply(&sender, "equipbody=noitem");
                    return true;
                };
                let ok = entity::set_equipment(eid, "body", &stack, 0.5);
                let back = entity::get_equipment(eid, "body");
                reply(&sender, &format!("equipbody set={ok} got={}", back.is_some()));
            }
            // R62: `entity.break-natural-drops` at (x, y, z) of the named world, no tool.
            "natural" => {
                let world = world_id(&args, 1);
                match entity::break_natural_drops(&world, pos(&args, 2), None) {
                    Some(drops) => reply(&sender, &format!("natural={}", drops.len())),
                    None => reply(&sender, "natural=none"),
                }
            }
            // R63: a mob hat on the sender (`kind`, `scale`, `ageable` as 0 or 1).
            "hat" => {
                let kind = args.get(1).cloned().unwrap_or_else(|| "minecraft:wolf".to_string());
                let scale = f64_arg(&args, 2);
                let ageable = args.get(3).is_some_and(|a| a == "1");
                let player = sender.player.clone().unwrap_or_else(|| sender.name.clone());
                match entity::spawn_hat(&player, &kind, scale, ageable) {
                    Some(eid) => reply(&sender, &format!("hat={eid}")),
                    None => reply(&sender, "hat=none"),
                }
            }
            "mobflag" => {
                let eid = i32_arg(&args, 1);
                let value = args.get(3).is_some_and(|v| v == "true");
                let ok = match args.get(2).map(String::as_str) {
                    Some("gravity") => entity::set_gravity(eid, value),
                    Some("ai") => entity::set_ai(eid, value),
                    Some("collidable") => entity::set_collidable(eid, value),
                    Some("age_lock") => entity::set_age_lock(eid, value),
                    _ => false,
                };
                reply(&sender, &format!("mobflag={ok}"));
            }
            "moveto" => {
                let ok = entity::move_to(i32_arg(&args, 1), i32_arg(&args, 2), f64_arg(&args, 3));
                reply(&sender, &format!("moveto={ok}"));
            }
            "removeondisable" => {
                REMOVE_ON_DISABLE.with(|id| id.set(Some(i32_arg(&args, 1))));
                reply(&sender, "removeondisable=armed");
            }
            // R64: a text display in the named world at (1, 64, 2), with `args[2]` as its JSON text.
            "text" => {
                let world = world_id(&args, 1);
                let text = args.get(2).cloned().unwrap_or_else(|| "{\"text\":\"Hit\"}".to_string());
                let at = Vec3 { x: 1.0, y: 64.0, z: 2.0 };
                match entity::spawn_text_display(&world, at, &text, 0, 3) {
                    Some(eid) => reply(&sender, &format!("text={eid}")),
                    None => reply(&sender, "text=none"),
                }
            }
            // R65: a charged fireball shot by `args[1]`, redirected to `args[2]` and aimed along +x
            // at speed 3, then read back.
            "fire" => {
                let shooter = i32_arg(&args, 1);
                let new_owner = i32_arg(&args, 2);
                let origin = Vec3 { x: 0.0, y: 64.0, z: 0.0 };
                let Some(eid) = entity::spawn_fireball(
                    shooter,
                    origin,
                    Vec3 { x: 0.0, y: 0.0, z: 1.0 },
                    2.0,
                    2.0,
                    true,
                ) else {
                    reply(&sender, "fire=none");
                    return true;
                };
                let redirected =
                    entity::redirect_fireball(eid, new_owner, Vec3 { x: 1.0, y: 0.0, z: 0.0 }, 3.0);
                let (owner, blast) = entity::fireball_info(eid).unwrap_or((None, None));
                let blast = blast.map_or_else(
                    || "none".to_string(),
                    |(charged, speed)| format!("{charged},{speed}"),
                );
                reply(
                    &sender,
                    &format!(
                        "fire={eid} redirected={redirected} owner={} blast={blast}",
                        owner.unwrap_or(-1)
                    ),
                );
            }
            // R67: `inventory.add-enchant-level` twice on the sender's flat `slot`; the two levels read back.
            "enchant" => {
                let slot = i32_arg(&args, 1) as u32;
                let enchant = args
                    .get(2)
                    .cloned()
                    .unwrap_or_else(|| "minecraft:protection".to_string());
                let player = sender.player.clone().unwrap_or_else(|| sender.name.clone());
                let first = inventory::add_enchant_level(&player, slot, &enchant);
                let second = inventory::add_enchant_level(&player, slot, &enchant);
                reply(&sender, &format!("enchant={first},{second}"));
            }
            // R68: a named chest at (3, 64, 4) of the named world, named by `args[2]` (a JSON text
            // component), holding one diamond.
            "chestnamed" => {
                let world = world_id(&args, 1);
                let name = args.get(2).cloned().unwrap_or_else(|| "{\"text\":\"Loot\"}".to_string());
                let Some(diamond) = inventory::make_item("minecraft:diamond", 1) else {
                    reply(&sender, "chestnamed=noitem");
                    return true;
                };
                let at = BlockPos { x: 3, y: 64, z: 4 };
                let ok = world::set_chest_named(&world, at, &name, &[diamond], "north");
                reply(&sender, &format!("chestnamed={ok}"));
            }
            // R69: a falling block that breaks on landing with no drop, in the named world.
            "fallnodrop" => {
                let world = world_id(&args, 1);
                let at = Vec3 { x: 1.0, y: 64.0, z: 2.0 };
                let kind = SpawnKind::FallingBlockNoDrop((at, "minecraft:sand".to_string()));
                let eid = entity::spawn_tracked(&world, &kind);
                reply(
                    &sender,
                    &format!("fallnodrop={}", eid.map_or_else(|| "none".to_string(), |e| e.to_string())),
                );
            }
            // R72: the sender's villager `eid` trades, read and written back unchanged; the reply
            // counts the trades and how many carry a predicate.
            "offers" => {
                let eid = i32_arg(&args, 1);
                let offers = entity::villager_offers(eid);
                let predicates = offers
                    .iter()
                    .filter(|o| o.base_cost_a_predicate.is_some() || o.cost_b_predicate.is_some())
                    .count();
                let set = entity::set_villager_offers(eid, &offers);
                reply(
                    &sender,
                    &format!("offers={} predicates={predicates} set={set}", offers.len()),
                );
            }
            // `recipes.add-shaped` then `recipes.remove`.
            "recipe" => {
                let id = args.get(1).cloned().unwrap_or_else(|| "probe:test".to_string());
                // The guest workspace has no `mc_protocol` dependency, so
                // take an encoded stack off the inventory instead (the host
                // encodes it, the guest only moves the bytes).
                let Some(output) = inventory::get_item(&sender.name, 36) else {
                    reply(&sender, "recipe=noitem");
                    return true;
                };
                let ok = recipes::add_shaped(&recipes::ShapedRecipe {
                    id: id.clone(),
                    pattern: vec!["SS".to_string(), "SS".to_string()],
                    keys: vec![(
                        "S".to_string(),
                        recipes::Ingredient::Item("minecraft:stone".to_string()),
                    )],
                    output,
                });
                let removed = recipes::remove(&id);
                let cleared = recipes::clear();
                reply(
                    &sender,
                    &format!("recipe added={ok} removed={removed} cleared={cleared}"),
                );
            }
            // `world.create-level` then `world.unload-level`.
            "level" => {
                let key = args.get(1).cloned().unwrap_or_else(|| "beichen:probe".to_string());
                match world::create_level(&key, true) {
                    Some(created) => {
                        let unloaded = world::unload_level(&created);
                        reply(&sender, &format!("level created={created} unloaded={unloaded}"));
                    }
                    None => reply(&sender, "level=none"),
                }
            }
            // `world.create-level-typed` — the level is kept, so the caller can read what it reports.
            "typed" => {
                let key = args.get(1).cloned().unwrap_or_else(|| "beichen:typed".to_string());
                let dimension_type = args.get(2).cloned().unwrap_or_else(|| "minecraft:the_end".to_string());
                match world::create_level_typed(&key, &dimension_type, true) {
                    Some(created) => reply(&sender, &format!("typed created={created} type={dimension_type}")),
                    None => reply(&sender, "typed=none"),
                }
            }
            // S4 — build an item, stamp its PDC, read it back.
            "item" => {
                let key = args.get(1).cloned().unwrap_or_else(|| "probe".to_string());
                let value = args.get(2).cloned().unwrap_or_else(|| "v".to_string());
                match inventory::make_item("minecraft:player_head", 1) {
                    Some(base) => {
                        let named = inventory::set_item_name(&base, "{\"text\":\"Head\"}");
                        let lored = inventory::set_item_lore(
                            &named,
                            &["{\"text\":\"line\"}".to_string()],
                        );
                        let with_pdc = inventory::set_item_pdc(&lored, &key, &value);
                        let read = inventory::get_item_pdc(&with_pdc, &key);
                        let edible = inventory::set_item_edible(&with_pdc, 4, 3.5, 1.6);
                        let skull = inventory::set_item_skull_owner(&edible, "Notch");
                        reply(
                            &sender,
                            &format!(
                                "item made=1 pdc={} skull_len={}",
                                read.unwrap_or_else(|| "none".to_string()),
                                skull.len()
                            ),
                        );
                    }
                    None => reply(&sender, "item=none"),
                }
            }
            // S6 — attribute write then read, equipment + drop chance.
            "attr" => {
                let eid = i32_arg(&args, 1);
                let value = args
                    .get(2)
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let ok = entity::set_attribute(eid, "minecraft:follow_range", value);
                let back = entity::get_attribute(eid, "minecraft:follow_range");
                reply(&sender, &format!("attr set={ok} value={}", back.unwrap_or(-1.0)));
            }
            "equip" => {
                let eid = i32_arg(&args, 1);
                let Some(stack) = inventory::make_item("minecraft:iron_helmet", 1) else {
                    reply(&sender, "equip=noitem");
                    return true;
                };
                let ok = entity::set_equipment(eid, "head", &stack, 2.0);
                let back = entity::get_equipment(eid, "head");
                reply(&sender, &format!("equip set={ok} got={}", back.is_some()));
            }
            // `player.push-resource-pack` / `pop-resource-pack`: `probe rpush <id> <url> <hash> [required]`
            // pushes one pack to the sender, `probe rpop [id]` pops one pack or every pack. `probe rpstatus`
            // reads the last `resource-pack-status` the guest received.
            "rpush" => {
                let Some(who) = sender.player.clone() else {
                    reply(&sender, "rpush=console");
                    return true;
                };
                let (Some(id), Some(url), Some(hash)) = (args.get(1), args.get(2), args.get(3)) else {
                    reply(&sender, "rpush=usage");
                    return true;
                };
                let required = args.get(4).is_some_and(|s| s == "true");
                let ok = player::push_resource_pack(&who, id, url, hash, required, None);
                reply(&sender, &format!("rpush={ok}"));
            }
            "rpop" => {
                let Some(who) = sender.player.clone() else {
                    reply(&sender, "rpop=console");
                    return true;
                };
                player::pop_resource_pack(&who, args.get(1).map(String::as_str));
                reply(&sender, "rpop=ok");
            }
            "rpstatus" => {
                let line = LAST_RP_STATUS.with(|c| c.borrow().clone());
                reply(&sender, &format!("rpstatus={line}"));
            }
            // S13 — a multi-action dialog with a text and a toggle input, then clear.
            "dialog" => {
                let who = match &sender.player {
                    Some(p) => p.clone(),
                    None => {
                        reply(&sender, "dialog=console");
                        return true;
                    }
                };
                dialogs::show(
                    &who,
                    &dialogs::Dialog::MultiAction(dialogs::MultiActionDialog {
                        common: common(
                            "Pick",
                            vec![plain("Choose an option")],
                            vec![
                                dialogs::DialogInput::Text(dialogs::TextInput {
                                    key: "name".to_string(),
                                    label: beichen_plugin_fmt::legacy_to_json("Name"),
                                    label_visible: true,
                                    width: 200,
                                    initial: String::new(),
                                    max_length: 32,
                                    multiline: None,
                                }),
                                dialogs::DialogInput::Toggle(dialogs::ToggleInput {
                                    key: "flag".to_string(),
                                    label: beichen_plugin_fmt::legacy_to_json("Flag"),
                                    initial: false,
                                    on_true: "true".to_string(),
                                    on_false: "false".to_string(),
                                }),
                            ],
                            dialogs::AfterAction::Close,
                        ),
                        buttons: vec![
                            button("A", 100, Some(custom("probe:a"))),
                            button("B", 100, Some(custom("probe:b"))),
                        ],
                        exit_action: None,
                        columns: 2,
                    }),
                );
                dialogs::clear(&who);
                reply(&sender, "dialog=shown");
            }
            // R73 — every dialog shape and the keyed inputs and actions that the
            // WIT form now carries; one `show` per shape.
            "dialogshapes" => {
                let who = match &sender.player {
                    Some(p) => p.clone(),
                    None => {
                        reply(&sender, "dialogshapes=console");
                        return true;
                    }
                };
                let item = inventory::get_item(&sender.name, 36).unwrap_or_default();
                dialogs::show(
                    &who,
                    &dialogs::Dialog::Notice(dialogs::NoticeDialog {
                        common: dialogs::DialogCommon {
                            external_title: Some(beichen_plugin_fmt::legacy_to_json("External")),
                            ..common(
                                "Notice",
                                vec![
                                    plain("Body"),
                                    dialogs::DialogBody::Item(dialogs::ItemBody {
                                        item,
                                        description: Some(dialogs::PlainMessage {
                                            contents: beichen_plugin_fmt::legacy_to_json("Desc"),
                                            width: 200,
                                        }),
                                        show_decorations: true,
                                        show_tooltip: true,
                                        width: 16,
                                        height: 16,
                                    }),
                                ],
                                vec![],
                                dialogs::AfterAction::Close,
                            )
                        },
                        action: Some(button(
                            "Web",
                            150,
                            Some(dialogs::DialogAction::OpenUrl("https://example.com".to_string())),
                        )),
                    }),
                );
                dialogs::show(
                    &who,
                    &dialogs::Dialog::MultiAction(dialogs::MultiActionDialog {
                        common: dialogs::DialogCommon {
                            can_close_with_escape: false,
                            pause: false,
                            ..common(
                                "Inputs",
                                vec![],
                                vec![
                                    dialogs::DialogInput::Toggle(dialogs::ToggleInput {
                                        key: "vol_on".to_string(),
                                        label: beichen_plugin_fmt::legacy_to_json("Volumen"),
                                        initial: true,
                                        on_true: "Sí".to_string(),
                                        on_false: "No".to_string(),
                                    }),
                                    dialogs::DialogInput::SingleOption(dialogs::SingleOptionInput {
                                        key: "slots".to_string(),
                                        label: beichen_plugin_fmt::legacy_to_json("Slots"),
                                        label_visible: true,
                                        width: 200,
                                        options: vec![
                                            dialogs::SingleOptionEntry {
                                                id: "3".to_string(),
                                                display: Some(beichen_plugin_fmt::legacy_to_json("Tres")),
                                                initial: true,
                                            },
                                            dialogs::SingleOptionEntry {
                                                id: "5".to_string(),
                                                display: None,
                                                initial: false,
                                            },
                                        ],
                                    }),
                                    dialogs::DialogInput::NumberRange(dialogs::NumberRangeInput {
                                        key: "range".to_string(),
                                        label: beichen_plugin_fmt::legacy_to_json("Rango"),
                                        label_format: "options.generic_value".to_string(),
                                        width: 200,
                                        start: 0.0,
                                        end: 10.0,
                                        initial: Some(1.0),
                                        step: Some(0.5),
                                    }),
                                    dialogs::DialogInput::Text(dialogs::TextInput {
                                        key: "note".to_string(),
                                        label: beichen_plugin_fmt::legacy_to_json("Nota"),
                                        label_visible: false,
                                        width: 180,
                                        initial: "hola".to_string(),
                                        max_length: 64,
                                        multiline: Some((Some(4), Some(40))),
                                    }),
                                ],
                                dialogs::AfterAction::None,
                            )
                        },
                        buttons: vec![
                            button(
                                "Dyn",
                                120,
                                Some(dialogs::DialogAction::DynamicCustom("probe:dyn".to_string())),
                            ),
                            button("Plain", 120, None),
                        ],
                        exit_action: Some(button("Salir", 80, Some(custom("probe:exit")))),
                        columns: 3,
                    }),
                );
                dialogs::show(
                    &who,
                    &dialogs::Dialog::Confirmation(dialogs::ConfirmationDialog {
                        common: common("Confirm", vec![], vec![], dialogs::AfterAction::WaitForResponse),
                        yes: button("Si", 100, Some(custom("probe:yes"))),
                        no: button(
                            "No",
                            100,
                            Some(dialogs::DialogAction::OpenUrl("https://example.com".to_string())),
                        ),
                    }),
                );
                dialogs::show(
                    &who,
                    &dialogs::Dialog::ServerLinks(dialogs::ServerLinksDialog {
                        common: common("Links", vec![], vec![], dialogs::AfterAction::Close),
                        exit_action: Some(button("Exit", 200, Some(custom("probe:exit2")))),
                        columns: 3,
                        button_width: 200,
                    }),
                );
                dialogs::show(
                    &who,
                    &dialogs::Dialog::DialogList(dialogs::DialogListDialog {
                        common: common("Lists", vec![], vec![], dialogs::AfterAction::Close),
                        dialogs: dialogs::DialogHolderSet::Tag("minecraft:quick_actions".to_string()),
                        exit_action: None,
                        columns: 1,
                        button_width: 150,
                    }),
                );
                dialogs::clear(&who);
                reply(&sender, "dialogshapes=5");
            }
            // S9 — MiniMessage rendering is guest-side
            // (`beichen_plugin_fmt::minimessage_to_json`).
            "mm" => {
                let input = args.get(1).cloned().unwrap_or_else(|| "<gold>hi".to_string());
                let json = beichen_plugin_fmt::minimessage_to_json(&input);
                reply(&sender, &format!("mm={json}"));
            }
            // Three `clock.now-millis` calls in a loop — the host tests
            // stall each import far past `call_budget` and assert the call
            // survives: host wall time is paused out of the guest budget,
            // and the loop back-edges re-check the epoch deadline after
            // every import returns.
            "slow" => {
                let mut last = 0i64;
                for _ in 0..3 {
                    last = clock::now_millis();
                }
                reply(&sender, &format!("slow={last}"));
            }
            // A million `clock.now-millis` calls, each far shorter than one epoch tick: the host time they add up to
            // must be paused out of the guest budget (`many_fast_host_imports_do_not_consume_the_call_budget`).
            "fast" => {
                let mut last = 0i64;
                for _ in 0..1_000_000 {
                    last = clock::now_millis();
                }
                reply(&sender, &format!("fast={last}"));
            }
            // Pure guest compute, no host calls: `work <n>` runs `n` iterations of a multiply-add the optimiser
            // cannot remove. Used to give the call a known CPU cost (`call_budget` tests).
            "work" => {
                let n: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1_000_000);
                let mut acc = 0u64;
                for i in 0..n {
                    acc = std::hint::black_box(acc.wrapping_mul(6364136223846793005).wrapping_add(i));
                }
                reply(&sender, &format!("work={acc}"));
            }
            // 0.6.0 world surface: `world.*` on the named level.
            "worlds" => {
                let names: Vec<String> = world::list_worlds().into_iter().map(|w| w.name).collect();
                reply(&sender, &format!("worlds={}", names.join(",")));
            }
            "spawnloc" => match world::spawn_location(&world_id(&args, 1)) {
                Some(p) => reply(&sender, &format!("spawnloc={},{},{}", p.x, p.y, p.z)),
                None => reply(&sender, "spawnloc=none"),
            },
            "height" => match world::height_range(&world_id(&args, 1)) {
                Some((min, max)) => reply(&sender, &format!("height={min},{max}")),
                None => reply(&sender, "height=none"),
            },
            "time" => match world::get_time(&world_id(&args, 1)) {
                Some(t) => reply(&sender, &format!("time={t}")),
                None => reply(&sender, "time=none"),
            },
            // `world.set-weather` then `world.get-weather` in one call:
            // `weather <world> <storm 0|1> <thunder 0|1> <clear> <rain> <thunder-ticks>`.
            "weather" => {
                let id = world_id(&args, 1);
                if args.len() >= 7 {
                    world::set_weather(
                        &id,
                        WeatherState {
                            storm: args[2] == "1",
                            thundering: args[3] == "1",
                            clear_duration: i32_arg(&args, 4),
                            rain_duration: i32_arg(&args, 5),
                            thunder_duration: i32_arg(&args, 6),
                        },
                    );
                }
                match world::get_weather(&id) {
                    Some(w) => reply(
                        &sender,
                        &format!(
                            "weather storm={} thundering={} clear={} rain={} thunder={}",
                            w.storm, w.thundering, w.clear_duration, w.rain_duration, w.thunder_duration
                        ),
                    ),
                    None => reply(&sender, "weather=none"),
                }
            }
            // `world.set-difficulty`, then `world.difficulty-is-peaceful` for the world.
            "difficulty" => {
                let id = world_id(&args, 1);
                let level = match args.get(2).map(String::as_str) {
                    Some("peaceful") => Some(Difficulty::Peaceful),
                    Some("easy") => Some(Difficulty::Easy),
                    Some("normal") => Some(Difficulty::Normal),
                    Some("hard") => Some(Difficulty::Hard),
                    _ => None,
                };
                if let Some(d) = level {
                    world::set_difficulty(&id, d);
                }
                reply(&sender, &format!("peaceful={}", world::difficulty_is_peaceful(&id)));
            }
            // `world.highest-block-y-with(x, z, heightmap)`.
            "heightmap" => {
                let map = args.get(4).cloned().unwrap_or_default();
                match world::highest_block_y_with(&world_id(&args, 1), i32_arg(&args, 2), i32_arg(&args, 3), &map) {
                    Some(y) => reply(&sender, &format!("heightmap={y}")),
                    None => reply(&sender, "heightmap=none"),
                }
            }
            "pin" => {
                world::request_chunk_in(&world_id(&args, 1), i32_arg(&args, 2), i32_arg(&args, 3));
                reply(&sender, "pin=ok");
            }
            "unpin" => {
                world::release_chunk_in(&world_id(&args, 1), i32_arg(&args, 2), i32_arg(&args, 3));
                reply(&sender, "unpin=ok");
            }
            // 0.6.0 player surface: `player.*` on the sender.
            // `tp <world> <x> <y> <z> <yaw> <pitch>`: `player.teleport-in`.
            "tp" => {
                let to = Location {
                    world: world_id(&args, 1),
                    pos: Vec3 {
                        x: f64_arg(&args, 2),
                        y: f64_arg(&args, 3),
                        z: f64_arg(&args, 4),
                    },
                    yaw: f64_arg(&args, 5) as f32,
                    pitch: f64_arg(&args, 6) as f32,
                };
                let ok = player::teleport_in(&sender.name, &to);
                reply(&sender, &format!("tp={ok}"));
            }
            "where" => match player::position(&sender.name) {
                Some(loc) => reply(
                    &sender,
                    &format!(
                        "where world={} pos={},{},{} yaw={} pitch={} dim={}",
                        loc.world,
                        loc.pos.x,
                        loc.pos.y,
                        loc.pos.z,
                        loc.yaw,
                        loc.pitch,
                        player::world_of(&sender.name).unwrap_or_default()
                    ),
                ),
                None => reply(&sender, "where=none"),
            },
            "vel" => match player::velocity(&sender.name) {
                Some(v) => reply(&sender, &format!("vel={},{},{}", v.x, v.y, v.z)),
                None => reply(&sender, "vel=none"),
            },
            "fall" => {
                player::set_fall_distance(&sender.name, f64_arg(&args, 1));
                let now = player::get_fall_distance(&sender.name).unwrap_or(-1.0);
                reply(&sender, &format!("fall={now}"));
            }
            "absorb" => {
                player::set_absorption(&sender.name, f64_arg(&args, 1) as f32);
                let now = player::get_absorption(&sender.name).unwrap_or(-1.0);
                reply(&sender, &format!("absorb={now}"));
            }
            // `flight <allow 0|1> <flying 0|1> <fly-speed>`: `set-flight`, then `get-flight`.
            "flight" => {
                player::set_flight(
                    &sender.name,
                    Flight {
                        allow: args.get(1).map(String::as_str) == Some("1"),
                        flying: args.get(2).map(String::as_str) == Some("1"),
                        fly_speed: f64_arg(&args, 3) as f32,
                    },
                );
                match player::get_flight(&sender.name) {
                    Some(f) => reply(
                        &sender,
                        &format!("flight allow={} flying={} speed={}", f.allow, f.flying, f.fly_speed),
                    ),
                    None => reply(&sender, "flight=none"),
                }
            }
            "stat" => {
                let name = args.get(1).cloned().unwrap_or_default();
                player::set_statistic(&sender.name, &name, i32_arg(&args, 2));
                reply(&sender, "stat=set");
            }
            "sneak" => reply(&sender, &format!("sneak={}", player::is_sneaking(&sender.name))),
            "played" => {
                let uuid = args.get(1).cloned().unwrap_or_default();
                reply(&sender, &format!("played={}", player::has_played_before(&uuid)));
            }
            "cursor" => match player::get_cursor_stack(&sender.name) {
                Some(stack) => reply(&sender, &format!("cursor={}", stack.len())),
                None => reply(&sender, "cursor=none"),
            },
            // The hotbar stack onto the cursor, read back.
            "cursorset" => match inventory::get_item(&sender.name, 36) {
                Some(stack) => {
                    player::set_cursor_stack(&sender.name, &stack);
                    let now = player::get_cursor_stack(&sender.name).map(|s| s.len()).unwrap_or(0);
                    reply(&sender, &format!("cursor={now}"));
                }
                None => reply(&sender, "cursor=noitem"),
            },
            "cursorclear" => {
                player::set_cursor_stack(&sender.name, &Vec::<u8>::new());
                let now = player::get_cursor_stack(&sender.name).map(|s| s.len()).unwrap_or(0);
                reply(&sender, &format!("cursor={now}"));
            }
            "count" => {
                let item = args.get(1).cloned().unwrap_or_default();
                reply(&sender, &format!("count={}", player::count_item(&sender.name, &item)));
            }
            // `attrmod <attribute> <id> <amount> <add-value|add-multiplied-base|add-multiplied-total>`.
            "attrmod" => {
                let operation = match args.get(4).map(String::as_str) {
                    Some("add-multiplied-base") => AttributeOperation::AddMultipliedBase,
                    Some("add-multiplied-total") => AttributeOperation::AddMultipliedTotal,
                    _ => AttributeOperation::AddValue,
                };
                let modifier = AttributeModifier {
                    id: args.get(2).cloned().unwrap_or_default(),
                    amount: f64_arg(&args, 3),
                    operation,
                };
                let attribute = args.get(1).cloned().unwrap_or_default();
                let ok = player::add_attribute_modifier(&sender.name, &attribute, &modifier);
                reply(&sender, &format!("attrmod={ok}"));
            }
            "attrrm" => {
                let attribute = args.get(1).cloned().unwrap_or_default();
                let id = args.get(2).cloned().unwrap_or_default();
                let ok = player::remove_attribute_modifier(&sender.name, &attribute, &id);
                reply(&sender, &format!("attrrm={ok}"));
            }
            // `cooldown <group> <ticks>`: `set-item-cooldown`, then `get-item-cooldown`.
            "cooldown" => {
                let group = args.get(1).cloned().unwrap_or_default();
                player::set_item_cooldown(&sender.name, &group, i32_arg(&args, 2));
                let now = player::get_item_cooldown(&sender.name, &group);
                reply(&sender, &format!("cooldown={now}"));
            }
            // R70 — a personal page on the caller's own board.
            "personalsidebar" => {
                let spec = SidebarValueSpec {
                    objective: "probe_side".to_string(),
                    title: beichen_plugin_fmt::legacy_to_json("Personal"),
                    rows: vec![
                        Some(SidebarValueLine {
                            text: beichen_plugin_fmt::legacy_to_json("Mine"),
                            value: Some(beichen_plugin_fmt::legacy_to_json("9")),
                        }),
                        None,
                    ],
                };
                scoreboard::set_player_sidebar_values(&sender.name, &spec);
                reply(&sender, "personalsidebar=ok");
            }
            // R56 — an animated border move to 50 blocks over 30 s, 5 blocks of safe zone.
            "moveborder" => {
                world::move_world_border("minecraft:overworld", 50.0, 30, 5.0);
                reply(&sender, "moveborder=ok");
            }
            // R57 — `set-game-rule`, then `get-game-rule` on `advance_weather`.
            "gamerule" => {
                world::set_game_rule("minecraft:overworld", "advance_weather", "false");
                let value = world::get_game_rule("minecraft:overworld", "advance_weather");
                reply(&sender, &format!("gamerule={}", value.unwrap_or_else(|| "none".to_string())));
            }
            // R66 — the block-break level event (2001) at a position.
            "levelevent" => {
                world::level_event("minecraft:overworld", 2001, BlockPos { x: 1, y: 64, z: 2 }, 0);
                reply(&sender, "levelevent=ok");
            }
            // R74 — a dust burst to everyone in range, then one to the caller.
            "dustparticle" => {
                server::spawn_particle_typed(
                    "minecraft:overworld",
                    Vec3 { x: 0.5, y: 201.0, z: 0.5 },
                    "minecraft:dust",
                    &ParticleData::Dust((0xFF0000, 1.0)),
                    4,
                    Vec3 { x: 0.0, y: 0.0, z: 0.0 },
                    1.0,
                    false,
                );
                reply(&sender, "dustparticle=ok");
            }
            "dustparticleto" => {
                server::spawn_particle_typed_to(
                    &sender.name,
                    "minecraft:overworld",
                    Vec3 { x: 0.5, y: 201.0, z: 0.5 },
                    "minecraft:dust",
                    &ParticleData::Dust((0x00FF00, 0.5)),
                    3,
                    Vec3 { x: 0.0, y: 0.0, z: 0.0 },
                    1.0,
                    true,
                );
                reply(&sender, "dustparticleto=ok");
            }
            // R75 — `jump_strength` back to its vanilla default.
            "resetattr" => {
                let ok = player::reset_attribute(&sender.name, "minecraft:jump_strength");
                reply(&sender, &format!("resetattr={ok}"));
            }
            // `entity-death` rewrite for the mob-death tests: `replace` swaps the drops, `xp` zeroes the
            // experience, anything else leaves the vanilla death alone.
            // R80/R81 read-back: `direct=<registry type>` / `death=<message>`.
            // R103-R106 (API 0.8.0): the categorized sound, the projectile-launch record, and the
            // sender's client options, channels, protocol and typed host.
            "soundcat" => {
                server::play_sound_in_categorized(
                    "minecraft:overworld",
                    "minecraft:block.anvil.land",
                    SoundSource::Players,
                    Vec3 { x: 0.5, y: 201.0, z: 0.5 },
                    1.0,
                    1.0,
                );
                reply(&sender, "soundcat=ok");
            }
            "impacts" => {
                let prefix = format!("projectile={} ", i32_arg(&args, 1));
                let line = IMPACTS.with(|r| r.borrow().iter().filter(|s| s.starts_with(&prefix))
                    .cloned().collect::<Vec<_>>().join(";"));
                reply(&sender, &format!("impacts={line}"));
            }
            "entityevents" => {
                if let Some(mode) = args.get(1) {
                    ENTITY_CANCEL.with(|c| c.set(mode == "cancel"));
                    ENTITY_ACTIONS.with(|r| r.borrow_mut().clear());
                }
                let line = ENTITY_ACTIONS.with(|r| r.borrow().join(";"));
                reply(&sender, &format!("entityevents={line}"));
            }
            "drag" => {
                if let Some(mode) = args.get(1) {
                    DRAG_CANCEL.with(|c| c.set(mode == "cancel"));
                    DRAGS.with(|r| r.borrow_mut().clear());
                }
                let line = DRAGS.with(|r| r.borrow().join(";"));
                reply(&sender, &format!("drags={line}"));
            }
            "invclickclear" => {
                match args.get(1).map(String::as_str) {
                    Some("on") => {
                        INV_CLICK_CLEAR.with(|c| c.set(true));
                        LAST_INV_CLICK.with(|last| last.borrow_mut().clear());
                        reply(&sender, "invclickclear=ok");
                    }
                    Some("off") => {
                        INV_CLICK_CLEAR.with(|c| c.set(false));
                        reply(&sender, "invclickclear=ok");
                    }
                    _ => {
                        let line = LAST_INV_CLICK.with(|last| last.borrow().clone());
                        reply(&sender, &format!("invclickclear={line}"));
                    }
                }
            }
            // `events.set-listening`: mute the guest's `InventoryClick` handler so a
            // test can run the exact same click with no listener at all.
            "invclickmute" => {
                let mute = args.get(1).is_some_and(|mode| mode == "on");
                events::set_listening(EventKind::InventoryClick, !mute);
                reply(&sender, "invclickmute=ok");
            }
            // `setCurrentItem` with another count on every click (the
            // `MaceEnchantNerf` cap): `probe invclickcount <1-127|off>`.
            "invclickcount" => match args.get(1).map(String::as_str) {
                Some("off") => {
                    INV_CLICK_COUNT.with(|c| c.set(None));
                    reply(&sender, "invclickcount=off");
                }
                Some(n) => match n.parse::<u8>() {
                    Ok(n @ 1..=127) => {
                        INV_CLICK_COUNT.with(|c| c.set(Some(n)));
                        reply(&sender, "invclickcount=ok");
                    }
                    _ => reply(&sender, "invclickcount=bad"),
                },
                None => reply(&sender, "invclickcount=missing"),
            },
            // One `setCursor` rewrite from raw `item-stack` hex bytes:
            // `probe invclickcursor <hex|off>`.
            "invclickcursor" => match args.get(1).map(String::as_str) {
                Some("off") => {
                    INV_CLICK_CURSOR.with(|c| *c.borrow_mut() = None);
                    reply(&sender, "invclickcursor=off");
                }
                Some(text) => match unhex(text) {
                    Some(bytes) if !bytes.is_empty() => {
                        INV_CLICK_CURSOR.with(|c| *c.borrow_mut() = Some(bytes));
                        reply(&sender, "invclickcursor=ok");
                    }
                    _ => reply(&sender, "invclickcursor=bad"),
                },
                None => reply(&sender, "invclickcursor=missing"),
            },
            // `commands.hide-node` / `show-node`: `probe hidenode <viewer-uuid> <path words…>`.
            "hidenode" | "shownode" => {
                let viewer = args.get(1).map(String::as_str).unwrap_or("");
                let path = args.get(2..).unwrap_or(&[]).join(" ");
                if args[0] == "hidenode" {
                    commands::hide_node(viewer, &path);
                } else {
                    commands::show_node(viewer, &path);
                }
                reply(&sender, "nodes=ok");
            }
            "containers" => {
                let line = CONTAINER_OPENS.with(|c| c.borrow().join("|"));
                reply(&sender, &format!("containers={line}"));
            }
            "invchanges" => {
                let line = INVENTORY_CHANGES.with(|c| c.borrow().join("|"));
                reply(&sender, &format!("invchanges={line}"));
            }
            "narrow" => {
                NARROW_OPEN.with(|c| c.set(args.get(1).map(String::as_str) == Some("on")));
                reply(&sender, "narrow=ok");
            }
            // `craftgui on|off`: arm the `on-craft-item` GUI open (see `CRAFT_GUI`).
            "craftgui" => {
                CRAFT_GUI.with(|c| c.set(args.get(1).map(String::as_str) == Some("on")));
                reply(&sender, "craftgui=ok");
            }
            "removals" => {
                let id = i32_arg(&args, 1);
                let line = REMOVALS.with(|r| {
                    r.borrow().iter().filter(|(eid, _)| *eid == id)
                        .map(|(_, cause)| format!("{cause:?}"))
                        .collect::<Vec<_>>().join(",")
                });
                reply(&sender, &format!("removals={line}"));
            }
            "projlaunch" => {
                let line = LAST_LAUNCH.with(|c| c.borrow().clone());
                reply(&sender, if line.is_empty() { "projlaunch=none" } else { line.as_str() });
            }
            "clientopts" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                match player::get_client_options(&uuid) {
                    Some(o) => {
                        let chat = match o.chat_visibility {
                            ChatVisibility::Full => "full",
                            ChatVisibility::System => "system",
                            ChatVisibility::Hidden => "hidden",
                        };
                        let hand = match o.main_hand {
                            MainHand::Left => "left",
                            MainHand::Right => "right",
                        };
                        let particles = match o.particle_status {
                            ParticleStatus::All => "all",
                            ParticleStatus::Decreased => "decreased",
                            ParticleStatus::Minimal => "minimal",
                        };
                        reply(
                            &sender,
                            &format!(
                                "locale={} view={} chat={chat} colors={} skin={} hand={hand} filter={} listings={} particles={particles}",
                                o.locale, o.view_distance, o.chat_colors, o.skin_parts, o.text_filtering, o.allow_listings,
                            ),
                        );
                    }
                    None => reply(&sender, "clientopts=none"),
                }
            }
            "channels" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                reply(&sender, &format!("channels={}", player::get_plugin_channels(&uuid).join(",")));
            }
            // `player.get-client-brand-name`: `probe brand [name]` replies `brand=<brand>` or `brand=none`.
            "brand" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                match player::get_client_brand_name(&uuid) {
                    Some(brand) => reply(&sender, &format!("brand={brand}")),
                    None => reply(&sender, "brand=none"),
                }
            }
            // `events.register-incoming-channel` / `unregister-incoming-channel`: `probe pmreg <channel>` replies
            // the host's answer, `probe pmunreg <channel>` drops the channel, `probe pmlast` reads back the
            // `plugin-message` records this guest received (their count and the last one).
            "pmreg" => {
                let ok = args.get(1).is_some_and(|c| events::register_incoming_channel(c));
                reply(&sender, &format!("pmreg={ok}"));
            }
            "pmunreg" => {
                if let Some(c) = args.get(1) {
                    events::unregister_incoming_channel(c);
                }
                reply(&sender, "pmunreg=ok");
            }
            "pmlast" => {
                let (count, last) = PLUGIN_MESSAGES.with(|c| c.borrow().clone());
                reply(&sender, &format!("pmlast=count={count} {last}"));
            }
            "protocolver" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                match player::get_protocol_version(&uuid) {
                    Some(v) => reply(&sender, &format!("protocol={v}")),
                    None => reply(&sender, "protocol=none"),
                }
            }
            "connecthost" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                match player::get_connect_host(&uuid) {
                    Some(h) => reply(&sender, &format!("host={} port={}", h.host, h.port)),
                    None => reply(&sender, "host=none"),
                }
            }
            // R109-R114 (API 0.8.0): hide/show, entity teleport, display entities and the receiver radius.
            "eidof" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                match server::get_player_info(&name) {
                    Some(info) => reply(&sender, &format!("eid={}", info.eid)),
                    None => reply(&sender, "eid=none"),
                }
            }
            "hide" | "show" => {
                let viewer = args.get(1).cloned().unwrap_or_default();
                let target = args.get(2).and_then(|n| server::get_player_info(n)).map(|i| i.eid).unwrap_or(0);
                let viewer_uuid = server::get_player_info(&viewer).map(|i| i.uuid).unwrap_or_default();
                let ok = if args[0] == "hide" {
                    player::hide_entity(&viewer_uuid, target)
                } else {
                    player::show_entity(&viewer_uuid, target)
                };
                reply(&sender, &format!("{}={ok}", args[0]));
            }
            "tpent" => {
                let id: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let f = |i: usize| args.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                let to = Location {
                    world: "minecraft:overworld".to_string(),
                    pos: Vec3 { x: f(2), y: f(3), z: f(4) },
                    yaw: 0.0,
                    pitch: 0.0,
                };
                reply(&sender, &format!("tp={}", entity::teleport(id, &to)));
            }
            "dispspawn" => {
                let kind = args.get(1).cloned().unwrap_or_default();
                let f = |i: usize| args.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                let content = match kind.as_str() {
                    "block" => entity::DisplayContent::Block("minecraft:gold_block".to_string()),
                    "item" => entity::DisplayContent::Item(entity::DisplayItem {
                        stack: Vec::new(),
                        context: entity::ItemDisplayContext::Head,
                    }),
                    _ => entity::DisplayContent::Text(entity::DisplayText {
                        text: "{\"text\":\"hello\"}".to_string(),
                        line_width: 150,
                        background: 0x40FF0000,
                        text_opacity: -1,
                        shadow: true,
                        see_through: false,
                        default_background: false,
                        alignment: entity::TextAlignment::Left,
                    }),
                };
                let mut spec = blank_spec(Some(content));
                spec.billboard = Some(entity::Billboard::Vertical);
                spec.view_range = Some(4.5);
                spec.brightness = Some(entity::DisplayLight { block: 15, sky: 7 });
                spec.transform = Some(entity::DisplayTransform {
                    translation: Vec3 { x: 0.0, y: 0.5, z: 0.0 },
                    scale: Vec3 { x: 2.0, y: 2.0, z: 2.0 },
                    left_rotation: (0.0, 0.0, 0.0, 1.0),
                    right_rotation: (0.0, 0.0, 0.0, 1.0),
                });
                let pos = Vec3 { x: f(2), y: f(3), z: f(4) };
                match entity::spawn_display(&"minecraft:overworld".to_string(), pos, &spec) {
                    Some(eid) => reply(&sender, &format!("eid={eid}")),
                    None => reply(&sender, "eid=none"),
                }
            }
            "dispget" => {
                let id: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                match entity::get_display(id) {
                    Some(s) => {
                        let content = match &s.content {
                            Some(entity::DisplayContent::Block(b)) => format!("block={b}"),
                            Some(entity::DisplayContent::Item(i)) => {
                                format!("item={}", if i.context == entity::ItemDisplayContext::Head { "head" } else { "other" })
                            }
                            Some(entity::DisplayContent::Text(t)) => format!(
                                "text={} line={} bg={} shadow={} align={}",
                                t.text,
                                t.line_width,
                                t.background,
                                t.shadow,
                                match t.alignment {
                                    entity::TextAlignment::Left => "left",
                                    entity::TextAlignment::Right => "right",
                                    entity::TextAlignment::Center => "center",
                                }
                            ),
                            None => "none".to_string(),
                        };
                        let scale = s
                            .transform
                            .as_ref()
                            .map(|t| format!("{},{},{}", t.scale.x, t.scale.y, t.scale.z))
                            .unwrap_or_default();
                        let light = s.brightness.as_ref().map(|l| format!("{}/{}", l.block, l.sky)).unwrap_or_default();
                        let pos = entity::get_entity_info(id)
                            .map(|i| format!("{},{},{}", i.pos.x, i.pos.y, i.pos.z))
                            .unwrap_or_default();
                        reply(
                            &sender,
                            &format!(
                                "{content} billboard={} scale={scale} light={light} view={} pos={pos}",
                                billboard_name(s.billboard),
                                s.view_range.unwrap_or(-1.0),
                            ),
                        );
                    }
                    None => reply(&sender, "dispget=none"),
                }
            }
            "dispset" => {
                let id: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let mut spec = blank_spec(None);
                spec.billboard = Some(entity::Billboard::Center);
                spec.transform = Some(entity::DisplayTransform {
                    translation: Vec3 { x: 0.0, y: 0.5, z: 0.0 },
                    scale: Vec3 { x: 3.0, y: 3.0, z: 3.0 },
                    left_rotation: (0.0, 0.0, 0.0, 1.0),
                    right_rotation: (0.0, 0.0, 0.0, 1.0),
                });
                reply(&sender, &format!("dispset={}", entity::set_display(id, &spec)));
            }
            "prad" => {
                let f = |i: usize| args.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
                server::spawn_particle_radius(
                    &"minecraft:overworld".to_string(),
                    Vec3 { x: f(1), y: f(2), z: f(3) },
                    &"minecraft:flame".to_string(),
                    1,
                    Vec3 { x: 0.0, y: 0.0, z: 0.0 },
                    0.0,
                    args.get(5).is_some_and(|arg| arg == "true"),
                    f(4),
                );
                reply(&sender, "prad=ok");
            }
            "remote" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                match player::get_remote_address(&uuid) {
                    Some((host, port)) => reply(&sender, &format!("remote={host}:{port}")),
                    None => reply(&sender, "remote=none"),
                }
            }
            "props" => {
                let name = args.get(1).cloned().unwrap_or_else(|| sender.name.clone());
                let uuid = server::get_player_info(&name).map(|i| i.uuid).unwrap_or_default();
                let props = player::get_profile_properties(&uuid);
                let names: Vec<String> = props.iter().map(|p| format!("{}:{}", p.name, p.signature.is_some())).collect();
                reply(&sender, &format!("props={} [{}]", props.len(), names.join(",")));
            }
            "r7x" => {
                let (direct, death) = LAST_R7X.with(|c| c.borrow().clone());
                reply(&sender, &format!("direct={direct} death={death}"));
            }
            // `entity-damage`: the victim and amount of the last record the guest received.
            "receipt" => {
                let (count, hp, absorption) = RECEIPTS.get();
                reply(&sender, &format!("receipts={count} hp={hp} absorbed={absorption}"));
            }
            "nestedhit" => {
                if let Some(id) = sender.player.as_deref() {
                    player::damage(id, 1.0);
                    reply(&sender, "nested hit issued");
                }
            }
            "lastdamage" => {
                let seen = LAST_DAMAGE.with(|c| c.borrow().clone());
                reply(&sender, &format!("last={seen}"));
            }
            // `player-interact`: the last record's action, hand and encoded item.
            "interact" => {
                let seen = LAST_INTERACT.with(|c| c.borrow().clone());
                if seen.is_empty() {
                    reply(&sender, "interact=none");
                } else {
                    reply(&sender, &seen);
                }
            }
            // R76-R89 (WIT-D1) probes: one subcommand per new host call.
            "bundlelevel" => {
                let key = args.get(1).cloned().unwrap_or_default();
                let bundle = args.get(2).cloned().unwrap_or_default();
                let typ = args.get(3).cloned().unwrap_or_default();
                let out = world::create_level_from_bundle(&key, &bundle, &typ);
                reply(&sender, &format!("bundlelevel={}", out.unwrap_or_default()));
            }
            // R95 — the level folder snapshot calls: one line per result.
            "snapshot" => {
                let key = args.get(1).cloned().unwrap_or_default();
                let name = args.get(2).cloned().unwrap_or_default();
                match world::snapshot_level_files(&key, &name) {
                    Ok(()) => reply(&sender, &format!("snapshot=ok {key} {name}")),
                    Err(e) => reply(&sender, &format!("snapshot=err:{e}")),
                }
            }
            "snapshots" => {
                let all = world::list_level_snapshots();
                let names: Vec<String> = all.iter().map(|s| s.name.clone()).collect();
                let stamps: Vec<String> = all
                    .iter()
                    .map(|s| format!("{}:{}", s.name, s.modified_ms))
                    .collect();
                reply(
                    &sender,
                    &format!(
                        "snapshots={} names={} stamps={}",
                        all.len(),
                        names.join(","),
                        stamps.join(",")
                    ),
                );
            }
            "rmsnapshot" => {
                let name = args.get(1).cloned().unwrap_or_default();
                match world::remove_level_snapshot(&name) {
                    Ok(()) => reply(&sender, &format!("rmsnapshot=ok {name}")),
                    Err(e) => reply(&sender, &format!("rmsnapshot=err:{e}")),
                }
            }
            "restore" => {
                let key = args.get(1).cloned().unwrap_or_default();
                let name = args.get(2).cloned().unwrap_or_default();
                match world::restore_level_files(&key, &name) {
                    Ok(()) => reply(&sender, &format!("restore=ok {key} {name}")),
                    Err(e) => reply(&sender, &format!("restore=err:{e}")),
                }
            }
            "resetfiles" => {
                let key = args.get(1).cloned().unwrap_or_default();
                let bundle = args.get(2).cloned().unwrap_or_default();
                match world::reset_level_files_from_bundle(&key, &bundle) {
                    Ok(()) => reply(&sender, &format!("resetfiles=ok {key} {bundle}")),
                    Err(e) => reply(&sender, &format!("resetfiles=err:{e}")),
                }
            }
            // `egress.http-deliver` / `egress.take-http-outcomes`:
            // `http deliver <policy> <url…>` queues one request per URL
            // (`POST`, empty body, `Content-Type: application/json`, the
            // policy's timeout) and answers `tag=<n>` or `err:<reason>`;
            // `http take` answers the outcomes finished since the previous
            // take as `n=<count> outs=<tag>:<completed>:<attempts>:<status>:\
            // <rate>:<error>:<body>;;…` (`;;` because a transport detail may
            // hold a colon or comma). `<policy>` is six comma-separated
            // numbers: `max-attempts,on-rate-limit(0|1),on-server-error(0|1),
            // backoff-ms,max-retry-wait-ms,max-total-wait-ms`.
            "http" => match args.get(1).map(String::as_str).unwrap_or("") {
                "deliver" => match http_policy(args.get(2).map(String::as_str)) {
                    Err(e) => reply(&sender, &format!("http=deliver err:{e}")),
                    Ok(retry) => {
                        let urls: Vec<String> =
                            args.get(3..).unwrap_or_default().iter().cloned().collect();
                        let requests: Vec<egress::HttpRequest> = urls
                            .iter()
                            .map(|url| egress::HttpRequest {
                                method: "POST".to_string(),
                                url: url.clone(),
                                headers: vec![egress::HttpHeader {
                                    name: "Content-Type".to_string(),
                                    value: "application/json".to_string(),
                                }],
                                body: Some(String::new()),
                                timeout_secs: retry.timeout_secs,
                            })
                            .collect();
                        match egress::http_deliver(&requests, retry.wit) {
                            Ok(tag) => reply(&sender, &format!("http=deliver tag={tag}")),
                            Err(e) => reply(&sender, &format!("http=deliver err:{e}")),
                        }
                    }
                },
                "take" => {
                    let outcomes = egress::take_http_outcomes();
                    let rows: Vec<String> = outcomes
                        .iter()
                        .map(|o| {
                            format!(
                                "{}:{}:{}:{}:{}:{}:{}",
                                o.tag,
                                o.completed,
                                o.attempts,
                                o.status,
                                o.rate_limited,
                                o.transport_error.replace([':', ';'], " "),
                                o.body.replace([':', ';'], " ")
                            )
                        })
                        .collect();
                    reply(
                        &sender,
                        &format!("http=take n={} outs={}", outcomes.len(), rows.join(";;")),
                    );
                }
                "env" => {
                    let name = args.get(2).cloned().unwrap_or_default();
                    if name.is_empty() {
                        reply(&sender, USAGE);
                    } else {
                        env_probe(&sender, &name);
                    }
                }
                _ => reply(&sender, USAGE),
            },
            // `world.unload-level` by key, for the restore flow (which needs the
            // level idle but keeps the folder and its level.dat).
            "unload" => {
                let key = args.get(1).cloned().unwrap_or_default();
                reply(&sender, &format!("unload={}", world::unload_level(&key)));
            }
            "held" => {
                let stack = inventory::held_item(&sender.name);
                reply(&sender, &format!("held={}", stack.map(|s| s.len()).unwrap_or(0)));
            }
            "respawn" => {
                let ok = player::respawn(&sender.name);
                reply(&sender, &format!("respawn={ok}"));
            }
            "chatprefix" => {
                let prefix = server::chat_team_prefix();
                reply(&sender, &format!("chatprefix={}", prefix.unwrap_or_default()));
            }
            "teamchat" => {
                let on = server::chat_auto_team_chat(&sender.name);
                reply(&sender, &format!("teamchat={on}"));
            }
            "debugtick" => {
                let reduced = args.get(1).map(|s| s == "true").unwrap_or(false);
                let ok = spectator::force_next_debug_tick(&sender.name, reduced);
                reply(&sender, &format!("debugtick={ok}"));
            }
            "storageset" => {
                let key = args.get(1).cloned().unwrap_or_default();
                let value = args.get(2).cloned().unwrap_or_default();
                storage::set(&key, value.as_bytes());
                reply(&sender, "storageset=ok");
            }
            "storagekeys" => {
                let prefix = args.get(1).cloned().unwrap_or_default();
                let mut keys = storage::keys(&prefix);
                keys.sort();
                reply(&sender, &format!("storagekeys={}", keys.join(",")));
            }
            "deathdrops" => {
                let (mode, name) = match args.get(1).map(String::as_str) {
                    Some("replace") => (DEATH_REPLACE, "replace"),
                    Some("xp") => (DEATH_NO_XP, "xp"),
                    _ => (DEATH_OFF, "off"),
                };
                DEATH_MODE.with(|m| m.set(mode));
                reply(&sender, &format!("deathdrops={name}"));
            }
            // R93 — the plugin data-file calls: append/write/read/rename/remove
            // a file under the plugin's data directory, one line per result.
            "file" => match args.get(1).map(String::as_str).unwrap_or("") {
                "append" => {
                    let name = args.get(2).cloned().unwrap_or_default();
                    let data = args.get(3).cloned().unwrap_or_default();
                    match storage::append_file(&name, data.as_bytes()) {
                        Ok(()) => reply(&sender, "append=ok"),
                        Err(e) => reply(&sender, &format!("append=err:{e}")),
                    }
                }
                "write" => {
                    let name = args.get(2).cloned().unwrap_or_default();
                    let data = args.get(3).cloned().unwrap_or_default();
                    match storage::write_file(&name, data.as_bytes()) {
                        Ok(()) => reply(&sender, "write=ok"),
                        Err(e) => reply(&sender, &format!("write=err:{e}")),
                    }
                }
                "read" => {
                    let name = args.get(2).cloned().unwrap_or_default();
                    match storage::read_file(&name) {
                        Some(data) => {
                            reply(&sender, &format!("read={}", String::from_utf8_lossy(&data)))
                        }
                        None => reply(&sender, "read=none"),
                    }
                }
                "rename" => {
                    let from = args.get(2).cloned().unwrap_or_default();
                    let to = args.get(3).cloned().unwrap_or_default();
                    match storage::rename_file(&from, &to) {
                        Ok(()) => reply(&sender, "rename=ok"),
                        Err(e) => reply(&sender, &format!("rename=err:{e}")),
                    }
                }
                "remove" => {
                    let name = args.get(2).cloned().unwrap_or_default();
                    reply(&sender, &format!("remove={}", storage::remove_file(&name)));
                }
                _ => reply(&sender, USAGE),
            },
            "kickarm" => {
                let mode = match args.get(1).map(String::as_str) {
                    Some("join") => KICK_JOIN,
                    Some("move") => KICK_MOVE,
                    Some("task") => KICK_TASK_MODE,
                    _ => KICK_OFF,
                };
                let target = args.get(2).cloned().unwrap_or_default();
                arm_kick(mode, target);
                reply(&sender, &format!("kickarm={}", args.get(1).cloned().unwrap_or_else(|| "off".into())));
            }
            "kicklog" => reply(&sender, &kick_log()),
            _ => reply(&sender, USAGE),
        }
        true
    }

    fn on_tab_complete(_sender: CommandSender, _label: String, _args: Vec<String>) -> Vec<String> {
        Vec::new()
    }

    fn on_task(task: u32) {
        if KICK_TASK.get() == Some(task) {
            KICK_TASK.set(None);
            let target = KICK_TARGET.with(|t| t.borrow().clone());
            kick_if_armed(&target, KICK_TASK_MODE, "task");
        }
    }
}

bindings::export!(Probe with_types_in bindings);

mod damage {
    wit_bindgen::generate!({
        world: "damage-extension",
        path: "../../plugin-host/wit-damage",
        export_macro_name: "export_damage",
    });
}

impl damage::exports::beichenmc::damage::damage::Guest for Probe {
    fn on_committed(hit: damage::exports::beichenmc::damage::damage::Receipt) {
        let (count, hp, absorption) = RECEIPTS.get();
        RECEIPTS.set((count + 1, hp + hit.dealt, absorption + hit.absorbed));
    }
}
damage::export_damage!(Probe with_types_in damage);

// R78-R87 (WIT-D2): the combat seams, the fireball pair, the menu close, the
// new death/loot/anvil fields and the mutable click stacks. The probe echoes
// every record unchanged except where a `probe r7x …` arming flag says
// otherwise, so a host round trip proves the record survives encode/decode.
