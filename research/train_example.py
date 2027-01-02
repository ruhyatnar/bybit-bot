"""Pipeline riset ML: fitur -> label -> walk-forward ber-embargo -> Optuna -> biaya -> ONNX.

Ini kerangka riset, bukan strategi yang terbukti untung.
    uv run python train_example.py --csv ../data/BTCUSDT_1h.csv --n-trials 50 --out /tmp/lgbm.onnx
Tanpa --csv, skrip memakai data acak buatan (hanya untuk menguji alur).
20% data terakhir dikunci sebagai holdout dan hanya dievaluasi bila --eval-holdout diberikan.
"""
import argparse
import json
import math
import time
from pathlib import Path

import lightgbm as lgb
import numpy as np
import optuna
import polars as pl
from sklearn.metrics import roc_auc_score

FEE = 0.001           # Bybit spot non-VIP, per order (2 * FEE + SELL_TAX round-trip)
SELL_TAX = 0.01       # PPh 22 pajak jual kripto 1% (bursa luar negeri), saat jual
MAX_SELL_TAX = 0.05
HORIZON = 4           # prediksi arah 4 lilin ke depan
EMBARGO = HORIZON     # jeda minimal >= HORIZON agar label latih tidak bocor ke uji
HOLDOUT_FRACTION = 0.2
# Batas data latih tetap (3.1): 2025-11-23T00:00:00Z dalam milidetik.
TRAIN_CUTOFF_MS = 1_763_856_000_000
REAL_EPOCH_THRESHOLD_MS = 1_000_000_000_000
THRESHOLD = 0.55
DEFAULT_THRESHOLD_MODE = "auto"
INTERNAL_FOLDS = 3
MAX_N_TRIALS = 50
DEFAULT_N_TRIALS = 50
DEFAULT_SEED = 42
DEFAULT_FOLDS = 5
BASELINE_FEATURES = ["ret_1", "ret_4", "ret_24", "vol_24", "ema_ratio", "range_1"]
FEATURES = [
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
]
FEATURE_SETS = {"baseline": BASELINE_FEATURES, "v2": FEATURES}


def synthetic(n: int = 5000, seed: int = 7) -> pl.DataFrame:
    rng = np.random.default_rng(seed)
    close = 100 * np.exp(np.cumsum(rng.normal(0, 0.01, n)))
    open_ = np.concatenate([[close[0]], close[:-1]])
    high = np.maximum(open_, close) * (1 + rng.uniform(0, 0.003, n))
    low = np.minimum(open_, close) * (1 - rng.uniform(0, 0.003, n))
    return pl.DataFrame({"ts": np.arange(n) * 3_600_000, "open": open_, "high": high,
                         "low": low, "close": close, "volume": rng.uniform(1, 10, n)})


def validate_sell_tax(sell_tax: float) -> float:
    if isinstance(sell_tax, bool) or not isinstance(sell_tax, (int, float, np.integer, np.floating)):
        raise ValueError(f"sell_tax harus berupa angka real, dapat {sell_tax!r}")
    val = float(sell_tax)
    if not math.isfinite(val) or val < 0.0 or val > MAX_SELL_TAX:
        raise ValueError(f"sell_tax harus finite di [0.0, {MAX_SELL_TAX}], dapat {sell_tax!r}")
    return val


def features(
    df: pl.DataFrame,
    feature_cols: list[str] | None = None,
    *,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
) -> pl.DataFrame:
    """Bangun fitur kausal (data <= t saja), forward return, dan label."""
    sell_tax = validate_sell_tax(sell_tax)
    round_trip_cost = 2.0 * fee + sell_tax
    c = pl.col("close")
    o = pl.col("open")
    h = pl.col("high")
    l = pl.col("low")
    v = pl.col("volume")
    prev_c = c.shift(1)
    ret_1 = c / prev_c - 1
    ret_4 = c / c.shift(4) - 1
    vol_24 = ret_1.rolling_std(24)
    vol_72 = ret_1.rolling_std(72)
    hl = h - l
    tr = pl.max_horizontal(hl, (h - prev_c).abs(), (l - prev_c).abs())
    log_vol = v.clip(lower_bound=0.0).log1p()
    log_vol_mean = log_vol.rolling_mean(24)
    log_vol_std = log_vol.rolling_std(24)
    delta = c - prev_c
    avg_gain = delta.clip(lower_bound=0.0).ewm_mean(alpha=1.0 / 14.0, adjust=False)
    avg_loss = (-delta).clip(lower_bound=0.0).ewm_mean(alpha=1.0 / 14.0, adjust=False)
    ema_20 = c.ewm_mean(span=20, adjust=False)
    cols = FEATURES if feature_cols is None else feature_cols
    return (
        df.with_columns(
            ret_1.alias("ret_1"),
            ret_4.alias("ret_4"),
            (c / c.shift(12) - 1).alias("ret_12"),
            (c / c.shift(24) - 1).alias("ret_24"),
            (c / c.shift(72) - 1).alias("ret_72"),
            vol_24.alias("vol_24"),
            vol_72.alias("vol_72"),
            pl.when(vol_72 > 1e-12).then(vol_24 / vol_72).otherwise(1.0).alias("vol_ratio"),
            (c.ewm_mean(span=8, adjust=False) / ema_20 - 1).alias("ema_fast_ratio"),
            (ema_20 / c.ewm_mean(span=50, adjust=False) - 1).alias("ema_ratio"),
            (c / ema_20 - 1).alias("close_ema20_dist"),
            (hl / c).alias("range_1"),
            (tr.rolling_mean(14) / c).alias("atr_14_pct"),
            pl.when(hl > 1e-12).then((c - o) / hl).otherwise(0.0).alias("body_ratio"),
            pl.when(log_vol_std > 1e-12).then((log_vol - log_vol_mean) / log_vol_std).otherwise(0.0).alias("vol_z_24"),
            pl.when((avg_gain + avg_loss) > 0).then(avg_gain / (avg_gain + avg_loss)).otherwise(0.5).alias("rsi_14"),
            pl.when(vol_24 > 1e-12).then(ret_4 / (vol_24 * 2.0)).otherwise(0.0).alias("ret_4_z"),
            (c.shift(-HORIZON) / c - 1).alias("fwd_ret"),
        )
        .with_columns((pl.col("fwd_ret") > round_trip_cost).cast(pl.Int8).alias("label"))
        .drop_nulls(subset=[*cols, "fwd_ret", "label"])
    )


def split_raw_by_cutoff(raw: pl.DataFrame, cutoff_ms: int = TRAIN_CUTOFF_MS) -> tuple[pl.DataFrame, int]:
    """Pisahkan data mentah pada batas tanggal tetap (ms UTC) agar lilin baru tidak menggeser split."""
    if raw.height == 0:
        raise ValueError("data kosong")
    in_sample = raw.filter(pl.col("ts") < cutoff_ms)
    split_idx = in_sample.height
    if split_idx <= 0 or split_idx >= raw.height:
        raise ValueError(
            f"cutoff_ms {cutoff_ms} tidak membagi data ({split_idx}/{raw.height} baris sebelum batas)"
        )
    return in_sample, split_idx


def split_raw_holdout(raw: pl.DataFrame, holdout_fraction: float = HOLDOUT_FRACTION) -> tuple[pl.DataFrame, int]:
    """Potong data mentah sebelum rekayasa fitur agar bar holdout tidak pernah disentuh in-sample."""
    if not (0.0 < holdout_fraction < 1.0):
        raise ValueError(f"holdout_fraction harus di antara 0 dan 1, dapat {holdout_fraction}")
    split_idx = int(raw.height * (1.0 - holdout_fraction))
    if split_idx <= 0 or split_idx >= raw.height:
        raise ValueError(f"ukuran data ({raw.height}) terlalu kecil untuk split holdout {holdout_fraction}")
    return raw[:split_idx], split_idx


def holdout_features(
    raw: pl.DataFrame,
    split_idx: int,
    feature_cols: list[str] | None = None,
    *,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
) -> pl.DataFrame:
    """Bangun fitur kausal untuk segmen holdout (>= split_idx) memakai riwayat masa lalu sebagai warmup."""
    return (
        raw.with_row_index("_row")
        .pipe(features, feature_cols=feature_cols, fee=fee, sell_tax=sell_tax)
        .filter(pl.col("_row") >= split_idx)
        .drop("_row")
    )


def parse_threshold(value: str) -> float | str:
    text = str(value).strip().lower()
    if text == "auto":
        return "auto"
    thr = float(text)
    if not math.isfinite(thr) or thr <= 0.0 or thr > 1.0:
        raise ValueError(f"threshold harus 'auto' atau float di (0, 1], dapat {value!r}")
    return thr


def breakeven_probability(fwd_ret: np.ndarray, fee: float = FEE, sell_tax: float = SELL_TAX) -> float:
    """Probabilitas menang impas pasca-biaya (2 * fee + sell_tax) dari distribusi return net latih."""
    sell_tax = validate_sell_tax(sell_tax)
    net = np.asarray(fwd_ret, dtype=np.float64) - (2.0 * fee + sell_tax)
    wins = net[net > 0.0]
    losses = -net[net <= 0.0]
    if wins.size == 0 or losses.size == 0:
        return 0.5
    avg_win = float(np.mean(wins))
    avg_loss = float(np.mean(losses))
    denom = avg_win + avg_loss
    if denom <= 0.0:
        return 0.5
    return float(np.clip(avg_loss / denom, 0.05, 0.95))


def select_threshold_from_oof(
    probs: np.ndarray,
    fwd_ret: np.ndarray,
    close: np.ndarray,
    *,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
    horizon: int = HORIZON,
    min_prob: float | None = None,
    min_trades: int | None = None,
    step: float = 0.01,
    max_prob: float = 0.85,
) -> dict:
    """Pilih threshold di atas break-even dari skor OOF internal; abstain (1.0) bila tak ada edge pasca-biaya."""
    sell_tax = validate_sell_tax(sell_tax)
    p_be = breakeven_probability(fwd_ret, fee=fee, sell_tax=sell_tax) if min_prob is None else float(min_prob)
    start = min(max_prob, math.ceil(p_be * 100.0) / 100.0)
    grid = np.round(np.arange(start, max_prob + step * 0.5, step), 2)
    req_trades = max(10, int(0.01 * len(probs))) if min_trades is None else int(min_trades)

    # Iterasi menurun agar bila terjadi seri pnl_sum, threshold lebih tinggi (lebih sedikit trade) dipilih.
    best_cand_thr: float | None = None
    best_cand_pnl: float | None = None
    best_cand_trades = 0
    for thr in grid[::-1]:
        m = evaluate_fold(
            probs,
            fwd_ret,
            close,
            threshold=float(thr),
            fee=fee,
            sell_tax=sell_tax,
            horizon=horizon,
        )
        if m["trades"] < req_trades:
            continue
        if best_cand_pnl is None or m["pnl_sum"] > best_cand_pnl:
            best_cand_pnl = float(m["pnl_sum"])
            best_cand_thr = float(thr)
            best_cand_trades = int(m["trades"])

    if best_cand_thr is not None and best_cand_pnl is not None and best_cand_pnl > 0.0:
        return {
            "threshold": best_cand_thr,
            "abstained": False,
            "p_be": p_be,
            "grid_start": float(start),
            "min_trades": req_trades,
            "inner_samples": int(len(probs)),
            "best_candidate_threshold": best_cand_thr,
            "best_candidate_pnl": best_cand_pnl,
            "best_candidate_trades": best_cand_trades,
            "reason": "ok",
        }

    reason = (
        "tidak ada kandidat >= min_trades"
        if best_cand_thr is None
        else f"pnl_sum terbaik internal {best_cand_pnl:+.4f} <= 0"
    )
    return {
        "threshold": 1.0,
        "abstained": True,
        "p_be": p_be,
        "grid_start": float(start),
        "min_trades": req_trades,
        "inner_samples": int(len(probs)),
        "best_candidate_threshold": best_cand_thr,
        "best_candidate_pnl": best_cand_pnl,
        "best_candidate_trades": best_cand_trades,
        "reason": reason,
    }


def calibrate_threshold(
    x_train: np.ndarray,
    y_train: np.ndarray,
    fwd_train: np.ndarray,
    close_train: np.ndarray,
    params: dict | None = None,
    *,
    embargo: int = EMBARGO,
    horizon: int = HORIZON,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
    seed: int = DEFAULT_SEED,
    n_jobs: int = 1,
    inner_folds: int = INTERNAL_FOLDS,
    min_trades: int | None = None,
) -> dict:
    """Kalibrasi threshold hanya dari skor OOF kronologis ber-embargo di dalam segmen train."""
    sell_tax = validate_sell_tax(sell_tax)
    m = len(x_train)
    first = m // 2
    step = (m - first) // inner_folds
    splits: list[tuple[int, int, int]] = []
    if step > embargo:
        for j in range(inner_folds):
            tr_end = first + j * step
            va_start = tr_end + embargo
            va_end = m if j == inner_folds - 1 else min(tr_end + step, m)
            if va_start < va_end:
                splits.append((tr_end, va_start, va_end))
    else:
        tr_end = (m * 2) // 3
        va_start = tr_end + embargo
        if 0 < tr_end and va_start < m:
            splits.append((tr_end, va_start, m))

    oof_probs: list[np.ndarray] = []
    oof_fwd: list[np.ndarray] = []
    oof_close: list[np.ndarray] = []
    for tr_end, va_start, va_end in splits:
        validate_split_bounds(0, tr_end, va_start, va_end, horizon=horizon, embargo=embargo)
        if len(set(y_train[:tr_end])) < 2:
            continue
        clf = lgb.LGBMClassifier(**build_model_params(params, seed=seed, n_jobs=n_jobs))
        clf.fit(x_train[:tr_end], y_train[:tr_end])
        oof_probs.append(clf.predict_proba(x_train[va_start:va_end])[:, 1])
        oof_fwd.append(fwd_train[va_start:va_end])
        oof_close.append(close_train[va_start:va_end])

    if not oof_probs:
        return {
            "threshold": 1.0,
            "abstained": True,
            "p_be": breakeven_probability(fwd_train, fee=fee, sell_tax=sell_tax),
            "grid_start": 0.5,
            "min_trades": 0 if min_trades is None else int(min_trades),
            "inner_samples": 0,
            "best_candidate_threshold": None,
            "best_candidate_pnl": None,
            "best_candidate_trades": 0,
            "reason": "data internal terlalu kecil",
        }

    return select_threshold_from_oof(
        np.concatenate(oof_probs),
        np.concatenate(oof_fwd),
        np.concatenate(oof_close),
        fee=fee,
        sell_tax=sell_tax,
        horizon=horizon,
        min_prob=breakeven_probability(fwd_train, fee=fee, sell_tax=sell_tax),
        min_trades=min_trades,
    )


def validate_n_trials(n_trials: int) -> int:
    if isinstance(n_trials, bool) or not isinstance(n_trials, int):
        raise ValueError(f"n_trials harus integer, dapat {n_trials!r}")
    if n_trials < 1 or n_trials > MAX_N_TRIALS:
        raise ValueError(f"n_trials harus di antara 1 dan {MAX_N_TRIALS}, dapat {n_trials}")
    return n_trials


def validate_split_bounds(
    train_start: int,
    train_end: int,
    test_start: int,
    test_end: int,
    horizon: int = HORIZON,
    embargo: int = EMBARGO,
) -> None:
    """Pastikan embargo >= horizon dan rentang label train tidak menimpa test."""
    if horizon < 1:
        raise ValueError(f"horizon harus >= 1, dapat {horizon}")
    if embargo < horizon:
        raise ValueError(f"embargo ({embargo}) harus >= horizon ({horizon})")
    if not (0 <= train_start < train_end):
        raise ValueError(f"rentang train tidak valid: [{train_start}, {train_end})")
    if test_start >= test_end:
        raise ValueError(f"rentang test tidak valid: [{test_start}, {test_end})")
    if test_start - train_end < embargo:
        raise ValueError(
            f"jarak embargo kurang: test_start ({test_start}) - train_end ({train_end}) < {embargo}"
        )
    last_train_label_idx = (train_end - 1) + horizon
    if last_train_label_idx >= test_start:
        raise ValueError(
            f"kebocoran label: indeks akhir label train ({last_train_label_idx}) >= test_start ({test_start})"
        )


def max_drawdown(equity: np.ndarray) -> float:
    if equity.size == 0:
        return 0.0
    peaks = np.maximum.accumulate(equity)
    valid = peaks > 0
    if not np.any(valid):
        return 0.0
    dd = np.zeros_like(equity, dtype=np.float64)
    dd[valid] = 1.0 - equity[valid] / peaks[valid]
    return float(np.max(dd))


def evaluate_fold(
    probs: np.ndarray,
    fwd_ret: np.ndarray,
    close: np.ndarray,
    *,
    threshold: float = THRESHOLD,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
    horizon: int = HORIZON,
) -> dict:
    """Evaluasi posisi long non-overlapping (tahan horizon lilin) pasca-biaya (2 * fee + sell_tax)."""
    sell_tax = validate_sell_tax(sell_tax)
    if not (len(probs) == len(fwd_ret) == len(close)):
        raise ValueError("panjang probs, fwd_ret, dan close harus sama")
    if len(probs) == 0:
        raise ValueError("data evaluasi kosong")
    if horizon < 1:
        raise ValueError(f"horizon harus >= 1, dapat {horizon}")

    round_trip_cost = 2.0 * fee + sell_tax
    trade_returns: list[float] = []
    equity_curve = [1.0]
    eq = 1.0
    i = 0
    n = len(probs)
    while i < n:
        if probs[i] > threshold:
            r_net = float(fwd_ret[i] - round_trip_cost)
            trade_returns.append(r_net)
            eq = max(0.0, eq * (1.0 + r_net))
            equity_curve.append(eq)
            i += horizon
        else:
            i += 1

    trades = len(trade_returns)
    if trades > 0:
        arr = np.asarray(trade_returns, dtype=np.float64)
        wins = int(np.sum(arr > 0.0))
        win_rate = float(wins / trades)
        pnl_sum = float(np.sum(arr))
        net_return = float(eq - 1.0)
        mdd = max_drawdown(np.asarray(equity_curve, dtype=np.float64))
    else:
        wins = 0
        win_rate = float("nan")
        pnl_sum = 0.0
        net_return = 0.0
        mdd = 0.0

    bh_net_return = float(close[-1] / close[0] - 1.0 - round_trip_cost) if len(close) > 1 else -round_trip_cost
    bh_mdd = max_drawdown(close / close[0])
    return {
        "trades": trades,
        "wins": wins,
        "win_rate": win_rate,
        "pnl_sum": pnl_sum,
        "net_return": net_return,
        "max_drawdown": mdd,
        "bh_net_return": bh_net_return,
        "bh_max_drawdown": bh_mdd,
        "no_trade_return": 0.0,
        "no_trade_max_drawdown": 0.0,
    }


def build_model_params(
    params: dict | None = None,
    *,
    seed: int = DEFAULT_SEED,
    n_jobs: int = 1,
) -> dict:
    base = {
        "n_estimators": 200,
        "learning_rate": 0.03,
        "num_leaves": 15,
        "max_depth": -1,
        "min_child_samples": 50,
        "subsample": 1.0,
        "subsample_freq": 1,
        "colsample_bytree": 1.0,
        "reg_alpha": 0.0,
        "reg_lambda": 0.0,
    }
    if params:
        base.update(params)
    # deterministic=True + force_col_wise=True menjaga hasil identik untuk seed yang sama.
    base.update({
        "random_state": seed,
        "deterministic": True,
        "force_col_wise": True,
        "n_jobs": n_jobs,
        "verbose": -1,
    })
    return base


def fit_model(
    df: pl.DataFrame,
    params: dict | None = None,
    *,
    feature_cols: list[str] | None = None,
    seed: int = DEFAULT_SEED,
    n_jobs: int = 1,
) -> lgb.LGBMClassifier:
    cols = FEATURES if feature_cols is None else feature_cols
    model = lgb.LGBMClassifier(**build_model_params(params, seed=seed, n_jobs=n_jobs))
    model.fit(df.select(cols).to_numpy(), df["label"].to_numpy())
    return model


def walk_forward(
    df: pl.DataFrame,
    folds: int = DEFAULT_FOLDS,
    params: dict | None = None,
    *,
    feature_cols: list[str] | None = None,
    embargo: int = EMBARGO,
    horizon: int = HORIZON,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
    threshold: float | str = THRESHOLD,
    seed: int = DEFAULT_SEED,
    n_jobs: int = 1,
    inner_folds: int = INTERNAL_FOLDS,
) -> list[dict]:
    sell_tax = validate_sell_tax(sell_tax)
    if folds < 1:
        raise ValueError(f"folds harus >= 1, dapat {folds}")
    if embargo < horizon:
        raise ValueError(f"embargo ({embargo}) harus >= horizon ({horizon})")
    thr_spec = parse_threshold(str(threshold)) if isinstance(threshold, str) else float(threshold)
    if isinstance(thr_spec, float) and (not math.isfinite(thr_spec) or thr_spec <= 0.0 or thr_spec > 1.0):
        raise ValueError(f"threshold tidak valid: {threshold!r}")

    cols = FEATURES if feature_cols is None else feature_cols
    n = df.height
    first_train = n // 2
    step = (n - first_train) // folds
    if step <= embargo:
        raise ValueError(f"ukuran data ({n}) terlalu kecil untuk {folds} fold dengan embargo {embargo}")

    x_all = df.select(cols).to_numpy()
    y_all = df["label"].to_numpy()
    fwd_all = df["fwd_ret"].to_numpy()
    close_all = df["close"].to_numpy()

    results = []
    for k in range(folds):
        train_start = 0
        train_end = first_train + k * step
        test_start = train_end + embargo
        test_end = n if k == folds - 1 else min(train_end + step, n)
        if test_start >= test_end:
            break
        validate_split_bounds(train_start, train_end, test_start, test_end, horizon=horizon, embargo=embargo)

        if thr_spec == "auto":
            thr_info = calibrate_threshold(
                x_all[train_start:train_end],
                y_all[train_start:train_end],
                fwd_all[train_start:train_end],
                close_all[train_start:train_end],
                params=params,
                embargo=embargo,
                horizon=horizon,
                fee=fee,
                sell_tax=sell_tax,
                seed=seed,
                n_jobs=n_jobs,
                inner_folds=inner_folds,
            )
            fold_thr = float(thr_info["threshold"])
        else:
            fold_thr = float(thr_spec)
            thr_info = {"threshold": fold_thr, "abstained": False, "reason": "fixed"}

        model = lgb.LGBMClassifier(**build_model_params(params, seed=seed, n_jobs=n_jobs))
        model.fit(x_all[train_start:train_end], y_all[train_start:train_end])
        p = model.predict_proba(x_all[test_start:test_end])[:, 1]
        y = y_all[test_start:test_end]
        auc = float(roc_auc_score(y, p)) if len(set(y)) > 1 else float("nan")
        metrics = evaluate_fold(
            p,
            fwd_all[test_start:test_end],
            close_all[test_start:test_end],
            threshold=fold_thr,
            fee=fee,
            sell_tax=sell_tax,
            horizon=horizon,
        )
        results.append({
            "fold": k,
            "train_start": train_start,
            "train_end": train_end,
            "train_label_end": (train_end - 1) + horizon,
            "test_start": test_start,
            "test_end": test_end,
            "embargo_gap": test_start - train_end,
            "threshold": fold_thr,
            "threshold_info": thr_info,
            "auc": auc,
            **metrics,
            "model": model,
        })

    if not results:
        raise ValueError("tidak ada fold walk-forward valid yang terbentuk")
    return results


def summarize_results(results: list[dict]) -> dict:
    if not results:
        raise ValueError("results kosong")

    aucs = [r["auc"] for r in results if not math.isnan(r["auc"])]
    mean_auc = float(np.mean(aucs)) if aucs else float("nan")
    total_trades = int(sum(r["trades"] for r in results))
    total_wins = int(sum(r["wins"] for r in results))
    overall_win_rate = float(total_wins / total_trades) if total_trades > 0 else float("nan")
    pnl_sums = [r["pnl_sum"] for r in results]
    net_returns = [r["net_return"] for r in results]
    mdds = [r["max_drawdown"] for r in results]
    bh_returns = [r["bh_net_return"] for r in results]
    bh_mdds = [r["bh_max_drawdown"] for r in results]

    compounded_net = float(np.prod([1.0 + r for r in net_returns]) - 1.0)
    bh_compounded = float(np.prod([1.0 + r for r in bh_returns]) - 1.0)
    return {
        "folds": len(results),
        "mean_auc": mean_auc,
        "total_trades": total_trades,
        "mean_trades": float(total_trades / len(results)),
        "total_wins": total_wins,
        "overall_win_rate": overall_win_rate,
        "total_pnl_sum": float(np.sum(pnl_sums)),
        "mean_pnl_sum": float(np.mean(pnl_sums)),
        "compounded_net_return": compounded_net,
        "mean_net_return": float(np.mean(net_returns)),
        "mean_max_drawdown": float(np.mean(mdds)),
        "worst_max_drawdown": float(np.max(mdds)),
        "bh_compounded_net_return": bh_compounded,
        "bh_mean_net_return": float(np.mean(bh_returns)),
        "bh_mean_max_drawdown": float(np.mean(bh_mdds)),
        "bh_worst_max_drawdown": float(np.max(bh_mdds)),
        "no_trade_return": 0.0,
        "no_trade_max_drawdown": 0.0,
    }


def tune_hyperparameters(
    df_in: pl.DataFrame,
    n_trials: int = DEFAULT_N_TRIALS,
    seed: int = DEFAULT_SEED,
    folds: int = DEFAULT_FOLDS,
    *,
    feature_cols: list[str] | None = None,
    embargo: int = EMBARGO,
    horizon: int = HORIZON,
    fee: float = FEE,
    sell_tax: float = SELL_TAX,
    threshold: float | str = THRESHOLD,
    n_jobs: int = 1,
) -> dict:
    """Tuning Optuna deterministik pada segmen in-sample saja (memaksimalkan rata-rata AUC walk-forward)."""
    n_trials = validate_n_trials(n_trials)
    sell_tax = validate_sell_tax(sell_tax)
    # AUC tidak bergantung pada threshold; pakai threshold tetap saat tuning agar tidak menambah refit internal.
    opt_threshold = THRESHOLD if threshold == "auto" else float(threshold)

    def objective(trial: optuna.Trial) -> float:
        params = {
            "n_estimators": trial.suggest_int("n_estimators", 50, 350, step=50),
            "learning_rate": trial.suggest_float("learning_rate", 0.01, 0.1, log=True),
            "num_leaves": trial.suggest_int("num_leaves", 7, 31),
            "max_depth": trial.suggest_int("max_depth", 3, 7),
            "min_child_samples": trial.suggest_int("min_child_samples", 30, 150, step=10),
            "subsample": trial.suggest_float("subsample", 0.6, 1.0, step=0.1),
            "colsample_bytree": trial.suggest_float("colsample_bytree", 0.6, 1.0, step=0.1),
            "reg_alpha": trial.suggest_float("reg_alpha", 1e-3, 10.0, log=True),
            "reg_lambda": trial.suggest_float("reg_lambda", 1e-3, 10.0, log=True),
        }
        res = walk_forward(
            df_in,
            folds=folds,
            params=params,
            feature_cols=feature_cols,
            embargo=embargo,
            horizon=horizon,
            fee=fee,
            sell_tax=sell_tax,
            threshold=opt_threshold,
            seed=seed,
            n_jobs=n_jobs,
        )
        summary = summarize_results(res)
        trial.set_user_attr("total_trades", summary["total_trades"])
        trial.set_user_attr("total_pnl_sum", summary["total_pnl_sum"])
        trial.set_user_attr("compounded_net_return", summary["compounded_net_return"])
        trial.set_user_attr("worst_max_drawdown", summary["worst_max_drawdown"])
        return 0.5 if math.isnan(summary["mean_auc"]) else summary["mean_auc"]

    prev_verbosity = optuna.logging.get_verbosity()
    optuna.logging.set_verbosity(optuna.logging.WARNING)
    try:
        sampler = optuna.samplers.TPESampler(seed=seed)
        study = optuna.create_study(direction="maximize", sampler=sampler)
        study.optimize(objective, n_trials=n_trials, n_jobs=1)
    finally:
        optuna.logging.set_verbosity(prev_verbosity)

    return {
        "best_params": dict(study.best_params),
        "best_value": float(study.best_value),
        "best_attrs": dict(study.best_trial.user_attrs),
        "n_trials": len(study.trials),
        "seed": seed,
    }


def export_onnx(
    model: lgb.LGBMClassifier,
    path: Path,
    *,
    n_features: int | None = None,
) -> None:
    from onnxmltools import convert_lightgbm
    from onnxmltools.convert.common.data_types import FloatTensorType

    feat_count = int(getattr(model, "n_features_in_", len(FEATURES))) if n_features is None else int(n_features)
    onx = convert_lightgbm(
        model,
        initial_types=[("features", FloatTensorType([None, feat_count]))],
        zipmap=False,
        target_opset=15,
    )
    # onnxmltools menetapkan output label sebagai Int64Type (shape [1]) dan calculate_lgbm_zipmap
    # tidak menyebarkan dimensi batch dinamis; hapus dim_value=1 agar bebas warning onnxruntime.
    for out in onx.graph.output:
        if out.name == "label" and out.type.WhichOneof("value") == "tensor_type":
            dims = out.type.tensor_type.shape.dim
            if len(dims) == 1 and dims[0].dim_value == 1:
                dims[0].ClearField("dim_value")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(onx.SerializeToString())


def _fmt_opt(val: float, fmt: str) -> str:
    return "n/a" if math.isnan(val) else format(val, fmt)


def _print_fold(r: dict) -> None:
    info = r.get("threshold_info", {})
    thr_txt = f"{r['threshold']:.2f}"
    if info.get("abstained"):
        cand = info.get("best_candidate_threshold")
        cand_pnl = info.get("best_candidate_pnl")
        cand_txt = f", cand={cand:.2f} ({cand_pnl:+.4f})" if cand is not None and cand_pnl is not None else ""
        thr_txt += f" (abstain, p_be={info.get('p_be', float('nan')):.2f}{cand_txt})"
    elif "p_be" in info:
        thr_txt += f" (auto, p_be={info['p_be']:.2f}, in_pnl={info['best_candidate_pnl']:+.4f})"
    print(
        f"fold {r['fold']} [{r['test_start']}:{r['test_end']}] (embargo={r['embargo_gap']}, thr={thr_txt}): "
        f"AUC {_fmt_opt(r['auc'], '.4f')}, trades {r['trades']}, "
        f"WR {_fmt_opt(r['win_rate'] * 100, '.1f')}{'%' if not math.isnan(r['win_rate']) else ''}, "
        f"PnL sum {r['pnl_sum']:+.4f}, net ret {r['net_return']:+.4%}, DD {r['max_drawdown']:.2%} | "
        f"B&H {r['bh_net_return']:+.4%} (DD {r['bh_max_drawdown']:.2%}) | no-trade +0.0000%"
    )


def _print_summary(s: dict, *, fee: float = FEE, sell_tax: float = SELL_TAX) -> None:
    sell_tax = validate_sell_tax(sell_tax)
    round_trip_cost = 2.0 * fee + sell_tax
    wr = _fmt_opt(s["overall_win_rate"] * 100, ".1f")
    wr_suffix = "%" if not math.isnan(s["overall_win_rate"]) else ""
    print(
        f"RINGKASAN ({s['folds']} fold, pasca-biaya {round_trip_cost:.3%} round-trip, "
        f"fee={fee:.4f}/order, pajak jual={sell_tax:.2%}): "
        f"mean AUC {_fmt_opt(s['mean_auc'], '.4f')}, total trades {s['total_trades']} "
        f"(avg {s['mean_trades']:.1f}/fold), WR {wr}{wr_suffix}, "
        f"PnL sum total {s['total_pnl_sum']:+.4f} (avg {s['mean_pnl_sum']:+.4f}/fold), "
        f"net ret majemuk {s['compounded_net_return']:+.4%} (avg {s['mean_net_return']:+.4%}/fold), "
        f"DD avg {s['mean_max_drawdown']:.2%} / terburuk {s['worst_max_drawdown']:.2%}"
    )
    print(
        f"PEMBANDING: "
        f"B&H (pasca-biaya {round_trip_cost:.3%}) majemuk {s['bh_compounded_net_return']:+.4%} "
        f"(avg {s['bh_mean_net_return']:+.4%}/fold, DD avg {s['bh_mean_max_drawdown']:.2%} / "
        f"terburuk {s['bh_worst_max_drawdown']:.2%}) | "
        f"no-trade {s['no_trade_return']:+.4%} (DD {s['no_trade_max_drawdown']:.2%})"
    )


def main(argv: list[str] | None = None) -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--csv")
    ap.add_argument("--out", default="../models/lgbm.onnx")
    ap.add_argument("--n-trials", type=int, default=DEFAULT_N_TRIALS)
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--folds", type=int, default=DEFAULT_FOLDS)
    ap.add_argument("--threshold", default=DEFAULT_THRESHOLD_MODE, help="'auto' atau float di (0, 1]")
    ap.add_argument("--feature-set", choices=tuple(FEATURE_SETS.keys()), default="v2")
    ap.add_argument(
        "--sell-tax",
        type=float,
        default=SELL_TAX,
        help=f"pajak jual kripto (PPh 22) finite di [0.0, {MAX_SELL_TAX}], default {SELL_TAX}",
    )
    ap.add_argument(
        "--cutoff-ms",
        type=int,
        default=None,
        help=f"batas tanggal tetap ms UTC (default otomatis {TRAIN_CUTOFF_MS} untuk data nyata)",
    )
    ap.add_argument("--eval-holdout", action="store_true")
    a = ap.parse_args(argv)

    n_trials = validate_n_trials(a.n_trials)
    thr_spec = parse_threshold(a.threshold)
    sell_tax = validate_sell_tax(a.sell_tax)
    feature_cols = FEATURE_SETS[a.feature_set]
    t0 = time.perf_counter()

    raw = pl.read_csv(a.csv) if a.csv else synthetic()
    uses_real_epoch = raw.height > 0 and int(raw["ts"].max()) >= REAL_EPOCH_THRESHOLD_MS
    if a.cutoff_ms is not None:
        raw_in, split_idx = split_raw_by_cutoff(raw, a.cutoff_ms)
        split_label = f"in-sample (< {a.cutoff_ms})"
    elif uses_real_epoch:
        raw_in, split_idx = split_raw_by_cutoff(raw, TRAIN_CUTOFF_MS)
        split_label = "in-sample (< 2025-11-23T00:00Z)"
    else:
        raw_in, split_idx = split_raw_holdout(raw, HOLDOUT_FRACTION)
        split_label = "in-sample 80%"
    df_in = features(raw_in, feature_cols=feature_cols, fee=FEE, sell_tax=sell_tax)

    print(
        f"data: {raw.height} bar | {split_label}: {raw_in.height} bar ({df_in.height} sampel berfitur) | "
        f"holdout: {raw.height - split_idx} bar | fee={FEE:.4f}/order | sell_tax={sell_tax:.4f} | "
        f"round_trip={2 * FEE + sell_tax:.4f} | horizon={HORIZON} | "
        f"embargo={EMBARGO} | fitur={a.feature_set} ({len(feature_cols)}) | threshold={thr_spec}"
    )
    tuning = tune_hyperparameters(
        df_in,
        n_trials=n_trials,
        seed=a.seed,
        folds=a.folds,
        feature_cols=feature_cols,
        embargo=EMBARGO,
        horizon=HORIZON,
        fee=FEE,
        sell_tax=sell_tax,
        threshold=thr_spec,
    )
    best_params = tuning["best_params"]
    print(f"Optuna selesai: {tuning['n_trials']} trial (seed={a.seed}), best mean AUC={tuning['best_value']:.4f}")
    print(f"parameter terbaik: {best_params}")

    res = walk_forward(
        df_in,
        folds=a.folds,
        params=best_params,
        feature_cols=feature_cols,
        embargo=EMBARGO,
        horizon=HORIZON,
        fee=FEE,
        sell_tax=sell_tax,
        threshold=thr_spec,
        seed=a.seed,
    )
    for r in res:
        _print_fold(r)
    summary = summarize_results(res)
    _print_summary(summary, fee=FEE, sell_tax=sell_tax)

    final_model = fit_model(df_in, best_params, feature_cols=feature_cols, seed=a.seed)
    final_thr_info = None
    if thr_spec == "auto":
        final_thr_info = calibrate_threshold(
            df_in.select(feature_cols).to_numpy(),
            df_in["label"].to_numpy(),
            df_in["fwd_ret"].to_numpy(),
            df_in["close"].to_numpy(),
            params=best_params,
            embargo=EMBARGO,
            horizon=HORIZON,
            fee=FEE,
            sell_tax=sell_tax,
            seed=a.seed,
        )
        final_threshold = float(final_thr_info["threshold"])
        final_abstained = bool(final_thr_info["abstained"])
    else:
        final_threshold = float(thr_spec)
        final_abstained = False

    cv_all_abstained = bool(res) and all(
        r.get("threshold_info", {}).get("abstained", False) for r in res
    )
    should_export = not (thr_spec == "auto" and (cv_all_abstained or final_abstained))
    out_path = Path(a.out)
    meta_path = out_path.with_name(out_path.name + ".meta.json")
    meta = {
        "feature_set": a.feature_set,
        "features": list(feature_cols),
        "threshold_spec": str(thr_spec),
        "final_threshold": final_threshold,
        "final_threshold_abstained": final_abstained,
        "cv_all_abstained": cv_all_abstained,
        "exported": should_export,
        "n_trials": int(n_trials),
        "folds": int(a.folds),
        "seed": int(a.seed),
        "fee": float(FEE),
        "sell_tax": float(sell_tax),
        "horizon": int(HORIZON),
        "embargo": int(EMBARGO),
        "mean_auc": None if not math.isfinite(summary["mean_auc"]) else float(summary["mean_auc"]),
        "total_trades": int(summary["total_trades"]),
        "holdout_locked": not bool(a.eval_holdout),
    }
    meta_path.parent.mkdir(parents=True, exist_ok=True)
    meta_path.write_text(json.dumps(meta, indent=2, allow_nan=False) + "\n", encoding="utf-8")

    if should_export:
        export_onnx(final_model, out_path, n_features=len(feature_cols))
        print(f"model diekspor ke {a.out}; metadata: {meta_path}; fitur: {feature_cols}")
    else:
        print(
            f"ekspor ONNX dilewati karena seluruh fold/kalibrasi abstain "
            f"(tidak ada edge pasca-biaya); metadata: {meta_path}"
        )

    if a.eval_holdout:
        hold_thr = final_threshold
        hold_thr_txt = f"{hold_thr:.2f}"
        if thr_spec == "auto":
            if final_abstained:
                hold_thr_txt += " (abstain)"
            elif cv_all_abstained:
                hold_thr_txt += " (CV abstain)"
        df_hold = holdout_features(raw, split_idx, feature_cols=feature_cols, fee=FEE, sell_tax=sell_tax)
        probs = final_model.predict_proba(df_hold.select(feature_cols).to_numpy())[:, 1]
        y_hold = df_hold["label"].to_numpy()
        auc_hold = float(roc_auc_score(y_hold, probs)) if len(set(y_hold)) > 1 else float("nan")
        mh = evaluate_fold(
            probs,
            df_hold["fwd_ret"].to_numpy(),
            df_hold["close"].to_numpy(),
            threshold=hold_thr,
            fee=FEE,
            sell_tax=sell_tax,
            horizon=HORIZON,
        )
        wr = _fmt_opt(mh["win_rate"] * 100, ".1f")
        wr_suffix = "%" if not math.isnan(mh["win_rate"]) else ""
        print(
            f"HOLDOUT ({df_hold.height} sampel, thr={hold_thr_txt}): AUC {_fmt_opt(auc_hold, '.4f')}, trades {mh['trades']}, "
            f"WR {wr}{wr_suffix}, PnL sum {mh['pnl_sum']:+.4f}, net ret {mh['net_return']:+.4%}, "
            f"DD {mh['max_drawdown']:.2%} | B&H {mh['bh_net_return']:+.4%} (DD {mh['bh_max_drawdown']:.2%}) | "
            f"no-trade +0.0000%"
        )
    else:
        print("HOLDOUT TERKUNCI: 20% data terakhir tidak disentuh/dievaluasi (gunakan --eval-holdout bila siap).")

    print(f"durasi total: {time.perf_counter() - t0:.2f} detik")


if __name__ == "__main__":
    main()
