-- Tabel jurnal sinyal entry (2B.1): setiap sinyal masuk menghasilkan tepat satu baris,
-- termasuk yang ditolak RiskGuard/rem entry, lengkap dengan 17 fitur compute_v2.
CREATE TABLE signals (
    id          BIGSERIAL PRIMARY KEY,
    symbol      TEXT NOT NULL,
    mode        TEXT NOT NULL CHECK (mode IN ('demo', 'live', 'backtest')),
    bar_ts      BIGINT NOT NULL,
    price       DOUBLE PRECISION NOT NULL,
    stop_price  DOUBLE PRECISION,
    qty         DOUBLE PRECISION,
    accepted    BOOLEAN NOT NULL,
    reason      TEXT,
    features    JSONB NOT NULL DEFAULT '{}',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX signals_bar_ts_idx ON signals (bar_ts DESC, id DESC);
CREATE INDEX signals_created_at_idx ON signals (created_at DESC);
