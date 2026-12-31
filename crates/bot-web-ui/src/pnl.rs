//! PnL realisasi kumulatif dari posisi tertutup untuk grafik.

use crate::types::Position;

/// Titik (detik, kumulatif) menaik ketat: baris tanpa `closed_at` atau `realized_pnl`
/// dilewati, waktu yang sama digabung (Lightweight Charts menolak waktu ganda).
pub fn cumulative(positions: &[Position]) -> Vec<(i64, f64)> {
    let mut closed: Vec<(i64, f64)> = positions
        .iter()
        .filter_map(|p| Some((p.closed_at?, p.realized_pnl?)))
        .collect();
    closed.sort_by_key(|&(t, _)| t);
    let mut out: Vec<(i64, f64)> = Vec::with_capacity(closed.len());
    let mut total = 0.0;
    for (t, pnl) in closed {
        total += pnl;
        match out.last_mut() {
            Some(last) if last.0 == t => last.1 = total,
            _ => out.push((t, total)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(closed_at: Option<i64>, pnl: Option<f64>) -> Position {
        Position {
            id: 1,
            symbol: "BTCUSDT".into(),
            side: "buy".into(),
            qty: 1.0,
            entry_price: 1.0,
            exit_price: None,
            stop_price: None,
            realized_pnl: pnl,
            fees: 0.0,
            mode: "demo".into(),
            opened_at: 0,
            closed_at,
        }
    }

    #[test]
    fn sorts_accumulates_and_skips_incomplete_rows() {
        let rows = [
            pos(Some(300), Some(-2.0)),
            pos(Some(100), Some(5.0)),
            pos(None, Some(9.0)),
            pos(Some(200), None),
            pos(Some(200), Some(1.5)),
        ];
        assert_eq!(cumulative(&rows), vec![(100, 5.0), (200, 6.5), (300, 4.5)]);
    }

    #[test]
    fn equal_timestamps_merge_into_one_point() {
        let rows = [
            pos(Some(10), Some(1.0)),
            pos(Some(10), Some(2.0)),
            pos(Some(11), Some(1.0)),
        ];
        assert_eq!(cumulative(&rows), vec![(10, 3.0), (11, 4.0)]);
    }

    #[test]
    fn empty_input_gives_empty_output() {
        assert!(cumulative(&[]).is_empty());
        assert!(cumulative(&[pos(None, None)]).is_empty());
    }
}
