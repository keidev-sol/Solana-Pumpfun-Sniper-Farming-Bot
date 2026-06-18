//! Exit trigger evaluation. Pure logic: given a live `StateSnapshot` and the
//! configured thresholds, decide whether (and why) to exit. The first armed
//! trigger that fires wins; evaluation order is fixed and documented below.

use crate::config::ExitCfg;
use crate::state::StateSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitTrigger {
    Price,
    MarketCap,
    NetInflow,
    Trailing,
    Time,
    None,
}

impl ExitTrigger {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExitTrigger::Price => "price",
            ExitTrigger::MarketCap => "mcap",
            ExitTrigger::NetInflow => "net_inflow",
            ExitTrigger::Trailing => "trailing",
            ExitTrigger::Time => "time",
            ExitTrigger::None => "none",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExitDecision {
    pub trigger: ExitTrigger,
    pub fired: bool,
    pub detail: String,
}

impl ExitDecision {
    fn fire(trigger: ExitTrigger, detail: String) -> Self {
        Self { trigger, fired: true, detail }
    }
    fn hold() -> Self {
        Self { trigger: ExitTrigger::None, fired: false, detail: String::new() }
    }
}

/// Evaluate all armed triggers against a snapshot.
///
/// Order: price -> market cap -> net inflow -> trailing stop -> time stop.
/// A threshold of 0 (or 0s) means that trigger is disarmed.
pub fn evaluate(
    snap: &StateSnapshot,
    cfg: &ExitCfg,
    decimals: u8,
    now_unix: i64,
) -> ExitDecision {
    // Never exit a position we don't hold.
    if snap.position.tokens == 0 {
        return ExitDecision::hold();
    }

    // (a) absolute price target
    if cfg.price_target_sol > 0.0 && snap.price_sol >= cfg.price_target_sol {
        return ExitDecision::fire(
            ExitTrigger::Price,
            format!("price {:.10} >= target {:.10} SOL", snap.price_sol, cfg.price_target_sol),
        );
    }

    // (b) market-cap target (USD if sol_usd configured, else SOL)
    if cfg.mcap_target > 0.0 && snap.mcap_quote >= cfg.mcap_target {
        return ExitDecision::fire(
            ExitTrigger::MarketCap,
            format!("mcap {:.2} >= target {:.2}", snap.mcap_quote, cfg.mcap_target),
        );
    }

    // (c) net inflow from other wallets
    if cfg.net_inflow_target_sol > 0.0 && snap.net_inflow_sol >= cfg.net_inflow_target_sol {
        return ExitDecision::fire(
            ExitTrigger::NetInflow,
            format!(
                "net inflow {:.4} >= target {:.4} SOL",
                snap.net_inflow_sol, cfg.net_inflow_target_sol
            ),
        );
    }

    // (d) trailing stop after peak — only armed once we're up enough.
    if cfg.trailing_stop_pct > 0.0 {
        let cost_basis = snap.position.cost_basis_sol(decimals);
        let arm_threshold = cost_basis * (1.0 + cfg.trailing_arm_min_gain_pct);
        let armed = cost_basis > 0.0 && snap.peak_price_sol >= arm_threshold;
        if armed {
            let stop_price = snap.peak_price_sol * (1.0 - cfg.trailing_stop_pct);
            if snap.price_sol <= stop_price {
                return ExitDecision::fire(
                    ExitTrigger::Trailing,
                    format!(
                        "price {:.10} <= trailing stop {:.10} (peak {:.10}, -{:.0}%)",
                        snap.price_sol, stop_price, snap.peak_price_sol, cfg.trailing_stop_pct * 100.0
                    ),
                );
            }
        }
    }

    // (e) hard time stop
    if cfg.max_hold_seconds > 0 && snap.position.entered_at > 0 {
        let held = now_unix - snap.position.entered_at;
        if held >= cfg.max_hold_seconds as i64 {
            return ExitDecision::fire(
                ExitTrigger::Time,
                format!("held {}s >= max {}s", held, cfg.max_hold_seconds),
            );
        }
    }

    ExitDecision::hold()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Position;

    fn snap(price: f64, peak: f64, inflow: f64, tokens: u64, cost_lamports: u64) -> StateSnapshot {
        let mut p = Position::default();
        p.tokens = tokens;
        p.cost_lamports = cost_lamports;
        p.peak_price_sol = peak;
        p.entered_at = 1000;
        StateSnapshot {
            mint: "M".into(),
            slot: 1,
            price_sol: price,
            mcap_sol: price * 1e9,
            mcap_quote: price * 1e9,
            net_inflow_sol: inflow,
            peak_price_sol: peak,
            position: p,
            unrealized_pnl_sol: 0.0,
            realized_pnl_sol: 0.0,
        }
    }

    fn cfg() -> ExitCfg {
        ExitCfg {
            price_target_sol: 0.0,
            mcap_target: 0.0,
            net_inflow_target_sol: 0.0,
            trailing_stop_pct: 0.0,
            trailing_arm_min_gain_pct: 0.5,
            max_hold_seconds: 0,
        }
    }

    #[test]
    fn no_position_never_fires() {
        let mut c = cfg();
        c.net_inflow_target_sol = 1.0;
        let d = evaluate(&snap(0.001, 0.001, 5.0, 0, 0), &c, 6, 2000);
        assert!(!d.fired);
    }

    #[test]
    fn net_inflow_fires() {
        let mut c = cfg();
        c.net_inflow_target_sol = 5.0;
        let d = evaluate(&snap(0.001, 0.001, 5.5, 1_000_000, 500_000_000), &c, 6, 2000);
        assert!(d.fired);
        assert_eq!(d.trigger, ExitTrigger::NetInflow);
    }

    #[test]
    fn trailing_arms_then_fires() {
        let mut c = cfg();
        c.trailing_stop_pct = 0.25;
        // cost basis: 0.5 SOL for 1e6 raw tokens (6 dec) -> 1.0 tokens -> 0.5 SOL/token
        // peak must reach >= 0.75; set peak 1.0 (up 100%), price retraces to 0.7 (<0.75 stop)
        let d = evaluate(&snap(0.7, 1.0, 0.0, 1_000_000, 500_000_000), &c, 6, 2000);
        assert!(d.fired);
        assert_eq!(d.trigger, ExitTrigger::Trailing);
    }

    #[test]
    fn trailing_not_armed_below_min_gain() {
        let mut c = cfg();
        c.trailing_stop_pct = 0.25;
        // peak only at cost basis (0.5) — below arm threshold 0.75 — must not fire.
        let d = evaluate(&snap(0.4, 0.5, 0.0, 1_000_000, 500_000_000), &c, 6, 2000);
        assert!(!d.fired);
    }
}
