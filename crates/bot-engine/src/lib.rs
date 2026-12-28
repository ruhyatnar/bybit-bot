//! Engine trading: strategi EMA cross + RiskGuard, pemuat data CSV, dan backtest NautilusTrader.

pub mod backtest;
pub mod data;
pub mod metrics;
pub mod strategy;

/// Tipe bar NautilusTrader, di-re-export agar crate lain tidak perlu dependensi `nautilus-model` sendiri.
pub use nautilus_model::data::Bar;
