//! Kontrak JSON: respons asli router harus bisa dibaca DTO yang dipakai UI WASM.

#[allow(dead_code)]
#[path = "../../bot-web-ui/src/types.rs"]
mod types;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bot_core::config::BotConfig;
use bot_core::risk::RiskState;
use bot_web::auth::AuthConfig;
use bot_web::{AppState, app};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("bot-web-contract-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn router(dir: &TempDir, with_csv: bool) -> axum::Router {
    let cfg = Arc::new(
        BotConfig::from_toml_str(include_str!("../../../config/bot.example.toml")).unwrap(),
    );
    let mode = cfg.effective_mode(None).unwrap();
    let auth = AuthConfig::from_values(Some("admin"), Some("SandiKuat#2026"), false).unwrap();
    let csv = dir.0.join("data.csv");
    if with_csv {
        let mut text = String::from("ts,open,high,low,close,volume\n");
        for i in 0..80_i64 {
            let c = 100.0 + (i as f64 * 0.5).sin() * 4.0;
            text.push_str(&format!(
                "{},{c},{c},{c},{c},1\n",
                1_700_000_000_000 + i * 3_600_000
            ));
        }
        std::fs::write(&csv, text).unwrap();
    }
    app(AppState::new(cfg, mode, auth)
        .with_state_path(dir.0.join("risk_state.toml"))
        .with_data_path(csv))
}

async fn send(
    router: &axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let res = router.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, serde_json::from_slice(&bytes).unwrap())
}

fn parse<T: DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).expect("bentuk JSON harus cocok dengan DTO UI")
}

async fn login(router: &axum::Router) -> (String, types::LoginOk) {
    let req = Request::post("/api/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"username": "admin", "password": "SandiKuat#2026"}).to_string(),
        ))
        .unwrap();
    let (status, headers, body) = send(router, req).await;
    assert_eq!(status, StatusCode::OK);
    let cookie = headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    (cookie, parse(body))
}

fn get(path: &str, cookie: &str) -> Request<Body> {
    Request::get(path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn post(path: &str, cookie: &str, csrf: &str) -> Request<Body> {
    Request::post(path)
        .header(header::COOKIE, cookie)
        .header("x-csrf-token", csrf)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(if path == "/api/kill" {
            r#"{"confirm":true}"#
        } else {
            "{}"
        }))
        .unwrap()
}

#[tokio::test]
async fn login_success_and_failure_match_dtos() {
    let dir = TempDir::new();
    let router = router(&dir, false);
    let (_, ok) = login(&router).await;
    assert!(ok.ok);
    assert_eq!(ok.username, "admin");
    assert!(!ok.csrf_token.is_empty());

    let req = Request::post("/api/login")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"username": "admin", "password": "salah-salah-1"}).to_string(),
        ))
        .unwrap();
    let (status, _, body) = send(&router, req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let err: types::ApiError = parse(body);
    assert_eq!(err.error, "Nama pengguna atau sandi salah.");
}

#[tokio::test]
async fn state_with_valid_and_missing_file_match_dtos() {
    let dir = TempDir::new();
    let router = router(&dir, false);
    let (cookie, _) = login(&router).await;

    let (_, _, body) = send(&router, get("/api/state", &cookie)).await;
    let missing: types::StateView = parse(body);
    assert!(!missing.state_available);
    assert_eq!(missing.state_status, "missing");
    assert!(missing.risk_state.is_none());
    assert!(missing.state_message.is_some());
    assert!(!missing.db_connected);

    RiskState {
        start_equity: 1234.5,
        killed: false,
        account_baseline: Some(5000.0),
        bot_capital: Some(1000.0),
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(dir.0.join("risk_state.toml"))
    .unwrap();
    let (_, _, body) = send(&router, get("/api/state", &cookie)).await;
    let ready: types::StateView = parse(body);
    assert!(ready.state_available);
    assert_eq!(ready.state_status, "ready");
    assert_eq!(ready.mode, "demo");
    assert_eq!(ready.symbol, "BTCUSDT");
    assert_eq!(ready.strategy.ema_fast, 20);
    assert_eq!(ready.risk.max_open_positions, 1);
    let rs = ready.risk_state.expect("risk_state ada");
    assert_eq!(
        (
            rs.start_equity,
            rs.killed,
            rs.account_baseline,
            rs.bot_capital
        ),
        (1234.5, false, Some(5000.0), Some(1000.0))
    );
    assert!(ready.session_expires_at > ready.checked_at);
}

#[tokio::test]
async fn candles_match_dto() {
    let dir = TempDir::new();
    let router = router(&dir, true);
    let (cookie, _) = login(&router).await;
    let (status, _, body) = send(&router, get("/api/candles?limit=30", &cookie)).await;
    assert_eq!(status, StatusCode::OK);
    let view: types::CandlesView = parse(body);
    assert_eq!(view.source, "csv");
    assert_eq!(view.file, "data.csv");
    assert_eq!(view.candles.len(), 30);
    assert_eq!(view.ema_fast.len(), 30);
    assert_eq!(view.ema_slow.len(), 30);
    assert_eq!(view.last_ts, Some(1_700_000_000 + 79 * 3600));
    assert_eq!(view.candles[29].time, 1_700_000_000 + 79 * 3600);
}

#[tokio::test]
async fn kill_and_logout_match_dtos() {
    let dir = TempDir::new();
    let router = router(&dir, false);
    let (cookie, ok) = login(&router).await;
    RiskState {
        start_equity: 900.0,
        killed: false,
        account_baseline: None,
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(dir.0.join("risk_state.toml"))
    .unwrap();

    let (status, _, body) = send(&router, post("/api/kill", &cookie, &ok.csrf_token)).await;
    assert_eq!(status, StatusCode::OK);
    let kill: types::KillOk = parse(body);
    assert!(kill.ok && kill.killed);
    assert_eq!(kill.start_equity, 900.0);
    assert_eq!(kill.account_baseline, None);

    let (status, _, body) = send(&router, post("/api/logout", &cookie, &ok.csrf_token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(parse::<types::LogoutOk>(body).ok);

    let (status, _, body) = send(&router, get("/api/state", &cookie)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        parse::<types::ApiError>(body).error,
        "Autentikasi diperlukan."
    );
}

#[test]
fn db_rows_serialize_into_dtos() {
    let position = bot_db::PositionRow {
        id: 1,
        symbol: "BTCUSDT".into(),
        side: "long".into(),
        qty: 0.01,
        entry_price: 100.0,
        exit_price: Some(110.0),
        stop_price: Some(98.0),
        realized_pnl: Some(0.1),
        fees: 0.02,
        mode: "demo".into(),
        opened_at: 1_700_000_000,
        closed_at: Some(1_700_003_600),
    };
    let open = bot_db::PositionRow {
        exit_price: None,
        stop_price: None,
        realized_pnl: None,
        closed_at: None,
        ..position.clone()
    };
    let items: types::Items<types::Position> =
        parse(json!({ "items": [position.clone(), open.clone()] }));
    assert_eq!(items.items.len(), 2);
    assert_eq!(items.items[0].closed_at, Some(1_700_003_600));
    assert_eq!(items.items[1].exit_price, None);

    let order = bot_db::OrderRow {
        id: 2,
        client_order_id: "cid".into(),
        venue_order_id: None,
        symbol: "BTCUSDT".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: 0.01,
        price: None,
        status: "filled".into(),
        mode: "demo".into(),
        created_at: 1_700_000_000,
        updated_at: 1_700_000_001,
    };
    let orders: types::Items<types::Order> = parse(json!({ "items": [order] }));
    assert_eq!(orders.items[0].client_order_id, "cid");

    let audit = bot_db::AuditRow {
        id: 3,
        at: 1_700_000_000,
        event: "kill_switch".into(),
        source: "bot-web".into(),
        detail: "{}".into(),
    };
    let entries: types::Items<types::AuditEntry> = parse(json!({ "items": [audit] }));
    assert_eq!(entries.items[0].event, "kill_switch");

    let pnl: types::PnlSummary = parse(
        serde_json::to_value(bot_db::PnlSummary {
            realized_pnl: 1.5,
            fees: 0.2,
            closed_positions: 3,
            wins: 2,
            open_positions: 1,
        })
        .unwrap(),
    );
    assert_eq!(
        (pnl.closed_positions, pnl.wins, pnl.open_positions),
        (3, 2, 1)
    );
}
