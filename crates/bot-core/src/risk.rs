//! Pengaman risiko. Semua order harus lewat sini sebelum dikirim ke bursa.
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::RiskConfig;

/// Bagian `RiskGuard` yang harus bertahan saat restart, supaya batas drawdown total dan
/// kill switch tidak bisa direset dengan me-restart bot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RiskState {
    pub start_equity: f64,
    pub killed: bool,
    /// Ekuitas akun saat bot mulai, dipakai engine bila `bot_capital` aktif. Tanpa ini,
    /// restart membuat ekuitas bot kembali ke `bot_capital` penuh dan drawdown ter-reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_baseline: Option<f64>,
}

impl RiskState {
    /// `Ok(None)` bila file belum ada. File rusak adalah error, bukan state kosong.
    pub fn load(path: impl AsRef<Path>) -> Result<Option<Self>, String> {
        let path = path.as_ref();
        match std::fs::read_to_string(path) {
            Ok(s) => toml::from_str(&s)
                .map(Some)
                .map_err(|e| format!("state risiko rusak di {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("gagal membaca {}: {e}", path.display())),
        }
    }

    /// Tulis ke file sementara lalu rename, supaya crash di tengah tidak meninggalkan file setengah.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref();
        let err = |e: &dyn std::fmt::Display| format!("gagal menyimpan {}: {e}", path.display());
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| err(&e))?;
        }
        let text = toml::to_string(self).map_err(|e| err(&e))?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text).map_err(|e| err(&e))?;
        std::fs::rename(&tmp, path).map_err(|e| err(&e))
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
    open_positions: u32,
    killed: bool,
}

impl RiskGuard {
    pub fn new(cfg: RiskConfig, equity: f64) -> Self {
        Self {
            cfg,
            start_equity: equity,
            day_start_equity: equity,
            open_positions: 0,
            killed: false,
        }
    }

    /// Lanjutkan dari state tersimpan. Modal awal tetap yang lama; awal hari = ekuitas sekarang.
    pub fn restore(cfg: RiskConfig, state: RiskState, equity: f64) -> Self {
        let mut g = Self::new(cfg, state.start_equity);
        g.day_start_equity = equity;
        g.killed = state.killed;
        g
    }

    pub fn state(&self) -> RiskState {
        RiskState {
            start_equity: self.start_equity,
            killed: self.killed,
            account_baseline: None,
        }
    }

    /// Panggil saat pergantian hari (UTC) dengan ekuitas saat itu.
    pub fn new_day(&mut self, equity: f64) {
        self.day_start_equity = equity;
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

    /// Ukuran posisi supaya rugi sampai stop = risk_per_trade x ekuitas (sudah termasuk biaya dua sisi).
    pub fn position_size(&self, equity: f64, entry: f64, stop: f64) -> f64 {
        let per_unit = (entry - stop) + entry * self.cfg.fee_rate * 2.0;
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
        }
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
        };
        s.save(&path).unwrap();
        assert_eq!(RiskState::load(&path).unwrap(), Some(s));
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
}
