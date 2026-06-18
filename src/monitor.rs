//! Monitor loop: the live orchestration that ties the price tracker to the exit
//! engine. Consumes the Redis classified-event stream, folds each event into
//! the `StateTracker`, evaluates the exit triggers, logs every decision to
//! Postgres, and fires the exit when a trigger trips.
//!
//! Runs alongside `detect` (which feeds the stream). Both can be one process or
//! two; they communicate only through Redis.

use anyhow::{anyhow, Result};
use solana_sdk::signature::Signer;
use std::time::Duration;
use tracing::{error, info, warn};

use crate::config::{self, Config, Mode, Secrets};
use crate::exit::engine::{evaluate, ExitTrigger};
use crate::exit::ExitExecutor;
use crate::jito::JitoClient;
use crate::pumpfun::accounts::CurveAddresses;
use crate::state::StateTracker;
use crate::storage::{RedisStore, Store};
use crate::tx::TxSender;
use crate::types::Position;

pub async fn run(cfg: Config, secrets: &Secrets, store: Store, redis: RedisStore) -> Result<()> {
    if cfg.token.mint.is_empty() {
        return Err(anyhow!("token.mint must be set to run the monitor"));
    }
    if cfg.no_exit_armed() {
        warn!("no exit trigger is armed — monitor will track state but never sell");
    }
    let mint = cfg.token.mint.clone();
    let mint_pk = mint.parse().map_err(|e| anyhow!("token.mint invalid: {e}"))?;

    // The position owner keypair: required (monitor sells the dev position).
    let dev = config::load_dev_keypair()
        .map_err(|e| anyhow!("monitor needs the dev keypair to sell: {e}"))?;
    let addrs = CurveAddresses::derive(&mint_pk, Some(&dev.pubkey()));

    let sender = TxSender::new(cfg.rpc.sender_url(), cfg.rpc.commitment_config());
    let jito = if cfg.jito.enabled {
        Some(JitoClient::new(&cfg.jito.block_engine_url))
    } else {
        None
    };
    let executor = ExitExecutor {
        cfg: &cfg,
        sender: &sender,
        jito: jito.as_ref(),
        keypair: &dev,
        addrs,
    };

    // Rebuild state deterministically from the full stream, then go live.
    let mut tracker = StateTracker::new(
        mint.clone(),
        cfg.price.token_decimals,
        cfg.price.sol_usd_price,
        Position { mint: mint.clone(), ..Default::default() },
    );
    let mut last_id = "0".to_string();
    let mut exited = false;
    let _ = secrets;

    info!(%mint, mode = ?cfg.general.mode, "monitor running");
    loop {
        // Kill switch halts the engine entirely.
        if std::path::Path::new(&cfg.general.kill_switch_file).exists() {
            warn!("kill switch present; monitor pausing (remove file to resume)");
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }

        let batch = match redis.read_trades(&last_id, 2000, 256).await {
            Ok(b) => b,
            Err(e) => {
                error!(error = %e, "stream read failed; retrying");
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        };

        for (id, trade) in batch {
            last_id = id;
            if trade.mint != mint {
                continue;
            }
            tracker.apply(&trade);
            let snap = tracker.snapshot();
            let _ = redis.save_position(&snap.position).await;

            let now = trade.block_time.max(0);
            let decision = evaluate(&snap, &cfg.exit, cfg.price.token_decimals, now);

            // Audit every evaluation that has a position at stake.
            if snap.position.tokens > 0 {
                let _ = store
                    .insert_decision(
                        &mint,
                        Some(snap.slot as i64),
                        decision.trigger.as_str(),
                        decision.fired,
                        snap.price_sol,
                        snap.mcap_quote,
                        snap.net_inflow_sol,
                        snap.peak_price_sol,
                        snap.position.tokens,
                        snap.unrealized_pnl_sol,
                        &decision.detail,
                    )
                    .await;
            }

            if decision.fired && !exited {
                info!(trigger = decision.trigger.as_str(), detail = %decision.detail, "EXIT TRIGGERED");
                match executor.sell_all(decision.trigger.as_str(), false).await {
                    Ok(outcome) => {
                        handle_outcome(&cfg, &store, &redis, &mint, decision.trigger, &snap, outcome).await;
                        // In live mode a single full exit is terminal.
                        if cfg.general.mode == Mode::Live {
                            exited = true;
                        }
                    }
                    Err(e) => error!(error = %e, "exit execution failed"),
                }
            }
        }
    }
}

async fn handle_outcome(
    cfg: &Config,
    store: &Store,
    redis: &RedisStore,
    mint: &str,
    trigger: ExitTrigger,
    snap: &crate::state::StateSnapshot,
    outcome: crate::exit::ExitOutcome,
) {
    use crate::exit::ExitOutcome::*;
    match outcome {
        NoPosition => info!("nothing to sell (no position)"),
        Aborted { reason } => warn!(%reason, "exit aborted by safety layer"),
        Simulated { quoted_sol, min_sol_out, sim_err } => {
            info!(quoted_sol, min_sol_out, ?sim_err, "DRY RUN exit simulated");
            let _ = store
                .record_exit(mint, "DRYRUN", trigger.as_str(), snap.unrealized_pnl_sol)
                .await;
        }
        Sent { signature, quoted_sol, min_sol_out } => {
            info!(%signature, quoted_sol, min_sol_out, "exit sent");
            let realized = quoted_sol - (snap.position.cost_lamports as f64 / 1e9);
            let _ = store.record_exit(mint, &signature, trigger.as_str(), realized).await;
            let _ = redis.set_flag(mint, "exited", &signature).await;
        }
    }
    let _ = cfg;
}
