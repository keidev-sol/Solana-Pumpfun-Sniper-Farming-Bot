//! Redis hot state: the classified-event stream (XADD/XREAD) plus live
//! position and curve snapshots the exit engine reads on every tick.

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;

use crate::pumpfun::bonding_curve::CurveState;
use crate::types::{ClassifiedTrade, Position};

#[derive(Clone)]
pub struct RedisStore {
    conn: ConnectionManager,
    prefix: String,
    stream: String,
}

impl RedisStore {
    pub async fn connect(url: &str, prefix: &str, stream: &str) -> Result<Self> {
        let client = redis::Client::open(url).context("opening redis client")?;
        let conn = ConnectionManager::new(client)
            .await
            .context("connecting redis")?;
        Ok(Self {
            conn,
            prefix: prefix.to_string(),
            stream: stream.to_string(),
        })
    }

    fn key(&self, mint: &str, suffix: &str) -> String {
        format!("{}:{}:{}", self.prefix, mint, suffix)
    }

    /// Push a classified trade to the event stream. Returns the stream entry id.
    pub async fn publish_trade(&self, t: &ClassifiedTrade) -> Result<String> {
        let payload = serde_json::to_string(t)?;
        let id: String = self
            .conn
            .clone()
            .xadd(&self.stream, "*", &[("data", payload)])
            .await
            .context("xadd event")?;
        Ok(id)
    }

    /// Block-read new events from the stream after `last_id` ("$" for only-new,
    /// "0" for from-start). Returns (entry_id, trade) pairs.
    pub async fn read_trades(
        &self,
        last_id: &str,
        block_ms: usize,
        count: usize,
    ) -> Result<Vec<(String, ClassifiedTrade)>> {
        let opts = redis::streams::StreamReadOptions::default()
            .block(block_ms)
            .count(count);
        let reply: redis::streams::StreamReadReply = self
            .conn
            .clone()
            .xread_options(&[&self.stream], &[last_id], &opts)
            .await
            .context("xread events")?;

        let mut out = Vec::new();
        for stream_key in reply.keys {
            for entry in stream_key.ids {
                if let Some(redis::Value::BulkString(bytes)) = entry.map.get("data") {
                    if let Ok(t) = serde_json::from_slice::<ClassifiedTrade>(bytes) {
                        out.push((entry.id.clone(), t));
                    }
                }
            }
        }
        Ok(out)
    }

    pub async fn save_position(&self, p: &Position) -> Result<()> {
        let payload = serde_json::to_string(p)?;
        let _: () = self
            .conn
            .clone()
            .set(self.key(&p.mint, "position"), payload)
            .await?;
        Ok(())
    }

    pub async fn load_position(&self, mint: &str) -> Result<Option<Position>> {
        let raw: Option<String> = self.conn.clone().get(self.key(mint, "position")).await?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub async fn save_curve(&self, mint: &str, c: &CurveState) -> Result<()> {
        let payload = serde_json::to_string(c)?;
        let _: () = self.conn.clone().set(self.key(mint, "curve"), payload).await?;
        Ok(())
    }

    pub async fn load_curve(&self, mint: &str) -> Result<Option<CurveState>> {
        let raw: Option<String> = self.conn.clone().get(self.key(mint, "curve")).await?;
        Ok(raw.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Record a buyer for this mint; returns true if this wallet hadn't been
    /// seen buying this mint before (used for per-token snipe counting).
    pub async fn mark_buyer_seen(&self, mint: &str, wallet: &str) -> Result<bool> {
        let added: i64 = self
            .conn
            .clone()
            .sadd(self.key(mint, "buyers"), wallet)
            .await?;
        Ok(added == 1)
    }

    /// Publish a one-shot "exit done" flag so the detector/dashboard can react.
    pub async fn set_flag(&self, mint: &str, flag: &str, value: &str) -> Result<()> {
        let _: () = self
            .conn
            .clone()
            .set(self.key(mint, flag), value)
            .await?;
        Ok(())
    }

    pub async fn get_flag(&self, mint: &str, flag: &str) -> Result<Option<String>> {
        Ok(self.conn.clone().get(self.key(mint, flag)).await?)
    }
}
