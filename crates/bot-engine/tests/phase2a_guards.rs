//! Tes integrasi pengaman Fase 2A (2A.2, 2A.5, 2A.6, 2A.7) di atas `BacktestEngine` nyata.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use bot_core::{
    brake::{self, EntryBrakeConfig, EntryBrakeState},
    config::{RiskConfig, StrategyConfig},
    position_state::{self, OpenPositionState},
    risk::RiskState,
};
use bot_engine::{
    StartupPosition, data,
    metrics::Metrics,
    strategy::{EmaRiskStrategy, Journal},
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
    enums::{AccountType, BookType, OmsType, OrderSide},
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
        let dir =
            std::env::temp_dir().join(format!("bot-engine-p2a-{name}-{}", std::process::id()));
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

fn synth_bars(start_ns: u64, closes: &[f64]) -> Vec<Bar> {
    let bt = data::bar_type(data::instrument_id("BTCUSDT"));
    let mut prev = closes[0];
    closes
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let ts = UnixNanos::from(start_ns + (i as u64 + 1) * data::HOUR_NS);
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

fn cross_up_bars() -> Vec<f64> {
    let mut v: Vec<f64> = (0..10).map(|i| 40_000.0 - i as f64 * 10.0).collect();
    v.push(42_000.0);
    v.extend((0..3).map(|_| 42_000.0));
    v
}

fn cross_up_then_down() -> Vec<f64> {
    let mut v = cross_up_bars();
    v.extend((0..12).map(|i| 41_800.0 - i as f64 * 250.0));
    v
}

fn run_harness(
    state_file: &Path,
    risk: RiskConfig,
    cfg: StrategyConfig,
    startup: StartupPosition,
    start_ns: u64,
    closes: &[f64],
    extra_base: f64,
) -> (
    BacktestEngine,
    InstrumentId,
    Rc<RefCell<Journal>>,
    Arc<Metrics>,
) {
    let pair = data::spot_instrument("BTCUSDT").expect("instrumen valid");
    let (base, quote) = (pair.base_currency, pair.quote_currency);
    let instrument = InstrumentAny::CurrencyPair(pair);
    let instrument_id = instrument.id();
    let fee = Decimal::try_from(risk.fee_rate).expect("fee desimal valid");

    let mut balances = vec![Money::new(START_BALANCE, quote)];
    if extra_base > 0.0 {
        balances.push(Money::new(extra_base, base));
    }

    let engine_cfg = BacktestEngineConfig::builder().bypass_logging(true).build();
    let mut engine = BacktestEngine::new(engine_cfg).expect("gagal membuat BacktestEngine");
    engine
        .add_venue(
            SimulatedVenueConfig::builder()
                .venue(instrument_id.venue)
                .oms_type(OmsType::Netting)
                .account_type(AccountType::Cash)
                .book_type(BookType::L1_MBP)
                .starting_balances(balances)
                .fee_model(FeeModelAny::MakerTaker(MakerTakerFeeModel::new(fee, fee)).into())
                .bar_adaptive_high_low_ordering(true)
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
        risk,
        cfg,
        journal.clone(),
    )
    .with_state_file(state_file)
    .with_startup_position(startup)
    .with_observability(metrics.clone(), Notifier::disabled(), "backtest");
    engine
        .add_strategy(strategy)
        .expect("gagal mendaftarkan strategi");
    engine
        .add_data(
            synth_bars(start_ns, closes)
                .into_iter()
                .map(Data::Bar)
                .collect(),
            None,
            true,
            true,
        )
        .expect("gagal menambahkan bar");
    engine.run(None, None, None, false).expect("backtest gagal");
    (engine, instrument_id, journal, metrics)
}

fn count_orders(engine: &mut BacktestEngine, side: OrderSide) -> usize {
    engine
        .kernel_mut()
        .cache()
        .borrow()
        .orders(None, None, None, None, Some(side))
        .len()
}

#[test]
fn normal_trade_persists_position_updates_venue_stop_id_and_clears_on_close() {
    let dir = TempStateDir::new("pos-lifecycle");
    let state_file = dir.state_file();
    let pos_path = position_state::companion_path(&state_file);

    // Masuk lalu tahan posisi: position_state.toml harus ada dengan venue order id stop.
    let (mut engine, _, _, _) = run_harness(
        &state_file,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Flat,
        T0,
        &cross_up_bars(),
        0.0,
    );
    let stop_venue_id = {
        let cache = engine.kernel_mut().cache();
        let cache = cache.borrow();
        cache
            .orders(None, None, None, None, Some(OrderSide::Sell))
            .into_iter()
            .find_map(|o| o.venue_order_id().map(|id| id.to_string()))
            .expect("stop sell harus memiliki venue_order_id")
    };
    let saved = OpenPositionState::load(&pos_path)
        .unwrap()
        .expect("position_state.toml harus tersimpan saat posisi terbuka");
    assert_eq!(saved.stop_order_id.as_deref(), Some(stop_venue_id.as_str()));
    assert!(saved.qty > 0.0 && saved.entry_price > 0.0 && saved.stop_price < saved.entry_price);

    // Masuk lalu keluar: position_state.toml harus terhapus.
    let (_, _, j, _) = run_harness(
        &state_file,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Flat,
        T0,
        &cross_up_then_down(),
        0.0,
    );
    assert_eq!(j.borrow().trade_pnls.len(), 1);
    assert_eq!(OpenPositionState::load(&pos_path).unwrap(), None);
}

#[test]
fn recovered_position_blocks_second_buy_and_exits_on_signal() {
    let dir = TempStateDir::new("recovered-exit");
    let state_file = dir.state_file();
    let pos_path = position_state::companion_path(&state_file);
    let recovered = OpenPositionState {
        qty: 0.01,
        entry_price: 40_000.0,
        stop_price: 39_200.0,
        stop_order_id: Some("BYBIT-STOP-1".into()),
    };
    recovered.save(&pos_path).unwrap();

    // Meski portfolio Nautilus flat, Recovered harus memblokir buy ke-2 dan menjual saat cross down.
    let (mut engine, _, j, _) = run_harness(
        &state_file,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Recovered(recovered),
        T0,
        &cross_up_then_down(),
        0.01,
    );
    assert_eq!(
        count_orders(&mut engine, OrderSide::Buy),
        0,
        "posisi pulihan tidak boleh memicu buy ke-2"
    );
    assert_eq!(
        count_orders(&mut engine, OrderSide::Sell),
        1,
        "sinyal exit harus menjual posisi pulihan"
    );
    assert_eq!(OpenPositionState::load(&pos_path).unwrap(), None, "{j:?}");
}

#[test]
fn recovered_position_closes_on_kill_switch_and_clears_file() {
    let dir = TempStateDir::new("recovered-kill");
    let state_file = dir.state_file();
    let pos_path = position_state::companion_path(&state_file);
    let recovered = OpenPositionState {
        qty: 0.01,
        entry_price: 40_000.0,
        stop_price: 39_200.0,
        stop_order_id: Some("BYBIT-STOP-2".into()),
    };
    recovered.save(&pos_path).unwrap();
    RiskState {
        start_equity: START_BALANCE,
        killed: true,
        account_baseline: None,
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(&state_file)
    .unwrap();

    let (mut engine, _, j, _) = run_harness(
        &state_file,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Recovered(recovered),
        T0,
        &cross_up_bars(),
        0.01,
    );
    assert!(j.borrow().killed);
    assert_eq!(count_orders(&mut engine, OrderSide::Buy), 0);
    assert_eq!(
        count_orders(&mut engine, OrderSide::Sell),
        1,
        "kill switch harus menjual posisi pulihan"
    );
    assert_eq!(OpenPositionState::load(&pos_path).unwrap(), None);
}

#[test]
fn startup_blocked_rejects_entries_and_never_sells() {
    let dir = TempStateDir::new("startup-blocked");
    let state_file = dir.state_file();
    let reason = "saldo base tidak tercatat";

    let (mut engine, _, j, metrics) = run_harness(
        &state_file,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Blocked(reason),
        T0,
        &cross_up_then_down(),
        0.05,
    );
    assert_eq!(count_orders(&mut engine, OrderSide::Buy), 0);
    assert_eq!(count_orders(&mut engine, OrderSide::Sell), 0);
    assert!(
        j.borrow().rejections.contains(&reason),
        "{:?}",
        j.borrow().rejections
    );
    assert!(metrics.render().contains("orders_rejected_total 1"));

    // Bahkan saat kill switch aktif, StartupPosition::Blocked tidak boleh menjual saldo asing.
    let kill_state = dir.0.join("kill_risk_state.toml");
    RiskState {
        start_equity: START_BALANCE,
        killed: true,
        account_baseline: None,
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(&kill_state)
    .unwrap();
    let (mut engine_k, _, j_k, _) = run_harness(
        &kill_state,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Blocked(reason),
        T0,
        &cross_up_then_down(),
        0.05,
    );
    assert!(j_k.borrow().killed);
    assert_eq!(count_orders(&mut engine_k, OrderSide::Buy), 0);
    assert_eq!(count_orders(&mut engine_k, OrderSide::Sell), 0);
}

#[test]
fn brake_persists_and_blocks_reentry_while_allowing_exit_and_stop() {
    let dir = TempStateDir::new("brake-e2e");
    let state_file = dir.state_file();
    let brake_path = brake::companion_path(&state_file);

    let mut cfg = strategy_cfg();
    cfg.brake_enabled = true;
    cfg.brake = EntryBrakeConfig {
        cooldown_bars: 1,
        stop_streak_count: 2,
        stop_streak_window: 24,
        stop_streak_lock: 12,
        dd_window_bars: 72,
        dd_min_trades: 3,
        dd_threshold: 0.05,
        dd_lock_bars: 24,
    };

    // Crash memicu stop fill pertama -> brake_state.toml tertulis dengan is_stop = true.
    let mut crash = cross_up_bars();
    crash.push(36_000.0);
    crash.extend((0..3).map(|_| 36_000.0));
    let (_, _, j, _) = run_harness(
        &state_file,
        risk_cfg(),
        cfg.clone(),
        StartupPosition::Flat,
        T0,
        &crash,
        0.0,
    );
    assert_eq!(j.borrow().stop_fills, 1);
    let saved_brake = EntryBrakeState::load(&brake_path)
        .unwrap()
        .expect("brake_state.toml harus ditulis saat posisi tutup");
    assert_eq!(saved_brake.exits.len(), 1);
    assert!(saved_brake.exits[0].is_stop);

    // Tambah satu stop lagi agar terkunci lalu pastikan run berikutnya menolak entry baru.
    let mut lock_state = saved_brake;
    let last_bar = lock_state.last_exit_bar.unwrap();
    lock_state.exits.push(bot_core::brake::ExitRecord {
        bar_index: last_bar + 1,
        is_stop: true,
        return_pct: -0.02,
    });
    lock_state.last_exit_bar = Some(last_bar + 1);
    lock_state.locked_until_bar = Some(last_bar + 20);
    lock_state.lock_reason = Some("stop beruntun, entry dikunci".into());
    lock_state.save(&brake_path).unwrap();

    let (mut engine2, _, j2, _) = run_harness(
        &state_file,
        risk_cfg(),
        cfg,
        StartupPosition::Flat,
        T0 + 2 * data::HOUR_NS,
        &cross_up_bars(),
        0.0,
    );
    assert_eq!(count_orders(&mut engine2, OrderSide::Buy), 0);
    assert!(
        j2.borrow()
            .rejections
            .iter()
            .any(|r| r.contains("entry dikunci") || r.contains("jeda setelah keluar")),
        "{:?}",
        j2.borrow().rejections
    );
}

#[test]
fn recovered_position_then_subsequent_trade_never_buys_back_synthetic_short() {
    let dir = TempStateDir::new("recovered-followup");
    let state_file = dir.state_file();
    let pos_path = position_state::companion_path(&state_file);
    let recovered = OpenPositionState {
        qty: 0.01,
        entry_price: 40_000.0,
        stop_price: 39_200.0,
        stop_order_id: Some("BYBIT-STOP-3".into()),
    };
    recovered.save(&pos_path).unwrap();

    // Siklus 1: cross up (diabaikan karena masih pegang recovered), cross down -> jual recovered.
    // Siklus 2: cross up baru -> beli posisi baru + stop, lalu cross down -> jual posisi baru.
    let mut closes = cross_up_then_down();
    closes.extend((0..4).map(|_| 41_200.0));
    closes.extend((0..12).map(|i| 41_000.0 - i as f64 * 250.0));

    let (mut engine, _, j, _) = run_harness(
        &state_file,
        risk_cfg(),
        strategy_cfg(),
        StartupPosition::Recovered(recovered),
        T0,
        &closes,
        0.01,
    );
    // Harus ada tepat 1 Buy (untuk siklus 2, bukan buyback short sintetis) dan 2 trade tertutup.
    assert_eq!(
        count_orders(&mut engine, OrderSide::Buy),
        1,
        "harus ada tepat satu buy baru setelah posisi pulihan tutup"
    );
    assert_eq!(
        j.borrow().trade_pnls.len(),
        2,
        "posisi pulihan dan trade lanjutan keduanya harus tercatat tutup"
    );
    assert_eq!(OpenPositionState::load(&pos_path).unwrap(), None);
}
