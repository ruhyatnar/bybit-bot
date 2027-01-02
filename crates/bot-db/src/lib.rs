//! Akses PostgreSQL bersama untuk `bot-web` dan `bot-agent`.
//!
//! Semua query memakai `sqlx::query*` runtime dengan `.bind()` (bukan makro `query!`), jadi tidak
//! butuh `DATABASE_URL` saat kompilasi. Timestamp dibaca sebagai detik unix (`EXTRACT(EPOCH ...)`)
//! dan JSON dikirim sebagai teks lalu di-cast `::jsonb`, sehingga sqlx tidak perlu fitur
//! `time`/`chrono`/`json`.
//!
//! Database hanya salinan untuk audit dan dashboard: kegagalan di sini tidak boleh mengubah atau
//! melemahkan `RiskGuard` maupun kill switch. File state tetap sumber utama.

use std::path::PathBuf;
use std::time::Duration;

use bot_core::risk::RiskState;
use sqlx::postgres::PgPoolOptions;

pub use sqlx::Error as DbError;
pub use sqlx::PgPool;

pub type DbResult<T> = Result<T, sqlx::Error>;

/// Migrasi tertanam. Hanya untuk tes `#[ignore]`/operasional; tidak dijalankan otomatis oleh
/// `bot-web` atau `bot-agent` (migrasi dijalankan pemilik dengan `sqlx migrate run`).
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");

const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(3);
const PING_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;

/// Pool malas: tidak membuka koneksi sampai dipakai, jadi tidak pernah memblokir start.
pub fn connect_lazy(url: &str) -> DbResult<PgPool> {
    PgPoolOptions::new()
        .max_connections(5)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .connect_lazy(url)
}

/// `None` bila URL kosong/hilang/tidak valid. URL tidak pernah dicatat (memuat kata sandi).
pub fn pool_from_url(url: Option<&str>) -> Option<PgPool> {
    let url = url.map(str::trim).filter(|u| !u.is_empty())?;
    match connect_lazy(url) {
        Ok(pool) => Some(pool),
        Err(_) => {
            tracing::warn!("DATABASE_URL tidak valid; fitur database dimatikan");
            None
        }
    }
}

/// Membaca env `DATABASE_URL`.
pub fn pool_from_env() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok();
    if url.as_deref().is_none_or(|u| u.trim().is_empty()) {
        tracing::warn!("DATABASE_URL tidak diset; fitur database dimatikan");
    }
    pool_from_url(url.as_deref())
}

/// `true` bila `SELECT 1` berhasil dalam 2 detik.
pub async fn ping(pool: &PgPool) -> bool {
    matches!(
        tokio::time::timeout(PING_TIMEOUT, sqlx::query("SELECT 1").execute(pool)).await,
        Ok(Ok(_))
    )
}

/// Bawaan 100, rentang 1..=500.
pub fn clamp_limit(limit: Option<i64>) -> i64 {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, sqlx::FromRow)]
pub struct OrderRow {
    pub id: i64,
    pub client_order_id: String,
    pub venue_order_id: Option<String>,
    pub symbol: String,
    pub side: String,
    pub order_type: String,
    pub qty: f64,
    pub price: Option<f64>,
    pub status: String,
    pub mode: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, sqlx::FromRow)]
pub struct PositionRow {
    pub id: i64,
    pub symbol: String,
    pub side: String,
    pub qty: f64,
    pub entry_price: f64,
    pub exit_price: Option<f64>,
    pub stop_price: Option<f64>,
    pub realized_pnl: Option<f64>,
    pub fees: f64,
    pub mode: String,
    pub opened_at: i64,
    pub closed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, sqlx::FromRow)]
pub struct AuditRow {
    pub id: i64,
    pub at: i64,
    pub event: String,
    pub source: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, sqlx::FromRow)]
pub struct RiskSnapshotRow {
    pub id: i64,
    pub recorded_at: i64,
    pub start_equity: f64,
    pub killed: bool,
    pub account_baseline: Option<f64>,
    pub bot_capital: Option<f64>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct PnlSummary {
    pub realized_pnl: f64,
    pub fees: f64,
    pub closed_positions: i64,
    pub wins: i64,
    pub open_positions: i64,
}

pub async fn list_orders(pool: &PgPool, limit: i64) -> DbResult<Vec<OrderRow>> {
    sqlx::query_as::<_, OrderRow>(
        "SELECT id, client_order_id, venue_order_id, symbol, side, order_type, qty, price, status, mode, \
         EXTRACT(EPOCH FROM created_at)::BIGINT AS created_at, \
         EXTRACT(EPOCH FROM updated_at)::BIGINT AS updated_at \
         FROM orders ORDER BY orders.created_at DESC, orders.id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn list_positions(
    pool: &PgPool,
    open_only: bool,
    limit: i64,
) -> DbResult<Vec<PositionRow>> {
    sqlx::query_as::<_, PositionRow>(
        "SELECT id, symbol, side, qty, entry_price, exit_price, stop_price, realized_pnl, fees, mode, \
         EXTRACT(EPOCH FROM opened_at)::BIGINT AS opened_at, \
         EXTRACT(EPOCH FROM closed_at)::BIGINT AS closed_at \
         FROM positions WHERE (NOT $1 OR closed_at IS NULL) \
         ORDER BY positions.opened_at DESC, positions.id DESC LIMIT $2",
    )
    .bind(open_only)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Ringkasan PnL hanya dari posisi pada `mode` yang aktif, agar baris backtest/live
/// tidak tercampur ke dashboard.
pub async fn pnl_summary(pool: &PgPool, mode: &str) -> DbResult<PnlSummary> {
    let (realized_pnl, fees, closed_positions, wins, open_positions) =
        sqlx::query_as::<_, (f64, f64, i64, i64, i64)>(
            "SELECT \
             COALESCE(SUM(realized_pnl) FILTER (WHERE closed_at IS NOT NULL), 0)::float8, \
             COALESCE(SUM(fees), 0)::float8, \
             COUNT(*) FILTER (WHERE closed_at IS NOT NULL), \
             COUNT(*) FILTER (WHERE closed_at IS NOT NULL AND realized_pnl > 0), \
             COUNT(*) FILTER (WHERE closed_at IS NULL) \
             FROM positions WHERE mode = $1",
        )
        .bind(mode)
        .fetch_one(pool)
        .await?;
    Ok(PnlSummary {
        realized_pnl,
        fees,
        closed_positions,
        wins,
        open_positions,
    })
}

pub async fn list_audit(pool: &PgPool, limit: i64) -> DbResult<Vec<AuditRow>> {
    sqlx::query_as::<_, AuditRow>(
        "SELECT id, EXTRACT(EPOCH FROM at)::BIGINT AS at, event, source, detail::text AS detail \
         FROM audit_log ORDER BY audit_log.at DESC, audit_log.id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// `detail_json` harus JSON valid; bila tidak, Postgres menolak dan error dikembalikan.
pub async fn insert_audit(
    pool: &PgPool,
    event: &str,
    source: &str,
    detail_json: &str,
) -> DbResult<i64> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO audit_log (event, source, detail) VALUES ($1, $2, $3::text::jsonb) RETURNING id",
    )
    .bind(event)
    .bind(source)
    .bind(detail_json)
    .fetch_one(pool)
    .await
}

pub async fn insert_risk_snapshot(pool: &PgPool, state: &RiskState, source: &str) -> DbResult<i64> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO risk_state_snapshots (start_equity, killed, account_baseline, bot_capital, source) \
         VALUES ($1, $2, $3, $4, $5) RETURNING id",
    )
    .bind(state.start_equity)
    .bind(state.killed)
    .bind(state.account_baseline)
    .bind(state.bot_capital)
    .bind(source)
    .fetch_one(pool)
    .await
}

pub async fn latest_risk_snapshot(pool: &PgPool) -> DbResult<Option<RiskSnapshotRow>> {
    sqlx::query_as::<_, RiskSnapshotRow>(
        "SELECT id, EXTRACT(EPOCH FROM recorded_at)::BIGINT AS recorded_at, start_equity, killed, \
         account_baseline, bot_capital, source \
         FROM risk_state_snapshots \
         ORDER BY risk_state_snapshots.recorded_at DESC, risk_state_snapshots.id DESC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
}

/// Snapshot baru hanya bila kolom yang tersimpan di DB (`start_equity`, `killed`,
/// `account_baseline`, `bot_capital`) berubah, supaya field lain seperti batas harian (2A.5)
/// atau pajak terutang (2A.6) tidak menggandakan baris saat restart.
pub fn should_record(last: Option<&RiskState>, now: &RiskState) -> bool {
    last.is_none_or(|l| {
        l.start_equity != now.start_equity
            || l.killed != now.killed
            || l.account_baseline != now.account_baseline
            || l.bot_capital != now.bot_capital
    })
}

/// Tugas latar: tiap `every`, baca file state (hanya baca, tanpa kunci dan tanpa menulis) lalu
/// catat snapshot bila berubah. Semua error hanya di-log; tidak pernah panik.
pub fn spawn_risk_state_sync(
    pool: PgPool,
    state_path: PathBuf,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Mulai dari snapshot terakhir di DB agar restart tidak menggandakan baris.
        let mut last: Option<RiskState> = match latest_risk_snapshot(&pool).await {
            Ok(Some(r)) => Some(RiskState {
                start_equity: r.start_equity,
                killed: r.killed,
                account_baseline: r.account_baseline,
                bot_capital: r.bot_capital,
                daily_utc_day: None,
                daily_start_equity: None,
                accrued_sell_tax: 0.0,
            }),
            Ok(None) => None,
            Err(e) => {
                tracing::warn!("sinkron state risiko: gagal membaca snapshot terakhir: {e}");
                None
            }
        };
        loop {
            let path = state_path.clone();
            match tokio::task::spawn_blocking(move || RiskState::load(path)).await {
                Ok(Ok(Some(state))) => {
                    if should_record(last.as_ref(), &state) {
                        match insert_risk_snapshot(&pool, &state, "state_file").await {
                            Ok(_) => last = Some(state),
                            Err(e) => {
                                tracing::error!("sinkron state risiko: gagal menyimpan ke DB: {e}")
                            }
                        }
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(e)) => tracing::warn!("sinkron state risiko: gagal membaca state: {e}"),
                Err(e) => tracing::warn!("sinkron state risiko: tugas baca gagal: {e}"),
            }
            tokio::time::sleep(every).await;
        }
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrialResult {
    pub return_pct: f64,
    pub max_drawdown_pct: f64,
    pub trades: i32,
    pub wins: i32,
    pub win_rate: f64,
    pub sharpe: f64,
    pub net_pnl: f64,
    pub total_fees: f64,
    pub killed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewTrial {
    pub session_id: String,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub ema_fast: i32,
    pub ema_slow: i32,
    pub params_json: String,
    pub data_path: String,
    pub bars: i32,
    pub result: Option<TrialResult>,
    pub error: Option<String>,
}

pub async fn insert_trial(pool: &PgPool, t: &NewTrial) -> DbResult<i64> {
    let r = t.result.as_ref();
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO agent_trials (session_id, started_at, finished_at, ema_fast, ema_slow, params, \
         data_path, bars, return_pct, max_drawdown_pct, trades, wins, win_rate, sharpe, net_pnl, \
         total_fees, killed, error) \
         VALUES ($1, to_timestamp($2::double precision / 1000.0), to_timestamp($3::double precision / 1000.0), \
         $4, $5, $6::text::jsonb, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18) RETURNING id",
    )
    .bind(&t.session_id)
    .bind(t.started_at_ms as f64)
    .bind(t.finished_at_ms as f64)
    .bind(t.ema_fast)
    .bind(t.ema_slow)
    .bind(&t.params_json)
    .bind(&t.data_path)
    .bind(t.bars)
    .bind(r.map(|r| r.return_pct))
    .bind(r.map(|r| r.max_drawdown_pct))
    .bind(r.map(|r| r.trades))
    .bind(r.map(|r| r.wins))
    .bind(r.map(|r| r.win_rate))
    .bind(r.map(|r| r.sharpe))
    .bind(r.map(|r| r.net_pnl))
    .bind(r.map(|r| r.total_fees))
    .bind(r.map(|r| r.killed))
    .bind(&t.error)
    .fetch_one(pool)
    .await
}

/// Baris order dari engine untuk upsert ke tabel `orders` (2B.1).
#[derive(Debug, Clone, PartialEq)]
pub struct OrderUpsert {
    pub client_order_id: String,
    pub venue_order_id: Option<String>,
    pub symbol: String,
    pub side: String,
    pub order_type: String,
    pub qty: f64,
    pub price: Option<f64>,
    pub status: String,
    pub mode: String,
}

pub async fn upsert_order(pool: &PgPool, o: &OrderUpsert) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO orders (client_order_id, venue_order_id, symbol, side, order_type, qty, price, status, mode) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         ON CONFLICT (client_order_id) DO UPDATE SET \
           venue_order_id = COALESCE(EXCLUDED.venue_order_id, orders.venue_order_id), \
           qty = CASE WHEN EXCLUDED.qty > 0 THEN EXCLUDED.qty ELSE orders.qty END, \
           price = COALESCE(EXCLUDED.price, orders.price), \
           status = CASE \
             WHEN orders.status IN ('filled', 'canceled', 'rejected', 'denied', 'expired') \
                  AND EXCLUDED.status NOT IN ('filled', 'canceled', 'rejected', 'denied', 'expired') \
             THEN orders.status \
             ELSE EXCLUDED.status \
           END, \
           updated_at = now()",
    )
    .bind(&o.client_order_id)
    .bind(&o.venue_order_id)
    .bind(&o.symbol)
    .bind(&o.side)
    .bind(&o.order_type)
    .bind(o.qty)
    .bind(o.price)
    .bind(&o.status)
    .bind(&o.mode)
    .execute(pool)
    .await?;
    Ok(())
}

/// Catat posisi baru yang terbuka dari fill beli engine (2B.1).
#[allow(clippy::too_many_arguments)]
pub async fn open_position(
    pool: &PgPool,
    symbol: &str,
    side: &str,
    qty: f64,
    entry_price: f64,
    stop_price: Option<f64>,
    fees: f64,
    mode: &str,
) -> DbResult<i64> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO positions (symbol, side, qty, entry_price, stop_price, fees, mode) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(symbol)
    .bind(side)
    .bind(qty)
    .bind(entry_price)
    .bind(stop_price)
    .bind(fees)
    .bind(mode)
    .fetch_one(pool)
    .await
}

/// Tutup posisi terbuka terbaru untuk `(symbol, mode)` (maks. 1 posisi terbuka pada desain bot).
pub async fn close_latest_position(
    pool: &PgPool,
    symbol: &str,
    mode: &str,
    exit_price: Option<f64>,
    realized_pnl: f64,
    total_fees: f64,
) -> DbResult<Option<i64>> {
    sqlx::query_scalar::<_, i64>(
        "UPDATE positions SET exit_price = $3, realized_pnl = $4, fees = $5, closed_at = now() \
         WHERE id = ( \
           SELECT id FROM positions \
           WHERE symbol = $1 AND mode = $2 AND closed_at IS NULL \
           ORDER BY opened_at DESC, id DESC LIMIT 1 \
         ) RETURNING id",
    )
    .bind(symbol)
    .bind(mode)
    .bind(exit_price)
    .bind(realized_pnl)
    .bind(total_fees)
    .fetch_optional(pool)
    .await
}

/// Jurnal satu sinyal entry (diterima maupun ditolak) beserta 17 fitur `compute_v2` (2B.1).
#[derive(Debug, Clone, PartialEq)]
pub struct NewSignal {
    pub symbol: String,
    pub mode: String,
    pub bar_ts_ms: i64,
    pub price: f64,
    pub stop_price: Option<f64>,
    pub qty: Option<f64>,
    pub accepted: bool,
    pub reason: Option<String>,
    pub features_json: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, sqlx::FromRow)]
pub struct SignalRow {
    pub id: i64,
    pub symbol: String,
    pub mode: String,
    pub bar_ts: i64,
    pub price: f64,
    pub stop_price: Option<f64>,
    pub qty: Option<f64>,
    pub accepted: bool,
    pub reason: Option<String>,
    pub features: String,
    pub created_at: i64,
}

/// Simpan satu sinyal entry; duplikat `(symbol, mode, bar_ts)` dilewati tanpa galat.
pub async fn insert_signal(pool: &PgPool, s: &NewSignal) -> DbResult<Option<i64>> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO signals (symbol, mode, bar_ts, price, stop_price, qty, accepted, reason, features) \
         SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9::text::jsonb \
         WHERE NOT EXISTS ( \
           SELECT 1 FROM signals WHERE symbol = $1 AND mode = $2 AND bar_ts = $3 \
         ) RETURNING id",
    )
    .bind(&s.symbol)
    .bind(&s.mode)
    .bind(s.bar_ts_ms)
    .bind(s.price)
    .bind(s.stop_price)
    .bind(s.qty)
    .bind(s.accepted)
    .bind(&s.reason)
    .bind(&s.features_json)
    .fetch_optional(pool)
    .await
}

pub async fn list_signals(pool: &PgPool, limit: i64) -> DbResult<Vec<SignalRow>> {
    sqlx::query_as::<_, SignalRow>(
        "SELECT id, symbol, mode, bar_ts, price, stop_price, qty, accepted, reason, \
         features::text AS features, EXTRACT(EPOCH FROM created_at)::BIGINT AS created_at \
         FROM signals ORDER BY bar_ts DESC, id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Daftar `(client_order_id, venue_order_id)` yang sudah tercatat di `orders` dalam `since_hours`
/// jam terakhir untuk pemeriksa order tidak dikenal (2B.2).
pub async fn known_order_ids(
    pool: &PgPool,
    since_hours: i32,
) -> DbResult<(Vec<String>, Vec<String>)> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT client_order_id, venue_order_id FROM orders \
         WHERE updated_at >= now() - make_interval(hours => $1) \
            OR status NOT IN ('filled', 'canceled', 'rejected', 'denied', 'expired')",
    )
    .bind(since_hours)
    .fetch_all(pool)
    .await?;
    let mut clients = Vec::with_capacity(rows.len());
    let mut venues = Vec::new();
    for (c, v) in rows {
        clients.push(c);
        if let Some(vid) = v.filter(|s| !s.is_empty()) {
            venues.push(vid);
        }
    }
    Ok((clients, venues))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tes DB memakai tabel bersama; kunci ini membuatnya berjalan serial.
    static DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn state(killed: bool) -> RiskState {
        RiskState {
            start_equity: 1000.0,
            killed,
            account_baseline: Some(1500.0),
            bot_capital: Some(1000.0),
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
        }
    }

    #[test]
    fn clamp_limit_default_dan_batas() {
        assert_eq!(clamp_limit(None), 100);
        assert_eq!(clamp_limit(Some(0)), 1);
        assert_eq!(clamp_limit(Some(-5)), 1);
        assert_eq!(clamp_limit(Some(50)), 50);
        assert_eq!(clamp_limit(Some(10_000)), 500);
    }

    #[test]
    fn should_record_hanya_saat_berubah() {
        let a = state(false);
        assert!(should_record(None, &a));
        assert!(!should_record(Some(&a), &a));
        assert!(should_record(Some(&a), &state(true)));
        // Perubahan field non-DB (harian/pajak) tidak boleh menggandakan baris snapshot.
        let mut with_daily = a;
        with_daily.daily_utc_day = Some(20_000);
        with_daily.daily_start_equity = Some(995.0);
        with_daily.accrued_sell_tax = 12.5;
        assert!(!should_record(Some(&a), &with_daily));
    }

    #[tokio::test]
    async fn pool_from_url_kosong_atau_tidak_valid_menjadi_none() {
        assert!(pool_from_url(None).is_none());
        assert!(pool_from_url(Some("")).is_none());
        assert!(pool_from_url(Some("   ")).is_none());
        assert!(pool_from_url(Some("bukan-url")).is_none());
    }

    #[tokio::test]
    async fn connect_lazy_tanpa_server_ping_false() {
        let pool = connect_lazy("postgres://u:p@127.0.0.1:1/db").expect("URL valid");
        let started = std::time::Instant::now();
        assert!(!ping(&pool).await);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    #[ignore = "butuh PostgreSQL: set DATABASE_URL lalu cargo test -p bot-db -- --ignored"]
    async fn db_roundtrip_semua_tabel() {
        let _kunci = DB_LOCK.lock().await;
        let pool = pool_from_env().expect("DATABASE_URL harus diset");
        MIGRATOR.run(&pool).await.expect("migrasi");
        assert!(ping(&pool).await);

        sqlx::query(
            "INSERT INTO orders (client_order_id, symbol, side, order_type, qty, status, mode) \
             VALUES ($1, 'BTCUSDT', 'buy', 'market', 0.001, 'filled', 'backtest')",
        )
        .bind(format!("tes-{}", std::process::id()))
        .execute(&pool)
        .await
        .unwrap();
        assert!(!list_orders(&pool, 10).await.unwrap().is_empty());

        sqlx::query(
            "INSERT INTO positions (symbol, side, qty, entry_price, realized_pnl, mode, closed_at) \
             VALUES ('BTCUSDT', 'buy', 0.001, 100000, 5, 'backtest', now())",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(!list_positions(&pool, false, 10).await.unwrap().is_empty());
        assert!(
            pnl_summary(&pool, "backtest")
                .await
                .unwrap()
                .closed_positions
                >= 1
        );

        let id = insert_audit(&pool, "tes", "bot-db", r#"{"a":1}"#)
            .await
            .unwrap();
        assert!(
            list_audit(&pool, 10)
                .await
                .unwrap()
                .iter()
                .any(|r| r.id == id)
        );

        let s = state(false);
        insert_risk_snapshot(&pool, &s, "tes").await.unwrap();
        let latest = latest_risk_snapshot(&pool).await.unwrap().unwrap();
        assert_eq!(latest.start_equity, s.start_equity);
        assert_eq!(latest.bot_capital, s.bot_capital);

        let trial = NewTrial {
            session_id: "tes".into(),
            started_at_ms: 1_700_000_000_000,
            finished_at_ms: 1_700_000_001_000,
            ema_fast: 20,
            ema_slow: 50,
            params_json: r#"{"ema_fast":20,"ema_slow":50}"#.into(),
            data_path: "data/BTCUSDT_1h.csv".into(),
            bars: 100,
            result: Some(TrialResult {
                return_pct: -1.0,
                max_drawdown_pct: 2.0,
                trades: 3,
                wins: 1,
                win_rate: 0.33,
                sharpe: -0.5,
                net_pnl: -10.0,
                total_fees: 1.0,
                killed: false,
            }),
            error: None,
        };
        insert_trial(&pool, &trial).await.unwrap();
        let gagal = NewTrial {
            result: None,
            error: Some("gagal".into()),
            ..trial
        };
        insert_trial(&pool, &gagal).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "butuh PostgreSQL: set DATABASE_URL lalu cargo test -p bot-db -- --ignored"]
    async fn pnl_summary_hanya_mode_yang_diminta() {
        let _kunci = DB_LOCK.lock().await;
        let pool = pool_from_env().expect("DATABASE_URL harus diset");
        MIGRATOR.run(&pool).await.expect("migrasi");
        // Hanya tes ini yang menulis mode 'demo', jadi selisih sebelum/sesudah pasti.
        let sebelum = pnl_summary(&pool, "demo").await.unwrap();

        for (mode, pnl) in [("demo", 7.0_f64), ("backtest", 1000.0)] {
            sqlx::query(
                "INSERT INTO positions (symbol, side, qty, entry_price, realized_pnl, mode, closed_at) \
                 VALUES ('BTCUSDT', 'buy', 0.001, 100000, $1::float8, $2, now())",
            )
            .bind(pnl)
            .bind(mode)
            .execute(&pool)
            .await
            .unwrap();
        }

        let sesudah = pnl_summary(&pool, "demo").await.unwrap();
        assert_eq!(sesudah.closed_positions, sebelum.closed_positions + 1);
        assert_eq!(sesudah.wins, sebelum.wins + 1);
        assert!((sesudah.realized_pnl - sebelum.realized_pnl - 7.0).abs() < 1e-6);
    }

    async fn jumlah_snapshot(pool: &PgPool, marker: f64) -> (i64, i64) {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT COUNT(*), COUNT(*) FILTER (WHERE killed) \
             FROM risk_state_snapshots WHERE start_equity = $1::float8",
        )
        .bind(marker)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "butuh PostgreSQL: set DATABASE_URL lalu cargo test -p bot-db -- --ignored"]
    async fn sinkron_state_risiko_hanya_mencatat_perubahan() {
        let _kunci = DB_LOCK.lock().await;
        let pool = pool_from_env().expect("DATABASE_URL harus diset");
        MIGRATOR.run(&pool).await.expect("migrasi");
        // start_equity unik per jalan (mikrodetik sejak epoch) sebagai penanda, agar hitungan
        // tidak bentrok dengan tes lain maupun jalan sebelumnya.
        let mikro = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros();
        let marker = mikro as f64;
        let dir = std::env::temp_dir().join(format!("bot-db-sync-{}", std::process::id()));
        let path = dir.join("risk_state.toml");
        let mut s = RiskState {
            start_equity: marker,
            killed: false,
            account_baseline: Some(1500.0),
            bot_capital: Some(1000.0),
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
        };
        s.save(&path).unwrap();
        let every = Duration::from_millis(50);
        let tunggu = Duration::from_millis(500);

        let h = spawn_risk_state_sync(pool.clone(), path.clone(), every);
        tokio::time::sleep(tunggu).await;
        // (a) snapshot pertama muncul; (b) state sama tidak menambah baris.
        assert_eq!(jumlah_snapshot(&pool, marker).await, (1, 0));
        tokio::time::sleep(tunggu).await;
        assert_eq!(jumlah_snapshot(&pool, marker).await, (1, 0));

        // (c) killed berubah jadi true -> baris baru.
        s.killed = true;
        s.save(&path).unwrap();
        tokio::time::sleep(tunggu).await;
        assert_eq!(jumlah_snapshot(&pool, marker).await, (2, 1));
        h.abort();

        // (d) restart dengan state sama: snapshot terakhir dibaca saat start, tidak menggandakan.
        let h = spawn_risk_state_sync(pool.clone(), path.clone(), every);
        tokio::time::sleep(tunggu).await;
        assert_eq!(jumlah_snapshot(&pool, marker).await, (2, 1));
        h.abort();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "butuh PostgreSQL: set DATABASE_URL lalu cargo test -p bot-db -- --ignored"]
    async fn engine_writer_dan_signals_roundtrip() {
        let _kunci = DB_LOCK.lock().await;
        let pool = pool_from_env().expect("DATABASE_URL harus diset");
        MIGRATOR.run(&pool).await.expect("migrasi");

        let cid = format!("tes-upsert-{}", std::process::id());
        let vid = format!("venue-{}", std::process::id());
        let mut o = OrderUpsert {
            client_order_id: cid.clone(),
            venue_order_id: None,
            symbol: "BTCUSDT".into(),
            side: "buy".into(),
            order_type: "market".into(),
            qty: 0.001,
            price: None,
            status: "submitted".into(),
            mode: "backtest".into(),
        };
        upsert_order(&pool, &o).await.unwrap();
        o.venue_order_id = Some(vid.clone());
        o.price = Some(50_000.0);
        o.status = "filled".into();
        upsert_order(&pool, &o).await.unwrap();
        // Status terminal tidak boleh mundur akibat event terlambat.
        o.status = "accepted".into();
        upsert_order(&pool, &o).await.unwrap();
        let persisted_status: String =
            sqlx::query_scalar("SELECT status FROM orders WHERE client_order_id = $1")
                .bind(&cid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(persisted_status, "filled");

        // Order terbuka lebih tua dari rentang lookback tetap dianggap dikenal.
        let old_cid = format!("tes-open-old-{}", std::process::id());
        sqlx::query(
            "INSERT INTO orders (client_order_id, venue_order_id, symbol, side, order_type, qty, price, status, mode, created_at, updated_at) \
             VALUES ($1, $2, 'BTCUSDT', 'sell', 'stop_market', 0.001, 49000.0, 'accepted', 'backtest', now() - interval '72 hours', now() - interval '72 hours')",
        )
        .bind(&old_cid)
        .bind(format!("old-venue-{}", std::process::id()))
        .execute(&pool)
        .await
        .unwrap();

        let (clients, venues) = known_order_ids(&pool, 24).await.unwrap();
        assert!(clients.contains(&cid));
        assert!(clients.contains(&old_cid));
        assert!(venues.contains(&vid));

        let pos_id = open_position(
            &pool,
            "BTCUSDT",
            "buy",
            0.001,
            50_000.0,
            Some(49_000.0),
            0.05,
            "backtest",
        )
        .await
        .unwrap();
        let closed_id =
            close_latest_position(&pool, "BTCUSDT", "backtest", Some(50_500.0), 0.39, 0.10)
                .await
                .unwrap();
        assert_eq!(closed_id, Some(pos_id));

        let sig_ts = 1_700_000_000_000 + std::process::id() as i64;
        let sig_payload = NewSignal {
            symbol: "BTCUSDT".into(),
            mode: "backtest".into(),
            bar_ts_ms: sig_ts,
            price: 50_000.0,
            stop_price: Some(49_000.0),
            qty: Some(0.001),
            accepted: false,
            reason: Some("rem entry".into()),
            features_json: r#"{"ret_1":0.01}"#.into(),
        };
        let sig_id = insert_signal(&pool, &sig_payload)
            .await
            .unwrap()
            .expect("sinyal baru harus tersimpan");
        assert!(sig_id > 0);
        assert_eq!(insert_signal(&pool, &sig_payload).await.unwrap(), None);
        let listed = list_signals(&pool, 20).await.unwrap();
        assert!(listed.iter().any(|s| s.id == sig_id && !s.accepted));
    }
}
