import fetch_klines as fk

H = 3_600_000


def fake_fetch(all_ts):
    """Meniru Bybit: terbaru dulu, paling banyak 1000 lilin dengan ts <= end."""
    calls = []

    def fetch(symbol, interval, end):
        calls.append(end)
        ts = sorted((t for t in all_ts if t <= end), reverse=True)[:1000]
        return [[str(t), "1", "2", "0.5", "1.5", "10"] for t in ts]

    fetch.calls = calls
    return fetch


def test_paginates_back_to_days_sorted_unique_drops_open_candle():
    now = 10_000 * H + 1234  # lilin terakhir (10000*H) belum tutup
    days = 100  # 2400 jam -> 3 halaman
    all_ts = [i * H for i in range(0, 10_001)]
    f = fake_fetch(all_ts)
    ordered, _ = fk.collect("BTCUSDT", "60", days, now, fetch=f, pause=0)
    start = now - days * 86_400_000
    assert len(f.calls) >= 3
    assert ordered == sorted(set(ordered))
    assert ordered[0] >= start and ordered[0] - start < H
    assert ordered[-1] == 9_999 * H  # lilin terbaru dibuang
    assert all(b - a == H for a, b in zip(ordered, ordered[1:]))


def test_stops_on_empty_page():
    ordered, _ = fk.collect("X", "60", 10, 100 * H, fetch=lambda *a: [], pause=0)
    assert ordered == []
