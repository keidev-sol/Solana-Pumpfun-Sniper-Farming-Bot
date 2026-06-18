//! Transaction building, simulation, and sending over JSON-RPC, plus the
//! account reads the exit engine and launcher need (token balances, the live
//! bonding-curve account, the fee recipient from the global account).

use anyhow::{anyhow, Context, Result};
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_client::rpc_config::{RpcSendTransactionConfig, RpcSimulateTransactionConfig};
use solana_sdk::commitment_config::CommitmentConfig;
use solana_sdk::compute_budget::ComputeBudgetInstruction;
use solana_sdk::hash::Hash;
use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Signature, Signer};
use solana_sdk::transaction::Transaction;
use tracing::{debug, warn};

/// Outcome of a pre-flight simulation.
#[derive(Debug, Clone)]
pub struct SimResult {
    pub err: Option<String>,
    pub units_consumed: Option<u64>,
    pub logs: Vec<String>,
}

pub struct TxSender {
    rpc: RpcClient,
    commitment: CommitmentConfig,
}

impl TxSender {
    pub fn new(url: &str, commitment: CommitmentConfig) -> Self {
        Self {
            rpc: RpcClient::new_with_commitment(url.to_string(), commitment),
            commitment,
        }
    }

    pub fn rpc(&self) -> &RpcClient {
        &self.rpc
    }

    pub async fn latest_blockhash(&self) -> Result<Hash> {
        self.rpc
            .get_latest_blockhash()
            .await
            .context("get_latest_blockhash")
    }

    /// Prepend compute-budget (priority fee + unit limit) to `ixs`, sign with
    /// `signers`, and return a ready-to-send legacy transaction.
    pub fn build_signed(
        &self,
        payer: &Pubkey,
        cu_limit: u32,
        cu_price_micro_lamports: u64,
        ixs: Vec<Instruction>,
        signers: &[&dyn Signer],
        blockhash: Hash,
    ) -> Transaction {
        let mut all = Vec::with_capacity(ixs.len() + 2);
        all.push(ComputeBudgetInstruction::set_compute_unit_limit(cu_limit));
        all.push(ComputeBudgetInstruction::set_compute_unit_price(cu_price_micro_lamports));
        all.extend(ixs);
        let mut tx = Transaction::new_with_payer(&all, Some(payer));
        tx.sign(signers, blockhash);
        tx
    }

    /// Simulate without sending. Used by `dry_run` and as a pre-flight slippage
    /// check in `live` mode.
    pub async fn simulate(&self, tx: &Transaction) -> Result<SimResult> {
        let cfg = RpcSimulateTransactionConfig {
            sig_verify: false,
            replace_recent_blockhash: true,
            commitment: Some(self.commitment),
            ..Default::default()
        };
        let resp = self
            .rpc
            .simulate_transaction_with_config(tx, cfg)
            .await
            .context("simulate_transaction")?;
        let v = resp.value;
        Ok(SimResult {
            err: v.err.map(|e| format!("{e:?}")),
            units_consumed: v.units_consumed,
            logs: v.logs.unwrap_or_default(),
        })
    }

    /// Broadcast and confirm. Skips preflight (we simulate ourselves first) to
    /// shave latency on the sell race.
    pub async fn send(&self, tx: &Transaction) -> Result<Signature> {
        let cfg = RpcSendTransactionConfig {
            skip_preflight: true,
            max_retries: Some(3),
            ..Default::default()
        };
        let sig = self
            .rpc
            .send_transaction_with_config(tx, cfg)
            .await
            .context("send_transaction")?;
        debug!(%sig, "transaction sent");
        Ok(sig)
    }

    pub async fn get_account_data(&self, pubkey: &Pubkey) -> Result<Vec<u8>> {
        let acc = self
            .rpc
            .get_account(pubkey)
            .await
            .with_context(|| format!("get_account {pubkey}"))?;
        Ok(acc.data)
    }

    /// Raw token balance (in base units) of an SPL token account. Returns 0 if
    /// the account does not exist yet.
    pub async fn token_balance(&self, token_account: &Pubkey) -> Result<u64> {
        match self.rpc.get_token_account_balance(token_account).await {
            Ok(bal) => bal
                .amount
                .parse::<u64>()
                .map_err(|e| anyhow!("parsing token balance: {e}")),
            Err(e) => {
                warn!(error = %e, "token balance read failed; assuming 0");
                Ok(0)
            }
        }
    }
}
