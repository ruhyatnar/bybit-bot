//! Tes integrasi penolakan order (`OrderRejected` / `OrderDenied`) lewat `BacktestEngine` nyata.
//!
//! Tidak ada handler strategi yang dipanggil langsung: semua penolakan berasal dari
//! `OrderMatchingEngine` atau `RiskEngine` NautilusTrader 0.71.0 melalui `BacktestEngine::run`.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use bot_core::config::{RiskConfig, StrategyConfig};
use bot_engine::{
    data,
    strategy::{EmaRiskStrategy, Journal},
};
use nautilus_backtest::{
    config::{BacktestEngineConfig, SimulatedVenueConfig},
    engine::BacktestEngine,
};
use nautilus_core::{DurationNanos, UnixNanos};
use nautilus_execution::models::{
    fee::{FeeModelAny, MakerTakerFeeModel},
    latency::{LatencyModelHandle, StaticLatencyModel},
};
use nautilus_model::{
    accounts::Account,
    data::{Bar, Data},
    enums::{AccountType, BookType, OmsType, OrderSide, OrderStatus, OrderType, TradingState},
    events::OrderEventAny,
    instruments::{Instrument, InstrumentAny},
    orders::Order,
    types::{Currency, Money, Price, Quantity},
};
use rust_decimal::Decimal;

const T0: u64 = 1_704_067_200_000_000_000; // 2024-01-01 UTC
const START_BALANCE: f64 = 10_000.0;

struct TempStateDir(PathBuf);

impl TempStateDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "bot-engine-rejection-{name}-{}",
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

/// Deret harga yang memicu cross bullish di bar ke-10 (close 42.000 -> stop 41.160),
/// lalu menetap di 41.000 (di bawah stop, tapi tetap di atas EMA lambat sehingga `Exit` tidak
/// pernah terpicu).
fn bullish_cross_then_below_stop() -> Vec<f64> {
    let mut closes: Vec<f64> = (0..10).map(|i| 40_000.0 - i as f64 * 10.0).collect();
    closes.push(42_000.0);
    closes.extend([41_000.0; 6]);
    closes
}

/// Dua siklus turun -> naik -> turun untuk memastikan strategi pulih bersih setelah buy ditolak.
fn two_bullish_cycles() -> Vec<f64> {
    let mut closes = Vec::new();
    for k in 0..2 {
        let base = 40_000.0 + k as f64 * 100.0;
        closes.extend((0..15).map(|i| base - i as f64 * 20.0));
        closes.extend((0..15).map(|i| base - 280.0 + i as f64 * 120.0));
        closes.extend((0..15).map(|i| base + 1400.0 - i as f64 * 60.0));
    }
    closes
}

struct Harness {
    engine: BacktestEngine,
    instrument_id: nautilus_model::identifiers::InstrumentId,
    base: Currency,
    quote: Currency,
    journal: Rc<RefCell<Journal>>,
}

struct VenueOptions {
    reject_stop_orders: bool,
    use_reduce_only: bool,
    latency_model: Option<LatencyModelHandle>,
}

fn build_harness(venue_opts: VenueOptions, state_file: &Path, bars: Vec<Bar>) -> Harness {
    let pair = data::spot_instrument("BTCUSDT").expect("instrumen BTCUSDT valid");
    let (base, quote) = (pair.base_currency, pair.quote_currency);
    let instrument = InstrumentAny::CurrencyPair(pair);
    let instrument_id = instrument.id();
    let bar_type = data::bar_type(instrument_id);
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
                .reject_stop_orders(venue_opts.reject_stop_orders)
                .use_reduce_only(venue_opts.use_reduce_only)
                .maybe_latency_model(venue_opts.latency_model)
                .build()
                .expect("konfigurasi venue valid"),
        )
        .expect("gagal mendaftarkan venue");
    engine
        .add_instrument(&instrument)
        .expect("gagal mendaftarkan instrumen");

    let journal = Rc::new(RefCell::new(Journal::default()));
    let strategy = EmaRiskStrategy::new(
        instrument_id,
        bar_type,
        base,
        quote,
        risk_cfg(),
        strategy_cfg(),
        journal.clone(),
    )
    .with_state_file(state_file);
    engine
        .add_strategy(strategy)
        .expect("gagal mendaftarkan strategi");
    engine
        .add_data(bars.into_iter().map(Data::Bar).collect(), None, true, true)
        .expect("gagal menambahkan bar");

    Harness {
        engine,
        instrument_id,
        base,
        quote,
        journal,
    }
}

/// Skenario 1: buy terisi, lalu `StopMarket` sell ditolak bursa (`OrderRejected`) karena harga
/// pasar sudah turun di bawah harga trigger saat order tiba (`reject_stop_orders = true` + latensi
/// kirim 10 ms). Strategi harus segera menutup posisi (`flatten`), tanpa posisi terbuka maupun
/// stop tersisa.
#[test]
fn stop_order_rejected_flattens_open_position() {
    let tmp = TempStateDir::new("stop-rejected");
    let state_file = tmp.state_file();
    let latency = LatencyModelHandle::new(StaticLatencyModel::new(
        DurationNanos::ZERO,
        DurationNanos::from_millis(10),
        DurationNanos::ZERO,
        DurationNanos::ZERO,
    ));
    let mut h = build_harness(
        VenueOptions {
            reject_stop_orders: true,
            use_reduce_only: true,
            latency_model: Some(latency),
        },
        &state_file,
        synth_bars(&bullish_cross_then_below_stop()),
    );

    h.engine
        .run(None, None, None, false)
        .expect("backtest harus selesai tanpa error");

    {
        let cache = h.engine.kernel_mut().cache();
        let cache = cache.borrow();
        let orders = cache.orders(None, Some(&h.instrument_id), None, None, None);

        assert_eq!(
            orders.len(),
            3,
            "harus ada tepat 3 order: buy entry, stop ditolak, dan sell flatten"
        );

        let buys: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Buy)
            .collect();
        let stops: Vec<_> = orders
            .iter()
            .filter(|o| o.order_type() == OrderType::StopMarket)
            .collect();
        let flatten_sells: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Sell && o.order_type() == OrderType::Market)
            .collect();

        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].status(), OrderStatus::Filled);

        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].order_side(), OrderSide::Sell);
        assert!(stops[0].is_reduce_only());
        assert_eq!(stops[0].status(), OrderStatus::Rejected);
        let rejected = stops[0].events().into_iter().find_map(|ev| match ev {
            OrderEventAny::Rejected(r) => Some((r.ts_event, r.reason.as_str().to_owned())),
            _ => None,
        });
        let (rejected_ts, rejected_reason) =
            rejected.expect("event OrderRejected dari matching engine harus ada");
        assert!(
            rejected_reason.contains("in the market"),
            "alasan OrderRejected tidak sesuai: {rejected_reason}"
        );

        assert_eq!(flatten_sells.len(), 1);
        assert!(flatten_sells[0].is_reduce_only());
        assert_eq!(flatten_sells[0].status(), OrderStatus::Filled);
        assert_eq!(
            flatten_sells[0].ts_init(),
            rejected_ts,
            "order flatten harus dikirim langsung sebagai respons atas OrderRejected"
        );

        assert!(
            cache
                .positions_open(None, Some(&h.instrument_id), None, None, None)
                .is_empty(),
            "posisi harus sudah tertutup setelah stop ditolak"
        );
        assert_eq!(
            cache
                .positions_closed(None, Some(&h.instrument_id), None, None, None)
                .len(),
            1
        );
        assert!(
            cache
                .orders_open(None, Some(&h.instrument_id), None, None, None)
                .is_empty(),
            "tidak boleh ada order terbuka/stop tersisa"
        );
        assert!(
            cache
                .orders_inflight(None, Some(&h.instrument_id), None, None, None)
                .is_empty(),
            "tidak boleh ada order inflight tersisa"
        );

        let account = cache
            .account_for_venue(&h.instrument_id.venue)
            .expect("akun venue harus ada");
        let base_balance = account
            .balances_total()
            .get(&h.base)
            .map_or(0.0, Money::as_f64);
        assert!(
            base_balance.abs() < 1e-9,
            "saldo BTC harus nol setelah flatten, dapat {base_balance}"
        );
    }

    assert!(
        h.engine
            .kernel_mut()
            .portfolio()
            .is_net_flat(&h.instrument_id),
        "portfolio harus flat"
    );
    let j = h.journal.borrow();
    assert!(!j.killed, "penutupan bukan karena kill switch");
    assert!(j.rejections.is_empty());
    assert_eq!(j.stop_fills, 0, "penutupan lewat flatten, bukan stop fill");
    assert_eq!(j.trade_pnls.len(), 1);
    assert!(state_file.exists(), "file state risk harus tersimpan");
    drop(j);
    h.engine.dispose();
}

/// Skenario 2: `Market` buy ditolak `RiskEngine` (`OrderDenied`) karena melebihi batas
/// `max_notional_per_order`. Strategi harus membuang `pending_stop`, tidak membuka posisi,
/// tidak mengirim stop order, dan tidak macet pada state pending saat sinyal berikutnya datang.
#[test]
fn buy_order_denied_leaves_flat_without_stop() {
    let tmp = TempStateDir::new("buy-denied");
    let state_file = tmp.state_file();
    let mut h = build_harness(
        VenueOptions {
            reject_stop_orders: true,
            use_reduce_only: true,
            latency_model: None,
        },
        &state_file,
        synth_bars(&two_bullish_cycles()),
    );

    // Notional entry ~2.500 USDT >> batas 100 USDT -> RiskEngine mengirim OrderDenied.
    h.engine
        .kernel_mut()
        .risk_engine
        .borrow_mut()
        .set_max_notional_per_order(h.instrument_id, Decimal::from(100));

    h.engine
        .run(None, None, None, false)
        .expect("backtest harus selesai tanpa error");

    {
        let cache = h.engine.kernel_mut().cache();
        let cache = cache.borrow();
        let orders = cache.orders(None, Some(&h.instrument_id), None, None, None);

        assert!(
            orders.len() >= 2,
            "strategi harus mencoba entry lagi pada siklus berikutnya (tidak macet di pending buy), dapat {}",
            orders.len()
        );
        for order in &orders {
            assert_eq!(order.order_side(), OrderSide::Buy);
            assert_eq!(order.order_type(), OrderType::Market);
            assert_eq!(order.status(), OrderStatus::Denied);
            let denied_reason = order.events().into_iter().find_map(|ev| match ev {
                OrderEventAny::Denied(d) => Some(d.reason.as_str().to_owned()),
                _ => None,
            });
            assert!(
                denied_reason
                    .as_deref()
                    .is_some_and(|r| r.contains("NOTIONAL_EXCEEDS_MAX_PER_ORDER")),
                "event OrderDenied (max notional) dari RiskEngine tidak ditemukan: {denied_reason:?}"
            );
        }

        assert!(
            cache
                .orders(
                    None,
                    Some(&h.instrument_id),
                    None,
                    None,
                    Some(OrderSide::Sell)
                )
                .is_empty(),
            "tidak boleh ada order jual atau stop setelah buy ditolak"
        );
        assert!(
            cache
                .positions(None, Some(&h.instrument_id), None, None, None)
                .is_empty(),
            "tidak boleh ada posisi terbuka maupun tertutup"
        );
        assert!(
            cache
                .orders_open(None, Some(&h.instrument_id), None, None, None)
                .is_empty()
        );
        assert!(
            cache
                .orders_inflight(None, Some(&h.instrument_id), None, None, None)
                .is_empty()
        );

        let account = cache
            .account_for_venue(&h.instrument_id.venue)
            .expect("akun venue harus ada");
        let totals = account.balances_total();
        let quote_balance = totals.get(&h.quote).map_or(0.0, Money::as_f64);
        let base_balance = totals.get(&h.base).map_or(0.0, Money::as_f64);
        assert!((quote_balance - START_BALANCE).abs() < 1e-6);
        assert!(base_balance.abs() < 1e-9);
    }

    assert!(
        h.engine
            .kernel_mut()
            .portfolio()
            .is_net_flat(&h.instrument_id)
    );
    let j = h.journal.borrow();
    assert!(!j.killed);
    assert!(j.rejections.is_empty());
    assert!(j.trade_pnls.is_empty());
    assert_eq!(j.stop_fills, 0);
    assert_eq!(j.notional, 0.0);
    assert_eq!(j.fees, 0.0);
    assert!(state_file.exists());
    drop(j);
    h.engine.dispose();
}

/// Skenario 3: venue menolak semua order `reduce_only` (`use_reduce_only = false`), sehingga baik
/// `StopMarket` maupun order tutup `flatten()` ditolak (`OrderRejected`). Strategi harus berhenti
/// setelah `MAX_CLOSE_RETRIES` (3) percobaan pada bar tersebut tanpa loop tak berhingga atau panic.
#[test]
fn repeated_sell_rejections_hit_retry_cap_without_panic() {
    let tmp = TempStateDir::new("sell-retry-cap");
    let state_file = tmp.state_file();
    let mut h = build_harness(
        VenueOptions {
            reject_stop_orders: true,
            use_reduce_only: false,
            latency_model: None,
        },
        &state_file,
        synth_bars(&bullish_cross_then_below_stop()),
    );

    h.engine
        .run(None, None, None, false)
        .expect("backtest harus selesai tanpa panic meski semua reduce_only ditolak");

    {
        let cache = h.engine.kernel_mut().cache();
        let cache = cache.borrow();
        let orders = cache.orders(None, Some(&h.instrument_id), None, None, None);

        let buys: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Buy)
            .collect();
        let stops: Vec<_> = orders
            .iter()
            .filter(|o| o.order_type() == OrderType::StopMarket)
            .collect();
        let close_attempts: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Sell && o.order_type() == OrderType::Market)
            .collect();

        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].status(), OrderStatus::Filled);

        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].status(), OrderStatus::Rejected);
        let (stop_rejected_ts, stop_reason) = stops[0]
            .events()
            .into_iter()
            .find_map(|ev| match ev {
                OrderEventAny::Rejected(r) => Some((r.ts_event, r.reason.as_str().to_owned())),
                _ => None,
            })
            .expect("stop harus memiliki event OrderRejected");
        assert!(
            stop_reason.contains("Reduce-only"),
            "alasan penolakan stop tidak sesuai: {stop_reason}"
        );

        // 1 stop ditolak -> flatten #1 ditolak -> flatten #2 ditolak -> flatten #3 ditolak -> GiveUp.
        assert_eq!(
            close_attempts.len(),
            3,
            "harus berhenti tepat di batas MAX_CLOSE_RETRIES = 3"
        );
        for sell in &close_attempts {
            assert_eq!(sell.status(), OrderStatus::Rejected);
            assert_eq!(
                sell.ts_init(),
                stop_rejected_ts,
                "semua retry flatten harus terjadi pada bar penolakan yang sama"
            );
            assert!(sell.events().into_iter().any(|ev| {
                matches!(
                    ev,
                    OrderEventAny::Rejected(r) if r.reason.as_str().contains("Reduce-only")
                )
            }));
        }

        assert!(
            cache
                .orders_open(None, Some(&h.instrument_id), None, None, None)
                .is_empty(),
            "tidak boleh ada stop tersisa"
        );
    }

    let j = h.journal.borrow();
    assert!(!j.killed);
    assert_eq!(j.stop_fills, 0);
    assert!(state_file.exists());
    drop(j);
    h.engine.dispose();
}

/// Skenario 4: setelah posisi terbuka, `RiskEngine` beralih ke `TradingState::Halted` sehingga
/// order jual (`Exit` dan retry `flatten()`) ditolak dengan `OrderDenied`. Strategi harus
/// menangani `on_order_denied` pada sisi jual dan berhenti pada batas `MAX_CLOSE_RETRIES` (3)
/// tanpa loop tak berhingga atau panic.
#[test]
fn sell_order_denied_hits_retry_cap_without_panic() {
    let tmp = TempStateDir::new("sell-denied-retry-cap");
    let state_file = tmp.state_file();
    let mut closes: Vec<f64> = (0..10).map(|i| 40_000.0 - i as f64 * 10.0).collect();
    closes.push(42_000.0); // bar ke-11: cross up, buy fill & pasang StopMarket (41.160)
    // Tahan di 42.000 agar EMA(8) mengejar, lalu turun ke 41.350 (low 41.267 > stop 41.160).
    closes.extend([42_000.0; 10]);
    closes.extend([41_350.0; 4]);
    let after_buy_ts = UnixNanos::from(T0 + 11 * data::HOUR_NS);

    let mut h = build_harness(
        VenueOptions {
            reject_stop_orders: false,
            use_reduce_only: true,
            latency_model: None,
        },
        &state_file,
        synth_bars(&closes),
    );

    h.engine
        .run(None, Some(after_buy_ts), None, true)
        .expect("fase 1 backtest (entry) harus berhasil");
    h.engine
        .kernel_mut()
        .risk_engine
        .borrow_mut()
        .set_trading_state(TradingState::Halted);
    h.engine
        .run(None, None, None, false)
        .expect("fase 2 backtest (sell denied) harus selesai tanpa panic");

    {
        let cache = h.engine.kernel_mut().cache();
        let cache = cache.borrow();
        let orders = cache.orders(None, Some(&h.instrument_id), None, None, None);

        let buys: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Buy)
            .collect();
        let stops: Vec<_> = orders
            .iter()
            .filter(|o| o.order_type() == OrderType::StopMarket)
            .collect();
        let denied_sells: Vec<_> = orders
            .iter()
            .filter(|o| o.order_side() == OrderSide::Sell && o.order_type() == OrderType::Market)
            .collect();

        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].status(), OrderStatus::Filled);
        assert_eq!(stops.len(), 1);

        // 1 Exit ditolak (retries 0->1) + 3 flatten retry ditolak (1->2, 2->3, lalu GiveUp).
        assert_eq!(
            denied_sells.len(),
            4,
            "harus berhenti tepat setelah 1 Exit + 3 retry flatten (MAX_CLOSE_RETRIES = 3)"
        );
        for sell in &denied_sells {
            assert_eq!(sell.status(), OrderStatus::Denied);
            let denied_reason = sell.events().into_iter().find_map(|ev| match ev {
                OrderEventAny::Denied(d) => Some(d.reason.as_str().to_owned()),
                _ => None,
            });
            assert!(
                denied_reason
                    .as_deref()
                    .is_some_and(|r| r.to_ascii_uppercase().contains("HALT")),
                "event OrderDenied (TradingHalted) tidak ditemukan: {denied_reason:?}"
            );
        }
        let exit_ts = denied_sells[0].ts_init();
        assert!(
            denied_sells.iter().all(|o| o.ts_init() == exit_ts),
            "semua retry flatten harus terjadi pada bar OrderDenied yang sama"
        );
    }

    let j = h.journal.borrow();
    assert!(!j.killed);
    assert_eq!(j.stop_fills, 0);
    assert!(state_file.exists());
    drop(j);
    h.engine.dispose();
}
