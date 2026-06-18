//! Pump.fun constant-product bonding-curve math.
//!
//! The curve maintains *virtual* reserves (vSOL, vTokens) and *real* reserves.
//! Spot price and trade quotes use the virtual reserves; the real token reserve
//! caps how many tokens can still be bought before the curve "completes" and
//! migrates to the AMM.
//!
//! All math uses u128 intermediates to avoid overflow. Lamports and raw token
//! units (token has `decimals` decimals) are used throughout; conversion to
//! whole-unit SOL/token prices happens only at the reporting boundary.

use serde::{Deserialize, Serialize};

pub const LAMPORTS_PER_SOL: u64 = 1_000_000_000;

/// A snapshot of the curve's reserves at a point in time. This mirrors the
/// fields decoded from the on-chain `BondingCurve` account.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CurveState {
    pub virtual_token_reserves: u64,
    pub virtual_sol_reserves: u64,
    pub real_token_reserves: u64,
    pub real_sol_reserves: u64,
    pub token_total_supply: u64,
    pub complete: bool,
}

/// Result of a quote, including the fee taken.
#[derive(Debug, Clone, Copy)]
pub struct Quote {
    /// Tokens received (buy) or SOL received (sell), in raw units / lamports.
    pub out_amount: u64,
    /// Fee paid, in lamports.
    pub fee_lamports: u64,
}

impl CurveState {
    /// Spot price in lamports per *raw* token unit (vSOL / vTokens).
    pub fn price_lamports_per_raw_token(&self) -> f64 {
        if self.virtual_token_reserves == 0 {
            return 0.0;
        }
        self.virtual_sol_reserves as f64 / self.virtual_token_reserves as f64
    }

    /// Spot price in SOL per *whole* token, given token decimals.
    pub fn price_sol_per_token(&self, decimals: u8) -> f64 {
        let scale = 10f64.powi(decimals as i32);
        // (vSOL / 1e9 SOL) / (vTokens / 10^dec tokens)
        let sol = self.virtual_sol_reserves as f64 / LAMPORTS_PER_SOL as f64;
        let tokens = self.virtual_token_reserves as f64 / scale;
        if tokens == 0.0 { 0.0 } else { sol / tokens }
    }

    /// Fully-diluted market cap in SOL (price * total supply).
    pub fn market_cap_sol(&self, decimals: u8) -> f64 {
        let supply_whole = self.token_total_supply as f64 / 10f64.powi(decimals as i32);
        self.price_sol_per_token(decimals) * supply_whole
    }

    /// Quote a BUY: how many raw tokens you receive for `sol_in` lamports,
    /// charging `fee_bps`. The fee is taken from the SOL input (Pump.fun model).
    ///
    /// `tokens_out = (sol_in_after_fee * vTokens) / (vSOL + sol_in_after_fee)`,
    /// capped at `real_token_reserves`.
    pub fn quote_buy(&self, sol_in: u64, fee_bps: u64) -> Quote {
        let fee = mul_div(sol_in, fee_bps, 10_000);
        let sol_after = sol_in.saturating_sub(fee);
        let vsol = self.virtual_sol_reserves as u128;
        let vtok = self.virtual_token_reserves as u128;
        let s = sol_after as u128;
        let tokens_out = if vsol + s == 0 {
            0
        } else {
            (s * vtok) / (vsol + s)
        };
        let capped = tokens_out.min(self.real_token_reserves as u128);
        Quote { out_amount: capped as u64, fee_lamports: fee }
    }

    /// Quote a SELL: how many lamports you receive for selling `tokens_in` raw
    /// tokens, charging `fee_bps` on the SOL output.
    ///
    /// `sol_out = (tokens_in * vSOL) / (vTokens + tokens_in)`, then minus fee.
    pub fn quote_sell(&self, tokens_in: u64, fee_bps: u64) -> Quote {
        let vsol = self.virtual_sol_reserves as u128;
        let vtok = self.virtual_token_reserves as u128;
        let t = tokens_in as u128;
        let gross = if vtok + t == 0 { 0 } else { (t * vsol) / (vtok + t) };
        let gross = gross as u64;
        let fee = mul_div(gross, fee_bps, 10_000);
        Quote { out_amount: gross.saturating_sub(fee), fee_lamports: fee }
    }

    /// Apply a buy to advance reserves (used by the replay simulator and to
    /// sanity-check decoded post-trade reserves).
    pub fn apply_buy(&mut self, sol_in: u64, tokens_out: u64) {
        self.virtual_sol_reserves = self.virtual_sol_reserves.saturating_add(sol_in);
        self.virtual_token_reserves = self.virtual_token_reserves.saturating_sub(tokens_out);
        self.real_sol_reserves = self.real_sol_reserves.saturating_add(sol_in);
        self.real_token_reserves = self.real_token_reserves.saturating_sub(tokens_out);
    }

    /// Apply a sell to advance reserves.
    pub fn apply_sell(&mut self, tokens_in: u64, sol_out: u64) {
        self.virtual_token_reserves = self.virtual_token_reserves.saturating_add(tokens_in);
        self.virtual_sol_reserves = self.virtual_sol_reserves.saturating_sub(sol_out);
        self.real_token_reserves = self.real_token_reserves.saturating_add(tokens_in);
        self.real_sol_reserves = self.real_sol_reserves.saturating_sub(sol_out);
    }
}

/// `floor(a * b / d)` with u128 intermediates.
fn mul_div(a: u64, b: u64, d: u64) -> u64 {
    if d == 0 {
        return 0;
    }
    ((a as u128 * b as u128) / d as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initial() -> CurveState {
        CurveState {
            virtual_token_reserves: 1_073_000_000_000_000,
            virtual_sol_reserves: 30_000_000_000,
            real_token_reserves: 793_100_000_000_000,
            real_sol_reserves: 0,
            token_total_supply: 1_000_000_000_000_000,
            complete: false,
        }
    }

    #[test]
    fn buy_then_sell_round_trips_below_input_due_to_fees() {
        let c = initial();
        let buy = c.quote_buy(LAMPORTS_PER_SOL, 100); // 1 SOL
        assert!(buy.out_amount > 0);
        let mut after = c;
        after.apply_buy(LAMPORTS_PER_SOL, buy.out_amount);
        let sell = after.quote_sell(buy.out_amount, 100);
        // Immediate round trip must lose to fees + curve slippage.
        assert!(sell.out_amount < LAMPORTS_PER_SOL);
    }

    #[test]
    fn price_rises_after_buy() {
        let c = initial();
        let p0 = c.price_sol_per_token(6);
        let mut after = c;
        let q = c.quote_buy(5 * LAMPORTS_PER_SOL, 100);
        after.apply_buy(5 * LAMPORTS_PER_SOL, q.out_amount);
        assert!(after.price_sol_per_token(6) > p0);
    }

    #[test]
    fn tokens_out_capped_by_real_reserves() {
        let mut c = initial();
        c.real_token_reserves = 1000; // almost empty
        let q = c.quote_buy(100 * LAMPORTS_PER_SOL, 100);
        assert_eq!(q.out_amount, 1000);
    }
}
