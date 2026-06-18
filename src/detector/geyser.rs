//! Yellowstone gRPC subscription. Streams every transaction that touches our
//! bonding-curve account (and the Pump.fun program), with automatic reconnect
//! and exponential backoff.
//!
//! We subscribe at `processed` commitment by default so snipes are visible with
//! minimal latency. The emitted `TxUpdate` carries just what the parser needs:
//! slot, signature, and the program log messages (where the TradeEvent lives).

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use futures::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use yellowstone_grpc_client::{ClientTlsConfig, GeyserGrpcClient};
use yellowstone_grpc_proto::geyser::{
    subscribe_update::UpdateOneof, CommitmentLevel, SubscribeRequest,
    SubscribeRequestFilterTransactions,
};

use crate::config::GeyserCfg;

/// Minimal view of a transaction relevant to the detector.
#[derive(Debug, Clone)]
pub struct TxUpdate {
    pub slot: u64,
    pub signature: String,
    pub logs: Vec<String>,
    pub is_err: bool,
}

fn commitment_level(s: &str) -> CommitmentLevel {
    match s {
        "finalized" => CommitmentLevel::Finalized,
        "confirmed" => CommitmentLevel::Confirmed,
        _ => CommitmentLevel::Processed,
    }
}

/// Build the subscribe request: transactions whose account list includes any of
/// `account_includes` (our bonding curve, and optionally the program id).
fn build_request(account_includes: Vec<String>, commitment: CommitmentLevel) -> SubscribeRequest {
    let mut transactions = HashMap::new();
    transactions.insert(
        "pump_curve".to_string(),
        SubscribeRequestFilterTransactions {
            vote: Some(false),
            failed: Some(false),
            signature: None,
            account_include: account_includes,
            account_exclude: vec![],
            account_required: vec![],
        },
    );
    SubscribeRequest {
        transactions,
        commitment: Some(commitment as i32),
        ..Default::default()
    }
}

/// Connect and forward `TxUpdate`s into `tx`. Runs until the channel closes or
/// an unrecoverable error; reconnects with backoff on transient stream drops.
pub async fn run_subscription(
    cfg: GeyserCfg,
    x_token: Option<String>,
    account_includes: Vec<String>,
    tx: mpsc::Sender<TxUpdate>,
) -> Result<()> {
    let mut backoff = cfg.reconnect_backoff_ms;
    let commitment = commitment_level(&cfg.commitment);

    loop {
        match connect_and_stream(&cfg, x_token.clone(), &account_includes, commitment, &tx).await {
            Ok(()) => {
                info!("geyser stream ended cleanly");
                return Ok(());
            }
            Err(e) => {
                if tx.is_closed() {
                    return Ok(());
                }
                warn!(error = %e, backoff_ms = backoff, "geyser stream dropped; reconnecting");
                tokio::time::sleep(Duration::from_millis(backoff)).await;
                backoff = (backoff * 2).min(cfg.reconnect_backoff_max_ms);
            }
        }
    }
}

async fn connect_and_stream(
    cfg: &GeyserCfg,
    x_token: Option<String>,
    account_includes: &[String],
    commitment: CommitmentLevel,
    out: &mpsc::Sender<TxUpdate>,
) -> Result<()> {
    let mut builder = GeyserGrpcClient::build_from_shared(cfg.endpoint.clone())
        .context("invalid geyser endpoint")?
        .tls_config(ClientTlsConfig::new().with_native_roots())?
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30));
    if let Some(token) = x_token {
        builder = builder.x_token(Some(token))?;
    }
    let mut client = builder.connect().await.context("geyser connect")?;

    let (mut sink, mut stream) = client.subscribe().await.context("geyser subscribe")?;
    let req = build_request(account_includes.to_vec(), commitment);
    sink.send(req).await.context("sending subscribe request")?;
    info!(accounts = ?account_includes, "subscribed to geyser");

    while let Some(message) = stream.next().await {
        let update = message.context("geyser stream error")?;
        match update.update_oneof {
            Some(UpdateOneof::Transaction(txn)) => {
                let Some(info) = txn.transaction else { continue };
                let slot = txn.slot;
                let signature = bs58::encode(&info.signature).into_string();
                let (logs, is_err) = match info.meta {
                    Some(meta) => (meta.log_messages, meta.err.is_some()),
                    None => (vec![], false),
                };
                if out
                    .send(TxUpdate { slot, signature, logs, is_err })
                    .await
                    .is_err()
                {
                    return Ok(()); // consumer gone
                }
            }
            Some(UpdateOneof::Ping(_)) => {
                // Respond to keepalive by re-sending an empty request.
                let _ = sink.send(SubscribeRequest::default()).await;
                debug!("geyser ping");
            }
            _ => {}
        }
    }
    Err(anyhow!("geyser stream closed by server"))
}
