use serde::Deserialize;
use std::path::Path;

use crate::brake::EntryBrakeConfig;

/// Mode jalan bot. Bawaannya Demo; Live harus dinyalakan dengan sengaja dua kali.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Backtest,
    #[default]
    Demo,
    Live,
}

impl Mode {
    /// Nama mode seperti di config dan kolom `mode` DB; eksplisit agar tidak bergantung pada nama varian.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Backtest => "backtest",
            Mode::Demo => "demo",
            Mode::Live => "live",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct BotConfig {
    #[serde(default)]
    pub mode: Mode,
    pub symbol: String,
    pub timeframe: String,
    pub risk: RiskConfig,
    #[serde(default)]
    pub strategy: StrategyConfig,
}

/// Parameter strategi EMA cross (spot BTCUSDT, long-only).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct StrategyConfig {
    pub ema_fast: usize,
    pub ema_slow: usize,
    /// Jarak stop-loss di bawah harga masuk, misalnya 0.02 = 2%.
    pub stop_loss_pct: f64,
    /// Bar yang lebih tua dari ini (dalam jumlah interval) dianggap basi dan tidak boleh dipakai masuk.
    pub max_data_age_intervals: u64,
    /// Modal awal backtest dalam USDT.
    pub initial_balance: f64,
    /// CSV hasil `research/fetch_klines.py`.
    pub data_path: String,
    /// File state RiskGuard (modal awal, kill switch) untuk demo/live. Tidak dipakai backtest.
    pub state_path: String,
    /// Batas modal bot (USDT) untuk demo/live agar dana pribadi di akun sama tidak terhitung.
    /// Kosong = pakai seluruh ekuitas akun (perilaku bawaan).
    #[serde(default)]
    pub bot_capital: Option<f64>,
    /// Aktifkan rem entry (2A.7): jeda setelah keluar, kunci stop beruntun, kunci drawdown bergulir.
    #[serde(default)]
    pub brake_enabled: bool,
    /// Parameter rem entry (2A.7); hanya menahan entry baru, tidak pernah menahan keluar/stop/kill.
    #[serde(default)]
    pub brake: EntryBrakeConfig,
}

impl Default for StrategyConfig {
    fn default() -> Self {
        Self {
            ema_fast: 20,
            ema_slow: 50,
            stop_loss_pct: 0.02,
            max_data_age_intervals: 2,
            initial_balance: 10_000.0,
            data_path: "data/BTCUSDT_1h.csv".into(),
            state_path: "state/risk_state.toml".into(),
            bot_capital: None,
            brake_enabled: false,
            brake: EntryBrakeConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
pub struct RiskConfig {
    /// Bagian saldo yang boleh hilang per trade, misalnya 0.005 = 0,5%.
    pub risk_per_trade: f64,
    /// Batas rugi harian dari saldo awal hari, misalnya 0.02 = 2%.
    pub max_daily_loss: f64,
    /// Batas rugi total dari modal awal bot sebelum kill switch, misalnya 0.10 = 10%.
    pub max_total_drawdown: f64,
    pub max_open_positions: u32,
    /// Biaya per order (Bybit spot non-VIP 0,1% = 0.001).
    pub fee_rate: f64,
    /// Pajak jual kripto atas nilai jual (PPh 22 bursa luar negeri, 0.01 = 1%; tidak dipotong bursa).
    #[serde(default)]
    pub sell_tax_rate: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("gagal membaca file konfigurasi: {0}")]
    Io(#[from] std::io::Error),
    #[error("konfigurasi tidak valid: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("nilai risiko tidak masuk akal: {0}")]
    Risk(&'static str),
    #[error("parameter strategi tidak valid: {0}")]
    Strategy(&'static str),
    #[error(
        "mode live ditolak: set LIVE_TRADING_ENABLED=true di lingkungan dan mode = \"live\" di konfigurasi"
    )]
    LiveNotEnabled,
}

impl BotConfig {
    pub fn from_toml_str(s: &str) -> Result<Self, ConfigError> {
        let cfg: BotConfig = toml::from_str(s)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::from_toml_str(&std::fs::read_to_string(path)?)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        let r = &self.risk;
        if !(0.0 < r.risk_per_trade && r.risk_per_trade <= 0.02) {
            return Err(ConfigError::Risk(
                "risk_per_trade harus di antara 0 dan 0.02",
            ));
        }
        if !(0.0 < r.max_daily_loss && r.max_daily_loss <= 0.10) {
            return Err(ConfigError::Risk(
                "max_daily_loss harus di antara 0 dan 0.10",
            ));
        }
        if !(0.0 < r.max_total_drawdown && r.max_total_drawdown <= 0.5) {
            return Err(ConfigError::Risk(
                "max_total_drawdown harus di antara 0 dan 0.5",
            ));
        }
        if r.max_open_positions == 0 {
            return Err(ConfigError::Risk("max_open_positions minimal 1"));
        }
        if !(0.0..0.01).contains(&r.fee_rate) {
            return Err(ConfigError::Risk("fee_rate harus di antara 0 dan 0.01"));
        }
        if !(r.sell_tax_rate.is_finite() && (0.0..=0.05).contains(&r.sell_tax_rate)) {
            return Err(ConfigError::Risk(
                "sell_tax_rate harus di antara 0 dan 0.05",
            ));
        }
        let s = &self.strategy;
        if s.ema_fast == 0 || s.ema_fast >= s.ema_slow {
            return Err(ConfigError::Strategy(
                "ema_fast harus > 0 dan lebih kecil dari ema_slow",
            ));
        }
        if !(s.stop_loss_pct > 0.0 && s.stop_loss_pct < 1.0) {
            return Err(ConfigError::Strategy(
                "stop_loss_pct harus di antara 0 dan 1",
            ));
        }
        if !(s.initial_balance > 0.0 && s.initial_balance.is_finite()) {
            return Err(ConfigError::Strategy("initial_balance harus > 0"));
        }
        if s.max_data_age_intervals == 0 {
            return Err(ConfigError::Strategy("max_data_age_intervals minimal 1"));
        }
        if s.state_path.trim().is_empty() {
            return Err(ConfigError::Strategy(
                "state_path tidak boleh kosong atau hanya spasi",
            ));
        }
        if let Some(cap) = s.bot_capital
            && !(cap.is_finite() && cap > 0.0)
        {
            return Err(ConfigError::Strategy(
                "bot_capital harus bilangan berhingga > 0",
            ));
        }
        if let Err(msg) = s.brake.validate() {
            return Err(ConfigError::Strategy(msg));
        }
        Ok(())
    }

    /// Mode yang benar-benar dipakai. Live hanya lolos jika `live_flag` (dari env
    /// LIVE_TRADING_ENABLED) bernilai "true"; selain itu ditolak, bukan diam-diam turun ke demo.
    pub fn effective_mode(&self, live_flag: Option<&str>) -> Result<Mode, ConfigError> {
        match self.mode {
            Mode::Live if live_flag == Some("true") => Ok(Mode::Live),
            Mode::Live => Err(ConfigError::LiveNotEnabled),
            other => Ok(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/bot.example.toml");

    #[test]
    fn mode_as_str_sama_dengan_nama_di_config() {
        for m in [Mode::Backtest, Mode::Demo, Mode::Live] {
            let s = EXAMPLE.replace("mode = \"demo\"", &format!("mode = \"{}\"", m.as_str()));
            assert_eq!(BotConfig::from_toml_str(&s).unwrap().mode, m);
        }
    }

    #[test]
    fn example_config_parses_and_defaults_to_demo() {
        let cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
        assert_eq!(cfg.mode, Mode::Demo);
        assert_eq!(cfg.effective_mode(None).unwrap(), Mode::Demo);
    }

    #[test]
    fn live_requires_env_flag() {
        let s = EXAMPLE.replace("mode = \"demo\"", "mode = \"live\"");
        let cfg = BotConfig::from_toml_str(&s).unwrap();
        assert!(matches!(
            cfg.effective_mode(None),
            Err(ConfigError::LiveNotEnabled)
        ));
        assert!(matches!(
            cfg.effective_mode(Some("1")),
            Err(ConfigError::LiveNotEnabled)
        ));
        assert_eq!(cfg.effective_mode(Some("true")).unwrap(), Mode::Live);
    }

    #[test]
    fn mode_tidak_dikenal_ditolak() {
        let s = EXAMPLE.replace("mode = \"demo\"", "mode = \"staging\"");
        assert!(BotConfig::from_toml_str(&s).is_err());
    }

    #[test]
    fn strategy_defaults_when_section_missing() {
        let s = EXAMPLE.replace("[strategy]", "[ignored]");
        let cfg: BotConfig = toml::from_str(&s).unwrap();
        assert_eq!(cfg.strategy, StrategyConfig::default());
        assert_eq!(cfg.strategy.ema_fast, 20);
        assert_eq!(cfg.strategy.ema_slow, 50);
        assert_eq!(cfg.strategy.data_path, "data/BTCUSDT_1h.csv");
    }

    #[test]
    fn rejects_fast_not_less_than_slow() {
        for (f, sl) in [(50, 50), (60, 50), (0, 50)] {
            let s = EXAMPLE
                .replace("ema_fast = 20", &format!("ema_fast = {f}"))
                .replace("ema_slow = 50", &format!("ema_slow = {sl}"));
            assert!(
                matches!(BotConfig::from_toml_str(&s), Err(ConfigError::Strategy(_))),
                "{f}/{sl}"
            );
        }
    }

    #[test]
    fn rejects_invalid_stop_pct() {
        for v in ["0.0", "1.0", "-0.1", "1.5"] {
            let s = EXAMPLE.replace("stop_loss_pct = 0.02", &format!("stop_loss_pct = {v}"));
            assert!(
                matches!(BotConfig::from_toml_str(&s), Err(ConfigError::Strategy(_))),
                "{v}"
            );
        }
    }

    #[test]
    fn rejects_reckless_risk() {
        let s = EXAMPLE.replace("risk_per_trade = 0.005", "risk_per_trade = 0.5");
        assert!(matches!(
            BotConfig::from_toml_str(&s),
            Err(ConfigError::Risk(_))
        ));
    }

    #[test]
    fn bot_capital_optional_and_valid() {
        let cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
        assert_eq!(cfg.strategy.bot_capital, None);

        let s = EXAMPLE.replace("# bot_capital = 1000.0", "bot_capital = 500.0");
        let cfg = BotConfig::from_toml_str(&s).unwrap();
        assert_eq!(cfg.strategy.bot_capital, Some(500.0));
    }

    #[test]
    fn rejects_invalid_bot_capital() {
        for raw in ["0.0", "-100.0", "nan", "inf", "-inf"] {
            let s = EXAMPLE.replace("# bot_capital = 1000.0", &format!("bot_capital = {raw}"));
            assert!(
                matches!(BotConfig::from_toml_str(&s), Err(ConfigError::Strategy(_))),
                "toml bot_capital = {raw}"
            );
        }
        for val in [0.0, -0.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
            cfg.strategy.bot_capital = Some(val);
            assert!(
                matches!(cfg.validate(), Err(ConfigError::Strategy(_))),
                "validate bot_capital = {val}"
            );
        }
    }

    #[test]
    fn brake_config_parsed_and_validated() {
        let cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
        assert!(cfg.strategy.brake_enabled);
        assert_eq!(cfg.strategy.brake.cooldown_bars, 1);
        assert_eq!(cfg.strategy.brake.stop_streak_count, 2);
        assert_eq!(cfg.strategy.brake.stop_streak_window, 24);
        assert_eq!(cfg.strategy.brake.stop_streak_lock, 12);
        assert_eq!(cfg.strategy.brake.dd_window_bars, 72);
        assert_eq!(cfg.strategy.brake.dd_min_trades, 3);
        assert!((cfg.strategy.brake.dd_threshold - 0.05).abs() < 1e-12);
        assert_eq!(cfg.strategy.brake.dd_lock_bars, 24);

        let bad = EXAMPLE.replace("stop_streak_count = 2", "stop_streak_count = 0");
        assert!(matches!(
            BotConfig::from_toml_str(&bad),
            Err(ConfigError::Strategy(_))
        ));
    }

    #[test]
    fn sell_tax_rate_validated_and_optional() {
        let cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
        assert!((cfg.risk.sell_tax_rate - 0.01).abs() < 1e-12);
        let without_tax = EXAMPLE.replace("sell_tax_rate = 0.01", "");
        let cfg = BotConfig::from_toml_str(&without_tax).unwrap();
        assert_eq!(cfg.risk.sell_tax_rate, 0.0);
        for bad in ["-0.01", "0.10", "nan"] {
            let s = EXAMPLE.replace("sell_tax_rate = 0.01", &format!("sell_tax_rate = {bad}"));
            assert!(
                matches!(BotConfig::from_toml_str(&s), Err(ConfigError::Risk(_))),
                "sell_tax_rate = {bad}"
            );
        }
    }

    #[test]
    fn rejects_empty_or_whitespace_state_path() {
        for raw in ["", "   ", "\t\n"] {
            let s = EXAMPLE.replace(
                "state_path = \"state/risk_state.toml\"",
                &format!("state_path = {raw:?}"),
            );
            assert!(
                matches!(BotConfig::from_toml_str(&s), Err(ConfigError::Strategy(_))),
                "state_path = {raw:?} seharusnya ditolak"
            );
        }
    }
}
