//! Parsing Pump.fun's anchor `TradeEvent`, emitted as a self-CPI program log
//! line of the form `Program data: <base64>`.
//!
//! Decoding the event (rather than the raw instruction) gives us the exact
//! `sol_amount`, `token_amount`, and the post-trade virtual reserves the
//! program computed — which is precisely what the price tracker needs.

use anyhow::{anyhow, Result};
use base64::Engine;
use solana_sdk::pubkey::Pubkey;

/// sha256("event:TradeEvent")[..8]
const TRADE_EVENT_DISC: [u8; 8] = [189, 219, 127, 211, 78, 230, 97, 238];

const PROGRAM_DATA_PREFIX: &str = "Program data: ";

#[derive(Debug, Clone)]
pub struct TradeEvent {
    pub mint: Pubkey,
    pub sol_amount: u64,
    pub token_amount: u64,
    pub is_buy: bool,
    pub user: Pubkey,
    pub timestamp: i64,
    pub virtual_sol_reserves: u64,
    pub virtual_token_reserves: u64,
    /// Present on newer program revisions (0 if absent).
    pub real_sol_reserves: u64,
    pub real_token_reserves: u64,
}

struct Cursor<'a> {
    b: &'a [u8],
    o: usize,
}
impl<'a> Cursor<'a> {
    fn u64(&mut self) -> Result<u64> {
        let end = self.o + 8;
        let v = self.b.get(self.o..end).ok_or_else(|| anyhow!("short event"))?;
        self.o = end;
        Ok(u64::from_le_bytes(v.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }
    fn u8(&mut self) -> Result<u8> {
        let v = *self.b.get(self.o).ok_or_else(|| anyhow!("short event"))?;
        self.o += 1;
        Ok(v)
    }
    fn pubkey(&mut self) -> Result<Pubkey> {
        let end = self.o + 32;
        let v = self.b.get(self.o..end).ok_or_else(|| anyhow!("short event"))?;
        self.o = end;
        Ok(Pubkey::try_from(v).unwrap())
    }
    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.o)
    }
}

impl TradeEvent {
    /// Decode from the raw event payload (already base64-decoded, discriminator
    /// included).
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        if data.len() < 8 || data[..8] != TRADE_EVENT_DISC {
            return Err(anyhow!("not a TradeEvent"));
        }
        let mut c = Cursor { b: data, o: 8 };
        let mint = c.pubkey()?;
        let sol_amount = c.u64()?;
        let token_amount = c.u64()?;
        let is_buy = c.u8()? != 0;
        let user = c.pubkey()?;
        let timestamp = c.i64()?;
        let virtual_sol_reserves = c.u64()?;
        let virtual_token_reserves = c.u64()?;
        // Newer layout appends real reserves; tolerate their absence.
        let (real_sol_reserves, real_token_reserves) = if c.remaining() >= 16 {
            (c.u64()?, c.u64()?)
        } else {
            (0, 0)
        };
        Ok(Self {
            mint,
            sol_amount,
            token_amount,
            is_buy,
            user,
            timestamp,
            virtual_sol_reserves,
            virtual_token_reserves,
            real_sol_reserves,
            real_token_reserves,
        })
    }

    /// Scan a transaction's log messages for the first decodable TradeEvent.
    pub fn from_logs(logs: &[String]) -> Option<TradeEvent> {
        for line in logs {
            if let Some(b64) = line.strip_prefix(PROGRAM_DATA_PREFIX) {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                    if let Ok(ev) = TradeEvent::from_bytes(&bytes) {
                        return Some(ev);
                    }
                }
            }
        }
        None
    }
}
