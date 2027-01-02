//! Perintah khusus pemilik untuk menyalakan bot kembali setelah kill switch (2B.4).
//!
//! Mempertahankan `accrued_sell_tax` agar pajak jual terutang tidak terhapus, mencatat titik awal
//! ekuitas baru, dan menulis `risk_state.toml` secara atomik di bawah kunci lintas proses.
//!
//! Jalankan:
//!   cargo run -p bot-core --bin bot-reset-kill -- --config config/bot.toml --equity 9500 --confirm
//! Bila `bot_capital` aktif di config, wajib sertakan `--account-equity <saldo akun USDT>`.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bot_core::{
    config::BotConfig,
    risk::{RiskState, lock_state_file_with_timeout},
};

const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const SECS_PER_DAY: u64 = 86_400;

#[derive(Debug, PartialEq)]
struct Args {
    config: String,
    equity: f64,
    account_equity: Option<f64>,
    confirm: bool,
}

fn parse_pos(flag: &str, v: Option<&String>) -> Result<f64, String> {
    let raw = v.ok_or_else(|| format!("{flag} butuh nilai"))?;
    let val: f64 = raw
        .parse()
        .map_err(|_| format!("{flag} harus berupa angka: {raw}"))?;
    if !(val.is_finite() && val > 0.0) {
        return Err(format!("{flag} harus bilangan berhingga > 0"));
    }
    Ok(val)
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut config = "config/bot.toml".to_string();
    let mut equity: Option<f64> = None;
    let mut account_equity: Option<f64> = None;
    let mut confirm = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--config" => {
                config = it
                    .next()
                    .ok_or_else(|| "--config butuh path".to_string())?
                    .clone();
            }
            "--equity" => equity = Some(parse_pos("--equity", it.next())?),
            "--account-equity" => account_equity = Some(parse_pos("--account-equity", it.next())?),
            "--confirm" => confirm = true,
            other => return Err(format!("argumen tidak dikenal: {other}")),
        }
    }
    if !confirm {
        return Err("wajib sertakan --confirm untuk mereset kill switch".into());
    }
    let equity = equity.ok_or_else(|| "wajib sertakan --equity <USDT>".to_string())?;
    Ok(Args {
        config,
        equity,
        account_equity,
        confirm,
    })
}

fn build_reset_state(
    prev: Option<&RiskState>,
    equity: f64,
    bot_capital: Option<f64>,
    account_equity: Option<f64>,
    today_utc: u64,
) -> Result<RiskState, String> {
    if !(equity.is_finite() && equity > 0.0) {
        return Err("equity harus bilangan berhingga > 0".into());
    }
    let account_baseline = match bot_capital {
        Some(cap) => {
            let acc = account_equity.ok_or_else(|| {
                "bot_capital aktif di config; wajib sertakan --account-equity <USDT>".to_string()
            })?;
            if !(acc.is_finite() && acc >= cap) {
                return Err(format!(
                    "--account-equity ({acc}) harus >= bot_capital ({cap})"
                ));
            }
            Some(acc)
        }
        None => {
            if account_equity.is_some() {
                return Err("--account-equity hanya dipakai bila bot_capital aktif".into());
            }
            None
        }
    };
    let accrued_sell_tax = prev.map_or(0.0, |p| {
        if p.accrued_sell_tax.is_finite() && p.accrued_sell_tax >= 0.0 {
            p.accrued_sell_tax
        } else {
            0.0
        }
    });
    Ok(RiskState {
        start_equity: equity,
        killed: false,
        account_baseline,
        bot_capital,
        daily_utc_day: Some(today_utc),
        daily_start_equity: Some(equity),
        accrued_sell_tax,
    })
}

fn run() -> Result<(), String> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&raw_args)?;
    let cfg =
        BotConfig::from_file(&args.config).map_err(|e| format!("gagal memuat config: {e}"))?;
    let state_path = Path::new(&cfg.strategy.state_path);
    let _lock = lock_state_file_with_timeout(state_path, LOCK_TIMEOUT)
        .map_err(|e| format!("gagal mengunci state: {e}"))?;
    let prev = RiskState::load(state_path)?;
    let today_utc = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / SECS_PER_DAY);
    let next = build_reset_state(
        prev.as_ref(),
        args.equity,
        cfg.strategy.bot_capital,
        args.account_equity,
        today_utc,
    )?;
    if let Some(p) = &prev {
        println!(
            "state lama: start_equity={} killed={} accrued_sell_tax={} bot_capital={:?} account_baseline={:?}",
            p.start_equity, p.killed, p.accrued_sell_tax, p.bot_capital, p.account_baseline
        );
    } else {
        println!("state lama: belum ada");
    }
    next.save(state_path)?;
    println!(
        "state baru disimpan ke {}: start_equity={} killed=false daily_utc_day={} accrued_sell_tax={}",
        state_path.display(),
        next.start_equity,
        today_utc,
        next.accrued_sell_tax
    );
    Ok(())
}

fn main() {
    if let Err(msg) = run() {
        eprintln!("bot-reset-kill: {msg}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn requires_confirm_and_positive_equity() {
        assert!(parse_args(&s(&["--equity", "1000"])).is_err());
        assert!(parse_args(&s(&["--confirm"])).is_err());
        assert!(parse_args(&s(&["--equity", "0", "--confirm"])).is_err());
        assert!(parse_args(&s(&["--equity", "nan", "--confirm"])).is_err());
        assert!(parse_args(&s(&["--equity", "1000", "--confirm"])).is_ok());
    }

    #[test]
    fn preserves_accrued_tax_and_enforces_bot_capital() {
        let prev = RiskState {
            start_equity: 10_000.0,
            killed: true,
            account_baseline: None,
            bot_capital: None,
            daily_utc_day: Some(100),
            daily_start_equity: Some(9_500.0),
            accrued_sell_tax: 123.45,
        };
        let next = build_reset_state(Some(&prev), 9_000.0, None, None, 200).unwrap();
        assert!(!next.killed);
        assert_eq!(next.start_equity, 9_000.0);
        assert_eq!(next.daily_utc_day, Some(200));
        assert_eq!(next.daily_start_equity, Some(9_000.0));
        assert_eq!(next.accrued_sell_tax, 123.45);

        // Bila bot_capital diset, --account-equity wajib dan >= bot_capital.
        assert!(build_reset_state(Some(&prev), 1_000.0, Some(1_000.0), None, 200).is_err());
        assert!(build_reset_state(Some(&prev), 1_000.0, Some(1_000.0), Some(900.0), 200).is_err());
        let capped =
            build_reset_state(Some(&prev), 1_000.0, Some(1_000.0), Some(5_000.0), 200).unwrap();
        assert_eq!(capped.bot_capital, Some(1_000.0));
        assert_eq!(capped.account_baseline, Some(5_000.0));
    }
}
