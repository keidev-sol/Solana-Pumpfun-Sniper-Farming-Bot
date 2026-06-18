//! Event detector. Subscribes to the bonding curve via Yellowstone gRPC,
//! decodes each Pump.fun TradeEvent, classifies buys/sells (and snipers), and
//! fans the classified events out to Redis (hot stream) + Postgres (history).
//!
//! Read-only and safe to run against a live launch — it never signs or sends a
//! transaction.

pub mod geyser;
pub mod sniper;

use anyhow::{anyhow, Result};
use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

use crate::config::{Config, Secrets};
use crate::pumpfun::accounts::CurveAddresses;
use crate::pumpfun::bonding_curve::CurveState;
use crate::pumpfun::events::TradeEvent;
use crate::storage::{RedisStore, Store};
use crate::types::{ClassifiedTrade, Side, SniperLabel};
use geyser::TxUpdate;
use sniper::{Classifier, LaunchAnchor};

pub struct Detector {
    cfg: Config,
    store: Store,
    redis: RedisStore,
    mint: String,
    dev_wallet: String,
    addrs: CurveAddresses,
    anchor: Option<LaunchAnchor>,
}

impl Detector {
    pub async fn new(cfg: Config, secrets: &Secrets, store: Store, redis: RedisStore) -> Result<Self> {
        if cfg.token.mint.is_empty() {
            return Err(anyhow!("token.mint must be set to run the detector"));
        }
        let mint_pk = cfg
            .token
            .mint
            .parse()
            .map_err(|e| anyhow!("token.mint invalid: {e}"))?;
        let addrs = CurveAddresses::derive(&mint_pk, None);

        // Seed the launch anchor from Redis if the launcher recorded it.
        let anchor = match (
            redis.get_flag(&cfg.token.mint, "launch_slot").await?,
            redis.get_flag(&cfg.token.mint, "launch_time").await?,
        ) {
            (Some(s), t) => Some(LaunchAnchor {
                slot: s.parse().unwrap_or(0),
                time: t.and_then(|x| x.parse().ok()).unwrap_or(0),
            }),
            _ => None,
        };

        let dev_wallet = cfg.token.dev_wallet.clone();
        let _ = secrets;
        Ok(Self {
            cfg,
            store,
            redis,
            mint: mint_pk.to_string(),
            dev_wallet,
            addrs,
            anchor,
        })
    }

    pub async fn run(mut self, secrets: &Secrets) -> Result<()> {
        // Persist a launch row so foreign data lines up even when detecting an
        // externally-launched token.
        self.store
            .upsert_launch(
                &self.mint,
                &self.dev_wallet,
                Some(&self.addrs.bonding_curve.to_string()),
                &self.cfg,
                self.anchor.map(|a| a.slot as i64),
            )
            .await?;

        let (tx, mut rx) = mpsc::channel::<TxUpdate>(1024);
        let geyser_cfg = self.cfg.geyser.clone();
        let x_token = secrets.geyser_x_token.clone();
        // Subscribe on both the bonding curve and the program — the curve filter
        // is the precise one; the program catches the create tx if we attach
        // before the curve account exists.
        let includes = vec![self.addrs.bonding_curve.to_string()];

        let sub = tokio::spawn(async move {
            if let Err(e) = geyser::run_subscription(geyser_cfg, x_token, includes, tx).await {
                error!(error = %e, "subscription task ended");
            }
        });

        info!(mint = %self.mint, curve = %self.addrs.bonding_curve, "detector running");
        while let Some(update) = rx.recv().await {
            if let Err(e) = self.handle(update).await {
                warn!(error = %e, "failed to handle update");
            }
        }
        sub.abort();
        Ok(())
    }

    async fn handle(&mut self, update: TxUpdate) -> Result<()> {
        if update.is_err {
            return Ok(());
        }
        let Some(event) = TradeEvent::from_logs(&update.logs) else {
            return Ok(());
        };
        if event.mint.to_string() != self.mint {
            return Ok(());
        }

        // Anchor the launch on the first event we ever see, if not already set.
        if self.anchor.is_none() {
            let a = LaunchAnchor { slot: update.slot, time: event.timestamp };
            self.anchor = Some(a);
            let _ = self.redis.set_flag(&self.mint, "launch_slot", &a.slot.to_string()).await;
            let _ = self.redis.set_flag(&self.mint, "launch_time", &a.time.to_string()).await;
            info!(slot = a.slot, "anchored launch on first observed event");
        }
        let anchor = self.anchor.unwrap();
        let classifier = Classifier::new(self.cfg.detector.clone(), anchor);

        let side = if event.is_buy { Side::Buy } else { Side::Sell };
        let trader = event.user.to_string();
        let is_dev = !self.dev_wallet.is_empty() && trader == self.dev_wallet;

        // Build curve state (fill total supply from config — event omits it).
        let curve = CurveState {
            virtual_token_reserves: event.virtual_token_reserves,
            virtual_sol_reserves: event.virtual_sol_reserves,
            real_token_reserves: event.real_token_reserves,
            real_sol_reserves: event.real_sol_reserves,
            token_total_supply: self.cfg.price.token_total_supply,
            complete: false,
        };
        let price_sol = curve.price_sol_per_token(self.cfg.price.token_decimals);

        // Classification: only buys (not dev, not dust) are snipe candidates.
        let mut label = SniperLabel::None;
        if matches!(side, Side::Buy) && !is_dev && !classifier.is_dust(event.sol_amount) {
            let fast = classifier.is_fast_entry(update.slot, event.timestamp);
            let history = self.store.wallet_tokens_sniped(&trader).await.unwrap_or(0);
            label = classifier.classify(fast, history);

            if label.is_sniper() {
                let new_token = self.redis.mark_buyer_seen(&self.mint, &trader).await.unwrap_or(true);
                let total = self
                    .store
                    .bump_wallet(&trader, true, new_token, label.as_str())
                    .await
                    .unwrap_or(0);
                debug!(%trader, ?label, total_tokens_sniped = total, "flagged sniper");
            }
        }

        let trade = ClassifiedTrade {
            mint: self.mint.clone(),
            signature: update.signature,
            slot: update.slot,
            block_time: event.timestamp,
            side,
            trader,
            sol_lamports: event.sol_amount,
            token_amount: event.token_amount,
            curve,
            price_sol,
            label,
            is_dev,
        };

        // Fan out: hot stream + curve snapshot + durable history.
        self.redis.publish_trade(&trade).await?;
        self.redis.save_curve(&self.mint, &curve).await?;
        if let Err(e) = self.store.insert_trade(&trade).await {
            warn!(error = %e, "persisting trade failed");
        }

        debug!(
            side = ?trade.side, sol = trade.sol_lamports, price = price_sol,
            sniper = trade.label.is_sniper(), "classified trade"
        );
        Ok(())
    }
}
