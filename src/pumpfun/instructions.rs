//! Builders for Pump.fun `create`, `buy`, and `sell` instructions.
//!
//! ⚠️ ACCOUNT ORDERING MUST BE VERIFIED against the live IDL before sending
//! real transactions. The orderings below follow the widely-used Pump.fun
//! layout including the `creator_vault` introduced with creator fees. If your
//! target program is the legacy layout (no creator vault), drop that account.
//! A wrong ordering will fail simulation with `AccountNotFound` /
//! `ConstraintSeeds` — which is exactly why `dry_run` simulates first.

use anyhow::Result;
use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::pubkey::Pubkey;
use solana_sdk::system_program;
use solana_sdk::sysvar::rent;

use super::accounts::{metadata_pda, CurveAddresses};
use super::constants::*;
use super::spl::{ASSOCIATED_TOKEN_PROGRAM, TOKEN_PROGRAM};

fn anchor_string(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
}

/// Arguments resolved at call-time (fee recipient + creator come from the
/// global account / curve account at runtime).
pub struct RuntimeAccounts {
    pub fee_recipient: Pubkey,
    /// Per-creator vault PDA (newer program). `None` -> legacy layout.
    pub creator_vault: Option<Pubkey>,
}

/// Build a BUY instruction: spend at most `max_sol_cost` lamports to acquire
/// `token_amount` raw tokens for `user`.
pub fn buy(
    addrs: &CurveAddresses,
    user: &Pubkey,
    user_ata: &Pubkey,
    token_amount: u64,
    max_sol_cost: u64,
    rt: &RuntimeAccounts,
) -> Instruction {
    let mut data = Vec::with_capacity(24);
    data.extend_from_slice(&IX_BUY);
    data.extend_from_slice(&token_amount.to_le_bytes());
    data.extend_from_slice(&max_sol_cost.to_le_bytes());

    let mut accounts = vec![
        AccountMeta::new_readonly(addrs.global, false),
        AccountMeta::new(rt.fee_recipient, false),
        AccountMeta::new_readonly(addrs.mint, false),
        AccountMeta::new(addrs.bonding_curve, false),
        AccountMeta::new(addrs.associated_bonding_curve, false),
        AccountMeta::new(*user_ata, false),
        AccountMeta::new(*user, true),
        AccountMeta::new_readonly(system_program::ID, false),
        AccountMeta::new_readonly(TOKEN_PROGRAM, false),
    ];
    match rt.creator_vault {
        Some(vault) => accounts.push(AccountMeta::new(vault, false)),
        None => accounts.push(AccountMeta::new_readonly(rent::ID, false)),
    }
    accounts.push(AccountMeta::new_readonly(addrs.event_authority, false));
    accounts.push(AccountMeta::new_readonly(PUMP_PROGRAM, false));

    Instruction { program_id: PUMP_PROGRAM, accounts, data }
}

/// Build a SELL instruction: sell `token_amount` raw tokens for at least
/// `min_sol_output` lamports.
pub fn sell(
    addrs: &CurveAddresses,
    user: &Pubkey,
    user_ata: &Pubkey,
    token_amount: u64,
    min_sol_output: u64,
    rt: &RuntimeAccounts,
) -> Instruction {
    let mut data = Vec::with_capacity(24);
    data.extend_from_slice(&IX_SELL);
    data.extend_from_slice(&token_amount.to_le_bytes());
    data.extend_from_slice(&min_sol_output.to_le_bytes());

    let mut accounts = vec![
        AccountMeta::new_readonly(addrs.global, false),
        AccountMeta::new(rt.fee_recipient, false),
        AccountMeta::new_readonly(addrs.mint, false),
        AccountMeta::new(addrs.bonding_curve, false),
        AccountMeta::new(addrs.associated_bonding_curve, false),
        AccountMeta::new(*user_ata, false),
        AccountMeta::new(*user, true),
        AccountMeta::new_readonly(system_program::ID, false),
    ];
    if let Some(vault) = rt.creator_vault {
        accounts.push(AccountMeta::new(vault, false));
    }
    accounts.push(AccountMeta::new_readonly(TOKEN_PROGRAM, false));
    accounts.push(AccountMeta::new_readonly(addrs.event_authority, false));
    accounts.push(AccountMeta::new_readonly(PUMP_PROGRAM, false));

    Instruction { program_id: PUMP_PROGRAM, accounts, data }
}

/// Build a CREATE instruction (registers the mint + bonding curve + metadata).
/// `mint` and `creator` (payer) must both sign the transaction.
pub fn create(
    addrs: &CurveAddresses,
    creator: &Pubkey,
    name: &str,
    symbol: &str,
    uri: &str,
) -> Result<Instruction> {
    let mut data = Vec::with_capacity(64);
    data.extend_from_slice(&IX_CREATE);
    anchor_string(&mut data, name);
    anchor_string(&mut data, symbol);
    anchor_string(&mut data, uri);
    // Newer `create` takes the creator pubkey as a trailing arg.
    data.extend_from_slice(creator.as_ref());

    let metadata = metadata_pda(&addrs.mint);
    let accounts = vec![
        AccountMeta::new(addrs.mint, true),
        AccountMeta::new_readonly(addrs.mint_authority, false),
        AccountMeta::new(addrs.bonding_curve, false),
        AccountMeta::new(addrs.associated_bonding_curve, false),
        AccountMeta::new_readonly(addrs.global, false),
        AccountMeta::new_readonly(TOKEN_METADATA_PROGRAM, false),
        AccountMeta::new(metadata, false),
        AccountMeta::new(*creator, true),
        AccountMeta::new_readonly(system_program::ID, false),
        AccountMeta::new_readonly(TOKEN_PROGRAM, false),
        AccountMeta::new_readonly(ASSOCIATED_TOKEN_PROGRAM, false),
        AccountMeta::new_readonly(rent::ID, false),
        AccountMeta::new_readonly(addrs.event_authority, false),
        AccountMeta::new_readonly(PUMP_PROGRAM, false),
    ];
    Ok(Instruction { program_id: PUMP_PROGRAM, accounts, data })
}
