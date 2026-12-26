from pathlib import Path

import numpy as np
import onnxruntime as ort

import train_example as t


def test_pipeline_and_onnx_matches(tmp_path: Path):
    df = t.features(t.synthetic(3000))
    res = t.walk_forward(df, folds=3)
    assert len(res) == 3
    model = res[-1]["model"]
    out = tmp_path / "m.onnx"
    t.export_onnx(model, out)
    x = df.select(t.FEATURES).to_numpy()[:200].astype(np.float32)
    sess = ort.InferenceSession(str(out))
    onnx_p = sess.run(None, {"features": x})[1][:, 1]
    py_p = model.predict_proba(x)[:, 1]
    assert np.allclose(onnx_p, py_p, atol=1e-4)


def test_no_lookahead_in_features():
    """Mengubah harga di masa depan tidak boleh mengubah fitur di masa lalu."""
    import polars as pl

    df = t.synthetic(600)
    changed = df.with_columns(
        pl.when(pl.int_range(pl.len()) >= 550).then(pl.col("close") * 3).otherwise(pl.col("close")).alias("close")
    )
    a = t.features(df).filter(pl.col("ts") < 500 * 3_600_000).select(t.FEATURES)
    b = t.features(changed).filter(pl.col("ts") < 500 * 3_600_000).select(t.FEATURES)
    assert a.equals(b)
