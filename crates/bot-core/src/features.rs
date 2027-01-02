//! Fitur kausal `v2` untuk model ML: rumus identik dengan `features()` di `research/train_example.py`.
//!
//! Fungsi murni, tanpa dependensi. Nilai ke-`t` hanya memakai data `<= t`.
//!
//! Warm-up: Python memakai null (polars), di sini `NaN`. `NaN` merambat lewat aritmetika dan jendela
//! bergulir (jendela yang memuat `NaN` menghasilkan `NaN`, sama dengan `min_periods = window`).
//! Cabang `if x > eps {..} else {konstanta}` dengan `x = NaN` jatuh ke `else`, sama dengan
//! `pl.when(null)` di Python. Baris dianggap siap bila seluruh 17 fitur berhingga ([`is_ready`]).

/// Urutan kolom sama dengan `FEATURES` di `train_example.py`.
pub const FEATURE_NAMES: [&str; 17] = [
    "ret_1",
    "ret_4",
    "ret_12",
    "ret_24",
    "ret_72",
    "vol_24",
    "vol_72",
    "vol_ratio",
    "ema_fast_ratio",
    "ema_ratio",
    "close_ema20_dist",
    "range_1",
    "atr_14_pct",
    "body_ratio",
    "vol_z_24",
    "rsi_14",
    "ret_4_z",
];

pub const N_FEATURES: usize = FEATURE_NAMES.len();

const EPS: f64 = 1e-12;

/// Satu baris fitur, urutan [`FEATURE_NAMES`].
pub type FeatureRow = [f64; N_FEATURES];

/// Baris siap dipakai model bila semua fitur berhingga (bukan warm-up).
pub fn is_ready(row: &FeatureRow) -> bool {
    row.iter().all(|v| v.is_finite())
}

/// `x[t] / x[t-k] - 1`; `NaN` untuk `t < k`.
fn pct_change(x: &[f64], k: usize) -> Vec<f64> {
    (0..x.len())
        .map(|i| {
            if i < k {
                f64::NAN
            } else {
                x[i] / x[i - k] - 1.0
            }
        })
        .collect()
}

/// Simpangan baku sampel (ddof = 1) pada jendela `w`; `NaN` bila jendela belum penuh atau memuat `NaN`.
fn rolling_std(x: &[f64], w: usize) -> Vec<f64> {
    (0..x.len())
        .map(|i| {
            if i + 1 < w {
                return f64::NAN;
            }
            let win = &x[i + 1 - w..=i];
            let mean = win.iter().sum::<f64>() / w as f64;
            let ss: f64 = win.iter().map(|v| (v - mean).powi(2)).sum();
            (ss / (w as f64 - 1.0)).sqrt()
        })
        .collect()
}

fn rolling_mean(x: &[f64], w: usize) -> Vec<f64> {
    (0..x.len())
        .map(|i| {
            if i + 1 < w {
                f64::NAN
            } else {
                x[i + 1 - w..=i].iter().sum::<f64>() / w as f64
            }
        })
        .collect()
}

/// EMA `adjust=False`: dimulai dari nilai berhingga pertama; `NaN` di depan tetap `NaN`.
fn ewm(x: &[f64], alpha: f64) -> Vec<f64> {
    let mut prev: Option<f64> = None;
    x.iter()
        .map(|&v| {
            let cur = match prev {
                None if v.is_nan() => return f64::NAN,
                None => v,
                Some(p) => p * (1.0 - alpha) + v * alpha,
            };
            prev = Some(cur);
            cur
        })
        .collect()
}

fn ewm_span(x: &[f64], span: f64) -> Vec<f64> {
    ewm(x, 2.0 / (span + 1.0))
}

/// Hitung 17 fitur `v2` untuk setiap bar. Semua slice harus sama panjang.
pub fn compute_v2(
    open: &[f64],
    high: &[f64],
    low: &[f64],
    close: &[f64],
    volume: &[f64],
) -> Vec<FeatureRow> {
    let n = close.len();
    assert!(
        [open.len(), high.len(), low.len(), volume.len()]
            .iter()
            .all(|&l| l == n),
        "panjang open/high/low/close/volume harus sama"
    );
    let prev_c = |i: usize| if i == 0 { f64::NAN } else { close[i - 1] };

    let ret_1 = pct_change(close, 1);
    let ret_4 = pct_change(close, 4);
    let ret_12 = pct_change(close, 12);
    let ret_24 = pct_change(close, 24);
    let ret_72 = pct_change(close, 72);
    let vol_24 = rolling_std(&ret_1, 24);
    let vol_72 = rolling_std(&ret_1, 72);

    // f64::max mengabaikan NaN, jadi tr[0] = high - low (sama dengan max_horizontal polars).
    let tr: Vec<f64> = (0..n)
        .map(|i| {
            let p = prev_c(i);
            (high[i] - low[i])
                .max((high[i] - p).abs())
                .max((low[i] - p).abs())
        })
        .collect();
    let atr = rolling_mean(&tr, 14);

    let log_vol: Vec<f64> = volume.iter().map(|v| v.max(0.0).ln_1p()).collect();
    let lv_mean = rolling_mean(&log_vol, 24);
    let lv_std = rolling_std(&log_vol, 24);

    let delta: Vec<f64> = (0..n).map(|i| close[i] - prev_c(i)).collect();
    // Jaga NaN di bar 0 agar ewm mulai di bar 1, sama dengan Polars `clip(lower_bound=0.0)`.
    let gain: Vec<f64> = delta
        .iter()
        .map(|&d| if d.is_nan() { f64::NAN } else { d.max(0.0) })
        .collect();
    let loss: Vec<f64> = delta
        .iter()
        .map(|&d| if d.is_nan() { f64::NAN } else { (-d).max(0.0) })
        .collect();
    let avg_gain = ewm(&gain, 1.0 / 14.0);
    let avg_loss = ewm(&loss, 1.0 / 14.0);

    let ema_8 = ewm_span(close, 8.0);
    let ema_20 = ewm_span(close, 20.0);
    let ema_50 = ewm_span(close, 50.0);

    (0..n)
        .map(|i| {
            let (c, hl) = (close[i], high[i] - low[i]);
            let gl = avg_gain[i] + avg_loss[i];
            [
                ret_1[i],
                ret_4[i],
                ret_12[i],
                ret_24[i],
                ret_72[i],
                vol_24[i],
                vol_72[i],
                if vol_72[i] > EPS {
                    vol_24[i] / vol_72[i]
                } else {
                    1.0
                },
                ema_8[i] / ema_20[i] - 1.0,
                ema_20[i] / ema_50[i] - 1.0,
                c / ema_20[i] - 1.0,
                hl / c,
                atr[i] / c,
                if hl > EPS { (c - open[i]) / hl } else { 0.0 },
                if lv_std[i] > EPS {
                    (log_vol[i] - lv_mean[i]) / lv_std[i]
                } else {
                    0.0
                },
                if gl > 0.0 { avg_gain[i] / gl } else { 0.5 },
                if vol_24[i] > EPS {
                    ret_4[i] / (vol_24[i] * 2.0)
                } else {
                    0.0
                },
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str) -> usize {
        FEATURE_NAMES.iter().position(|n| *n == name).unwrap()
    }

    fn assert_close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-12, "{a} != {b}");
    }

    #[test]
    fn pct_change_and_warmup() {
        let r = pct_change(&[100.0, 110.0, 99.0], 1);
        assert!(r[0].is_nan());
        assert_close(r[1], 0.1);
        assert_close(r[2], -0.1);
    }

    #[test]
    fn rolling_std_uses_ddof_1() {
        // std sampel dari [1,2,3] = 1, dari [2,3,5] = sqrt(7/3).
        let s = rolling_std(&[1.0, 2.0, 3.0, 5.0], 3);
        assert!(s[0].is_nan() && s[1].is_nan());
        assert_close(s[2], 1.0);
        assert_close(s[3], (7.0f64 / 3.0).sqrt());
    }

    #[test]
    fn rolling_window_with_nan_is_nan() {
        let s = rolling_std(&[f64::NAN, 1.0, 2.0, 4.0], 2);
        assert!(s[1].is_nan());
        assert_close(s[2], 0.5f64.sqrt());
    }

    #[test]
    fn ewm_starts_at_first_finite_value() {
        let e = ewm(&[f64::NAN, 1.0, 3.0, 2.0, 5.0], 0.5);
        assert!(e[0].is_nan());
        assert_eq!(&e[1..], &[1.0, 2.0, 2.0, 3.5]);
    }

    fn series(n: usize) -> [Vec<f64>; 5] {
        let close: Vec<f64> = (0..n)
            .map(|i| 100.0 + (i as f64 * 0.7).sin() * 3.0 + i as f64 * 0.05)
            .collect();
        let open: Vec<f64> = (0..n)
            .map(|i| if i == 0 { close[0] } else { close[i - 1] })
            .collect();
        let high: Vec<f64> = (0..n).map(|i| open[i].max(close[i]) + 0.5).collect();
        let low: Vec<f64> = (0..n).map(|i| open[i].min(close[i]) - 0.5).collect();
        let volume: Vec<f64> = (0..n).map(|i| 5.0 + (i % 7) as f64).collect();
        [open, high, low, close, volume]
    }

    #[test]
    fn warmup_ends_at_bar_72() {
        let [o, h, l, c, v] = series(100);
        let rows = compute_v2(&o, &h, &l, &c, &v);
        assert_eq!(rows.len(), 100);
        assert!(rows[..72].iter().all(|r| !is_ready(r)));
        assert!(rows[72..].iter().all(is_ready));
    }

    #[test]
    fn hand_computed_values() {
        let [o, h, l, c, v] = series(100);
        let rows = compute_v2(&o, &h, &l, &c, &v);
        let r = &rows[80];
        assert_close(r[col("ret_1")], c[80] / c[79] - 1.0);
        assert_close(r[col("ret_24")], c[80] / c[56] - 1.0);
        assert_close(r[col("range_1")], (h[80] - l[80]) / c[80]);
        assert_close(r[col("body_ratio")], (c[80] - o[80]) / (h[80] - l[80]));
        // vol_24 = std sampel dari 24 ret_1 terakhir.
        let rets: Vec<f64> = (57..=80).map(|i| c[i] / c[i - 1] - 1.0).collect();
        let m = rets.iter().sum::<f64>() / 24.0;
        let sd = (rets.iter().map(|x| (x - m).powi(2)).sum::<f64>() / 23.0).sqrt();
        assert_close(r[col("vol_24")], sd);
        assert_close(r[col("ret_4_z")], (c[80] / c[76] - 1.0) / (sd * 2.0));
        let rsi = r[col("rsi_14")];
        assert!((0.0..=1.0).contains(&rsi));
    }

    #[test]
    fn flat_market_uses_fallbacks() {
        let n = 100;
        let c = vec![100.0; n];
        let v = vec![1.0; n];
        let rows = compute_v2(&c, &c, &c, &c, &v);
        let r = &rows[90];
        assert_eq!(r[col("vol_ratio")], 1.0);
        assert_eq!(r[col("body_ratio")], 0.0);
        assert_eq!(r[col("vol_z_24")], 0.0);
        assert_eq!(r[col("rsi_14")], 0.5);
        assert_eq!(r[col("ret_4_z")], 0.0);
        assert!(is_ready(r));
    }

    #[test]
    fn rsi_14_seeds_at_bar_1_matching_polars() {
        // Kenaikan konstan +1 per bar: avg_gain selalu 1.0 dan avg_loss selalu 0.0 sejak bar 1.
        let n = 80;
        let c: Vec<f64> = (0..n).map(|i| 100.0 + i as f64).collect();
        let v = vec![1.0; n];
        let rows = compute_v2(&c, &c, &c, &c, &v);
        assert_eq!(rows[72][col("rsi_14")], 1.0);
        // Naik +10 di bar 1 lalu turun -1 di bar 2..72 (meniru seed bar 1 Polars, bukan 0.0 bar 0).
        let mut c2: Vec<f64> = vec![100.0];
        c2.push(110.0);
        for i in 2..n {
            c2.push(c2[i - 1] - 1.0);
        }
        let rows2 = compute_v2(&c2, &c2, &c2, &c2, &v);
        let decay = 13.0_f64 / 14.0;
        let avg_gain_72 = 10.0 * decay.powi(71);
        let avg_loss_72 = 1.0 - decay.powi(71);
        let expected = avg_gain_72 / (avg_gain_72 + avg_loss_72);
        assert_close(rows2[72][col("rsi_14")], expected);
    }

    #[test]
    fn features_are_causal() {
        let [o, h, l, c, v] = series(120);
        let full = compute_v2(&o, &h, &l, &c, &v);
        let part = compute_v2(&o[..100], &h[..100], &l[..100], &c[..100], &v[..100]);
        for i in 72..100 {
            assert_eq!(full[i], part[i]);
        }
    }
}
