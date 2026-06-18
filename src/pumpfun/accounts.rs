//! PDA derivation and on-chain account decoding for Pump.fun.

use anyhow::{anyhow, Result};
use solana_sdk::pubkey::Pubkey;
use super::bonding_curve::CurveState;
use super::constants::*;
use super::spl::get_associated_token_address;

/// All the program-derived addresses tied to a single mint.
#[derive(Debug, Clone, Copy)]
pub struct CurveAddresses {
    pub mint: Pubkey,
    pub bonding_curve: Pubkey,
    pub associated_bonding_curve: Pubkey,
    pub global: Pubkey,
    pub mint_authority: Pubkey,
    pub event_authority: Pubkey,
    /// Newer Pump.fun routes creator fees through a per-creator vault. Derived
    /// from the creator pubkey; only needed for create/buy/sell on the updated
    /// program. See the note in `constants.rs`.
    pub creator_vault: Option<Pubkey>,
}

impl CurveAddresses {
    pub fn derive(mint: &Pubkey, creator: Option<&Pubkey>) -> Self {
        let (bonding_curve, _) =
            Pubkey::find_program_address(&[SEED_BONDING_CURVE, mint.as_ref()], &PUMP_PROGRAM);
        let associated_bonding_curve = get_associated_token_address(&bonding_curve, mint);
        let (global, _) = Pubkey::find_program_address(&[SEED_GLOBAL], &PUMP_PROGRAM);
        let (mint_authority, _) =
            Pubkey::find_program_address(&[SEED_MINT_AUTHORITY], &PUMP_PROGRAM);
        let (event_authority, _) =
            Pubkey::find_program_address(&[SEED_EVENT_AUTHORITY], &PUMP_PROGRAM);
        let creator_vault = creator.map(|c| {
            Pubkey::find_program_address(&[SEED_CREATOR_VAULT, c.as_ref()], &PUMP_PROGRAM).0
        });
        Self {
            mint: *mint,
            bonding_curve,
            associated_bonding_curve,
            global,
            mint_authority,
            event_authority,
            creator_vault,
        }
    }
}

/// Metaplex metadata PDA for a mint.
pub fn metadata_pda(mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[SEED_METADATA, TOKEN_METADATA_PROGRAM.as_ref(), mint.as_ref()],
        &TOKEN_METADATA_PROGRAM,
    )
    .0
}

/// Decode the on-chain `BondingCurve` account into reserves.
///
/// Layout (Anchor): 8-byte discriminator, then five u64 reserves, then a bool
/// `complete`. Newer revisions append a `creator: Pubkey`. We read the leading
/// fields defensively and ignore trailing bytes.
pub fn decode_bonding_curve(data: &[u8]) -> Result<CurveState> {
    if data.len() < 8 + 5 * 8 + 1 {
        return Err(anyhow!("bonding curve account too small: {} bytes", data.len()));
    }
    if data[..8] != ACC_BONDING_CURVE {
        return Err(anyhow!("bonding curve discriminator mismatch"));
    }
    let mut o = 8;
    let mut read_u64 = || -> u64 {
        let v = u64::from_le_bytes(data[o..o + 8].try_into().unwrap());
        o += 8;
        v
    };
    let virtual_token_reserves = read_u64();
    let virtual_sol_reserves = read_u64();
    let real_token_reserves = read_u64();
    let real_sol_reserves = read_u64();
    let token_total_supply = read_u64();
    let complete = data[o] != 0;
    Ok(CurveState {
        virtual_token_reserves,
        virtual_sol_reserves,
        real_token_reserves,
        real_sol_reserves,
        token_total_supply,
        complete,
    })
}

/// Best-effort decode of the `fee_recipient` from the Pump.fun `global`
/// account. Anchor layout: 8-byte discriminator, `initialized: bool` (1),
/// `authority: Pubkey` (32), then `fee_recipient: Pubkey` (32) at offset 41.
///
/// ⚠️ This offset can shift between program revisions. Callers should treat a
/// failure here as "use `DEFAULT_FEE_RECIPIENT`" rather than aborting.
pub fn decode_global_fee_recipient(data: &[u8]) -> Result<Pubkey> {
    const OFFSET: usize = 8 + 1 + 32;
    if data.len() < OFFSET + 32 {
        return Err(anyhow!("global account too small for fee_recipient"));
    }
    Pubkey::try_from(&data[OFFSET..OFFSET + 32]).map_err(|e| anyhow!("bad fee_recipient: {e}"))
}

/// Try to read the creator pubkey appended to newer BondingCurve accounts.
/// Returns None if the account is the legacy (shorter) layout.
pub fn decode_curve_creator(data: &[u8]) -> Option<Pubkey> {
    let creator_off = 8 + 5 * 8 + 1; // after `complete`
    if data.len() >= creator_off + 32 {
        Pubkey::try_from(&data[creator_off..creator_off + 32]).ok()
    } else {
        None
    }
}
