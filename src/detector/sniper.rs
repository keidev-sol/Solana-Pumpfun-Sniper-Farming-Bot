//! Sniper-behavior heuristics. Pure classification logic — the detector loop
//! supplies the cross-token history (from Postgres) and per-mint first-seen
//! bookkeeping (from Redis).
//!
//! Two independent signals combine into a `SniperLabel`:
//!  * **Fast entry** — the buy landed within `sniper_window_ms` of the curve's
//!    creation slot. Slots are ~400ms, so we convert the window to a slot delta
//!    and also honor the coarser block-time delta when available.
//!  * **Serial sniper** — this wallet has been flagged sniping at least
//!    `serial_sniper_min_tokens` *distinct* tokens historically.

use crate::config::DetectorCfg;
use crate::types::SniperLabel;

/// Approximate Solana slot time. Used to translate a millisecond window into a
/// slot delta for sub-second-resolution fast-entry detection.
const APPROX_SLOT_MS: u64 = 400;

#[derive(Debug, Clone, Copy)]
pub struct LaunchAnchor {
    pub slot: u64,
    /// On-chain unix seconds at creation (0 if unknown).
    pub time: i64,
}

pub struct Classifier {
    pub cfg: DetectorCfg,
    pub anchor: LaunchAnchor,
}

impl Classifier {
    pub fn new(cfg: DetectorCfg, anchor: LaunchAnchor) -> Self {
        Self { cfg, anchor }
    }

    /// Is this buy a "fast entry" relative to launch?
    pub fn is_fast_entry(&self, buy_slot: u64, buy_time: i64) -> bool {
        let slot_window = (self.cfg.sniper_window_ms / APPROX_SLOT_MS).max(1);
        let slot_delta = buy_slot.saturating_sub(self.anchor.slot);
        if slot_delta <= slot_window {
            return true;
        }
        // Block-time fallback (1s resolution) — only treat as fast if within the
        // same or next second of launch and the window allows it.
        if self.anchor.time > 0 && buy_time > 0 {
            let ms = (buy_time - self.anchor.time).max(0) as u64 * 1000;
            return ms <= self.cfg.sniper_window_ms;
        }
        false
    }

    /// Combine the live signals into a label.
    ///
    /// * `fast` — result of `is_fast_entry`.
    /// * `tokens_sniped_history` — distinct tokens this wallet has been flagged
    ///   sniping before this event (from `wallet_stats`).
    pub fn classify(&self, fast: bool, tokens_sniped_history: i64) -> SniperLabel {
        let serial = tokens_sniped_history >= self.cfg.serial_sniper_min_tokens;
        match (fast, serial) {
            (true, true) => SniperLabel::FastAndSerial,
            (true, false) => SniperLabel::FastEntry,
            (false, true) => SniperLabel::SerialSniper,
            (false, false) => SniperLabel::None,
        }
    }

    /// Ignore dust below the configured floor.
    pub fn is_dust(&self, sol_lamports: u64) -> bool {
        sol_lamports < self.cfg.min_sol_lamports
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DetectorCfg {
        DetectorCfg {
            sniper_window_ms: 1500,
            min_sol_lamports: 1_000_000,
            cross_token_lookback_launches: 200,
            serial_sniper_min_tokens: 3,
        }
    }

    #[test]
    fn same_slot_buy_is_fast() {
        let c = Classifier::new(cfg(), LaunchAnchor { slot: 100, time: 0 });
        assert!(c.is_fast_entry(100, 0));
        assert!(c.is_fast_entry(103, 0)); // within ~1500ms / 400ms ≈ 3 slots
    }

    #[test]
    fn far_slot_buy_is_not_fast() {
        let c = Classifier::new(cfg(), LaunchAnchor { slot: 100, time: 0 });
        assert!(!c.is_fast_entry(120, 0));
    }

    #[test]
    fn serial_plus_fast() {
        let c = Classifier::new(cfg(), LaunchAnchor { slot: 100, time: 0 });
        assert_eq!(c.classify(true, 5), SniperLabel::FastAndSerial);
        assert_eq!(c.classify(false, 5), SniperLabel::SerialSniper);
        assert_eq!(c.classify(true, 0), SniperLabel::FastEntry);
        assert_eq!(c.classify(false, 0), SniperLabel::None);
    }
}
