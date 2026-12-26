"""CONTOH pipeline riset ML: fitur -> label -> walk-forward -> biaya -> ekspor ONNX.

Ini kerangka untuk diperluas, bukan strategi yang terbukti untung.
    uv run python train_example.py --csv ../data/BTCUSDT_1h.csv --out ../models/lgbm.onnx
Tanpa --csv, skrip memakai data acak buatan (hanya untuk menguji alur).
"""
import argparse
from pathlib import Path

import lightgbm as lgb
import numpy as np
import polars as pl
from sklearn.metrics import roc_auc_score

FEE = 0.001        # Bybit spot non-VIP, per order
HORIZON = 4        # prediksi arah 4 lilin ke depan
EMBARGO = HORIZON  # jeda antara data latih dan uji supaya label tidak bocor
FEATURES = ["ret_1", "ret_4", "ret_24", "vol_24", "ema_ratio", "range_1"]


def synthetic(n: int = 5000, seed: int = 7) -> pl.DataFrame:
    rng = np.random.default_rng(seed)
    close = 100 * np.exp(np.cumsum(rng.normal(0, 0.01, n)))
    open_ = np.concatenate([[close[0]], close[:-1]])
    high = np.maximum(open_, close) * (1 + rng.uniform(0, 0.003, n))
    low = np.minimum(open_, close) * (1 - rng.uniform(0, 0.003, n))
    return pl.DataFrame({"ts": np.arange(n) * 3_600_000, "open": open_, "high": high,
                         "low": low, "close": close, "volume": rng.uniform(1, 10, n)})


def features(df: pl.DataFrame) -> pl.DataFrame:
    c = pl.col("close")
    return (
        df.with_columns(
            (c / c.shift(1) - 1).alias("ret_1"),
            (c / c.shift(4) - 1).alias("ret_4"),
            (c / c.shift(24) - 1).alias("ret_24"),
            (c / c.shift(1) - 1).rolling_std(24).alias("vol_24"),
            (c.ewm_mean(span=20, adjust=False) / c.ewm_mean(span=50, adjust=False) - 1).alias("ema_ratio"),
            ((pl.col("high") - pl.col("low")) / c).alias("range_1"),
            (c.shift(-HORIZON) / c - 1).alias("fwd_ret"),
        )
        .with_columns((pl.col("fwd_ret") > 2 * FEE).cast(pl.Int8).alias("label"))
        .drop_nulls()
    )


def walk_forward(df: pl.DataFrame, folds: int = 5) -> list[dict]:
    n = df.height
    first_train = n // 2
    step = (n - first_train) // folds
    results = []
    for k in range(folds):
        train_end = first_train + k * step
        test_start, test_end = train_end + EMBARGO, min(train_end + step, n)
        if test_start >= test_end:
            break
        tr, te = df[:train_end], df[test_start:test_end]
        model = lgb.LGBMClassifier(n_estimators=200, learning_rate=0.03, num_leaves=15,
                                   min_child_samples=50, verbose=-1)
        model.fit(tr.select(FEATURES).to_numpy(), tr["label"].to_numpy())
        p = model.predict_proba(te.select(FEATURES).to_numpy())[:, 1]
        y = te["label"].to_numpy()
        auc = roc_auc_score(y, p) if len(set(y)) > 1 else float("nan")
        # Strategi uji: masuk long jika p > 0.55, tahan HORIZON lilin, bayar biaya dua sisi.
        take = p > 0.55
        pnl = (te["fwd_ret"].to_numpy()[take] - 2 * FEE).sum()
        results.append({"fold": k, "auc": auc, "trades": int(take.sum()), "pnl_sum": float(pnl), "model": model})
    return results


def export_onnx(model: lgb.LGBMClassifier, path: Path) -> None:
    from onnxmltools import convert_lightgbm
    from onnxmltools.convert.common.data_types import FloatTensorType

    onx = convert_lightgbm(model, initial_types=[("features", FloatTensorType([None, len(FEATURES)]))],
                           zipmap=False, target_opset=15)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(onx.SerializeToString())


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--csv")
    ap.add_argument("--out", default="../models/lgbm.onnx")
    a = ap.parse_args()
    raw = pl.read_csv(a.csv) if a.csv else synthetic()
    df = features(raw)
    # 20% data terakhir = data uji akhir; jangan dipakai sampai pilihan akhir.
    holdout = int(df.height * 0.8)
    res = walk_forward(df[:holdout])
    for r in res:
        print(f"fold {r['fold']}: AUC {r['auc']:.3f}, trades {r['trades']}, PnL setelah biaya {r['pnl_sum']:+.4f}")
    export_onnx(res[-1]["model"], Path(a.out))
    print(f"model diekspor ke {a.out}; fitur: {FEATURES}")


if __name__ == "__main__":
    main()
