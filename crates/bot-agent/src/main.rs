//! Agen riset strategi dengan Rig. Agen HANYA bisa menjalankan backtest di data lokal.
//! Ia tidak punya akses ke kunci API Bybit, tidak bisa mengubah aturan risiko, dan
//! tidak bisa menyalakan strategi. Setiap hasil harus Anda tinjau sendiri.
//!
//! Jalankan: ANTHROPIC_API_KEY=... cargo run -p bot-agent -- data/BTCUSDT_1h.csv
//! (pemakaian API model dikenakan biaya oleh penyedia model)

use bot_core::{backtest, config::RiskConfig};
use rig::prelude::*;
use rig::providers::anthropic::{self, Anthropic};
use rig::tool::ToolExecutionError;
use std::sync::OnceLock;

static CANDLES: OnceLock<Vec<backtest::Candle>> = OnceLock::new();
const MAX_TRIALS_NOTE: &str = "Maksimal 8 kali run_backtest per sesi.";

fn risk() -> RiskConfig {
    RiskConfig {
        risk_per_trade: 0.005,
        max_daily_loss: 0.02,
        max_total_drawdown: 0.10,
        max_open_positions: 1,
        fee_rate: 0.001,
    }
}

/// Jalankan backtest EMA cross (fast < slow) pada data historis lokal, sudah termasuk biaya 0,1% per order.
#[rig::rig_tool]
fn run_backtest(fast: u32, slow: u32) -> Result<String, ToolExecutionError> {
    let candles = CANDLES.get().map(|c| c.as_slice()).unwrap_or(&[]);
    if fast == 0 || fast >= slow || slow > 400 {
        return Ok("parameter ditolak: butuh 0 < fast < slow <= 400".into());
    }
    let r = backtest::run_ema_cross(candles, fast as usize, slow as usize, risk(), 1000.0);
    Ok(format!(
        "EMA {fast}/{slow}: return {:.2}%, max drawdown {:.2}%, trades {}, win rate {:.0}%",
        r.return_pct,
        r.max_drawdown_pct,
        r.trades,
        r.win_rate * 100.0
    ))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "data/BTCUSDT_1h.csv".into());
    let text = std::fs::read_to_string(&path)?;
    let candles = backtest::parse_csv(&text).map_err(anyhow::Error::msg)?;
    // Simpan 20% data terakhir sebagai data uji akhir yang tidak dilihat agen.
    let cut = candles.len() * 8 / 10;
    CANDLES.set(candles[..cut].to_vec()).ok();

    let model = Anthropic::from_env()?.completion(anthropic::CLAUDE_SONNET_5_5);
    let agent = AgentBuilder::new(model)
        .preamble(format!(
            "Kamu asisten riset strategi. Usulkan pasangan parameter EMA, uji dengan run_backtest, \
             lalu laporkan dalam bahasa Indonesia: hasil setelah biaya, drawdown, jumlah trade, dan \
             risiko overfitting. {MAX_TRIALS_NOTE} Jangan menyarankan live trading."
        ))
        .tool(RunBacktest)
        .default_max_turns(10)
        .build();
    let laporan = agent
        .prompt("Cari pasangan EMA yang layak diuji lebih lanjut untuk data ini.")
        .await?;
    println!("{}", laporan.output());
    Ok(())
}
