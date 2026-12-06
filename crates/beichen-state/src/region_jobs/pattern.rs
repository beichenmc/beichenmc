//! Weighted block-state patterns and `replace` masks, as a `region-jobs` job
//! receives them.
//!
//! - Pattern: `(weight, state)` entries (`60%stone,40%andesite` arrives as
//!   `[(60, stone), (40, andesite)]`). Each cell draws from the job's seeded
//!   [`GameRng`], so one job's result is reproducible.
//! - Mask: block-state entries. An entry without properties matches the block
//!   type; listed properties narrow the match.
//!
//! The guest does the WorldEdit syntax; the host checks each state.

use mc_data::block::{state_from_name_and_props, Block, BlockState};
use mc_random::GameRng;

use crate::block_state_parse::parse_block_state;

/// Weighted block-state pattern: cumulative weights, in input order.
#[derive(Clone, Debug)]
pub struct Pattern {
    /// `(cumulative weight, state)`.
    parts: Vec<(f64, BlockState)>,
    total: f64,
}

impl Pattern {
    /// A pattern from `(weight, state)` pairs. Weights need not sum to 100, but
    /// each must be finite and positive, and there must be at least one entry.
    pub fn from_weighted(weighted: Vec<(f64, BlockState)>) -> Result<Self, String> {
        if weighted.is_empty() {
            return Err("Empty pattern".into());
        }
        let mut parts = Vec::with_capacity(weighted.len());
        let mut total = 0.0f64;
        for (weight, state) in weighted {
            if !weight.is_finite() || weight <= 0.0 {
                return Err(format!("Weight must be positive, got {weight}"));
            }
            total += weight;
            parts.push((total, state));
        }
        Ok(Self { parts, total })
    }

    /// The state for one cell. A single-entry pattern never touches `rng`.
    pub fn pick(&self, rng: &mut GameRng) -> BlockState {
        if self.parts.len() == 1 {
            return self.parts[0].1;
        }
        let r = rng.next_f64() * self.total;
        self.parts
            .iter()
            .find(|(cum, _)| r < *cum)
            .map(|(_, s)| *s)
            .unwrap_or_else(|| self.parts[self.parts.len() - 1].1)
    }
}

/// `replace` mask: any-of block-state matchers.
#[derive(Clone, Debug)]
pub struct Mask {
    entries: Vec<(Block, Vec<(String, String)>)>,
}

impl Mask {
    /// A mask from block-state entries: `name` or `name[key=value,...]`, with
    /// the `minecraft:` namespace optional. An empty list is refused.
    pub fn from_entries(texts: &[String]) -> Result<Self, String> {
        let mut entries = Vec::with_capacity(texts.len());
        for token in texts {
            let (name, props) = match token.split_once('[') {
                Some((n, rest)) => {
                    let rest = rest
                        .strip_suffix(']')
                        .ok_or_else(|| format!("Unclosed property list in '{token}'"))?;
                    let mut props = Vec::new();
                    if !rest.is_empty() {
                        for kv in rest.split(',') {
                            let (k, v) = kv
                                .split_once('=')
                                .ok_or_else(|| format!("Bad property '{kv}' in '{token}'"))?;
                            props.push((k.to_string(), v.to_string()));
                        }
                    }
                    (n, props)
                }
                None => (token.as_str(), Vec::new()),
            };
            let full = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
            let block = Block::from_name(&full).ok_or_else(|| format!("Unknown block '{name}'"))?;
            for (k, v) in &props {
                state_from_name_and_props(&full, &[(k.as_str(), v.as_str())])
                    .ok_or_else(|| format!("Bad property {k}={v} for '{name}'"))?;
            }
            entries.push((block, props));
        }
        if entries.is_empty() {
            return Err("Empty mask".into());
        }
        Ok(Self { entries })
    }

    pub fn matches(&self, state: BlockState) -> bool {
        let block = state.block();
        self.entries.iter().any(|(b, props)| {
            *b == block && props.iter().all(|(k, v)| state.property(k) == Some(v.as_str()))
        })
    }
}

/// Parse a block-state string for a job's cell, as `parse_block_state` does.
pub fn state_of(text: &str) -> Result<BlockState, String> {
    parse_block_state(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(s: &str) -> BlockState {
        parse_block_state(s).expect("state")
    }

    #[test]
    fn single_entry_pattern_returns_its_state() {
        let p = Pattern::from_weighted(vec![(1.0, st("stone"))]).expect("pattern");
        let mut rng = GameRng::from_seed(7);
        assert_eq!(p.pick(&mut rng), st("stone"));
    }

    #[test]
    fn weights_must_be_positive_and_finite() {
        assert!(Pattern::from_weighted(vec![]).is_err());
        assert!(Pattern::from_weighted(vec![(0.0, st("stone"))]).is_err());
        assert!(Pattern::from_weighted(vec![(f64::NAN, st("stone"))]).is_err());
        assert!(Pattern::from_weighted(vec![(-1.0, st("stone"))]).is_err());
    }

    #[test]
    fn mask_entry_without_properties_matches_the_block_type() {
        let m = Mask::from_entries(&["oak_log".to_string()]).expect("mask");
        assert!(m.matches(st("oak_log[axis=x]")));
        assert!(!m.matches(st("stone")));
    }

    #[test]
    fn mask_properties_narrow_the_match() {
        let m = Mask::from_entries(&["oak_log[axis=x]".to_string()]).expect("mask");
        assert!(m.matches(st("oak_log[axis=x]")));
        assert!(!m.matches(st("oak_log[axis=y]")));
    }

    #[test]
    fn mask_refuses_an_empty_list_and_an_unknown_block() {
        assert!(Mask::from_entries(&[]).is_err());
        assert!(Mask::from_entries(&["not_a_block".to_string()]).is_err());
    }
}
