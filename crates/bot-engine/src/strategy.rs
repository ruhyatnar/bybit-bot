//! Strategi EMA cross long-only pada bar 1 jam. Setiap entry wajib lolos `RiskGuard`.
//!
//! Keputusan ada di [`EmaRiskLogic`] (murni, diuji tanpa engine). [`EmaRiskStrategy`] hanya
//! menerjemahkan keputusan itu menjadi order NautilusTrader.

use std::{cell::RefCell, fmt::Debug, rc::Rc};

use crate::data::SIZE_PRECISION;
use bot_core::{
    config::{RiskConfig, StrategyConfig},
    risk::{Decision, RiskGuard},
};
use nautilus_common::actor::DataActor;
use nautilus_indicators::{
    average::ema::ExponentialMovingAverage,
    indicator::{Indicator, MovingAverage},
};
use nautilus_model::{
    data::{Bar, BarType},
    enums::{OrderSide, OrderType},
    events::{OrderFilled, PositionClosed},
    identifiers::{InstrumentId, StrategyId},
    types::{Currency, Price, Quantity},
};
use nautilus_trading::{
    nautilus_strategy,
    strategy::{Strategy, StrategyConfig as NautilusStrategyConfig, StrategyCore},
};

const NANOS_PER_SEC: u64 = 1_000_000_000;
const SECS_PER_DAY: u64 = 86_400;
const BAR_SECS: u64 = 3_600;
const MIN_QTY: f64 = 0.000_001;

pub fn stop_price(entry: f64, stop_loss_pct: f64) -> f64 {
    entry * (1.0 - stop_loss_pct)
}

pub fn utc_day(ts_ns: u64) -> u64 {
    ts_ns / (SECS_PER_DAY * NANOS_PER_SEC)
}

pub fn data_age_secs(bar_ts_ns: u64, now_ns: u64) -> u64 {
    now_ns.saturating_sub(bar_ts_ns) / NANOS_PER_SEC
}

/// Bulatkan ke bawah ke kelipatan ukuran terkecil; None jika di bawah ukuran minimum.
pub fn round_qty_down(qty: f64, precision: u8, min_qty: f64) -> Option<f64> {
    let scale = 10f64.powi(i32::from(precision));
    let q = (qty * scale).floor() / scale;
    (q.is_finite() && q >= min_qty && q > 0.0).then_some(q)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Hold,
    Enter {
        qty: f64,
        stop: f64,
    },
    Exit,
    /// Kill switch aktif: batalkan order dan tutup posisi.
    Flatten,
    Rejected(&'static str),
}

/// Keputusan strategi per bar tutup. Posisi dibaca dari portfolio tiap bar, bukan ditebak.
#[derive(Debug)]
pub struct EmaRiskLogic {
    risk: RiskConfig,
    cfg: StrategyConfig,
    guard: Option<RiskGuard>,
    manual_kill: bool,
    fast: ExponentialMovingAverage,
    slow: ExponentialMovingAverage,
    prev_fast_above: Option<bool>,
    day: Option<u64>,
}

impl EmaRiskLogic {
    pub fn new(risk: RiskConfig, cfg: StrategyConfig) -> Self {
        Self {
            fast: ExponentialMovingAverage::new(cfg.ema_fast, None),
            slow: ExponentialMovingAverage::new(cfg.ema_slow, None),
            risk,
            cfg,
            guard: None,
            manual_kill: false,
            prev_fast_above: None,
            day: None,
        }
    }

    pub fn kill(&mut self) {
        self.manual_kill = true;
        if let Some(g) = &mut self.guard {
            g.kill();
        }
    }

    pub fn is_killed(&self) -> bool {
        self.manual_kill || self.guard.as_ref().is_some_and(RiskGuard::is_killed)
    }

    /// `equity` dalam USDT termasuk nilai posisi; modal awal RiskGuard = ekuitas pada bar pertama.
    pub fn on_bar(
        &mut self,
        close: f64,
        bar_ts_ns: u64,
        now_ns: u64,
        equity: f64,
        in_position: bool,
    ) -> Action {
        let guard = self.guard.get_or_insert_with(|| {
            let mut g = RiskGuard::new(self.risk, equity);
            if self.manual_kill {
                g.kill();
            }
            g
        });
        guard.set_open_positions(u32::from(in_position));
        let day = utc_day(bar_ts_ns);
        if self.day.is_some_and(|d| d != day) {
            guard.new_day(equity);
        }
        self.day = Some(day);
        guard.update_equity(equity);
        if guard.is_killed() {
            return if in_position {
                Action::Flatten
            } else {
                Action::Hold
            };
        }

        self.fast.update_raw(close);
        self.slow.update_raw(close);
        if !(self.fast.initialized() && self.slow.initialized()) {
            return Action::Hold;
        }
        let above = self.fast.value() > self.slow.value();
        match self.prev_fast_above.replace(above) {
            Some(false) if above && !in_position => {
                let stop = stop_price(close, self.cfg.stop_loss_pct);
                let max_age = self.cfg.max_data_age_intervals * BAR_SECS;
                let age = data_age_secs(bar_ts_ns, now_ns);
                match guard.check_entry(equity, close, stop, age, max_age) {
                    Decision::Allow { qty } => Action::Enter { qty, stop },
                    Decision::Reject(why) => Action::Rejected(why),
                }
            }
            Some(true) if !above && in_position => Action::Exit,
            _ => Action::Hold,
        }
    }
}

/// Catatan run untuk laporan backtest. Dihitung dari fill, karena OMS netting memakai ulang
/// satu ID posisi untuk setiap putaran trade.
#[derive(Debug, Default)]
pub struct Journal {
    pub equity: Vec<(u64, f64)>,
    pub stop_fills: usize,
    pub rejections: Vec<&'static str>,
    pub killed: bool,
    /// PnL bersih (setelah biaya) per posisi yang sudah ditutup.
    pub trade_pnls: Vec<f64>,
    pub fees: f64,
    pub notional: f64,
    open_cash: f64,
}

impl Journal {
    fn record_fill(&mut self, buy: bool, qty: f64, px: f64, fee: f64) {
        let notional = qty * px;
        self.notional += notional;
        self.fees += fee;
        self.open_cash += if buy { -notional } else { notional } - fee;
    }

    fn record_close(&mut self) {
        self.trade_pnls.push(std::mem::take(&mut self.open_cash));
    }
}

pub struct EmaRiskStrategy {
    core: StrategyCore,
    instrument_id: InstrumentId,
    bar_type: BarType,
    base: Currency,
    quote: Currency,
    logic: EmaRiskLogic,
    pending_stop: Option<f64>,
    journal: Rc<RefCell<Journal>>,
}

impl EmaRiskStrategy {
    pub fn new(
        instrument_id: InstrumentId,
        bar_type: BarType,
        base: Currency,
        quote: Currency,
        risk: RiskConfig,
        cfg: StrategyConfig,
        journal: Rc<RefCell<Journal>>,
    ) -> Self {
        let base_cfg = NautilusStrategyConfig {
            strategy_id: Some(StrategyId::from("EMA_RISK-001")),
            order_id_tag: Some("001".to_string()),
            ..Default::default()
        };
        Self {
            core: StrategyCore::new(base_cfg),
            instrument_id,
            bar_type,
            base,
            quote,
            logic: EmaRiskLogic::new(risk, cfg),
            pending_stop: None,
            journal,
        }
    }

    /// Ekuitas USDT: saldo quote + saldo base x harga terakhir. None bila akun belum ada.
    fn equity(&self, close: f64) -> Option<f64> {
        let map = self.portfolio().equity(&self.instrument_id.venue, None);
        if map.is_empty() {
            return None;
        }
        Some(
            map.iter()
                .map(|(c, m)| {
                    if *c == self.quote {
                        m.as_f64()
                    } else if *c == self.base {
                        m.as_f64() * close
                    } else {
                        0.0
                    }
                })
                .sum(),
        )
    }

    fn flatten(&mut self) -> anyhow::Result<()> {
        self.pending_stop = None;
        self.cancel_all_orders(self.instrument_id, None, None, true, None)?;
        self.close_all_positions(self.instrument_id, None, None, None, None, None, None, None)
    }
}

nautilus_strategy!(EmaRiskStrategy, {
    fn on_order_filled(&mut self, event: &OrderFilled) {
        let (qty, px) = (event.last_qty.as_f64(), event.last_px.as_f64());
        let fee = event.commission.map_or(0.0, |m| {
            if m.currency == self.base {
                m.as_f64() * px
            } else {
                m.as_f64()
            }
        });
        self.journal
            .borrow_mut()
            .record_fill(event.order_side == OrderSide::Buy, qty, px, fee);
        if event.order_type == OrderType::StopMarket {
            self.journal.borrow_mut().stop_fills += 1;
            return;
        }
        if event.order_side != OrderSide::Buy {
            return;
        }
        let Some(stop) = self.pending_stop else {
            return;
        };
        let order = self.order().stop_market(
            self.instrument_id,
            OrderSide::Sell,
            event.last_qty,
            Price::new(stop, event.last_px.precision),
            None,
            None,
            None,
            Some(true),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        if let Err(e) = self.submit_order(order, None, None, None) {
            // Posisi tanpa stop tidak boleh dibiarkan: tutup segera.
            log::error!("gagal memasang stop-loss: {e}; posisi ditutup");
            if let Err(e) = self.flatten() {
                log::error!("gagal menutup posisi: {e}");
            }
        }
    }

    fn on_position_closed(&mut self, _event: PositionClosed) {
        self.journal.borrow_mut().record_close();
    }
});

impl Debug for EmaRiskStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmaRiskStrategy")
            .field("instrument_id", &self.instrument_id)
            .field("bar_type", &self.bar_type)
            .finish()
    }
}

impl DataActor for EmaRiskStrategy {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_stop(&mut self) -> anyhow::Result<()> {
        self.unsubscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let close = bar.close.as_f64();
        let Some(equity) = self.equity(close) else {
            log::warn!("akun belum tersedia; bar dilewati");
            return Ok(());
        };
        let now = self.clock().timestamp_ns().as_u64();
        let in_position = !self.portfolio().is_net_flat(&self.instrument_id);
        let action = self
            .logic
            .on_bar(close, bar.ts_init.as_u64(), now, equity, in_position);
        {
            let mut j = self.journal.borrow_mut();
            j.equity.push((bar.ts_init.as_u64(), equity));
            j.killed = self.logic.is_killed();
        }
        match action {
            Action::Hold => Ok(()),
            Action::Rejected(why) => {
                log::info!("entry ditolak RiskGuard: {why}");
                self.journal.borrow_mut().rejections.push(why);
                Ok(())
            }
            Action::Enter { qty, stop } => {
                let Some(q) = round_qty_down(qty, SIZE_PRECISION, MIN_QTY) else {
                    log::info!("ukuran {qty} di bawah minimum; tanpa order");
                    return Ok(());
                };
                self.pending_stop = Some(stop);
                let order = self.order().market(
                    self.instrument_id,
                    OrderSide::Buy,
                    Quantity::new(q, SIZE_PRECISION),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
                self.submit_order(order, None, None, None)
            }
            Action::Exit | Action::Flatten => self.flatten(),
        }
    }

    fn on_reset(&mut self) -> anyhow::Result<()> {
        self.logic = EmaRiskLogic::new(self.logic.risk, self.logic.cfg.clone());
        self.pending_stop = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: u64 = 3_600 * NANOS_PER_SEC;
    const T0: u64 = 1_700_000_000 * NANOS_PER_SEC;

    fn risk() -> RiskConfig {
        RiskConfig {
            risk_per_trade: 0.005,
            max_daily_loss: 0.02,
            max_total_drawdown: 0.10,
            max_open_positions: 1,
            fee_rate: 0.001,
        }
    }

    fn cfg() -> StrategyConfig {
        StrategyConfig {
            ema_fast: 2,
            ema_slow: 4,
            ..StrategyConfig::default()
        }
    }

    /// Jalankan harga satu per satu (posisi tetap) dan kembalikan aksi terakhir.
    fn feed(l: &mut EmaRiskLogic, prices: &[f64], equity: f64, in_pos: bool) -> Vec<Action> {
        prices
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let ts = T0 + i as u64 * H;
                l.on_bar(*p, ts, ts, equity, in_pos)
            })
            .collect()
    }

    const DOWN_THEN_UP: [f64; 8] = [100.0, 99.0, 98.0, 97.0, 96.0, 95.0, 110.0, 120.0];

    #[test]
    fn stop_price_is_below_entry_by_pct() {
        assert!((stop_price(100.0, 0.02) - 98.0).abs() < 1e-12);
    }

    #[test]
    fn no_signal_during_warmup() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        let acts = feed(&mut l, &[100.0, 90.0, 120.0], 1000.0, false);
        assert!(acts.iter().all(|a| *a == Action::Hold));
    }

    #[test]
    fn cross_up_opens_cross_down_closes() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, false);
        assert!(matches!(acts[6], Action::Enter { .. }), "{acts:?}");
        let acts = feed(&mut l, &[100.0, 80.0], 1000.0, true);
        assert!(acts.contains(&Action::Exit), "{acts:?}");
    }

    #[test]
    fn entry_uses_riskguard_qty() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, false);
        let Action::Enter { qty, stop } = acts[6] else {
            panic!("{acts:?}")
        };
        let expected = RiskGuard::new(risk(), 1000.0).position_size(1000.0, 110.0, stop);
        assert!((stop - 107.8).abs() < 1e-9);
        assert!((qty - expected).abs() < 1e-12);
    }

    #[test]
    fn rejected_entry_submits_no_order() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        // rugi harian 3% (> 2%) tapi total < 10%: entry ditolak, bukan kill.
        let mut acts = feed(&mut l, &DOWN_THEN_UP[..6], 1000.0, false);
        let ts = T0 + 6 * H;
        acts.push(l.on_bar(110.0, ts, ts, 970.0, false));
        assert_eq!(acts[6], Action::Rejected("batas rugi harian tercapai"));
        assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
    }

    #[test]
    fn no_entry_while_position_open() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, true);
        assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
    }

    #[test]
    fn stale_bar_blocks_entry() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        feed(&mut l, &DOWN_THEN_UP[..6], 1000.0, false);
        let ts = T0 + 6 * H;
        let late = ts + 2 * H + NANOS_PER_SEC;
        assert_eq!(
            l.on_bar(110.0, ts, late, 1000.0, false),
            Action::Rejected("data basi")
        );
    }

    #[test]
    fn new_utc_day_resets_daily_baseline() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        let day = SECS_PER_DAY * NANOS_PER_SEC;
        let start = (T0 / day) * day; // tengah malam UTC
        let prices = DOWN_THEN_UP[..6].to_vec();
        for (i, p) in prices.iter().enumerate() {
            let ts = start + i as u64 * H;
            l.on_bar(*p, ts, ts, 1000.0, false);
        }
        // ekuitas turun 3% di hari yang sama, lalu hari berganti dengan ekuitas itu
        let ts = start + 6 * H;
        l.on_bar(95.0, ts, ts, 970.0, false);
        let next = start + day;
        assert!(matches!(
            l.on_bar(110.0, next, next, 970.0, false),
            Action::Enter { .. }
        ));
    }

    #[test]
    fn kill_switch_flattens_and_blocks() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        feed(&mut l, &DOWN_THEN_UP[..6], 1000.0, false);
        let ts = T0 + 6 * H;
        assert_eq!(l.on_bar(110.0, ts, ts, 890.0, true), Action::Flatten);
        assert!(l.is_killed());
        // ekuitas pulih pun tetap tidak entry
        let acts = feed(&mut l, &DOWN_THEN_UP, 2000.0, false);
        assert!(acts.iter().all(|a| *a == Action::Hold));
    }

    #[test]
    fn manual_kill_before_first_bar_is_kept() {
        let mut l = EmaRiskLogic::new(risk(), cfg());
        l.kill();
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, false);
        assert!(acts.iter().all(|a| *a == Action::Hold));
        assert!(l.is_killed());
    }

    #[test]
    fn qty_rounded_down_to_increment_and_min_size() {
        assert_eq!(round_qty_down(0.123_456_9, 6, 0.000_001), Some(0.123_456));
        assert_eq!(round_qty_down(0.000_000_9, 6, 0.000_001), None);
        assert_eq!(round_qty_down(f64::NAN, 6, 0.000_001), None);
    }

    #[test]
    fn utc_day_and_age() {
        let day = SECS_PER_DAY * NANOS_PER_SEC;
        assert_eq!(utc_day(day - 1), 0);
        assert_eq!(utc_day(day), 1);
        assert_eq!(data_age_secs(10 * NANOS_PER_SEC, 15 * NANOS_PER_SEC), 5);
        assert_eq!(data_age_secs(15 * NANOS_PER_SEC, 10 * NANOS_PER_SEC), 0);
    }
}
