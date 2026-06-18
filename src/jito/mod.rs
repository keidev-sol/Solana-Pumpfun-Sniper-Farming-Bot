//! Jito block-engine integration: tip-account selection, tip instruction, and
//! bundle submission over the REST JSON-RPC endpoint.
//!
//! A bundle is an ordered, all-or-nothing list of transactions. We use it for:
//!   * the launch (create + dev buy together, so the dev buy can't be
//!     front-run), and
//!   * the exit (sell + tip, bidding a high tip to win the sell race).

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use rand::seq::SliceRandom;
use serde_json::json;
use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::system_instruction;
use solana_sdk::transaction::Transaction;
use std::str::FromStr;
use tracing::info;

/// Jito mainnet tip accounts. One is chosen at random per bundle to spread
/// load (per Jito's guidance).
const TIP_ACCOUNTS: &[&str] = &[
    "96gYZGLnJYVFmbjzopPSU6QiEV5fGqZNyN9nmNhvrZU5",
    "HFqU5x63VTqvQss8hp11i4wVV8bD44PvwucfZ2bU7gRe",
    "Cw8CFyM9FkoMi7K7Crf6HNQqf4uEMzpKw6QNghXLvLkY",
    "ADaUMid9yfUytqMBgopwjb2DTLSokTSzL1zt6iGPaS49",
    "DfXygSm4jCyNCybVYYK6DwvWqjKee8pbDmJGcLWNDXjh",
    "ADuUkR4vqLUMWXxW9gh6D6L8pMSawimctcNZ5pGwDcEt",
    "DttWaMuVvTiduZRnguLF7jNxTgiMBZ1hyAumKUiL2KRL",
    "3AVi9Tg9Uo68tJfuvoKvqKNWKkC5wPdSSdeBnizKZ6jT",
];

pub struct JitoClient {
    http: reqwest::Client,
    base_url: String,
}

impl JitoClient {
    pub fn new(base_url: &str) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.trim_end_matches('/').to_string(),
        }
    }

    /// Pick a random tip account.
    pub fn random_tip_account() -> Pubkey {
        let mut rng = rand::thread_rng();
        let s = TIP_ACCOUNTS.choose(&mut rng).copied().unwrap_or(TIP_ACCOUNTS[0]);
        Pubkey::from_str(s).expect("valid tip account")
    }

    /// Build a SystemProgram transfer of `lamports` from `from` to a random tip
    /// account. Append this to the LAST transaction in your bundle.
    pub fn tip_instruction(from: &Pubkey, lamports: u64) -> Instruction {
        let tip = Self::random_tip_account();
        system_instruction::transfer(from, &tip, lamports)
    }

    /// Submit an ordered bundle of signed transactions. Returns the bundle id.
    pub async fn send_bundle(&self, txs: &[Transaction]) -> Result<String> {
        if txs.is_empty() || txs.len() > 5 {
            return Err(anyhow!("a Jito bundle must contain 1..=5 transactions, got {}", txs.len()));
        }
        let encoded: Vec<String> = txs
            .iter()
            .map(|tx| {
                let bytes = bincode::serialize(tx).context("serialize tx")?;
                Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
            })
            .collect::<Result<_>>()?;

        let body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "sendBundle",
            "params": [ encoded, { "encoding": "base64" } ],
        });

        let url = format!("{}/api/v1/bundles", self.base_url);
        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .context("posting bundle to jito")?;

        let status = resp.status();
        let val: serde_json::Value = resp.json().await.context("parsing jito response")?;
        if let Some(err) = val.get("error") {
            return Err(anyhow!("jito sendBundle error: {err}"));
        }
        if !status.is_success() {
            return Err(anyhow!("jito sendBundle http {status}: {val}"));
        }
        let bundle_id = val
            .get("result")
            .and_then(|r| r.as_str())
            .ok_or_else(|| anyhow!("jito response missing result: {val}"))?
            .to_string();
        info!(%bundle_id, txs = txs.len(), "submitted jito bundle");
        Ok(bundle_id)
    }
}
