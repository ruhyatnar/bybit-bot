//! Agen riset strategi dengan Rig. Agen HANYA bisa menjalankan backtest NautilusTrader
//! (`bot_engine::backtest::run`) di data lokal. Ia tidak punya akses ke kunci API Bybit,
//! tidak bisa mengubah aturan risiko, dan tidak bisa menyalakan strategi atau live.
//! Setiap hasil harus Anda tinjau sendiri.
//!
//! Batas yang dipaksa di kode: hanya 80% data pertama yang dilihat (20% terakhir adalah
//! holdout), maksimal 8 backtest per sesi, hanya ema_fast/ema_slow yang bisa diubah
//! (0 < fast < slow <= 400), mode config dipaksa backtest. Setiap backtest yang berjalan
//! dicatat ke PostgreSQL (tabel agent_trials) bila DATABASE_URL tersedia; bila tidak,
//! percobaan tetap jalan dan hanya diberi catatan "tidak dicatat".
//!
//! Jalankan: ANTHROPIC_API_KEY=... cargo run -p bot-agent -- data/BTCUSDT_1h.csv [config/bot.example.toml]
//! (pemakaian API model dikenakan biaya oleh penyedia model)

mod lab;

use bot_core::config::BotConfig;
use lab::{Lab, MAX_TRIALS};
use rig::prelude::*;
use rig::providers::anthropic::{self, Anthropic};
use rig::tool::ToolExecutionError;
use std::sync::OnceLock;

static LAB: OnceLock<Lab> = OnceLock::new();

/// Jalankan backtest EMA cross (fast < slow) pada data historis lokal, sudah termasuk biaya 0,1% per order.
#[rig::rig_tool]
async fn run_backtest(fast: u32, slow: u32) -> Result<String, ToolExecutionError> {
    match LAB.get() {
        Some(lab) => Ok(lab.run_trial(fast, slow).await),
        None => Ok("data belum dimuat".into()),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| "data/BTCUSDT_1h.csv".into());
    let config_path = args
        .next()
        .unwrap_or_else(|| "config/bot.example.toml".into());
    let cfg = BotConfig::from_file(&config_path)?;
    let all_bars = lab::load_bars(&cfg, &path)?;
    anyhow::ensure!(all_bars.len() >= 10, "data terlalu sedikit: {path}");
    let pool = bot_db::pool_from_env();
    if pool.is_none() {
        eprintln!("bot-agent: DATABASE_URL tidak tersedia, percobaan tidak akan dicatat");
    }
    let lab = Lab::new(cfg, &all_bars, path, pool);
    eprintln!(
        "bot-agent: agen melihat {} bar (holdout 20% disembunyikan)",
        lab.bar_count()
    );
    LAB.set(lab).ok();

    let model = Anthropic::from_env()?.completion(anthropic::CLAUDE_SONNET_5_5);
    let agent = AgentBuilder::new(model)
        .preamble(format!(
            "Kamu asisten riset strategi. Usulkan pasangan parameter EMA, uji dengan run_backtest \
             (backtest NautilusTrader, sudah termasuk biaya), lalu laporkan dalam bahasa Indonesia: \
             hasil setelah biaya, drawdown, jumlah trade, dan risiko overfitting. Maksimal \
             {MAX_TRIALS} kali run_backtest per sesi; percobaan berikutnya ditolak. Jangan \
             menyarankan live trading."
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
