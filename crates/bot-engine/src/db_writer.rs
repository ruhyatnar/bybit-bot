//! Penulis PostgreSQL non-blocking untuk engine (2B.1).
//!
//! Callback strategi tidak boleh menunggu database: semua penulisan diantrekan dengan `try_send`
//! pada channel terbatas seperti `bot-notify`. Bila `DATABASE_URL` kosong, penulis mati aman.
//! Bila antrean penuh atau DB mati, event hanya dibuang dan error dicatat (rate-limited).

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use bot_core::features::{FEATURE_NAMES, FeatureRow};
use bot_db::{NewSignal, OrderUpsert, PgPool};
use tokio::sync::mpsc;

const QUEUE_CAPACITY: usize = 256;
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub enum DbEvent {
    Order(OrderUpsert),
    PositionOpen {
        symbol: String,
        side: String,
        qty: f64,
        entry_price: f64,
        stop_price: Option<f64>,
        fees: f64,
        mode: String,
    },
    PositionClose {
        symbol: String,
        mode: String,
        exit_price: Option<f64>,
        realized_pnl: f64,
        total_fees: f64,
    },
    Signal(NewSignal),
}

/// Serialisasi satu baris 17 fitur `compute_v2` ke objek JSON valid (`NaN`/`Inf` -> `null`).
pub fn features_to_json(row: Option<&FeatureRow>) -> String {
    let mut map = serde_json::Map::with_capacity(FEATURE_NAMES.len());
    if let Some(vals) = row {
        for (name, &v) in FEATURE_NAMES.iter().zip(vals.iter()) {
            let val = if v.is_finite() {
                serde_json::Number::from_f64(v)
                    .map_or(serde_json::Value::Null, serde_json::Value::Number)
            } else {
                serde_json::Value::Null
            };
            map.insert((*name).to_string(), val);
        }
    }
    serde_json::Value::Object(map).to_string()
}

#[derive(Clone)]
pub struct DbWriter {
    tx: Option<mpsc::Sender<DbEvent>>,
    last_drop_log_secs: Arc<AtomicU64>,
    started: Instant,
}

impl Default for DbWriter {
    fn default() -> Self {
        Self::disabled()
    }
}

impl DbWriter {
    pub fn disabled() -> Self {
        Self {
            tx: None,
            last_drop_log_secs: Arc::new(AtomicU64::new(0)),
            started: Instant::now(),
        }
    }

    pub fn from_pool(pool: PgPool) -> Self {
        let (tx, mut rx) = mpsc::channel::<DbEvent>(QUEUE_CAPACITY);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let Err(e) = persist_event(&pool, ev).await {
                    log::warn!("penulis DB gagal menyimpan event: {e}");
                }
            }
        });
        Self {
            tx: Some(tx),
            last_drop_log_secs: Arc::new(AtomicU64::new(0)),
            started: Instant::now(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.tx.is_some()
    }

    pub fn send(&self, ev: DbEvent) {
        let Some(tx) = &self.tx else {
            return;
        };
        if tx.try_send(ev).is_err() {
            let now = self.started.elapsed().as_secs();
            let prev = self.last_drop_log_secs.load(Ordering::Relaxed);
            if prev == 0 || now.saturating_sub(prev) >= DROP_LOG_INTERVAL.as_secs() {
                self.last_drop_log_secs.store(now.max(1), Ordering::Relaxed);
                log::warn!("antrean penulis DB penuh atau tertutup; event dibuang");
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, mpsc::Receiver<DbEvent>) {
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        (
            Self {
                tx: Some(tx),
                last_drop_log_secs: Arc::new(AtomicU64::new(0)),
                started: Instant::now(),
            },
            rx,
        )
    }
}

async fn persist_event(pool: &PgPool, ev: DbEvent) -> bot_db::DbResult<()> {
    match ev {
        DbEvent::Order(o) => bot_db::upsert_order(pool, &o).await,
        DbEvent::PositionOpen {
            symbol,
            side,
            qty,
            entry_price,
            stop_price,
            fees,
            mode,
        } => bot_db::open_position(
            pool,
            &symbol,
            &side,
            qty,
            entry_price,
            stop_price,
            fees,
            &mode,
        )
        .await
        .map(|_| ()),
        DbEvent::PositionClose {
            symbol,
            mode,
            exit_price,
            realized_pnl,
            total_fees,
        } => bot_db::close_latest_position(
            pool,
            &symbol,
            &mode,
            exit_price,
            realized_pnl,
            total_fees,
        )
        .await
        .map(|_| ()),
        DbEvent::Signal(s) => bot_db::insert_signal(pool, &s).await.map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_writer_is_noop() {
        let w = DbWriter::disabled();
        assert!(!w.is_enabled());
        w.send(DbEvent::Signal(NewSignal {
            symbol: "BTCUSDT".into(),
            mode: "demo".into(),
            bar_ts_ms: 0,
            price: 100.0,
            stop_price: None,
            qty: None,
            accepted: false,
            reason: None,
            features_json: "{}".into(),
        }));
    }

    #[test]
    fn features_to_json_contains_all_17_keys_and_nulls_nan() {
        let mut row = [0.5; 17];
        row[0] = f64::NAN;
        row[16] = f64::INFINITY;
        let json: serde_json::Value = serde_json::from_str(&features_to_json(Some(&row))).unwrap();
        let obj = json.as_object().unwrap();
        assert_eq!(obj.len(), FEATURE_NAMES.len());
        assert!(obj["ret_1"].is_null());
        assert!(obj["ret_4_z"].is_null());
        assert_eq!(obj["rsi_14"].as_f64(), Some(0.5));
        assert_eq!(features_to_json(None), "{}");
    }

    #[test]
    fn full_queue_never_blocks() {
        let (w, _rx) = DbWriter::for_test();
        let started = Instant::now();
        for i in 0..(QUEUE_CAPACITY * 4) {
            w.send(DbEvent::Signal(NewSignal {
                symbol: "BTCUSDT".into(),
                mode: "demo".into(),
                bar_ts_ms: i as i64,
                price: 100.0,
                stop_price: None,
                qty: None,
                accepted: true,
                reason: None,
                features_json: "{}".into(),
            }));
        }
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
