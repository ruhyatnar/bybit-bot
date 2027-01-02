//! Stop-loss kondisional Bybit Spot via `POST /v5/order/create` dengan `orderFilter: "StopOrder"`.
//!
//! `nautilus-bybit` 0.71.0 tidak mengisi `order_filter` saat mengirim `OrderType::StopMarket` di
//! spot (baik jalur REST demo maupun WS mainnet). Terbukti di Bybit Demo (2 Jan 2027) bahwa order
//! seperti itu diperlakukan sebagai market sell biasa dan langsung menjual posisi saat itu juga.
//! Modul ini mengirim stop kondisional langsung lewat `BybitHttpClient::place_order` dan
//! memverifikasi kemunculannya di `/v5/order/realtime?orderFilter=StopOrder`.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, bail};
use nautilus_bybit::{
    common::enums::{
        BybitAccountType, BybitOrderFilter, BybitOrderSide, BybitOrderStatus, BybitProductType,
    },
    http::{
        client::BybitHttpClient,
        error::BybitHttpError,
        models::BybitOrder,
        query::{BybitTickersParamsBuilder, BybitWalletBalanceParams},
    },
};
use nautilus_model::identifiers::{AccountId, ClientOrderId, InstrumentId, VenueOrderId};
use rust_decimal::prelude::ToPrimitive;
use tokio::sync::mpsc;

use crate::data::SIZE_PRECISION;

const MIN_QTY: f64 = 0.000_001;
/// Batas debu mengikuti `minOrderAmt` spot Bybit (5 USDT).
const DUST_USDT: f64 = 5.0;
const CMD_QUEUE_CAPACITY: usize = 64;
const STOP_VISIBLE_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const SPOT_STOP_PREFIX: &str = "BOT-STOP-";

static STOP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Buat `orderLinkId` unik (<= 36 karakter sesuai batas Bybit V5) untuk stop-loss spot.
pub fn next_spot_stop_link_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = STOP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{SPOT_STOP_PREFIX}{ms}-{seq}")
}

/// Benar bila `client_order_id` dibuat oleh jalur stop kondisional bot atau rekonsiliasi.
pub fn is_spot_stop_link_id(id: &str) -> bool {
    id.starts_with(SPOT_STOP_PREFIX) || id.starts_with("REC-STOP-")
}

pub fn round_price(price: f64, precision: u8) -> f64 {
    let scale = 10_f64.powi(i32::from(precision));
    (price * scale).round() / scale
}

pub fn is_active_stop_status(status: BybitOrderStatus) -> bool {
    matches!(
        status,
        BybitOrderStatus::Untriggered | BybitOrderStatus::New | BybitOrderStatus::PartiallyFilled
    )
}

/// Bangun payload `/v5/order/create` untuk stop-loss jual spot Bybit V5 dengan
/// `orderFilter: "StopOrder"` dan `marketUnit: "baseCoin"`.
pub fn build_stop_sell_body(
    symbol: &str,
    link_id: &str,
    qty: f64,
    trigger_price: f64,
    price_precision: u8,
) -> anyhow::Result<serde_json::Value> {
    let symbol = symbol.trim();
    let link_id = link_id.trim();
    if symbol.is_empty() {
        bail!("simbol stop order tidak boleh kosong");
    }
    if link_id.is_empty() {
        bail!("orderLinkId stop order tidak boleh kosong");
    }
    if !(qty.is_finite() && qty >= MIN_QTY) {
        bail!("qty stop tidak valid: {qty}");
    }
    if !(trigger_price.is_finite() && trigger_price > 0.0) {
        bail!("trigger_price stop tidak valid: {trigger_price}");
    }
    let scale = 10_f64.powi(i32::from(SIZE_PRECISION));
    let qty_down = (qty * scale).floor() / scale;
    if !(qty_down.is_finite() && qty_down >= MIN_QTY) {
        bail!("qty stop setelah pembulatan terlalu kecil: {qty}");
    }
    let rounded_trigger = round_price(trigger_price, price_precision);
    if !(rounded_trigger.is_finite() && rounded_trigger > 0.0) {
        bail!("trigger_price stop setelah pembulatan tidak valid: {trigger_price}");
    }
    let qty_str = format!("{qty_down:.prec$}", prec = usize::from(SIZE_PRECISION));
    let trigger_str = format!(
        "{rounded_trigger:.prec$}",
        prec = usize::from(price_precision)
    );
    Ok(serde_json::json!({
        "category": "spot",
        "symbol": symbol,
        "side": "Sell",
        "orderType": "Market",
        "qty": qty_str,
        "marketUnit": "baseCoin",
        "triggerPrice": trigger_str,
        "orderFilter": "StopOrder",
        "orderLinkId": link_id,
    }))
}

/// Benar bila galat pasti berarti order tidak diterima bursa (bukan galat jaringan ambigu).
pub fn is_definite_reject(err: &BybitHttpError) -> bool {
    matches!(
        err,
        BybitHttpError::BybitError { .. }
            | BybitHttpError::MissingCredentials
            | BybitHttpError::ValidationError(_)
            | BybitHttpError::JsonError(_)
            | BybitHttpError::BuildError(_)
    )
}

/// Cari ID order bursa dari daftar order terbuka `StopOrder` yang masih aktif.
pub fn find_active_stop_id(orders: &[BybitOrder], target_id: &str) -> Option<String> {
    let target = target_id.trim();
    if target.is_empty() {
        return None;
    }
    orders.iter().find_map(|o| {
        if o.side != BybitOrderSide::Sell || !is_active_stop_status(o.order_status) {
            return None;
        }
        let matches = o.order_link_id.as_str() == target || o.order_id.as_str() == target;
        if !matches {
            return None;
        }
        let venue_id = o.order_id.as_str().trim();
        (!venue_id.is_empty()).then(|| venue_id.to_string())
    })
}

/// Kirim stop-loss jual spot dengan `orderFilter: "StopOrder"` lewat `BybitHttpClient::place_order`.
/// Mengembalikan `Ok(Some(venue_order_id))` bila bursa merespons sukses, `Ok(None)` bila galat
/// jaringan ambigu sehingga pemanggil tetap harus memeriksa order terbuka lewat polling.
pub async fn place_stop_sell(
    client: &BybitHttpClient,
    symbol: &str,
    link_id: &str,
    qty: f64,
    trigger_price: f64,
    price_precision: u8,
) -> anyhow::Result<Option<String>> {
    let body = build_stop_sell_body(symbol, link_id, qty, trigger_price, price_precision)?;
    match client.place_order(&body).await {
        Ok(resp) => Ok(resp.result.order_id.map(|id| id.to_string())),
        Err(e) if is_definite_reject(&e) => {
            Err(e).context("Bybit menolak StopOrder kondisional spot")
        }
        Err(e) => {
            log::warn!(
                "place_order StopOrder ({link_id}) mengembalikan galat ambigu: {e}; lanjut verifikasi order terbuka"
            );
            Ok(None)
        }
    }
}

/// Tunggu sampai stop kondisional terlihat aktif di `/v5/order/realtime?orderFilter=StopOrder`.
pub async fn wait_stop_active(
    client: &BybitHttpClient,
    symbol: &str,
    target_id: &str,
    timeout: Duration,
) -> Option<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match client
            .get_open_orders(
                BybitProductType::Spot,
                Some(symbol.to_string()),
                None,
                None,
                None,
                None,
                None,
                Some(BybitOrderFilter::StopOrder),
                Some(50),
                None,
            )
            .await
        {
            Ok(resp) => {
                if let Some(venue_id) = find_active_stop_id(&resp.result.list, target_id) {
                    return Some(venue_id);
                }
            }
            Err(e) => {
                log::warn!("polling open StopOrder untuk {target_id} gagal: {e}");
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        tokio::time::sleep((deadline - now).min(POLL_INTERVAL)).await;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StopCmd {
    Place {
        link_id: String,
        qty: String,
        trigger_price: String,
        price_precision: u8,
    },
    CheckActive {
        venue_order_id: String,
        link_id: String,
        expected_qty: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CancelCmd {
    venue_order_id: Option<String>,
    link_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotStopEvent {
    Confirmed {
        link_id: String,
        venue_order_id: String,
    },
    Failed {
        link_id: String,
        reason: String,
    },
    Lost {
        venue_order_id: String,
        link_id: String,
        reason: String,
    },
    CancelFailed {
        venue_order_id: Option<String>,
        link_id: Option<String>,
        reason: String,
    },
}

/// Pegangan non-blocking untuk strategi Nautilus (callback sinkron) agar dapat mengirim dan
/// memeriksa stop-loss kondisional Bybit Spot melalui task Tokio terpisah.
#[derive(Clone)]
pub struct SpotStopHandle {
    tx: mpsc::Sender<StopCmd>,
    cancel_tx: mpsc::Sender<CancelCmd>,
    events: Arc<Mutex<VecDeque<SpotStopEvent>>>,
    price_precision: u8,
}

impl SpotStopHandle {
    #[cfg(test)]
    pub(crate) fn for_test(
        price_precision: u8,
    ) -> (
        Self,
        mpsc::Receiver<StopCmd>,
        Arc<Mutex<VecDeque<SpotStopEvent>>>,
    ) {
        let (tx, rx) = mpsc::channel(CMD_QUEUE_CAPACITY);
        let (cancel_tx, _cancel_rx) = mpsc::channel(CMD_QUEUE_CAPACITY);
        let events = Arc::new(Mutex::new(VecDeque::new()));
        (
            Self {
                tx,
                cancel_tx,
                events: events.clone(),
                price_precision,
            },
            rx,
            events,
        )
    }

    #[cfg(test)]
    fn for_cancel_test(price_precision: u8) -> (Self, mpsc::Receiver<CancelCmd>) {
        let (tx, _rx) = mpsc::channel(CMD_QUEUE_CAPACITY);
        let (cancel_tx, cancel_rx) = mpsc::channel(CMD_QUEUE_CAPACITY);
        let events = Arc::new(Mutex::new(VecDeque::new()));
        (
            Self {
                tx,
                cancel_tx,
                events,
                price_precision,
            },
            cancel_rx,
        )
    }

    pub fn price_precision(&self) -> u8 {
        self.price_precision
    }

    pub fn place_stop(&self, link_id: &str, qty: f64, trigger_price: f64) -> Result<(), String> {
        let body = build_stop_sell_body("CHECK", link_id, qty, trigger_price, self.price_precision)
            .map_err(|e| e.to_string())?;
        let qty_str = body["qty"].as_str().unwrap_or_default().to_string();
        let trigger_str = body["triggerPrice"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.tx
            .try_send(StopCmd::Place {
                link_id: link_id.to_string(),
                qty: qty_str,
                trigger_price: trigger_str,
                price_precision: self.price_precision,
            })
            .map_err(|e| format!("antrean pekerja stop order penuh/tertutup: {e}"))
    }

    pub fn cancel_stop(&self, venue_order_id: Option<String>, link_id: Option<String>) {
        if venue_order_id.is_none() && link_id.is_none() {
            return;
        }
        if let Err(e) = self.cancel_tx.try_send(CancelCmd {
            venue_order_id,
            link_id,
        }) {
            log::warn!("gagal mengantrekan pembatalan stop order: {e}");
        }
    }

    pub fn check_active(&self, venue_order_id: String, link_id: String, expected_qty: f64) {
        let _ = self.tx.try_send(StopCmd::CheckActive {
            venue_order_id,
            link_id,
            expected_qty,
        });
    }

    pub fn drain_events(&self) -> Vec<SpotStopEvent> {
        match self.events.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn push_event(events: &Arc<Mutex<VecDeque<SpotStopEvent>>>, ev: SpotStopEvent) {
    if let Ok(mut q) = events.lock() {
        q.push_back(ev);
    }
}

fn is_order_gone_error(err: &BybitHttpError) -> bool {
    matches!(
        err,
        BybitHttpError::BybitError {
            error_code: 110001 | 170213,
            ..
        }
    )
}

async fn cancel_with_retry(
    client: &BybitHttpClient,
    account: AccountId,
    instrument_id: InstrumentId,
    venue_order_id: Option<&str>,
    link_id: Option<&str>,
) -> Result<(), String> {
    let delays = [Duration::from_millis(250), Duration::from_millis(500)];
    let mut attempt = 0usize;
    loop {
        let c_id = link_id.filter(|s| !s.is_empty()).map(ClientOrderId::from);
        let v_id = venue_order_id
            .filter(|s| !s.is_empty())
            .map(VenueOrderId::from);
        match client
            .cancel_order(account, BybitProductType::Spot, instrument_id, c_id, v_id)
            .await
        {
            Ok(_) => return Ok(()),
            Err(e)
                if e.chain()
                    .find_map(|c| c.downcast_ref::<BybitHttpError>())
                    .is_some_and(is_order_gone_error) =>
            {
                log::info!(
                    "pembatalan StopOrder (venue={venue_order_id:?}, link={link_id:?}) tidak diperlukan: {e}"
                );
                return Ok(());
            }
            Err(e)
                if !e
                    .chain()
                    .find_map(|c| c.downcast_ref::<BybitHttpError>())
                    .is_some_and(is_definite_reject)
                    && attempt < delays.len() =>
            {
                log::warn!(
                    "pembatalan StopOrder gagal sementara (percobaan {}), ulangi: {e:#}",
                    attempt + 1
                );
                tokio::time::sleep(delays[attempt]).await;
                attempt += 1;
            }
            Err(e) => return Err(format!("{e:#}")),
        }
    }
}

pub fn spawn_spot_stop_worker(
    client: BybitHttpClient,
    account: AccountId,
    instrument_id: InstrumentId,
    symbol: String,
    base: String,
    price_precision: u8,
) -> SpotStopHandle {
    let (tx, mut rx) = mpsc::channel::<StopCmd>(CMD_QUEUE_CAPACITY);
    let (cancel_tx, mut cancel_rx) = mpsc::channel::<CancelCmd>(CMD_QUEUE_CAPACITY);
    let events = Arc::new(Mutex::new(VecDeque::new()));
    let worker_events = events.clone();
    let cancel_events = events.clone();
    let cancel_client = client.clone();

    // Task cancel terpisah agar pembatalan kill-switch tidak tertahan di belakang polling 10 detik Place.
    tokio::spawn(async move {
        while let Some(cmd) = cancel_rx.recv().await {
            if let Err(reason) = cancel_with_retry(
                &cancel_client,
                account,
                instrument_id,
                cmd.venue_order_id.as_deref(),
                cmd.link_id.as_deref(),
            )
            .await
            {
                log::error!(
                    "pembatalan StopOrder (venue={:?}, link={:?}) gagal permanen: {reason}",
                    cmd.venue_order_id,
                    cmd.link_id
                );
                push_event(
                    &cancel_events,
                    SpotStopEvent::CancelFailed {
                        venue_order_id: cmd.venue_order_id,
                        link_id: cmd.link_id,
                        reason,
                    },
                );
            }
        }
    });

    tokio::spawn(async move {
        while let Some(cmd) = rx.recv().await {
            match cmd {
                StopCmd::Place {
                    link_id,
                    qty,
                    trigger_price,
                    price_precision,
                } => {
                    let qty_val: f64 = qty.parse().unwrap_or(0.0);
                    let trigger_val: f64 = trigger_price.parse().unwrap_or(0.0);
                    match place_stop_sell(
                        &client,
                        &symbol,
                        &link_id,
                        qty_val,
                        trigger_val,
                        price_precision,
                    )
                    .await
                    {
                        Ok(maybe_venue_id) => {
                            let target = maybe_venue_id.as_deref().unwrap_or(&link_id);
                            if let Some(venue_order_id) =
                                wait_stop_active(&client, &symbol, target, STOP_VISIBLE_TIMEOUT)
                                    .await
                            {
                                push_event(
                                    &worker_events,
                                    SpotStopEvent::Confirmed {
                                        link_id,
                                        venue_order_id,
                                    },
                                );
                            } else {
                                // Batalkan best-effort agar order ambigu/tertunda tidak menjadi stop yatim.
                                if let Err(ce) = cancel_with_retry(
                                    &client,
                                    account,
                                    instrument_id,
                                    maybe_venue_id.as_deref(),
                                    Some(&link_id),
                                )
                                .await
                                {
                                    log::warn!(
                                        "cleanup cancel pasca-timeout StopOrder {link_id} gagal: {ce}"
                                    );
                                }
                                push_event(
                                    &worker_events,
                                    SpotStopEvent::Failed {
                                        link_id,
                                        reason:
                                            "StopOrder tidak terlihat aktif di bursa dalam 10 detik"
                                                .into(),
                                    },
                                );
                            }
                        }
                        Err(e) => {
                            push_event(
                                &worker_events,
                                SpotStopEvent::Failed {
                                    link_id,
                                    reason: format!("{e:#}"),
                                },
                            );
                        }
                    }
                }
                StopCmd::CheckActive {
                    venue_order_id,
                    link_id,
                    expected_qty,
                } => {
                    let open = match client
                        .get_open_orders(
                            BybitProductType::Spot,
                            Some(symbol.clone()),
                            None,
                            None,
                            None,
                            None,
                            None,
                            Some(BybitOrderFilter::StopOrder),
                            Some(50),
                            None,
                        )
                        .await
                    {
                        Ok(r) => r.result.list,
                        Err(e) => {
                            log::warn!("cek StopOrder aktif gagal: {e}");
                            continue;
                        }
                    };
                    if find_active_stop_id(&open, &venue_order_id).is_some()
                        || find_active_stop_id(&open, &link_id).is_some()
                    {
                        continue;
                    }
                    // Stop yang baru terpicu bisa pindah ke daftar Order biasa sebelum fill report tiba.
                    let open_normal = match client
                        .get_open_orders(
                            BybitProductType::Spot,
                            Some(symbol.clone()),
                            None,
                            None,
                            None,
                            None,
                            None,
                            Some(BybitOrderFilter::Order),
                            Some(50),
                            None,
                        )
                        .await
                    {
                        Ok(r) => r.result.list,
                        Err(e) => {
                            log::warn!(
                                "cek Order biasa aktif saat verifikasi StopOrder gagal: {e}"
                            );
                            continue;
                        }
                    };
                    if find_active_stop_id(&open_normal, &venue_order_id).is_some()
                        || find_active_stop_id(&open_normal, &link_id).is_some()
                    {
                        continue;
                    }
                    // Galat baca fill report dianggap tidak diketahui (jangan memicu jual ganda).
                    let fills = match client
                        .request_fill_reports(
                            account,
                            BybitProductType::Spot,
                            Some(instrument_id),
                            None,
                            None,
                            Some(50),
                        )
                        .await
                    {
                        Ok(f) => f,
                        Err(e) => {
                            log::warn!("cek fill report saat verifikasi StopOrder gagal: {e}");
                            continue;
                        }
                    };
                    let filled_qty: f64 = fills
                        .iter()
                        .filter(|f| {
                            f.venue_order_id.as_str() == venue_order_id
                                || (!link_id.is_empty()
                                    && f.client_order_id.is_some_and(|c| c.as_str() == link_id))
                        })
                        .map(|f| f.last_qty.as_f64())
                        .sum();
                    let fully_filled = filled_qty > 0.0
                        && (expected_qty <= 0.0 || filled_qty >= expected_qty * 0.99);
                    if !fully_filled {
                        // Bila fill report tertinggal karena konsistensi eventual atau hanya terisi
                        // sebagian, cek saldo base: sisa >= minOrderAmt berarti posisi belum terlindungi.
                        let still_holding = has_sellable_base(&client, &symbol, &base).await;
                        if still_holding == Some(true) {
                            let reason = if filled_qty > 0.0 {
                                format!(
                                    "StopOrder hanya terisi sebagian ({filled_qty:.6}/{expected_qty:.6}) sementara saldo base masih ada"
                                )
                            } else {
                                "StopOrder tidak lagi aktif sementara saldo base masih ada".into()
                            };
                            push_event(
                                &worker_events,
                                SpotStopEvent::Lost {
                                    venue_order_id,
                                    link_id,
                                    reason,
                                },
                            );
                        }
                    }
                }
            }
        }
    });

    SpotStopHandle {
        tx,
        cancel_tx,
        events,
        price_precision,
    }
}

/// Kembalikan `Some(true)` bila saldo base masih >= `minOrderAmt` (5 USDT), `Some(false)` bila
/// sudah habis/debu, dan `None` bila gagal membaca bursa (jangan picu tutup darurat).
async fn has_sellable_base(client: &BybitHttpClient, symbol: &str, base: &str) -> Option<bool> {
    let wb = match client
        .get_wallet_balance(&BybitWalletBalanceParams {
            account_type: BybitAccountType::Unified,
            coin: None,
        })
        .await
    {
        Ok(r) => r,
        Err(e) => {
            log::warn!("cek saldo base saat verifikasi StopOrder gagal: {e}");
            return None;
        }
    };
    let qty = wb
        .result
        .list
        .iter()
        .flat_map(|w| &w.coin)
        .find(|c| c.coin.as_str() == base)
        .and_then(|c| c.wallet_balance.to_f64())
        .unwrap_or(0.0);
    if !qty.is_finite() || qty < MIN_QTY {
        return Some(false);
    }
    let params = BybitTickersParamsBuilder::default()
        .category(BybitProductType::Spot)
        .symbol(symbol.to_string())
        .build()
        .ok()?;
    let tickers = match client.request_tickers(&params).await {
        Ok(t) => t,
        Err(e) => {
            log::warn!("cek ticker saat verifikasi StopOrder gagal: {e}");
            return None;
        }
    };
    let px: f64 = tickers.first()?.last_price.trim().parse().ok()?;
    if !(px.is_finite() && px > 0.0) {
        return None;
    }
    Some(qty * px >= DUST_USDT)
}

#[cfg(test)]
mod tests {
    use nautilus_bybit::common::enums::{
        BybitCancelType, BybitOrderType, BybitSmpType, BybitStopOrderType, BybitTimeInForce,
        BybitTriggerDirection, BybitTriggerType,
    };

    use super::*;

    fn sample_stop(order_id: &str, link_id: &str, status: BybitOrderStatus) -> BybitOrder {
        BybitOrder {
            order_id: order_id.into(),
            order_link_id: link_id.into(),
            block_trade_id: None,
            symbol: "BTCUSDT".into(),
            price: "0".into(),
            qty: "0.001".into(),
            market_unit: None,
            side: BybitOrderSide::Sell,
            is_leverage: "0".into(),
            position_idx: 0,
            order_status: status,
            cancel_type: BybitCancelType::CancelByUser,
            reject_reason: "".into(),
            avg_price: None,
            leaves_qty: "0.001".into(),
            leaves_value: "".into(),
            cum_exec_qty: "0".into(),
            cum_exec_value: "".into(),
            cum_exec_fee: "".into(),
            time_in_force: BybitTimeInForce::Ioc,
            order_type: BybitOrderType::Market,
            stop_order_type: BybitStopOrderType::Stop,
            order_iv: None,
            trigger_price: "45000.5".into(),
            take_profit: "".into(),
            stop_loss: "".into(),
            tp_trigger_by: BybitTriggerType::None,
            sl_trigger_by: BybitTriggerType::None,
            trigger_direction: BybitTriggerDirection::FallsTo,
            trigger_by: BybitTriggerType::None,
            last_price_on_created: "".into(),
            reduce_only: false,
            close_on_trigger: false,
            smp_type: BybitSmpType::None,
            smp_group: 0,
            smp_order_id: "".into(),
            tpsl_mode: None,
            tp_limit_price: "".into(),
            sl_limit_price: "".into(),
            place_type: "".into(),
            created_time: "0".into(),
            updated_time: "0".into(),
        }
    }

    #[test]
    fn builds_spot_stop_order_body_with_order_filter() {
        let body = build_stop_sell_body("BTCUSDT", "STOP-1", 0.000_499_9, 45_928.34, 1).unwrap();
        assert_eq!(body["category"], "spot");
        assert_eq!(body["symbol"], "BTCUSDT");
        assert_eq!(body["side"], "Sell");
        assert_eq!(body["orderType"], "Market");
        assert_eq!(body["orderFilter"], "StopOrder");
        assert_eq!(body["marketUnit"], "baseCoin");
        assert_eq!(body["qty"], "0.000499");
        assert_eq!(body["triggerPrice"], "45928.3");
        assert_eq!(body["orderLinkId"], "STOP-1");
        assert!(body.get("reduceOnly").is_none());
    }

    #[test]
    fn rejects_invalid_stop_payloads() {
        assert!(build_stop_sell_body("", "STOP-1", 0.001, 45_000.0, 1).is_err());
        assert!(build_stop_sell_body("BTCUSDT", "", 0.001, 45_000.0, 1).is_err());
        assert!(build_stop_sell_body("BTCUSDT", "STOP-1", 0.0, 45_000.0, 1).is_err());
        assert!(build_stop_sell_body("BTCUSDT", "STOP-1", 0.000_000_9, 45_000.0, 1).is_err());
        assert!(build_stop_sell_body("BTCUSDT", "STOP-1", 0.001, -1.0, 1).is_err());
        assert!(build_stop_sell_body("BTCUSDT", "STOP-1", 0.001, f64::NAN, 1).is_err());
    }

    #[test]
    fn classifies_definite_vs_ambiguous_errors() {
        assert!(is_definite_reject(&BybitHttpError::BybitError {
            error_code: 170131,
            message: "Insufficient balance".into(),
        }));
        assert!(is_definite_reject(&BybitHttpError::MissingCredentials));
        assert!(!is_definite_reject(&BybitHttpError::NetworkError(
            "timeout".into()
        )));
        assert!(!is_definite_reject(&BybitHttpError::UnexpectedStatus {
            status: 502,
            body: "bad gateway".into(),
        }));
    }

    #[test]
    fn finds_active_stop_by_link_or_venue_id() {
        let orders = vec![
            sample_stop("v-1", "link-1", BybitOrderStatus::Untriggered),
            sample_stop("v-2", "link-2", BybitOrderStatus::Canceled),
        ];
        assert_eq!(
            find_active_stop_id(&orders, "link-1").as_deref(),
            Some("v-1")
        );
        assert_eq!(find_active_stop_id(&orders, "v-1").as_deref(), Some("v-1"));
        assert_eq!(find_active_stop_id(&orders, "link-2"), None);
        assert_eq!(find_active_stop_id(&orders, "tidak-ada"), None);
    }

    #[test]
    fn next_link_id_is_unique_and_fits_bybit_limit() {
        let a = next_spot_stop_link_id();
        let b = next_spot_stop_link_id();
        assert_ne!(a, b);
        assert!(a.len() <= 36 && b.len() <= 36);
        assert!(is_spot_stop_link_id(&a));
        assert!(is_spot_stop_link_id("REC-STOP-123-0"));
        assert!(!is_spot_stop_link_id("O-123"));
    }

    #[tokio::test]
    async fn handle_queues_commands_and_drains_events() {
        let (handle, mut rx, events) = SpotStopHandle::for_test(1);
        handle.place_stop("link-9", 0.001_234_9, 45_000.56).unwrap();
        let cmd = rx.recv().await.unwrap();
        assert_eq!(
            cmd,
            StopCmd::Place {
                link_id: "link-9".into(),
                qty: "0.001234".into(),
                trigger_price: "45000.6".into(),
                price_precision: 1,
            }
        );
        let (cancel_handle, mut cancel_rx) = SpotStopHandle::for_cancel_test(1);
        cancel_handle.cancel_stop(Some("v-9".into()), Some("link-9".into()));
        let cancel = cancel_rx.recv().await.unwrap();
        assert_eq!(cancel.venue_order_id.as_deref(), Some("v-9"));
        assert_eq!(cancel.link_id.as_deref(), Some("link-9"));

        events.lock().unwrap().push_back(SpotStopEvent::Confirmed {
            link_id: "link-9".into(),
            venue_order_id: "v-9".into(),
        });
        let drained = handle.drain_events();
        assert_eq!(drained.len(), 1);
        assert!(handle.drain_events().is_empty());
    }
}
