//! Strategi EMA cross long-only pada bar 1 jam. Setiap entry wajib lolos `RiskGuard`.
//!
//! Keputusan ada di [`EmaRiskLogic`] (murni, diuji tanpa engine). [`EmaRiskStrategy`] hanya
//! menerjemahkan keputusan itu menjadi order NautilusTrader.

use std::{
    cell::RefCell,
    collections::VecDeque,
    fmt::Debug,
    num::NonZeroUsize,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    StartupPosition,
    data::SIZE_PRECISION,
    db_writer::{self, DbEvent, DbWriter},
    metrics::Metrics,
    spot_stop::{self, SpotStopEvent, SpotStopHandle},
};
use bot_core::{
    brake::{self, EntryBrake, EntryBrakeState},
    config::{RiskConfig, StrategyConfig},
    features,
    position_state::{self, OpenPositionState},
    risk::{Decision, RiskGuard, RiskState},
};
use bot_db::{NewSignal, OrderUpsert};
use bot_notify::{Event, Notifier};
use nautilus_common::{actor::DataActor, timer::TimeEvent};
use nautilus_core::{DurationNanos, UnixNanos};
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
    identifiers::{ClientOrderId, InstrumentId, StrategyId, VenueOrderId},
    orders::Order,
    types::{Currency, Price, Quantity},
};
use nautilus_trading::{
    nautilus_strategy,
    strategy::{Strategy, StrategyConfig as NautilusStrategyConfig, StrategyCore},
};
use rust_decimal::prelude::ToPrimitive;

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
/// Interval cek file kill switch (dan retry tutup posisi) tanpa menunggu bar berikutnya.
pub const KILL_POLL_INTERVAL_NS: u64 = 5 * NANOS_PER_SEC;
const KILL_POLL_ALERT: &str = "kill_poll";
/// Bar historis yang dimuat saat start = `ema_slow` x pengali ini, agar EMA konvergen.
pub const WARMUP_BARS_MULTIPLIER: usize = 4;

/// Interval pengecekan ulang StopOrder aktif di bursa (kelipatan tick `kill_poll` 5 detik).
const SPOT_STOP_CHECK_TICKS: u8 = 6;
/// Jumlah bar terakhir yang disimpan untuk menghitung 17 fitur `compute_v2` (jurnal 2B.1).
const FEATURE_WINDOW_BARS: usize = 200;

fn side_str(side: OrderSide) -> &'static str {
    match side {
        OrderSide::Buy => "buy",
        _ => "sell",
    }
}

fn order_type_str(ot: OrderType) -> String {
    match ot {
        OrderType::Market => "market".into(),
        OrderType::StopMarket => "stop_market".into(),
        OrderType::Limit => "limit".into(),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

fn raw_symbol(instrument_id: InstrumentId) -> String {
    let s = instrument_id.symbol.as_str();
    s.strip_suffix("-SPOT").unwrap_or(s).to_string()
}

fn write_heartbeat(path: &std::path::Path, in_position: bool, killed: bool) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let body = format!("{secs} {} {}\n", u8::from(in_position), u8::from(killed));
    let Some(parent) = path.parent() else {
        return;
    };
    if !parent.as_os_str().is_empty() && std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = parent.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("heartbeat")
    ));
    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        log::warn!("gagal menulis heartbeat {}: {e}", path.display());
    }
}

/// Siklus hidup stop-loss setelah entry terisi. Keluar yang disengaja (`flatten`, exit, stop
/// terisi, posisi tertutup) selalu kembali ke `None` sebelum bursa membatalkan stop, sehingga
/// pembatalan itu tidak dianggap alarm.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StopState {
    #[default]
    None,
    /// Sudah dikirim lewat Nautilus (backtest), menunggu `OrderAccepted` sebelum `deadline_ns`.
    Submitted { id: ClientOrderId, deadline_ns: u64 },
    /// Terkonfirmasi aktif di Nautilus (backtest).
    Active(ClientOrderId),
    /// Sudah dikirim lewat `spot_stop` (`orderFilter: "StopOrder"`), menunggu polling aktif.
    SubmittedSpot { link_id: String, deadline_ns: u64 },
    /// Terkonfirmasi aktif di `/v5/order/realtime?orderFilter=StopOrder`.
    ActiveSpot {
        link_id: String,
        venue_order_id: String,
    },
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

    /// True bila `link_id` adalah stop spot yang ditunggu; status menjadi `ActiveSpot`.
    pub fn on_spot_confirmed(&mut self, link_id: &str, venue_order_id: &str) -> bool {
        if matches!(self, Self::SubmittedSpot { link_id: l, .. } if l == link_id) {
            *self = Self::ActiveSpot {
                link_id: link_id.to_string(),
                venue_order_id: venue_order_id.to_string(),
            };
            return true;
        }
        false
    }

    pub fn is_submitted(&self) -> bool {
        matches!(self, Self::Submitted { .. } | Self::SubmittedSpot { .. })
    }

    pub fn is_tracking(&self, id: &ClientOrderId) -> bool {
        let raw = id.as_str();
        match self {
            Self::None => false,
            Self::Submitted { id: s, .. } | Self::Active(s) => s == id,
            Self::SubmittedSpot { link_id, .. } => link_id == raw,
            Self::ActiveSpot {
                link_id,
                venue_order_id,
            } => (!link_id.is_empty() && link_id == raw) || venue_order_id == raw,
        }
    }

    pub fn is_tracking_fill(
        &self,
        client_order_id: &ClientOrderId,
        venue_order_id: &VenueOrderId,
    ) -> bool {
        let v_raw = venue_order_id.as_str();
        let c_raw = client_order_id.as_str();
        match self {
            Self::None => false,
            Self::Submitted { id, .. } | Self::Active(id) => id == client_order_id,
            Self::SubmittedSpot { link_id, .. } => link_id == c_raw,
            Self::ActiveSpot {
                link_id,
                venue_order_id: tracked_v,
            } => (!link_id.is_empty() && link_id == c_raw) || tracked_v == v_raw,
        }
    }

    pub fn is_tracking_spot(&self, venue_order_id: &str, link_id: &str) -> bool {
        match self {
            Self::SubmittedSpot { link_id: l, .. } => !link_id.is_empty() && l == link_id,
            Self::ActiveSpot {
                link_id: l,
                venue_order_id: v,
            } => (!v.is_empty() && v == venue_order_id) || (!link_id.is_empty() && l == link_id),
            _ => false,
        }
    }

    /// Kembalikan `(venue_order_id, link_id)` bila stop saat ini dikelola `spot_stop`.
    pub fn spot_ids(&self) -> Option<(Option<String>, Option<String>)> {
        match self {
            Self::SubmittedSpot { link_id, .. } => {
                Some((None, (!link_id.is_empty()).then(|| link_id.clone())))
            }
            Self::ActiveSpot {
                link_id,
                venue_order_id,
            } => Some((
                (!venue_order_id.is_empty()).then(|| venue_order_id.clone()),
                (!link_id.is_empty()).then(|| link_id.clone()),
            )),
            _ => None,
        }
    }

    /// True bila waktu sudah melewati `deadline_ns`, stop belum terkonfirmasi, dan posisi terbuka.
    pub fn timed_out(&self, now_ns: u64, in_position: bool) -> bool {
        in_position
            && matches!(
                self,
                Self::Submitted { deadline_ns, .. } | Self::SubmittedSpot { deadline_ns, .. }
                if now_ns >= *deadline_ns
            )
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

fn bar_index(bar_ts_ns: u64) -> u64 {
    bar_ts_ns / (BAR_SECS * NANOS_PER_SEC)
}

fn net_equity_value(gross_equity: f64, accrued_sell_tax: f64) -> f64 {
    if gross_equity.is_finite() && accrued_sell_tax.is_finite() {
        (gross_equity - accrued_sell_tax).max(0.0)
    } else {
        f64::NAN
    }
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
    loaded_sell_tax: f64,
    pending_sell_tax: f64,
    brake: Option<EntryBrake>,
    brake_loaded: bool,
    fast: ExponentialMovingAverage,
    slow: ExponentialMovingAverage,
    prev_fast_above: Option<bool>,
    day: Option<u64>,
    /// `ts_event` bar terakhir yang masuk ke EMA (warmup atau live); bar lama/duplikat dilewati.
    last_bar_ts: Option<u64>,
}

impl EmaRiskLogic {
    pub fn new(risk: RiskConfig, cfg: StrategyConfig) -> Self {
        let brake = cfg.brake_enabled.then(|| EntryBrake::new(cfg.brake));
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
            loaded_sell_tax: 0.0,
            pending_sell_tax: 0.0,
            brake,
            brake_loaded: false,
            prev_fast_above: None,
            day: None,
            last_bar_ts: None,
        }
    }

    /// Isi EMA dari bar historis tanpa menyentuh `RiskGuard`, file state, atau order.
    /// Bar yang tidak lebih baru dari bar terakhir yang sudah masuk dilewati.
    pub fn warm_up_bar(&mut self, close: f64, bar_ts: u64) {
        if !close.is_finite() || self.is_seen_bar(bar_ts) {
            return;
        }
        self.last_bar_ts = Some(bar_ts);
        self.fast.update_raw(close);
        self.slow.update_raw(close);
        if self.fast.initialized() && self.slow.initialized() {
            self.prev_fast_above = Some(self.fast.value() > self.slow.value());
        }
    }

    /// True bila bar ini tidak lebih baru dari bar terakhir yang sudah diproses.
    pub fn is_seen_bar(&self, bar_ts: u64) -> bool {
        self.last_bar_ts.is_some_and(|t| bar_ts <= t)
    }

    /// `(fast, slow)` bila kedua EMA sudah terinisialisasi.
    pub fn ema_values(&self) -> Option<(f64, f64)> {
        (self.fast.initialized() && self.slow.initialized())
            .then(|| (self.fast.value(), self.slow.value()))
    }

    /// Baca ulang file state dan kembalikan apakah bot sedang killed. Dipanggil timer 5 detik.
    pub fn poll_kill_switch(&mut self) -> bool {
        if self.state_path.is_some() {
            self.check_saved_state();
        }
        self.is_killed()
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
                    && (state.bot_capital.is_some() == state.account_baseline.is_some())
                    && (state.daily_utc_day.is_some() == state.daily_start_equity.is_some())
                    && state
                        .daily_start_equity
                        .is_none_or(|d| d.is_finite() && d > 0.0)
                    && state.accrued_sell_tax.is_finite()
                    && state.accrued_sell_tax >= 0.0;
                if !valid {
                    log::error!(
                        "state risiko di {} memuat nilai tidak valid; trading dihentikan",
                        path.display()
                    );
                    self.trip_disk_fail_closed();
                    return None;
                }
                self.loaded_sell_tax = state.accrued_sell_tax;
                // Kill dari bot-web sebelum bar pertama: belum ada ekuitas/baseline/modal tercatat.
                if state.killed
                    && state.start_equity == 0.0
                    && state.account_baseline.is_none()
                    && state.bot_capital.is_none()
                {
                    self.trip_disk_fail_closed();
                    return Some(Some(state));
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

    fn load_brake_once(&mut self) -> bool {
        if self.brake_loaded || self.brake.is_none() {
            return true;
        }
        self.brake_loaded = true;
        let Some(ref state_path) = self.state_path else {
            return true;
        };
        let brake_path = brake::companion_path(state_path);
        match EntryBrakeState::load(&brake_path) {
            Ok(Some(state)) => {
                if state.exits.iter().any(|e| !e.return_pct.is_finite()) {
                    log::error!(
                        "state rem entry di {} memuat nilai tidak valid; trading dihentikan",
                        brake_path.display()
                    );
                    self.trip_disk_fail_closed();
                    return false;
                }
                if let Some(b) = &mut self.brake {
                    *b = EntryBrake::restore(self.cfg.brake, state);
                }
                true
            }
            Ok(None) => true,
            Err(e) => {
                log::error!("{e}; trading dihentikan");
                self.trip_disk_fail_closed();
                false
            }
        }
    }

    fn init_guard(
        &mut self,
        net_equity: f64,
        saved_state: Option<RiskState>,
        utc_day: u64,
    ) -> RiskGuard {
        let pending = std::mem::take(&mut self.pending_sell_tax);
        let mut g = match saved_state {
            Some(mut s) => {
                s.accrued_sell_tax += pending;
                RiskGuard::restore_on_day(self.risk, s, net_equity, utc_day)
            }
            None => {
                let mut g = RiskGuard::new(self.risk, net_equity);
                g.new_day_on(utc_day, net_equity);
                if pending > 0.0 {
                    let mut s = g.state();
                    s.accrued_sell_tax = pending;
                    g = RiskGuard::restore_on_day(self.risk, s, net_equity, utc_day);
                }
                g
            }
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

    pub fn record_sell_tax(&mut self, sell_notional: f64) -> f64 {
        let tax = if let Some(guard) = self.guard.as_mut() {
            guard.record_sell_tax(sell_notional)
        } else if self.risk.sell_tax_rate > 0.0 && sell_notional.is_finite() && sell_notional > 0.0
        {
            let t = sell_notional * self.risk.sell_tax_rate;
            self.pending_sell_tax += t;
            t
        } else {
            0.0
        };
        if tax > 0.0 {
            self.persist();
        }
        tax
    }

    pub fn accrued_sell_tax(&self) -> f64 {
        match &self.guard {
            Some(g) => g.accrued_sell_tax(),
            None => self.loaded_sell_tax + self.pending_sell_tax,
        }
    }

    pub fn record_trade_exit(
        &mut self,
        bar_ts_ns: u64,
        is_stop: bool,
        equity_before: f64,
        equity_after: f64,
    ) {
        if !self.load_brake_once() {
            return;
        }
        let Some(brake) = self.brake.as_mut() else {
            return;
        };
        brake.record_exit(bar_index(bar_ts_ns), is_stop, equity_before, equity_after);
        let state = brake.state();
        if let Some(ref state_path) = self.state_path
            && !self.state_write_blocked
        {
            let brake_path = brake::companion_path(state_path);
            if let Err(e) = state.save(&brake_path) {
                log::error!("{e}; trading dihentikan");
                self.trip_disk_fail_closed();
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

    pub fn has_state_file(&self) -> bool {
        self.state_path.is_some()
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
        self.last_bar_ts = Some(bar_ts_ns);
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
        if !self.load_brake_once() {
            return if in_position {
                Action::Flatten
            } else {
                Action::Hold
            };
        }
        let equity = self.effective_equity(account_equity, saved_state);
        match equity {
            Some(eq) => {
                let net_eq = match &self.guard {
                    Some(guard) => guard.net_equity(eq),
                    None => {
                        let accrued =
                            saved_state.map_or(0.0, |s| s.accrued_sell_tax) + self.pending_sell_tax;
                        net_equity_value(eq, accrued)
                    }
                };
                let day = utc_day(bar_ts_ns);
                if self.guard.is_none() {
                    self.guard = Some(self.init_guard(net_eq, saved_state, day));
                }
                if let Some(guard) = self.guard.as_mut() {
                    guard.set_open_positions(u32::from(in_position));
                    if self.day.is_some_and(|d| d != day) {
                        guard.new_day_on(day, net_eq);
                    }
                    self.day = Some(day);
                    guard.update_equity(net_eq);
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
                if let Some(brake) = &self.brake
                    && let Err(why) = brake.check_entry(bar_index(bar_ts_ns))
                {
                    return Action::Rejected(why);
                }
                let (Some(guard), Some(eq)) = (self.guard.as_mut(), equity) else {
                    return Action::Rejected(self.capital_rejection_reason());
                };
                let net_eq = guard.net_equity(eq);
                let stop = stop_price(close, self.cfg.stop_loss_pct);
                let max_age = self.cfg.max_data_age_intervals * BAR_SECS;
                let age = data_age_secs(bar_ts_ns, now_ns);
                match guard.check_entry(net_eq, close, stop, age, max_age) {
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
    /// PnL bersih (setelah biaya dan pajak jual) per posisi yang sudah ditutup.
    pub trade_pnls: Vec<f64>,
    pub fees: f64,
    pub total_sell_tax: f64,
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
    spot_stop: Option<SpotStopHandle>,
    spot_stop_check_ticks: u8,
    recovered_position: Option<OpenPositionState>,
    startup_blocked: Option<&'static str>,
    tracked_position: Option<OpenPositionState>,
    /// Offset posisi sintetis akibat menutup posisi Spot pulihan yang tidak dilaporkan Nautilus
    /// saat start (sell tanpa buy membuat `portfolio.net_position` negatif). Selama `> 0`, strategi
    /// tidak pernah memanggil `close_all_positions()` agar tidak membeli balik posisi short palsu.
    synthetic_short_offset: f64,
    open_entry_equity: Option<f64>,
    last_exit_was_stop: bool,
    last_exit_px: Option<f64>,
    close_retries: u8,
    historical_warmup: bool,
    kill_poll: bool,
    /// Penutupan karena kill switch belum tuntas; timer 5 detik mengulang sampai posisi flat.
    pending_flatten_retry: bool,
    kill_poll_armed: bool,
    journal: Rc<RefCell<Journal>>,
    metrics: Arc<Metrics>,
    notifier: Notifier,
    db_writer: DbWriter,
    heartbeat_path: Option<PathBuf>,
    ohlcv_window: VecDeque<(f64, f64, f64, f64, f64)>,
    open_pos_fees: f64,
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
            spot_stop: None,
            spot_stop_check_ticks: 0,
            recovered_position: None,
            startup_blocked: None,
            tracked_position: None,
            synthetic_short_offset: 0.0,
            open_entry_equity: None,
            last_exit_was_stop: false,
            last_exit_px: None,
            close_retries: 0,
            historical_warmup: false,
            kill_poll: false,
            pending_flatten_retry: false,
            kill_poll_armed: false,
            journal,
            metrics: Arc::default(),
            notifier: Notifier::disabled(),
            db_writer: DbWriter::disabled(),
            heartbeat_path: None,
            ohlcv_window: VecDeque::with_capacity(FEATURE_WINDOW_BARS),
            open_pos_fees: 0.0,
            mode: String::new(),
            was_killed: false,
        }
    }

    /// Penulis PostgreSQL non-blocking untuk order, posisi, dan jurnal sinyal (2B.1).
    pub fn with_db_writer(mut self, db_writer: DbWriter) -> Self {
        self.db_writer = db_writer;
        self
    }

    /// Path file detak terpisah (bukan file state risiko) untuk pengawas 2B.3.
    pub fn with_heartbeat_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.heartbeat_path = Some(path.into());
        self
    }

    fn push_ohlcv(&mut self, bar: &Bar) {
        if self.ohlcv_window.len() >= FEATURE_WINDOW_BARS {
            self.ohlcv_window.pop_front();
        }
        self.ohlcv_window.push_back((
            bar.open.as_f64(),
            bar.high.as_f64(),
            bar.low.as_f64(),
            bar.close.as_f64(),
            bar.volume.as_f64(),
        ));
    }

    fn record_signal_db(
        &self,
        bar_ts_ns: u64,
        price: f64,
        stop_price: Option<f64>,
        qty: Option<f64>,
        accepted: bool,
        reason: Option<&str>,
    ) {
        if !self.db_writer.is_enabled() {
            return;
        }
        let n = self.ohlcv_window.len();
        let mut o = Vec::with_capacity(n);
        let mut h = Vec::with_capacity(n);
        let mut l = Vec::with_capacity(n);
        let mut c = Vec::with_capacity(n);
        let mut v = Vec::with_capacity(n);
        for &(bo, bh, bl, bc, bv) in &self.ohlcv_window {
            o.push(bo);
            h.push(bh);
            l.push(bl);
            c.push(bc);
            v.push(bv);
        }
        let rows = if n > 0 {
            features::compute_v2(&o, &h, &l, &c, &v)
        } else {
            Vec::new()
        };
        let features_json = db_writer::features_to_json(rows.last());
        self.db_writer.send(DbEvent::Signal(NewSignal {
            symbol: raw_symbol(self.instrument_id),
            mode: self.mode.clone(),
            bar_ts_ms: (bar_ts_ns / 1_000_000) as i64,
            price,
            stop_price,
            qty,
            accepted,
            reason: reason.map(str::to_string),
            features_json,
        }));
    }

    #[allow(clippy::too_many_arguments)]
    fn record_order_db(
        &self,
        client_order_id: &str,
        venue_order_id: Option<&str>,
        side: &str,
        order_type: &str,
        qty: f64,
        price: Option<f64>,
        status: &str,
    ) {
        if !self.db_writer.is_enabled() {
            return;
        }
        self.db_writer.send(DbEvent::Order(OrderUpsert {
            client_order_id: client_order_id.to_string(),
            venue_order_id: venue_order_id.map(str::to_string),
            symbol: raw_symbol(self.instrument_id),
            side: side.to_string(),
            order_type: order_type.to_string(),
            qty,
            price,
            status: status.to_string(),
            mode: self.mode.clone(),
        }));
    }

    fn record_order_status_only(&self, id: &ClientOrderId, status: &str) {
        if !self.db_writer.is_enabled() {
            return;
        }
        let (side, ot, qty, price) =
            self.cache()
                .order(id)
                .map_or(("sell", "market".to_string(), 0.0, None), |o| {
                    (
                        side_str(o.order_side()),
                        order_type_str(o.order_type()),
                        o.quantity().as_f64(),
                        o.price().or(o.trigger_price()).map(|p| p.as_f64()),
                    )
                });
        self.record_order_db(id.as_str(), None, side, &ot, qty, price, status);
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

    /// Muat bar historis saat start untuk memanaskan EMA (demo/live). Backtest tanpa ini.
    pub fn with_historical_warmup(mut self, enabled: bool) -> Self {
        self.historical_warmup = enabled;
        self
    }

    /// Aktifkan timer 5 detik untuk kill switch dan retry tutup posisi (butuh file state).
    /// Bawaan mati: timer menyisipkan event di antara bar sehingga mengubah urutan latensi
    /// order pada backtest.
    pub fn with_kill_poll(mut self, enabled: bool) -> Self {
        self.kill_poll = enabled;
        self
    }

    /// Gunakan pekerja REST `orderFilter: "StopOrder"` untuk stop-loss spot (demo/live).
    /// Backtest membiarkan `None` sehingga tetap memakai `StopMarket` bursa simulasi Nautilus.
    pub fn with_spot_stop(mut self, handle: SpotStopHandle) -> Self {
        self.spot_stop = Some(handle);
        self.sync_recovered_spot_stop();
        self
    }

    fn sync_recovered_spot_stop(&mut self) {
        if self.spot_stop.is_none() {
            return;
        }
        if let Some(id) = self
            .recovered_position
            .as_ref()
            .and_then(|p| p.stop_order_id.as_deref())
            .filter(|id| !id.trim().is_empty())
        {
            self.stop_state = StopState::ActiveSpot {
                link_id: String::new(),
                venue_order_id: id.trim().to_string(),
            };
        }
    }

    /// Terapkan hasil rekonsiliasi startup (2A.2) sebelum `LiveNode::run()`.
    pub fn with_startup_position(mut self, pos: StartupPosition) -> Self {
        match pos {
            StartupPosition::Flat => {
                self.recovered_position = None;
                self.startup_blocked = None;
            }
            StartupPosition::Recovered(p) => {
                self.tracked_position = Some(p.clone());
                self.recovered_position = Some(p);
                self.startup_blocked = None;
                self.sync_recovered_spot_stop();
            }
            StartupPosition::Blocked(reason) => {
                self.recovered_position = None;
                self.startup_blocked = Some(reason);
            }
        }
        self
    }

    fn portfolio_net_qty(&self) -> f64 {
        self.portfolio()
            .net_position(&self.instrument_id)
            .to_f64()
            .unwrap_or(0.0)
    }

    /// Nautilus Spot Demo tidak selalu melaporkan posisi Spot saat start; saat posisi pulihan
    /// ditutup lewat jual market/stop, portfolio netting Nautilus menjadi short sintetis (`< 0`).
    /// Strategi ini long-only, sehingga posisi aktif berarti ada posisi pulihan, ada posisi
    /// terlacak pasca-pulihan, atau posisi bersih efektif positif.
    fn is_flat(&self) -> bool {
        if self.recovered_position.is_some() {
            return false;
        }
        if self.synthetic_short_offset > 0.0 {
            return self.tracked_position.is_none()
                && (self.portfolio_net_qty() + self.synthetic_short_offset) < MIN_QTY;
        }
        self.portfolio().is_net_flat(&self.instrument_id)
    }

    fn request_warmup_bars(&mut self) {
        let limit = self.logic.cfg.ema_slow * WARMUP_BARS_MULTIPLIER;
        let Some(count) = NonZeroUsize::new(limit) else {
            return;
        };
        let now = self.clock().timestamp_ns().as_u64();
        let span = (limit as u64 + 2) * BAR_SECS * NANOS_PER_SEC;
        let start = UnixNanos::from(now.saturating_sub(span)).into();
        if let Err(e) = self.request_bars(self.bar_type, Some(start), None, Some(count), None, None)
        {
            log::warn!("gagal meminta bar historis untuk warmup EMA: {e}");
        }
    }

    /// Order jual market yang masih terbuka atau sedang dikirim (penutupan posisi).
    fn has_pending_sell(&self) -> bool {
        let sid = StrategyId::from(STRATEGY_ID);
        let cache = self.cache();
        let id = Some(&self.instrument_id);
        let is_close = |o: nautilus_model::orders::OrderAny| o.order_type() == OrderType::Market;
        cache
            .orders_open(None, id, Some(&sid), None, Some(OrderSide::Sell))
            .into_iter()
            .any(is_close)
            || cache
                .orders_inflight(None, id, Some(&sid), None, Some(OrderSide::Sell))
                .into_iter()
                .any(is_close)
    }

    fn cancel_kill_poll(&mut self) {
        if std::mem::take(&mut self.kill_poll_armed) && self.clock().timer_exists(KILL_POLL_ALERT) {
            self.clock().cancel_timer(KILL_POLL_ALERT);
        }
    }

    /// Cek kill switch tiap 5 detik: tutup posisi segera (sekali) dan ulangi bila gagal.
    fn kill_poll(&mut self) {
        self.drain_spot_stop_events();
        let in_position = !self.is_flat();
        if let Some(handle) = self.spot_stop.clone()
            && in_position
            && let StopState::ActiveSpot {
                link_id,
                venue_order_id,
            } = &self.stop_state
        {
            self.spot_stop_check_ticks = self.spot_stop_check_ticks.saturating_add(1);
            if self.spot_stop_check_ticks >= SPOT_STOP_CHECK_TICKS {
                self.spot_stop_check_ticks = 0;
                let expected_qty = self
                    .tracked_position
                    .as_ref()
                    .or(self.recovered_position.as_ref())
                    .map_or(0.0, |p| p.qty);
                handle.check_active(venue_order_id.clone(), link_id.clone(), expected_qty);
            }
        } else {
            self.spot_stop_check_ticks = 0;
        }
        let killed = self.logic.poll_kill_switch();
        if let Some(hb) = self.heartbeat_path.clone() {
            write_heartbeat(&hb, in_position, killed);
        }
        if killed && !self.was_killed {
            self.was_killed = true;
            self.journal.borrow_mut().killed = true;
            self.notifier.send(Event::KillSwitch {
                source: "engine".into(),
                reason: "kill switch aktif (RiskGuard atau file state)".into(),
            });
        }
        if !killed && !self.pending_flatten_retry {
            return;
        }
        if self.is_flat() {
            self.pending_flatten_retry = false;
        } else if !self.has_pending_sell() {
            self.pending_flatten_retry = true;
            if let Err(e) = self.flatten() {
                log::error!("gagal menutup posisi: {e}");
                self.note_error("tutup posisi", &e.to_string());
            }
        }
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
                self.open_entry_equity = None;
            }
            FailResponse::GiveUp => {
                self.pending_flatten_retry = true;
                log::error!(
                    "order jual {id} gagal ({reason}); batas percobaan langsung habis, menunggu retry timer"
                );
                self.note_error(
                    "order jual",
                    &format!("gagal ({reason}); menunggu retry timer"),
                );
            }
            FailResponse::Flatten => {
                self.close_retries += 1;
                self.pending_flatten_retry = true;
                log::error!("order jual {id} gagal ({reason}); posisi ditutup");
                self.note_error("order jual", &format!("gagal ({reason}); posisi ditutup"));
                if let Err(e) = self.flatten() {
                    log::error!("gagal menutup posisi: {e}");
                    self.note_error("tutup posisi", &e.to_string());
                }
            }
        }
    }

    /// Lepas pelacakan stop dan batalkan timer konfirmasi (tidak membatalkan stop di bursa).
    fn clear_stop(&mut self) {
        // Timer hanya hidup selama `Submitted`/`SubmittedSpot`; selain itu tidak perlu menyentuh clock.
        if self.stop_state.is_submitted() {
            self.clock().cancel_timer(STOP_CONFIRM_ALERT);
        }
        self.stop_state = StopState::None;
        self.spot_stop_check_ticks = 0;
    }

    fn cancel_spot_stop_if_active(&mut self) {
        if let Some(handle) = &self.spot_stop
            && let Some((venue_id, link_id)) = self.stop_state.spot_ids()
        {
            handle.cancel_stop(venue_id, link_id);
        }
    }

    fn drain_spot_stop_events(&mut self) {
        let Some(handle) = self.spot_stop.clone() else {
            return;
        };
        for ev in handle.drain_events() {
            match ev {
                SpotStopEvent::Confirmed {
                    link_id,
                    venue_order_id,
                } => {
                    if self.stop_state.on_spot_confirmed(&link_id, &venue_order_id) {
                        self.clock().cancel_timer(STOP_CONFIRM_ALERT);
                        let (qty, trigger) = self
                            .tracked_position
                            .as_ref()
                            .map_or((0.0, None), |p| (p.qty, Some(p.stop_price)));
                        self.record_order_db(
                            &link_id,
                            Some(&venue_order_id),
                            "sell",
                            "stop_market",
                            qty,
                            trigger,
                            "accepted",
                        );
                        let updated = self.tracked_position.as_mut().map(|pos| {
                            pos.stop_order_id = Some(venue_order_id);
                            pos.clone()
                        });
                        if let Some(pos) = updated {
                            self.save_position_state(&pos);
                        }
                    }
                }
                SpotStopEvent::Failed { link_id, reason } => {
                    if matches!(&self.stop_state, StopState::SubmittedSpot { link_id: l, .. } if l == &link_id)
                    {
                        self.record_order_db(
                            &link_id,
                            None,
                            "sell",
                            "stop_market",
                            0.0,
                            None,
                            "rejected",
                        );
                        self.stop_guard_tripped(&format!("gagal dipasang: {reason}"));
                    }
                }
                SpotStopEvent::Lost {
                    venue_order_id,
                    link_id,
                    reason,
                } => {
                    if !self.is_flat()
                        && self.stop_state.is_tracking_spot(&venue_order_id, &link_id)
                    {
                        self.record_order_db(
                            &link_id,
                            Some(&venue_order_id),
                            "sell",
                            "stop_market",
                            0.0,
                            None,
                            "canceled",
                        );
                        self.stop_guard_tripped(&format!(
                            "stop {venue_order_id} ({link_id}) hilang: {reason}"
                        ));
                    }
                }
                SpotStopEvent::CancelFailed {
                    venue_order_id,
                    link_id,
                    reason,
                } => {
                    let msg = format!(
                        "pembatalan stop (venue={venue_order_id:?}, link={link_id:?}) gagal: {reason}"
                    );
                    log::error!("stop-loss: {msg}");
                    self.note_error("stop-loss", &msg);
                }
            }
        }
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
        let in_position = !self.is_flat();
        if self.stop_state.lost(id, in_position) {
            self.stop_guard_tripped(&format!("stop {id} {how} saat posisi terbuka"));
        }
    }

    fn exit_bar_ts_ns(&self) -> u64 {
        let now = self.clock().timestamp_ns().as_u64();
        if now > 0 {
            now
        } else {
            self.logic.last_bar_ts.unwrap_or(0)
        }
    }

    fn save_position_state(&mut self, pos: &OpenPositionState) -> bool {
        let Some(ref state_path) = self.logic.state_path else {
            return true;
        };
        let pos_path = position_state::companion_path(state_path);
        if let Err(e) = pos.save(&pos_path) {
            log::error!(
                "gagal menyimpan posisi terbuka {}: {e}; trading dihentikan",
                pos_path.display()
            );
            self.note_error("state posisi", &format!("gagal menyimpan: {e}"));
            self.logic.trip_disk_fail_closed();
            if let Err(fe) = self.flatten() {
                log::error!("gagal menutup posisi: {fe}");
                self.note_error("tutup posisi", &fe.to_string());
            }
            return false;
        }
        true
    }

    fn clear_position_state(&mut self) {
        let Some(ref state_path) = self.logic.state_path else {
            return;
        };
        let pos_path = position_state::companion_path(state_path);
        if let Err(e) = OpenPositionState::clear(&pos_path) {
            log::error!(
                "gagal menghapus posisi terbuka {}: {e}; trading dihentikan",
                pos_path.display()
            );
            self.note_error("state posisi", &format!("gagal menghapus: {e}"));
            self.logic.trip_disk_fail_closed();
        }
    }

    fn record_close_effects(&mut self, exit_px: Option<f64>) {
        self.tracked_position = None;
        let realized_pnl = self.journal.borrow().open_cash;
        let total_fees = std::mem::take(&mut self.open_pos_fees);
        self.journal.borrow_mut().record_close();
        if self.db_writer.is_enabled() {
            self.db_writer.send(DbEvent::PositionClose {
                symbol: raw_symbol(self.instrument_id),
                mode: self.mode.clone(),
                exit_price: exit_px,
                realized_pnl,
                total_fees,
            });
        }
        let is_stop = std::mem::take(&mut self.last_exit_was_stop);
        let equity_after = exit_px
            .and_then(|px| self.equity(px))
            .map_or(f64::NAN, |gross| {
                net_equity_value(gross, self.logic.accrued_sell_tax())
            });
        let equity_before = self.open_entry_equity.take().unwrap_or(equity_after);
        let ts = self.exit_bar_ts_ns();
        self.logic
            .record_trade_exit(ts, is_stop, equity_before, equity_after);
    }

    fn submit_manual_sell(&mut self, qty: f64) -> anyhow::Result<()> {
        if self.has_pending_sell() {
            return Ok(());
        }
        let Some(q) = round_qty_down(qty, SIZE_PRECISION, MIN_QTY) else {
            log::warn!("qty jual {qty} di bawah minimum; posisi dibersihkan");
            self.recovered_position = None;
            self.tracked_position = None;
            self.pending_flatten_retry = false;
            self.clear_position_state();
            return Ok(());
        };
        let order = self.order().market(
            self.instrument_id,
            OrderSide::Sell,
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

    fn flatten(&mut self) -> anyhow::Result<()> {
        if self.startup_blocked.is_some() {
            log::warn!("startup terblokir: menolak penjualan saldo tidak tercatat");
            return Ok(());
        }
        self.pending_stop = None;
        self.cancel_spot_stop_if_active();
        self.clear_stop();
        self.cancel_all_orders(self.instrument_id, None, None, true, None)?;
        if let Some(pos) = self.recovered_position.clone() {
            return self.submit_manual_sell(pos.qty);
        }
        if self.synthetic_short_offset > 0.0 {
            let qty = self
                .tracked_position
                .as_ref()
                .map(|p| p.qty)
                .unwrap_or_else(|| {
                    (self.portfolio_net_qty() + self.synthetic_short_offset).max(0.0)
                });
            if qty < MIN_QTY {
                return Ok(());
            }
            return self.submit_manual_sell(qty);
        }
        if self.portfolio().is_net_flat(&self.instrument_id) {
            return Ok(());
        }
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
        let is_buy = event.order_side == OrderSide::Buy;
        let sell_tax = if is_buy {
            0.0
        } else {
            self.logic.record_sell_tax(qty * px)
        };
        {
            let mut j = self.journal.borrow_mut();
            j.record_fill(is_buy, qty, px, fee);
            if sell_tax > 0.0 {
                j.total_sell_tax += sell_tax;
                j.open_cash -= sell_tax;
            }
        }
        self.notify_order(event.order_side, qty, Some(px), "terisi");
        self.open_pos_fees += fee;
        self.record_order_db(
            event.client_order_id.as_str(),
            Some(event.venue_order_id.as_str()),
            side_str(event.order_side),
            &order_type_str(event.order_type),
            qty,
            Some(px),
            "filled",
        );
        if is_buy && self.db_writer.is_enabled() {
            self.db_writer.send(DbEvent::PositionOpen {
                symbol: raw_symbol(self.instrument_id),
                side: "buy".into(),
                qty,
                entry_price: px,
                stop_price: self.pending_stop,
                fees: fee,
                mode: self.mode.clone(),
            });
        }
        let is_stop_fill = event.order_type == OrderType::StopMarket
            || self
                .stop_state
                .is_tracking_fill(&event.client_order_id, &event.venue_order_id)
            || spot_stop::is_spot_stop_link_id(event.client_order_id.as_str());
        if event.order_side == OrderSide::Sell && is_stop_fill {
            self.journal.borrow_mut().stop_fills += 1;
            self.last_exit_was_stop = true;
            self.clear_stop();
        }
        if event.order_side == OrderSide::Sell {
            self.last_exit_px = Some(px);
            if self.recovered_position.is_some() {
                let finished = if let Some(ref mut pos) = self.recovered_position {
                    pos.qty -= qty;
                    pos.qty < MIN_QTY
                } else {
                    false
                };
                if finished {
                    let net_pos = self.portfolio_net_qty();
                    if net_pos < 0.0 {
                        self.synthetic_short_offset = -net_pos;
                    }
                    self.recovered_position = None;
                    self.pending_flatten_retry = false;
                    self.clear_stop();
                    self.clear_position_state();
                    let exit_px = self.last_exit_px.take();
                    self.record_close_effects(exit_px);
                }
            } else if self.synthetic_short_offset > 0.0 {
                let finished = if let Some(ref mut pos) = self.tracked_position {
                    pos.qty -= qty;
                    pos.qty < MIN_QTY
                } else {
                    (self.portfolio_net_qty() + self.synthetic_short_offset) < MIN_QTY
                };
                if finished {
                    let net_pos = self.portfolio_net_qty();
                    self.synthetic_short_offset = (-net_pos).max(0.0);
                    self.pending_flatten_retry = false;
                    self.clear_stop();
                    self.clear_position_state();
                    let exit_px = self.last_exit_px.take();
                    self.record_close_effects(exit_px);
                }
            }
            return;
        }
        if event.order_side != OrderSide::Buy {
            return;
        }
        self.last_exit_was_stop = false;
        if self.open_entry_equity.is_none() {
            self.open_entry_equity = self
                .equity(px)
                .map(|g| net_equity_value(g, self.logic.accrued_sell_tax()));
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
        if let Some(handle) = self.spot_stop.clone() {
            let link_id = spot_stop::next_spot_stop_link_id();
            // Status dan timer disiapkan sebelum kirim agar timeout tetap terjaga bila worker lambat.
            self.clear_stop();
            let deadline_ns = self.clock().timestamp_ns().as_u64() + STOP_CONFIRM_TIMEOUT_NS;
            self.stop_state = StopState::SubmittedSpot {
                link_id: link_id.clone(),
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
            let pos = OpenPositionState {
                qty: stop_qty,
                entry_price: px,
                stop_price: stop,
                stop_order_id: Some(link_id.clone()),
            };
            self.tracked_position = Some(pos.clone());
            if !self.save_position_state(&pos) {
                return;
            }
            if let Err(e) = handle.place_stop(&link_id, stop_qty, stop) {
                self.stop_guard_tripped(&format!("gagal mengantrekan: {e}"));
            } else {
                self.record_order_db(
                    &link_id,
                    None,
                    "sell",
                    "stop_market",
                    stop_qty,
                    Some(stop),
                    "submitted",
                );
            }
            return;
        }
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
        let pos = OpenPositionState {
            qty: stop_qty,
            entry_price: px,
            stop_price: stop,
            stop_order_id: Some(order.client_order_id().to_string()),
        };
        self.tracked_position = Some(pos.clone());
        if !self.save_position_state(&pos) {
            return;
        }
        if let Err(e) = self.submit_order(order, None, None, None) {
            // Posisi tanpa stop tidak boleh dibiarkan: tutup segera.
            self.stop_guard_tripped(&format!("gagal dipasang: {e}"));
        }
    }

    fn on_order_accepted(&mut self, event: OrderAccepted) {
        self.record_order_db(
            event.client_order_id.as_str(),
            Some(event.venue_order_id.as_str()),
            self.cache()
                .order(&event.client_order_id)
                .map_or("sell", |o| side_str(o.order_side())),
            &self
                .cache()
                .order(&event.client_order_id)
                .map_or_else(|| "market".into(), |o| order_type_str(o.order_type())),
            self.cache()
                .order(&event.client_order_id)
                .map_or(0.0, |o| o.quantity().as_f64()),
            self.cache()
                .order(&event.client_order_id)
                .and_then(|o| o.price().or(o.trigger_price()).map(|p| p.as_f64())),
            "accepted",
        );
        if self.stop_state.on_accepted(&event.client_order_id) {
            self.clock().cancel_timer(STOP_CONFIRM_ALERT);
            let updated = self.tracked_position.as_mut().map(|pos| {
                pos.stop_order_id = Some(event.venue_order_id.to_string());
                pos.clone()
            });
            if let Some(pos) = updated {
                self.save_position_state(&pos);
            }
        }
    }

    fn on_order_canceled(&mut self, event: &OrderCanceled) {
        self.record_order_status_only(&event.client_order_id, "canceled");
        self.stop_lost(&event.client_order_id, "dibatalkan");
    }

    fn on_order_expired(&mut self, event: OrderExpired) {
        self.record_order_status_only(&event.client_order_id, "expired");
        self.stop_lost(&event.client_order_id, "kedaluwarsa");
    }

    fn on_position_closed(&mut self, _event: PositionClosed) {
        if self.recovered_position.is_some()
            || self.synthetic_short_offset > 0.0
            || self.last_exit_px.is_none()
        {
            return;
        }
        self.pending_flatten_retry = false;
        self.clear_stop();
        self.clear_position_state();
        let px = self.last_exit_px.take();
        self.record_close_effects(px);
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
            let ot = self
                .cache()
                .order(&event.client_order_id)
                .map_or_else(|| "market".into(), |o| order_type_str(o.order_type()));
            self.record_order_db(
                event.client_order_id.as_str(),
                None,
                side_str(side),
                &ot,
                qty,
                price,
                "submitted",
            );
        }
    }

    fn on_order_rejected(&mut self, event: OrderRejected) {
        self.record_order_status_only(&event.client_order_id, "rejected");
        self.note_error("order", &format!("ditolak bursa: {}", event.reason));
        self.on_order_failed(event.client_order_id, event.reason.as_str());
    }

    fn on_order_denied(&mut self, event: OrderDenied) {
        self.record_order_status_only(&event.client_order_id, "denied");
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
        if self.historical_warmup {
            self.request_warmup_bars();
        }
        self.subscribe_bars(self.bar_type, None, None);
        if self.kill_poll && self.logic.has_state_file() {
            if let Some(hb) = self.heartbeat_path.clone() {
                write_heartbeat(&hb, !self.is_flat(), self.logic.is_killed());
            }
            self.clock().set_timer_ns(
                KILL_POLL_ALERT,
                DurationNanos::new(KILL_POLL_INTERVAL_NS),
                None,
                None,
                None,
                None,
                None,
            )?;
            self.kill_poll_armed = true;
        }
        Ok(())
    }

    fn on_historical_bars(&mut self, bars: &[Bar]) -> anyhow::Result<()> {
        // Hanya mengisi EMA: tidak ada order, tidak menyentuh RiskGuard maupun file state.
        let now = self.clock().timestamp_ns().as_u64();
        let mut sorted: Vec<&Bar> = bars
            .iter()
            .filter(|b| now == 0 || b.ts_event.as_u64() <= now)
            .collect();
        sorted.sort_by_key(|b| b.ts_event);
        for bar in sorted {
            if !self.logic.is_seen_bar(bar.ts_event.as_u64()) {
                self.push_ohlcv(bar);
            }
            self.logic
                .warm_up_bar(bar.close.as_f64(), bar.ts_event.as_u64());
        }
        Ok(())
    }

    fn on_stop(&mut self) -> anyhow::Result<()> {
        self.cancel_kill_poll();
        self.clear_stop();
        self.unsubscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name.as_str() == STOP_CONFIRM_ALERT {
            self.drain_spot_stop_events();
            let in_position = !self.is_flat();
            if !in_position || !self.stop_state.is_submitted() {
                self.clear_stop();
            } else if self
                .stop_state
                .timed_out(event.ts_event.as_u64(), in_position)
            {
                self.stop_guard_tripped("stop belum terkonfirmasi bursa dalam 10 detik");
            }
        } else if event.name.as_str() == KILL_POLL_ALERT {
            self.kill_poll();
        }
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        self.drain_spot_stop_events();
        // Bar yang sudah masuk lewat warmup historis tidak boleh dihitung dua kali di EMA.
        if self.logic.is_seen_bar(bar.ts_event.as_u64()) {
            return Ok(());
        }
        self.push_ohlcv(bar);
        let close = bar.close.as_f64();
        let Some(equity) = self.equity(close) else {
            log::warn!("akun belum tersedia; bar dilewati");
            return Ok(());
        };
        self.close_retries = 0;
        let now = self.clock().timestamp_ns().as_u64();
        let in_position = !self.is_flat() || self.has_pending_buy();
        // ts_event = waktu tutup bar dari bursa; ts_init hanya waktu diterima.
        let bar_ts = bar.ts_event.as_u64();
        let action = self.logic.on_bar(close, bar_ts, now, equity, in_position);
        let action = match (self.startup_blocked, action) {
            (Some(reason), Action::Enter { .. }) => Action::Rejected(reason),
            (_, other) => other,
        };
        let killed = self.logic.is_killed();
        let net_equity = net_equity_value(equity, self.logic.accrued_sell_tax());
        {
            let mut j = self.journal.borrow_mut();
            j.equity.push((bar_ts, net_equity));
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
                self.record_signal_db(bar_ts, close, None, None, false, Some(why));
                Ok(())
            }
            Action::Enter { qty, stop } => {
                let Some(q) = round_qty_down(qty, SIZE_PRECISION, MIN_QTY) else {
                    log::info!("ukuran {qty} di bawah minimum; tanpa order");
                    self.record_signal_db(
                        bar_ts,
                        close,
                        Some(stop),
                        Some(qty),
                        false,
                        Some("ukuran di bawah minimum"),
                    );
                    return Ok(());
                };
                self.record_signal_db(bar_ts, close, Some(stop), Some(q), true, None);
                self.pending_stop = Some(stop);
                self.open_entry_equity = Some(net_equity);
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
            Action::Exit => {
                if self.startup_blocked.is_some() {
                    log::warn!(
                        "startup terblokir: exit dilewati agar tidak menjual saldo tidak tercatat"
                    );
                    Ok(())
                } else {
                    self.flatten()
                }
            }
            Action::Flatten => {
                if self.startup_blocked.is_some() {
                    log::warn!(
                        "startup terblokir: flatten dilewati agar tidak menjual saldo tidak tercatat"
                    );
                    Ok(())
                } else {
                    self.pending_flatten_retry = true;
                    self.flatten()
                }
            }
        }
    }

    fn on_reset(&mut self) -> anyhow::Result<()> {
        self.cancel_kill_poll();
        self.pending_flatten_retry = false;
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
        self.recovered_position = None;
        self.tracked_position = None;
        self.synthetic_short_offset = 0.0;
        self.open_entry_equity = None;
        self.last_exit_was_stop = false;
        self.last_exit_px = None;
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
            sell_tax_rate: 0.0,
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
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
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
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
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
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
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
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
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

    #[test]
    fn spot_stop_transitions_tracking_and_timeout() {
        let mut s = StopState::SubmittedSpot {
            link_id: "BOT-STOP-1".into(),
            deadline_ns: STOP_CONFIRM_TIMEOUT_NS,
        };
        assert!(s.is_submitted());
        assert!(s.timed_out(STOP_CONFIRM_TIMEOUT_NS, true));
        assert!(!s.timed_out(STOP_CONFIRM_TIMEOUT_NS - 1, true));
        assert!(!s.on_spot_confirmed("OTHER", "V-1"));
        assert!(s.on_spot_confirmed("BOT-STOP-1", "V-1"));
        assert_eq!(
            s,
            StopState::ActiveSpot {
                link_id: "BOT-STOP-1".into(),
                venue_order_id: "V-1".into(),
            }
        );
        assert!(!s.timed_out(STOP_CONFIRM_TIMEOUT_NS + 1, true));
        assert!(s.is_tracking_fill(&oid("OTHER"), &VenueOrderId::from("V-1")));
        assert!(s.is_tracking_fill(&oid("BOT-STOP-1"), &VenueOrderId::from("OTHER")));
        assert!(!s.is_tracking_fill(&oid("OTHER"), &VenueOrderId::from("OTHER")));
        assert!(s.is_tracking_spot("V-1", ""));
        assert!(s.is_tracking_spot("", "BOT-STOP-1"));
        assert!(!s.is_tracking_spot("V-2", "OTHER"));
        assert_eq!(
            s.spot_ids(),
            Some((Some("V-1".into()), Some("BOT-STOP-1".into())))
        );
        assert!(StopState::None.spot_ids().is_none());
    }

    #[test]
    fn daily_loss_persists_same_day_and_resets_next_day() {
        let dir = state_dir("daily-loss-persist");
        let path = dir.join("risk.toml");
        let day = SECS_PER_DAY * NANOS_PER_SEC;
        let d0 = (T0 / day) * day;

        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        for (i, p) in DOWN_THEN_UP[..6].iter().enumerate() {
            let ts = d0 + i as u64 * H;
            l.on_bar(*p, ts, ts, 1_000.0, false);
        }
        // Rugi 1,5% hari itu -> tersimpan dengan daily_utc_day & daily_start_equity = 1000.
        l.on_bar(98.0, d0 + 6 * H, d0 + 6 * H, 985.0, false);
        let saved = RiskState::load(&path).unwrap().unwrap();
        assert_eq!(saved.daily_utc_day, Some(utc_day(d0)));
        assert_eq!(saved.daily_start_equity, Some(1_000.0));

        // Restart di hari UTC yang sama, rugi tambahan 0,6% (total 2,1%) -> ditolak.
        let mut l2 = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        for (i, p) in DOWN_THEN_UP[..6].iter().enumerate() {
            let ts = d0 + (7 + i as u64) * H;
            l2.on_bar(*p, ts, ts, 985.0, false);
        }
        let ts = d0 + 13 * H;
        assert_eq!(
            l2.on_bar(110.0, ts, ts, 979.0, false),
            Action::Rejected("batas rugi harian tercapai")
        );
        assert!(!l2.is_killed());

        // Restart di hari UTC berikutnya -> batas harian mulai ulang dari 979.
        let mut l3 = EmaRiskLogic::new(risk(), cfg()).with_state_file(&path);
        let d1 = d0 + day;
        for (i, p) in DOWN_THEN_UP[..6].iter().enumerate() {
            let ts = d1 + i as u64 * H;
            l3.on_bar(*p, ts, ts, 979.0, false);
        }
        assert!(matches!(
            l3.on_bar(110.0, d1 + 6 * H, d1 + 6 * H, 979.0, false),
            Action::Enter { .. }
        ));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn legacy_state_loads_and_bad_daily_or_tax_fields_fail_closed() {
        let dir = state_dir("daily-tax-validate");
        std::fs::create_dir_all(&dir).unwrap();

        // Format lama tanpa daily_utc_day, daily_start_equity, dan accrued_sell_tax.
        let legacy = dir.join("legacy.toml");
        std::fs::write(&legacy, "start_equity = 1000.0\nkilled = false\n").unwrap();
        let mut l = EmaRiskLogic::new(risk(), cfg()).with_state_file(&legacy);
        let acts = feed(&mut l, &DOWN_THEN_UP, 1_000.0, false);
        assert!(
            acts.iter().any(|a| matches!(a, Action::Enter { .. })),
            "{acts:?}"
        );
        assert!(!l.is_killed());

        for (idx, bad) in [
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20000\n",
            "start_equity = 1000.0\nkilled = false\ndaily_start_equity = 1000.0\n",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20000\ndaily_start_equity = 0.0\n",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20000\ndaily_start_equity = -10.0\n",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20000\ndaily_start_equity = nan\n",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20000\ndaily_start_equity = inf\n",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = -0.01\n",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = nan\n",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = inf\n",
        ]
        .into_iter()
        .enumerate()
        {
            let p = dir.join(format!("bad_{idx}.toml"));
            std::fs::write(&p, bad).unwrap();
            let mut bl = EmaRiskLogic::new(risk(), cfg()).with_state_file(&p);
            assert_eq!(bl.on_bar(100.0, T0, T0, 1_000.0, true), Action::Flatten, "{bad}");
            assert!(bl.is_killed(), "{bad}");
            assert_eq!(std::fs::read_to_string(&p).unwrap(), bad);
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sell_tax_persists_across_restart_and_trips_drawdown_kill() {
        let dir = state_dir("sell-tax-persist");
        let path = dir.join("risk.toml");
        let mut r = risk();
        r.sell_tax_rate = 0.01;
        let mut l = EmaRiskLogic::new(r, cfg()).with_state_file(&path);
        l.on_bar(100.0, T0, T0, 1_000.0, false);
        let tax = l.record_sell_tax(5_000.0);
        assert!((tax - 50.0).abs() < 1e-12);
        assert!((l.accrued_sell_tax() - 50.0).abs() < 1e-12);
        let saved = RiskState::load(&path).unwrap().unwrap();
        assert!((saved.accrued_sell_tax - 50.0).abs() < 1e-12);

        // Restart: saldo bruto tetap 1.000, pajak 50 sudah terutang -> net = 950.
        let mut l2 = EmaRiskLogic::new(r, cfg()).with_state_file(&path);
        l2.on_bar(100.0, T0 + H, T0 + H, 1_000.0, false);
        assert!((l2.accrued_sell_tax() - 50.0).abs() < 1e-12);
        assert!(!l2.is_killed());
        // Tambah pajak 50 lagi (total 100 dari 1.000 bruto = 10% drawdown) -> kill.
        l2.record_sell_tax(5_000.0);
        assert_eq!(
            l2.on_bar(100.0, T0 + 2 * H, T0 + 2 * H, 1_000.0, true),
            Action::Flatten
        );
        assert!(l2.is_killed());

        // Pajak sebelum bar pertama juga ikut masuk saat inisialisasi guard.
        let pre = dir.join("pre_tax.toml");
        let mut l3 = EmaRiskLogic::new(r, cfg()).with_state_file(&pre);
        assert!((l3.record_sell_tax(2_000.0) - 20.0).abs() < 1e-12);
        assert!((l3.accrued_sell_tax() - 20.0).abs() < 1e-12);
        l3.on_bar(100.0, T0, T0, 1_000.0, false);
        assert!((l3.accrued_sell_tax() - 20.0).abs() < 1e-12);
        assert!((RiskState::load(&pre).unwrap().unwrap().accrued_sell_tax - 20.0).abs() < 1e-12);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn entry_brake_persists_blocks_only_entry_and_corrupt_file_fails_closed() {
        let dir = state_dir("entry-brake");
        let path = dir.join("risk.toml");
        let brake_path = brake::companion_path(&path);
        let mut c = cfg();
        c.brake_enabled = true;
        c.brake = bot_core::brake::EntryBrakeConfig {
            cooldown_bars: 1,
            stop_streak_count: 2,
            stop_streak_window: 24,
            stop_streak_lock: 12,
            dd_window_bars: 72,
            dd_min_trades: 3,
            dd_threshold: 0.05,
            dd_lock_bars: 24,
        };

        // 2 stop dalam 24 jam memicu kunci 12 bar (berikut bar stop terakhir = +13).
        let mut l = EmaRiskLogic::new(risk(), c.clone()).with_state_file(&path);
        l.record_trade_exit(T0, true, 1_000.0, 990.0);
        l.record_trade_exit(T0 + 2 * H, true, 990.0, 980.0);
        assert!(brake_path.exists());

        // Restart di tengah kunci: entry ditolak, exit/flatten tetap jalan.
        let mut l2 = EmaRiskLogic::new(risk(), c.clone()).with_state_file(&path);
        let warm_start = T0 + 8 * H;
        for (i, p) in DOWN_THEN_UP[..6].iter().enumerate() {
            let ts = warm_start + i as u64 * H;
            l2.on_bar(*p, ts, ts, 980.0, false);
        }
        // T0 + 14*H = bar_exit2 + 12 (< +13): masih terkunci.
        let locked_ts = T0 + 14 * H;
        assert_eq!(
            l2.on_bar(110.0, locked_ts, locked_ts, 980.0, false),
            Action::Rejected("stop beruntun, entry dikunci")
        );
        // Posisi terbuka tetap bisa exit saat cross down meski entry terkunci.
        let mut exited = false;
        for (i, p) in [120.0, 90.0, 70.0].iter().enumerate() {
            let ts = locked_ts + (i as u64 + 1) * H;
            if l2.on_bar(*p, ts, ts, 980.0, true) == Action::Exit {
                exited = true;
            }
        }
        assert!(exited, "exit tidak boleh terblokir oleh rem entry");

        // Setelah batas kunci lewat (T0 + 15*H = bar_exit2 + 13): entry boleh lagi.
        let mut l3 = EmaRiskLogic::new(risk(), c.clone()).with_state_file(&path);
        let ok_start = T0 + 9 * H;
        for (i, p) in DOWN_THEN_UP[..6].iter().enumerate() {
            let ts = ok_start + i as u64 * H;
            l3.on_bar(*p, ts, ts, 980.0, false);
        }
        assert!(matches!(
            l3.on_bar(110.0, T0 + 15 * H, T0 + 15 * H, 980.0, false),
            Action::Enter { .. }
        ));

        // File brake_state.toml rusak -> fail-closed.
        let bad_dir = state_dir("entry-brake-corrupt");
        let bad_risk = bad_dir.join("risk.toml");
        let bad_brake = brake::companion_path(&bad_risk);
        std::fs::create_dir_all(&bad_dir).unwrap();
        std::fs::write(&bad_brake, "exits = bukan-list").unwrap();
        let mut l_bad = EmaRiskLogic::new(risk(), c.clone()).with_state_file(&bad_risk);
        assert_eq!(l_bad.on_bar(100.0, T0, T0, 1_000.0, true), Action::Flatten);
        assert!(l_bad.is_killed());

        // return_pct NaN di brake_state.toml juga fail-closed.
        std::fs::write(
            &bad_brake,
            "[[exits]]\nbar_index = 1\nis_stop = false\nreturn_pct = nan\n",
        )
        .unwrap();
        let mut l_nan = EmaRiskLogic::new(risk(), c).with_state_file(&bad_risk);
        assert_eq!(l_nan.on_bar(100.0, T0, T0, 1_000.0, true), Action::Flatten);
        assert!(l_nan.is_killed());

        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(bad_dir).ok();
    }
}
