//! Pump.fun protocol layer: constants, PDA derivation, account/event decoding,
//! bonding-curve math, and instruction builders. Everything protocol-specific
//! lives here so the rest of the bot stays agnostic.

pub mod accounts;
pub mod bonding_curve;
pub mod constants;
pub mod events;
pub mod instructions;
pub mod spl;

pub use bonding_curve::{CurveState, Quote, LAMPORTS_PER_SOL};
pub use events::TradeEvent;
