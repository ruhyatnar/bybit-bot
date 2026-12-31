//! Backtest strategi EMA + RiskGuard di BacktestEngine NautilusTrader, dengan biaya per order.

use std::{cell::RefCell, fmt, rc::Rc};

use bot_core::config::BotConfig;
use nautilus_backtest::{
    config::{BacktestEngineConfig, SimulatedVenueConfig},
    engine::BacktestEngine,
};
use nautilus_execution::models::fee::{FeeModelAny, MakerTakerFeeModel};
use nautilus_model::{
    accounts::Account,
    data::{Bar, Data},
    enums::{AccountType, BookType, OmsType},
    instruments::{Instrument, InstrumentAny},
    types::Money,
};
use rust_decimal::Decimal;

use crate::{
    data,
    strategy::{EmaRiskStrategy, Journal},
};

/// Bar per tahun untuk anualisasi Sharpe dari return per jam.
const BARS_PER_YEAR: f64 = 24.0 * 365.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub bars: usize,
    pub start_equity: f64,
    pub end_equity: f64,
    /// Setelah biaya dan pajak jual.
    pub net_pnl: f64,
    pub return_pct: f64,
    /// Return beli lalu simpan (setelah biaya masuk/keluar dan pajak jual).
    pub buy_and_hold_return_pct: f64,
    /// Posisi yang sudah ditutup.
    pub trades: usize,
    pub wins: usize,
    pub win_rate: f64,
    pub total_fees: f64,
    pub total_sell_tax: f64,
    pub traded_notional: f64,
    pub max_drawdown_pct: f64,
    pub sharpe: f64,
    pub stop_fills: usize,
    pub rejections: usize,
    pub killed: bool,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Bar diproses        : {}", self.bars)?;
        writeln!(f, "Ekuitas awal        : {:.2} USDT", self.start_equity)?;
        writeln!(f, "Ekuitas akhir       : {:.2} USDT", self.end_equity)?;
        writeln!(
            f,
            "Net PnL (stlh biaya): {:.2} USDT ({:+.2}%)",
            self.net_pnl, self.return_pct
        )?;
        writeln!(f, "Total biaya         : {:.2} USDT", self.total_fees)?;
        writeln!(f, "Total pajak jual    : {:.2} USDT", self.total_sell_tax)?;
        writeln!(
            f,
            "Beli lalu simpan    : {:+.2}%",
            self.buy_and_hold_return_pct
        )?;
        writeln!(f, "Volume ditradingkan : {:.2} USDT", self.traded_notional)?;
        writeln!(
            f,
            "Trade ditutup       : {} (menang {}, win rate {:.1}%)",
            self.trades, self.wins, self.win_rate
        )?;
        writeln!(f, "Keluar lewat stop   : {}", self.stop_fills)?;
        writeln!(f, "Max drawdown        : {:.2}%", self.max_drawdown_pct)?;
        writeln!(f, "Sharpe (tahunan)    : {:.2}", self.sharpe)?;
        writeln!(f, "Entry ditolak risk  : {}", self.rejections)?;
        write!(
            f,
            "Kill switch aktif   : {}",
            if self.killed { "ya" } else { "tidak" }
        )
    }
}

fn max_drawdown_pct(equity: &[f64]) -> f64 {
    let mut peak = f64::MIN;
    let mut worst = 0.0_f64;
    for &e in equity {
        peak = peak.max(e);
        if peak > 0.0 {
            worst = worst.max((peak - e) / peak);
        }
    }
    worst * 100.0
}

fn sharpe(equity: &[f64]) -> f64 {
    let rets: Vec<f64> = equity
        .windows(2)
        .filter(|w| w[0] > 0.0)
        .map(|w| w[1] / w[0] - 1.0)
        .collect();
    if rets.len() < 2 {
        return 0.0;
    }
    let n = rets.len() as f64;
    let mean = rets.iter().sum::<f64>() / n;
    let var = rets.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0);
    if var <= 0.0 {
        return 0.0;
    }
    mean / var.sqrt() * BARS_PER_YEAR.sqrt()
}

fn dec(v: f64) -> anyhow::Result<Decimal> {
    Decimal::try_from(v).map_err(|e| anyhow::anyhow!("nilai desimal tidak valid {v}: {e}"))
}

pub fn run(cfg: &BotConfig, bars: Vec<Bar>) -> anyhow::Result<Report> {
    anyhow::ensure!(!bars.is_empty(), "tidak ada bar untuk backtest");
    let pair = data::spot_instrument(&cfg.symbol)?;
    let (base, quote) = (pair.base_currency, pair.quote_currency);
    let instrument = InstrumentAny::CurrencyPair(pair);
    let instrument_id = instrument.id();
    let bar_type = data::bar_type(instrument_id);
    anyhow::ensure!(
        bars.iter().all(|b| b.bar_type == bar_type),
        "bar_type data tidak cocok dengan {bar_type}"
    );
    let start = cfg.strategy.initial_balance;
    let fee = dec(cfg.risk.fee_rate)?;

    let mut engine = BacktestEngine::new(BacktestEngineConfig::default())?;
    engine.add_venue(
        SimulatedVenueConfig::builder()
            .venue(instrument_id.venue)
            .oms_type(OmsType::Netting)
            .account_type(AccountType::Cash)
            .book_type(BookType::L1_MBP)
            .starting_balances(vec![Money::new(start, quote)])
            .fee_model(FeeModelAny::MakerTaker(MakerTakerFeeModel::new(fee, fee)).into())
            .bar_adaptive_high_low_ordering(true)
            .build()?,
    )?;
    engine.add_instrument(&instrument)?;

    let journal = Rc::new(RefCell::new(Journal::default()));
    engine.add_strategy(EmaRiskStrategy::new(
        instrument_id,
        bar_type,
        base,
        quote,
        cfg.risk,
        cfg.strategy.clone(),
        journal.clone(),
    ))?;
    let n_bars = bars.len();
    let first_close = bars[0].close.as_f64();
    let last_close = bars[n_bars - 1].close.as_f64();
    engine.add_data(bars.into_iter().map(Data::Bar).collect(), None, true, true)?;
    engine.run(None, None, None, false)?;

    let cache = engine.kernel_mut().cache();
    let cache = cache.borrow();
    let to_usdt = |m: &Money| {
        if m.currency == base {
            m.as_f64() * last_close
        } else {
            m.as_f64()
        }
    };
    let gross_end_equity: f64 = match cache.account_for_venue(&instrument_id.venue) {
        Some(acc) => acc.balances_total().values().map(to_usdt).sum(),
        None => anyhow::bail!("akun backtest tidak ditemukan"),
    };

    let j = journal.borrow();
    let end_equity = (gross_end_equity - j.total_sell_tax).max(0.0);
    let buy_and_hold_return_pct = if first_close > 0.0 {
        ((last_close * (1.0 - cfg.risk.fee_rate - cfg.risk.sell_tax_rate))
            / (first_close * (1.0 + cfg.risk.fee_rate))
            - 1.0)
            * 100.0
    } else {
        0.0
    };
    let curve: Vec<f64> = j.equity.iter().map(|(_, e)| *e).collect();
    let trades = j.trade_pnls.len();
    let wins = j.trade_pnls.iter().filter(|p| **p > 0.0).count();
    Ok(Report {
        bars: n_bars,
        start_equity: start,
        end_equity,
        net_pnl: end_equity - start,
        return_pct: (end_equity / start - 1.0) * 100.0,
        buy_and_hold_return_pct,
        trades,
        wins,
        win_rate: if trades > 0 {
            wins as f64 / trades as f64 * 100.0
        } else {
            0.0
        },
        total_fees: j.fees,
        total_sell_tax: j.total_sell_tax,
        traded_notional: j.notional,
        max_drawdown_pct: max_drawdown_pct(&curve),
        sharpe: sharpe(&curve),
        stop_fills: j.stop_fills,
        rejections: j.rejections.len(),
        killed: j.killed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_core::config::{RiskConfig, StrategyConfig};
    use nautilus_core::UnixNanos;
    use nautilus_model::types::{Price, Quantity};

    fn cfg(risk_per_trade: f64, max_total_drawdown: f64) -> BotConfig {
        BotConfig {
            mode: bot_core::config::Mode::Backtest,
            symbol: "BTCUSDT".into(),
            timeframe: "1h".into(),
            risk: RiskConfig {
                risk_per_trade,
                max_daily_loss: 0.10,
                max_total_drawdown,
                max_open_positions: 1,
                fee_rate: 0.001,
                sell_tax_rate: 0.0,
            },
            strategy: StrategyConfig {
                ema_fast: 3,
                ema_slow: 8,
                ..StrategyConfig::default()
            },
        }
    }

    const T0: u64 = 1_704_067_200_000_000_000; // 2024-01-01 UTC

    /// Bar dari deret harga tutup; open = close sebelumnya, high/low melebar 0,2%.
    fn bars(closes: &[f64]) -> Vec<Bar> {
        let bt = data::bar_type(data::instrument_id("BTCUSDT"));
        let mut prev = closes[0];
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let ts = UnixNanos::from(T0 + (i as u64 + 1) * data::HOUR_NS);
                let (hi, lo) = (prev.max(c) * 1.002, prev.min(c) * 0.998);
                let b = Bar::new(
                    bt,
                    Price::new(prev, 2),
                    Price::new(hi, 2),
                    Price::new(lo, 2),
                    Price::new(c, 2),
                    Quantity::new(10.0, 6),
                    ts,
                    ts,
                );
                prev = c;
                b
            })
            .collect()
    }

    /// Turun pelan, naik (cross up), lalu turun lagi (cross down). Diulang `n` kali.
    fn cycles(n: usize) -> Vec<f64> {
        let mut v = vec![];
        for k in 0..n {
            let base = 40_000.0 + k as f64 * 100.0;
            v.extend((0..15).map(|i| base - i as f64 * 20.0));
            v.extend((0..15).map(|i| base - 280.0 + i as f64 * 120.0));
            v.extend((0..15).map(|i| base + 1400.0 - i as f64 * 60.0));
        }
        v
    }

    #[test]
    fn backtest_report_fields() {
        let r = run(&cfg(0.005, 0.10), bars(&cycles(3))).unwrap();
        println!("{r}");
        assert_eq!(r.bars, 135);
        assert!(r.trades >= 2, "{r:?}");
        assert!(r.wins <= r.trades);
        assert!((r.net_pnl - (r.end_equity - r.start_equity)).abs() < 1e-6);
        assert!(r.max_drawdown_pct >= 0.0 && r.sharpe.is_finite());
        assert!(!r.killed);
    }

    #[test]
    fn backtest_applies_fee_01pct() {
        let r = run(&cfg(0.005, 0.10), bars(&cycles(3))).unwrap();
        assert!(r.traded_notional > 0.0);
        let expected = r.traded_notional * 0.001;
        assert!(
            (r.total_fees - expected).abs() <= expected * 0.01,
            "fee {} vs {}",
            r.total_fees,
            expected
        );
    }

    /// Naik (entry), lalu jatuh 10% dalam satu bar menembus stop.
    fn crash_after_entry() -> Vec<f64> {
        let mut v: Vec<f64> = (0..15).map(|i| 40_000.0 - i as f64 * 20.0).collect();
        v.extend((0..4).map(|i| 39_800.0 + i as f64 * 150.0));
        v.push(36_000.0);
        v
    }

    #[test]
    fn backtest_stop_loss_triggers() {
        let mut p = crash_after_entry();
        p.extend((0..10).map(|_| 36_000.0));
        let r = run(&cfg(0.005, 0.10), bars(&p)).unwrap();
        assert_eq!(r.stop_fills, 1, "{r:?}");
        assert_eq!(r.trades, 1);
        assert_eq!(r.wins, 0);
    }

    #[test]
    fn backtest_respects_kill_switch() {
        // Risiko 2%/trade dan batas drawdown 1%: satu stop sudah memicu kill switch.
        let mut p = crash_after_entry();
        p.extend(cycles(3).iter().map(|x| x - 4_000.0));
        let r = run(&cfg(0.02, 0.01), bars(&p)).unwrap();
        assert!(r.killed, "{r:?}");
        assert_eq!(r.trades, 1, "tidak boleh entry lagi setelah kill: {r:?}");
    }

    #[test]
    fn backtest_sell_tax_and_buy_and_hold() {
        let prices = cycles(3);
        let first = prices[0];
        let last = *prices.last().unwrap();
        let no_tax = run(&cfg(0.005, 0.10), bars(&prices)).unwrap();
        assert_eq!(no_tax.total_sell_tax, 0.0);
        let expected_bh_no_tax = ((last * (1.0 - 0.001)) / (first * (1.0 + 0.001)) - 1.0) * 100.0;
        assert!((no_tax.buy_and_hold_return_pct - expected_bh_no_tax).abs() < 1e-9);

        let mut c = cfg(0.005, 0.10);
        c.risk.sell_tax_rate = 0.01;
        let with_tax = run(&c, bars(&prices)).unwrap();
        assert!(with_tax.total_sell_tax > 0.0, "{with_tax:?}");
        assert!(with_tax.end_equity < no_tax.end_equity);
        assert!(with_tax.buy_and_hold_return_pct < no_tax.buy_and_hold_return_pct);
        let expected_bh_tax =
            ((last * (1.0 - 0.001 - 0.01)) / (first * (1.0 + 0.001)) - 1.0) * 100.0;
        assert!((with_tax.buy_and_hold_return_pct - expected_bh_tax).abs() < 1e-9);
        assert!((with_tax.net_pnl - (with_tax.end_equity - with_tax.start_equity)).abs() < 1e-6);
        let rendered = format!("{with_tax}");
        assert!(rendered.contains("Total pajak jual"));
        assert!(rendered.contains("Beli lalu simpan"));
        assert!(!rendered.contains('\u{2014}'));
    }

    #[test]
    fn phase1_btc_1h_backtest_unchanged_without_tax_or_brake() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/BTCUSDT_1h.csv");
        let cfg = BotConfig {
            mode: bot_core::config::Mode::Backtest,
            symbol: "BTCUSDT".into(),
            timeframe: "1h".into(),
            risk: RiskConfig {
                risk_per_trade: 0.005,
                max_daily_loss: 0.02,
                max_total_drawdown: 0.10,
                max_open_positions: 1,
                fee_rate: 0.001,
                sell_tax_rate: 0.0,
            },
            strategy: StrategyConfig::default(),
        };
        let bt = data::bar_type(data::instrument_id(&cfg.symbol));
        let csv = std::fs::read_to_string(path).unwrap();
        let bars = data::parse_csv(&csv, bt).unwrap();
        let r = run(&cfg, bars).unwrap();
        assert_eq!(r.trades, 104, "{r:?}");
        assert!(
            (r.net_pnl - (-1002.60)).abs() < 0.05,
            "net_pnl={}",
            r.net_pnl
        );
        assert!(
            (r.total_fees - 447.65).abs() < 0.05,
            "fees={}",
            r.total_fees
        );
        assert_eq!(r.total_sell_tax, 0.0);
    }
}
