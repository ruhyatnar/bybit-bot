/// Exponential moving average. Nilai pertama sama dengan harga pertama.
pub fn ema(values: &[f64], period: usize) -> Vec<f64> {
    assert!(period > 0, "period harus > 0");
    let k = 2.0 / (period as f64 + 1.0);
    let mut out = Vec::with_capacity(values.len());
    for (i, v) in values.iter().enumerate() {
        if i == 0 {
            out.push(*v);
        } else {
            let prev = out[i - 1];
            out.push(v * k + prev * (1.0 - k));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ema_of_constant_is_constant() {
        let e = ema(&[5.0; 10], 3);
        assert!(e.iter().all(|x| (x - 5.0).abs() < 1e-12));
    }

    #[test]
    fn ema_follows_trend() {
        let up: Vec<f64> = (0..50).map(|i| i as f64).collect();
        let e = ema(&up, 10);
        assert!(e[49] < 49.0 && e[49] > 40.0);
    }
}
