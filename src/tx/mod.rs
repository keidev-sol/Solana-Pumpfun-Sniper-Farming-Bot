//! Transaction layer: RPC-backed building/simulation/sending plus the on-chain
//! reads (live curve, fee recipient) shared by the exit engine and launcher.

pub mod sender;

use anyhow::Result;
use solana_sdk::pubkey::Pubkey;

use crate::pumpfun::accounts::{decode_bonding_curve, decode_curve_creator, decode_global_fee_recipient, CurveAddresses};
use crate::pumpfun::bonding_curve::CurveState;
use crate::pumpfun::constants::DEFAULT_FEE_RECIPIENT;
pub use sender::{SimResult, TxSender};

/// Resolved runtime accounts for building a buy/sell against the live program.
pub struct LiveCurve {
    pub state: CurveState,
    pub fee_recipient: Pubkey,
    pub creator_vault: Option<Pubkey>,
}

/// Read the live bonding-curve state, fee recipient, and (if present) creator
/// vault for a mint. Falls back to the default fee recipient if the global
/// account can't be decoded.
pub async fn read_live_curve(
    sender: &TxSender,
    addrs: &CurveAddresses,
) -> Result<LiveCurve> {
    let curve_data = sender.get_account_data(&addrs.bonding_curve).await?;
    let state = decode_bonding_curve(&curve_data)?;
    let creator = decode_curve_creator(&curve_data);
    let creator_vault = creator.map(|c| CurveAddresses::derive(&addrs.mint, Some(&c)).creator_vault).flatten();

    let fee_recipient = match sender.get_account_data(&addrs.global).await {
        Ok(global_data) => decode_global_fee_recipient(&global_data).unwrap_or(DEFAULT_FEE_RECIPIENT),
        Err(_) => DEFAULT_FEE_RECIPIENT,
    };

    Ok(LiveCurve { state, fee_recipient, creator_vault })
}
