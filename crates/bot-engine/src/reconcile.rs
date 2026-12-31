//! Rekonsiliasi posisi terbuka dan stop order di Bybit Spot saat start (langkah 2A.2).

use std::{
    collections::HashSet,
    future::Future,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, bail};
use bot_core::position_state::{self, ExchangeStop, OpenPositionState, ReconcileAction};
use nautilus_bybit::{
    common::{
        credential::credential_env_vars,
        enums::{
            BybitAccountType, BybitEnvironment, BybitOrderFilter, BybitOrderSide, BybitOrderStatus,
            BybitProductType,
        },
        urls::bybit_http_base_url,
    },
    http::{
        client::BybitHttpClient, error::BybitSubmitOrderError, models::BybitOrder,
        query::BybitTickersParamsBuilder, query::BybitWalletBalanceParams,
    },
};
use nautilus_model::{
    enums::{OrderSide, OrderType},
    identifiers::{AccountId, ClientOrderId, InstrumentId, VenueOrderId},
    instruments::Instrument,
    types::{Price, Quantity},
};
use rust_decimal::prelude::ToPrimitive;

use crate::{
    StartupPosition,
    data::{self, SIZE_PRECISION},
    strategy::round_qty_down,
};

const MIN_QTY: f64 = 0.000_001;
/// Batas debu mengikuti `minOrderAmt` spot Bybit (5 USDT), karena order di bawahnya tidak bisa dijual.
const DUST_USDT: f64 = 5.0;
const VERIFY_STOP_TIMEOUT: Duration = Duration::from_secs(10);
const VERIFY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const ORDER_PAGE_LIMIT: u32 = 50;
const MAX_ORDER_PAGES: usize = 20;
const RECONCILE_STOP_PREFIX: &str = "REC-STOP-";
const RECONCILE_SELL_PREFIX: &str = "REC-SELL-";
const ACCOUNT_ID: &str = "BYBIT-001";

static ORDER_SEQ: AtomicU64 = AtomicU64::new(0);

/// Cuplikan saldo, harga terakhir, presisi harga, dan order jual terbuka di bursa.
#[derive(Debug, Clone, PartialEq)]
pub struct ExchangeSnapshot {
    pub base_qty: f64,
    pub last_price: f64,
    pub price_precision: u8,
    pub open_stops: Vec<ExchangeStop>,
    pub other_sell_order_ids: Vec<String>,
}

/// Kontrak REST minimum agar alur rekonsiliasi dapat diuji offline tanpa jaringan.
pub trait ExchangeReconciler {
    fn fetch_snapshot(&self) -> impl Future<Output = anyhow::Result<ExchangeSnapshot>>;
    fn cancel_order(&self, order_id: &str) -> impl Future<Output = anyhow::Result<()>>;
    fn submit_stop_sell(
        &self,
        qty: f64,
        trigger_price: f64,
        price_precision: u8,
    ) -> impl Future<Output = anyhow::Result<String>>;
    fn verify_stop_active(
        &self,
        order_id: &str,
        timeout: Duration,
    ) -> impl Future<Output = anyhow::Result<Option<String>>>;
    fn submit_market_sell(&self, qty: f64) -> impl Future<Output = anyhow::Result<()>>;
}

fn parse_positive(raw: &str) -> Option<f64> {
    let v: f64 = raw.trim().parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

fn is_active_order(status: BybitOrderStatus) -> bool {
    matches!(
        status,
        BybitOrderStatus::Untriggered | BybitOrderStatus::New | BybitOrderStatus::PartiallyFilled
    )
}

/// Hitung sisa qty order; memakai `leaves_qty` bila > 0, dan jatuh ke `qty - cum_exec_qty`
/// karena Bybit kadang mengosongkan atau menolkan `leaves_qty` pada order kondisional belum terpicu.
fn remaining_qty(order: &BybitOrder) -> Option<f64> {
    let leaves = order.leaves_qty.trim();
    if !leaves.is_empty() {
        let parsed: f64 = leaves.parse().ok()?;
        if !parsed.is_finite() || parsed < 0.0 {
            return None;
        }
        if parsed > 0.0 {
            return Some(parsed);
        }
    }
    let total = parse_positive(&order.qty)?;
    let filled = order.cum_exec_qty.trim();
    if filled.is_empty() {
        return Some(total);
    }
    let filled: f64 = filled.parse().ok()?;
    if !filled.is_finite() || filled < 0.0 {
        return None;
    }
    let rem = total - filled;
    (rem.is_finite() && rem > 0.0).then_some(rem)
}

/// Ambil order stop jual spot yang masih aktif (punya `trigger_price` dan sisa qty > 0).
/// Order beli, order tanpa `trigger_price`, dan status terminal diabaikan.
pub fn extract_exchange_stops(orders: &[BybitOrder]) -> Vec<ExchangeStop> {
    orders
        .iter()
        .filter(|o| o.side == BybitOrderSide::Sell && is_active_order(o.order_status))
        .filter_map(|o| {
            let order_id = o.order_id.as_str().trim();
            if order_id.is_empty() {
                return None;
            }
            let trigger_price = parse_positive(&o.trigger_price)?;
            let qty = remaining_qty(o)?;
            Some(ExchangeStop {
                order_id: order_id.to_string(),
                qty,
                trigger_price,
            })
        })
        .collect()
}

fn other_active_sell_ids(orders: &[BybitOrder], open_stops: &[ExchangeStop]) -> Vec<String> {
    let stop_ids: HashSet<&str> = open_stops.iter().map(|s| s.order_id.as_str()).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for o in orders {
        if o.side != BybitOrderSide::Sell || !is_active_order(o.order_status) {
            continue;
        }
        let id = o.order_id.as_str().trim();
        if id.is_empty() || stop_ids.contains(id) {
            continue;
        }
        if seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    out
}

fn round_price(price: f64, precision: u8) -> f64 {
    let scale = 10_f64.powi(i32::from(precision));
    (price * scale).round() / scale
}

fn next_client_order_id(prefix: &str) -> ClientOrderId {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = ORDER_SEQ.fetch_add(1, Ordering::Relaxed);
    ClientOrderId::from(format!("{prefix}{ms}-{seq}").as_str())
}

async fn cancel_all_unique<E: ExchangeReconciler>(
    exchange: &E,
    primary: &[String],
    extra: &[String],
) -> anyhow::Result<()> {
    let mut seen = HashSet::new();
    for id in primary.iter().chain(extra.iter()) {
        let trimmed = id.trim();
        if trimmed.is_empty() || !seen.insert(trimmed) {
            continue;
        }
        exchange
            .cancel_order(trimmed)
            .await
            .with_context(|| format!("gagal membatalkan order {trimmed} saat rekonsiliasi"))?;
    }
    Ok(())
}

async fn emergency_market_sell<E: ExchangeReconciler>(
    exchange: &E,
    pos_path: &Path,
    cancel_id: Option<&str>,
    qty: f64,
    cause: &str,
) -> anyhow::Result<()> {
    if let Some(id) = cancel_id
        && let Err(cancel_err) = exchange.cancel_order(id).await
    {
        log::warn!("pembatalan stop darurat {id} gagal ({cancel_err:#}); lanjut market sell");
    }
    if let Err(sell_err) = exchange.submit_market_sell(qty).await {
        bail!("{cause} dan market sell darurat ({qty:.6}) gagal: {sell_err:#}");
    }
    if let Err(clear_err) = OpenPositionState::clear(pos_path) {
        bail!(
            "{cause}, market sell darurat berhasil, tetapi gagal menghapus {}: {clear_err}",
            pos_path.display()
        );
    }
    bail!("{cause}; posisi ditutup darurat dengan market sell {qty:.6}");
}

/// Jalankan rekonsiliasi startup terhadap abstraksi bursa.
/// File `position_state.toml` yang rusak atau tidak aman selalu gagal tertutup sebelum akses bursa.
pub async fn reconcile_with_exchange<E: ExchangeReconciler>(
    exchange: &E,
    pos_path: &Path,
    _stop_loss_pct: f64,
    verify_timeout: Duration,
) -> anyhow::Result<StartupPosition> {
    let saved = OpenPositionState::load(pos_path).map_err(|e| anyhow::anyhow!("{e}"))?;
    let snapshot = exchange
        .fetch_snapshot()
        .await
        .context("gagal mengambil cuplikan saldo dan order bursa")?;
    let action = position_state::reconcile_startup(
        saved.as_ref(),
        snapshot.base_qty,
        &snapshot.open_stops,
        snapshot.last_price,
        DUST_USDT,
        MIN_QTY,
    );

    match action {
        ReconcileAction::Flat { cancel_order_ids } => {
            cancel_all_unique(exchange, &cancel_order_ids, &snapshot.other_sell_order_ids).await?;
            Ok(StartupPosition::Flat)
        }
        ReconcileAction::ClearedFlat { cancel_order_ids } => {
            cancel_all_unique(exchange, &cancel_order_ids, &snapshot.other_sell_order_ids).await?;
            OpenPositionState::clear(pos_path).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(StartupPosition::Flat)
        }
        ReconcileAction::Protected {
            state,
            cancel_extra_order_ids,
        } => {
            cancel_all_unique(
                exchange,
                &cancel_extra_order_ids,
                &snapshot.other_sell_order_ids,
            )
            .await?;
            state.save(pos_path).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(StartupPosition::Recovered(state))
        }
        ReconcileAction::AttachStop {
            qty,
            entry_price,
            stop_price,
            cancel_order_ids,
        } => {
            cancel_all_unique(exchange, &cancel_order_ids, &snapshot.other_sell_order_ids).await?;
            let rounded_qty = round_qty_down(qty, SIZE_PRECISION, MIN_QTY)
                .context("qty posisi saat memasang stop ulang di bawah ukuran minimum")?;
            let submitted_id = match exchange
                .submit_stop_sell(rounded_qty, stop_price, snapshot.price_precision)
                .await
            {
                Ok(id) => id,
                Err(e) => {
                    log::error!(
                        "gagal memasang stop untuk qty {rounded_qty:.6}: {e:#}; menutup posisi darurat"
                    );
                    emergency_market_sell(
                        exchange,
                        pos_path,
                        None,
                        rounded_qty,
                        &format!("gagal memasang stop: {e:#}"),
                    )
                    .await?;
                    unreachable!("emergency_market_sell selalu mengembalikan Err")
                }
            };
            match exchange
                .verify_stop_active(&submitted_id, verify_timeout)
                .await
            {
                Ok(Some(venue_order_id)) if !venue_order_id.trim().is_empty() => {
                    let state = OpenPositionState {
                        qty: rounded_qty,
                        entry_price,
                        stop_price,
                        stop_order_id: Some(venue_order_id),
                    };
                    state.save(pos_path).map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok(StartupPosition::Recovered(state))
                }
                Ok(Some(_)) | Ok(None) => {
                    log::error!(
                        "stop {submitted_id} tidak terkonfirmasi aktif dalam {verify_timeout:?}; membatalkan dan menutup posisi darurat"
                    );
                    emergency_market_sell(
                        exchange,
                        pos_path,
                        Some(&submitted_id),
                        rounded_qty,
                        "stop tidak terkonfirmasi aktif",
                    )
                    .await?;
                    unreachable!("emergency_market_sell selalu mengembalikan Err")
                }
                Err(e) => {
                    log::error!(
                        "verifikasi stop {submitted_id} gagal ({e:#}); membatalkan dan menutup posisi darurat"
                    );
                    emergency_market_sell(
                        exchange,
                        pos_path,
                        Some(&submitted_id),
                        rounded_qty,
                        &format!("verifikasi stop gagal: {e:#}"),
                    )
                    .await?;
                    unreachable!("emergency_market_sell selalu mengembalikan Err")
                }
            }
        }
        ReconcileAction::CloseImmediately {
            qty,
            cancel_order_ids,
            reason,
        } => {
            log::warn!("rekonsiliasi menutup posisi segera ({reason}): qty={qty:.6}");
            cancel_all_unique(exchange, &cancel_order_ids, &snapshot.other_sell_order_ids).await?;
            let rounded_qty = round_qty_down(qty, SIZE_PRECISION, MIN_QTY)
                .context("qty posisi saat CloseImmediately di bawah ukuran minimum")?;
            exchange
                .submit_market_sell(rounded_qty)
                .await
                .with_context(|| format!("gagal menutup posisi segera ({reason})"))?;
            OpenPositionState::clear(pos_path).map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(StartupPosition::Flat)
        }
        ReconcileAction::UntrackedBalance { qty, reason } => {
            log::error!(
                "rekonsiliasi terblokir: {reason} (qty={qty:.6}); tidak ada order dibatalkan atau dijual"
            );
            Ok(StartupPosition::Blocked(reason))
        }
    }
}

/// Adapter REST Bybit Spot untuk rekonsiliasi sebelum `LiveNode::run()`.
pub struct BybitReconciler {
    client: BybitHttpClient,
    account: AccountId,
    instrument_id: InstrumentId,
    symbol: String,
    base: String,
    price_precision: u8,
}

impl BybitReconciler {
    async fn last_price(&self) -> anyhow::Result<f64> {
        let params = BybitTickersParamsBuilder::default()
            .category(BybitProductType::Spot)
            .symbol(self.symbol.clone())
            .build()?;
        let tickers = self.client.request_tickers(&params).await?;
        let raw = &tickers.first().context("ticker spot kosong")?.last_price;
        parse_positive(raw).with_context(|| format!("last_price spot tidak valid: {raw}"))
    }

    async fn base_balance(&self) -> anyhow::Result<f64> {
        let params = BybitWalletBalanceParams {
            account_type: BybitAccountType::Unified,
            coin: None,
        };
        let resp = self.client.get_wallet_balance(&params).await?;
        for w in &resp.result.list {
            for c in &w.coin {
                if c.coin.as_str() == self.base {
                    let qty = c
                        .wallet_balance
                        .to_f64()
                        .context("saldo base tidak dapat dikonversi ke f64")?;
                    if !qty.is_finite() || qty < 0.0 {
                        bail!("saldo base {} tidak valid: {qty}", self.base);
                    }
                    return Ok(qty);
                }
            }
        }
        Ok(0.0)
    }

    async fn open_orders(&self, filter: BybitOrderFilter) -> anyhow::Result<Vec<BybitOrder>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_ORDER_PAGES {
            let resp = self
                .client
                .get_open_orders(
                    BybitProductType::Spot,
                    Some(self.symbol.clone()),
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(filter),
                    Some(ORDER_PAGE_LIMIT),
                    cursor.clone(),
                )
                .await?;
            out.extend(resp.result.list);
            let next = resp.result.next_page_cursor.filter(|c| !c.is_empty());
            if next.is_none() || next == cursor {
                return Ok(out);
            }
            cursor = next;
        }
        bail!("pagination open orders ({filter:?}) melebihi {MAX_ORDER_PAGES} halaman")
    }

    async fn all_open_orders(&self) -> anyhow::Result<Vec<BybitOrder>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for filter in [BybitOrderFilter::Order, BybitOrderFilter::StopOrder] {
            for order in self.open_orders(filter).await? {
                let id = order.order_id.as_str().trim();
                if id.is_empty() || seen.insert(id.to_string()) {
                    out.push(order);
                }
            }
        }
        Ok(out)
    }
}

impl ExchangeReconciler for BybitReconciler {
    async fn fetch_snapshot(&self) -> anyhow::Result<ExchangeSnapshot> {
        let base_qty = self.base_balance().await?;
        let last_price = self.last_price().await?;
        let orders = self.all_open_orders().await?;
        let open_stops = extract_exchange_stops(&orders);
        let other_sell_order_ids = other_active_sell_ids(&orders, &open_stops);
        Ok(ExchangeSnapshot {
            base_qty,
            last_price,
            price_precision: self.price_precision,
            open_stops,
            other_sell_order_ids,
        })
    }

    async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()> {
        let (client_order_id, venue_order_id) = if order_id.starts_with(RECONCILE_STOP_PREFIX) {
            (Some(ClientOrderId::from(order_id)), None)
        } else {
            (None, Some(VenueOrderId::from(order_id)))
        };
        self.client
            .cancel_order(
                self.account,
                BybitProductType::Spot,
                self.instrument_id,
                client_order_id,
                venue_order_id,
            )
            .await
            .map(|_| ())
    }

    async fn submit_stop_sell(
        &self,
        qty: f64,
        trigger_price: f64,
        price_precision: u8,
    ) -> anyhow::Result<String> {
        if !(qty.is_finite() && qty >= MIN_QTY) {
            bail!("qty stop tidak valid: {qty}");
        }
        if !(trigger_price.is_finite() && trigger_price > 0.0) {
            bail!("trigger_price stop tidak valid: {trigger_price}");
        }
        let id = next_client_order_id(RECONCILE_STOP_PREFIX);
        let rounded_trigger = round_price(trigger_price, price_precision);
        let res = self
            .client
            .submit_order(
                self.account,
                BybitProductType::Spot,
                self.instrument_id,
                id,
                OrderSide::Sell,
                OrderType::StopMarket,
                Quantity::new(qty, SIZE_PRECISION),
                None,
                None,
                Some(Price::new(rounded_trigger, price_precision)),
                None,
                false,
                false,
                false,
                None,
                None,
                None,
                None,
                None,
            )
            .await;
        match res {
            Ok(_) => Ok(id.to_string()),
            Err(e) => {
                // Galat NotSent/Rejected pasti tidak diterima bursa; untuk PostSubmitLookup atau
                // galat ambigu lainnya, order kondisional bisa tetap aktif sehingga harus dicek.
                if matches!(
                    e.downcast_ref::<BybitSubmitOrderError>(),
                    Some(
                        BybitSubmitOrderError::NotSent { .. }
                            | BybitSubmitOrderError::Rejected { .. }
                    )
                ) {
                    return Err(e);
                }
                log::warn!(
                    "submit_order StopMarket ({id}) mengembalikan galat ambigu: {e:#}; lanjut verifikasi order terbuka"
                );
                Ok(id.to_string())
            }
        }
    }

    async fn verify_stop_active(
        &self,
        order_id: &str,
        timeout: Duration,
    ) -> anyhow::Result<Option<String>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            for filter in [BybitOrderFilter::Order, BybitOrderFilter::StopOrder] {
                match self.open_orders(filter).await {
                    Ok(orders) => {
                        if let Some(found) = orders.into_iter().find(|o| {
                            o.side == BybitOrderSide::Sell
                                && is_active_order(o.order_status)
                                && (o.order_link_id.as_str() == order_id
                                    || o.order_id.as_str() == order_id)
                        }) {
                            let venue_id = found.order_id.as_str().trim();
                            if !venue_id.is_empty() {
                                return Ok(Some(venue_id.to_string()));
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!(
                            "polling open orders ({filter:?}) saat verifikasi stop {order_id} gagal: {e:#}"
                        );
                    }
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            tokio::time::sleep((deadline - now).min(VERIFY_POLL_INTERVAL)).await;
        }
    }

    async fn submit_market_sell(&self, qty: f64) -> anyhow::Result<()> {
        if !(qty.is_finite() && qty >= MIN_QTY) {
            bail!("qty market sell tidak valid: {qty}");
        }
        let id = next_client_order_id(RECONCILE_SELL_PREFIX);
        self.client
            .submit_order(
                self.account,
                BybitProductType::Spot,
                self.instrument_id,
                id,
                OrderSide::Sell,
                OrderType::Market,
                Quantity::new(qty, SIZE_PRECISION),
                None,
                None,
                None,
                None,
                false,
                false,
                false,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .map(|_| ())
    }
}

/// Rekonsiliasi posisi terbuka terhadap Bybit Spot REST sebelum `LiveNode::run()`.
/// Kredensial hanya dibaca dari variabel lingkungan sesuai `env` (tidak membaca `.env`).
pub async fn reconcile_on_startup(
    env: BybitEnvironment,
    symbol: &str,
    state_path: &Path,
    stop_loss_pct: f64,
) -> anyhow::Result<StartupPosition> {
    let pos_path = position_state::companion_path(state_path);
    // Gagal tertutup lebih dulu bila file posisi rusak atau tidak aman sebelum akses jaringan.
    let _ = OpenPositionState::load(&pos_path).map_err(|e| anyhow::anyhow!("{e}"))?;

    let pair = data::spot_instrument(symbol)?;
    let instrument_id = pair.id();
    let base = pair.base_currency.code.to_string();
    let demo = matches!(env, BybitEnvironment::Demo);
    let testnet = matches!(env, BybitEnvironment::Testnet);
    let client = BybitHttpClient::new_with_env(
        None,
        None,
        Some(bybit_http_base_url(env).to_string()),
        demo,
        testnet,
        30,
        3,
        500,
        5_000,
        5_000,
        None,
    )?;
    if client.credential().is_none() {
        let (key_var, secret_var) = credential_env_vars(env);
        bail!("kunci API Bybit tidak ada: set {key_var} dan {secret_var} di lingkungan");
    }
    let fetched = client
        .request_instruments(BybitProductType::Spot, Some(symbol.to_string()), None)
        .await
        .context("gagal memuat instrumen spot dari Bybit")?;
    let price_precision = fetched
        .into_iter()
        .find(|i| i.id() == instrument_id)
        .with_context(|| format!("instrumen spot {instrument_id} tidak ditemukan di Bybit"))?
        .price_precision();

    let reconciler = BybitReconciler {
        client,
        account: AccountId::from(ACCOUNT_ID),
        instrument_id,
        symbol: symbol.to_string(),
        base,
        price_precision,
    };
    reconcile_with_exchange(&reconciler, &pos_path, stop_loss_pct, VERIFY_STOP_TIMEOUT).await
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Mutex};

    use nautilus_bybit::common::enums::{
        BybitCancelType, BybitOrderType, BybitSmpType, BybitStopOrderType, BybitTimeInForce,
        BybitTriggerDirection, BybitTriggerType,
    };

    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bot-reconcile-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn saved_pos(stop_id: Option<&str>) -> OpenPositionState {
        OpenPositionState {
            qty: 0.01,
            entry_price: 60_000.0,
            stop_price: 58_800.0,
            stop_order_id: stop_id.map(str::to_string),
        }
    }

    fn stop(id: &str, qty: f64, trigger_price: f64) -> ExchangeStop {
        ExchangeStop {
            order_id: id.to_string(),
            qty,
            trigger_price,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_order(
        order_id: &str,
        side: BybitOrderSide,
        status: BybitOrderStatus,
        stop_order_type: BybitStopOrderType,
        qty: &str,
        leaves_qty: &str,
        cum_exec_qty: &str,
        trigger_price: &str,
    ) -> BybitOrder {
        BybitOrder {
            order_id: order_id.into(),
            order_link_id: format!("link-{order_id}").into(),
            block_trade_id: None,
            symbol: "BTCUSDT".into(),
            price: "".into(),
            qty: qty.into(),
            market_unit: None,
            side,
            is_leverage: "0".into(),
            position_idx: 0,
            order_status: status,
            cancel_type: BybitCancelType::CancelByUser,
            reject_reason: "".into(),
            avg_price: None,
            leaves_qty: leaves_qty.into(),
            leaves_value: "".into(),
            cum_exec_qty: cum_exec_qty.into(),
            cum_exec_value: "".into(),
            cum_exec_fee: "".into(),
            time_in_force: BybitTimeInForce::Gtc,
            order_type: BybitOrderType::Market,
            stop_order_type,
            order_iv: None,
            trigger_price: trigger_price.into(),
            take_profit: "".into(),
            stop_loss: "".into(),
            tp_trigger_by: BybitTriggerType::None,
            sl_trigger_by: BybitTriggerType::None,
            trigger_direction: BybitTriggerDirection::FallsTo,
            trigger_by: BybitTriggerType::LastPrice,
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

    #[derive(Default)]
    struct MockLog {
        fetched: usize,
        canceled: Vec<String>,
        submitted_stops: Vec<(f64, f64, u8)>,
        verified: Vec<String>,
        market_sells: Vec<f64>,
    }

    struct MockExchange {
        snapshot: ExchangeSnapshot,
        submit_stop_result: Result<String, &'static str>,
        verify_result: Result<Option<String>, &'static str>,
        cancel_fails: bool,
        market_sell_fails: bool,
        log: Mutex<MockLog>,
    }

    impl MockExchange {
        fn with_snapshot(snapshot: ExchangeSnapshot) -> Self {
            Self {
                snapshot,
                submit_stop_result: Ok("client-stop-1".into()),
                verify_result: Ok(Some("venue-stop-1".into())),
                cancel_fails: false,
                market_sell_fails: false,
                log: Mutex::new(MockLog::default()),
            }
        }
    }

    impl ExchangeReconciler for MockExchange {
        async fn fetch_snapshot(&self) -> anyhow::Result<ExchangeSnapshot> {
            self.log.lock().unwrap().fetched += 1;
            Ok(self.snapshot.clone())
        }

        async fn cancel_order(&self, order_id: &str) -> anyhow::Result<()> {
            self.log.lock().unwrap().canceled.push(order_id.to_string());
            if self.cancel_fails {
                bail!("cancel gagal untuk {order_id}");
            }
            Ok(())
        }

        async fn submit_stop_sell(
            &self,
            qty: f64,
            trigger_price: f64,
            price_precision: u8,
        ) -> anyhow::Result<String> {
            self.log
                .lock()
                .unwrap()
                .submitted_stops
                .push((qty, trigger_price, price_precision));
            self.submit_stop_result
                .clone()
                .map_err(|msg| anyhow::anyhow!("{msg}"))
        }

        async fn verify_stop_active(
            &self,
            order_id: &str,
            _timeout: Duration,
        ) -> anyhow::Result<Option<String>> {
            self.log.lock().unwrap().verified.push(order_id.to_string());
            self.verify_result
                .clone()
                .map_err(|msg| anyhow::anyhow!("{msg}"))
        }

        async fn submit_market_sell(&self, qty: f64) -> anyhow::Result<()> {
            self.log.lock().unwrap().market_sells.push(qty);
            if self.market_sell_fails {
                bail!("market sell gagal");
            }
            Ok(())
        }
    }

    #[test]
    fn extract_exchange_stops_filters_non_stop_buy_and_inactive_orders() {
        let orders = vec![
            sample_order(
                "stop-ok",
                BybitOrderSide::Sell,
                BybitOrderStatus::Untriggered,
                BybitStopOrderType::Stop,
                "0.01",
                "0.01",
                "0",
                "58800.5",
            ),
            // Order kondisional dengan leaves_qty = "0" dan cum_exec_qty = "0".
            sample_order(
                "stop-leaves-zero",
                BybitOrderSide::Sell,
                BybitOrderStatus::Untriggered,
                BybitStopOrderType::Stop,
                "0.02",
                "0",
                "0",
                "58000",
            ),
            // Partial fill: sisa diambil dari leaves_qty.
            sample_order(
                "stop-partial",
                BybitOrderSide::Sell,
                BybitOrderStatus::PartiallyFilled,
                BybitStopOrderType::StopLoss,
                "0.05",
                "0.015",
                "0.035",
                "57500",
            ),
            // Buy stop diabaikan.
            sample_order(
                "buy-stop",
                BybitOrderSide::Buy,
                BybitOrderStatus::Untriggered,
                BybitStopOrderType::Stop,
                "0.01",
                "0.01",
                "0",
                "61000",
            ),
            // Order non-stop tanpa trigger_price diabaikan.
            sample_order(
                "limit-sell",
                BybitOrderSide::Sell,
                BybitOrderStatus::New,
                BybitStopOrderType::None,
                "0.01",
                "0.01",
                "0",
                "",
            ),
            // Trigger price nol/tidak valid diabaikan.
            sample_order(
                "bad-trigger",
                BybitOrderSide::Sell,
                BybitOrderStatus::Untriggered,
                BybitStopOrderType::Stop,
                "0.01",
                "0.01",
                "0",
                "0",
            ),
            // Status terminal diabaikan.
            sample_order(
                "canceled-stop",
                BybitOrderSide::Sell,
                BybitOrderStatus::Canceled,
                BybitStopOrderType::Stop,
                "0.01",
                "0.01",
                "0",
                "58800",
            ),
            // order_id kosong diabaikan.
            sample_order(
                " ",
                BybitOrderSide::Sell,
                BybitOrderStatus::Untriggered,
                BybitStopOrderType::Stop,
                "0.01",
                "0.01",
                "0",
                "58800",
            ),
            // Seluruh qty sudah terisi.
            sample_order(
                "fully-exec",
                BybitOrderSide::Sell,
                BybitOrderStatus::New,
                BybitStopOrderType::Stop,
                "0.01",
                "0",
                "0.01",
                "58800",
            ),
            // leaves_qty rusak ditolak.
            sample_order(
                "nan-leaves",
                BybitOrderSide::Sell,
                BybitOrderStatus::Untriggered,
                BybitStopOrderType::Stop,
                "0.01",
                "NaN",
                "0",
                "58800",
            ),
        ];
        let stops = extract_exchange_stops(&orders);
        assert_eq!(
            stops,
            vec![
                stop("stop-ok", 0.01, 58_800.5),
                stop("stop-leaves-zero", 0.02, 58_000.0),
                stop("stop-partial", 0.015, 57_500.0),
            ]
        );
        assert_eq!(
            other_active_sell_ids(&orders, &stops),
            vec!["limit-sell", "bad-trigger", "fully-exec", "nan-leaves"]
        );
    }

    #[tokio::test]
    async fn flat_cancels_stray_stops_and_other_sell_orders() {
        let dir = tmp_dir("flat");
        let path = dir.join("position_state.toml");
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.000_01,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![stop("stray-1", 0.01, 58_000.0)],
            other_sell_order_ids: vec!["stray-1".into(), "limit-1".into()],
        });

        let res = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(res, StartupPosition::Flat);
        let log = ex.log.lock().unwrap();
        assert_eq!(log.canceled, vec!["stray-1", "limit-1"]);
        assert!(log.submitted_stops.is_empty());
        assert!(log.market_sells.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn cleared_flat_cancels_strays_and_deletes_state_file() {
        let dir = tmp_dir("cleared-flat");
        let path = dir.join("position_state.toml");
        saved_pos(Some("old-stop")).save(&path).unwrap();
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.000_05,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![stop("stray-stop", 0.01, 58_000.0)],
            other_sell_order_ids: vec!["stray-limit".into()],
        });

        let res = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(res, StartupPosition::Flat);
        assert!(!path.exists());
        let log = ex.log.lock().unwrap();
        assert_eq!(log.canceled, vec!["stray-stop", "stray-limit"]);
        assert!(log.market_sells.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn protected_keeps_valid_stop_cancels_duplicates_and_persists_state() {
        let dir = tmp_dir("protected");
        let path = dir.join("position_state.toml");
        saved_pos(Some("keep-id")).save(&path).unwrap();
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.009_99,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![
                stop("dup-id", 0.009_99, 58_800.0),
                stop("keep-id", 0.009_99, 58_800.0),
            ],
            other_sell_order_ids: vec!["stale-sell".into()],
        });

        let res = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap();
        let expected = OpenPositionState {
            qty: 0.009_99,
            entry_price: 60_000.0,
            stop_price: 58_800.0,
            stop_order_id: Some("keep-id".into()),
        };
        assert_eq!(res, StartupPosition::Recovered(expected.clone()));
        assert_eq!(OpenPositionState::load(&path).unwrap(), Some(expected));
        let log = ex.log.lock().unwrap();
        assert_eq!(log.canceled, vec!["dup-id", "stale-sell"]);
        assert!(log.submitted_stops.is_empty());
        assert!(log.market_sells.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn attach_stop_success_cancels_invalid_submits_verifies_and_persists() {
        let dir = tmp_dir("attach-ok");
        let path = dir.join("position_state.toml");
        saved_pos(Some("missing-stop")).save(&path).unwrap();
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.010_000_9,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![stop("wrong-price", 0.01, 50_000.0)],
            other_sell_order_ids: vec!["other-sell".into()],
        });

        let res = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap();
        let expected = OpenPositionState {
            qty: 0.01,
            entry_price: 60_000.0,
            stop_price: 58_800.0,
            stop_order_id: Some("venue-stop-1".into()),
        };
        assert_eq!(res, StartupPosition::Recovered(expected.clone()));
        assert_eq!(OpenPositionState::load(&path).unwrap(), Some(expected));
        let log = ex.log.lock().unwrap();
        assert_eq!(log.canceled, vec!["wrong-price", "other-sell"]);
        assert_eq!(log.submitted_stops, vec![(0.01, 58_800.0, 1)]);
        assert_eq!(log.verified, vec!["client-stop-1"]);
        assert!(log.market_sells.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn attach_stop_unverified_cancels_best_effort_market_sells_clears_and_errors() {
        let dir = tmp_dir("attach-unverified");
        let path = dir.join("position_state.toml");
        saved_pos(None).save(&path).unwrap();
        let mut ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.01,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![],
            other_sell_order_ids: vec![],
        });
        ex.verify_result = Ok(None);
        ex.cancel_fails = true;

        let err = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("tidak terkonfirmasi"));
        assert!(!path.exists());
        let log = ex.log.lock().unwrap();
        assert_eq!(log.submitted_stops, vec![(0.01, 58_800.0, 1)]);
        assert_eq!(log.canceled, vec!["client-stop-1"]);
        assert_eq!(log.market_sells, vec![0.01]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn attach_stop_submit_error_triggers_emergency_sell_and_errors() {
        let dir = tmp_dir("attach-submit-err");
        let path = dir.join("position_state.toml");
        saved_pos(None).save(&path).unwrap();
        let mut ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.01,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![],
            other_sell_order_ids: vec![],
        });
        ex.submit_stop_result = Err("rejected by venue");

        let err = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("rejected by venue"));
        assert!(!path.exists());
        let log = ex.log.lock().unwrap();
        assert!(log.canceled.is_empty());
        assert!(log.verified.is_empty());
        assert_eq!(log.market_sells, vec![0.01]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn attach_stop_verify_error_and_failed_emergency_sell_preserves_state_file() {
        let dir = tmp_dir("attach-verify-err");
        let path = dir.join("position_state.toml");
        saved_pos(None).save(&path).unwrap();
        let mut ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.01,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![],
            other_sell_order_ids: vec![],
        });
        ex.verify_result = Err("http 500");
        ex.market_sell_fails = true;

        assert!(
            reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
                .await
                .is_err()
        );
        assert!(path.exists());
        let log = ex.log.lock().unwrap();
        assert_eq!(log.canceled, vec!["client-stop-1"]);
        assert_eq!(log.market_sells, vec![0.01]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn close_immediately_cancels_orders_market_sells_and_clears_state() {
        let dir = tmp_dir("close-now");
        let path = dir.join("position_state.toml");
        saved_pos(None).save(&path).unwrap();
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.010_000_7,
            last_price: 58_000.0,
            price_precision: 1,
            open_stops: vec![stop("bad-stop", 0.005, 58_800.0)],
            other_sell_order_ids: vec!["limit-sell".into()],
        });

        let res = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(res, StartupPosition::Flat);
        assert!(!path.exists());
        let log = ex.log.lock().unwrap();
        assert_eq!(log.canceled, vec!["bad-stop", "limit-sell"]);
        assert_eq!(log.market_sells, vec![0.01]);
        assert!(log.submitted_stops.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn close_immediately_failed_sell_preserves_state_file() {
        let dir = tmp_dir("close-now-fail");
        let path = dir.join("position_state.toml");
        saved_pos(None).save(&path).unwrap();
        let mut ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.01,
            last_price: 58_000.0,
            price_precision: 1,
            open_stops: vec![],
            other_sell_order_ids: vec![],
        });
        ex.market_sell_fails = true;

        assert!(
            reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
                .await
                .is_err()
        );
        assert!(path.exists());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn untracked_balance_blocks_without_any_cancel_or_sell() {
        let dir = tmp_dir("untracked");
        let path = dir.join("position_state.toml");
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.01,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![stop("manual-stop", 0.01, 58_000.0)],
            other_sell_order_ids: vec!["manual-limit".into()],
        });

        let res = reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
            .await
            .unwrap();
        assert!(matches!(res, StartupPosition::Blocked(_)));
        let log = ex.log.lock().unwrap();
        assert_eq!(log.fetched, 1);
        assert!(log.canceled.is_empty());
        assert!(log.submitted_stops.is_empty());
        assert!(log.verified.is_empty());
        assert!(log.market_sells.is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn corrupt_or_unsafe_state_file_fails_closed_before_exchange_access() {
        let dir = tmp_dir("corrupt");
        let path = dir.join("position_state.toml");
        std::fs::write(&path, "bukan toml valid").unwrap();
        let ex = MockExchange::with_snapshot(ExchangeSnapshot {
            base_qty: 0.0,
            last_price: 60_000.0,
            price_precision: 1,
            open_stops: vec![],
            other_sell_order_ids: vec![],
        });

        assert!(
            reconcile_with_exchange(&ex, &path, 0.02, Duration::from_secs(1))
                .await
                .is_err()
        );
        assert_eq!(ex.log.lock().unwrap().fetched, 0);

        #[cfg(unix)]
        {
            let target = dir.join("victim.toml");
            std::fs::write(
                &target,
                "qty = 0.01\nentry_price = 60000\nstop_price = 58800\n",
            )
            .unwrap();
            let link = dir.join("link_position_state.toml");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(
                reconcile_with_exchange(&ex, &link, 0.02, Duration::from_secs(1))
                    .await
                    .is_err()
            );
            assert_eq!(ex.log.lock().unwrap().fetched, 0);
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
