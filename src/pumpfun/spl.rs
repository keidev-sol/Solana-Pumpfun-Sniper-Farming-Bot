//! Minimal SPL Token / Associated-Token-Account helpers, inlined to avoid
//! depending on the `spl-token` / `spl-associated-token-account` crates.
//!
//! Those crates transitively pull `spl-token-2022` -> the old
//! `curve25519-dalek 3.2.1`, which pins `zeroize <1.4` and conflicts
//! irreconcilably with `rustls` (`zeroize >=1.6`) used by reqwest/tonic TLS.
//! We only need ATA derivation, the idempotent-create instruction, and two
//! program ids — so we provide them directly.

use solana_sdk::instruction::{AccountMeta, Instruction};
use solana_sdk::{pubkey, pubkey::Pubkey, system_program};

/// SPL Token program (classic). Pump.fun mints are classic SPL tokens.
pub const TOKEN_PROGRAM: Pubkey = pubkey!("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");

/// Associated Token Account program.
pub const ASSOCIATED_TOKEN_PROGRAM: Pubkey =
    pubkey!("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");

/// Derive the associated token account address for `wallet` + `mint`
/// (classic token program). Mirrors `spl_associated_token_account`.
pub fn get_associated_token_address(wallet: &Pubkey, mint: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(
        &[wallet.as_ref(), TOKEN_PROGRAM.as_ref(), mint.as_ref()],
        &ASSOCIATED_TOKEN_PROGRAM,
    )
    .0
}

/// Build a `CreateIdempotent` instruction for the associated token account.
/// Account order matches the ATA program: funding, ata, wallet, mint,
/// system_program, token_program. Instruction data `[1]` selects the
/// idempotent variant (won't fail if the ATA already exists).
pub fn create_associated_token_account_idempotent(
    funding: &Pubkey,
    wallet: &Pubkey,
    mint: &Pubkey,
    token_program: &Pubkey,
) -> Instruction {
    let ata = get_associated_token_address(wallet, mint);
    Instruction {
        program_id: ASSOCIATED_TOKEN_PROGRAM,
        accounts: vec![
            AccountMeta::new(*funding, true),
            AccountMeta::new(ata, false),
            AccountMeta::new_readonly(*wallet, false),
            AccountMeta::new_readonly(*mint, false),
            AccountMeta::new_readonly(system_program::ID, false),
            AccountMeta::new_readonly(*token_program, false),
        ],
        data: vec![1],
    }
}
