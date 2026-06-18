//! Domain types shared across modules. These are the "wire" shapes that flow
//! Yellowstone -> detector -> Redis -> price tracker / exit engine -> Postgres.

use serde::{Deserialize, Serialize};

use crate::pumpfun::bonding_curve::CurveState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

/// Why a buyer was flagged. Multiple reasons can apply; we keep the strongest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SniperLabel {
    /// Bought within the configured window of curve creation.
    FastEntry,
    /// Seen sniping many distinct tokens with the same pattern.
    SerialSniper,
    /// Both fast entry and serial behavior.
    FastAndSerial,
    /// Not flagged.
    None,
}

impl SniperLabel {
    pub fn is_sniper(&self) -> bool {
        !matches!(self, SniperLabel::None)
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            SniperLabel::FastEntry => "fast_entry",
            SniperLabel::SerialSniper => "serial_sniper",
            SniperLabel::FastAndSerial => "fast_and_serial",
            SniperLabel::None => "none",
        }
    }
}

/// A fully classified trade event. This is what gets pushed to the Redis stream
/// and persisted to Postgres.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassifiedTrade {
    pub mint: String,
    pub signature: String,
    pub slot: u64,
    /// Unix seconds from the on-chain event timestamp (may be 0 if unknown).
    pub block_time: i64,
    pub side: Side,
    pub trader: String,
    pub sol_lamports: u64,
    pub token_amount: u64,
    /// Post-trade reserves as reported by the program event.
    pub curve: CurveState,
    /// SOL per whole token after this trade.
    pub price_sol: f64,
    pub label: SniperLabel,
    /// True if this trade was made by our own dev wallet.
    pub is_dev: bool,
}

/// Our live position, tracked by the price/state module.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Position {
    pub mint: String,
    /// Raw token units we hold.
    pub tokens: u64,
    /// Total lamports spent acquiring the position (cost basis).
    pub cost_lamports: u64,
    /// Total lamports realized from sells so far.
    pub realized_lamports: u64,
    /// Highest price seen since launch (for trailing stop).
    pub peak_price_sol: f64,
    /// Total SOL (lamports) bought in by OTHER wallets (net inflow signal).
    pub others_inflow_lamports: u64,
    /// Unix seconds when we entered (first dev buy seen). 0 if not yet.
    pub entered_at: i64,
}

impl Position {
    /// Average cost basis in SOL per whole token, given decimals.
    pub fn cost_basis_sol(&self, decimals: u8) -> f64 {
        if self.tokens == 0 {
            return 0.0;
        }
        let sol = self.cost_lamports as f64 / 1e9;
        let tokens = self.tokens as f64 / 10f64.powi(decimals as i32);
        sol / tokens
    }

    /// Unrealized PnL in SOL at the given spot price.
    pub fn unrealized_pnl_sol(&self, price_sol: f64, decimals: u8) -> f64 {
        let tokens = self.tokens as f64 / 10f64.powi(decimals as i32);
        let market_value = tokens * price_sol;
        market_value - (self.cost_lamports as f64 / 1e9)
    }
}
