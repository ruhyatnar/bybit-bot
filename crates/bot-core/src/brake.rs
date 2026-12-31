//! Rem entry (2A.7): jeda setelah keluar, kunci setelah stop beruntun, dan kunci setelah
//! drawdown bergulir. Hanya menahan entry baru; keluar, stop, dan kill switch tidak tersentuh.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::position_state::{load_toml, save_toml};

const COMPANION_NAME: &str = "brake_state.toml";
const REASON_COOLDOWN: &str = "jeda setelah keluar";
const REASON_STOP_STREAK: &str = "stop beruntun, entry dikunci";
const REASON_DRAWDOWN: &str = "drawdown bergulir, entry dikunci";

/// Letak `brake_state.toml`: sedirektori dengan file state risiko.
pub fn companion_path(risk_state_path: &Path) -> PathBuf {
    match risk_state_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(COMPANION_NAME),
        _ => PathBuf::from(COMPANION_NAME),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntryBrakeConfig {
    /// Entry ditahan sekian bar setelah keluar.
    pub cooldown_bars: u64,
    /// Jumlah stop dalam `stop_streak_window` bar yang memicu kunci.
    pub stop_streak_count: usize,
    pub stop_streak_window: u64,
    pub stop_streak_lock: u64,
    pub dd_window_bars: u64,
    /// Minimal jumlah trade dalam jendela agar drawdown dihitung.
    pub dd_min_trades: usize,
    /// Drawdown puncak ke lembah (pecahan, 0.05 = 5%) yang memicu kunci.
    pub dd_threshold: f64,
    pub dd_lock_bars: u64,
}

impl Default for EntryBrakeConfig {
    fn default() -> Self {
        Self {
            cooldown_bars: 1,
            stop_streak_count: 2,
            stop_streak_window: 24,
            stop_streak_lock: 12,
            dd_window_bars: 72,
            dd_min_trades: 3,
            dd_threshold: 0.05,
            dd_lock_bars: 24,
        }
    }
}

impl EntryBrakeConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.stop_streak_count == 0 {
            return Err("brake.stop_streak_count harus > 0");
        }
        if self.stop_streak_window == 0 {
            return Err("brake.stop_streak_window harus > 0");
        }
        if self.dd_window_bars == 0 {
            return Err("brake.dd_window_bars harus > 0");
        }
        if self.dd_min_trades == 0 {
            return Err("brake.dd_min_trades harus > 0");
        }
        if !self.dd_threshold.is_finite() || self.dd_threshold <= 0.0 || self.dd_threshold > 1.0 {
            return Err("brake.dd_threshold harus di antara 0 (tidak termasuk) dan 1");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExitRecord {
    pub bar_index: u64,
    pub is_stop: bool,
    /// Hasil trade sebagai pecahan ekuitas sebelum keluar (-0.02 = rugi 2%).
    pub return_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EntryBrakeState {
    pub exits: Vec<ExitRecord>,
    /// Bar pertama yang boleh entry lagi akibat kunci (eksklusif: entry ditolak bila
    /// `bar_index < locked_until_bar`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked_until_bar: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit_bar: Option<u64>,
}

impl EntryBrakeState {
    /// `Ok(None)` bila file belum ada. Symlink, FIFO, non-file, file > 1 MiB, atau rusak = error.
    pub fn load(path: impl AsRef<Path>) -> Result<Option<Self>, String> {
        load_toml(path.as_ref(), "state rem entry")
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), String> {
        save_toml(self, path.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct EntryBrake {
    cfg: EntryBrakeConfig,
    state: EntryBrakeState,
}

impl EntryBrake {
    pub fn new(cfg: EntryBrakeConfig) -> Self {
        Self {
            cfg,
            state: EntryBrakeState::default(),
        }
    }

    pub fn restore(cfg: EntryBrakeConfig, state: EntryBrakeState) -> Self {
        Self { cfg, state }
    }

    pub fn state(&self) -> EntryBrakeState {
        self.state.clone()
    }

    /// Hanya menilai entry baru. Pemanggil tetap menjalankan keluar, stop, dan kill switch.
    pub fn check_entry(&self, bar_index: u64) -> Result<(), &'static str> {
        if let Some(last) = self.state.last_exit_bar
            && bar_index <= last.saturating_add(self.cfg.cooldown_bars)
        {
            return Err(REASON_COOLDOWN);
        }
        if let Some(until) = self.state.locked_until_bar
            && bar_index < until
        {
            return Err(match self.state.lock_reason.as_deref() {
                Some(REASON_DRAWDOWN) => REASON_DRAWDOWN,
                _ => REASON_STOP_STREAK,
            });
        }
        Ok(())
    }

    /// Catat keluar di `bar_index`. Ekuitas tidak finite atau tidak positif dihitung sebagai
    /// rugi 100% (fail-safe).
    pub fn record_exit(
        &mut self,
        bar_index: u64,
        is_stop: bool,
        equity_before: f64,
        equity_after: f64,
    ) {
        let return_pct =
            if equity_before.is_finite() && equity_before > 0.0 && equity_after.is_finite() {
                ((equity_after - equity_before) / equity_before).max(-1.0)
            } else {
                -1.0
            };
        self.state.exits.push(ExitRecord {
            bar_index,
            is_stop,
            return_pct,
        });
        self.state.last_exit_bar = Some(
            self.state
                .last_exit_bar
                .map_or(bar_index, |b| b.max(bar_index)),
        );

        let keep = self.cfg.stop_streak_window.max(self.cfg.dd_window_bars);
        let oldest = bar_index.saturating_sub(keep - 1);
        self.state.exits.retain(|e| e.bar_index >= oldest);

        let mut new_lock: Option<(u64, &'static str)> = None;
        let mut consider = |until: u64, reason: &'static str| {
            if new_lock.is_none_or(|(u, _)| until > u) {
                new_lock = Some((until, reason));
            }
        };

        let streak_from = bar_index.saturating_sub(self.cfg.stop_streak_window - 1);
        let stops = self
            .state
            .exits
            .iter()
            .filter(|e| e.is_stop && e.bar_index >= streak_from && e.bar_index <= bar_index)
            .count();
        if stops >= self.cfg.stop_streak_count {
            consider(
                bar_index
                    .saturating_add(self.cfg.stop_streak_lock)
                    .saturating_add(1),
                REASON_STOP_STREAK,
            );
        }

        let dd_from = bar_index.saturating_sub(self.cfg.dd_window_bars - 1);
        let window: Vec<&ExitRecord> = self
            .state
            .exits
            .iter()
            .filter(|e| e.bar_index >= dd_from && e.bar_index <= bar_index)
            .collect();
        if window.len() >= self.cfg.dd_min_trades && max_drawdown(&window) >= self.cfg.dd_threshold
        {
            consider(
                bar_index
                    .saturating_add(self.cfg.dd_lock_bars)
                    .saturating_add(1),
                REASON_DRAWDOWN,
            );
        }

        if let Some((until, reason)) = new_lock
            && self.state.locked_until_bar.is_none_or(|old| until > old)
        {
            self.state.locked_until_bar = Some(until);
            self.state.lock_reason = Some(reason.to_string());
        }
    }
}

/// Drawdown puncak ke lembah dari kurva ekuitas bergulir yang dimulai di 1.0.
fn max_drawdown(exits: &[&ExitRecord]) -> f64 {
    let (mut equity, mut peak, mut worst) = (1.0_f64, 1.0_f64, 0.0_f64);
    for e in exits {
        equity *= 1.0 + e.return_pct;
        peak = peak.max(equity);
        worst = worst.max((peak - equity) / peak);
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bot-core-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Hanya satu rem aktif per tes: yang lain dimatikan lewat ambang yang tak terjangkau.
    fn cfg_cooldown(n: u64) -> EntryBrakeConfig {
        EntryBrakeConfig {
            cooldown_bars: n,
            stop_streak_count: usize::MAX,
            dd_min_trades: usize::MAX,
            ..Default::default()
        }
    }

    fn cfg_streak() -> EntryBrakeConfig {
        EntryBrakeConfig {
            cooldown_bars: 0,
            dd_min_trades: usize::MAX,
            ..Default::default()
        }
    }

    fn cfg_dd() -> EntryBrakeConfig {
        EntryBrakeConfig {
            cooldown_bars: 0,
            stop_streak_count: usize::MAX,
            ..Default::default()
        }
    }

    #[test]
    fn defaults_validate_and_bad_values_rejected() {
        assert!(EntryBrakeConfig::default().validate().is_ok());
        let d = EntryBrakeConfig::default();
        for bad in [
            EntryBrakeConfig {
                stop_streak_count: 0,
                ..d
            },
            EntryBrakeConfig {
                stop_streak_window: 0,
                ..d
            },
            EntryBrakeConfig {
                dd_window_bars: 0,
                ..d
            },
            EntryBrakeConfig {
                dd_min_trades: 0,
                ..d
            },
            EntryBrakeConfig {
                dd_threshold: f64::NAN,
                ..d
            },
            EntryBrakeConfig {
                dd_threshold: f64::INFINITY,
                ..d
            },
            EntryBrakeConfig {
                dd_threshold: -0.01,
                ..d
            },
            EntryBrakeConfig {
                dd_threshold: 0.0,
                ..d
            },
            EntryBrakeConfig {
                dd_threshold: 1.5,
                ..d
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        let partial: EntryBrakeConfig = toml::from_str("cooldown_bars = 3").unwrap();
        assert_eq!(partial.cooldown_bars, 3);
        assert_eq!(partial.dd_window_bars, 72);
    }

    #[test]
    fn fresh_brake_allows_entry() {
        assert!(EntryBrake::new(Default::default()).check_entry(0).is_ok());
    }

    #[test]
    fn cooldown_boundary() {
        let mut b = EntryBrake::new(cfg_cooldown(1));
        b.record_exit(10, false, 100.0, 101.0);
        assert!(b.check_entry(10).is_err());
        assert_eq!(b.check_entry(11), Err(REASON_COOLDOWN));
        assert!(b.check_entry(12).is_ok(), "1 bar setelah jeda berakhir");

        let mut b = EntryBrake::new(cfg_cooldown(3));
        b.record_exit(10, false, 100.0, 101.0);
        assert!(b.check_entry(13).is_err());
        assert!(b.check_entry(14).is_ok());
    }

    #[test]
    fn stop_streak_boundary_and_lock_expiry() {
        let mut b = EntryBrake::new(cfg_streak());
        b.record_exit(10, true, 100.0, 99.0);
        assert!(b.check_entry(11).is_ok(), "satu stop belum mengunci");
        // stop kedua tepat di tepi jendela 24 bar: 10 + 23 = 33
        b.record_exit(33, true, 99.0, 98.0);
        // terkunci bar 34..=45 (12 bar), bebas di 46
        assert_eq!(b.check_entry(34), Err(REASON_STOP_STREAK));
        assert!(b.check_entry(45).is_err());
        assert!(b.check_entry(46).is_ok(), "1 bar setelah kunci habis");
    }

    #[test]
    fn stop_streak_window_edge_excludes_older_stop() {
        let mut b = EntryBrake::new(cfg_streak());
        b.record_exit(10, true, 100.0, 99.0);
        // 10 + 24 = 34 sudah di luar jendela [11..=34]
        b.record_exit(34, true, 99.0, 98.0);
        assert!(b.check_entry(35).is_ok());
    }

    #[test]
    fn non_stop_exits_do_not_count_as_streak() {
        let mut b = EntryBrake::new(cfg_streak());
        b.record_exit(10, true, 100.0, 99.0);
        b.record_exit(11, false, 99.0, 100.0);
        assert!(b.check_entry(12).is_ok());
    }

    #[test]
    fn rolling_drawdown_needs_min_trades() {
        // dua trade rugi 3% = drawdown ~5.9%, tetapi baru 2 trade
        let mut b = EntryBrake::new(cfg_dd());
        b.record_exit(10, false, 100.0, 97.0);
        b.record_exit(11, false, 97.0, 94.09);
        assert!(b.check_entry(12).is_ok(), "< dd_min_trades tidak mengunci");
        // trade ketiga datar: sekarang 3 trade dan drawdown tetap >= 5%
        b.record_exit(12, false, 94.09, 94.09);
        assert_eq!(b.check_entry(13), Err(REASON_DRAWDOWN));
    }

    #[test]
    fn rolling_drawdown_lock_boundary() {
        let mut b = EntryBrake::new(cfg_dd());
        b.record_exit(10, false, 100.0, 100.0);
        b.record_exit(11, false, 100.0, 100.0);
        b.record_exit(12, false, 100.0, 94.0);
        // terkunci bar 13..=36 (24 bar), bebas di 37
        assert!(b.check_entry(13).is_err());
        assert!(b.check_entry(36).is_err());
        assert!(b.check_entry(37).is_ok(), "1 bar setelah kunci habis");
    }

    #[test]
    fn drawdown_below_threshold_or_outside_window_does_not_lock() {
        let mut b = EntryBrake::new(cfg_dd());
        b.record_exit(10, false, 100.0, 96.0);
        b.record_exit(11, false, 96.0, 96.0);
        b.record_exit(12, false, 96.0, 96.0);
        assert!(b.check_entry(13).is_ok(), "4% < 5%");

        let mut b = EntryBrake::new(cfg_dd());
        b.record_exit(0, false, 100.0, 90.0);
        b.record_exit(100, false, 90.0, 90.0);
        b.record_exit(101, false, 90.0, 90.0);
        b.record_exit(102, false, 90.0, 90.0);
        assert!(
            b.check_entry(103).is_ok(),
            "kerugian lama di luar jendela 72 bar"
        );
    }

    #[test]
    fn lock_keeps_max_deadline() {
        let mut b = EntryBrake::new(EntryBrakeConfig {
            cooldown_bars: 0,
            ..Default::default()
        });
        b.record_exit(10, false, 100.0, 100.0);
        b.record_exit(11, false, 100.0, 100.0);
        // drawdown lock sampai 12 + 24 + 1 = 37
        b.record_exit(12, true, 100.0, 90.0);
        assert_eq!(b.state().locked_until_bar, Some(37));
        // stop kedua memberi kunci lebih pendek (13 + 12 + 1 = 26) tetapi drawdown
        // juga memicu lagi (14 + 24 + 1 = 39)
        b.record_exit(13, true, 90.0, 89.0);
        let until = b.state().locked_until_bar.unwrap();
        assert!(until >= 37);
        // kunci yang lebih pendek tidak boleh memperpendek yang ada
        let before = b.state().locked_until_bar;
        let mut c = EntryBrake::restore(
            cfg_streak(),
            EntryBrakeState {
                locked_until_bar: Some(500),
                lock_reason: Some(REASON_DRAWDOWN.into()),
                ..Default::default()
            },
        );
        c.record_exit(20, true, 100.0, 99.0);
        c.record_exit(21, true, 99.0, 98.0);
        assert_eq!(c.state().locked_until_bar, Some(500));
        assert_eq!(c.check_entry(499), Err(REASON_DRAWDOWN));
        assert!(c.check_entry(500).is_ok());
        assert_eq!(b.state().locked_until_bar, before);
    }

    #[test]
    fn history_is_pruned() {
        let mut b = EntryBrake::new(cfg_cooldown(0));
        for i in 0..500 {
            b.record_exit(i, false, 100.0, 100.0);
        }
        let keep = 72;
        assert_eq!(b.state().exits.len(), keep);
        assert_eq!(
            b.state().exits.first().unwrap().bar_index,
            500 - keep as u64
        );
    }

    #[test]
    fn non_finite_equity_is_fail_safe() {
        for (before, after) in [
            (f64::NAN, 100.0),
            (100.0, f64::NAN),
            (0.0, 100.0),
            (-5.0, 100.0),
            (f64::INFINITY, 100.0),
            (100.0, f64::NEG_INFINITY),
        ] {
            let mut b = EntryBrake::new(cfg_dd());
            b.record_exit(1, false, 100.0, 100.0);
            b.record_exit(2, false, 100.0, 100.0);
            b.record_exit(3, false, before, after);
            assert!(b.check_entry(4).is_err(), "{before} {after}");
            assert!(b.state().exits.iter().all(|e| e.return_pct.is_finite()));
        }
    }

    #[test]
    fn exits_and_state_do_not_panic_on_huge_bar() {
        let mut b = EntryBrake::new(Default::default());
        b.record_exit(u64::MAX, true, 100.0, 99.0);
        b.record_exit(u64::MAX, true, 99.0, 98.0);
        assert!(b.check_entry(u64::MAX).is_err());
    }

    #[test]
    fn persistence_roundtrip() {
        let dir = tmp_dir("brake-roundtrip");
        let path = dir.join("entry_brake.toml");
        assert_eq!(EntryBrakeState::load(&path).unwrap(), None);

        let mut b = EntryBrake::new(Default::default());
        b.record_exit(10, true, 100.0, 99.0);
        b.record_exit(12, true, 99.0, 97.0);
        let s = b.state();
        s.save(&path).unwrap();
        let loaded = EntryBrakeState::load(&path).unwrap().unwrap();
        assert_eq!(loaded, s);
        let r = EntryBrake::restore(Default::default(), loaded);
        assert_eq!(r.check_entry(13), b.check_entry(13));
        assert_eq!(r.check_entry(30), b.check_entry(30));

        // state kosong juga bisa disimpan dan dimuat
        let empty = EntryBrakeState::default();
        empty.save(&path).unwrap();
        assert_eq!(EntryBrakeState::load(&path).unwrap(), Some(empty));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::write(&path, "exits = 5").unwrap();
        assert!(EntryBrakeState::load(&path).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn persistence_rejects_unsafe_targets() {
        let dir = tmp_dir("brake-unsafe");
        let s = EntryBrakeState::default();

        let big = dir.join("big.toml");
        std::fs::write(&big, vec![b'a'; 1024 * 1024 + 1]).unwrap();
        assert!(EntryBrakeState::load(&big).is_err());

        let d = dir.join("dir.toml");
        std::fs::create_dir_all(&d).unwrap();
        assert!(s.save(&d).is_err());
        assert!(EntryBrakeState::load(&d).is_err());

        #[cfg(unix)]
        {
            use std::ffi::CString;
            let target = dir.join("victim.toml");
            std::fs::write(&target, "jangan-diubah").unwrap();
            let link = dir.join("link.toml");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(s.save(&link).is_err());
            assert!(EntryBrakeState::load(&link).is_err());
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "jangan-diubah");

            let dangling = dir.join("dangling.toml");
            std::os::unix::fs::symlink(dir.join("missing.toml"), &dangling).unwrap();
            assert!(s.save(&dangling).is_err());
            assert!(!dir.join("missing.toml").exists());

            let fifo = dir.join("state.fifo");
            let c = CString::new(fifo.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert!(EntryBrakeState::load(&fifo).is_err());
            assert!(s.save(&fifo).is_err());
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
