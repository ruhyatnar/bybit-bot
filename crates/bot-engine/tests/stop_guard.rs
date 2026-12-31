//! Tes integrasi penjaga stop-loss 10 detik lewat `BacktestEngine` nyata (NautilusTrader 0.71.0).
//!
//! Penjaga: stop yang belum `Accepted` dalam 10 detik, atau yang dibatalkan/kedaluwarsa di luar
//! rencana saat posisi terbuka, harus menutup posisi dan dicatat sebagai error. Exit yang
//! disengaja, `flatten()`, dan stop yang terisi tidak boleh memicu alarm palsu.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use bot_core::config::{RiskConfig, StrategyConfig};
use bot_engine::{
    data,
    metrics::Metrics,
    strategy::{EmaRiskStrategy, Journal},
};
use bot_notify::Notifier;
use nautilus_backtest::{
    config::{BacktestEngineConfig, SimulatedVenueConfig},
    engine::BacktestEngine,
};
use nautilus_common::{
    messages::execution::{CancelOrder, TradingCommand},
    msgbus::{self, switchboard::MessagingSwitchboard},
};
use nautilus_core::{DurationNanos, UUID4, UnixNanos};
use nautilus_execution::models::{
    fee::{FeeModelAny, MakerTakerFeeModel},
    latency::{LatencyModelHandle, StaticLatencyModel},
};
use nautilus_model::{
    data::{Bar, Data},
    enums::{AccountType, BookType, OmsType, OrderSide, OrderStatus, OrderType},
    identifiers::InstrumentId,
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
        let dir = std::env::temp_dir().join(format!(
            "bot-engine-stopguard-{name}-{}",
            std::process::id()
        ));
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

/// Turun lalu loncat ke 42.000 (cross bullish pada bar ke-11, stop 41.160) dan `tail` sesudahnya.
fn cross_up_then(tail: &[f64]) -> Vec<f64> {
    let mut closes: Vec<f64> = (0..10).map(|i| 40_000.0 - i as f64 * 10.0).collect();
    closes.push(42_000.0);
    closes.extend_from_slice(tail);
    closes
}

struct Harness {
    engine: BacktestEngine,
    instrument_id: InstrumentId,
    journal: Rc<RefCell<Journal>>,
    metrics: Arc<Metrics>,
}

impl Harness {
    fn new(
        state_file: &Path,
        closes: &[f64],
        latency_model: Option<LatencyModelHandle>,
        reject_stop_orders: bool,
    ) -> Self {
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
                    .reject_stop_orders(reject_stop_orders)
                    .use_reduce_only(true)
                    .maybe_latency_model(latency_model)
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
            journal.clone(),
        )
        .with_state_file(state_file)
        .with_observability(metrics.clone(), Notifier::disabled(), "backtest");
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
        Self {
            engine,
            instrument_id,
            journal,
            metrics,
        }
    }

    fn run(&mut self) {
        self.engine
            .run(None, None, None, false)
            .expect("backtest harus selesai tanpa error");
    }

    fn errors(&self) -> u64 {
        self.metrics
            .render()
            .lines()
            .find_map(|l| l.strip_prefix("bot_errors_total "))
            .and_then(|v| v.trim().parse().ok())
            .expect("metrik bot_errors_total harus ada")
    }

    fn timer_names(&mut self) -> Vec<String> {
        let clock = self.engine.kernel_mut().clock();
        let clock = clock.borrow();
        clock.timer_names().into_iter().map(str::to_owned).collect()
    }

    fn is_flat(&mut self) -> bool {
        let id = self.instrument_id;
        self.engine.kernel_mut().portfolio().is_net_flat(&id)
    }

    /// (side, type, status) semua order instrumen, urut waktu inisialisasi.
    fn orders(&mut self) -> Vec<(OrderSide, OrderType, OrderStatus)> {
        let cache = self.engine.kernel_mut().cache();
        let cache = cache.borrow();
        let mut orders = cache.orders(None, Some(&self.instrument_id), None, None, None);
        orders.sort_by_key(|o| o.ts_init());
        orders
            .iter()
            .map(|o| (o.order_side(), o.order_type(), o.status()))
            .collect()
    }
}

fn insert_latency(secs: u64) -> LatencyModelHandle {
    LatencyModelHandle::new(StaticLatencyModel::new(
        DurationNanos::ZERO,
        DurationNanos::from_secs(secs),
        DurationNanos::ZERO,
        DurationNanos::ZERO,
    ))
}

/// Stop diterima bursa seketika: timer dibatalkan, tanpa error, tanpa flatten, posisi tetap terbuka.
#[test]
fn stop_accepted_in_time_keeps_position_without_flatten() {
    let tmp = TempStateDir::new("accepted");
    let mut h = Harness::new(
        &tmp.state_file(),
        &cross_up_then(&[42_000.0; 5]),
        None,
        false,
    );
    h.run();

    assert_eq!(
        h.errors(),
        0,
        "stop diterima tidak boleh menghasilkan error"
    );
    assert!(
        h.timer_names().is_empty(),
        "timer stop_confirm harus dibatalkan"
    );
    assert!(!h.is_flat(), "posisi harus tetap terbuka");
    assert_eq!(
        h.orders(),
        vec![
            (OrderSide::Buy, OrderType::Market, OrderStatus::Filled),
            (
                OrderSide::Sell,
                OrderType::StopMarket,
                OrderStatus::Accepted
            ),
        ],
        "tanpa order flatten"
    );
    h.engine.dispose();
}

/// Stop baru diterima 15 detik setelah dikirim (> 10 detik): penjaga menutup posisi dan mencatat error.
#[test]
fn stop_not_accepted_within_10s_flattens_and_reports_error() {
    let tmp = TempStateDir::new("timeout");
    let mut h = Harness::new(
        &tmp.state_file(),
        &cross_up_then(&[42_000.0; 5]),
        Some(insert_latency(15)),
        false,
    );
    h.run();

    assert!(h.errors() >= 1, "timeout stop harus dicatat sebagai error");
    assert!(h.is_flat(), "posisi harus ditutup setelah timeout");
    assert!(h.timer_names().is_empty());
    let orders = h.orders();
    let flatten_sells = orders
        .iter()
        .filter(|(s, t, _)| *s == OrderSide::Sell && *t == OrderType::Market)
        .count();
    assert_eq!(flatten_sells, 1, "tepat satu order flatten: {orders:?}");
    h.engine.dispose();
}

/// Stop terisi (harga jatuh di bawah trigger): bersih, tanpa error, tanpa flatten, tanpa timer.
#[test]
fn stop_fill_clears_state_without_error() {
    let tmp = TempStateDir::new("filled");
    let mut h = Harness::new(
        &tmp.state_file(),
        &cross_up_then(&[41_000.0; 4]),
        None,
        false,
    );
    h.run();

    assert_eq!(h.errors(), 0);
    assert!(h.timer_names().is_empty());
    assert!(h.is_flat());
    assert_eq!(h.journal.borrow().stop_fills, 1);
    assert_eq!(
        h.orders(),
        vec![
            (OrderSide::Buy, OrderType::Market, OrderStatus::Filled),
            (OrderSide::Sell, OrderType::StopMarket, OrderStatus::Filled),
        ]
    );
    h.engine.dispose();
}

/// Exit disengaja (cross turun) membatalkan stop sendiri: pembatalan itu bukan alarm,
/// dan tidak ada flatten kedua.
#[test]
fn intentional_exit_cancels_stop_without_false_alarm() {
    let tmp = TempStateDir::new("exit");
    // Dataran lalu turun pelan: EMA cepat memotong turun sebelum harga menyentuh stop 41.160.
    let mut tail = vec![42_000.0; 12];
    tail.extend((1..=10).map(|i| 42_000.0 - i as f64 * 60.0));
    let mut h = Harness::new(&tmp.state_file(), &cross_up_then(&tail), None, false);
    h.run();

    assert_eq!(h.errors(), 0, "exit disengaja tidak boleh dihitung error");
    assert!(h.timer_names().is_empty());
    assert!(h.is_flat());
    assert_eq!(h.journal.borrow().stop_fills, 0);
    let orders = h.orders();
    let flatten_sells = orders
        .iter()
        .filter(|(s, t, _)| *s == OrderSide::Sell && *t == OrderType::Market)
        .count();
    assert_eq!(flatten_sells, 1, "tepat satu order exit: {orders:?}");
    assert!(
        orders.contains(&(
            OrderSide::Sell,
            OrderType::StopMarket,
            OrderStatus::Canceled
        )),
        "stop harus dibatalkan oleh exit: {orders:?}"
    );
    h.engine.dispose();
}

/// Stop berlatensi 2 detik (< 10 detik): timer 1 detik sempat menyelesaikan antrean venue,
/// stop menjadi `Accepted`, timer dibatalkan, tanpa error dan tanpa flatten palsu.
#[test]
fn stop_accepted_within_10s_with_latency_keeps_position_without_flatten() {
    let tmp = TempStateDir::new("accepted-2s");
    let mut h = Harness::new(
        &tmp.state_file(),
        &cross_up_then(&[42_000.0; 5]),
        Some(insert_latency(2)),
        false,
    );
    h.run();

    assert_eq!(
        h.errors(),
        0,
        "stop berlatensi 2 dtk (<10 dtk) tidak boleh memicu error"
    );
    assert!(
        h.timer_names().is_empty(),
        "timer stop_confirm harus dibatalkan setelah Accepted"
    );
    assert!(!h.is_flat(), "posisi harus tetap terbuka dan terlindungi");
    assert_eq!(
        h.orders(),
        vec![
            (OrderSide::Buy, OrderType::Market, OrderStatus::Filled),
            (
                OrderSide::Sell,
                OrderType::StopMarket,
                OrderStatus::Accepted
            ),
        ],
        "tanpa order flatten palsu"
    );
    h.engine.dispose();
}

/// Stop aktif dibatalkan dari luar saat posisi masih terbuka: strategi harus segera flatten
/// dan mencatat error.
#[test]
fn external_stop_cancel_while_in_position_flattens_and_reports_error() {
    let tmp = TempStateDir::new("ext-cancel");
    let closes = cross_up_then(&[42_000.0; 5]);
    // Bar ke-11 (indeks 10) adalah bar cross bullish yang mengisi beli + stop Accepted.
    let after_entry = UnixNanos::from(T0 + 12 * data::HOUR_NS);
    let mut h = Harness::new(&tmp.state_file(), &closes, None, false);

    // Jalankan streaming sampai tepat sesudah entry dan stop diterima bursa.
    h.engine
        .run(None, Some(after_entry), None, true)
        .expect("fase awal streaming harus selesai");
    assert!(!h.is_flat(), "posisi harus terbuka sebelum cancel luar");
    assert_eq!(h.errors(), 0);

    // Kirim pembatalan stop dari luar strategi saat posisi masih terbuka.
    let cancel_cmd = {
        let cache = h.engine.kernel_mut().cache();
        let cache = cache.borrow();
        let stop = cache
            .orders(None, Some(&h.instrument_id), None, None, None)
            .into_iter()
            .find(|o| o.order_type() == OrderType::StopMarket)
            .expect("stop order harus ada");
        assert_eq!(stop.status(), OrderStatus::Accepted);
        CancelOrder::new(
            stop.trader_id(),
            None,
            stop.strategy_id(),
            stop.instrument_id(),
            stop.client_order_id(),
            stop.venue_order_id(),
            UUID4::new(),
            after_entry,
            None,
            None,
        )
    };
    msgbus::send_trading_command(
        MessagingSwitchboard::exec_engine_execute(),
        TradingCommand::CancelOrder(cancel_cmd),
    );

    // Lanjutkan sisa bar: pembatalan luar memicu `on_order_canceled` -> `flatten()` + error.
    h.engine
        .run(None, None, None, false)
        .expect("fase lanjutan harus selesai");

    assert!(
        h.errors() >= 1,
        "pembatalan stop di luar rencana harus dicatat sebagai error"
    );
    assert!(
        h.is_flat(),
        "posisi harus segera ditutup setelah stop dibatalkan dari luar"
    );
    assert!(h.timer_names().is_empty());
    let orders = h.orders();
    let flatten_sells = orders
        .iter()
        .filter(|(s, t, st)| {
            *s == OrderSide::Sell && *t == OrderType::Market && *st == OrderStatus::Filled
        })
        .count();
    assert_eq!(
        flatten_sells, 1,
        "harus ada tepat satu order flatten terisi: {orders:?}"
    );
    h.engine.dispose();
}
