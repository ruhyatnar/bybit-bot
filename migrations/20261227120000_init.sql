-- Skema awal data operasional bot (PostgreSQL 17).
-- Semua uang/harga memakai DOUBLE PRECISION agar sejalan dengan f64 di bot-core.

-- Order yang dikirim engine. Belum ada penulis dari engine (menunggu fase berikutnya).
CREATE TABLE orders (
    id              BIGSERIAL PRIMARY KEY,
    client_order_id TEXT NOT NULL UNIQUE,
    venue_order_id  TEXT,
    symbol          TEXT NOT NULL,
    side            TEXT NOT NULL CHECK (side IN ('buy', 'sell')),
    order_type      TEXT NOT NULL,
    qty             DOUBLE PRECISION NOT NULL,
    price           DOUBLE PRECISION,
    status          TEXT NOT NULL,
    mode            TEXT NOT NULL CHECK (mode IN ('demo', 'live', 'backtest')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX orders_created_at_idx ON orders (created_at DESC);

-- Posisi; closed_at NULL = masih terbuka.
CREATE TABLE positions (
    id           BIGSERIAL PRIMARY KEY,
    symbol       TEXT NOT NULL,
    side         TEXT NOT NULL CHECK (side IN ('buy', 'sell')),
    qty          DOUBLE PRECISION NOT NULL,
    entry_price  DOUBLE PRECISION NOT NULL,
    exit_price   DOUBLE PRECISION,
    stop_price   DOUBLE PRECISION,
    realized_pnl DOUBLE PRECISION,
    fees         DOUBLE PRECISION NOT NULL DEFAULT 0,
    mode         TEXT NOT NULL CHECK (mode IN ('demo', 'live', 'backtest')),
    opened_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    closed_at    TIMESTAMPTZ
);
CREATE INDEX positions_opened_at_idx ON positions (opened_at DESC);
CREATE INDEX positions_open_idx ON positions (closed_at) WHERE closed_at IS NULL;

-- Jejak audit (mis. kill switch dari dashboard).
CREATE TABLE audit_log (
    id     BIGSERIAL PRIMARY KEY,
    at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    event  TEXT NOT NULL,
    source TEXT NOT NULL,
    detail JSONB NOT NULL DEFAULT '{}'
);
CREATE INDEX audit_log_at_idx ON audit_log (at DESC);

-- Salinan state risiko untuk audit/dashboard. File state tetap sumber utama engine.
CREATE TABLE risk_state_snapshots (
    id               BIGSERIAL PRIMARY KEY,
    recorded_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    start_equity     DOUBLE PRECISION NOT NULL,
    killed           BOOLEAN NOT NULL,
    account_baseline DOUBLE PRECISION,
    bot_capital      DOUBLE PRECISION,
    source           TEXT NOT NULL
);
CREATE INDEX risk_state_snapshots_recorded_at_idx ON risk_state_snapshots (recorded_at DESC);

-- Setiap percobaan backtest agen riset (berhasil atau gagal).
CREATE TABLE agent_trials (
    id               BIGSERIAL PRIMARY KEY,
    session_id       TEXT NOT NULL,
    started_at       TIMESTAMPTZ NOT NULL,
    finished_at      TIMESTAMPTZ NOT NULL,
    ema_fast         INT NOT NULL,
    ema_slow         INT NOT NULL,
    params           JSONB NOT NULL,
    data_path        TEXT NOT NULL,
    bars             INT NOT NULL,
    return_pct       DOUBLE PRECISION,
    max_drawdown_pct DOUBLE PRECISION,
    trades           INT,
    wins             INT,
    win_rate         DOUBLE PRECISION,
    sharpe           DOUBLE PRECISION,
    net_pnl          DOUBLE PRECISION,
    total_fees       DOUBLE PRECISION,
    killed           BOOLEAN,
    error            TEXT
);
CREATE INDEX agent_trials_started_at_idx ON agent_trials (started_at DESC);
