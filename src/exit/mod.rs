//! Exit engine. `engine::evaluate` decides *whether* to exit; `ExitExecutor`
//! decides *how* — it quotes the sell off the live curve, enforces slippage
//! protection (and a hard max-slippage abort), then either simulates (dry_run)
//! or submits the sell (live) with a priority fee and an optional Jito tip to
//! win the sell race.

pub mod engine;

use anyhow::{anyhow, Result};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Keypair, Signer};
use crate::pumpfun::spl::get_associated_token_address;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::pumpfun::accounts::CurveAddresses;
use crate::pumpfun::bonding_curve::LAMPORTS_PER_SOL;
use crate::pumpfun::constants::DEFAULT_FEE_BPS;
use crate::pumpfun::instructions::{self, RuntimeAccounts};
use crate::tx::{self, TxSender};
use crate::jito::JitoClient;

#[derive(Debug, Clone)]
pub enum ExitOutcome {
    /// Nothing to sell (no position).
    NoPosition,
    /// Aborted by the safety layer (kill switch or max-slippage).
    Aborted { reason: String },
    /// dry_run: simulated only, with the predicted SOL out.
    Simulated { quoted_sol: f64, min_sol_out: f64, sim_err: Option<String> },
    /// live: submitted. `signature` is the tx sig (or bundle id).
    Sent { signature: String, quoted_sol: f64, min_sol_out: f64 },
}

pub struct ExitExecutor<'a> {
    pub cfg: &'a Config,
    pub sender: &'a TxSender,
    pub jito: Option<&'a JitoClient>,
    pub keypair: &'a Keypair,
    pub addrs: CurveAddresses,
}

impl<'a> ExitExecutor<'a> {
    /// Sell the ENTIRE dev position in one transaction.
    ///
    /// `dry_run` forces simulation regardless of config mode (used by replay).
    pub async fn sell_all(&self, reason: &str, dry_run: bool) -> Result<ExitOutcome> {
        // Kill switch: refuse to send anything if the file exists.
        if std::path::Path::new(&self.cfg.general.kill_switch_file).exists() {
            warn!("kill switch present; refusing to sell");
            return Ok(ExitOutcome::Aborted { reason: "kill_switch".into() });
        }

        let owner = self.keypair.pubkey();
        let user_ata = get_associated_token_address(&owner, &self.addrs.mint);

        // Authoritative position size: the on-chain token balance.
        let tokens = self.sender.token_balance(&user_ata).await?;
        if tokens == 0 {
            return Ok(ExitOutcome::NoPosition);
        }

        // Read the live curve to quote the sell and resolve runtime accounts.
        let live = tx::read_live_curve(self.sender, &self.addrs).await?;
        let quote = live.state.quote_sell(tokens, DEFAULT_FEE_BPS);
        if quote.out_amount == 0 {
            return Ok(ExitOutcome::Aborted { reason: "zero quote".into() });
        }

        // --- slippage protection ---
        // Price impact relative to the spot (marginal) price.
        let spot_lamports_per_raw = live.state.price_lamports_per_raw_token();
        let ideal_out = (tokens as f64) * spot_lamports_per_raw;
        let impact = if ideal_out > 0.0 {
            1.0 - (quote.out_amount as f64 / ideal_out)
        } else {
            1.0
        };
        if impact > self.cfg.sell.max_slippage_pct {
            warn!(impact = impact, max = self.cfg.sell.max_slippage_pct, "max slippage exceeded; aborting sell");
            return Ok(ExitOutcome::Aborted {
                reason: format!("slippage {:.1}% > max {:.1}%", impact * 100.0, self.cfg.sell.max_slippage_pct * 100.0),
            });
        }

        // Minimum acceptable SOL out (the on-chain guard the program enforces).
        let min_sol_out = ((quote.out_amount as f64) * self.cfg.sell.min_sol_out_pct) as u64;
        let quoted_sol = quote.out_amount as f64 / LAMPORTS_PER_SOL as f64;
        let min_sol = min_sol_out as f64 / LAMPORTS_PER_SOL as f64;

        let rt = RuntimeAccounts {
            fee_recipient: live.fee_recipient,
            creator_vault: live.creator_vault,
        };
        let sell_ix = instructions::sell(&self.addrs, &owner, &user_ata, tokens, min_sol_out, &rt);

        let blockhash = self.sender.latest_blockhash().await?;
        let use_jito = self.cfg.jito.enabled && self.jito.is_some() && !dry_run;

        // Build the sell tx (+ Jito tip when bundling).
        let mut ixs = vec![sell_ix];
        if use_jito {
            ixs.push(JitoClient::tip_instruction(&owner, self.cfg.jito.sell_tip_lamports));
        }
        let txn = self.sender.build_signed(
            &owner,
            self.cfg.sell.compute_unit_limit,
            self.cfg.sell.priority_fee_microlamports,
            ixs,
            &[self.keypair],
            blockhash,
        );

        // Pre-flight simulate (always — also our dry-run path).
        let sim = self.sender.simulate(&txn).await?;
        if let Some(err) = &sim.err {
            warn!(error = %err, "sell simulation failed");
            if dry_run || self.cfg.general.mode == crate::config::Mode::DryRun {
                return Ok(ExitOutcome::Simulated { quoted_sol, min_sol_out: min_sol, sim_err: Some(err.clone()) });
            }
            return Ok(ExitOutcome::Aborted { reason: format!("simulation error: {err}") });
        }

        if dry_run || self.cfg.general.mode == crate::config::Mode::DryRun {
            info!(reason, quoted_sol, min_sol, "DRY RUN: would sell entire position");
            return Ok(ExitOutcome::Simulated { quoted_sol, min_sol_out: min_sol, sim_err: None });
        }

        // --- live send ---
        let signature = if use_jito {
            match self.jito.unwrap().send_bundle(std::slice::from_ref(&txn)).await {
                Ok(id) => id,
                Err(e) => {
                    error!(error = %e, "jito bundle failed; falling back to RPC send");
                    self.sender.send(&txn).await?.to_string()
                }
            }
        } else {
            self.sender.send(&txn).await?.to_string()
        };

        info!(reason, %signature, quoted_sol, "submitted exit sell");
        Ok(ExitOutcome::Sent { signature, quoted_sol, min_sol_out: min_sol })
    }
}

/// Helper used by the monitor loop to fetch the dev wallet pubkey -> ATA.
pub fn dev_ata(dev: &Pubkey, mint: &Pubkey) -> Pubkey {
    get_associated_token_address(dev, mint)
}
