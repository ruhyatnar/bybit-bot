//! Pemeriksa order tidak dikenal (2B.2): tiap 5 menit membandingkan order bursa 24 jam terakhir
//! dengan tabel `orders`, lalu memberi peringatan satu kali per order tanpa membatalkan atau menjual.

use std::{collections::HashSet, time::Duration};

use bot_db::PgPool;
use bot_notify::{Event, Notifier};
use nautilus_bybit::common::enums::BybitProductType;
use nautilus_bybit::http::client::BybitHttpClient;
use nautilus_core::UnixNanos;
use nautilus_model::identifiers::{AccountId, InstrumentId};

const INITIAL_DELAY: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_secs(300);
/// 23 jam 50 menit agar selalu berada di dalam batas retensi 24 jam `nautilus-bybit`.
const LOOKBACK_NS: u64 = (23 * 3600 + 50 * 60) * 1_000_000_000;
const DB_LOOKBACK_HOURS: i32 = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExchangeOrderRef {
    pub venue_order_id: String,
    pub client_order_id: Option<String>,
    pub side: String,
    pub status: String,
    pub qty: String,
}

/// Kembalikan order bursa yang tidak dikenal di tabel `orders` dan belum pernah dilaporkan.
/// Setiap ID baru ditambahkan ke `already_reported` agar hanya dilaporkan satu kali.
pub fn find_unknown_orders(
    exchange_orders: &[ExchangeOrderRef],
    known_client_ids: &HashSet<String>,
    known_venue_ids: &HashSet<String>,
    already_reported: &mut HashSet<String>,
) -> Vec<ExchangeOrderRef> {
    let mut out = Vec::new();
    for o in exchange_orders {
        let vid = o.venue_order_id.trim();
        let cid = o
            .client_order_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let known = (!vid.is_empty() && known_venue_ids.contains(vid))
            || cid.is_some_and(|c| known_client_ids.contains(c));
        if known {
            continue;
        }
        let dedup_key = if !vid.is_empty() {
            vid.to_string()
        } else if let Some(c) = cid {
            c.to_string()
        } else {
            continue;
        };
        if already_reported.insert(dedup_key) {
            out.push(o.clone());
        }
    }
    out
}

async fn fetch_recent_orders(
    client: &BybitHttpClient,
    account: AccountId,
    instrument_id: InstrumentId,
) -> anyhow::Result<Vec<ExchangeOrderRef>> {
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let start = UnixNanos::from(now_ns.saturating_sub(LOOKBACK_NS));
    let reports = match client
        .request_order_status_reports(
            account,
            BybitProductType::Spot,
            Some(instrument_id),
            false,
            Some(start.into()),
            None,
            Some(200),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            // Di demo riwayat terminal bisa dibatasi; tetap periksa order terbuka & tutup baru.
            log::warn!("pemeriksa order: riwayat penuh gagal ({e:#}), fallback ke open_only=true");
            client
                .request_order_status_reports(
                    account,
                    BybitProductType::Spot,
                    Some(instrument_id),
                    true,
                    None,
                    None,
                    Some(200),
                )
                .await?
        }
    };
    Ok(reports
        .into_iter()
        .map(|r| ExchangeOrderRef {
            venue_order_id: r.venue_order_id.to_string(),
            client_order_id: r.client_order_id.map(|c| c.to_string()),
            side: format!("{:?}", r.order_side),
            status: format!("{:?}", r.order_status),
            qty: r.quantity.to_string(),
        })
        .collect())
}

pub fn spawn_order_audit(
    client: BybitHttpClient,
    account: AccountId,
    instrument_id: InstrumentId,
    pool: PgPool,
    notifier: Notifier,
) {
    tokio::spawn(async move {
        let mut reported = HashSet::new();
        tokio::time::sleep(INITIAL_DELAY).await;
        loop {
            match (
                fetch_recent_orders(&client, account, instrument_id).await,
                bot_db::known_order_ids(&pool, DB_LOOKBACK_HOURS).await,
            ) {
                (Ok(exchange), Ok((clients, venues))) => {
                    let known_c: HashSet<String> = clients.into_iter().collect();
                    let known_v: HashSet<String> = venues.into_iter().collect();
                    for u in find_unknown_orders(&exchange, &known_c, &known_v, &mut reported) {
                        let msg = format!(
                            "order tidak dikenal di bursa ({instrument_id}): venue_id={} client_id={:?} side={} qty={} status={}",
                            u.venue_order_id, u.client_order_id, u.side, u.qty, u.status
                        );
                        log::warn!("{msg}");
                        notifier.send(Event::Error {
                            context: "pemeriksa order".into(),
                            message: msg,
                        });
                    }
                }
                (Err(e), _) => log::warn!("pemeriksa order gagal membaca bursa: {e:#}"),
                (_, Err(e)) => log::warn!("pemeriksa order gagal membaca DB: {e}"),
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ord(vid: &str, cid: Option<&str>) -> ExchangeOrderRef {
        ExchangeOrderRef {
            venue_order_id: vid.into(),
            client_order_id: cid.map(str::to_string),
            side: "Buy".into(),
            status: "New".into(),
            qty: "0.001".into(),
        }
    }

    #[test]
    fn detects_unknown_order_once_and_skips_known() {
        let known_c: HashSet<String> = ["BOT-1".into()].into_iter().collect();
        let known_v: HashSet<String> = ["V-2".into()].into_iter().collect();
        let mut reported = HashSet::new();

        let batch = vec![
            ord("V-1", Some("BOT-1")),
            ord("V-2", Some("OTHER")),
            ord("V-MANUAL", Some("MANUAL-99")),
        ];
        let first = find_unknown_orders(&batch, &known_c, &known_v, &mut reported);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].venue_order_id, "V-MANUAL");

        // Pemeriksaan berikutnya tidak boleh melaporkan order yang sama lagi.
        let second = find_unknown_orders(&batch, &known_c, &known_v, &mut reported);
        assert!(second.is_empty());
    }
}
