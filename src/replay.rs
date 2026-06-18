//! Replay / simulation mode. Loads a token's full trade history from Postgres
//! and runs the exact same `StateTracker` + exit-trigger logic the live monitor
//! uses — but never touches the network. Tells you where the configured
//! strategy *would* have exited and the SOL it *would* have realized.
//!
//! This is the safe way to tune `[exit]` thresholds against real launches
//! before risking capital.

use anyhow::{anyhow, Result};
use tracing::info;

use crate::config::Config;
use crate::exit::engine::evaluate;
use crate::pumpfun::bonding_curve::LAMPORTS_PER_SOL;
use crate::pumpfun::constants::DEFAULT_FEE_BPS;
use crate::state::StateTracker;
use crate::storage::Store;
use crate::types::Position;

pub async fn run(cfg: &Config, store: &Store) -> Result<()> {
    let mint = if cfg.token.mint.is_empty() {
        return Err(anyhow!("set token.mint to the historical launch you want to replay"));
    } else {
        cfg.token.mint.clone()
    };

    let trades = store.load_trades_for_replay(&mint).await?;
    if trades.is_empty() {
        return Err(anyhow!("no trade history for mint {mint} — run `detect` against it first"));
    }
    info!(%mint, events = trades.len(), "replaying");

    let mut tracker = StateTracker::new(
        mint.clone(),
        cfg.price.token_decimals,
        cfg.price.sol_usd_price,
        Position { mint: mint.clone(), ..Default::default() },
    );

    let mut fired = false;
    let mut peak_seen = 0.0_f64;

    for (i, t) in trades.iter().enumerate() {
        tracker.apply(t);
        let snap = tracker.snapshot();
        peak_seen = peak_seen.max(snap.price_sol);
        let now = t.block_time.max(0);
        let decision = evaluate(&snap, &cfg.exit, cfg.price.token_decimals, now);

        if decision.fired && !fired {
            fired = true;
            // What we'd realize selling the whole position into this curve.
            let quote = t.curve.quote_sell(snap.position.tokens, DEFAULT_FEE_BPS);
            let sol_out = quote.out_amount as f64 / LAMPORTS_PER_SOL as f64;
            let cost = snap.position.cost_lamports as f64 / LAMPORTS_PER_SOL as f64;
            println!("─────────────────────────────────────────────");
            println!("EXIT @ event #{i} (slot {})", snap.slot);
            println!("  trigger     : {} — {}", decision.trigger.as_str(), decision.detail);
            println!("  price       : {:.12} SOL/token", snap.price_sol);
            println!("  position    : {} raw tokens", snap.position.tokens);
            println!("  cost basis  : {:.6} SOL", cost);
            println!("  est. SOL out: {:.6} SOL", sol_out);
            println!("  est. PnL    : {:.6} SOL ({:+.1}%)", sol_out - cost, if cost > 0.0 { (sol_out - cost) / cost * 100.0 } else { 0.0 });
            println!("  net inflow  : {:.4} SOL (others)", snap.net_inflow_sol);
            println!("─────────────────────────────────────────────");
        }
    }

    let final_snap = tracker.snapshot();
    println!("\n=== replay summary for {mint} ===");
    println!("events processed : {}", trades.len());
    println!("peak price       : {:.12} SOL/token", peak_seen);
    println!("final price      : {:.12} SOL/token", final_snap.price_sol);
    println!("dev position     : {} raw tokens", final_snap.position.tokens);
    println!("others' inflow   : {:.4} SOL", final_snap.net_inflow_sol);
    if !fired {
        println!("RESULT           : no exit trigger fired — strategy held to the end of history");
        println!("                   (unrealized PnL {:+.6} SOL)", final_snap.unrealized_pnl_sol);
    }
    Ok(())
}
