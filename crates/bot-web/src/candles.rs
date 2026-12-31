//! GET /api/candles: lilin dan EMA dari file CSV (baca-saja, bukan data live).
//! Semua kegagalan dijawab 503 generik; detail hanya ke log, tidak pernah path ke klien.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use bot_core::backtest::parse_csv;
use bot_core::indicators::ema;
use serde::Serialize;

use crate::{AppState, api_error, authenticated_session, db_api};

const DEFAULT_LIMIT: i64 = 300;
const MAX_LIMIT: i64 = 1000;
const MAX_CSV_BYTES: u64 = 64 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const UNAVAILABLE: &str = "Data lilin tidak tersedia.";

#[derive(Serialize)]
struct CandleDto {
    time: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
}

#[derive(Serialize)]
struct PointDto {
    time: i64,
    value: f64,
}

#[derive(Serialize)]
struct CandlesBody {
    source: &'static str,
    file: String,
    symbol: String,
    timeframe: String,
    ema_fast_period: usize,
    ema_slow_period: usize,
    last_ts: Option<i64>,
    candles: Vec<CandleDto>,
    ema_fast: Vec<PointDto>,
    ema_slow: Vec<PointDto>,
}

fn read_capped(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_CSV_BYTES {
        return Err("bukan file biasa atau terlalu besar".into());
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_CSV_BYTES + 1).read_to_string(&mut text))
        .map_err(|e| e.to_string())?;
    if text.len() as u64 > MAX_CSV_BYTES {
        return Err("file melebihi batas saat dibaca".into());
    }
    Ok(text)
}

fn build(
    path: &Path,
    limit: usize,
    fast: usize,
    slow: usize,
    symbol: String,
    timeframe: String,
) -> Result<CandlesBody, String> {
    let candles = parse_csv(&read_capped(path)?)?;
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let ema_fast = ema(&closes, fast);
    let ema_slow = ema(&closes, slow);
    let start = candles.len().saturating_sub(limit);
    let points = |values: &[f64]| -> Vec<PointDto> {
        candles[start..]
            .iter()
            .zip(&values[start..])
            .filter(|(_, v)| v.is_finite())
            .map(|(c, v)| PointDto {
                time: c.ts / 1000,
                value: *v,
            })
            .collect()
    };
    Ok(CandlesBody {
        source: "csv",
        file: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        symbol,
        timeframe,
        ema_fast_period: fast,
        ema_slow_period: slow,
        last_ts: candles.last().map(|c| c.ts / 1000),
        ema_fast: points(&ema_fast),
        ema_slow: points(&ema_slow),
        candles: candles[start..]
            .iter()
            .map(|c| CandleDto {
                time: c.ts / 1000,
                open: c.open,
                high: c.high,
                low: c.low,
                close: c.close,
                volume: c.volume,
            })
            .collect(),
    })
}

pub(crate) async fn candles_handler(
    State(s): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if authenticated_session(&s, &headers).is_none() {
        return api_error(StatusCode::UNAUTHORIZED, "Autentikasi diperlukan.");
    }
    let limit = match db_api::parse_limit(&uri) {
        Ok(l) => l.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize,
        Err(msg) => return api_error(StatusCode::BAD_REQUEST, msg),
    };
    let path = s.data_path.clone();
    let (fast, slow) = (s.config.strategy.ema_fast, s.config.strategy.ema_slow);
    let (symbol, timeframe) = (s.config.symbol.clone(), s.config.timeframe.clone());
    let job =
        tokio::task::spawn_blocking(move || build(&path, limit, fast, slow, symbol, timeframe));
    match tokio::time::timeout(READ_TIMEOUT, job).await {
        Ok(Ok(Ok(body))) => Json(body).into_response(),
        Ok(Ok(Err(err))) => {
            tracing::warn!("data lilin gagal dibaca: {err}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE)
        }
        Ok(Err(err)) => {
            tracing::warn!("tugas data lilin gagal: {err}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE)
        }
        Err(_) => {
            tracing::warn!("data lilin melebihi batas waktu");
            api_error(StatusCode::SERVICE_UNAVAILABLE, UNAVAILABLE)
        }
    }
}
