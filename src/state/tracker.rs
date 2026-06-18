//! Price/state tracker. Folds the classified-trade stream into a live view of:
//!   * the current spot price (from the latest bonding-curve reserves),
//!   * our position (token balance, cost basis, realized + unrealized PnL),
//!   * the net SOL inflow from *other* wallets (the exit "net inflow" signal),
//!   * the peak price since launch (for the trailing stop).
//!
//! Pure and synchronous: feed it `ClassifiedTrade`s, read a `StateSnapshot`.
//! Persistence/IO lives in the consumer loop (`state::mod`).

use crate::pumpfun::bonding_curve::{CurveState, LAMPORTS_PER_SOL};
use crate::types::{ClassifiedTrade, Position, Side};

#[derive(Debug, Clone)]
pub struct StateSnapshot {
    pub mint: String,
    pub slot: u64,
    pub price_sol: f64,
    pub mcap_sol: f64,
    /// Market cap in USD if a SOL/USD price is configured, else equals mcap_sol.
    pub mcap_quote: f64,
    pub net_inflow_sol: f64,
    pub peak_price_sol: f64,
    pub position: Position,
    pub unrealized_pnl_sol: f64,
    pub realized_pnl_sol: f64,
}

pub struct StateTracker {
    mint: String,
    decimals: u8,
    sol_usd: f64,
    position: Position,
    last_curve: Option<CurveState>,
    last_slot: u64,
}

impl StateTracker {
    pub fn new(mint: String, decimals: u8, sol_usd: f64, position: Position) -> Self {
        Self {
            mint,
            decimals,
            sol_usd,
            position,
            last_curve: None,
            last_slot: 0,
        }
    }

    pub fn position(&self) -> &Position {
        &self.position
    }

    /// Fold one trade into the running state.
    pub fn apply(&mut self, t: &ClassifiedTrade) {
        self.last_curve = Some(t.curve);
        self.last_slot = t.slot;

        match (t.side, t.is_dev) {
            // Our own buys grow the position & cost basis.
            (Side::Buy, true) => {
                self.position.tokens = self.position.tokens.saturating_add(t.token_amount);
                self.position.cost_lamports =
                    self.position.cost_lamports.saturating_add(t.sol_lamports);
                if self.position.entered_at == 0 {
                    self.position.entered_at = t.block_time;
                }
            }
            // Our own sells shrink the position & realize SOL.
            (Side::Sell, true) => {
                self.position.tokens = self.position.tokens.saturating_sub(t.token_amount);
                self.position.realized_lamports =
                    self.position.realized_lamports.saturating_add(t.sol_lamports);
            }
            // Other wallets buying in is the net-inflow signal.
            (Side::Buy, false) => {
                self.position.others_inflow_lamports = self
                    .position
                    .others_inflow_lamports
                    .saturating_add(t.sol_lamports);
            }
            // Other wallets selling: we don't subtract from inflow (net inflow is
            // a "money brought in" gauge, not a flow balance). Tracked separately
            // if needed; left as a deliberate no-op.
            (Side::Sell, false) => {}
        }

        // Track the peak using the live spot price after this trade.
        let price = t.price_sol;
        if price > self.position.peak_price_sol {
            self.position.peak_price_sol = price;
        }
    }

    pub fn current_price(&self) -> f64 {
        self.last_curve
            .map(|c| c.price_sol_per_token(self.decimals))
            .unwrap_or(0.0)
    }

    pub fn snapshot(&self) -> StateSnapshot {
        let price = self.current_price();
        let mcap_sol = self
            .last_curve
            .map(|c| c.market_cap_sol(self.decimals))
            .unwrap_or(0.0);
        let mcap_quote = if self.sol_usd > 0.0 {
            mcap_sol * self.sol_usd
        } else {
            mcap_sol
        };
        let net_inflow_sol = self.position.others_inflow_lamports as f64 / LAMPORTS_PER_SOL as f64;
        let realized_pnl_sol =
            (self.position.realized_lamports as i128 - self.position.cost_lamports as i128) as f64
                / LAMPORTS_PER_SOL as f64;
        StateSnapshot {
            mint: self.mint.clone(),
            slot: self.last_slot,
            price_sol: price,
            mcap_sol,
            mcap_quote,
            net_inflow_sol,
            peak_price_sol: self.position.peak_price_sol,
            position: self.position.clone(),
            unrealized_pnl_sol: self.position.unrealized_pnl_sol(price, self.decimals),
            realized_pnl_sol,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SniperLabel;

    fn curve(vsol: u64, vtok: u64) -> CurveState {
        CurveState {
            virtual_sol_reserves: vsol,
            virtual_token_reserves: vtok,
            real_sol_reserves: 0,
            real_token_reserves: 0,
            token_total_supply: 1_000_000_000_000_000,
            complete: false,
        }
    }

    fn trade(side: Side, is_dev: bool, sol: u64, tokens: u64, price: f64, c: CurveState) -> ClassifiedTrade {
        ClassifiedTrade {
            mint: "M".into(),
            signature: "sig".into(),
            slot: 1,
            block_time: 100,
            side,
            trader: "T".into(),
            sol_lamports: sol,
            token_amount: tokens,
            curve: c,
            price_sol: price,
            label: SniperLabel::None,
            is_dev,
        }
    }

    #[test]
    fn dev_buy_sets_cost_basis_and_others_inflow_accumulates() {
        let mut t = StateTracker::new("M".into(), 6, 0.0, Position::default());
        t.apply(&trade(Side::Buy, true, 500_000_000, 1_000_000_000, 0.0005, curve(30_500_000_000, 1_072_000_000_000_000)));
        t.apply(&trade(Side::Buy, false, 2_000_000_000, 0, 0.0006, curve(32_500_000_000, 1_070_000_000_000_000)));
        let s = t.snapshot();
        assert_eq!(s.position.tokens, 1_000_000_000);
        assert!((s.net_inflow_sol - 2.0).abs() < 1e-9);
        assert!(s.peak_price_sol >= 0.0006);
    }
}
