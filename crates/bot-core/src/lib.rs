//! Inti bot: konfigurasi, pengaman risiko, indikator, sinyal contoh, dan backtest sederhana.
//! Crate ini tidak menyentuh jaringan, jadi seluruhnya bisa diuji dengan `cargo test`.

pub mod backtest;
pub mod config;
pub mod features;
pub mod indicators;
pub mod risk;
pub mod signal;
