//! Engine trading berbasis NautilusTrader + adapter Bybit.
//! Bawaan: mode demo, spot saja. Mode live ditolak kecuali config mode = "live"
//! DAN LIVE_TRADING_ENABLED=true di lingkungan.
//!
//! Kunci API dibaca adapter dari lingkungan:
//! - demo:    BYBIT_DEMO_API_KEY, BYBIT_DEMO_API_SECRET
//! - live:    BYBIT_API_KEY, BYBIT_API_SECRET
//!
//! Jalankan: cargo run -p bot-engine -- config/bot.toml
//! Backtest: set mode = "backtest" di config; data dari [strategy].data_path.

use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc, time::Duration};

use bot_core::config::{BotConfig, Mode};
use bot_engine::{
    StartupPosition, backtest, data,
    db_writer::DbWriter,
    ipv4_proxy,
    metrics::{self, Metrics},
    order_audit, reconcile, spot_stop,
    strategy::{EmaRiskStrategy, Journal},
};
use bot_notify::{Event, Notifier};
use nautilus_bybit::{
    common::enums::{BybitEnvironment, BybitProductType},
    config::{BybitDataClientConfig, BybitExecutionClientConfig},
    factories::{BybitDataClientFactory, BybitExecutionClientFactory},
};
use nautilus_common::enums::Environment;
use nautilus_core::string::secret::SecretString;
use nautilus_live::{config::LiveExecutionEngineConfig, node::LiveNode};
use nautilus_model::{
    identifiers::{AccountId, TraderId},
    instruments::Instrument,
};

/// Jeda heartbeat Telegram.
const HEARTBEAT: Duration = Duration::from_secs(3600);

fn bybit_environment(mode: Mode) -> anyhow::Result<BybitEnvironment> {
    match mode {
        Mode::Demo => Ok(BybitEnvironment::Demo),
        Mode::Live => Ok(BybitEnvironment::Mainnet),
        Mode::Backtest => {
            anyhow::bail!("mode backtest tidak memakai engine live; pakai backtest NautilusTrader")
        }
    }
}

fn run_backtest(cfg: &BotConfig) -> anyhow::Result<()> {
    let bar_type = data::bar_type(data::instrument_id(&cfg.symbol));
    let bars = data::load_csv(&cfg.strategy.data_path, bar_type)?;
    eprintln!(
        "bot-engine: backtest {} bar dari {}",
        bars.len(),
        cfg.strategy.data_path
    );
    println!("{}", backtest::run(cfg, bars)?);
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config/bot.toml".into());
    let cfg = BotConfig::from_file(&path)?;
    let live_flag = std::env::var("LIVE_TRADING_ENABLED").ok();
    let mode = cfg.effective_mode(live_flag.as_deref())?;
    if mode == Mode::Backtest {
        return run_backtest(&cfg);
    }
    let env = bybit_environment(mode)?;
    eprintln!("bot-engine: mode {mode:?}, simbol {}", cfg.symbol);

    let proxy_url = ipv4_proxy::spawn_from_env().await?;

    // 2A.2: cocokkan saldo & stop order di bursa sebelum LiveNode berjalan.
    let reconciled = reconcile::reconcile_on_startup(
        env,
        &cfg.symbol,
        Path::new(&cfg.strategy.state_path),
        cfg.strategy.stop_loss_pct,
        proxy_url.clone(),
    )
    .await?;
    let startup_position = reconciled.position;
    eprintln!("bot-engine: rekonsiliasi startup selesai: {startup_position:?}");

    let instrument = data::spot_instrument(&cfg.symbol)?;
    let instrument_id = instrument.id();
    let spot_stop_handle = spot_stop::spawn_spot_stop_worker(
        reconciled.client,
        AccountId::from("BYBIT-001"),
        instrument_id,
        cfg.symbol.clone(),
        reconciled.base,
        reconciled.price_precision,
    );
    let data_config = BybitDataClientConfig {
        environment: env,
        product_types: vec![BybitProductType::Spot],
        proxy_url: proxy_url.clone().map(SecretString::from),
        ..Default::default()
    };
    let exec_config = BybitExecutionClientConfig {
        environment: env,
        product_types: vec![BybitProductType::Spot],
        account_id: Some(AccountId::from("BYBIT-001")),
        proxy_url: proxy_url.clone().map(SecretString::from),
        ..Default::default()
    };

    let mut node = LiveNode::builder(TraderId::from("BOT-001"), Environment::Live)?
        .with_name("BYBIT-BOT-001".to_string())
        .with_exec_engine_config(LiveExecutionEngineConfig::default())
        .add_data_client(
            None,
            Box::new(BybitDataClientFactory::new()),
            Box::new(data_config),
        )?
        .add_exec_client(
            None,
            Box::new(BybitExecutionClientFactory::new()),
            Box::new(exec_config),
        )?
        .with_reconciliation(true)
        .build()?;

    // Metrik dan notifikasi hanya di demo/live; keduanya fail-safe dan tidak menghambat strategi.
    let metrics = Arc::new(Metrics::default());
    metrics::spawn_from_env(metrics.clone()).await;
    let notifier = Notifier::from_env();
    notifier.spawn_heartbeat(HEARTBEAT);
    // 2B.1 & 2B.2: DB opsional dan non-blocking; tanpa DATABASE_URL engine tetap jalan normal.
    let db_writer = match bot_db::pool_from_env() {
        Some(pool) => {
            match reconcile::build_spot_client(env, &cfg.symbol, proxy_url).await {
                Ok((audit_client, _, _)) => {
                    order_audit::spawn_order_audit(
                        audit_client,
                        AccountId::from("BYBIT-001"),
                        instrument_id,
                        pool.clone(),
                        notifier.clone(),
                    );
                }
                Err(e) => {
                    log::warn!("pemeriksa order (2B.2) nonaktif: gagal membuat klien HTTP: {e:#}")
                }
            }
            DbWriter::from_pool(pool)
        }
        None => DbWriter::disabled(),
    };
    let heartbeat_path = Path::new(&cfg.strategy.state_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("heartbeat.txt");
    if let StartupPosition::Blocked(reason) = &startup_position {
        notifier.send(Event::Error {
            context: "rekonsiliasi startup".into(),
            message: format!("entry diblokir tanpa menjual aset: {reason}"),
        });
    }

    let strategy = EmaRiskStrategy::new(
        instrument_id,
        data::bar_type(instrument_id),
        instrument.base_currency,
        instrument.quote_currency,
        cfg.risk,
        cfg.strategy.clone(),
        Rc::new(RefCell::new(Journal::default())),
    )
    .with_state_file(&cfg.strategy.state_path)
    .with_heartbeat_file(heartbeat_path)
    .with_bot_capital(cfg.strategy.bot_capital)
    .with_historical_warmup(true)
    .with_kill_poll(true)
    .with_startup_position(startup_position)
    .with_spot_stop(spot_stop_handle)
    .with_db_writer(db_writer)
    .with_observability(metrics, notifier, mode.as_str());
    node.add_strategy(strategy)?;
    node.run().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/bot.example.toml");

    #[test]
    fn maps_modes_to_environments() {
        assert!(matches!(
            bybit_environment(Mode::Demo).unwrap(),
            BybitEnvironment::Demo
        ));
        assert!(bybit_environment(Mode::Backtest).is_err());
    }

    #[test]
    fn live_mode_rejected_without_env_flag() {
        let s = EXAMPLE.replace("mode = \"demo\"", "mode = \"live\"");
        let cfg = BotConfig::from_toml_str(&s).unwrap();
        assert!(cfg.effective_mode(None).is_err());
        assert!(cfg.effective_mode(Some("false")).is_err());
    }

    #[test]
    fn backtest_mode_routes_to_runner() {
        let dir = std::env::temp_dir().join(format!("bot-engine-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("bars.csv");
        let mut text = String::from("ts,open,high,low,close,volume\n");
        for i in 0..60u64 {
            let p = 40_000.0 + (i as f64 * 0.3).sin() * 500.0;
            let ts = 1_704_067_200_000 + i * 3_600_000;
            text.push_str(&format!("{ts},{p},{},{},{p},1\n", p + 50.0, p - 50.0));
        }
        std::fs::write(&csv, text).unwrap();
        let s = EXAMPLE.replace("mode = \"demo\"", "mode = \"backtest\"");
        let mut cfg = BotConfig::from_toml_str(&s).unwrap();
        cfg.strategy.data_path = csv.to_string_lossy().into_owned();
        assert_eq!(cfg.effective_mode(None).unwrap(), Mode::Backtest);
        run_backtest(&cfg).unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
}
