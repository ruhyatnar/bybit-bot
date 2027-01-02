import math
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
import polars as pl
import pytest

import train_example as t


def test_pipeline_and_onnx_matches(tmp_path: Path, capfd: pytest.CaptureFixture[str]):
    df = t.features(t.synthetic(3000))
    res = t.walk_forward(df, folds=3)
    assert len(res) == 3
    model = res[-1]["model"]
    out = tmp_path / "m.onnx"
    t.export_onnx(model, out)

    proto = onnx.load(str(out))
    onnx.checker.check_model(proto)
    assert any(op.domain == "" and op.version <= 15 for op in proto.opset_import)
    assert proto.graph.output[0].name == "label"
    label_dims = proto.graph.output[0].type.tensor_type.shape.dim
    assert len(label_dims) == 1 and not label_dims[0].HasField("dim_value")
    assert proto.graph.output[1].type.WhichOneof("value") == "tensor_type"

    sess = ort.InferenceSession(str(out))
    x_all = df.select(t.FEATURES).to_numpy()[:200].astype(np.float32)
    for bs in (1, 2, 10, 200):
        outputs = sess.run(None, {"features": x_all[:bs]})
        assert outputs[0].shape == (bs,)
        assert outputs[1].shape == (bs, 2)
    captured = capfd.readouterr()
    assert "VerifyOutputSizes" not in captured.err

    outputs = sess.run(None, {"features": x_all})
    onnx_p = outputs[1][:, 1]
    py_p = model.predict_proba(x_all)[:, 1]
    assert np.allclose(onnx_p, py_p, atol=1e-4)


def test_no_lookahead_in_features():
    """Mengubah OHLCV di masa depan tidak boleh mengubah fitur mana pun di masa lalu."""
    df = t.synthetic(600)
    changed = df.with_columns(
        pl.when(pl.int_range(pl.len()) >= 550).then(pl.col("open") * 2.5).otherwise(pl.col("open")).alias("open"),
        pl.when(pl.int_range(pl.len()) >= 550).then(pl.col("high") * 4.0).otherwise(pl.col("high")).alias("high"),
        pl.when(pl.int_range(pl.len()) >= 550).then(pl.col("low") * 0.25).otherwise(pl.col("low")).alias("low"),
        pl.when(pl.int_range(pl.len()) >= 550).then(pl.col("close") * 3.0).otherwise(pl.col("close")).alias("close"),
        pl.when(pl.int_range(pl.len()) >= 550).then(pl.col("volume") * 20.0).otherwise(pl.col("volume")).alias("volume"),
    )
    a = t.features(df).filter(pl.col("ts") < 500 * 3_600_000).select(t.FEATURES)
    b = t.features(changed).filter(pl.col("ts") < 500 * 3_600_000).select(t.FEATURES)
    assert len(t.FEATURES) > len(t.BASELINE_FEATURES)
    assert a.height > 400
    assert a.equals(b)
    for col in t.FEATURES:
        assert np.all(np.isfinite(a[col].to_numpy()))

    flat = pl.DataFrame({
        "ts": np.arange(120) * 3_600_000,
        "open": np.full(120, 100.0),
        "high": np.full(120, 100.0),
        "low": np.full(120, 100.0),
        "close": np.full(120, 100.0),
        "volume": np.full(120, 5.0),
    })
    flat_f = t.features(flat)
    assert flat_f.height > 0
    for col in t.FEATURES:
        assert np.all(np.isfinite(flat_f[col].to_numpy()))


def test_parse_threshold_and_breakeven_and_selection():
    assert t.parse_threshold("auto") == "auto"
    assert t.parse_threshold(" AUTO ") == "auto"
    assert t.parse_threshold("0.55") == 0.55
    assert t.parse_threshold("1.0") == 1.0
    for bad in ("0", "-0.2", "1.01", "nan", "inf", "abc"):
        with pytest.raises(ValueError):
            t.parse_threshold(bad)

    # Kemenangan bersih +0.01 dan kekalahan bersih -0.01 -> impas di 0.50 (tanpa pajak jual).
    fwd = np.array([0.012, -0.008] * 50, dtype=np.float64)
    assert np.isclose(t.breakeven_probability(fwd, fee=0.001, sell_tax=0.0), 0.50)

    # Edge positif di atas break-even -> threshold dipilih >= ceil(p_be * 100)/100.
    n = 200
    probs = np.linspace(0.30, 0.80, n)
    fwd_edge = np.where(probs > 0.62, 0.015, -0.005)
    close = np.full(n, 100.0)
    sel = t.select_threshold_from_oof(probs, fwd_edge, close, fee=0.001, sell_tax=0.0, horizon=4, min_trades=5)
    assert not sel["abstained"]
    assert sel["threshold"] >= math.ceil(sel["p_be"] * 100.0) / 100.0
    assert sel["best_candidate_pnl"] > 0.0

    # Tanpa edge pasca-biaya -> abstain (threshold = 1.0).
    fwd_neg = np.full(n, -0.001)
    abstain = t.select_threshold_from_oof(probs, fwd_neg, close, fee=0.001, sell_tax=0.0, horizon=4, min_trades=5)
    assert abstain["abstained"]
    assert abstain["threshold"] == 1.0
    assert abstain["best_candidate_pnl"] <= 0.0

    # Seri pnl_sum -> pilih threshold lebih tinggi (lebih sedikit trade).
    probs_tie = np.array([0.55] * 20 + [0.65] * 20, dtype=np.float64)
    fwd_tie = np.array([0.002] * 20 + [0.02] * 20, dtype=np.float64)
    tie = t.select_threshold_from_oof(
        probs_tie, fwd_tie, np.full(40, 100.0), fee=0.001, sell_tax=0.0, horizon=1, min_prob=0.50, min_trades=5
    )
    assert not tie["abstained"]
    assert tie["threshold"] == 0.64


def test_threshold_calibration_no_leakage():
    """Mutasi test fold atau holdout tidak boleh mengubah threshold yang dikalibrasi dari train."""
    raw = t.synthetic(1800, seed=31)
    raw_in, split_idx = t.split_raw_holdout(raw, 0.2)
    df_a = t.features(raw_in)

    res_a = t.walk_forward(df_a, folds=3, threshold="auto", seed=42)
    # Mutasi fold uji terakhir secara ekstrem (label, fwd_ret, close, dan fitur).
    t_start = res_a[-1]["test_start"]
    idx = pl.int_range(pl.len())
    df_mut_test = df_a.with_columns(
        pl.when(idx >= t_start).then(pl.col("fwd_ret") + 0.50).otherwise(pl.col("fwd_ret")).alias("fwd_ret"),
        pl.when(idx >= t_start).then(pl.lit(1, dtype=pl.Int8)).otherwise(pl.col("label")).alias("label"),
        pl.when(idx >= t_start).then(pl.col("close") * 10.0).otherwise(pl.col("close")).alias("close"),
        pl.when(idx >= t_start).then(pl.lit(9.0)).otherwise(pl.col("ret_1")).alias("ret_1"),
    )
    res_mut_test = t.walk_forward(df_mut_test, folds=3, threshold="auto", seed=42)
    assert res_a[-1]["threshold"] == res_mut_test[-1]["threshold"]
    assert res_a[-1]["threshold_info"] == res_mut_test[-1]["threshold_info"]

    # Mutasi seluruh segmen holdout tidak boleh mengubah threshold fold mana pun.
    raw_mut_hold = raw.with_columns(
        pl.when(pl.int_range(pl.len()) >= split_idx).then(pl.col("close") * 7.0).otherwise(pl.col("close")).alias("close")
    )
    raw_in_b, _ = t.split_raw_holdout(raw_mut_hold, 0.2)
    res_b = t.walk_forward(t.features(raw_in_b), folds=3, threshold="auto", seed=42)
    for ra, rb in zip(res_a, res_b):
        assert ra["threshold"] == rb["threshold"]
        assert ra["threshold_info"] == rb["threshold_info"]


def test_embargo_gap_and_no_label_overlap():
    df = t.features(t.synthetic(2000))
    res = t.walk_forward(df, folds=4)
    assert len(res) == 4
    for r in res:
        assert r["embargo_gap"] >= t.EMBARGO >= t.HORIZON
        assert r["train_label_end"] < r["test_start"]

    with pytest.raises(ValueError):
        t.validate_split_bounds(0, 100, 100 + t.HORIZON - 1, 200, horizon=t.HORIZON, embargo=t.HORIZON)
    with pytest.raises(ValueError):
        t.validate_split_bounds(0, 100, 100 + t.HORIZON, 200, horizon=t.HORIZON, embargo=t.HORIZON - 1)
    with pytest.raises(ValueError):
        t.walk_forward(df, folds=3, embargo=t.HORIZON - 1, horizon=t.HORIZON)


def test_evaluate_fold_post_fee_and_non_overlapping():
    probs = np.array([0.8, 0.9, 0.9, 0.9, 0.8, 0.2, 0.1, 0.1], dtype=np.float64)
    fwd_ret = np.array([0.02, 0.50, 0.50, 0.50, -0.01, 0.0, 0.0, 0.0], dtype=np.float64)
    close = np.array([100.0, 102.0, 101.0, 103.0, 104.0, 103.0, 105.0, 110.0], dtype=np.float64)
    m = t.evaluate_fold(probs, fwd_ret, close, threshold=0.55, fee=0.001, sell_tax=0.0, horizon=4)
    # Entry hanya di indeks 0 dan 4 (bar 1..3 sedang menahan posisi).
    r0 = 0.02 - 0.002
    r1 = -0.01 - 0.002
    assert m["trades"] == 2
    assert m["wins"] == 1
    assert np.isclose(m["win_rate"], 0.5)
    assert np.isclose(m["pnl_sum"], r0 + r1)
    assert np.isclose(m["net_return"], (1.0 + r0) * (1.0 + r1) - 1.0)
    assert np.isclose(m["max_drawdown"], -r1)
    assert np.isclose(m["bh_net_return"], 110.0 / 100.0 - 1.0 - 0.002)
    assert m["no_trade_return"] == 0.0

    flat = t.evaluate_fold(np.full(5, 0.2), np.zeros(5), np.full(5, 100.0))
    assert flat["trades"] == 0
    assert math.isnan(flat["win_rate"])
    assert flat["pnl_sum"] == 0.0
    assert flat["net_return"] == 0.0
    assert flat["max_drawdown"] == 0.0


@pytest.mark.parametrize("bad_trials", [0, -1, 51, 100, True, False])
def test_optuna_trial_limit_rejected(bad_trials, tmp_path: Path):
    df = t.features(t.synthetic(800))
    with pytest.raises(ValueError):
        t.tune_hyperparameters(df, n_trials=bad_trials, folds=2)
    if isinstance(bad_trials, int) and not isinstance(bad_trials, bool):
        with pytest.raises(ValueError):
            t.main(["--n-trials", str(bad_trials), "--out", str(tmp_path / "x.onnx")])


def test_optuna_is_deterministic():
    df_in = t.features(t.synthetic(1200, seed=11))
    a = t.tune_hyperparameters(df_in, n_trials=3, seed=99, folds=3)
    b = t.tune_hyperparameters(df_in, n_trials=3, seed=99, folds=3)
    assert a["n_trials"] == 3
    assert a["best_params"] == b["best_params"]
    assert a["best_value"] == b["best_value"]

    res_a = t.walk_forward(df_in, folds=3, params=a["best_params"], seed=99)
    res_b = t.walk_forward(df_in, folds=3, params=b["best_params"], seed=99)
    for ra, rb in zip(res_a, res_b):
        for key in ("auc", "trades", "pnl_sum", "net_return", "max_drawdown"):
            assert ra[key] == rb[key] or (math.isnan(ra[key]) and math.isnan(rb[key]))


def test_holdout_20_percent_strictly_isolated():
    raw = t.synthetic(1500, seed=21)
    raw_in_a, split_a = t.split_raw_holdout(raw, 0.2)
    mutated = raw.with_columns(
        pl.when(pl.int_range(pl.len()) >= split_a).then(pl.col("close") * 5.0).otherwise(pl.col("close")).alias("close"),
        pl.when(pl.int_range(pl.len()) >= split_a).then(pl.col("high") * 8.0).otherwise(pl.col("high")).alias("high"),
        pl.when(pl.int_range(pl.len()) >= split_a).then(pl.col("low") * 0.2).otherwise(pl.col("low")).alias("low"),
        pl.when(pl.int_range(pl.len()) >= split_a).then(pl.col("volume") * 50.0).otherwise(pl.col("volume")).alias("volume"),
    )
    raw_in_b, split_b = t.split_raw_holdout(mutated, 0.2)
    assert split_a == split_b

    df_in_a = t.features(raw_in_a)
    df_in_b = t.features(raw_in_b)
    assert df_in_a.equals(df_in_b)

    tune_a = t.tune_hyperparameters(df_in_a, n_trials=3, seed=42, folds=3)
    tune_b = t.tune_hyperparameters(df_in_b, n_trials=3, seed=42, folds=3)
    assert tune_a["best_params"] == tune_b["best_params"]
    assert tune_a["best_value"] == tune_b["best_value"]

    res_a = t.walk_forward(df_in_a, folds=3, params=tune_a["best_params"], seed=42)
    res_b = t.walk_forward(df_in_b, folds=3, params=tune_b["best_params"], seed=42)
    for ra, rb in zip(res_a, res_b):
        for key in ("auc", "trades", "wins", "pnl_sum", "net_return", "max_drawdown"):
            assert ra[key] == rb[key] or (math.isnan(ra[key]) and math.isnan(rb[key]))

    probe = df_in_a.select(t.FEATURES).to_numpy()[:100]
    m_a = t.fit_model(df_in_a, tune_a["best_params"], seed=42)
    m_b = t.fit_model(df_in_b, tune_b["best_params"], seed=42)
    assert np.array_equal(m_a.predict_proba(probe), m_b.predict_proba(probe))


def test_main_locks_holdout_by_default(tmp_path: Path, capsys: pytest.CaptureFixture[str]):
    import json

    out = tmp_path / "model.onnx"
    meta_path = tmp_path / "model.onnx.meta.json"
    t.main(["--n-trials", "2", "--folds", "3", "--seed", "7", "--out", str(out)])
    stdout = capsys.readouterr().out
    assert "HOLDOUT TERKUNCI" in stdout
    assert "HOLDOUT (" not in stdout
    assert "threshold=auto" in stdout
    assert meta_path.exists()
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    assert meta["holdout_locked"] is True
    assert meta["sell_tax"] == t.SELL_TAX
    assert "sell_tax=0.0100" in stdout
    assert "pajak jual=1.00%" in stdout
    assert out.exists() is meta["exported"]
    if not meta["exported"]:
        assert "ekspor ONNX dilewati" in stdout

    out_base = tmp_path / "base.onnx"
    t.main([
        "--n-trials", "2", "--folds", "3", "--seed", "7",
        "--feature-set", "baseline", "--threshold", "0.55", "--out", str(out_base),
    ])
    stdout_base = capsys.readouterr().out
    assert "fitur=baseline (6)" in stdout_base
    assert "threshold=0.55" in stdout_base
    assert out_base.exists()
    base_meta = json.loads((tmp_path / "base.onnx.meta.json").read_text(encoding="utf-8"))
    assert base_meta["exported"] is True
    assert base_meta["feature_set"] == "baseline"
    assert base_meta["final_threshold"] == 0.55
    assert base_meta["final_threshold_abstained"] is False
    assert base_meta["cv_all_abstained"] is False
    assert base_meta["sell_tax"] == t.SELL_TAX
    proto_base = onnx.load(str(out_base))
    assert proto_base.graph.input[0].type.tensor_type.shape.dim[1].dim_value == 6

    t.main(["--n-trials", "2", "--folds", "3", "--seed", "7", "--out", str(out), "--eval-holdout"])
    stdout_eval = capsys.readouterr().out
    assert "HOLDOUT (" in stdout_eval
    assert "HOLDOUT TERKUNCI" not in stdout_eval
    meta_eval = json.loads(meta_path.read_text(encoding="utf-8"))
    assert meta_eval["holdout_locked"] is False
    assert meta_eval["exported"] == meta["exported"]


@pytest.mark.parametrize(
    ("cv_abstained", "final_abstained", "expected_exported", "expected_thr_label"),
    [
        (True, True, False, "thr=1.00 (abstain)"),
        (True, False, False, "thr=0.62 (CV abstain)"),
        (False, True, False, "thr=1.00 (abstain)"),
        (False, False, True, "thr=0.62"),
    ],
)
def test_main_abstain_export_and_strict_meta(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
    cv_abstained: bool,
    final_abstained: bool,
    expected_exported: bool,
    expected_thr_label: str,
):
    import json

    orig_synthetic = t.synthetic
    orig_summarize = t.summarize_results
    raw_small = orig_synthetic(800, seed=7)
    in_sample_rows = t.features(t.split_raw_holdout(raw_small, t.HOLDOUT_FRACTION)[0]).height

    monkeypatch.setattr(t, "synthetic", lambda *args, **kwargs: raw_small)
    monkeypatch.setattr(
        t,
        "tune_hyperparameters",
        lambda *args, **kwargs: {
            "best_params": {"n_estimators": 10, "num_leaves": 7, "min_child_samples": 10},
            "best_value": 0.5,
            "best_attrs": {},
            "n_trials": 1,
            "seed": 7,
        },
    )

    def fake_calibrate(x_train, *args, **kwargs):
        is_final = len(x_train) == in_sample_rows
        abstained = final_abstained if is_final else cv_abstained
        return {
            "threshold": 1.0 if abstained else 0.62,
            "abstained": abstained,
            "p_be": 0.5,
            "grid_start": 0.5,
            "min_trades": 5,
            "inner_samples": len(x_train),
            "best_candidate_threshold": None if abstained else 0.62,
            "best_candidate_pnl": None if abstained else 0.05,
            "best_candidate_trades": 0 if abstained else 10,
            "reason": "stub abstain" if abstained else "ok",
        }

    monkeypatch.setattr(t, "calibrate_threshold", fake_calibrate)
    if cv_abstained and final_abstained:
        def fake_summarize(results):
            s = orig_summarize(results)
            s["mean_auc"] = float("nan")
            return s

        monkeypatch.setattr(t, "summarize_results", fake_summarize)

    out = tmp_path / "nested" / "model.onnx"
    meta_path = tmp_path / "nested" / "model.onnx.meta.json"
    t.main(["--n-trials", "1", "--folds", "2", "--seed", "7", "--out", str(out), "--eval-holdout"])
    stdout = capsys.readouterr().out

    def reject_nonfinite(token: str):
        raise AssertionError(f"JSON non-standar ditemukan: {token}")

    assert meta_path.exists()
    meta = json.loads(meta_path.read_text(encoding="utf-8"), parse_constant=reject_nonfinite)
    assert meta["exported"] is expected_exported
    assert meta["cv_all_abstained"] is cv_abstained
    assert meta["final_threshold_abstained"] is final_abstained
    assert meta["final_threshold"] == (1.0 if final_abstained else 0.62)
    assert meta["sell_tax"] == t.SELL_TAX
    assert meta["holdout_locked"] is False
    assert out.exists() is expected_exported
    if cv_abstained and final_abstained:
        assert meta["mean_auc"] is None
    if expected_exported:
        assert "model diekspor ke" in stdout
    else:
        assert "ekspor ONNX dilewati" in stdout
    assert expected_thr_label in stdout
    if final_abstained:
        assert "trades 0, WR n/a" in stdout


def test_sell_tax_hurdle_breakeven_and_returns():
    n = 112
    close = np.full(n, 100.0, dtype=np.float64)
    # Indeks 100..103 melihat close[104..107] (HORIZON=4).
    close[104] = 100.19  # fwd_ret = +0.0019
    close[105] = 100.21  # fwd_ret = +0.0021
    close[106] = 101.19  # fwd_ret = +0.0119
    close[107] = 101.21  # fwd_ret = +0.0121
    raw = pl.DataFrame({
        "ts": np.arange(n) * 3_600_000,
        "open": close,
        "high": close,
        "low": close,
        "close": close,
        "volume": np.full(n, 5.0),
    })
    probe_ts = [i * 3_600_000 for i in (100, 101, 102, 103)]

    f_zero = t.features(raw, fee=0.001, sell_tax=0.0).filter(pl.col("ts").is_in(probe_ts))
    f_tax = t.features(raw, fee=0.001, sell_tax=0.01).filter(pl.col("ts").is_in(probe_ts))
    f_default = t.features(raw).filter(pl.col("ts").is_in(probe_ts))
    assert t.SELL_TAX == 0.01
    assert f_zero["label"].to_list() == [0, 1, 1, 1]
    assert f_tax["label"].to_list() == [0, 0, 0, 1]
    assert f_default["label"].to_list() == [0, 0, 0, 1]

    hold_zero = t.holdout_features(raw, 100, fee=0.001, sell_tax=0.0).filter(pl.col("ts").is_in(probe_ts))
    hold_tax = t.holdout_features(raw, 100, fee=0.001, sell_tax=0.01).filter(pl.col("ts").is_in(probe_ts))
    assert hold_zero["label"].to_list() == [0, 1, 1, 1]
    assert hold_tax["label"].to_list() == [0, 0, 0, 1]

    # Tanpa pajak (biaya 0.002): menang +0.020, kalah -0.010 -> p_be = 1/3.
    # Dengan pajak 1% (biaya 0.012): menang +0.010, kalah -0.020 -> p_be = 2/3.
    fwd = np.array([0.022, -0.008] * 50, dtype=np.float64)
    p_be_zero = t.breakeven_probability(fwd, fee=0.001, sell_tax=0.0)
    p_be_tax = t.breakeven_probability(fwd, fee=0.001, sell_tax=0.01)
    assert np.isclose(p_be_zero, 1.0 / 3.0)
    assert np.isclose(p_be_tax, 2.0 / 3.0)
    assert p_be_tax > p_be_zero

    probs = np.array([0.8, 0.9, 0.9, 0.9, 0.8, 0.2, 0.1, 0.1], dtype=np.float64)
    fwd_ret = np.array([0.02, 0.50, 0.50, 0.50, -0.01, 0.0, 0.0, 0.0], dtype=np.float64)
    close_eval = np.array([100.0, 102.0, 101.0, 103.0, 104.0, 103.0, 105.0, 110.0], dtype=np.float64)
    m_zero = t.evaluate_fold(probs, fwd_ret, close_eval, threshold=0.55, fee=0.001, sell_tax=0.0, horizon=4)
    m_tax = t.evaluate_fold(probs, fwd_ret, close_eval, threshold=0.55, fee=0.001, sell_tax=0.01, horizon=4)
    r0_tax = 0.02 - 0.012
    r1_tax = -0.01 - 0.012
    assert m_tax["trades"] == 2
    assert m_tax["wins"] == 1
    assert np.isclose(m_tax["pnl_sum"], r0_tax + r1_tax)
    assert np.isclose(m_tax["net_return"], (1.0 + r0_tax) * (1.0 + r1_tax) - 1.0)
    assert np.isclose(m_tax["max_drawdown"], -r1_tax)
    assert np.isclose(m_tax["bh_net_return"], 110.0 / 100.0 - 1.0 - 0.012)
    assert m_tax["pnl_sum"] < m_zero["pnl_sum"]
    assert m_tax["net_return"] < m_zero["net_return"]
    assert m_tax["bh_net_return"] < m_zero["bh_net_return"]

    single = t.evaluate_fold(np.array([0.1]), np.array([0.0]), np.array([100.0]), fee=0.001, sell_tax=0.01)
    assert np.isclose(single["bh_net_return"], -0.012)

    # Return +0.008 untung di 0% pajak (+0.006) tapi rugi di 1% pajak (-0.004) -> abstain.
    m_probs = np.linspace(0.30, 0.80, 120)
    m_fwd = np.full(120, 0.008, dtype=np.float64)
    m_close = np.full(120, 100.0, dtype=np.float64)
    sel_zero = t.select_threshold_from_oof(
        m_probs, m_fwd, m_close, fee=0.001, sell_tax=0.0, horizon=4, min_prob=0.50, min_trades=5
    )
    sel_tax = t.select_threshold_from_oof(
        m_probs, m_fwd, m_close, fee=0.001, sell_tax=0.01, horizon=4, min_prob=0.50, min_trades=5
    )
    assert not sel_zero["abstained"]
    assert sel_tax["abstained"]
    assert sel_tax["threshold"] == 1.0


@pytest.mark.parametrize("bad_tax", [-0.0001, -0.01, 0.0501, 0.1, float("nan"), float("inf"), float("-inf")])
def test_sell_tax_validation_rejects_invalid_values(bad_tax: float, tmp_path: Path):
    with pytest.raises(ValueError):
        t.validate_sell_tax(bad_tax)
    with pytest.raises(ValueError):
        t.features(t.synthetic(120), sell_tax=bad_tax)
    with pytest.raises(ValueError):
        t.holdout_features(t.synthetic(120), 100, sell_tax=bad_tax)
    with pytest.raises(ValueError):
        t.breakeven_probability(np.array([0.02, -0.01]), sell_tax=bad_tax)
    with pytest.raises(ValueError):
        t.select_threshold_from_oof(
            np.array([0.6, 0.7]), np.array([0.02, -0.01]), np.array([100.0, 101.0]), sell_tax=bad_tax
        )
    with pytest.raises(ValueError):
        t.calibrate_threshold(
            np.zeros((10, 2)), np.array([0, 1] * 5), np.zeros(10), np.full(10, 100.0), sell_tax=bad_tax
        )
    with pytest.raises(ValueError):
        t.evaluate_fold(np.array([0.6]), np.array([0.02]), np.array([100.0]), sell_tax=bad_tax)
    df = t.features(t.synthetic(200), sell_tax=0.0)
    with pytest.raises(ValueError):
        t.walk_forward(df, folds=2, sell_tax=bad_tax)
    with pytest.raises(ValueError):
        t.tune_hyperparameters(df, n_trials=1, folds=2, sell_tax=bad_tax)
    with pytest.raises(ValueError):
        t.main([f"--sell-tax={bad_tax}", "--out", str(tmp_path / "x.onnx")])


@pytest.mark.parametrize("bad_type", [True, False, "0.01", None])
def test_sell_tax_validation_rejects_non_numeric(bad_type):
    with pytest.raises(ValueError):
        t.validate_sell_tax(bad_type)


def test_main_sell_tax_cli_zero_and_boundary(tmp_path: Path, capsys: pytest.CaptureFixture[str]):
    import json

    assert t.validate_sell_tax(0.0) == 0.0
    assert t.validate_sell_tax(0.05) == 0.05

    out_zero = tmp_path / "zero.onnx"
    t.main([
        "--n-trials", "1", "--folds", "2", "--seed", "7",
        "--threshold", "0.55", "--sell-tax", "0.0", "--out", str(out_zero),
    ])
    stdout_zero = capsys.readouterr().out
    assert "sell_tax=0.0000" in stdout_zero
    assert "round_trip=0.0020" in stdout_zero
    assert "pasca-biaya 0.200% round-trip" in stdout_zero
    assert "pajak jual=0.00%" in stdout_zero
    meta_zero = json.loads((tmp_path / "zero.onnx.meta.json").read_text(encoding="utf-8"))
    assert meta_zero["fee"] == t.FEE
    assert meta_zero["sell_tax"] == 0.0

    out_max = tmp_path / "max.onnx"
    t.main([
        "--n-trials", "1", "--folds", "2", "--seed", "7",
        "--threshold", "0.55", "--sell-tax", "0.05", "--out", str(out_max),
    ])
    stdout_max = capsys.readouterr().out
    assert "sell_tax=0.0500" in stdout_max
    assert "round_trip=0.0520" in stdout_max
    assert "pasca-biaya 5.200% round-trip" in stdout_max
    assert "pajak jual=5.00%" in stdout_max
    meta_max = json.loads((tmp_path / "max.onnx.meta.json").read_text(encoding="utf-8"))
    assert meta_max["sell_tax"] == 0.05


def test_split_raw_by_cutoff_ignores_appended_rows():
    start = t.TRAIN_CUTOFF_MS - 10 * 3_600_000
    base = pl.DataFrame({
        "ts": [start + i * 3_600_000 for i in range(15)],
        "open": [100.0] * 15,
        "high": [101.0] * 15,
        "low": [99.0] * 15,
        "close": [100.0] * 15,
        "volume": [1.0] * 15,
    })
    extended = pl.DataFrame({
        "ts": [start + i * 3_600_000 for i in range(40)],
        "open": [100.0] * 40,
        "high": [101.0] * 40,
        "low": [99.0] * 40,
        "close": [100.0] * 40,
        "volume": [1.0] * 40,
    })
    in_a, idx_a = t.split_raw_by_cutoff(base)
    in_b, idx_b = t.split_raw_by_cutoff(extended)
    assert idx_a == 10 and idx_b == 10
    assert in_a.equals(in_b)
