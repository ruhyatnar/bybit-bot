//! Backtest sederhana untuk menguji alur dan memberi alat ke agen riset.
//! Bukan pengganti engine NautilusTrader: tanpa order book, tanpa slippage nyata.
use crate::config::RiskConfig;
use crate::risk::RiskGuard;
use crate::signal::{Signal, ema_cross};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    pub ts: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub return_pct: f64,
    pub max_drawdown_pct: f64,
    pub trades: u32,
    pub win_rate: f64,
}

/// Baca CSV dengan header `ts,open,high,low,close,volume`.
pub fn parse_csv(text: &str) -> Result<Vec<Candle>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split(',').collect();
        if f.len() < 6 {
            return Err(format!("baris {}: kolom kurang", i + 1));
        }
        let p = |s: &str| {
            s.trim()
                .parse::<f64>()
                .map_err(|e| format!("baris {}: {e}", i + 1))
        };
        out.push(Candle {
            ts: f[0]
                .trim()
                .parse()
                .map_err(|e| format!("baris {}: {e}", i + 1))?,
            open: p(f[1])?,
            high: p(f[2])?,
            low: p(f[3])?,
            close: p(f[4])?,
            volume: p(f[5])?,
        });
    }
    Ok(out)
}

/// Sinyal dihitung di lilin tutup ke-i, order dieksekusi di harga open lilin i+1 (tanpa melihat masa depan).
pub fn run_ema_cross(
    candles: &[Candle],
    fast: usize,
    slow: usize,
    risk: RiskConfig,
    start_equity: f64,
) -> Report {
    let mut guard = RiskGuard::new(risk, start_equity);
    let mut cash = start_equity;
    let mut qty = 0.0;
    let mut stop = 0.0;
    let mut entry_cost = 0.0;
    let (mut trades, mut wins) = (0u32, 0u32);
    let (mut peak, mut max_dd) = (start_equity, 0.0f64);
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();

    for i in (slow + 1)..candles.len().saturating_sub(1) {
        let next = candles[i + 1];
        let equity = cash + qty * candles[i].close;
        peak = peak.max(equity);
        max_dd = max_dd.max((peak - equity) / peak);

        let exit_px = if qty > 0.0 && candles[i].low <= stop {
            Some(stop.min(next.open))
        } else if qty > 0.0 && ema_cross(&closes[..=i], fast, slow) == Some(Signal::Sell) {
            Some(next.open)
        } else {
            None
        };
        if let Some(px) = exit_px {
            let proceeds = qty * px * (1.0 - risk.fee_rate - risk.sell_tax_rate);
            if proceeds > entry_cost {
                wins += 1;
            }
            cash += proceeds;
            qty = 0.0;
            trades += 1;
            guard.set_open_positions(0);
            continue;
        }
        if qty == 0.0 && ema_cross(&closes[..=i], fast, slow) == Some(Signal::Buy) {
            let s = candles[i.saturating_sub(9)..=i]
                .iter()
                .map(|c| c.low)
                .fold(f64::INFINITY, f64::min);
            if let crate::risk::Decision::Allow { qty: q } =
                guard.check_entry(equity, next.open, s, 0, 1)
            {
                let cost = q * next.open * (1.0 + risk.fee_rate);
                if cost <= cash {
                    cash -= cost;
                    qty = q;
                    stop = s;
                    entry_cost = cost;
                    guard.set_open_positions(1);
                }
            }
        }
    }
    let last = candles.last().map(|c| c.close).unwrap_or(0.0);
    let final_equity = cash + qty * last * (1.0 - risk.fee_rate - risk.sell_tax_rate);
    Report {
        return_pct: (final_equity / start_equity - 1.0) * 100.0,
        max_drawdown_pct: max_dd * 100.0,
        trades,
        win_rate: if trades > 0 {
            wins as f64 / trades as f64
        } else {
            0.0
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn synthetic() -> Vec<Candle> {
        let mut px = 100.0;
        (0..400)
            .map(|i| {
                // turun, naik, turun: memaksa beberapa cross
                let drift = if (i / 100) % 2 == 0 { -0.3 } else { 0.4 };
                let open = px;
                px += drift + ((i * 7919) % 13) as f64 * 0.05 - 0.3;
                Candle {
                    ts: i as i64 * 3_600_000,
                    open,
                    high: open.max(px) + 0.2,
                    low: open.min(px) - 0.2,
                    close: px,
                    volume: 1.0,
                }
            })
            .collect()
    }

    #[test]
    fn parses_csv() {
        let c = parse_csv("ts,open,high,low,close,volume\n0,1,2,0.5,1.5,10\n").unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].close, 1.5);
        assert!(parse_csv("ts,open\n0,1\n").is_err());
    }

    #[test]
    fn backtest_runs_and_trades() {
        let r = run_ema_cross(&synthetic(), 10, 30, risk(), 1000.0);
        assert!(r.trades > 0, "{r:?}");
        assert!(r.max_drawdown_pct >= 0.0 && r.max_drawdown_pct < 100.0);
        assert!((0.0..=1.0).contains(&r.win_rate));
    }

    #[test]
    fn flat_market_has_no_trades() {
        let flat: Vec<Candle> = (0..200)
            .map(|i| Candle {
                ts: i,
                open: 100.0,
                high: 100.0,
                low: 100.0,
                close: 100.0,
                volume: 1.0,
            })
            .collect();
        let r = run_ema_cross(&flat, 10, 30, risk(), 1000.0);
        assert_eq!(r.trades, 0);
        assert!(r.return_pct.abs() < 1e-9);
    }
}
