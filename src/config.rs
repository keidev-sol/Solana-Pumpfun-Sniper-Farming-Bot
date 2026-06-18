//! Configuration loading and the typed config tree.
//!
//! Operational thresholds come from `config.toml`; secrets and connection
//! strings come from the environment (see `.env.example`). This module also
//! resolves the dev keypair from either a file path or a base58 secret.

use std::path::Path;

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use solana_sdk::commitment_config::CommitmentConfig;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{read_keypair_file, Keypair};
use solana_sdk::signer::Signer;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Live,
    DryRun,
    Replay,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GeneralCfg {
    pub mode: Mode,
    pub kill_switch_file: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default = "default_cluster")]
    pub cluster: String,
}
fn default_log_level() -> String { "info".into() }
fn default_cluster() -> String { "mainnet".into() }

#[derive(Debug, Clone, Deserialize)]
pub struct RpcCfg {
    pub http_url: String,
    #[serde(default = "default_commitment")]
    pub commitment: String,
    #[serde(default)]
    pub send_url: String,
}
fn default_commitment() -> String { "confirmed".into() }

impl RpcCfg {
    pub fn commitment_config(&self) -> CommitmentConfig {
        match self.commitment.as_str() {
            "processed" => CommitmentConfig::processed(),
            "finalized" => CommitmentConfig::finalized(),
            _ => CommitmentConfig::confirmed(),
        }
    }
    /// Endpoint used to broadcast transactions (falls back to http_url).
    pub fn sender_url(&self) -> &str {
        if self.send_url.is_empty() { &self.http_url } else { &self.send_url }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct GeyserCfg {
    pub endpoint: String,
    #[serde(default = "default_reconnect")]
    pub reconnect_backoff_ms: u64,
    #[serde(default = "default_reconnect_max")]
    pub reconnect_backoff_max_ms: u64,
    #[serde(default = "default_commitment")]
    pub commitment: String,
}
fn default_reconnect() -> u64 { 1000 }
fn default_reconnect_max() -> u64 { 30000 }

#[derive(Debug, Clone, Deserialize)]
pub struct TokenCfg {
    #[serde(default)]
    pub mint: String,
    #[serde(default)]
    pub dev_wallet: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DetectorCfg {
    pub sniper_window_ms: u64,
    pub min_sol_lamports: u64,
    pub cross_token_lookback_launches: i64,
    pub serial_sniper_min_tokens: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PriceCfg {
    pub initial_virtual_token_reserves: u64,
    pub initial_virtual_sol_reserves: u64,
    pub initial_real_token_reserves: u64,
    pub token_total_supply: u64,
    pub token_decimals: u8,
    #[serde(default)]
    pub sol_usd_price: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExitCfg {
    pub price_target_sol: f64,
    pub mcap_target: f64,
    pub net_inflow_target_sol: f64,
    pub trailing_stop_pct: f64,
    pub trailing_arm_min_gain_pct: f64,
    #[serde(default)]
    pub max_hold_seconds: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SellCfg {
    pub min_sol_out_pct: f64,
    pub max_slippage_pct: f64,
    pub priority_fee_microlamports: u64,
    pub compute_unit_limit: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JitoCfg {
    pub enabled: bool,
    pub block_engine_url: String,
    pub launch_tip_lamports: u64,
    pub sell_tip_lamports: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LaunchCfg {
    pub name: String,
    pub symbol: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub metadata_uri: String,
    #[serde(default)]
    pub image_path: String,
    #[serde(default)]
    pub telegram: String,
    #[serde(default)]
    pub twitter: String,
    #[serde(default)]
    pub website: String,
    pub dev_buy_sol: f64,
    pub dev_buy_max_slippage_pct: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StorageCfg {
    pub redis_prefix: String,
    pub redis_event_stream: String,
    #[serde(default = "default_true")]
    pub run_migrations_on_start: bool,
}
fn default_true() -> bool { true }

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub general: GeneralCfg,
    pub rpc: RpcCfg,
    pub geyser: GeyserCfg,
    pub token: TokenCfg,
    pub detector: DetectorCfg,
    pub price: PriceCfg,
    pub exit: ExitCfg,
    pub sell: SellCfg,
    pub jito: JitoCfg,
    pub launch: LaunchCfg,
    pub storage: StorageCfg,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let cfg: Config = toml::from_str(&raw).context("parsing config TOML")?;
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.price.token_decimals > 12 {
            return Err(anyhow!("token_decimals looks wrong: {}", self.price.token_decimals));
        }
        if self.sell.min_sol_out_pct <= 0.0 || self.sell.min_sol_out_pct > 1.0 {
            return Err(anyhow!("sell.min_sol_out_pct must be in (0,1]"));
        }
        if self.general.mode == Mode::Live && self.token.dev_wallet.is_empty() {
            return Err(anyhow!("live mode requires token.dev_wallet to be set"));
        }
        Ok(())
    }

    /// Apply environment endpoint overrides on top of the TOML defaults.
    ///
    /// - `RPC_ENDPOINT`        -> `rpc.http_url` (kept verbatim; Helius needs the
    ///   `?api-key=` query string to authenticate JSON-RPC).
    /// - `LASERSTREAM_ENDPOINT`-> `geyser.endpoint` (api-key stripped; it travels
    ///   as the gRPC `x-token` resolved in `Secrets`).
    pub fn apply_endpoint_overrides(&mut self, secrets: &Secrets) {
        if let Some(url) = &secrets.rpc_endpoint {
            self.rpc.http_url = url.clone();
        }
        if let Some(url) = &secrets.laserstream_endpoint {
            self.geyser.endpoint = split_api_key(url).0;
        }
    }

    /// True if no exit trigger is armed (would never sell).
    pub fn no_exit_armed(&self) -> bool {
        self.exit.price_target_sol == 0.0
            && self.exit.mcap_target == 0.0
            && self.exit.net_inflow_target_sol == 0.0
            && self.exit.trailing_stop_pct == 0.0
            && self.exit.max_hold_seconds == 0
    }
}

/// Secrets resolved from the environment, kept separate from the TOML config.
pub struct Secrets {
    pub database_url: String,
    pub redis_url: String,
    pub geyser_x_token: Option<String>,
    /// Full JSON-RPC URL (Helius keeps the api-key in the query string).
    pub rpc_endpoint: Option<String>,
    /// LaserStream / Yellowstone gRPC base endpoint (api-key stripped into x-token).
    pub laserstream_endpoint: Option<String>,
}

impl Secrets {
    pub fn from_env() -> Result<Self> {
        let rpc_endpoint = std::env::var("RPC_ENDPOINT").ok().filter(|s| !s.is_empty());
        let laserstream_endpoint =
            std::env::var("LASERSTREAM_ENDPOINT").ok().filter(|s| !s.is_empty());

        // Helius LaserStream authenticates with the api-key as the gRPC x-token.
        // Prefer an explicit GEYSER_X_TOKEN, else derive it from the api-key in
        // the LaserStream URL.
        let geyser_x_token = std::env::var("GEYSER_X_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| laserstream_endpoint.as_deref().and_then(|u| split_api_key(u).1));

        Ok(Self {
            database_url: std::env::var("DATABASE_URL").context("DATABASE_URL not set")?,
            redis_url: std::env::var("REDIS_URL")
                .unwrap_or_else(|_| "redis://127.0.0.1:6379".into()),
            geyser_x_token,
            rpc_endpoint,
            laserstream_endpoint,
        })
    }
}

/// Split a URL into `(base_without_query, api_key)` when it carries an
/// `api-key=` query parameter (Helius style). The base drops everything from
/// the first `?` so it is usable as a gRPC endpoint.
pub fn split_api_key(url: &str) -> (String, Option<String>) {
    if let Some(idx) = url.find("api-key=") {
        let key = url[idx + "api-key=".len()..]
            .split('&')
            .next()
            .unwrap_or("")
            .to_string();
        let base = url.split('?').next().unwrap_or(url).to_string();
        return (base, if key.is_empty() { None } else { Some(key) });
    }
    (url.to_string(), None)
}

/// Resolve the dev keypair from `DEV_KEYPAIR_B58` (preferred) or
/// `DEV_KEYPAIR_PATH`. Returns an error if neither is usable — callers that
/// only read state (detector/price) don't need to call this.
pub fn load_dev_keypair() -> Result<Keypair> {
    if let Ok(b58) = std::env::var("DEV_KEYPAIR_B58") {
        if !b58.is_empty() {
            let bytes = bs58::decode(b58.trim())
                .into_vec()
                .context("DEV_KEYPAIR_B58 is not valid base58")?;
            return Keypair::from_bytes(&bytes)
                .map_err(|e| anyhow!("DEV_KEYPAIR_B58 not a valid keypair: {e}"));
        }
    }
    let path = std::env::var("DEV_KEYPAIR_PATH")
        .context("neither DEV_KEYPAIR_B58 nor DEV_KEYPAIR_PATH set")?;
    read_keypair_file(&path).map_err(|e| anyhow!("reading keypair {path}: {e}"))
}

/// Best-effort: resolve the configured dev wallet pubkey for read-only flows
/// without requiring the secret key.
pub fn dev_wallet_pubkey(cfg: &Config) -> Result<Pubkey> {
    if !cfg.token.dev_wallet.is_empty() {
        return cfg.token.dev_wallet.parse()
            .map_err(|e| anyhow!("token.dev_wallet invalid pubkey: {e}"));
    }
    // Fall back to deriving it from the keypair if available.
    let kp = load_dev_keypair()?;
    Ok(kp.pubkey())
}
