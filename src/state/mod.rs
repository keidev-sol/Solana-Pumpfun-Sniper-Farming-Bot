//! Price/state tracking. `StateTracker` folds the classified-trade stream into
//! a live position + price + PnL view; the orchestration that pumps the Redis
//! stream through it lives in `crate::monitor`.

pub mod tracker;

pub use tracker::{StateSnapshot, StateTracker};
