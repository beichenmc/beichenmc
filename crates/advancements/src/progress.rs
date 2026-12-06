//! Per-player progress: `AdvancementProgress` and `CriterionProgress` (26.2), and the save
//! codec of `AdvancementProgress.CODEC`.
//!
//! A criterion is done when it has an obtained time. Requirements are not stored on the
//! progress (vanilla caches them in `update`): callers pass the advancement's requirements to
//! the methods that need them, so 1688 progress records do not each hold a copy.
//!
//! Save format (`<world>/players/advancements/<uuid>.json`, `PlayerAdvancements.Data`):
//! `{"DataVersion": N, "<advancement id>": {"criteria": {"<name>": "yyyy-MM-dd HH:mm:ss Z"}, "done": bool}}`.
//! Obtained times are written in UTC (`+0000`); vanilla writes the server's zone. The offset is
//! part of the string, so vanilla reads the same instant back.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::model::{AdvancementRequirements, ParseError};

/// `CriterionProgress`: `obtained` is the epoch millisecond the criterion was granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CriterionProgress {
    pub obtained: Option<i64>,
}

impl CriterionProgress {
    /// `CriterionProgress.isDone`.
    pub fn is_done(&self) -> bool {
        self.obtained.is_some()
    }
}

/// `AdvancementProgress`: criterion name → progress, for one advancement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdvancementProgress {
    criteria: BTreeMap<String, CriterionProgress>,
}

impl AdvancementProgress {
    /// `AdvancementProgress()` — no criteria started yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// `AdvancementProgress.update(requirements)`: drop criteria the advancement no longer names
    /// and start every named one that is missing.
    pub fn update(&mut self, requirements: &AdvancementRequirements) {
        let names = requirements.names();
        self.criteria.retain(|k, _| names.contains(k.as_str()));
        for name in names {
            self.criteria.entry(name.to_owned()).or_default();
        }
    }

    /// `AdvancementProgress.isDone`: the requirements are satisfied.
    pub fn is_done(&self, requirements: &AdvancementRequirements) -> bool {
        requirements.test(|n| self.is_criterion_done(n))
    }

    /// `AdvancementProgress.hasProgress`: at least one criterion is done.
    pub fn has_progress(&self) -> bool {
        self.criteria.values().any(CriterionProgress::is_done)
    }

    /// `getCriterion(name)`.
    pub fn criterion(&self, name: &str) -> Option<&CriterionProgress> {
        self.criteria.get(name)
    }

    /// `isCriterionDone(name)`.
    pub fn is_criterion_done(&self, name: &str) -> bool {
        self.criteria.get(name).is_some_and(CriterionProgress::is_done)
    }

    /// `grantProgress(name)`: `true` if the criterion exists and was not done.
    pub fn grant(&mut self, name: &str, now_ms: i64) -> bool {
        match self.criteria.get_mut(name) {
            Some(c) if !c.is_done() => {
                c.obtained = Some(now_ms);
                true
            }
            _ => false,
        }
    }

    /// `revokeProgress(name)`: `true` if the criterion exists and was done.
    pub fn revoke(&mut self, name: &str) -> bool {
        match self.criteria.get_mut(name) {
            Some(c) if c.is_done() => {
                c.obtained = None;
                true
            }
            _ => false,
        }
    }

    /// `getRemainingCriteria()`, in name order.
    pub fn remaining(&self) -> Vec<String> {
        self.criteria.iter().filter(|(_, c)| !c.is_done()).map(|(k, _)| k.clone()).collect()
    }

    /// `getCompletedCriteria()`, in name order.
    pub fn completed(&self) -> Vec<String> {
        self.criteria.iter().filter(|(_, c)| c.is_done()).map(|(k, _)| k.clone()).collect()
    }

    /// Every criterion, done or not, in name order (the network form).
    pub fn criteria(&self) -> impl Iterator<Item = (&str, &CriterionProgress)> {
        self.criteria.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// `AdvancementProgress.CODEC` encode. `done` is the requirements' verdict (`isDone`).
    pub fn to_json(&self, done: bool) -> Value {
        let mut criteria = Map::new();
        for (name, c) in &self.criteria {
            if let Some(ms) = c.obtained {
                criteria.insert(name.clone(), Value::String(format_obtained(ms)));
            }
        }
        let mut o = Map::new();
        o.insert("criteria".into(), Value::Object(criteria));
        o.insert("done".into(), Value::Bool(done));
        Value::Object(o)
    }

    /// `AdvancementProgress.CODEC` decode. `done` is ignored (vanilla recomputes it from the
    /// requirements); a missing `criteria` is an empty progress.
    pub fn from_json(v: &Value) -> Result<Self, ParseError> {
        let o = v.as_object().ok_or_else(|| ParseError("advancement progress must be an object".into()))?;
        let mut criteria = BTreeMap::new();
        if let Some(c) = o.get("criteria") {
            let c = c.as_object().ok_or_else(|| ParseError("criteria must be an object".into()))?;
            for (name, when) in c {
                let s = when
                    .as_str()
                    .ok_or_else(|| ParseError(format!("criterion {name}: obtained time must be a string")))?;
                let ms = parse_obtained(s)
                    .ok_or_else(|| ParseError(format!("criterion {name}: bad obtained time {s:?}")))?;
                criteria.insert(name.clone(), CriterionProgress { obtained: Some(ms) });
            }
        }
        Ok(Self { criteria })
    }
}

/// `yyyy-MM-dd HH:mm:ss Z` (`AdvancementProgress.OBTAINED_TIME_FORMAT`), second precision, UTC.
pub fn format_obtained(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} +0000",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Inverse of [`format_obtained`]: any `±hhmm` offset is honoured. Returns epoch millis.
pub fn parse_obtained(s: &str) -> Option<i64> {
    let mut it = s.split_whitespace();
    let date = it.next()?;
    let time = it.next()?;
    let offset = it.next()?;
    if it.next().is_some() {
        return None;
    }
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    let mut tp = time.split(':');
    let hh: i64 = tp.next()?.parse().ok()?;
    let mm: i64 = tp.next()?.parse().ok()?;
    let ss: i64 = tp.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let sign = match offset.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = &offset[1..];
    if digits.len() != 4 {
        return None;
    }
    let oh: i64 = digits[..2].parse().ok()?;
    let om: i64 = digits[2..].parse().ok()?;
    let local = days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss;
    let utc = local - sign * (oh * 3600 + om * 60);
    Some(utc * 1000)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`] (H. Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obtained_time_round_trips_to_the_second() {
        // 2026-10-17 06:30:05 UTC
        let ms = 1_792_218_605_000i64;
        let s = format_obtained(ms);
        assert_eq!(s, format_obtained(parse_obtained(&s).unwrap()));
        assert_eq!(parse_obtained(&s), Some(ms));
        assert_eq!(parse_obtained("1970-01-01 00:00:00 +0000"), Some(0));
        // An offset is honoured: 02:00 at +0200 is midnight UTC.
        assert_eq!(parse_obtained("1970-01-01 02:00:00 +0200"), Some(0));
        assert_eq!(parse_obtained("1970-01-01 00:00:00 X0000"), None);
    }

    #[test]
    fn requirements_drive_done() {
        let req = AdvancementRequirements { groups: vec![vec!["a".into(), "b".into()], vec!["c".into()]] };
        let mut p = AdvancementProgress::new();
        p.update(&req);
        assert!(!p.is_done(&req));
        assert!(p.grant("c", 1));
        assert!(!p.is_done(&req));
        assert!(p.grant("b", 2));
        assert!(p.is_done(&req));
        assert!(!p.grant("b", 3), "already done");
        assert!(p.revoke("b"));
        assert!(!p.is_done(&req));
        assert_eq!(p.remaining(), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn json_round_trip_keeps_done_criteria_only() {
        let req = AdvancementRequirements { groups: vec![vec!["a".into()], vec!["b".into()]] };
        let mut p = AdvancementProgress::new();
        p.update(&req);
        p.grant("a", 1_000_000);
        let j = p.to_json(false);
        assert_eq!(j["done"], Value::Bool(false));
        assert_eq!(j["criteria"].as_object().unwrap().len(), 1, "only obtained criteria are saved");
        let back = AdvancementProgress::from_json(&j).unwrap();
        assert!(back.is_criterion_done("a"));
        assert!(!back.is_criterion_done("b"));
        assert_eq!(back.criterion("a").unwrap().obtained, Some(1_000_000 / 1000 * 1000));
    }
}
