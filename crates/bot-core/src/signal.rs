//! CONTOH sinyal untuk menguji alur. Bukan strategi yang terbukti untung.
use crate::indicators::ema;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Buy,
    Sell,
}

/// Sinyal EMA cross pada lilin yang SUDAH tutup (elemen terakhir = lilin tutup terbaru).
pub fn ema_cross(closes: &[f64], fast: usize, slow: usize) -> Option<Signal> {
    if closes.len() < slow + 2 || fast >= slow {
        return None;
    }
    let f = ema(closes, fast);
    let s = ema(closes, slow);
    let n = closes.len();
    let (f0, f1, s0, s1) = (f[n - 2], f[n - 1], s[n - 2], s[n - 1]);
    if f0 <= s0 && f1 > s1 {
        Some(Signal::Buy)
    } else if f0 >= s0 && f1 < s1 {
        Some(Signal::Sell)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_cross_up_after_downtrend() {
        let mut closes: Vec<f64> = (0..60).map(|i| 100.0 - i as f64 * 0.5).collect();
        let mut found = None;
        for i in 0..40 {
            closes.push(70.0 + i as f64 * 2.0);
            if let Some(s) = ema_cross(&closes, 20, 50) {
                found = Some(s);
                break;
            }
        }
        assert_eq!(found, Some(Signal::Buy));
    }

    #[test]
    fn no_signal_with_too_little_data() {
        assert_eq!(ema_cross(&[1.0, 2.0, 3.0], 20, 50), None);
    }
}
