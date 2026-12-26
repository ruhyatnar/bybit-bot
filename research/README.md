# Lab riset

```bash
uv sync
uv run pytest                                   # tes pipeline dan kecocokan ONNX
uv run python fetch_klines.py --days 730 --out ../data/BTCUSDT_1h.csv   # butuh internet, tanpa kunci
uv run python train_example.py --csv ../data/BTCUSDT_1h.csv --out ../models/lgbm.onnx
```

Tanpa `--csv`, `train_example.py` memakai data acak buatan; hasilnya memang tidak punya keunggulan.
20% data terakhir dikunci sebagai data uji akhir. Contoh ini bukan strategi yang terbukti untung.
