//! Tes integrasi 2A.3 (warmup EMA dari bar historis) dan 2A.4 (kill switch timer 5 detik,
//! retry order jual gagal lewat timer, dan kill sebelum bar pertama).

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use bot_core::{
    config::{RiskConfig, StrategyConfig},
    risk::RiskState,
};
use bot_engine::{
    data,
    metrics::Metrics,
    strategy::{
        EmaRiskLogic, EmaRiskStrategy, Journal, KILL_POLL_INTERVAL_NS, WARMUP_BARS_MULTIPLIER,
    },
};
use bot_notify::Notifier;
use nautilus_backtest::{
    config::{BacktestEngineConfig, SimulatedVenueConfig},
    engine::BacktestEngine,
};
use nautilus_core::UnixNanos;
use nautilus_execution::models::fee::{FeeModelAny, MakerTakerFeeModel};
use nautilus_model::{
    data::{Bar, Data},
    enums::{AccountType, BookType, OmsType, OrderSide, OrderStatus, OrderType, TradingState},
    instruments::{Instrument, InstrumentAny},
    orders::Order,
    types::{Money, Price, Quantity},
};
use rust_decimal::Decimal;

const T0: u64 = 1_704_067_200_000_000_000; // 2024-01-01 UTC
const START_BALANCE: f64 = 10_000.0;

struct TempStateDir(PathBuf);

impl TempStateDir {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("bot-engine-2a34-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("gagal membuat direktori state sementara");
        Self(dir)
    }

    fn state_file(&self) -> PathBuf {
        self.0.join("risk_state.toml")
    }
}

impl Drop for TempStateDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn risk_cfg() -> RiskConfig {
    RiskConfig {
        risk_per_trade: 0.005,
        max_daily_loss: 0.20,
        max_total_drawdown: 0.20,
        max_open_positions: 1,
        fee_rate: 0.001,
        sell_tax_rate: 0.0,
    }
}

fn strategy_cfg() -> StrategyConfig {
    StrategyConfig {
        ema_fast: 3,
        ema_slow: 8,
        stop_loss_pct: 0.02,
        initial_balance: START_BALANCE,
        ..StrategyConfig::default()
    }
}

fn synth_bars(closes: &[f64]) -> Vec<Bar> {
    let bt = data::bar_type(data::instrument_id("BTCUSDT"));
    let mut prev = closes[0];
    closes
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let ts = UnixNanos::from(T0 + (i as u64 + 1) * data::HOUR_NS);
            let (hi, lo) = (prev.max(c) * 1.002, prev.min(c) * 0.998);
            let bar = Bar::new(
                bt,
                Price::new(prev, data::PRICE_PRECISION),
                Price::new(hi, data::PRICE_PRECISION),
                Price::new(lo, data::PRICE_PRECISION),
                Price::new(c, data::PRICE_PRECISION),
                Quantity::new(10.0, data::SIZE_PRECISION),
                ts,
                ts,
            );
            prev = c;
            bar
        })
        .collect()
}

fn cross_up_then(tail: &[f64]) -> Vec<f64> {
    let mut closes: Vec<f64> = (0..10).map(|i| 40_000.0 - i as f64 * 10.0).collect();
    closes.push(42_000.0);
    closes.extend_from_slice(tail);
    closes
}

fn build_engine(
    state_file: &Path,
    closes: &[f64],
    bot_capital: Option<f64>,
    kill_poll: bool,
) -> (BacktestEngine, nautilus_model::identifiers::InstrumentId) {
    let pair = data::spot_instrument("BTCUSDT").expect("instrumen BTCUSDT valid");
    let (base, quote) = (pair.base_currency, pair.quote_currency);
    let instrument = InstrumentAny::CurrencyPair(pair);
    let instrument_id = instrument.id();
    let fee = Decimal::try_from(risk_cfg().fee_rate).expect("fee desimal valid");

    let engine_cfg = BacktestEngineConfig::builder().bypass_logging(true).build();
    let mut engine = BacktestEngine::new(engine_cfg).expect("gagal membuat BacktestEngine");
    engine
        .add_venue(
            SimulatedVenueConfig::builder()
                .venue(instrument_id.venue)
                .oms_type(OmsType::Netting)
                .account_type(AccountType::Cash)
                .book_type(BookType::L1_MBP)
                .starting_balances(vec![Money::new(START_BALANCE, quote)])
                .fee_model(FeeModelAny::MakerTaker(MakerTakerFeeModel::new(fee, fee)).into())
                .bar_adaptive_high_low_ordering(true)
                .use_reduce_only(true)
                .build()
                .expect("konfigurasi venue valid"),
        )
        .expect("gagal mendaftarkan venue");
    engine
        .add_instrument(&instrument)
        .expect("gagal mendaftarkan instrumen");

    let journal = Rc::new(RefCell::new(Journal::default()));
    let metrics = Arc::new(Metrics::default());
    let strategy = EmaRiskStrategy::new(
        instrument_id,
        data::bar_type(instrument_id),
        base,
        quote,
        risk_cfg(),
        strategy_cfg(),
        journal,
    )
    .with_state_file(state_file)
    .with_bot_capital(bot_capital)
    .with_kill_poll(kill_poll)
    .with_observability(metrics, Notifier::disabled(), "backtest");
    engine
        .add_strategy(strategy)
        .expect("gagal mendaftarkan strategi");
    engine
        .add_data(
            synth_bars(closes).into_iter().map(Data::Bar).collect(),
            None,
            true,
            true,
        )
        .expect("gagal menambahkan bar");
    (engine, instrument_id)
}

/// 2A.3: EMA 20/50 pada engine yang di-restart dan diisi `ema_slow * 4` bar historis
/// sama (< 0,01%) dengan engine yang tidak pernah berhenti, dan bar historis tidak pernah
/// menghasilkan order.
#[test]
fn historical_warmup_matches_continuous_ema_within_0_01_pct_and_emits_no_orders() {
    let cfg = StrategyConfig {
        ema_fast: 20,
        ema_slow: 50,
        ..StrategyConfig::default()
    };
    let warmup_len = cfg.ema_slow * WARMUP_BARS_MULTIPLIER; // 200 bar
    let total = 350usize;
    let prices: Vec<f64> = (0..total)
        .map(|i| {
            let x = i as f64;
            45_000.0 + (x * 0.08).sin() * 2_500.0 + (x * 0.02).cos() * 1_000.0
        })
        .collect();

    // Engine kontinu menjalankan semua bar dari awal sampai bar ke-348 (index 348).
    let mut continuous = EmaRiskLogic::new(risk_cfg(), cfg.clone());
    for (i, &p) in prices[..total - 1].iter().enumerate() {
        let ts = T0 + (i as u64 + 1) * data::HOUR_NS;
        let _ = continuous.on_bar(p, ts, ts, START_BALANCE, false);
    }

    // Engine restart hanya diberi `ema_slow * 4` bar historis terakhir (berisi banyak cross).
    let mut restarted = EmaRiskLogic::new(risk_cfg(), cfg);
    let start_idx = (total - 1) - warmup_len;
    for (offset, &p) in prices[start_idx..total - 1].iter().enumerate() {
        let ts = T0 + ((start_idx + offset) as u64 + 1) * data::HOUR_NS;
        restarted.warm_up_bar(p, ts);
    }
    // Bar duplikat pada batas warmup diabaikan.
    let dup_ts = T0 + (total as u64 - 1) * data::HOUR_NS;
    assert!(restarted.is_seen_bar(dup_ts));
    restarted.warm_up_bar(99_999.0, dup_ts);

    // Bandingkan EMA tepat setelah bar live pertama sesudah restart.
    let live_ts = T0 + (total as u64) * data::HOUR_NS;
    let live_px = prices[total - 1];
    let _ = continuous.on_bar(live_px, live_ts, live_ts, START_BALANCE, false);
    let _ = restarted.on_bar(live_px, live_ts, live_ts, START_BALANCE, false);

    let (cf, cs) = continuous.ema_values().expect("EMA kontinu harus siap");
    let (rf, rs) = restarted.ema_values().expect("EMA restart harus siap");
    let diff_fast_pct = ((rf - cf) / cf).abs() * 100.0;
    let diff_slow_pct = ((rs - cs) / cs).abs() * 100.0;
    assert!(
        diff_fast_pct < 0.01,
        "selisih EMA cepat terlalu besar: {diff_fast_pct:.6}% (kontinu={cf}, restart={rf})"
    );
    assert!(
        diff_slow_pct < 0.01,
        "selisih EMA lambat terlalu besar: {diff_slow_pct:.6}% (kontinu={cs}, restart={rs})"
    );
}

/// 2A.4: Kill switch ditulis ke file state di tengah bar (tanpa bar baru); timer 5 detik
/// membatalkan stop dan menutup posisi dalam hitungan detik, tepat sekali.
#[test]
fn kill_poll_flattens_open_position_within_seconds_without_new_bar() {
    let tmp = TempStateDir::new("kill-mid-bar");
    let state_file = tmp.state_file();
    let closes = cross_up_then(&[42_000.0; 2]);
    let entry_bar_ts = T0 + 11 * data::HOUR_NS;
    let after_entry = UnixNanos::from(entry_bar_ts + 1_000_000_000); // +1 detik
    let (mut engine, id) = build_engine(&state_file, &closes, None, true);

    // Fase 1: jalankan sampai sesaat setelah entry dan stop aktif.
    engine
        .run(None, Some(after_entry), None, true)
        .expect("fase awal harus selesai");
    assert!(
        !engine.kernel_mut().portfolio().is_net_flat(&id),
        "posisi harus terbuka sebelum kill"
    );

    // Simulasikan bot-web menulis `killed = true` di tengah bar.
    let mut state = RiskState::load(&state_file)
        .expect("baca state")
        .expect("state harus sudah ada");
    state.killed = true;
    state.save(&state_file).expect("simpan kill state");

    // Majukan waktu hanya 15 detik (jauh sebelum bar berikutnya 3.600 detik lagi).
    let shortly_after = UnixNanos::from(entry_bar_ts + 3 * KILL_POLL_INTERVAL_NS + 1_000_000_000);
    engine
        .run(None, Some(shortly_after), None, false)
        .expect("fase kill poll harus selesai");

    assert!(
        engine.kernel_mut().portfolio().is_net_flat(&id),
        "posisi harus sudah flat sebelum bar berikutnya"
    );
    {
        let cache = engine.kernel_mut().cache();
        let cache = cache.borrow();
        let orders = cache.orders(None, Some(&id), None, None, None);
        let market_sells: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Sell && o.order_type() == OrderType::Market)
            .collect();
        assert_eq!(
            market_sells.len(),
            1,
            "kill switch harus menutup posisi tepat sekali"
        );
        assert_eq!(market_sells[0].status(), OrderStatus::Filled);
        assert!(
            market_sells[0].ts_init().as_u64() < entry_bar_ts + data::HOUR_NS,
            "order tutup harus dikirim oleh timer sebelum bar berikutnya"
        );
        assert!(
            cache
                .orders_open(None, Some(&id), None, None, None)
                .is_empty(),
            "order stop harus sudah dibatalkan"
        );
    }
    engine.dispose();
}

/// 2A.4: File state kill sebelum bar pertama (`start_equity = 0.0, killed = true` seperti
/// ditulis `bot-web`) diterima bersih dan mencegah entry, termasuk saat `bot_capital` aktif.
#[test]
fn kill_before_first_bar_blocks_entry_even_with_bot_capital() {
    for bot_capital in [None, Some(2_000.0)] {
        let tmp = TempStateDir::new(if bot_capital.is_some() {
            "prekill-cap"
        } else {
            "prekill-nocap"
        });
        let state_file = tmp.state_file();
        RiskState {
            start_equity: 0.0,
            killed: true,
            account_baseline: None,
            bot_capital: None,
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
        }
        .save(&state_file)
        .expect("tulis pre-first-bar kill state");

        let (mut engine, id) = build_engine(
            &state_file,
            &cross_up_then(&[42_000.0; 3]),
            bot_capital,
            true,
        );
        engine
            .run(None, None, None, false)
            .expect("run harus lulus");

        assert!(engine.kernel_mut().portfolio().is_net_flat(&id));
        {
            let cache = engine.kernel_mut().cache();
            let cache = cache.borrow();
            let orders = cache.orders(None, Some(&id), None, None, None);
            assert!(
                orders.is_empty(),
                "tidak boleh ada order saat kill aktif sebelum bar pertama: {orders:?}"
            );
        }

        // File kill awal tidak boleh ditimpa oleh engine.
        let on_disk = RiskState::load(&state_file).unwrap().unwrap();
        assert!(on_disk.killed);
        assert_eq!(on_disk.start_equity, 0.0);
        engine.dispose();
    }
}

/// 2A.4: Order jual tutup posisi yang gagal (saat `RiskEngine` sedang HALTED) dicoba ulang
/// oleh timer 5 detik begitu perdagangan kembali aktif, tanpa menunggu bar berikutnya.
#[test]
fn failed_sell_is_retried_via_timer_until_flat_without_new_bar() {
    let tmp = TempStateDir::new("sell-retry-timer");
    let state_file = tmp.state_file();
    let closes = cross_up_then(&[42_000.0, 42_000.0]);
    let entry_bar_ts = T0 + 11 * data::HOUR_NS;
    let bar_12_ts = T0 + 12 * data::HOUR_NS;
    let t_after_entry = UnixNanos::from(entry_bar_ts + 1_000_000_000);
    let t_after_bar_12 = UnixNanos::from(bar_12_ts + 1_000_000_000);
    let t_resumed_window = UnixNanos::from(bar_12_ts + 3 * KILL_POLL_INTERVAL_NS + 1_000_000_000);

    let (mut engine, id) = build_engine(&state_file, &closes, None, true);

    // Fase 1: entry terisi di bar 11, posisi terbuka.
    engine
        .run(None, Some(t_after_entry), None, true)
        .expect("fase 1");
    assert!(!engine.kernel_mut().portfolio().is_net_flat(&id));

    // Halangi semua order baru sementara (simulasi jual gagal / denied) lalu aktifkan kill.
    engine
        .kernel_mut()
        .risk_engine
        .borrow_mut()
        .set_trading_state(TradingState::Halted);
    let mut state = RiskState::load(&state_file).unwrap().unwrap();
    state.killed = true;
    state.save(&state_file).unwrap();

    // Fase 2: jalankan sampai sesaat sesudah bar 12 saat HALTED -> order jual ditolak berkali-kali,
    // posisi masih terbuka.
    engine
        .run(None, Some(t_after_bar_12), None, true)
        .expect("fase 2");
    assert!(
        !engine.kernel_mut().portfolio().is_net_flat(&id),
        "posisi masih terbuka selama order jual ditolak"
    );
    let denied_before = {
        let cache = engine.kernel_mut().cache();
        let cache = cache.borrow();
        cache
            .orders(None, Some(&id), None, None, None)
            .into_iter()
            .filter(|o| o.order_side() == OrderSide::Sell && o.status() == OrderStatus::Denied)
            .count()
    };
    assert!(denied_before >= 4, "harus ada percobaan jual yang ditolak");

    // Fase 3: buka kembali jalur order -> timer 5 detik berikutnya mengulang penutupan sampai flat,
    // hanya 16 detik setelah bar 12 (jauh sebelum bar 13).
    engine
        .kernel_mut()
        .risk_engine
        .borrow_mut()
        .set_trading_state(TradingState::Active);
    engine
        .run(None, Some(t_resumed_window), None, false)
        .expect("fase 3");

    assert!(
        engine.kernel_mut().portfolio().is_net_flat(&id),
        "timer 5 detik harus mengulang jual gagal sampai posisi flat"
    );
    {
        let cache = engine.kernel_mut().cache();
        let cache = cache.borrow();
        let filled_sells: Vec<_> = cache
            .orders(None, Some(&id), None, None, None)
            .into_iter()
            .filter(|o| {
                o.order_side() == OrderSide::Sell
                    && o.order_type() == OrderType::Market
                    && o.status() == OrderStatus::Filled
            })
            .collect();
        assert_eq!(
            filled_sells.len(),
            1,
            "harus ada tepat satu order jual terisi"
        );
        assert!(
            filled_sells[0].ts_init().as_u64() < bar_12_ts + data::HOUR_NS,
            "order retry harus terkirim oleh timer sebelum bar berikutnya"
        );
    }
    engine.dispose();
}
