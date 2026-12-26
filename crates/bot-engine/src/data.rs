//! Instrumen spot Bybit dan pemuat CSV dari `research/fetch_klines.py` (ts,open,high,low,close,volume; ts dalam ms).

use std::path::Path;

use nautilus_core::UnixNanos;
use nautilus_model::{
    data::{Bar, BarType},
    identifiers::{InstrumentId, Symbol},
    instruments::CurrencyPair,
    types::{Currency, Price, Quantity},
};
use rust_decimal::Decimal;

pub const HOUR_NS: u64 = 3_600_000_000_000;
pub const PRICE_PRECISION: u8 = 2;
pub const SIZE_PRECISION: u8 = 6;

pub fn instrument_id(symbol: &str) -> InstrumentId {
    InstrumentId::from(format!("{symbol}-SPOT.BYBIT").as_str())
}

pub fn bar_type(instrument_id: InstrumentId) -> BarType {
    BarType::from(format!("{instrument_id}-1-HOUR-LAST-EXTERNAL").as_str())
}

/// Pasangan spot `<BASE>USDT` di Bybit. Presisi mengikuti BTCUSDT (harga 0,01, ukuran 0,000001).
pub fn spot_instrument(symbol: &str) -> anyhow::Result<CurrencyPair> {
    let base = symbol
        .strip_suffix("USDT")
        .filter(|b| !b.is_empty())
        .ok_or_else(|| anyhow::anyhow!("simbol harus berakhiran USDT: {symbol}"))?;
    let pair = CurrencyPair::builder()
        .instrument_id(instrument_id(symbol))
        .raw_symbol(Symbol::from(symbol))
        .base_currency(Currency::from(base))
        .quote_currency(Currency::from("USDT"))
        .price_precision(PRICE_PRECISION)
        .size_precision(SIZE_PRECISION)
        .price_increment(Price::from("0.01"))
        .size_increment(Quantity::from("0.000001"))
        .max_quantity(Quantity::from("9000"))
        .min_quantity(Quantity::from("0.000001"))
        .max_price(Price::from("10000000"))
        .min_price(Price::from("0.01"))
        .margin_init(Decimal::ZERO)
        .margin_maint(Decimal::ZERO)
        .ts_event(UnixNanos::default())
        .ts_init(UnixNanos::default())
        .build()?;
    Ok(pair)
}

fn parse_row(line: &str, bar_type: BarType) -> Option<Bar> {
    let f: Vec<&str> = line.trim().split(',').collect();
    if f.len() < 6 {
        return None;
    }
    let open_ms: u64 = f[0].trim().parse().ok()?;
    let num = |s: &str| {
        s.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    let (o, h, l, c, v) = (num(f[1])?, num(f[2])?, num(f[3])?, num(f[4])?, num(f[5])?);
    if o <= 0.0 || h <= 0.0 || l <= 0.0 || c <= 0.0 {
        return None;
    }
    // Bar baru diketahui saat tutup, jadi waktunya = awal + 1 jam.
    let ts = UnixNanos::from(open_ms.checked_mul(1_000_000)?.checked_add(HOUR_NS)?);
    Bar::new_checked(
        bar_type,
        Price::new(o, PRICE_PRECISION),
        Price::new(h, PRICE_PRECISION),
        Price::new(l, PRICE_PRECISION),
        Price::new(c, PRICE_PRECISION),
        Quantity::new(v, SIZE_PRECISION),
        ts,
        ts,
    )
    .ok()
}

/// Bar terurut naik, tanpa duplikat waktu. Baris header atau rusak dilewati.
/// Ditolak bila jarak antarbar bukan kelipatan 1 jam atau tidak ada pasangan berjarak 1 jam,
/// karena waktu tutup dihitung sebagai awal + 1 jam (interval lain akan bocor ke masa depan).
pub fn parse_csv(text: &str, bar_type: BarType) -> anyhow::Result<Vec<Bar>> {
    let mut bars: Vec<Bar> = text
        .lines()
        .filter_map(|l| parse_row(l, bar_type))
        .collect();
    bars.sort_by_key(|b| b.ts_event);
    bars.dedup_by_key(|b| b.ts_event);
    let gaps: Vec<u64> = bars
        .windows(2)
        .map(|w| w[1].ts_event.as_u64() - w[0].ts_event.as_u64())
        .collect();
    anyhow::ensure!(
        gaps.iter().all(|g| g % HOUR_NS == 0) && (gaps.is_empty() || gaps.contains(&HOUR_NS)),
        "CSV bukan lilin 1 jam (unduh dengan --interval 60)"
    );
    Ok(bars)
}

pub fn load_csv(path: impl AsRef<Path>, bar_type: BarType) -> anyhow::Result<Vec<Bar>> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("gagal membaca {}: {e}", path.display()))?;
    parse_csv(&text, bar_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_csv_to_bars_roundtrip() {
        let bt = bar_type(instrument_id("BTCUSDT"));
        let csv = "ts,open,high,low,close,volume\n\
                   1700003600000,101,102,100,101.5,3\n\
                   1700000000000,100,101,99,100.5,2\n\
                   1700003600000,101,102,100,101.5,3\n\
                   1700007200000,100,99,101,100,1\n\
                   rusak,1,2,3\n";
        let bars = parse_csv(csv, bt).unwrap();
        assert_eq!(bars.len(), 2, "duplikat, high<low, dan baris rusak dibuang");
        assert_eq!(
            bars[0].ts_event.as_u64(),
            1_700_000_000_000 * 1_000_000 + HOUR_NS
        );
        assert_eq!(bars[0].ts_init, bars[0].ts_event);
        assert!(bars[0].ts_event < bars[1].ts_event);
        assert_eq!(bars[0].close.as_f64(), 100.5);
        assert_eq!(bars[0].bar_type, bt);
    }

    #[test]
    fn rejects_non_hourly_csv() {
        let bt = bar_type(instrument_id("BTCUSDT"));
        let daily = "1700000000000,100,101,99,100,1\n1700086400000,100,101,99,100,1\n";
        assert!(parse_csv(daily, bt).is_err());
        let minutes = "1700000000000,100,101,99,100,1\n1700000900000,100,101,99,100,1\n";
        assert!(parse_csv(minutes, bt).is_err());
        let hourly_gap = "1700000000000,100,101,99,100,1\n1700003600000,100,101,99,100,1\n\
                          1700014400000,100,101,99,100,1\n";
        assert_eq!(parse_csv(hourly_gap, bt).unwrap().len(), 3);
    }

    #[test]
    fn spot_instrument_requires_usdt_quote() {
        let p = spot_instrument("BTCUSDT").unwrap();
        assert_eq!(p.id, instrument_id("BTCUSDT"));
        assert!(spot_instrument("BTCEUR").is_err());
        assert!(spot_instrument("USDT").is_err());
    }
}
