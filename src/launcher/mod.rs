//! Launcher. Creates a Pump.fun token and lands a dev buy in the SAME atomic
//! Jito bundle, so the dev buy occupies first position before public snipers.
//!
//! Flow:
//!   1. (optional) upload image + metadata -> metadata_uri
//!   2. generate the mint keypair
//!   3. build one transaction: [create, create-dev-ATA, dev buy, jito tip]
//!      signed by both the dev wallet and the mint
//!   4. dry_run -> simulate; live -> submit as a single-tx Jito bundle
//!   5. persist the new mint + launch slot to Redis/Postgres and print it
//!
//! Build-order note: this is intentionally the LAST module — it's the only one
//! that spends real SOL. Exercise the detector/price/exit paths in dry_run
//! against a token you launched manually before ever running this live.

pub mod metadata;

use anyhow::{anyhow, Result};
use solana_sdk::signature::{Keypair, Signer};
use crate::pumpfun::spl::{
    create_associated_token_account_idempotent, get_associated_token_address, TOKEN_PROGRAM,
};
use tracing::{info, warn};

use crate::config::{Config, Mode, Secrets};
use crate::jito::JitoClient;
use crate::pumpfun::accounts::CurveAddresses;
use crate::pumpfun::bonding_curve::{CurveState, LAMPORTS_PER_SOL};
use crate::pumpfun::constants::{DEFAULT_FEE_BPS, DEFAULT_FEE_RECIPIENT};
use crate::pumpfun::instructions::{self, RuntimeAccounts};
use crate::storage::{RedisStore, Store};
use crate::tx::TxSender;

#[derive(Debug, Clone)]
pub struct LaunchResult {
    pub mint: String,
    pub bonding_curve: String,
    pub dev_tokens: u64,
    pub dev_buy_sol: f64,
    pub signature: Option<String>,
    pub simulated: bool,
}

pub async fn launch(
    cfg: &Config,
    secrets: &Secrets,
    dev: &Keypair,
    sender: &TxSender,
    jito: Option<&JitoClient>,
    store: &Store,
    redis: &RedisStore,
) -> Result<LaunchResult> {
    // Kill switch guard.
    if std::path::Path::new(&cfg.general.kill_switch_file).exists() {
        return Err(anyhow!("kill switch present; refusing to launch"));
    }
    let _ = secrets;

    // 1. metadata
    let metadata_uri = if !cfg.launch.metadata_uri.is_empty() {
        cfg.launch.metadata_uri.clone()
    } else {
        metadata::upload(&cfg.launch).await?
    };

    // 2. mint keypair (fresh).
    let mint = Keypair::new();
    let mint_pk = mint.pubkey();
    let dev_pk = dev.pubkey();
    let addrs = CurveAddresses::derive(&mint_pk, Some(&dev_pk));
    info!(mint = %mint_pk, "generated mint");

    // 3a. quote the dev buy off the INITIAL curve (the curve is fresh at launch).
    let initial = CurveState {
        virtual_token_reserves: cfg.price.initial_virtual_token_reserves,
        virtual_sol_reserves: cfg.price.initial_virtual_sol_reserves,
        real_token_reserves: cfg.price.initial_real_token_reserves,
        real_sol_reserves: 0,
        token_total_supply: cfg.price.token_total_supply,
        complete: false,
    };
    let dev_buy_lamports = (cfg.launch.dev_buy_sol * LAMPORTS_PER_SOL as f64) as u64;
    let quote = initial.quote_buy(dev_buy_lamports, DEFAULT_FEE_BPS);
    if quote.out_amount == 0 {
        return Err(anyhow!("dev buy quote is zero — check dev_buy_sol / reserves"));
    }
    // Buy slightly fewer tokens than quoted, and allow paying up to slippage
    // more SOL, so the on-chain buy can't fail on a tiny reserve drift.
    let slip = cfg.launch.dev_buy_max_slippage_pct;
    let token_amount = ((quote.out_amount as f64) * (1.0 - slip)) as u64;
    let max_sol_cost = ((dev_buy_lamports as f64) * (1.0 + slip)) as u64;

    // 3b. instructions
    let create_ix = instructions::create(
        &addrs,
        &dev_pk,
        &cfg.launch.name,
        &cfg.launch.symbol,
        &metadata_uri,
    )?;
    let user_ata = get_associated_token_address(&dev_pk, &mint_pk);
    let create_ata_ix =
        create_associated_token_account_idempotent(&dev_pk, &dev_pk, &mint_pk, &TOKEN_PROGRAM);
    let rt = RuntimeAccounts {
        // On a brand-new curve we use the default fee recipient and the
        // dev-derived creator vault.
        fee_recipient: DEFAULT_FEE_RECIPIENT,
        creator_vault: addrs.creator_vault,
    };
    let buy_ix = instructions::buy(&addrs, &dev_pk, &user_ata, token_amount, max_sol_cost, &rt);

    let mut ixs = vec![create_ix, create_ata_ix, buy_ix];

    let use_jito = cfg.jito.enabled && jito.is_some() && cfg.general.mode == Mode::Live;
    if use_jito {
        ixs.push(JitoClient::tip_instruction(&dev_pk, cfg.jito.launch_tip_lamports));
    }

    let blockhash = sender.latest_blockhash().await?;
    // Both the dev wallet (payer) and the mint must sign `create`.
    let txn = sender.build_signed(
        &dev_pk,
        cfg.sell.compute_unit_limit.max(250_000),
        cfg.sell.priority_fee_microlamports,
        ixs,
        &[dev, &mint],
        blockhash,
    );

    // Always simulate first.
    let sim = sender.simulate(&txn).await?;
    if let Some(err) = &sim.err {
        warn!(error = %err, "launch simulation failed");
        if cfg.general.mode != Mode::Live {
            // In dry_run we still record the intended launch for analysis.
            persist(store, redis, cfg, &mint_pk, &addrs, dev_buy_lamports, token_amount, None).await?;
            return Ok(LaunchResult {
                mint: mint_pk.to_string(),
                bonding_curve: addrs.bonding_curve.to_string(),
                dev_tokens: token_amount,
                dev_buy_sol: cfg.launch.dev_buy_sol,
                signature: None,
                simulated: true,
            });
        }
        return Err(anyhow!("launch simulation error: {err}"));
    }

    if cfg.general.mode != Mode::Live {
        info!(mint = %mint_pk, "DRY RUN: launch simulated OK (not broadcast)");
        persist(store, redis, cfg, &mint_pk, &addrs, dev_buy_lamports, token_amount, None).await?;
        return Ok(LaunchResult {
            mint: mint_pk.to_string(),
            bonding_curve: addrs.bonding_curve.to_string(),
            dev_tokens: token_amount,
            dev_buy_sol: cfg.launch.dev_buy_sol,
            signature: None,
            simulated: true,
        });
    }

    // Live: submit. Bundle (atomic) when Jito is enabled, else plain RPC send.
    let signature = if use_jito {
        jito.unwrap().send_bundle(std::slice::from_ref(&txn)).await?
    } else {
        sender.send(&txn).await?.to_string()
    };
    info!(mint = %mint_pk, %signature, "launch + dev buy submitted");

    persist(store, redis, cfg, &mint_pk, &addrs, dev_buy_lamports, token_amount, Some(&signature)).await?;

    Ok(LaunchResult {
        mint: mint_pk.to_string(),
        bonding_curve: addrs.bonding_curve.to_string(),
        dev_tokens: token_amount,
        dev_buy_sol: cfg.launch.dev_buy_sol,
        signature: Some(signature),
        simulated: false,
    })
}

#[allow(clippy::too_many_arguments)]
async fn persist(
    store: &Store,
    redis: &RedisStore,
    cfg: &Config,
    mint: &solana_sdk::pubkey::Pubkey,
    addrs: &CurveAddresses,
    dev_buy_lamports: u64,
    token_amount: u64,
    signature: Option<&str>,
) -> Result<()> {
    let mint_s = mint.to_string();
    let dev_wallet = cfg.token.dev_wallet.clone();
    store
        .upsert_launch(&mint_s, &dev_wallet, Some(&addrs.bonding_curve.to_string()), cfg, None)
        .await?;
    if let Some(sig) = signature {
        store
            .record_launch_result(&mint_s, sig, dev_buy_lamports as f64 / LAMPORTS_PER_SOL as f64, token_amount)
            .await?;
    }
    // Tell the detector/monitor which mint to track.
    redis.set_flag(&mint_s, "active", "1").await?;
    info!(
        mint = %mint_s,
        "launch recorded — set token.mint in config.toml to this and start `monitor`"
    );
    Ok(())
}
