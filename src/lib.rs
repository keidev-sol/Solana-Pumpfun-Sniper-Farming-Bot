//! Pump.fun launch-and-exit bot.
//!
//! Pipeline: Yellowstone gRPC -> detector (classify) -> Redis (hot stream +
//! state) -> price/state tracker -> exit engine -> Postgres (audit/history).
//!
//! Modules:
//!   * [`pumpfun`] — protocol constants, PDAs, curve math, instruction builders
//!   * [`detector`] — gRPC subscription + buy/sell + sniper classification
//!   * [`state`]    — live price / position / PnL tracking
//!   * [`exit`]     — trigger evaluation + slippage-protected sell execution
//!   * [`launcher`] — atomic create + dev-buy via Jito bundle
//!   * [`tx`]/[`jito`] — transaction building, simulation, sending, bundles
//!   * [`storage`]  — Postgres persistence + Redis hot state

pub mod api;
pub mod config;
pub mod detector;
pub mod exit;
pub mod jito;
pub mod launcher;
pub mod monitor;
pub mod pumpfun;
pub mod replay;
pub mod state;
pub mod storage;
pub mod tx;
pub mod types;
