//! Engine trading: strategi EMA cross + RiskGuard, pemuat data CSV, dan backtest NautilusTrader.

pub mod backtest;
pub mod data;
pub mod db_writer;
pub mod ipv4_proxy;
pub mod metrics;
pub mod order_audit;
pub mod reconcile;
pub mod spot_stop;
pub mod strategy;

use bot_core::position_state::OpenPositionState;

/// Status posisi saat start setelah rekonsiliasi saldo dan order bursa (2A.2).
#[derive(Debug, Clone, PartialEq)]
pub enum StartupPosition {
    /// Tidak ada posisi terbuka yang perlu dikelola.
    Flat,
    /// Posisi terbuka sudah terverifikasi dan terlindungi stop di bursa.
    Recovered(OpenPositionState),
    /// Rekonsiliasi menemukan kejanggalan (misalnya saldo base tidak tercatat);
    /// entry baru ditolak dan tidak ada aset yang dijual otomatis.
    Blocked(&'static str),
}

/// Tipe bar NautilusTrader, di-re-export agar crate lain tidak perlu dependensi `nautilus-model` sendiri.
pub use nautilus_model::data::Bar;
