//! Format angka dan waktu untuk tampilan. Semua fungsi murni.

const MINUS: char = '\u{2212}';

/// Desimal tetap; nilai tidak berhingga tampil "-".
pub fn fixed(value: f64, decimals: usize) -> String {
    if value.is_finite() {
        format!("{value:.decimals$}")
    } else {
        "-".to_string()
    }
}

fn group_thousands(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Desimal tetap dengan pemisah ribuan, mis. "1,234.50".
pub fn grouped(value: f64, decimals: usize) -> String {
    let text = fixed(value, decimals);
    if !value.is_finite() {
        return text;
    }
    let (neg, rest) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let (int, frac) = rest.split_once('.').unwrap_or((rest, ""));
    let mut out = String::new();
    if neg {
        out.push(MINUS);
    }
    out.push_str(&group_thousands(int));
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// Jumlah USDT, mis. "1,234.50 USDT".
pub fn usdt(value: f64) -> String {
    if value.is_finite() {
        format!("{} USDT", grouped(value, 2))
    } else {
        "-".to_string()
    }
}

/// PnL dengan tanda eksplisit: "+1.25" atau "\u{2212}1.25"; nol hasil pembulatan tanpa tanda.
pub fn signed(value: f64, decimals: usize) -> String {
    if !value.is_finite() {
        return "-".to_string();
    }
    let body = grouped(value.abs(), decimals);
    if body.chars().all(|c| matches!(c, '0' | '.' | ',')) {
        body
    } else if value < 0.0 {
        format!("{MINUS}{body}")
    } else {
        format!("+{body}")
    }
}

/// PnL bertanda dengan satuan, mis. "+1.25 USDT".
pub fn signed_usdt(value: f64) -> String {
    if value.is_finite() {
        format!("{} USDT", signed(value, 2))
    } else {
        "-".to_string()
    }
}

/// Pecahan menjadi persen, mis. 0.015 -> "1.5%"; ".00" dibuang.
pub fn percent(fraction: f64) -> String {
    if !fraction.is_finite() {
        return "-".to_string();
    }
    let text = format!("{:.2}", fraction * 100.0);
    let text = text.strip_suffix(".00").unwrap_or(&text);
    format!("{text}%")
}

/// Hari sejak epoch Unix menjadi (tahun, bulan, tanggal) kalender Gregorian proleptik.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Detik Unix menjadi "YYYY-MM-DD HH:MM:SS UTC".
pub fn utc(secs: i64) -> String {
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// "Diperbarui X detik lalu"; di atas semenit dalam menit.
pub fn updated_ago(secs: i64) -> String {
    let secs = secs.max(0);
    if secs < 60 {
        format!("Diperbarui {secs} detik lalu")
    } else {
        format!("Diperbarui {} menit lalu", secs / 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_decimals_and_non_finite() {
        assert_eq!(fixed(1.0, 2), "1.00");
        assert_eq!(fixed(0.123456, 6), "0.123456");
        assert_eq!(fixed(f64::NAN, 2), "-");
        assert_eq!(fixed(f64::INFINITY, 2), "-");
    }

    #[test]
    fn grouping() {
        assert_eq!(grouped(1234567.891, 2), "1,234,567.89");
        assert_eq!(grouped(999.0, 2), "999.00");
        assert_eq!(grouped(-1234.5, 2), "\u{2212}1,234.50");
        assert_eq!(usdt(1000.0), "1,000.00 USDT");
        assert_eq!(usdt(f64::NAN), "-");
    }

    #[test]
    fn signed_uses_explicit_plus_and_real_minus() {
        assert_eq!(signed(1.256, 2), "+1.26");
        assert_eq!(signed(-1.256, 2), "\u{2212}1.26");
        assert_eq!(signed(0.0, 2), "0.00");
        assert_eq!(signed(-0.001, 2), "0.00");
        assert_eq!(signed_usdt(-5.0), "\u{2212}5.00 USDT");
        assert_eq!(signed(f64::NAN, 2), "-");
    }

    #[test]
    fn percent_trims_zero_fraction() {
        assert_eq!(percent(0.01), "1%");
        assert_eq!(percent(0.015), "1.50%");
        assert_eq!(percent(0.0005), "0.05%");
        assert_eq!(percent(f64::NAN), "-");
    }

    #[test]
    fn utc_known_dates() {
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(utc(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert_eq!(utc(-1), "1969-12-31 23:59:59 UTC");
        assert_eq!(utc(4_102_444_799), "2099-12-31 23:59:59 UTC");
    }

    #[test]
    fn ago_text() {
        assert_eq!(updated_ago(0), "Diperbarui 0 detik lalu");
        assert_eq!(updated_ago(-3), "Diperbarui 0 detik lalu");
        assert_eq!(updated_ago(42), "Diperbarui 42 detik lalu");
        assert_eq!(updated_ago(130), "Diperbarui 2 menit lalu");
    }
}
