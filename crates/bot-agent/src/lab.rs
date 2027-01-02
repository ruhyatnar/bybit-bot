//! Logika uji agen tanpa Rig: validasi parameter, batas percobaan, backtest NautilusTrader
//! pada 80% data pertama, dan pencatatan tiap percobaan ke PostgreSQL (best-effort).
//!
//! Kebijakan pencatatan: setiap backtest yang benar-benar dijalankan dicatat, baik berhasil
//! maupun gagal. Parameter tidak valid dan percobaan ke-9 dan seterusnya ditolak sebelum
//! backtest berjalan dan tidak memakai jatah, tetapi dicatat sebagai baris tanpa hasil
//! (kolom hasil NULL, `error` berisi alasan penolakan).

use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use bot_core::config::{BotConfig, Mode};
use bot_db::{NewTrial, PgPool, TrialResult};
use bot_engine::{Bar, backtest, data};

/// Batas percobaan per sesi, dipaksa di kode (bukan hanya di prompt).
pub const MAX_TRIALS: u32 = 8;
/// Batas data latih tetap (3.1): 2025-11-23T00:00:00Z dalam nanodetik.
/// Menambah lilin baru setelah tanggal ini tidak mengubah data yang terlihat agen.
pub const TRAIN_CUTOFF_NS: u64 = 1_763_856_000_000_000_000;
/// Ambang untuk membedakan timestamp epoch nyata dari data sintetis tes unit.
const REAL_EPOCH_THRESHOLD_NS: u64 = 1_000_000_000_000_000_000;

pub struct Lab {
    cfg: BotConfig,
    /// Hanya bar sebelum batas tanggal 3.1 (atau 80% pertama untuk data sintetis).
    /// Holdout tidak pernah disimpan di sini.
    bars: Vec<Bar>,
    data_path: String,
    pool: Option<PgPool>,
    session_id: String,
    used: AtomicU32,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// 80% pertama; 20% terakhir (holdout) dibuang dan tidak pernah sampai ke tool.
pub fn train_split<T: Clone>(all: &[T]) -> Vec<T> {
    all[..all.len() * 8 / 10].to_vec()
}

/// Filter bar sebelum `TRAIN_CUTOFF_NS` bila data memakai timestamp epoch nyata (>= 2001).
/// Untuk data sintetis ber-timestamp kecil, kembali ke `train_split` (80% pertama).
pub fn train_split_bars(all: &[Bar]) -> Vec<Bar> {
    let uses_real_epoch = all
        .last()
        .is_some_and(|b| b.ts_event.as_u64() >= REAL_EPOCH_THRESHOLD_NS);
    if uses_real_epoch {
        all.iter()
            .filter(|b| b.ts_event.as_u64() < TRAIN_CUTOFF_NS)
            .cloned()
            .collect()
    } else {
        train_split(all)
    }
}

pub fn valid_params(fast: u32, slow: u32) -> bool {
    fast > 0 && fast < slow && slow <= 400
}

const PARAMS_REJECTED: &str = "parameter ditolak: butuh 0 < fast < slow <= 400";

fn limit_rejected() -> String {
    format!("ditolak: batas {MAX_TRIALS} percobaan per sesi sudah tercapai")
}

/// Validasi murni: parameter dulu, lalu batas percobaan (`used` = jatah terpakai).
pub fn validate_trial(fast: u32, slow: u32, used: u32) -> Result<(), String> {
    if !valid_params(fast, slow) {
        return Err(PARAMS_REJECTED.into());
    }
    if used >= MAX_TRIALS {
        return Err(limit_rejected());
    }
    Ok(())
}

pub fn to_trial_result(r: &backtest::Report) -> TrialResult {
    TrialResult {
        return_pct: r.return_pct,
        max_drawdown_pct: r.max_drawdown_pct,
        trades: r.trades as i32,
        wins: r.wins as i32,
        win_rate: r.win_rate,
        sharpe: r.sharpe,
        net_pnl: r.net_pnl,
        total_fees: r.total_fees,
        killed: r.killed,
    }
}

impl Lab {
    /// `cfg` dari file config lokal. Mode dipaksa backtest, modal bot dikosongkan, dan
    /// `state_path` diarahkan ke direktori sementara (backtest tidak memakainya).
    pub fn new(
        mut cfg: BotConfig,
        all_bars: &[Bar],
        data_path: String,
        pool: Option<PgPool>,
    ) -> Self {
        cfg.mode = Mode::Backtest;
        cfg.strategy.bot_capital = None;
        cfg.strategy.state_path = std::env::temp_dir()
            .join("bot-agent-unused-risk-state.toml")
            .to_string_lossy()
            .into_owned();
        let started = now_ms();
        Self {
            cfg,
            bars: train_split_bars(all_bars),
            data_path,
            pool,
            session_id: format!("{started:x}-{:x}", std::process::id()),
            used: AtomicU32::new(0),
        }
    }

    pub fn bar_count(&self) -> usize {
        self.bars.len()
    }

    /// Ambil satu jatah percobaan secara atomik. False bila sudah `MAX_TRIALS`.
    fn reserve(&self) -> bool {
        self.used
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_TRIALS).then_some(n + 1)
            })
            .is_ok()
    }

    pub async fn run_trial(&self, fast: u32, slow: u32) -> String {
        if let Err(reason) = validate_trial(fast, slow, 0) {
            return self.reject(fast, slow, reason).await;
        }
        if !self.reserve() {
            return self.reject(fast, slow, limit_rejected()).await;
        }
        let started_at_ms = now_ms();
        let mut cfg = self.cfg.clone();
        cfg.strategy.ema_fast = fast as usize;
        cfg.strategy.ema_slow = slow as usize;
        let bars = self.bars.clone();
        // BacktestEngine memakai Rc (bukan Send): buat dan buang di thread blocking.
        let outcome = tokio::task::spawn_blocking(move || backtest::run(&cfg, bars))
            .await
            .map_err(|e| anyhow::anyhow!("backtest berhenti tak terduga: {e}"))
            .and_then(|r| r);
        let finished_at_ms = now_ms();

        let (result, error) = match &outcome {
            Ok(r) => (Some(to_trial_result(r)), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let note = self
            .record(self.new_trial(fast, slow, started_at_ms, finished_at_ms, result, error))
            .await;

        match outcome {
            Ok(r) => format!(
                "EMA {fast}/{slow}: return {:.2}%, max drawdown {:.2}%, trades {}, win rate {:.0}%, \
                 Sharpe {:.2}, biaya {:.2} USDT, kill switch {}.{note}",
                r.return_pct,
                r.max_drawdown_pct,
                r.trades,
                r.win_rate,
                r.sharpe,
                r.total_fees,
                if r.killed { "aktif" } else { "tidak aktif" },
            ),
            Err(e) => format!("backtest EMA {fast}/{slow} gagal: {e}.{note}"),
        }
    }

    fn new_trial(
        &self,
        fast: u32,
        slow: u32,
        started_at_ms: i64,
        finished_at_ms: i64,
        result: Option<TrialResult>,
        error: Option<String>,
    ) -> NewTrial {
        NewTrial {
            session_id: self.session_id.clone(),
            started_at_ms,
            finished_at_ms,
            ema_fast: i32::try_from(fast).unwrap_or(i32::MAX),
            ema_slow: i32::try_from(slow).unwrap_or(i32::MAX),
            params_json: format!("{{\"ema_fast\":{fast},\"ema_slow\":{slow}}}"),
            data_path: self.data_path.clone(),
            bars: self.bars.len() as i32,
            result,
            error,
        }
    }

    /// Catat penolakan (hasil NULL) dan kembalikan pesan untuk agen; kegagalan DB hanya di log.
    async fn reject(&self, fast: u32, slow: u32, reason: String) -> String {
        let now = now_ms();
        let note = self
            .record(self.new_trial(fast, slow, now, now, None, Some(reason.clone())))
            .await;
        format!("{reason}{note}")
    }

    /// Catat ke DB bila ada. Kegagalan tidak menghentikan percobaan; kembalikan catatan singkat.
    async fn record(&self, trial: NewTrial) -> &'static str {
        let Some(pool) = &self.pool else {
            return " (tidak dicatat: DB tidak tersedia)";
        };
        match bot_db::insert_trial(pool, &trial).await {
            Ok(_) => "",
            Err(e) => {
                eprintln!("bot-agent: gagal mencatat percobaan ke DB: {e}");
                " (tidak dicatat: gagal menulis ke DB)"
            }
        }
    }
}

pub fn load_bars(cfg: &BotConfig, path: &str) -> anyhow::Result<Vec<Bar>> {
    data::load_csv(path, data::bar_type(data::instrument_id(&cfg.symbol)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/bot.example.toml");

    /// CSV 1 jam sintetis: turun pelan, naik, turun lagi; diulang.
    fn synthetic_csv(cycles: usize) -> String {
        let mut closes = vec![];
        for k in 0..cycles {
            let base = 40_000.0 + k as f64 * 100.0;
            closes.extend((0..15).map(|i| base - i as f64 * 20.0));
            closes.extend((0..15).map(|i| base - 280.0 + i as f64 * 120.0));
            closes.extend((0..15).map(|i| base + 1400.0 - i as f64 * 60.0));
        }
        let t0: u64 = 1_704_067_200_000;
        let mut prev = closes[0];
        let mut out = String::from("ts,open,high,low,close,volume\n");
        for (i, c) in closes.iter().enumerate() {
            let (hi, lo) = (prev.max(*c) * 1.002, prev.min(*c) * 0.998);
            out += &format!("{},{prev},{hi},{lo},{c},10\n", t0 + i as u64 * 3_600_000);
            prev = *c;
        }
        out
    }

    fn lab(pool: Option<PgPool>) -> (Lab, usize) {
        let cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
        let bt = data::bar_type(data::instrument_id(&cfg.symbol));
        let all = data::parse_csv(&synthetic_csv(4), bt).unwrap();
        let n = all.len();
        (Lab::new(cfg, &all, "synthetic.csv".into(), pool), n)
    }

    #[test]
    fn validates_params() {
        assert!(valid_params(20, 50));
        assert!(valid_params(1, 400));
        assert!(!valid_params(0, 5));
        assert!(!valid_params(5, 5));
        assert!(!valid_params(50, 20));
        assert!(!valid_params(5, 401));
    }

    #[test]
    fn validate_trial_gives_reason() {
        assert_eq!(validate_trial(20, 50, 0), Ok(()));
        assert_eq!(validate_trial(20, 50, MAX_TRIALS - 1), Ok(()));
        for (f, s) in [(0, 5), (5, 5), (50, 20), (5, 401)] {
            let e = validate_trial(f, s, 0).unwrap_err();
            assert!(e.starts_with("parameter ditolak"), "{e}");
        }
        let e = validate_trial(20, 50, MAX_TRIALS).unwrap_err();
        assert!(e.contains("batas 8 percobaan"), "{e}");
    }

    #[test]
    fn rejected_trial_row_has_no_result() {
        let (lab, _) = lab(None);
        let t = lab.new_trial(0, 5, 1, 1, None, Some("x".into()));
        assert!(t.result.is_none());
        assert_eq!((t.ema_fast, t.ema_slow), (0, 5));
        assert_eq!(t.params_json, "{\"ema_fast\":0,\"ema_slow\":5}");
        assert_eq!(t.bars as usize, lab.bar_count());
    }

    #[test]
    fn holdout_never_reaches_tool() {
        let all: Vec<u32> = (0..100).collect();
        let train = train_split(&all);
        assert_eq!(train.len(), 80);
        assert_eq!(train.last(), Some(&79));
        let (lab, n) = lab(None);
        // Data sintetis bertanggal 2024-01-01 seluruhnya sebelum batas tetap 2025-11-23 UTC.
        assert_eq!(lab.bar_count(), n);
        assert!(
            lab.bars
                .iter()
                .all(|b| b.ts_event.as_u64() < TRAIN_CUTOFF_NS)
        );
    }

    #[test]
    fn fixed_date_cutoff_ignores_appended_bars() {
        let cfg = BotConfig::from_toml_str(EXAMPLE).unwrap();
        let bt = data::bar_type(data::instrument_id(&cfg.symbol));
        let before_ms = (TRAIN_CUTOFF_NS / 1_000_000) - 3_600_000 * 3;
        let mut csv = String::from("ts,open,high,low,close,volume\n");
        for i in 0..5u64 {
            let ts = before_ms + i * 3_600_000;
            csv.push_str(&format!("{ts},100,101,99,100,1\n"));
        }
        let base_bars = data::parse_csv(&csv, bt).unwrap();
        let mut extended_csv = csv.clone();
        for i in 5..10u64 {
            let ts = before_ms + i * 3_600_000;
            extended_csv.push_str(&format!("{ts},100,101,99,100,1\n"));
        }
        let extended_bars = data::parse_csv(&extended_csv, bt).unwrap();
        let a = train_split_bars(&base_bars);
        let b = train_split_bars(&extended_bars);
        assert_eq!(a.len(), 2);
        assert_eq!(a, b);
    }

    #[test]
    fn counter_refuses_ninth_trial() {
        let (lab, _) = lab(None);
        for _ in 0..MAX_TRIALS {
            assert!(lab.reserve());
        }
        assert!(!lab.reserve());
        assert!(!lab.reserve());
    }

    #[test]
    fn forces_safe_config() {
        let (lab, _) = lab(None);
        assert_eq!(lab.cfg.mode, Mode::Backtest);
        assert_eq!(lab.cfg.strategy.bot_capital, None);
        assert_ne!(lab.cfg.strategy.state_path, "state/risk_state.toml");
    }

    #[test]
    fn maps_report_to_trial_result() {
        let r = backtest::Report {
            bars: 10,
            start_equity: 1000.0,
            end_equity: 1100.0,
            net_pnl: 100.0,
            return_pct: 10.0,
            buy_and_hold_return_pct: 5.0,
            trades: 4,
            wins: 3,
            win_rate: 75.0,
            total_fees: 2.5,
            total_sell_tax: 0.0,
            traded_notional: 2500.0,
            max_drawdown_pct: 3.0,
            sharpe: 1.2,
            stop_fills: 1,
            rejections: 0,
            killed: true,
        };
        let t = to_trial_result(&r);
        assert_eq!((t.trades, t.wins, t.killed), (4, 3, true));
        assert_eq!(
            (t.return_pct, t.net_pnl, t.total_fees, t.sharpe),
            (10.0, 100.0, 2.5, 1.2)
        );
        assert_eq!((t.max_drawdown_pct, t.win_rate), (3.0, 75.0));
    }

    #[tokio::test]
    async fn runs_backtest_without_db_and_enforces_limit() {
        let (lab, _) = lab(None);
        let out = lab.run_trial(3, 8).await;
        assert!(out.starts_with("EMA 3/8: return"), "{out}");
        assert!(out.contains("tidak dicatat: DB tidak tersedia"), "{out}");
        assert!(lab.run_trial(8, 3).await.starts_with("parameter ditolak"));
        // Parameter tidak valid tidak memakai jatah.
        for _ in 1..MAX_TRIALS {
            assert!(lab.run_trial(3, 8).await.starts_with("EMA 3/8"));
        }
        let refused = lab.run_trial(3, 8).await;
        assert!(refused.contains("batas 8 percobaan"), "{refused}");
    }

    #[tokio::test]
    #[ignore = "butuh PostgreSQL: set DATABASE_URL dan jalankan `sqlx migrate run` lebih dulu"]
    async fn records_trial_in_db() {
        let pool = bot_db::pool_from_env().expect("DATABASE_URL tidak tersedia");
        let (lab, _) = lab(Some(pool));
        let out = lab.run_trial(3, 8).await;
        assert!(!out.contains("tidak dicatat"), "{out}");
    }

    #[tokio::test]
    #[ignore = "butuh PostgreSQL: set DATABASE_URL dan jalankan `sqlx migrate run` lebih dulu"]
    async fn records_rejected_trials_in_db() {
        let pool = bot_db::pool_from_env().expect("DATABASE_URL tidak tersedia");
        let (lab, _) = lab(Some(pool));
        let out = lab.run_trial(0, 5).await;
        assert!(
            out.starts_with("parameter ditolak") && !out.contains("tidak dicatat"),
            "{out}"
        );
        for _ in 0..MAX_TRIALS {
            assert!(lab.reserve());
        }
        let out = lab.run_trial(3, 8).await;
        assert!(
            out.contains("batas 8 percobaan") && !out.contains("tidak dicatat"),
            "{out}"
        );
    }
}
