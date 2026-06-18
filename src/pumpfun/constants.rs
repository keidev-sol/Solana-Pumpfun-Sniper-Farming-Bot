//! Pump.fun on-chain constants.
//!
//! ⚠️ VERIFY BEFORE LIVE USE. Pump.fun has revised its program several times
//! (creator fees, creator_vault, fee-recipient rotation, the PumpSwap AMM
//! migration after bonding-curve completion). The program *address* below is
//! stable, but the **account ordering** in `instructions.rs` and the
//! **fee recipient** can change. Pull the current IDL with
//! `solana program dump <PUMP_PROGRAM> / anchor idl fetch` and reconcile
//! before sending real launch/sell transactions.

use solana_sdk::{pubkey, pubkey::Pubkey};

/// The Pump.fun bonding-curve program.
pub const PUMP_PROGRAM: Pubkey = pubkey!("6EF8rrecthR5Dkzon8Nwu78hRvfCKubJ14M5uBEwF6P");

/// Metaplex Token Metadata program (used when creating the mint metadata).
pub const TOKEN_METADATA_PROGRAM: Pubkey =
    pubkey!("metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s");

/// Default fee recipient. Pump.fun rotates this; the authoritative value lives
/// in the on-chain `global` account (`fee_recipient` field) — prefer reading it
/// live via `accounts::Global`.
pub const DEFAULT_FEE_RECIPIENT: Pubkey =
    pubkey!("CebN5WGQ4jvEPvsVU4EoHEpgzq1VV7AbicfhtW4xC9iM");

// --- PDA seeds ---
pub const SEED_GLOBAL: &[u8] = b"global";
pub const SEED_BONDING_CURVE: &[u8] = b"bonding-curve";
pub const SEED_MINT_AUTHORITY: &[u8] = b"mint-authority";
pub const SEED_EVENT_AUTHORITY: &[u8] = b"__event_authority";
pub const SEED_CREATOR_VAULT: &[u8] = b"creator-vault";
pub const SEED_METADATA: &[u8] = b"metadata";

// --- Anchor instruction discriminators (first 8 bytes of the data) ---
// sha256("global:<ix_name>")[..8]
pub const IX_CREATE: [u8; 8] = [24, 30, 200, 40, 5, 28, 7, 119];
pub const IX_BUY: [u8; 8] = [102, 6, 61, 18, 1, 218, 235, 234];
pub const IX_SELL: [u8; 8] = [51, 230, 133, 164, 1, 127, 131, 173];

// --- Anchor account discriminator for the BondingCurve account ---
// sha256("account:BondingCurve")[..8]
pub const ACC_BONDING_CURVE: [u8; 8] = [23, 183, 248, 55, 96, 216, 172, 96];

/// Default fee in basis points charged by the curve. Authoritative value is in
/// the `global` account; this is a fallback for quoting in `dry_run`/`replay`.
pub const DEFAULT_FEE_BPS: u64 = 100; // 1%
