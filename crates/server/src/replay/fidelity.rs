//! Optional v8 spectator tracks. Keep stable state as one replacement record
//! per (kind, slot) or entity, so a checkpoint never depends on earlier deltas.
use super::{ActiveRunReplay, EntData, MatchRecorder, Server, shared_flags};
use crate::entity::leash::LeashHolder;
use crate::player::Player;
use base64::{Engine, engine::general_purpose::STANDARD};
use beichen_state::replay::RecordingProfile;
use rustc_hash::FxHasher;
use serde::Serialize;
use std::hash::{Hash, Hasher};

fn record(rec: &mut MatchRecorder, tick: u32, kind: &str, data: impl Serialize) {
    if let Ok(label) = serde_json::to_string(&data) && label.len() <= u16::MAX as usize {
        rec.push_marker(tick, kind.into(), label);
    }
}

#[derive(Serialize)]
struct Hud {
    slot: u16, hp: f32, absorption: f32, food: i32, saturation: f32, exhaustion: f32,
    xp: f32, level: i32, air: i32, frozen: i32, fire: i32, pose: i32, hand: i32, hotbar: i32,
}

#[derive(Serialize, Hash)]
struct Effect { id: u16, amp: i32, end: i64, ambient: bool, visible: bool, icon: bool }

fn expiration(tick: u32, duration: i32) -> i64 {
    if duration < 0 { -1 } else { i64::from(tick) + i64::from(duration) }
}

/// Dedup key for `v8.hud`. Excludes raw `exhaustion` (never displayed on HUD
/// and mutates on every sprint/jump/mine tick, which previously bypassed dedup
/// and dumped ~173 B JSON at 20 Hz per active player). Quantizes `saturation`
/// to 0.5-unit steps and `air`/`frozen`/`fire` to 1-second buckets while
/// keeping full-breath, dry/warm/unlit transitions, and all visible bars exact.
#[inline]
fn hud_change_key(h: &Hud) -> impl Hash {
    (
        (
            h.hp.to_bits(),
            h.absorption.to_bits(),
            h.food,
            (h.saturation * 2.0).round() as i32,
        ),
        (
            h.xp.to_bits(),
            h.level,
            h.air >= 300,
            h.air / 20,
            h.frozen > 0,
            h.frozen / 20,
            h.fire > 0,
            h.fire / 20,
            h.pose,
            h.hand,
            h.hotbar,
        ),
    )
}

#[inline]
fn entity_sample_due(profile: RecordingProfile, tick: u32) -> bool {
    match profile {
        RecordingProfile::Cinematic => true,
        RecordingProfile::Competitive => tick % 2 == 0,
        RecordingProfile::Standard | RecordingProfile::Compact => tick % 4 == 0,
    }
}

#[inline]
fn entity_quant_scales(profile: RecordingProfile) -> (f32, f32) {
    match profile {
        RecordingProfile::Cinematic => (4096.0, 16.0),
        RecordingProfile::Competitive => (16.0, 4.0),
        // 1/8 block & 0.25 deg suppresses gentle water-bobbing marker spam on
        // idle items and boats while keeping 5 Hz replay motion smooth.
        RecordingProfile::Standard | RecordingProfile::Compact => (8.0, 4.0),
    }
}

fn hud(run: &mut ActiveRunReplay, p: &Player, tick: u32, slot: u16) {
    let h = Hud {
        slot, hp: p.health, absorption: p.absorption, food: p.food, saturation: p.saturation,
        exhaustion: p.exhaustion, xp: p.xp_progress, level: p.xp_level, air: p.air_supply,
        frozen: p.ticks_frozen, fire: p.fire_ticks.max(0), pose: p.pose, hand: p.main_hand, hotbar: p.inventory.selected,
    };
    if run.fidelity.changed("hud", slot, hud_change_key(&h)) {
        record(&mut run.recorder, tick, "v8.hud", h);
    }
    let effects = || p.effects.values().take(64).map(|e| Effect {
        id: e.effect, amp: e.amplifier, end: expiration(tick, e.duration),
        ambient: e.ambient, visible: e.visible, icon: e.show_icon,
    });
    let mut hash = FxHasher::default();
    for e in effects() { e.hash(&mut hash); }
    if run.fidelity.changed("effects", slot, hash.finish()) {
        #[derive(Serialize)]
        struct Effects { slot: u16, effects: Vec<Effect> }
        record(&mut run.recorder, tick, "v8.effects", Effects { slot, effects: effects().collect() });
    }
}

// Only retain immutable texture identifiers, never the signed property, its
// timestamp, a URL from a custom skin service, or the real profile of a mask.
#[derive(Default, Debug, PartialEq)]
struct Textures { skin: Option<String>, cape: Option<String>, slim: bool }

fn textures(encoded: &str) -> Option<Textures> {
    let bytes = STANDARD.decode(encoded).ok()?;
    let root: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let props = root.get("textures")?;
    let get = |kind: &str| {
        let url = props.get(kind)?.get("url")?.as_str()?;
        let hash = url.strip_prefix("https://textures.minecraft.net/texture/")
            .or_else(|| url.strip_prefix("http://textures.minecraft.net/texture/"))?;
        ((32..=64).contains(&hash.len()) && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_owned())
    };
    Some(Textures { skin: get("SKIN"), cape: get("CAPE"), slim: props.pointer("/SKIN/metadata/model").and_then(|v| v.as_str()) == Some("slim") })
}

#[derive(Serialize)]
struct Appearance<'a> {
    slot: u16, team: &'a str, color: Option<char>, skin: Option<String>, cape: Option<String>, model: &'static str,
    layers: u8, hidden: bool, glow: bool, invisible: bool,
}

fn appearance(run: &mut ActiveRunReplay, p: &Player, tick: u32, slot: u16, team: &str, color: Option<char>) {
    let team = if team.is_empty() {
        run.participant_team.get(p.identity.uuid.as_bytes()).map_or("", String::as_str)
    } else { team };
    let glow = p.shared_flag_bits & shared_flags::GLOWING != 0;
    let invisible = p.shared_flag_bits & shared_flags::INVISIBLE != 0;
    let property = if p.skin_hidden { None } else {
        p.identity.properties.iter().find(|prop| prop.name == "textures" && prop.value.len() <= 16_384)
            .map(|prop| prop.value.as_str())
    };
    if !run.fidelity.changed("appearance", slot, (team, color, property, p.model_customisation, p.skin_hidden, glow, invisible)) { return; }
    let tex = property.and_then(textures).unwrap_or_default();
    let model = if tex.skin.is_none() { "default" } else if tex.slim { "slim" } else { "classic" };
    record(&mut run.recorder, tick, "v8.appearance", Appearance {
        slot, team, color, skin: tex.skin, cape: tex.cape, model, layers: p.model_customisation, hidden: p.skin_hidden, glow, invisible,
    });
}

#[derive(Serialize)]
struct Mount { slot: u16, eid: Option<i32>, seat: Option<usize>, steering: [i8; 2] }

#[derive(Serialize, Hash)]
#[serde(untagged)]
enum Leash { Entity(i32), Knot([i32; 3]) }

#[derive(Default, Serialize, Hash)]
struct Details {
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    left: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    right: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    leash: Option<Leash>,
}

#[derive(Serialize)]
struct Entity<'a> {
    eid: i32, generation: u32, dim: u8, kind: &'static str,
    x: f32, y: f32, z: f32, yaw: f32, pitch: f32,
    #[serde(skip_serializing_if = "empty")]
    passengers: &'a [Option<u16>],
    #[serde(skip_serializing_if = "empty")]
    riders: &'a [i32],
    #[serde(flatten)]
    details: Details,
}

fn empty<T>(slice: &&[T]) -> bool { slice.is_empty() }

fn leash(holder: Option<LeashHolder>, rec: &MatchRecorder) -> Option<Leash> {
    holder.map(|link| match link {
        LeashHolder::Entity(id) => Leash::Entity(id),
        LeashHolder::Knot(pos) => Leash::Knot([pos.x - rec.offset_x, pos.y, pos.z - rec.offset_z]),
    })
}

fn sample_entities(server: &mut Server, key: &str, tick: u32) {
    let state = &mut server.0;
    let Some(run) = state.services.replay.runs.get_mut(key) else { return };
    let rec = &mut run.recorder;
    let compact = run.profile == RecordingProfile::Compact;
    let (scale, angle_scale) = entity_quant_scales(run.profile);
    for binding in &run.levels {
        let store = &state.worlds.levels[binding.level_id.0 as usize].entities;
        let dim = binding.dim;
        for e in store.iter() {
            if e.removed { continue; }
            let mut details = Details::default();
            match &e.data {
                EntData::Boat(boat) => {
                    details.left = Some(boat.paddle_left);
                    details.right = Some(boat.paddle_right);
                    details.leash = leash(boat.leash.as_ref().and_then(|l| l.holder), rec);
                }
                EntData::Minecart(_) | EntData::MinecartTnt { .. } => {}
                EntData::Mob(m) if !e.passengers.is_empty() || (!compact && m.leash.is_some()) => {
                    details.leash = leash(m.leash.as_ref().and_then(|l| l.holder), rec);
                }
                EntData::Item { stack, thrower, .. } if !compact => {
                    details.item = Some(stack.item.0);
                    details.count = Some(stack.count);
                    details.owner = thrower.as_ref().and_then(|id| rec.slot_of(id.as_bytes()));
                }
                EntData::Orb { value, count, .. } if !compact => {
                    details.value = Some(*value);
                    details.count = Some(*count);
                }
                EntData::FallingBlock { state, .. } if !compact => details.state = Some(*state),
                _ => continue,
            }
            let (bx, by, bz) = (e.pos.x.floor() as i32, e.pos.y.floor() as i32, e.pos.z.floor() as i32);
            if !binding.region.contains(bx, by, bz) || !run.fidelity.near(dim, bx, bz) { continue; }
            let riders = &e.passengers[..e.passengers.len().min(16)];
            let mut seats = [None; 16];
            let passengers = &mut seats[..riders.len()];
            for (seat, rider) in passengers.iter_mut().zip(riders) {
                *seat = state.players.players.get(rider).and_then(|p| rec.slot_of(p.identity.uuid.as_bytes()));
            }
            let kind = e.kind.type_name();
            let x = (e.pos.x - rec.offset_x as f64) as f32;
            let y = e.pos.y as f32;
            let z = (e.pos.z - rec.offset_z as f64) as f32;
            let pose = [x, y, z].map(|v| (v * scale).round() as i64);
            let angles = [e.y_rot, e.x_rot].map(|v| (v * angle_scale).round() as i32);
            let Some(generation) = run.fidelity.entity_changed(e.eid, *e.uuid.as_bytes(), tick,
                (dim, kind, pose, angles, riders, &*passengers, &details)) else { continue };
            record(rec, tick, "v8.entity", Entity {
                eid: e.eid, generation, dim, kind, x, y, z, yaw: e.y_rot, pitch: e.x_rot, passengers, riders, details,
            });
        }
    }
    run.fidelity.finish_entities(rec, tick);
}

pub(super) fn sample(server: &mut Server, key: &str) {
    let state = &mut server.0;
    let Some(run) = state.services.replay.runs.get_mut(key) else { return };
    let tick = run.recorder.rel_tick(state.core.tick_count);
    let sample_ents = entity_sample_due(run.profile, tick);
    if run.profile == RecordingProfile::Cinematic {
        run.fidelity.flush_cues(&mut run.recorder, tick);
    }
    for p in state.players.players.values() {
        let Some(slot) = run.recorder.slot_of(p.identity.uuid.as_bytes()) else { continue };
        let Some(dim) = run.dim_for_level(p.level) else { continue };
        if sample_ents && !p.dead && p.gamemode != 3 {
            run.fidelity.anchor(dim, p.pos.x.floor() as i32, p.pos.z.floor() as i32);
        }
        let seat = p.vehicle.and_then(|id| state.worlds.levels[p.level.0 as usize].entities.get(id))
            .and_then(|e| e.passengers.iter().position(|&id| id == p.eid));
        let steering = if seat == Some(0) {
            [p.input_right as i8 - p.input_left as i8, p.input_forward as i8 - p.input_backward as i8]
        } else { [0, 0] };
        if run.fidelity.changed("mount", slot, (p.vehicle, seat, steering)) {
            record(&mut run.recorder, tick, "v8.mount", Mount { slot, eid: p.vehicle, seat, steering });
        }
        if run.profile == RecordingProfile::Compact { continue; }
        hud(run, p, tick, slot);
        run.fidelity.menu(&mut run.recorder, tick, slot, p);
        let (team, color) = state.players.scoreboard.team_of(&p.identity.name)
            .map_or(("", None), |(name, team)| (name, team.color));
        appearance(run, p, tick, slot, team, color);
    }
    if sample_ents {
        sample_entities(server, key, tick);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_decay_is_not_a_change_but_refresh_is() {
        assert_eq!(expiration(50, 20), expiration(51, 19));
        assert_ne!(expiration(50, 20), expiration(51, 20));
        assert_eq!(expiration(u32::MAX, -1), -1);
        assert_eq!(expiration(u32::MAX, 1), 1_i64 << 32);
    }

    #[test]
    fn texture_refs_exclude_untrusted_locations_and_profile_identity() {
        let hash = "f".repeat(64);
        let profile = serde_json::json!({"profileName":"private", "textures": {
            "SKIN":{"url":format!("https://textures.minecraft.net/texture/{hash}"),"metadata":{"model":"slim"}},
            "CAPE":{"url":format!("https://example.org/texture/{hash}")}
        }});
        let encoded = STANDARD.encode(profile.to_string());
        assert_eq!(textures(&encoded), Some(Textures { skin: Some(hash), cape: None, slim: true }));
        assert_eq!(textures("not base64"), None);
    }

    #[test]
    fn hud_change_key_ignores_exhaustion_churn_and_tracks_visible_changes() {
        let mut h = Hud {
            slot: 3, hp: 20.0, absorption: 0.0, food: 20, saturation: 20.0,
            exhaustion: 0.103, xp: 0.0, level: 0, air: 300, frozen: 0, fire: 0,
            pose: 0, hand: 0, hotbar: 6,
        };
        let mut state = beichen_state::replay::FidelityState::default();
        assert!(state.changed("hud", h.slot, hud_change_key(&h)));
        h.exhaustion = 0.156;
        assert!(!state.changed("hud", h.slot, hud_change_key(&h)));
        h.food = 19;
        assert!(state.changed("hud", h.slot, hud_change_key(&h)));
        // Fire ticking down inside the same 1-second bucket doesn't spam.
        h.fire = 29;
        assert!(state.changed("hud", h.slot, hud_change_key(&h)));
        h.fire = 28;
        assert!(!state.changed("hud", h.slot, hud_change_key(&h)));
        h.fire = 0;
        assert!(state.changed("hud", h.slot, hud_change_key(&h)));
    }

    #[test]
    fn entity_sampling_stride_and_quantization_match_profile() {
        assert!(entity_sample_due(RecordingProfile::Cinematic, 1));
        assert!(entity_sample_due(RecordingProfile::Competitive, 2));
        assert!(!entity_sample_due(RecordingProfile::Competitive, 1));
        assert!(entity_sample_due(RecordingProfile::Standard, 4));
        assert!(!entity_sample_due(RecordingProfile::Standard, 2));
        assert_eq!(entity_quant_scales(RecordingProfile::Cinematic), (4096.0, 16.0));
        assert_eq!(entity_quant_scales(RecordingProfile::Competitive), (16.0, 4.0));
        assert_eq!(entity_quant_scales(RecordingProfile::Standard), (8.0, 4.0));
    }
}
