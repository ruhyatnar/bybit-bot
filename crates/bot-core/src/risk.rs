//! Pengaman risiko. Semua order harus lewat sini sebelum dikirim ke bursa.
use std::{
    fmt,
    fs::{File, OpenOptions, TryLockError},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_STATE_FILE_BYTES: u64 = 1024 * 1024;
const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    Busy(PathBuf),
    Io(String),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy(p) => write!(f, "file kunci {} sedang dipakai proses lain", p.display()),
            Self::Io(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LockError {}

use serde::{Deserialize, Serialize};

use crate::config::RiskConfig;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// Bagian `RiskGuard` yang harus bertahan saat restart, supaya batas drawdown total,
/// batas rugi harian, pajak jual terutang, dan kill switch tidak ter-reset saat restart.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RiskState {
    pub start_equity: f64,
    pub killed: bool,
    /// Ekuitas akun saat bot mulai, dipakai engine bila `bot_capital` aktif. Tanpa ini,
    /// restart membuat ekuitas bot kembali ke `bot_capital` penuh dan drawdown ter-reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_baseline: Option<f64>,
    /// Batas modal bot (USDT) saat state dibuat, supaya perubahan atau penghapusan
    /// `bot_capital` tidak diam-diam mereset batas risiko.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_capital: Option<f64>,
    /// Hari UTC (`epoch_secs / 86_400`) untuk `daily_start_equity` agar batas rugi harian
    /// bertahan saat restart di hari yang sama (2A.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_utc_day: Option<u64>,
    /// Ekuitas awal hari UTC tersebut (USDT).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_start_equity: Option<f64>,
    /// Pajak jual terutang yang sudah terkumpul (USDT, tidak dipotong bursa) (2A.6).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub accrued_sell_tax: f64,
}

fn ensure_regular_or_missing(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(format!(
                    "gagal menyimpan {}: target bukan file reguler yang aman",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("gagal menyimpan {}: {e}", path.display())),
    }
}

fn create_unique_temp(parent: &Path, path: &Path) -> Result<(PathBuf, File), String> {
    let err = |e: &dyn std::fmt::Display| format!("gagal menyimpan {}: {e}", path.display());
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("risk_state");
    for _ in 0..32 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp_path = parent.join(format!(
            ".{file_name}.{}.{nanos}.{seq}.tmp",
            std::process::id()
        ));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(err(&e)),
        }
    }
    Err(err(&"gagal membuat file sementara unik"))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) -> std::io::Result<()> {
    let dir = File::open(parent)?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Kunci lintas proses (`flock`) memakai file pendamping `.{nama}.lock` di direktori yang sama.
/// Pemanggil wajib menjaga `File` tetap hidup selama siklus baca-ubah-simpan.
pub fn lock_state_file(path: impl AsRef<Path>) -> Result<File, String> {
    lock_state_file_with_timeout(path, DEFAULT_LOCK_TIMEOUT).map_err(|e| e.to_string())
}

/// Varian `lock_state_file` dengan batas waktu agar pemanggil tidak menggantung tanpa batas.
pub fn lock_state_file_with_timeout(
    path: impl AsRef<Path>,
    timeout: Duration,
) -> Result<File, LockError> {
    let path = path.as_ref();
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("risk_state");
    let lock_path = parent.join(format!(".{file_name}.lock"));

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| LockError::Io(format!("gagal membuka kunci {}: {e}", lock_path.display())))?;
    let meta = file.metadata().map_err(|e| {
        LockError::Io(format!(
            "gagal memeriksa kunci {}: {e}",
            lock_path.display()
        ))
    })?;
    if !meta.file_type().is_file() {
        return Err(LockError::Io(format!(
            "file kunci {} bukan file reguler",
            lock_path.display()
        )));
    }
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(LockError::Busy(lock_path));
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(remaining.min(LOCK_POLL_INTERVAL));
            }
            Err(TryLockError::Error(e)) => {
                return Err(LockError::Io(format!(
                    "gagal mengunci {}: {e}",
                    lock_path.display()
                )));
            }
        }
    }
}

impl RiskState {
    /// `Ok(None)` bila file belum ada. File rusak, symlink, non-file, atau terlalu besar = error.
    pub fn load(path: impl AsRef<Path>) -> Result<Option<Self>, String> {
        let path = path.as_ref();
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match opts.open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("gagal membaca {}: {e}", path.display())),
        };
        let meta = file
            .metadata()
            .map_err(|e| format!("gagal memeriksa {}: {e}", path.display()))?;
        if !meta.file_type().is_file() {
            return Err(format!("{} bukan file reguler yang aman", path.display()));
        }
        if meta.len() > MAX_STATE_FILE_BYTES {
            return Err(format!(
                "state risiko {} melebihi batas ukuran",
                path.display()
            ));
        }
        let mut s = String::new();
        file.take(MAX_STATE_FILE_BYTES + 1)
            .read_to_string(&mut s)
            .map_err(|e| format!("gagal membaca {}: {e}", path.display()))?;
        if s.len() as u64 > MAX_STATE_FILE_BYTES {
            return Err(format!(
                "state risiko {} melebihi batas ukuran",
                path.display()
            ));
        }
        toml::from_str(&s)
            .map(Some)
            .map_err(|e| format!("state risiko rusak di {}: {e}", path.display()))
    }

    /// Tulis ke file sementara unik bermode 0600, sync, cek ulang target, rename, lalu fsync
    /// direktori induk agar crash di tengah tidak meninggalkan file setengah.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let err = |e: &dyn std::fmt::Display| format!("gagal menyimpan {}: {e}", path.display());
        ensure_regular_or_missing(path)?;
        let parent = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => {
                std::fs::create_dir_all(dir).map_err(|e| err(&e))?;
                dir
            }
            _ => Path::new("."),
        };
        let text = toml::to_string(self).map_err(|e| err(&e))?;
        let (tmp_path, mut file) = create_unique_temp(parent, path)?;
        let write_res = (|| -> Result<(), String> {
            file.write_all(text.as_bytes()).map_err(|e| err(&e))?;
            file.sync_all().map_err(|e| err(&e))?;
            drop(file);
            // Periksa ulang tepat sebelum rename agar symlink/non-file yang baru dipasang ditolak.
            ensure_regular_or_missing(path)?;
            std::fs::rename(&tmp_path, path).map_err(|e| err(&e))
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        write_res?;
        sync_parent_dir(parent).map_err(|e| err(&e))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Allow { qty: f64 },
    Reject(&'static str),
}

#[derive(Debug, Clone)]
pub struct RiskGuard {
    cfg: RiskConfig,
    start_equity: f64,
    day_start_equity: f64,
    daily_utc_day: Option<u64>,
    accrued_sell_tax: f64,
    open_positions: u32,
    killed: bool,
}

impl RiskGuard {
    pub fn new(cfg: RiskConfig, equity: f64) -> Self {
        Self {
            cfg,
            start_equity: equity,
            day_start_equity: equity,
            daily_utc_day: None,
            accrued_sell_tax: 0.0,
            open_positions: 0,
            killed: false,
        }
    }

    /// Lanjutkan dari state tersimpan tanpa informasi hari UTC (kompatibel tes/state lama).
    pub fn restore(cfg: RiskConfig, state: RiskState, equity: f64) -> Self {
        let mut g = Self::new(cfg, state.start_equity);
        g.day_start_equity = equity;
        g.killed = state.killed;
        if state.accrued_sell_tax.is_finite() && state.accrued_sell_tax >= 0.0 {
            g.accrued_sell_tax = state.accrued_sell_tax;
        } else {
            g.killed = true;
        }
        g
    }

    /// Lanjutkan dari state tersimpan pada hari UTC tertentu (2A.5):
    /// bila hari UTC sama dan `daily_start_equity` valid, batas rugi harian dilanjutkan;
    /// bila hari baru atau file state lama tanpa field harian, dimulai dari `equity` sekarang.
    pub fn restore_on_day(cfg: RiskConfig, state: RiskState, equity: f64, utc_day: u64) -> Self {
        let mut g = Self::restore(cfg, state, equity);
        g.daily_utc_day = Some(utc_day);
        if state.daily_utc_day.is_some() != state.daily_start_equity.is_some() {
            g.killed = true;
            return g;
        }
        if let Some(day_eq) = state.daily_start_equity
            && !(day_eq.is_finite() && day_eq > 0.0)
        {
            g.killed = true;
            return g;
        }
        if state.daily_utc_day == Some(utc_day)
            && let Some(day_eq) = state.daily_start_equity
        {
            g.day_start_equity = day_eq;
        }
        g
    }

    pub fn state(&self) -> RiskState {
        RiskState {
            start_equity: self.start_equity,
            killed: self.killed,
            account_baseline: None,
            bot_capital: None,
            daily_utc_day: self.daily_utc_day,
            daily_start_equity: self.daily_utc_day.map(|_| self.day_start_equity),
            accrued_sell_tax: self.accrued_sell_tax,
        }
    }

    /// Panggil saat pergantian hari (UTC) dengan ekuitas saat itu.
    pub fn new_day(&mut self, equity: f64) {
        self.day_start_equity = equity;
    }

    /// Panggil saat inisialisasi atau pergantian hari UTC tertentu agar tersimpan di `RiskState`.
    pub fn new_day_on(&mut self, utc_day: u64, equity: f64) {
        self.daily_utc_day = Some(utc_day);
        self.day_start_equity = equity;
    }

    /// Catat pajak jual atas nilai penjualan bruto (`qty * exit_price`), tidak dipotong bursa.
    pub fn record_sell_tax(&mut self, sell_notional: f64) -> f64 {
        if self.cfg.sell_tax_rate > 0.0 && sell_notional.is_finite() && sell_notional > 0.0 {
            let tax = sell_notional * self.cfg.sell_tax_rate;
            self.accrued_sell_tax += tax;
            tax
        } else {
            0.0
        }
    }

    pub fn accrued_sell_tax(&self) -> f64 {
        self.accrued_sell_tax
    }

    /// Ekuitas efektif setelah dikurangi pajak jual terutang yang belum dipotong bursa.
    pub fn net_equity(&self, gross_equity: f64) -> f64 {
        if gross_equity.is_finite() && self.accrued_sell_tax.is_finite() {
            (gross_equity - self.accrued_sell_tax).max(0.0)
        } else {
            f64::NAN
        }
    }

    pub fn is_killed(&self) -> bool {
        self.killed
    }

    /// Kill switch manual, misalnya dari tombol di dashboard.
    pub fn kill(&mut self) {
        self.killed = true;
    }

    pub fn set_open_positions(&mut self, n: u32) {
        self.open_positions = n;
    }

    /// Cek ekuitas terbaru; menyalakan kill switch jika rugi total melewati batas.
    pub fn update_equity(&mut self, equity: f64) {
        // Pembanding dibalik supaya NaN atau modal awal <= 0 berujung kill, bukan lolos.
        let ok = self.start_equity > 0.0
            && (self.start_equity - equity) / self.start_equity < self.cfg.max_total_drawdown;
        if !ok {
            self.killed = true;
        }
    }

    /// Ukuran posisi supaya rugi sampai stop = risk_per_trade x ekuitas
    /// (sudah termasuk biaya dua sisi dan pajak jual).
    pub fn position_size(&self, equity: f64, entry: f64, stop: f64) -> f64 {
        let per_unit = (entry - stop) + entry * (self.cfg.fee_rate * 2.0 + self.cfg.sell_tax_rate);
        if entry <= 0.0 || stop <= 0.0 || stop >= entry {
            return 0.0;
        }
        let qty = equity * self.cfg.risk_per_trade / per_unit;
        qty.min(equity * 0.95 / entry) // jangan pernah lebih dari saldo
    }

    pub fn check_entry(
        &mut self,
        equity: f64,
        entry: f64,
        stop: f64,
        data_age_secs: u64,
        max_age_secs: u64,
    ) -> Decision {
        self.update_equity(equity);
        if self.killed {
            return Decision::Reject("kill switch aktif");
        }
        if data_age_secs > max_age_secs {
            return Decision::Reject("data basi");
        }
        if !(self.day_start_equity > 0.0
            && (self.day_start_equity - equity) / self.day_start_equity < self.cfg.max_daily_loss)
        {
            return Decision::Reject("batas rugi harian tercapai");
        }
        if self.open_positions >= self.cfg.max_open_positions {
            return Decision::Reject("jumlah posisi maksimum");
        }
        let qty = self.position_size(equity, entry, stop);
        if qty <= 0.0 {
            return Decision::Reject("stop tidak valid");
        }
        Decision::Allow { qty }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> RiskConfig {
        RiskConfig {
            risk_per_trade: 0.005,
            max_daily_loss: 0.02,
            max_total_drawdown: 0.10,
            max_open_positions: 1,
            fee_rate: 0.001,
            sell_tax_rate: 0.0,
        }
    }

    #[test]
    fn sell_tax_1pct_reduces_position_size_from_2273_to_1563() {
        let mut c = cfg();
        let entry = 50_000.0;
        let stop = entry * 0.98;
        let no_tax = RiskGuard::new(c, 10_000.0).position_size(10_000.0, entry, stop) * entry;
        c.sell_tax_rate = 0.01;
        let with_tax = RiskGuard::new(c, 10_000.0).position_size(10_000.0, entry, stop) * entry;
        assert!(
            (no_tax - 2272.727).abs() < 1.0,
            "tanpa pajak ~2273 USDT, dapat {no_tax:.2}"
        );
        assert!(
            (with_tax - 1562.50).abs() < 1.0,
            "pajak 1% ~1563 USDT, dapat {with_tax:.2}"
        );
    }

    #[test]
    fn daily_loss_survives_restart_same_day_and_resets_next_day() {
        let mut g = RiskGuard::new(cfg(), 10_000.0);
        g.new_day_on(20_000, 10_000.0);
        // Rugi 1,5% hari itu -> masih boleh entry.
        assert!(matches!(
            g.check_entry(9_850.0, 100.0, 98.0, 0, 60),
            Decision::Allow { .. }
        ));
        let saved = g.state();
        assert_eq!(saved.daily_utc_day, Some(20_000));
        assert_eq!(saved.daily_start_equity, Some(10_000.0));

        // Restart di hari UTC yang sama, lalu rugi tambahan 0,6% (total 2,1% dari 10.000) -> ditolak!
        let mut same_day = RiskGuard::restore_on_day(cfg(), saved, 9_850.0, 20_000);
        assert_eq!(
            same_day.check_entry(9_790.0, 100.0, 98.0, 0, 60),
            Decision::Reject("batas rugi harian tercapai")
        );

        // Restart di hari UTC berikutnya -> jatah harian dimulai baru dari ekuitas saat itu.
        let mut next_day = RiskGuard::restore_on_day(cfg(), saved, 9_790.0, 20_001);
        assert!(matches!(
            next_day.check_entry(9_790.0, 100.0, 98.0, 0, 60),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn accrued_sell_tax_reduces_net_equity_and_persists() {
        let mut c = cfg();
        c.sell_tax_rate = 0.01;
        let mut g = RiskGuard::new(c, 10_000.0);
        let tax = g.record_sell_tax(5_000.0);
        assert!((tax - 50.0).abs() < 1e-12);
        assert!((g.accrued_sell_tax() - 50.0).abs() < 1e-12);
        assert!((g.net_equity(10_000.0) - 9_950.0).abs() < 1e-12);
        let restored = RiskGuard::restore_on_day(c, g.state(), 9_950.0, 20_000);
        assert!((restored.accrued_sell_tax() - 50.0).abs() < 1e-12);
        assert!((restored.net_equity(10_000.0) - 9_950.0).abs() < 1e-12);
    }

    #[test]
    fn sizes_position_by_risk() {
        let g = RiskGuard::new(cfg(), 1000.0);
        let q = g.position_size(1000.0, 100.0, 95.0);
        // rugi per unit = 5 + 0,2 biaya = 5,2 -> 5 / 5,2
        assert!((q - 5.0 / 5.2).abs() < 1e-9);
    }

    #[test]
    fn caps_position_at_balance() {
        let g = RiskGuard::new(cfg(), 1000.0);
        let q = g.position_size(1000.0, 100.0, 99.99);
        assert!(q * 100.0 <= 950.0 + 1e-9);
    }

    #[test]
    fn blocks_after_daily_loss() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        assert!(matches!(
            g.check_entry(985.0, 100.0, 95.0, 0, 60),
            Decision::Allow { .. }
        ));
        assert_eq!(
            g.check_entry(979.0, 100.0, 95.0, 0, 60),
            Decision::Reject("batas rugi harian tercapai")
        );
        g.new_day(979.0);
        assert!(matches!(
            g.check_entry(979.0, 100.0, 95.0, 0, 60),
            Decision::Allow { .. }
        ));
    }

    #[test]
    fn kill_switch_on_total_drawdown() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        g.new_day(895.0);
        assert_eq!(
            g.check_entry(899.0, 100.0, 95.0, 0, 60),
            Decision::Reject("kill switch aktif")
        );
        assert!(g.is_killed());
    }

    #[test]
    fn rejects_nonpositive_equity() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        let d = g.check_entry(0.0, 100.0, 95.0, 0, 60);
        assert!(matches!(d, Decision::Reject(_)));
        assert!(g.is_killed()); // ekuitas 0 = rugi total 100%
        let mut g = RiskGuard::new(cfg(), 1000.0);
        assert!(matches!(
            g.check_entry(-5.0, 100.0, 95.0, 0, 60),
            Decision::Reject(_)
        ));
        // modal awal 0: rasio jadi NaN dan dulu lolos diam-diam
        let mut g = RiskGuard::new(cfg(), 0.0);
        assert!(matches!(
            g.check_entry(1000.0, 100.0, 95.0, 0, 60),
            Decision::Reject(_)
        ));
        assert!(g.is_killed());
        assert_eq!(g.position_size(0.0, 100.0, 95.0), 0.0);
    }

    #[test]
    fn stale_data_boundary() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        assert!(matches!(
            g.check_entry(1000.0, 100.0, 95.0, 7200, 7200),
            Decision::Allow { .. }
        ));
        assert_eq!(
            g.check_entry(1000.0, 100.0, 95.0, 7201, 7200),
            Decision::Reject("data basi")
        );
    }

    #[test]
    fn kill_is_sticky_after_new_day() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        g.kill();
        g.new_day(1000.0);
        assert!(g.is_killed());
        assert_eq!(
            g.check_entry(1000.0, 100.0, 95.0, 0, 60),
            Decision::Reject("kill switch aktif")
        );
        g.update_equity(2000.0);
        assert!(g.is_killed());
    }

    #[test]
    fn drawdown_kill_triggers_on_update_equity() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        g.update_equity(901.0);
        assert!(!g.is_killed());
        g.update_equity(900.0);
        assert!(g.is_killed());
    }

    #[test]
    fn position_size_zero_when_stop_above_entry() {
        let g = RiskGuard::new(cfg(), 1000.0);
        assert_eq!(g.position_size(1000.0, 100.0, 105.0), 0.0);
        assert_eq!(g.position_size(1000.0, 100.0, 100.0), 0.0);
        assert_eq!(g.position_size(1000.0, 100.0, 0.0), 0.0);
        let mut g = g;
        assert_eq!(
            g.check_entry(1000.0, 100.0, 105.0, 0, 60),
            Decision::Reject("stop tidak valid")
        );
    }

    #[test]
    fn restore_keeps_start_equity_and_kill() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        g.update_equity(950.0);
        let s = g.state();
        assert_eq!(
            s,
            RiskState {
                start_equity: 1000.0,
                killed: false,
                account_baseline: None,
                bot_capital: None,
                daily_utc_day: None,
                daily_start_equity: None,
                accrued_sell_tax: 0.0,
            }
        );
        // restart di 950: rugi 10% tetap dihitung dari 1000, bukan dari 950
        let mut g = RiskGuard::restore(cfg(), s, 950.0);
        g.update_equity(900.0);
        assert!(g.is_killed());
        let g = RiskGuard::restore(cfg(), g.state(), 2000.0);
        assert!(g.is_killed());
    }

    #[test]
    fn state_file_roundtrip_and_corrupt() {
        let dir = std::env::temp_dir().join(format!("bot-core-state-{}", std::process::id()));
        let path = dir.join("sub/risk_state.toml");
        assert_eq!(RiskState::load(&path).unwrap(), None);
        let s = RiskState {
            start_equity: 1234.5,
            killed: true,
            account_baseline: Some(50_000.0),
            bot_capital: Some(1_000.0),
            daily_utc_day: Some(20_000),
            daily_start_equity: Some(1200.0),
            accrued_sell_tax: 15.25,
        };
        s.save(&path).unwrap();
        assert_eq!(RiskState::load(&path).unwrap(), Some(s));
        // Format TOML lama tanpa account_baseline/bot_capital/daily/tax tetap terbaca.
        std::fs::write(&path, "start_equity = 1000.0\nkilled = false\n").unwrap();
        assert_eq!(
            RiskState::load(&path).unwrap(),
            Some(RiskState {
                start_equity: 1000.0,
                killed: false,
                account_baseline: None,
                bot_capital: None,
                daily_utc_day: None,
                daily_start_equity: None,
                accrued_sell_tax: 0.0,
            })
        );
        std::fs::write(&path, "start_equity = \"rusak\"").unwrap();
        assert!(RiskState::load(&path).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rejects_stale_data_and_max_positions() {
        let mut g = RiskGuard::new(cfg(), 1000.0);
        assert_eq!(
            g.check_entry(1000.0, 100.0, 95.0, 7300, 7200),
            Decision::Reject("data basi")
        );
        g.set_open_positions(1);
        assert_eq!(
            g.check_entry(1000.0, 100.0, 95.0, 0, 60),
            Decision::Reject("jumlah posisi maksimum")
        );
    }

    #[test]
    fn state_save_rejects_symlink_non_file_and_avoids_fixed_tmp() {
        let dir = std::env::temp_dir().join(format!("bot-core-save-safe-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let state = RiskState {
            start_equity: 1234.5,
            killed: false,
            account_baseline: None,
            bot_capital: None,
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
        };

        // Sentinel di path.with_extension("tmp") tidak boleh disentuh atau diikuti.
        let path = dir.join("risk_state.toml");
        let fixed_tmp = path.with_extension("tmp");
        std::fs::write(&fixed_tmp, "sentinel").unwrap();
        state.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&fixed_tmp).unwrap(), "sentinel");

        // Tidak boleh ada file .tmp baru tersisa selain sentinel lama.
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2, "temp unik harus dibersihkan: {entries:?}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::symlink_metadata(&path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "file state harus mode 0600, dapat {mode:o}");

            // Tolak symlink ke file yang sudah ada tanpa mengubah target.
            let target = dir.join("victim.toml");
            std::fs::write(&target, "jangan-diubah").unwrap();
            let link = dir.join("link_existing.toml");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(state.save(&link).is_err(), "symlink target harus ditolak");
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "jangan-diubah");

            // Tolak dangling symlink.
            let dangling = dir.join("link_dangling.toml");
            std::os::unix::fs::symlink(dir.join("missing.toml"), &dangling).unwrap();
            assert!(
                state.save(&dangling).is_err(),
                "dangling symlink harus ditolak"
            );
            assert!(!dir.join("missing.toml").exists());
        }

        // Tolak direktori di target.
        let dir_target = dir.join("dir_target.toml");
        std::fs::create_dir_all(&dir_target).unwrap();
        assert!(state.save(&dir_target).is_err());

        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn state_load_and_lock_reject_unsafe_or_oversized_and_timeout_when_busy() {
        let dir = std::env::temp_dir().join(format!("bot-core-load-lock-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();

        let big = dir.join("big.toml");
        std::fs::write(&big, vec![b'a'; (MAX_STATE_FILE_BYTES + 1) as usize]).unwrap();
        assert!(RiskState::load(&big).is_err(), "file > 1 MiB harus ditolak");

        let state_path = dir.join("risk_state.toml");
        let guard = lock_state_file_with_timeout(&state_path, Duration::from_millis(200)).unwrap();
        let err = lock_state_file_with_timeout(&state_path, Duration::from_millis(80)).unwrap_err();
        assert!(
            matches!(err, LockError::Busy(_)),
            "kunci yang sedang dipegang harus Busy, dapat {err:?}"
        );
        drop(guard);
        assert!(lock_state_file_with_timeout(&state_path, Duration::from_millis(200)).is_ok());

        #[cfg(unix)]
        {
            use std::ffi::CString;

            let target = dir.join("real.toml");
            RiskState {
                start_equity: 1000.0,
                killed: false,
                account_baseline: None,
                bot_capital: None,
                daily_utc_day: None,
                daily_start_equity: None,
                accrued_sell_tax: 0.0,
            }
            .save(&target)
            .unwrap();

            let link = dir.join("link.toml");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(
                RiskState::load(&link).is_err(),
                "load symlink harus ditolak"
            );

            let lock_link = dir.join(".sym_lock.toml.lock");
            std::os::unix::fs::symlink(&target, &lock_link).unwrap();
            assert!(
                lock_state_file_with_timeout(dir.join("sym_lock.toml"), Duration::from_millis(50))
                    .is_err(),
                "lock file symlink harus ditolak"
            );

            let fifo = dir.join("state.fifo");
            let c_fifo = CString::new(fifo.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
            assert!(RiskState::load(&fifo).is_err(), "load FIFO harus ditolak");

            let fifo_lock = dir.join(".fifo_lock.toml.lock");
            let c_fifo_lock = CString::new(fifo_lock.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_fifo_lock.as_ptr(), 0o600) }, 0);
            assert!(
                lock_state_file_with_timeout(dir.join("fifo_lock.toml"), Duration::from_millis(50))
                    .is_err(),
                "lock FIFO harus ditolak"
            );
        }

        std::fs::remove_dir_all(dir).ok();
    }
}
