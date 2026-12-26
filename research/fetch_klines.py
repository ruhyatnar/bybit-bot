"""Unduh lilin spot dari endpoint publik Bybit V5 ke CSV (ts,open,high,low,close,volume).

Tidak butuh kunci API. Contoh:
    uv run python fetch_klines.py --symbol BTCUSDT --interval 60 --days 730 --out ../data/BTCUSDT_1h.csv

Dokumentasi endpoint: https://bybit-exchange.github.io/docs/v5/market/kline
(maksimal 1000 lilin per permintaan, urutan terbaru dulu)
"""
import argparse
import csv
import json
import time
import urllib.parse
import urllib.request

BASE = "https://api.bybit.com/v5/market/kline"


def fetch_page(symbol: str, interval: str, end_ms: int) -> list[list[str]]:
    q = urllib.parse.urlencode(
        {"category": "spot", "symbol": symbol, "interval": interval, "end": end_ms, "limit": 1000}
    )
    with urllib.request.urlopen(f"{BASE}?{q}", timeout=20) as r:
        data = json.load(r)
    if data.get("retCode") != 0:
        raise RuntimeError(f"Bybit error {data.get('retCode')}: {data.get('retMsg')}")
    return data["result"]["list"]


def collect(symbol, interval, days, now, fetch=fetch_page, pause=0.2):
    """Paginasi mundur dari `now` sampai `days` hari tercapai; hasil (ts urut naik, baris per ts)."""
    start = now - days * 86_400_000
    rows: dict[int, list[str]] = {}
    end = now
    while end > start:
        page = fetch(symbol, interval, end)
        if not page:
            break
        for k in page:
            rows[int(k[0])] = k
        oldest = min(int(k[0]) for k in page)
        if oldest >= end:
            break
        end = oldest - 1
        time.sleep(pause)  # jauh di bawah batas 600 permintaan per 5 detik

    # Buang lilin terbaru yang belum tutup.
    return sorted(t for t in rows if t >= start)[:-1], rows


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--symbol", default="BTCUSDT")
    ap.add_argument("--interval", default="60", help="1,3,5,15,30,60,120,240,360,720,D,W,M")
    ap.add_argument("--days", type=int, default=730)
    ap.add_argument("--out", default="../data/BTCUSDT_1h.csv")
    a = ap.parse_args()

    ordered, rows = collect(a.symbol, a.interval, a.days, int(time.time() * 1000))
    with open(a.out, "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["ts", "open", "high", "low", "close", "volume"])
        for t in ordered:
            k = rows[t]
            w.writerow([t, k[1], k[2], k[3], k[4], k[5]])
    print(f"{len(ordered)} lilin disimpan ke {a.out}")


if __name__ == "__main__":
    main()
