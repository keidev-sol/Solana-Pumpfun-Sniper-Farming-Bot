//! Postgres persistence: launches, every classified trade, wallet stats, and
//! the full decision audit trail. Also the source for `replay` mode.
//!
//! Uses `tokio-postgres` + `deadpool-postgres` (not sqlx) on purpose: cargo
//! version-resolves sqlx's optional MySQL driver even when disabled, pulling
//! `rsa -> zeroize ^1.5`, which conflicts with Solana's `curve25519-dalek`
//! (`zeroize <1.4`). tokio-postgres avoids that entirely.

use std::str::FromStr;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde_json::json;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Config as PgConfig, NoTls};

use crate::config::Config;
use crate::pumpfun::bonding_curve::CurveState;
use crate::types::{ClassifiedTrade, Side, SniperLabel};

#[derive(Clone)]
pub struct Store {
    pub pool: Pool,
}

fn dec(v: f64) -> Option<Decimal> {
    Decimal::from_f64_retain(v)
}

/// `&(dyn ToSql + Sync)` slice helper to keep call sites readable.
type Params<'a> = [&'a (dyn ToSql + Sync)];

impl Store {
    pub async fn connect(database_url: &str, run_migrations: bool) -> Result<Self> {
        let pg_config = PgConfig::from_str(database_url).context("parsing DATABASE_URL")?;
        let mgr = Manager::from_config(
            pg_config,
            NoTls,
            ManagerConfig { recycling_method: RecyclingMethod::Fast, ..Default::default() },
        );
        let pool = Pool::builder(mgr)
            .max_size(8)
            .build()
            .context("building Postgres pool")?;

        // Fail fast if the DB is unreachable.
        let client = pool.get().await.context("connecting to Postgres")?;
        if run_migrations {
            run_sql_migrations(&client).await?;
        }
        Ok(Self { pool })
    }

    /// Record a new launch session (idempotent on mint).
    pub async fn upsert_launch(
        &self,
        mint: &str,
        dev_wallet: &str,
        bonding_curve: Option<&str>,
        cfg: &Config,
        created_slot: Option<i64>,
    ) -> Result<i64> {
        let mode = format!("{:?}", cfg.general.mode).to_lowercase();
        let client = self.pool.get().await?;
        let row = client
            .query_one(
                r#"
                INSERT INTO launches (mint, dev_wallet, bonding_curve, name, symbol, metadata_uri, mode, created_slot)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
                ON CONFLICT (mint) DO UPDATE SET bonding_curve = COALESCE(EXCLUDED.bonding_curve, launches.bonding_curve)
                RETURNING id
                "#,
                &[
                    &mint, &dev_wallet, &bonding_curve, &cfg.launch.name, &cfg.launch.symbol,
                    &cfg.launch.metadata_uri, &mode, &created_slot,
                ],
            )
            .await
            .context("upsert_launch")?;
        Ok(row.get::<_, i64>("id"))
    }

    pub async fn record_launch_result(
        &self,
        mint: &str,
        launch_sig: &str,
        dev_buy_sol: f64,
        dev_tokens: u64,
    ) -> Result<()> {
        let buy = dec(dev_buy_sol);
        let tokens = Decimal::from(dev_tokens);
        let client = self.pool.get().await?;
        client
            .execute(
                r#"UPDATE launches SET launch_sig=$2, dev_buy_sol=$3, dev_tokens=$4 WHERE mint=$1"#,
                &[&mint, &launch_sig, &buy, &tokens],
            )
            .await?;
        Ok(())
    }

    pub async fn record_exit(
        &self,
        mint: &str,
        exit_sig: &str,
        reason: &str,
        realized_pnl_sol: f64,
    ) -> Result<()> {
        let pnl = dec(realized_pnl_sol);
        let client = self.pool.get().await?;
        client
            .execute(
                r#"UPDATE launches
                   SET exited_at=now(), exit_sig=$2, exit_reason=$3, realized_pnl_sol=$4
                   WHERE mint=$1"#,
                &[&mint, &exit_sig, &reason, &pnl],
            )
            .await?;
        Ok(())
    }

    /// Persist a classified trade. Idempotent on the unique constraint.
    pub async fn insert_trade(&self, t: &ClassifiedTrade) -> Result<()> {
        let block_time: Option<DateTime<Utc>> = if t.block_time > 0 {
            DateTime::from_timestamp(t.block_time, 0)
        } else {
            None
        };
        let slot = t.slot as i64;
        let side = match t.side { Side::Buy => "buy", Side::Sell => "sell" };
        let sol = t.sol_lamports as i64;
        let amount = Decimal::from(t.token_amount);
        let vsr = t.curve.virtual_sol_reserves as i64;
        let vtr = t.curve.virtual_token_reserves as i64;
        let rsr = t.curve.real_sol_reserves as i64;
        let rtr = t.curve.real_token_reserves as i64;
        let price = dec(t.price_sol);
        let is_sniper = t.label.is_sniper();
        let reason = t.label.as_str();

        let params: &Params = &[
            &t.mint, &t.signature, &slot, &block_time, &side, &t.trader, &sol, &amount,
            &vsr, &vtr, &rsr, &rtr, &price, &is_sniper, &reason, &t.is_dev,
        ];
        let client = self.pool.get().await?;
        client
            .execute(
                r#"
                INSERT INTO trade_events
                  (mint, signature, slot, block_time, side, trader, sol_lamports, token_amount,
                   virtual_sol_reserves, virtual_token_reserves, real_sol_reserves, real_token_reserves,
                   price_sol, is_sniper, sniper_reason, is_dev)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
                ON CONFLICT (signature, trader, side, token_amount) DO NOTHING
                "#,
                params,
            )
            .await
            .context("insert_trade")?;
        Ok(())
    }

    /// Bump a wallet's cross-token stats. Increments `tokens_sniped` only when
    /// `new_token` is true (first sniped buy for this mint by this wallet).
    pub async fn bump_wallet(
        &self,
        wallet: &str,
        is_snipe: bool,
        new_token: bool,
        label: &str,
    ) -> Result<i64> {
        let snipe_inc: i32 = if is_snipe && new_token { 1 } else { 0 };
        let client = self.pool.get().await?;
        let row = client
            .query_one(
                r#"
                INSERT INTO wallet_stats (wallet, tokens_sniped, total_buys, last_label, last_seen)
                VALUES ($1, $2, 1, $3, now())
                ON CONFLICT (wallet) DO UPDATE SET
                  tokens_sniped = wallet_stats.tokens_sniped + $2,
                  total_buys    = wallet_stats.total_buys + 1,
                  last_label    = $3,
                  last_seen     = now()
                RETURNING tokens_sniped
                "#,
                &[&wallet, &snipe_inc, &label],
            )
            .await?;
        Ok(row.get::<_, i32>("tokens_sniped") as i64)
    }

    /// How many distinct tokens this wallet has been flagged sniping.
    pub async fn wallet_tokens_sniped(&self, wallet: &str) -> Result<i64> {
        let client = self.pool.get().await?;
        let row = client
            .query_opt(r#"SELECT tokens_sniped FROM wallet_stats WHERE wallet=$1"#, &[&wallet])
            .await?;
        Ok(row.map(|r| r.get::<_, i32>("tokens_sniped") as i64).unwrap_or(0))
    }

    /// Log a decision-engine evaluation (whether or not it fired).
    #[allow(clippy::too_many_arguments)]
    pub async fn insert_decision(
        &self,
        mint: &str,
        slot: Option<i64>,
        trigger: &str,
        fired: bool,
        price_sol: f64,
        mcap: f64,
        net_inflow_sol: f64,
        peak_price_sol: f64,
        position_tokens: u64,
        unrealized_pnl_sol: f64,
        detail: &str,
    ) -> Result<()> {
        let price = dec(price_sol);
        let mc = dec(mcap);
        let inflow = dec(net_inflow_sol);
        let peak = dec(peak_price_sol);
        let pos = Decimal::from(position_tokens);
        let pnl = dec(unrealized_pnl_sol);
        let params: &Params = &[
            &mint, &slot, &trigger, &fired, &price, &mc, &inflow, &peak, &pos, &pnl, &detail,
        ];
        let client = self.pool.get().await?;
        client
            .execute(
                r#"
                INSERT INTO decisions
                  (mint, slot, trigger, fired, price_sol, mcap, net_inflow_sol,
                   peak_price_sol, position_tokens, unrealized_pnl_sol, detail)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
                "#,
                params,
            )
            .await?;
        Ok(())
    }

    // ---- read queries powering the web dashboard ----

    /// Most recent trades for a mint, newest first, as JSON for the API.
    pub async fn recent_trades(&self, mint: &str, limit: i64) -> Result<Vec<serde_json::Value>> {
        let client = self.pool.get().await?;
        let rows = client
            .query(
                r#"
                SELECT signature, slot, side, trader, sol_lamports, token_amount, price_sol,
                       is_sniper, sniper_reason, is_dev,
                       EXTRACT(EPOCH FROM COALESCE(block_time, ingested_at))::bigint AS ts
                FROM trade_events WHERE mint = $1 ORDER BY id DESC LIMIT $2
                "#,
                &[&mint, &limit],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let amount: Decimal = r.get("token_amount");
                let price: Option<Decimal> = r.get("price_sol");
                json!({
                    "signature": r.get::<_, String>("signature"),
                    "slot": r.get::<_, i64>("slot"),
                    "side": r.get::<_, String>("side"),
                    "trader": r.get::<_, String>("trader"),
                    "sol": r.get::<_, i64>("sol_lamports") as f64 / 1e9,
                    "tokens": amount.to_string(),
                    "price_sol": price.and_then(|d| d.to_f64()).unwrap_or(0.0),
                    "is_sniper": r.get::<_, bool>("is_sniper"),
                    "sniper_reason": r.get::<_, Option<String>>("sniper_reason"),
                    "is_dev": r.get::<_, bool>("is_dev"),
                    "ts": r.get::<_, Option<i64>>("ts"),
                })
            })
            .collect())
    }

    /// Wallets flagged sniping at least `min_tokens` distinct tokens.
    pub async fn flagged_wallets(&self, min_tokens: i64, limit: i64) -> Result<Vec<serde_json::Value>> {
        let min_tokens_i32 = min_tokens as i32;
        let client = self.pool.get().await?;
        let rows = client
            .query(
                r#"
                SELECT wallet, tokens_sniped, total_buys, last_label,
                       EXTRACT(EPOCH FROM last_seen)::bigint AS last_seen
                FROM wallet_stats WHERE tokens_sniped >= $1
                ORDER BY tokens_sniped DESC, last_seen DESC LIMIT $2
                "#,
                &[&min_tokens_i32, &limit],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                json!({
                    "wallet": r.get::<_, String>("wallet"),
                    "tokens_sniped": r.get::<_, i32>("tokens_sniped"),
                    "total_buys": r.get::<_, i32>("total_buys"),
                    "last_label": r.get::<_, Option<String>>("last_label"),
                    "last_seen": r.get::<_, Option<i64>>("last_seen"),
                })
            })
            .collect())
    }

    /// Recent exit-engine decisions for a mint, newest first.
    pub async fn recent_decisions(&self, mint: &str, limit: i64) -> Result<Vec<serde_json::Value>> {
        let client = self.pool.get().await?;
        let rows = client
            .query(
                r#"
                SELECT trigger, fired, price_sol, mcap, net_inflow_sol, peak_price_sol,
                       position_tokens, unrealized_pnl_sol, detail,
                       EXTRACT(EPOCH FROM at)::bigint AS ts
                FROM decisions WHERE mint = $1 ORDER BY id DESC LIMIT $2
                "#,
                &[&mint, &limit],
            )
            .await?;
        let f = |d: Option<Decimal>| d.and_then(|x| x.to_f64()).unwrap_or(0.0);
        Ok(rows
            .iter()
            .map(|r| {
                json!({
                    "trigger": r.get::<_, Option<String>>("trigger"),
                    "fired": r.get::<_, bool>("fired"),
                    "price_sol": f(r.get("price_sol")),
                    "mcap": f(r.get("mcap")),
                    "net_inflow_sol": f(r.get("net_inflow_sol")),
                    "peak_price_sol": f(r.get("peak_price_sol")),
                    "position_tokens": r.get::<_, Decimal>("position_tokens").to_string(),
                    "unrealized_pnl_sol": f(r.get("unrealized_pnl_sol")),
                    "detail": r.get::<_, Option<String>>("detail"),
                    "ts": r.get::<_, Option<i64>>("ts"),
                })
            })
            .collect())
    }

    /// Load all trades for a mint in slot order — the input to `replay` mode.
    pub async fn load_trades_for_replay(&self, mint: &str) -> Result<Vec<ClassifiedTrade>> {
        let client = self.pool.get().await?;
        let rows = client
            .query(
                r#"
                SELECT mint, signature, slot, side, trader, sol_lamports,
                       token_amount, virtual_sol_reserves, virtual_token_reserves,
                       real_sol_reserves, real_token_reserves, price_sol,
                       sniper_reason, is_dev,
                       EXTRACT(EPOCH FROM block_time)::bigint AS block_epoch
                FROM trade_events
                WHERE mint = $1
                ORDER BY slot ASC, id ASC
                "#,
                &[&mint],
            )
            .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let side_s: String = r.get("side");
            let side = if side_s == "buy" { Side::Buy } else { Side::Sell };
            let reason: Option<String> = r.get("sniper_reason");
            let label = match reason.as_deref() {
                Some("fast_entry") => SniperLabel::FastEntry,
                Some("serial_sniper") => SniperLabel::SerialSniper,
                Some("fast_and_serial") => SniperLabel::FastAndSerial,
                _ => SniperLabel::None,
            };
            let token_amount: Decimal = r.get("token_amount");
            let price: Option<Decimal> = r.get("price_sol");
            out.push(ClassifiedTrade {
                mint: r.get("mint"),
                signature: r.get("signature"),
                slot: r.get::<_, i64>("slot") as u64,
                block_time: r.get::<_, Option<i64>>("block_epoch").unwrap_or(0),
                side,
                trader: r.get("trader"),
                sol_lamports: r.get::<_, i64>("sol_lamports") as u64,
                token_amount: token_amount.to_string().parse().unwrap_or(0),
                curve: CurveState {
                    virtual_sol_reserves: r.get::<_, Option<i64>>("virtual_sol_reserves").unwrap_or(0) as u64,
                    virtual_token_reserves: r.get::<_, Option<i64>>("virtual_token_reserves").unwrap_or(0) as u64,
                    real_sol_reserves: r.get::<_, Option<i64>>("real_sol_reserves").unwrap_or(0) as u64,
                    real_token_reserves: r.get::<_, Option<i64>>("real_token_reserves").unwrap_or(0) as u64,
                    token_total_supply: 0,
                    complete: false,
                },
                price_sol: price.and_then(|d| d.to_f64()).unwrap_or(0.0),
                label,
                is_dev: r.get("is_dev"),
            });
        }
        Ok(out)
    }
}

/// Apply every `.sql` file in `./migrations` in lexical order via
/// `batch_execute` (multi-statement). Migrations use `CREATE ... IF NOT EXISTS`,
/// so re-running is idempotent.
async fn run_sql_migrations(client: &deadpool_postgres::Client) -> Result<()> {
    let dir = std::path::Path::new("./migrations");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading migrations dir {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("sql"))
        .collect();
    files.sort();
    for f in files {
        let sql = std::fs::read_to_string(&f)
            .with_context(|| format!("reading migration {}", f.display()))?;
        client
            .batch_execute(&sql)
            .await
            .with_context(|| format!("applying migration {}", f.display()))?;
    }
    Ok(())
}
