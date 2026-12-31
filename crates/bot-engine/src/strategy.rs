//! Strategi EMA cross long-only pada bar 1 jam. Setiap entry wajib lolos `RiskGuard`.
//!
//! Keputusan ada di [`EmaRiskLogic`] (murni, diuji tanpa engine). [`EmaRiskStrategy`] hanya
//! menerjemahkan keputusan itu menjadi order NautilusTrader.

use std::{cell::RefCell, fmt::Debug, path::PathBuf, rc::Rc, sync::Arc};

use crate::{data::SIZE_PRECISION, metrics::Metrics};
use bot_core::{
    config::{RiskConfig, StrategyConfig},
    risk::{Decision, RiskGuard, RiskState},
};
use bot_notify::{Event, Notifier};
use nautilus_common::{actor::DataActor, timer::TimeEvent};
use nautilus_core::DurationNanos;
use nautilus_indicators::{
    average::ema::ExponentialMovingAverage,
    indicator::{Indicator, MovingAverage},
};
use nautilus_model::{
    accounts::Account,
    data::{Bar, BarType},
    enums::{OrderSide, OrderType},
    events::{
        OrderAccepted, OrderCanceled, OrderDenied, OrderExpired, OrderFilled, OrderRejected,
        OrderSubmitted, PositionClosed,
    },
    identifiers::{ClientOrderId, InstrumentId, StrategyId},
    orders::Order,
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
const STRATEGY_ID: &str = "EMA_RISK-001";
/// Batas percobaan menutup posisi setelah order jual ditolak, per bar.
const MAX_CLOSE_RETRIES: u8 = 3;
/// Stop-loss harus berstatus `Accepted` di bursa sebelum batas ini, kalau tidak posisi ditutup.
pub const STOP_CONFIRM_TIMEOUT_NS: u64 = 10 * NANOS_PER_SEC;
/// Interval pengecekan selama menunggu konfirmasi stop. Menggunakan timer 1 detik (bukan satu
/// alert 10 detik) memastikan backtest berlatensi <10 dtk sempat menyelesaikan antrean venue
/// sebelum batas 10 detik diperiksa, sementara di live langsung dibatalkan saat `Accepted`.
const STOP_CONFIRM_POLL_NS: u64 = NANOS_PER_SEC;
const STOP_CONFIRM_ALERT: &str = "stop_confirm";

/// Siklus hidup stop-loss setelah entry terisi. Keluar yang disengaja (`flatten`, exit, stop
/// terisi, posisi tertutup) selalu kembali ke `None` sebelum bursa membatalkan stop, sehingga
/// pembatalan itu tidak dianggap alarm.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StopState {
    #[default]
    None,
    /// Sudah dikirim, menunggu `OrderAccepted` sebelum `deadline_ns` (timer `stop_confirm` aktif).
    Submitted { id: ClientOrderId, deadline_ns: u64 },
    /// Terkonfirmasi aktif di bursa.
    Active(ClientOrderId),
}

impl StopState {
    /// True bila `id` adalah stop yang ditunggu; status menjadi `Active`.
    pub fn on_accepted(&mut self, id: &ClientOrderId) -> bool {
        if matches!(self, Self::Submitted { id: s, .. } if s == id) {
            *self = Self::Active(*id);
            return true;
        }
        false
    }

    pub fn is_submitted(&self) -> bool {
        matches!(self, Self::Submitted { .. })
    }

    pub fn is_tracking(&self, id: &ClientOrderId) -> bool {
        matches!(self, Self::Submitted { id: s, .. } | Self::Active(s) if s == id)
    }

    /// True bila waktu sudah melewati `deadline_ns`, stop belum terkonfirmasi, dan posisi terbuka.
    pub fn timed_out(&self, now_ns: u64, in_position: bool) -> bool {
        in_position && matches!(self, Self::Submitted { deadline_ns, .. } if now_ns >= *deadline_ns)
    }

    /// True bila stop yang dilacak dibatalkan/kedaluwarsa saat posisi masih terbuka.
    pub fn lost(&self, id: &ClientOrderId, in_position: bool) -> bool {
        in_position && self.is_tracking(id)
    }
}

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

/// Qty yang benar-benar diterima dari fill beli. Bybit spot bisa memotong fee beli dalam base.
pub fn net_fill_qty(last_qty: f64, base_commission: f64, precision: u8) -> Option<f64> {
    round_qty_down(last_qty - base_commission.max(0.0), precision, MIN_QTY)
}

/// Ekuitas USDT dari saldo: quote + base x harga. Sengaja tidak memakai `Portfolio::equity`,
/// karena untuk akun Margin (adapter Bybit) unrealized PnL ikut ditambahkan sehingga posisi
/// terhitung dua kali.
pub fn equity_from_balances(
    balances: impl IntoIterator<Item = (Currency, f64)>,
    base: Currency,
    quote: Currency,
    close: f64,
) -> f64 {
    balances
        .into_iter()
        .map(|(c, v)| {
            if c == quote {
                v
            } else if c == base {
                v * close
            } else {
                0.0
            }
        })
        .sum()
}

/// Ekuitas yang dialokasikan untuk bot saat `bot_capital` disetel di akun bersama.
///
/// PnL bot didekati sebagai perubahan ekuitas akun sejak bar pertama
/// (`account_equity - baseline_account_equity`), lalu dibatasi agar tidak pernah melebihi
/// ekuitas akun aktual dan minimal 0. Mengembalikan `None` (fail-closed) bila ada input
/// tidak berhingga, `bot_capital <= 0`, atau ekuitas awal akun di bawah `bot_capital`.
pub fn bot_equity(
    account_equity: f64,
    baseline_account_equity: f64,
    bot_capital: f64,
) -> Option<f64> {
    if !(account_equity.is_finite()
        && baseline_account_equity.is_finite()
        && bot_capital.is_finite()
        && bot_capital > 0.0
        && baseline_account_equity >= bot_capital)
    {
        return None;
    }
    let pnl = account_equity - baseline_account_equity;
    let scoped = (bot_capital + pnl).min(account_equity).max(0.0);
    scoped.is_finite().then_some(scoped)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailResponse {
    DropPendingStop,
    Flatten,
    GiveUp,
}

/// Respons atas order yang ditolak bursa/adapter. Sisi tak diketahui diperlakukan sebagai jual,
/// karena salah menutup lebih aman daripada posisi tanpa stop.
pub fn failed_order_response(side: Option<OrderSide>, close_retries: u8) -> FailResponse {
    match side {
        Some(OrderSide::Buy) => FailResponse::DropPendingStop,
        _ if close_retries >= MAX_CLOSE_RETRIES => FailResponse::GiveUp,
        _ => FailResponse::Flatten,
    }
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

fn bot_capital_matches(saved: Option<f64>, configured: Option<f64>) -> bool {
    match (saved, configured) {
        (None, None) => true,
        (Some(s), Some(c)) => s.is_finite() && c.is_finite() && s == c,
        // State lama tanpa bot_capital maupun perubahan/penghapusan bot_capital ditolak fail-closed
        // karena account_baseline awal tidak diketahui sehingga drawdown historis bisa ter-reset.
        (None, Some(_)) | (Some(_), None) => false,
    }
}

/// Keputusan strategi per bar tutup. Posisi dibaca dari portfolio tiap bar, bukan ditebak.
#[derive(Debug)]
pub struct EmaRiskLogic {
    risk: RiskConfig,
    cfg: StrategyConfig,
    guard: Option<RiskGuard>,
    manual_kill: bool,
    state_write_blocked: bool,
    state_path: Option<PathBuf>,
    saved: Option<RiskState>,
    bot_capital: Option<f64>,
    baseline_account_equity: Option<f64>,
    capital_error_logged: bool,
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
            state_write_blocked: false,
            state_path: None,
            saved: None,
            bot_capital: None,
            baseline_account_equity: None,
            capital_error_logged: false,
            prev_fast_above: None,
            day: None,
        }
    }

    /// Simpan modal awal dan kill switch di `path` agar bertahan saat restart.
    pub fn with_state_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_path = Some(path.into());
        self
    }

    /// Batasi ekuitas yang dipakai `RiskGuard` ke `bot_capital` + PnL sejak bar pertama.
    /// `None` memakai seluruh ekuitas akun (perilaku bawaan).
    pub fn with_bot_capital(mut self, bot_capital: Option<f64>) -> Self {
        self.bot_capital = bot_capital;
        self
    }

    fn trip_disk_fail_closed(&mut self) {
        self.manual_kill = true;
        self.state_write_blocked = true;
        if let Some(g) = &mut self.guard {
            g.kill();
        }
    }

    /// Muat dan validasi state risiko di disk sekali. `None` berarti file rusak, tak terbaca,
    /// atau `bot_capital` tidak cocok sehingga bot berhenti fail-closed tanpa menimpa disk.
    fn check_saved_state(&mut self) -> Option<Option<RiskState>> {
        let Some(path) = self.state_path.clone() else {
            return Some(None);
        };
        match RiskState::load(&path) {
            Ok(Some(state)) => {
                let valid = state.start_equity.is_finite()
                    && state
                        .account_baseline
                        .is_none_or(|b| b.is_finite() && b > 0.0)
                    && state.bot_capital.is_none_or(|c| c.is_finite() && c > 0.0)
                    && (state.bot_capital.is_some() == state.account_baseline.is_some());
                if !valid {
                    log::error!(
                        "state risiko di {} memuat nilai tidak valid; trading dihentikan",
                        path.display()
                    );
                    self.trip_disk_fail_closed();
                    return None;
                }
                if !bot_capital_matches(state.bot_capital, self.bot_capital) {
                    log::error!(
                        "bot_capital konfigurasi ({:?}) berbeda dengan state tersimpan ({:?}); trading dihentikan",
                        self.bot_capital,
                        state.bot_capital
                    );
                    self.trip_disk_fail_closed();
                    return None;
                }
                if state.killed {
                    self.trip_disk_fail_closed();
                }
                Some(Some(state))
            }
            Ok(None) => Some(None),
            Err(e) => {
                log::error!("{e}; trading dihentikan");
                self.trip_disk_fail_closed();
                None
            }
        }
    }

    fn init_guard(&self, equity: f64, saved_state: Option<RiskState>) -> RiskGuard {
        let mut g = match saved_state {
            Some(s) => RiskGuard::restore(self.risk, s, equity),
            None => RiskGuard::new(self.risk, equity),
        };
        if self.manual_kill {
            g.kill();
        }
        g
    }

    /// Tulis state bila berubah. Cek disk terlebih dahulu agar `killed` selalu monotonik
    /// dan file rusak / mismatch `bot_capital` tidak pernah tertimpa.
    fn persist(&mut self) {
        if self.state_write_blocked || self.state_path.is_none() || self.guard.is_none() {
            return;
        }
        let mut state = self.guard.as_ref().expect("guard sudah dicek").state();
        state.account_baseline = self.bot_capital.and(self.baseline_account_equity);
        state.bot_capital = self.bot_capital;
        if self.saved == Some(state) {
            return;
        }
        let path = self.state_path.clone().expect("state_path sudah dicek");
        if let Some(parent) = path.parent().filter(|d| !d.as_os_str().is_empty())
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            log::error!(
                "gagal membuat direktori {}: {e}; trading dihentikan",
                parent.display()
            );
            if let Some(g) = &mut self.guard {
                g.kill();
            }
            return;
        }
        // Tahan kunci lintas proses selama baca-cek-tulis agar bot-web tidak menyelip di antara
        // load() dan rename().
        let _lock = match bot_core::risk::lock_state_file(&path) {
            Ok(f) => f,
            Err(e) => {
                log::error!("{e}; trading dihentikan");
                if let Some(g) = &mut self.guard {
                    g.kill();
                }
                return;
            }
        };
        let Some(disk) = self.check_saved_state() else {
            return;
        };
        if disk.is_some_and(|s| s.killed) {
            return;
        }
        let g = self.guard.as_mut().expect("guard sudah dicek");
        match state.save(&path) {
            Ok(()) => self.saved = Some(state),
            Err(e) => {
                log::error!("{e}; trading dihentikan");
                g.kill();
                // state killed tetap dicoba lagi di bar berikutnya
            }
        }
    }

    pub fn kill(&mut self) {
        self.manual_kill = true;
        if let Some(g) = &mut self.guard {
            g.kill();
        }
        self.persist();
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
        let action = self.decide(close, bar_ts_ns, now_ns, equity, in_position);
        self.persist();
        if self.is_killed() {
            return if in_position {
                Action::Flatten
            } else {
                match action {
                    Action::Enter { .. } | Action::Exit => Action::Hold,
                    other => other,
                }
            };
        }
        action
    }

    fn effective_equity(
        &mut self,
        account_equity: f64,
        saved_state: Option<RiskState>,
    ) -> Option<f64> {
        let Some(cap) = self.bot_capital else {
            return Some(account_equity);
        };
        if self.baseline_account_equity.is_none() {
            let saved = saved_state.and_then(|s| s.account_baseline);
            self.baseline_account_equity = Some(saved.unwrap_or(account_equity));
        }
        let baseline = self.baseline_account_equity.unwrap_or(account_equity);
        let scoped = bot_equity(account_equity, baseline, cap);
        if scoped.is_none() && !self.capital_error_logged {
            log::error!(
                "ekuitas akun tidak valid untuk bot_capital={cap} (baseline={baseline}, sekarang={account_equity}); entry ditolak"
            );
            self.capital_error_logged = true;
        }
        scoped
    }

    fn capital_rejection_reason(&self) -> &'static str {
        match (self.baseline_account_equity, self.bot_capital) {
            (Some(b), Some(c)) if b.is_finite() && c.is_finite() && c > 0.0 && b < c => {
                "ekuitas akun di bawah bot_capital"
            }
            _ => "ekuitas bot tidak valid",
        }
    }

    fn decide(
        &mut self,
        close: f64,
        bar_ts_ns: u64,
        now_ns: u64,
        account_equity: f64,
        in_position: bool,
    ) -> Action {
        if self.state_write_blocked {
            return if in_position {
                Action::Flatten
            } else {
                Action::Hold
            };
        }
        // Periksa state disk sekali per bar selama guard belum ada atau bot belum killed
        // agar kill eksternal, file korup, dan perubahan bot_capital segera berlaku.
        let saved_state =
            if self.state_path.is_some() && (self.guard.is_none() || !self.is_killed()) {
                let Some(loaded) = self.check_saved_state() else {
                    return if in_position {
                        Action::Flatten
                    } else {
                        Action::Hold
                    };
                };
                if loaded.is_some_and(|s| s.killed) {
                    return if in_position {
                        Action::Flatten
                    } else {
                        Action::Hold
                    };
                }
                loaded
            } else {
                None
            };
        let equity = self.effective_equity(account_equity, saved_state);
        match equity {
            Some(eq) => {
                if self.guard.is_none() {
                    self.guard = Some(self.init_guard(eq, saved_state));
                }
                if let Some(guard) = self.guard.as_mut() {
                    guard.set_open_positions(u32::from(in_position));
                    let day = utc_day(bar_ts_ns);
                    if self.day.is_some_and(|d| d != day) {
                        guard.new_day(eq);
                    }
                    self.day = Some(day);
                    guard.update_equity(eq);
                }
            }
            None => {
                // Guard sudah aktif (baseline valid), lalu ekuitas akun jadi tidak berhingga:
                // teruskan NaN ke RiskGuard agar kill switch menyala (setara tanpa bot_capital).
                if let Some(guard) = self.guard.as_mut() {
                    guard.set_open_positions(u32::from(in_position));
                    guard.update_equity(f64::NAN);
                }
            }
        }
        if self.is_killed() {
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
                let (Some(guard), Some(eq)) = (self.guard.as_mut(), equity) else {
                    return Action::Rejected(self.capital_rejection_reason());
                };
                let stop = stop_price(close, self.cfg.stop_loss_pct);
                let max_age = self.cfg.max_data_age_intervals * BAR_SECS;
                let age = data_age_secs(bar_ts_ns, now_ns);
                match guard.check_entry(eq, close, stop, age, max_age) {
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
    stop_state: StopState,
    close_retries: u8,
    journal: Rc<RefCell<Journal>>,
    metrics: Arc<Metrics>,
    notifier: Notifier,
    mode: String,
    /// Nilai `is_killed()` pada bar sebelumnya, agar notifikasi kill hanya terkirim sekali.
    was_killed: bool,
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
            strategy_id: Some(StrategyId::from(STRATEGY_ID)),
            order_id_tag: Some("001".to_string()),
            // Klaim order/posisi hasil rekonsiliasi agar exit dan kill switch ikut menutupnya.
            external_order_instrument_ids: Some(vec![instrument_id]),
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
            stop_state: StopState::None,
            close_retries: 0,
            journal,
            metrics: Arc::default(),
            notifier: Notifier::disabled(),
            mode: String::new(),
            was_killed: false,
        }
    }

    /// Metrik dan notifikasi untuk demo/live; backtest memakai bawaan (tanpa kirim).
    pub fn with_observability(
        mut self,
        metrics: Arc<Metrics>,
        notifier: Notifier,
        mode: &str,
    ) -> Self {
        self.metrics = metrics;
        self.notifier = notifier;
        self.mode = mode.to_string();
        self
    }

    /// Catat error yang sudah di-log: hitung di metrik dan kabari lewat notifikasi (non-blocking).
    fn note_error(&self, context: &str, message: &str) {
        self.metrics.error();
        self.notifier.send(Event::Error {
            context: context.into(),
            message: message.into(),
        });
    }

    fn notify_order(&self, side: OrderSide, qty: f64, price: Option<f64>, status: &str) {
        self.notifier.send(Event::Order {
            symbol: self.instrument_id.to_string(),
            side: format!("{side:?}"),
            qty,
            price,
            status: status.into(),
        });
    }

    /// Lihat [`EmaRiskLogic::with_state_file`]. Untuk demo/live; backtest tanpa ini.
    pub fn with_state_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.logic = self.logic.with_state_file(path);
        self
    }

    /// Lihat [`EmaRiskLogic::with_bot_capital`]. Untuk demo/live; backtest tanpa ini.
    pub fn with_bot_capital(mut self, bot_capital: Option<f64>) -> Self {
        self.logic = self.logic.with_bot_capital(bot_capital);
        self
    }

    /// None bila akun belum ada.
    fn equity(&self, close: f64) -> Option<f64> {
        let account = self.cache().account_for_venue(&self.instrument_id.venue)?;
        let balances = account
            .balances_total()
            .into_iter()
            .map(|(c, m)| (c, m.as_f64()));
        Some(equity_from_balances(balances, self.base, self.quote, close))
    }

    /// Order beli yang masih terbuka atau sedang dikirim dihitung sebagai posisi.
    fn has_pending_buy(&self) -> bool {
        let sid = StrategyId::from(STRATEGY_ID);
        let cache = self.cache();
        let id = Some(&self.instrument_id);
        !cache
            .orders_open(None, id, Some(&sid), None, Some(OrderSide::Buy))
            .is_empty()
            || !cache
                .orders_inflight(None, id, Some(&sid), None, Some(OrderSide::Buy))
                .is_empty()
    }

    /// Order ditolak bursa atau adapter. Stop atau close yang gagal berarti posisi bisa
    /// tanpa perlindungan, jadi posisi ditutup (dengan batas percobaan per bar).
    fn on_order_failed(&mut self, id: ClientOrderId, reason: &str) {
        let (side, order_type) = self.cache().order(&id).map_or((None, None), |o| {
            (Some(o.order_side()), Some(o.order_type()))
        });
        // Stop lama yang baru ditolak setelah `flatten()` sudah berjalan (mis. pasca timeout
        // konfirmasi 10 detik) tidak boleh memicu order jual penutup kedua.
        if order_type == Some(OrderType::StopMarket) && !self.stop_state.is_tracking(&id) {
            log::warn!("stop lama {id} gagal ({reason}) saat sudah tidak dilacak; abaikan");
            return;
        }
        match failed_order_response(side, self.close_retries) {
            FailResponse::DropPendingStop => {
                log::warn!("order beli {id} gagal: {reason}");
                self.pending_stop = None;
            }
            FailResponse::GiveUp => {
                log::error!(
                    "order jual {id} gagal ({reason}); batas percobaan habis sampai bar berikutnya"
                );
                self.note_error(
                    "order jual",
                    &format!("gagal ({reason}); batas percobaan habis"),
                );
            }
            FailResponse::Flatten => {
                self.close_retries += 1;
                log::error!("order jual {id} gagal ({reason}); posisi ditutup");
                self.note_error("order jual", &format!("gagal ({reason}); posisi ditutup"));
                if let Err(e) = self.flatten() {
                    log::error!("gagal menutup posisi: {e}");
                    self.note_error("tutup posisi", &e.to_string());
                }
            }
        }
    }

    /// Lepas pelacakan stop dan batalkan timer konfirmasi.
    fn clear_stop(&mut self) {
        // Timer hanya hidup selama `Submitted`; selain itu tidak perlu menyentuh clock.
        if self.stop_state.is_submitted() {
            self.clock().cancel_timer(STOP_CONFIRM_ALERT);
        }
        self.stop_state = StopState::None;
    }

    /// Stop tidak terkonfirmasi atau hilang: posisi tanpa perlindungan ditutup segera.
    fn stop_guard_tripped(&mut self, why: &str) {
        log::error!("stop-loss: {why}; posisi ditutup");
        self.note_error("stop-loss", &format!("{why}; posisi ditutup"));
        if let Err(e) = self.flatten() {
            log::error!("gagal menutup posisi: {e}");
            self.note_error("tutup posisi", &e.to_string());
        }
    }

    fn stop_lost(&mut self, id: &ClientOrderId, how: &str) {
        let in_position = !self.portfolio().is_net_flat(&self.instrument_id);
        if self.stop_state.lost(id, in_position) {
            self.stop_guard_tripped(&format!("stop {id} {how} saat posisi terbuka"));
        }
    }

    fn flatten(&mut self) -> anyhow::Result<()> {
        self.pending_stop = None;
        self.clear_stop();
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
        self.notify_order(event.order_side, qty, Some(px), "terisi");
        if event.order_type == OrderType::StopMarket {
            self.journal.borrow_mut().stop_fills += 1;
            self.clear_stop();
            return;
        }
        if event.order_side != OrderSide::Buy {
            return;
        }
        let Some(stop) = self.pending_stop else {
            return;
        };
        let base_fee = event
            .commission
            .filter(|m| m.currency == self.base)
            .map_or(0.0, |m| m.as_f64());
        let Some(stop_qty) = net_fill_qty(qty, base_fee, SIZE_PRECISION) else {
            log::error!("qty fill bersih terlalu kecil untuk stop; posisi ditutup");
            self.note_error("stop-loss", "qty fill bersih terlalu kecil; posisi ditutup");
            if let Err(e) = self.flatten() {
                log::error!("gagal menutup posisi: {e}");
                self.note_error("tutup posisi", &e.to_string());
            }
            return;
        };
        let order = self.order().stop_market(
            self.instrument_id,
            OrderSide::Sell,
            Quantity::new(stop_qty, SIZE_PRECISION),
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
        // Status dan timer disiapkan sebelum kirim: `Accepted` bisa tiba saat `submit_order`.
        self.clear_stop();
        let deadline_ns = self.clock().timestamp_ns().as_u64() + STOP_CONFIRM_TIMEOUT_NS;
        self.stop_state = StopState::Submitted {
            id: order.client_order_id(),
            deadline_ns,
        };
        let timer = self.clock().set_timer_ns(
            STOP_CONFIRM_ALERT,
            DurationNanos::new(STOP_CONFIRM_POLL_NS),
            None,
            None,
            None,
            None,
            None,
        );
        if let Err(e) = timer {
            self.stop_guard_tripped(&format!("timer konfirmasi gagal dipasang: {e}"));
            return;
        }
        if let Err(e) = self.submit_order(order, None, None, None) {
            // Posisi tanpa stop tidak boleh dibiarkan: tutup segera.
            self.stop_guard_tripped(&format!("gagal dipasang: {e}"));
        }
    }

    fn on_order_accepted(&mut self, event: OrderAccepted) {
        if self.stop_state.on_accepted(&event.client_order_id) {
            self.clock().cancel_timer(STOP_CONFIRM_ALERT);
        }
    }

    fn on_order_canceled(&mut self, event: &OrderCanceled) {
        self.stop_lost(&event.client_order_id, "dibatalkan");
    }

    fn on_order_expired(&mut self, event: OrderExpired) {
        self.stop_lost(&event.client_order_id, "kedaluwarsa");
    }

    fn on_position_closed(&mut self, _event: PositionClosed) {
        self.clear_stop();
        self.journal.borrow_mut().record_close();
    }

    fn on_order_submitted(&mut self, event: OrderSubmitted) {
        self.metrics.order_submitted();
        let order = self.cache().order(&event.client_order_id).map(|o| {
            (
                o.order_side(),
                o.quantity().as_f64(),
                o.price().or(o.trigger_price()).map(|p| p.as_f64()),
            )
        });
        if let Some((side, qty, price)) = order {
            self.notify_order(side, qty, price, "terkirim");
        }
    }

    fn on_order_rejected(&mut self, event: OrderRejected) {
        self.note_error("order", &format!("ditolak bursa: {}", event.reason));
        self.on_order_failed(event.client_order_id, event.reason.as_str());
    }

    fn on_order_denied(&mut self, event: OrderDenied) {
        self.note_error("order", &format!("ditolak sebelum kirim: {}", event.reason));
        self.on_order_failed(event.client_order_id, event.reason.as_str());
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
        self.clear_stop();
        self.unsubscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name.as_str() == STOP_CONFIRM_ALERT {
            let in_position = !self.portfolio().is_net_flat(&self.instrument_id);
            if !in_position || !self.stop_state.is_submitted() {
                self.clear_stop();
            } else if self
                .stop_state
                .timed_out(event.ts_event.as_u64(), in_position)
            {
                self.stop_guard_tripped("stop belum terkonfirmasi bursa dalam 10 detik");
            }
        }
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let close = bar.close.as_f64();
        let Some(equity) = self.equity(close) else {
            log::warn!("akun belum tersedia; bar dilewati");
            return Ok(());
        };
        self.close_retries = 0;
        let now = self.clock().timestamp_ns().as_u64();
        let in_position =
            !self.portfolio().is_net_flat(&self.instrument_id) || self.has_pending_buy();
        // ts_event = waktu tutup bar dari bursa; ts_init hanya waktu diterima.
        let bar_ts = bar.ts_event.as_u64();
        let action = self.logic.on_bar(close, bar_ts, now, equity, in_position);
        let killed = self.logic.is_killed();
        {
            let mut j = self.journal.borrow_mut();
            j.equity.push((bar_ts, equity));
            j.killed = killed;
        }
        self.metrics.on_bar(equity, in_position, killed, bar_ts);
        self.notifier.set_status(&self.mode, Some(equity), killed);
        if killed && !self.was_killed {
            self.notifier.send(Event::KillSwitch {
                source: "engine".into(),
                reason: "kill switch aktif (RiskGuard atau file state)".into(),
            });
        }
        self.was_killed = killed;
        match action {
            Action::Hold => Ok(()),
            Action::Rejected(why) => {
                self.metrics.order_rejected();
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
        let was_killed = self.logic.is_killed();
        let was_blocked = self.logic.state_write_blocked;
        let state_path = self.logic.state_path.clone();
        let bot_capital = self.logic.bot_capital;
        let mut logic = EmaRiskLogic::new(self.logic.risk, self.logic.cfg.clone())
            .with_bot_capital(bot_capital);
        if let Some(p) = state_path {
            logic = logic.with_state_file(p);
        }
        logic.manual_kill = was_killed;
        logic.state_write_blocked = was_blocked;
        self.logic = logic;
        self.pending_stop = None;
        self.clear_stop();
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
    fn failed_sell_or_unknown_flattens_with_retry_limit() {
        use FailResponse::*;
        assert_eq!(
            failed_order_response(Some(OrderSide::Buy), 0),
            DropPendingStop
        );
        assert_eq!(failed_order_response(Some(OrderSide::Sell), 0), Flatten);
        assert_eq!(failed_order_response(None, 0), Flatten);
        assert_eq!(
            failed_order_response(Some(OrderSide::Sell), MAX_CLOSE_RETRIES - 1),
            Flatten
        );
        assert_eq!(
            failed_order_response(Some(OrderSide::Sell), MAX_CLOSE_RETRIES),
            GiveUp
        );
    }

    fn state_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bot-engine-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        d
    }

    #[test]
    fn kill_survives_restart() {
        let dir = state_dir("kill");
        let path = dir.join("risk.toml");
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        feed(&mut l, &DOWN_THEN_UP[..6], 1000.0, false);
        let ts = T0 + 6 * H;
        assert_eq!(l.on_bar(110.0, ts, ts, 890.0, true), Action::Flatten);
        // restart dengan ekuitas pulih: tetap mati, tanpa entry
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, false);
        assert!(acts.iter().all(|a| *a == Action::Hold), "{acts:?}");
        assert!(l.is_killed());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn drawdown_baseline_survives_restart() {
        let dir = state_dir("baseline");
        let path = dir.join("risk.toml");
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        feed(&mut l, &[100.0], 1000.0, false);
        // restart di 950, lalu turun ke 899: rugi 10,1% dari 1000 -> kill
        // (tanpa state, baseline 950 dan 899 baru rugi 5,4%)
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        feed(&mut l, &[100.0], 950.0, false);
        assert!(!l.is_killed());
        feed(&mut l, &[100.0], 899.0, false);
        assert!(l.is_killed());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupt_state_blocks_trading() {
        let dir = state_dir("corrupt");
        let path = dir.join("risk.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "bukan toml {").unwrap();
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, false);
        assert!(acts.iter().all(|a| *a == Action::Hold));
        assert!(l.is_killed());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unwritable_state_blocks_trading() {
        let dir = state_dir("unwritable");
        std::fs::create_dir_all(&dir).unwrap();
        // direktori di posisi file: simpan pasti gagal
        let path = dir.join("risk.toml");
        std::fs::create_dir_all(&path).unwrap();
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        let acts = feed(&mut l, &DOWN_THEN_UP, 1000.0, false);
        assert!(
            !acts.iter().any(|a| matches!(a, Action::Enter { .. })),
            "{acts:?}"
        );
        assert!(l.is_killed());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn stop_qty_excludes_base_commission() {
        // beli 0.01 BTC, fee 0,1% dipotong dalam BTC: yang bisa dijual 0.00999
        assert_eq!(net_fill_qty(0.01, 0.00001, 6), Some(0.00999));
        assert_eq!(net_fill_qty(0.01, 0.0, 6), Some(0.01));
        assert_eq!(net_fill_qty(0.000001, 0.000001, 6), None);
    }

    #[test]
    fn equity_counts_balances_once() {
        let (btc, usdt) = (Currency::from("BTC"), Currency::from("USDT"));
        let eth = Currency::from("ETH");
        let e = equity_from_balances(
            [(usdt, 5000.0), (btc, 0.1), (eth, 3.0)],
            btc,
            usdt,
            40_000.0,
        );
        assert!((e - 9000.0).abs() < 1e-9);
    }

    #[test]
    fn utc_day_and_age() {
        let day = SECS_PER_DAY * NANOS_PER_SEC;
        assert_eq!(utc_day(day - 1), 0);
        assert_eq!(utc_day(day), 1);
        assert_eq!(data_age_secs(10 * NANOS_PER_SEC, 15 * NANOS_PER_SEC), 5);
        assert_eq!(data_age_secs(15 * NANOS_PER_SEC, 10 * NANOS_PER_SEC), 0);
    }

    #[test]
    fn bot_equity_tracks_profit_and_loss_from_baseline() {
        assert_eq!(bot_equity(10_000.0, 10_000.0, 1_000.0), Some(1_000.0));
        assert_eq!(bot_equity(10_250.0, 10_000.0, 1_000.0), Some(1_250.0));
        assert_eq!(bot_equity(9_920.0, 10_000.0, 1_000.0), Some(920.0));
        // rugi melebihi modal bot: dibatasi minimal 0
        assert_eq!(bot_equity(8_500.0, 10_000.0, 1_000.0), Some(0.0));
    }

    #[test]
    fn bot_equity_caps_at_account_equity() {
        assert_eq!(bot_equity(800.0, 1_000.0, 1_000.0), Some(800.0));
        // Tanpa cap, `10_000.0 + (0.1 - 10_000.0)` menghasilkan > 0.1 karena pembulatan f64.
        let capped = bot_equity(0.1, 10_000.0, 10_000.0).unwrap();
        assert!(capped <= 0.1 && (capped - 0.1).abs() < 1e-12, "{capped}");
        assert_eq!(bot_equity(-50.0, 1_000.0, 1_000.0), Some(0.0));
    }

    #[test]
    fn bot_equity_fails_closed_when_below_capital_or_invalid() {
        assert_eq!(bot_equity(999.0, 999.0, 1_000.0), None);
        assert_eq!(bot_equity(1_500.0, 500.0, 1_000.0), None);
        assert_eq!(bot_equity(f64::NAN, 10_000.0, 1_000.0), None);
        assert_eq!(bot_equity(10_000.0, f64::NAN, 1_000.0), None);
        assert_eq!(bot_equity(10_000.0, 10_000.0, f64::NAN), None);
        assert_eq!(bot_equity(f64::INFINITY, 10_000.0, 1_000.0), None);
        assert_eq!(bot_equity(10_000.0, f64::INFINITY, 1_000.0), None);
        assert_eq!(bot_equity(10_000.0, 10_000.0, 0.0), None);
        assert_eq!(bot_equity(10_000.0, 10_000.0, -100.0), None);
    }

    #[test]
    fn bot_capital_scopes_position_size_and_risk_limits() {
        // Akun 10.000 USDT tapi modal bot 1.000 USDT: ukuran posisi ikut 1.000 USDT.
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_bot_capital(Some(1_000.0));
        let acts = feed(&mut l, &DOWN_THEN_UP, 10_000.0, false);
        let Action::Enter { qty, stop } = acts[6] else {
            panic!("{acts:?}");
        };
        let expected = RiskGuard::new(risk(), 1_000.0).position_size(1_000.0, 110.0, stop);
        assert!((qty - expected).abs() < 1e-12);

        // Rugi 30 USDT (0,3% akun, tapi 3% dari bot_capital): ditolak batas rugi harian (2%).
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_bot_capital(Some(1_000.0));
        feed(&mut l, &DOWN_THEN_UP[..6], 10_000.0, false);
        let ts = T0 + 6 * H;
        assert_eq!(
            l.on_bar(110.0, ts, ts, 9_970.0, false),
            Action::Rejected("batas rugi harian tercapai")
        );
        assert!(!l.is_killed());

        // Rugi 110 USDT (1,1% akun, tapi 11% dari bot_capital): memicu kill switch (10%).
        assert_eq!(
            l.on_bar(110.0, ts + H, ts + H, 9_890.0, true),
            Action::Flatten
        );
        assert!(l.is_killed());
    }

    #[test]
    fn bot_capital_tracks_profit_after_baseline() {
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_bot_capital(Some(1_000.0));
        feed(&mut l, &DOWN_THEN_UP[..6], 10_000.0, false);
        let ts = T0 + 6 * H;
        // Profit +500 USDT sejak bar pertama -> ekuitas bot menjadi 1.500 USDT.
        let Action::Enter { qty, stop } = l.on_bar(110.0, ts, ts, 10_500.0, false) else {
            panic!("seharusnya Enter");
        };
        let expected = RiskGuard::new(risk(), 1_000.0).position_size(1_500.0, 110.0, stop);
        assert!((qty - expected).abs() < 1e-12);
    }

    #[test]
    fn bot_capital_none_matches_default_behavior() {
        let mut a = EmaRiskLogic::new(risk(), cfg());
        let mut b = EmaRiskLogic::new(risk(), cfg()).with_bot_capital(None);
        assert_eq!(
            feed(&mut a, &DOWN_THEN_UP, 10_000.0, false),
            feed(&mut b, &DOWN_THEN_UP, 10_000.0, false)
        );
    }

    #[test]
    fn bot_capital_above_account_refuses_entries_but_keeps_exit_and_flatten() {
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_bot_capital(Some(1_000.0));
        // Baseline bar pertama 500 < 1000: semua entry ditolak walau ekuitas nanti naik.
        let acts = feed(&mut l, &DOWN_THEN_UP[..6], 500.0, false);
        assert!(acts.iter().all(|a| *a == Action::Hold));
        let ts = T0 + 6 * H;
        assert_eq!(
            l.on_bar(110.0, ts, ts, 2_000.0, false),
            Action::Rejected("ekuitas akun di bawah bot_capital")
        );
        // Posisi yang sudah ada tetap bisa exit saat cross down.
        let mut exited = false;
        for (i, p) in [120.0, 100.0, 80.0].iter().enumerate() {
            let t = ts + (i as u64 + 1) * H;
            if l.on_bar(*p, t, t, 500.0, true) == Action::Exit {
                exited = true;
            }
        }
        assert!(exited, "posisi terbuka harus tetap bisa exit");
        // Manual kill tetap mem-flatten posisi terbuka.
        l.kill();
        assert_eq!(
            l.on_bar(80.0, ts + 5 * H, ts + 5 * H, 500.0, true),
            Action::Flatten
        );
    }

    #[test]
    fn bot_capital_shortfall_honors_saved_kill_without_overwriting_state() {
        let dir = state_dir("capital-shortfall");
        let path = dir.join("risk.toml");

        // Belum ada state: shortfall tidak boleh membuat atau menulis file state.
        let mut l = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(1_000.0));
        let acts = feed(&mut l, &DOWN_THEN_UP, 500.0, false);
        assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
        assert!(!l.is_killed());
        assert_eq!(RiskState::load(&path).unwrap(), None);

        // State tersimpan sudah memiliki baseline >= bot_capital lalu ekuitas turun ke 500:
        // itu drawdown nyata (50%), wajib memicu kill switch.
        let alive = RiskState {
            start_equity: 1_000.0,
            killed: false,
            account_baseline: Some(1_000.0),
            bot_capital: Some(1_000.0),
        };
        alive.save(&path).unwrap();
        let mut l = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(1_000.0));
        assert_eq!(l.on_bar(100.0, T0, T0, 500.0, true), Action::Flatten);
        assert!(l.is_killed());
        assert!(RiskState::load(&path).unwrap().unwrap().killed);

        // State tersimpan sudah killed: posisi terbuka tetap harus di-flatten dan file utuh.
        let dead = RiskState {
            start_equity: 1_000.0,
            killed: true,
            account_baseline: Some(1_000.0),
            bot_capital: Some(1_000.0),
        };
        dead.save(&path).unwrap();
        let mut l = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(1_000.0));
        assert_eq!(l.on_bar(100.0, T0, T0, 500.0, true), Action::Flatten);
        assert!(l.is_killed());
        assert_eq!(RiskState::load(&path).unwrap(), Some(dead));

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn bot_capital_drawdown_survives_restart() {
        let dir = state_dir("capital-restart");
        let path = dir.join("risk.toml");
        let mk = || {
            EmaRiskLogic::new(risk(), cfg())
                .with_state_file(&path)
                .with_bot_capital(Some(1_000.0))
        };
        let mut l = mk();
        feed(&mut l, &[100.0], 10_000.0, false);
        feed(&mut l, &[100.0], 9_950.0, false);
        assert!(!l.is_killed());
        // restart setelah rugi 50; lalu rugi lagi 60 -> total 110 = 11% dari modal bot -> kill.
        // Tanpa baseline tersimpan, ekuitas bot kembali ke 1000 dan rugi baru dihitung 6%.
        let mut l = mk();
        feed(&mut l, &[100.0], 9_950.0, false);
        assert!(!l.is_killed());
        feed(&mut l, &[100.0], 9_890.0, false);
        assert!(l.is_killed());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn bot_capital_nan_after_start_triggers_kill() {
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_bot_capital(Some(1_000.0));
        feed(&mut l, &DOWN_THEN_UP[..6], 10_000.0, false);
        let ts = T0 + 6 * H;
        assert_eq!(l.on_bar(110.0, ts, ts, f64::NAN, true), Action::Flatten);
        assert!(l.is_killed());
    }

    #[test]
    fn external_kill_after_first_bar_is_detected_and_not_overwritten() {
        let dir = state_dir("external-kill-after-start");
        let path = dir.join("risk.toml");
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        feed(&mut l, &DOWN_THEN_UP[..6], 1_000.0, false);
        assert!(!l.is_killed());
        assert!(!RiskState::load(&path).unwrap().unwrap().killed);

        // Simulasikan kill switch eksternal dari bot-web.
        let mut killed_state = RiskState::load(&path).unwrap().unwrap();
        killed_state.killed = true;
        killed_state.save(&path).unwrap();

        // Bar ke-7 (cross up): tidak boleh Entry dan tidak boleh menimpa killed = true.
        let ts = T0 + 6 * H;
        let action = l.on_bar(110.0, ts, ts, 1_000.0, false);
        assert_eq!(action, Action::Hold);
        assert!(l.is_killed());
        assert!(RiskState::load(&path).unwrap().unwrap().killed);

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn external_kill_flattens_open_position_and_persist_is_monotonic() {
        let dir = state_dir("external-kill-persist");
        let path = dir.join("risk.toml");
        let mut l = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(1_000.0));
        feed(&mut l, &DOWN_THEN_UP[..6], 10_000.0, false);
        assert!(!l.is_killed());

        let mut external = RiskState::load(&path).unwrap().unwrap();
        external.killed = true;
        external.save(&path).unwrap();

        // Panggil persist langsung saat cache memori masih mengira killed = false.
        l.baseline_account_equity = Some(9_999.0); // paksa state berbeda dari self.saved
        l.persist();
        assert!(l.is_killed());
        assert!(RiskState::load(&path).unwrap().unwrap().killed);

        let ts = T0 + 6 * H;
        assert_eq!(l.on_bar(110.0, ts, ts, 10_000.0, true), Action::Flatten);
        assert!(RiskState::load(&path).unwrap().unwrap().killed);

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn check_saved_kill_runs_every_bar_while_guard_is_none_without_shortfall() {
        let dir = state_dir("check-kill-every-bar");
        let path = dir.join("risk.toml");
        let mut l = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(1_000.0));

        // Bar 1: ekuitas NaN (bukan shortfall bot_capital) -> guard masih None, capital_error_logged = true.
        assert_eq!(l.on_bar(100.0, T0, T0, f64::NAN, false), Action::Hold);
        assert!(l.guard.is_none());

        // Kill switch eksternal muncul sebelum bar 2.
        RiskState {
            start_equity: 1_000.0,
            killed: true,
            account_baseline: Some(10_000.0),
            bot_capital: Some(1_000.0),
        }
        .save(&path)
        .unwrap();

        // Bar 2 dengan ekuitas normal (tanpa shortfall): tetap harus mendeteksi killed = true.
        assert_eq!(
            l.on_bar(100.0, T0 + H, T0 + H, 10_000.0, true),
            Action::Flatten
        );
        assert!(l.is_killed());

        // Juga cek jalur shortfall: bar 1 tanpa state (guard None), lalu bar 2 eksternal killed = true.
        let path2 = dir.join("risk2.toml");
        let mut l2 = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path2)
            .with_bot_capital(Some(1_000.0));
        assert_eq!(l2.on_bar(100.0, T0, T0, 500.0, false), Action::Hold);
        assert!(l2.guard.is_none());
        assert!(!l2.is_killed());
        RiskState {
            start_equity: 1_000.0,
            killed: true,
            account_baseline: Some(1_000.0),
            bot_capital: Some(1_000.0),
        }
        .save(&path2)
        .unwrap();
        assert_eq!(
            l2.on_bar(100.0, T0 + H, T0 + H, 500.0, true),
            Action::Flatten
        );
        assert!(l2.is_killed());

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn corrupt_state_with_bot_capital_does_not_reset_baseline_or_overwrite() {
        let dir = state_dir("corrupt-capital");
        let path = dir.join("risk.toml");
        std::fs::create_dir_all(&dir).unwrap();
        let corrupt = "bukan toml {";
        std::fs::write(&path, corrupt).unwrap();

        let mut l = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(1_000.0));
        let acts = feed(&mut l, &DOWN_THEN_UP, 10_000.0, false);
        assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
        assert!(l.is_killed());
        assert_eq!(
            l.baseline_account_equity, None,
            "baseline tidak boleh di-reset saat state korup"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            corrupt,
            "file state korup tidak boleh ditimpa"
        );

        // Posisi terbuka saat state korup juga wajib di-flatten.
        let ts = T0 + 20 * H;
        assert_eq!(l.on_bar(110.0, ts, ts, 10_000.0, true), Action::Flatten);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn bot_capital_change_against_saved_state_fails_closed() {
        let dir = state_dir("capital-mismatch");
        let path = dir.join("risk.toml");
        std::fs::create_dir_all(&dir).unwrap();
        let raw = "start_equity = 1000.0\nkilled = false\naccount_baseline = 10000.0\nbot_capital = 1000.0\n";
        std::fs::write(&path, raw).unwrap();

        // bot_capital dinaikkan dari 1000 -> 2000: wajib fail-closed dan tidak menimpa file.
        let mut raised = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(Some(2_000.0));
        let acts = feed(&mut raised, &DOWN_THEN_UP, 10_000.0, false);
        assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
        assert!(raised.is_killed());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);

        // bot_capital dihapus (Some(1000.0) -> None): wajib fail-closed dan tidak menimpa file.
        let mut removed = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&path)
            .with_bot_capital(None);
        let acts = feed(&mut removed, &DOWN_THEN_UP, 10_000.0, false);
        assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
        assert!(removed.is_killed());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn on_reset_preserves_state_path_bot_capital_and_killed() {
        let dir = state_dir("on-reset");
        let path = dir.join("risk.toml");
        let pair = crate::data::spot_instrument("BTCUSDT").unwrap();
        let iid = pair.id;
        let bt = crate::data::bar_type(iid);
        let mut s = EmaRiskStrategy::new(
            iid,
            bt,
            pair.base_currency,
            pair.quote_currency,
            risk(),
            cfg(),
            Rc::new(RefCell::new(Journal::default())),
        )
        .with_state_file(&path)
        .with_bot_capital(Some(1_000.0));

        // Kill di memori sebelum state file tertulis: on_reset() tidak boleh menurunkan killed.
        s.logic.kill();
        assert!(s.logic.is_killed());
        DataActor::on_reset(&mut s).unwrap();
        assert!(
            s.logic.is_killed(),
            "on_reset tidak boleh menurunkan status killed"
        );
        assert_eq!(s.logic.state_path.as_deref(), Some(path.as_path()));
        assert_eq!(s.logic.bot_capital, Some(1_000.0));

        // Juga pastikan file state di disk tidak dihapus dan tetap killed = true.
        let mut s2 = EmaRiskStrategy::new(
            iid,
            bt,
            pair.base_currency,
            pair.quote_currency,
            risk(),
            cfg(),
            Rc::new(RefCell::new(Journal::default())),
        )
        .with_state_file(&path)
        .with_bot_capital(Some(1_000.0));
        s2.logic.on_bar(100.0, T0, T0, 10_000.0, false);
        s2.logic.kill();
        assert!(RiskState::load(&path).unwrap().unwrap().killed);
        DataActor::on_reset(&mut s2).unwrap();
        assert!(s2.logic.is_killed());
        assert!(RiskState::load(&path).unwrap().unwrap().killed);

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn legacy_state_without_bot_capital_fails_closed_for_any_configured_capital() {
        let dir = state_dir("legacy-cap");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("risk.toml");
        let raw = "start_equity = 1000.0\nkilled = false\n";
        std::fs::write(&path, raw).unwrap();

        // Termasuk saat configured == start_equity dan akun sudah rugi (drawdown tidak boleh ter-reset).
        for (cap, equity) in [(1_000.0, 910.0), (500.0, 910.0), (1_500.0, 10_000.0)] {
            let mut logic = EmaRiskLogic::new(risk(), cfg())
                .with_state_file(&path)
                .with_bot_capital(Some(cap));
            let acts = feed(&mut logic, &DOWN_THEN_UP, equity, false);
            assert!(!acts.iter().any(|a| matches!(a, Action::Enter { .. })));
            assert!(logic.is_killed(), "cap={cap}, equity={equity}");
            assert_eq!(
                logic.on_bar(100.0, T0 + 100 * H, T0 + 100 * H, equity, true),
                Action::Flatten
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }

        // State dengan bot_capital tetapi tanpa account_baseline juga wajib fail-closed.
        let missing_baseline = dir.join("missing_baseline.toml");
        let mb_raw = "start_equity = 1000.0\nkilled = false\nbot_capital = 1000.0\n";
        std::fs::write(&missing_baseline, mb_raw).unwrap();
        let mut mb = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&missing_baseline)
            .with_bot_capital(Some(1_000.0));
        assert_eq!(mb.on_bar(100.0, T0, T0, 910.0, true), Action::Flatten);
        assert!(mb.is_killed());
        assert_eq!(std::fs::read_to_string(&missing_baseline).unwrap(), mb_raw);

        // State legacy HEAD (punya account_baseline tanpa bot_capital) wajib fail-closed saat bot_capital = None.
        let legacy_head = dir.join("legacy_head.toml");
        let lh_raw = "start_equity = 1000.0\nkilled = false\naccount_baseline = 10000.0\n";
        std::fs::write(&legacy_head, lh_raw).unwrap();
        let mut lh = EmaRiskLogic::new(risk(), cfg())
            .with_state_file(&legacy_head)
            .with_bot_capital(None);
        assert_eq!(lh.on_bar(100.0, T0, T0, 10_000.0, true), Action::Flatten);
        assert!(lh.is_killed());
        assert_eq!(std::fs::read_to_string(&legacy_head).unwrap(), lh_raw);

        // Nilai account_baseline / bot_capital invalid lewat check_saved_state() wajib fail-closed.
        for (idx, bad_toml) in [
            "start_equity = 1000.0\nkilled = false\naccount_baseline = 0.0\nbot_capital = 1000.0\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = -100.0\nbot_capital = 1000.0\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = nan\nbot_capital = 1000.0\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = inf\nbot_capital = 1000.0\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = 1000.0\nbot_capital = 0.0\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = 1000.0\nbot_capital = -5.0\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = 1000.0\nbot_capital = nan\n",
            "start_equity = 1000.0\nkilled = false\naccount_baseline = 1000.0\nbot_capital = inf\n",
        ]
        .into_iter()
        .enumerate()
        {
            let bad_path = dir.join(format!("bad_{idx}.toml"));
            std::fs::write(&bad_path, bad_toml).unwrap();
            let mut bad_logic = EmaRiskLogic::new(risk(), cfg())
                .with_state_file(&bad_path)
                .with_bot_capital(Some(1_000.0));
            assert_eq!(
                bad_logic.on_bar(100.0, T0, T0, 1_000.0, true),
                Action::Flatten,
                "bad_toml={bad_toml}"
            );
            assert!(bad_logic.is_killed(), "bad_toml={bad_toml}");
            assert_eq!(std::fs::read_to_string(&bad_path).unwrap(), bad_toml);
        }

        // Input tidak cocok serta NaN/inf pada configured maupun saved ditolak.
        assert!(!bot_capital_matches(None, Some(1_000.0)));
        assert!(!bot_capital_matches(None, Some(500.0)));
        assert!(!bot_capital_matches(None, Some(f64::NAN)));
        assert!(!bot_capital_matches(Some(1_000.0), None));
        assert!(!bot_capital_matches(Some(f64::NAN), Some(f64::NAN)));
        assert!(!bot_capital_matches(
            Some(f64::INFINITY),
            Some(f64::INFINITY)
        ));
        assert!(bot_capital_matches(Some(1_000.0), Some(1_000.0)));
        assert!(bot_capital_matches(None, None));

        // Jika persist() memicu kill pada bar Hold saat in_position = true, wajib Flatten di bar yang sama.
        // Buat direktori pada file `.lock` (bukan `hold_path`) agar check_saved_state() lolos
        // dan kegagalan benar-benar terjadi di persist().
        let hold_dir = dir.join("hold-kill");
        std::fs::create_dir_all(&hold_dir).unwrap();
        let hold_path = hold_dir.join("risk.toml");
        std::fs::create_dir_all(hold_dir.join(".risk.toml.lock")).unwrap();
        let mut hold_logic = EmaRiskLogic::new(risk(), cfg()).with_state_file(&hold_path);
        assert_eq!(
            hold_logic.on_bar(100.0, T0, T0, 1_000.0, true),
            Action::Flatten
        );
        assert!(hold_logic.is_killed());
        assert!(!hold_logic.state_write_blocked);

        std::fs::remove_dir_all(dir).ok();
    }

    fn oid(s: &str) -> ClientOrderId {
        ClientOrderId::from(s)
    }

    #[test]
    fn stop_timeout_is_10_seconds() {
        assert_eq!(STOP_CONFIRM_TIMEOUT_NS, 10_000_000_000);
    }

    #[test]
    fn stop_accepted_becomes_active_and_never_times_out() {
        let mut s = StopState::Submitted {
            id: oid("S-1"),
            deadline_ns: STOP_CONFIRM_TIMEOUT_NS,
        };
        assert!(!s.on_accepted(&oid("BUY-1")), "order lain bukan konfirmasi");
        assert!(s.is_submitted());
        assert!(s.on_accepted(&oid("S-1")));
        assert_eq!(s, StopState::Active(oid("S-1")));
        assert!(
            !s.timed_out(STOP_CONFIRM_TIMEOUT_NS + 1, true),
            "stop aktif tidak boleh memicu timeout"
        );
    }

    #[test]
    fn stop_unconfirmed_times_out_only_at_deadline_while_in_position() {
        let s = StopState::Submitted {
            id: oid("S-1"),
            deadline_ns: STOP_CONFIRM_TIMEOUT_NS,
        };
        assert!(
            !s.timed_out(STOP_CONFIRM_TIMEOUT_NS - 1, true),
            "belum mencapai batas 10 detik"
        );
        assert!(s.timed_out(STOP_CONFIRM_TIMEOUT_NS, true));
        assert!(s.timed_out(STOP_CONFIRM_TIMEOUT_NS + 1, true));
        assert!(
            !s.timed_out(STOP_CONFIRM_TIMEOUT_NS, false),
            "posisi sudah flat: tanpa alarm"
        );
        assert!(!StopState::None.timed_out(STOP_CONFIRM_TIMEOUT_NS, true));
    }

    #[test]
    fn stop_cancel_or_expire_trips_only_for_tracked_stop_in_position() {
        for s in [
            StopState::Submitted {
                id: oid("S-1"),
                deadline_ns: STOP_CONFIRM_TIMEOUT_NS,
            },
            StopState::Active(oid("S-1")),
        ] {
            assert!(s.lost(&oid("S-1"), true));
            assert!(!s.lost(&oid("S-1"), false), "posisi flat: tanpa alarm");
            assert!(!s.lost(&oid("OTHER"), true), "order lain diabaikan");
        }
        assert!(
            !StopState::None.lost(&oid("S-1"), true),
            "setelah exit/flatten (state None) pembatalan stop bukan alarm"
        );
    }
}
