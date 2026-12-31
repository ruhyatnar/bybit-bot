//! Backend dashboard Fase 2 berbasis Axum 0.8.9 dengan autentikasi fail-closed,
//! CSRF per sesi, rate limit login, dan kill switch atomik dua langkah.
//! Frontend Leptos (CSR, WASM) dibangun terpisah oleh `scripts/build-web-ui.sh`; server hanya
//! menyajikan shell statis dan dua berkas hasil build dari `ui_dir`.
pub mod auth;
mod candles;
mod db_api;
pub mod state_file;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use bot_core::config::{BotConfig, Mode};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tokio::sync::Mutex;

use crate::auth::{
    AuthConfig, AuthConfigError, LoginRateLimiter, SessionInfo, SessionStore,
    extract_session_token, parse_env_bool,
};
use crate::state_file::{KillError, RiskStateDto, activate_kill_switch, read_risk_state};

pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
const MAX_BODY_BYTES: usize = 8 * 1024;
const MAX_UI_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_UI_DIR: &str = "target/bot-web-ui";
/// Satu-satunya nama berkas hasil build yang pernah dibuka dari `ui_dir`.
pub const UI_JS_FILE: &str = "bot_web_ui.js";
pub const UI_WASM_FILE: &str = "bot_web_ui_bg.wasm";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Batas ping DB di /api/state; lewat batas dianggap DB tidak tersedia.
const DB_PING_TIMEOUT: Duration = Duration::from_millis(500);

/// Hasil `check` true hanya bila selesai sebelum `limit`.
async fn within(limit: Duration, check: impl std::future::Future<Output = bool>) -> bool {
    tokio::time::timeout(limit, check).await.unwrap_or(false)
}
/// 'wasm-unsafe-eval' hanya untuk mengompilasi WebAssembly; tidak mengizinkan eval JavaScript.
const CSP_POLICY: &str = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<BotConfig>,
    pub mode: Mode,
    pub auth: AuthConfig,
    pub sessions: SessionStore,
    pub rate_limiter: LoginRateLimiter,
    pub state_file_lock: Arc<Mutex<()>>,
    pub state_path: PathBuf,
    /// CSV sumber lilin untuk /api/candles.
    pub data_path: PathBuf,
    /// Folder hasil `scripts/build-web-ui.sh`.
    pub ui_dir: PathBuf,
    pub enforce_loopback_host: bool,
    /// Pool PostgreSQL opsional; `None` berarti dashboard berjalan tanpa database.
    pub db: Option<bot_db::PgPool>,
}

impl AppState {
    pub fn new(config: Arc<BotConfig>, mode: Mode, auth: AuthConfig) -> Self {
        let state_path = PathBuf::from(&config.strategy.state_path);
        let data_path = PathBuf::from(&config.strategy.data_path);
        Self {
            config,
            mode,
            auth,
            sessions: SessionStore::default(),
            rate_limiter: LoginRateLimiter::default(),
            state_file_lock: Arc::new(Mutex::new(())),
            state_path,
            data_path,
            ui_dir: PathBuf::from(DEFAULT_UI_DIR),
            enforce_loopback_host: false,
            db: None,
        }
    }

    pub fn with_db(mut self, pool: bot_db::PgPool) -> Self {
        self.db = Some(pool);
        self
    }

    pub fn with_state_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_path = path.into();
        self
    }

    pub fn with_data_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.data_path = path.into();
        self
    }

    pub fn with_ui_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.ui_dir = path.into();
        self
    }

    pub fn with_rate_limiter(mut self, limiter: LoginRateLimiter) -> Self {
        self.rate_limiter = limiter;
        self
    }

    /// Tolak header `Host` non-loopback untuk meredam serangan DNS rebinding saat HTTP lokal.
    pub fn with_loopback_host_check(mut self, enabled: bool) -> Self {
        self.enforce_loopback_host = enabled;
        self
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BindAddrError {
    #[error("alamat bind '{0}' tidak valid; gunakan format host:port seperti 127.0.0.1:8080")]
    InvalidFormat(String),
    #[error(
        "alamat bind non-loopback '{0}' ditolak; gunakan 127.0.0.1, [::1], atau localhost (atau set WEB_ALLOW_NON_LOOPBACK=true)"
    )]
    NonLoopbackRejected(String),
    #[error(transparent)]
    InvalidEnvBool(#[from] AuthConfigError),
}

/// Validasi host wajib loopback kecuali `allow_non_loopback == true`.
pub fn validate_bind_addr(
    addr: &str,
    allow_non_loopback: bool,
) -> Result<SocketAddr, BindAddrError> {
    let trimmed = addr.trim();
    if let Ok(socket_addr) = trimmed.parse::<SocketAddr>() {
        if !allow_non_loopback && !socket_addr.ip().is_loopback() {
            return Err(BindAddrError::NonLoopbackRejected(trimmed.to_string()));
        }
        return Ok(socket_addr);
    }

    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && host.eq_ignore_ascii_case("localhost")
    {
        let port: u16 = port_str
            .parse()
            .map_err(|_| BindAddrError::InvalidFormat(trimmed.to_string()))?;
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }

    if trimmed.contains(':') && !allow_non_loopback {
        return Err(BindAddrError::NonLoopbackRejected(trimmed.to_string()));
    }
    Err(BindAddrError::InvalidFormat(trimmed.to_string()))
}

pub fn resolve_bind_addr_from_env() -> Result<SocketAddr, BindAddrError> {
    let addr = std::env::var("WEB_ADDR").unwrap_or_else(|_| DEFAULT_BIND_ADDR.to_string());
    let allow_raw = std::env::var("WEB_ALLOW_NON_LOOPBACK").ok();
    let allow_non_loopback = parse_env_bool("WEB_ALLOW_NON_LOOPBACK", allow_raw.as_deref())?;
    validate_bind_addr(&addr, allow_non_loopback)
}

/// Pastikan bind non-loopback selalu disertai cookie `Secure`.
pub fn ensure_secure_cookie_for_bind(
    addr: SocketAddr,
    cookie_secure: bool,
) -> Result<(), &'static str> {
    if !addr.ip().is_loopback() && !cookie_secure {
        return Err(
            "WEB_COOKIE_SECURE=true wajib diisi saat dashboard di-bind ke alamat non-loopback",
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct Health {
    ok: bool,
}

#[derive(Serialize)]
struct Status {
    mode: String,
    symbol: String,
    timeframe: String,
    live_trading: bool,
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Serialize)]
struct LoginResponse {
    ok: bool,
    username: String,
    csrf_token: String,
}

#[derive(Deserialize)]
struct KillRequest {
    confirm: bool,
}

#[derive(Serialize)]
struct KillResponse {
    ok: bool,
    killed: bool,
    start_equity: f64,
    account_baseline: Option<f64>,
    bot_capital: Option<f64>,
}

#[derive(Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Serialize)]
struct RiskConfigDto {
    risk_per_trade: f64,
    max_daily_loss: f64,
    max_total_drawdown: f64,
    max_open_positions: u32,
    fee_rate: f64,
}

#[derive(Serialize)]
struct StrategySummaryDto {
    ema_fast: usize,
    ema_slow: usize,
    stop_loss_pct: f64,
    max_data_age_intervals: u64,
}

#[derive(Serialize)]
struct StateResponse {
    username: String,
    csrf_token: String,
    session_expires_at: i64,
    checked_at: i64,
    mode: String,
    symbol: String,
    timeframe: String,
    live_trading: bool,
    bot_capital: Option<f64>,
    risk: RiskConfigDto,
    strategy: StrategySummaryDto,
    state_available: bool,
    state_status: &'static str,
    state_message: Option<&'static str>,
    risk_state: Option<RiskStateDto>,
    db_connected: bool,
}

pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(|| async { Json(Health { ok: true }) }))
        .route("/login", get(app_page))
        .route("/api/login", post(login_handler))
        .route("/static/app.html", get(app_page))
        .route("/static/boot.js", get(boot_js))
        .route("/static/styles.css", get(styles_css))
        .route("/static/vendor/lightweight-charts-5.4.0.js", get(charts_js))
        .route(
            "/static/vendor/fira-sans-latin-400-normal.woff2",
            get(font_400),
        )
        .route(
            "/static/vendor/fira-sans-latin-600-normal.woff2",
            get(font_600),
        )
        .route(
            "/static/vendor/LICENSE-lightweight-charts.txt",
            get(license_charts),
        )
        .route("/static/vendor/LICENSE-fira-sans.txt", get(license_fira))
        .route("/ui/bot_web_ui.js", get(ui_js))
        .route("/ui/bot_web_ui_bg.wasm", get(ui_wasm))
        .route("/", get(index))
        .route("/api/status", get(status_handler))
        .route("/api/state", get(state_handler))
        .route("/api/positions", get(db_api::positions_handler))
        .route("/api/pnl", get(db_api::pnl_handler))
        .route("/api/trades", get(db_api::trades_handler))
        .route("/api/audit", get(db_api::audit_handler))
        .route("/api/candles", get(candles::candles_handler))
        .route("/api/kill", post(kill_handler))
        .route("/api/logout", post(logout_handler))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            validate_loopback_host,
        ))
        .layer(middleware::from_fn(request_timeout))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

async fn validate_loopback_host(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if state.enforce_loopback_host {
        let mut hosts = req.headers().get_all(header::HOST).iter();
        let has_host = match hosts.next() {
            Some(raw_host) => {
                if hosts.next().is_some() {
                    return api_error(StatusCode::FORBIDDEN, "Header Host tidak valid.");
                }
                let Ok(host) = raw_host.to_str() else {
                    return api_error(StatusCode::FORBIDDEN, "Header Host tidak valid.");
                };
                if !is_loopback_host_header(host) {
                    return api_error(StatusCode::FORBIDDEN, "Header Host tidak diizinkan.");
                }
                true
            }
            None => false,
        };
        let has_authority = match req.uri().authority() {
            Some(authority) => {
                if !is_loopback_host_header(authority.as_str()) {
                    return api_error(StatusCode::FORBIDDEN, "Header Host tidak diizinkan.");
                }
                true
            }
            None => false,
        };
        if !has_host && !has_authority {
            return api_error(StatusCode::FORBIDDEN, "Header Host wajib diisi.");
        }
    }
    next.run(req).await
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

fn is_loopback_host_header(raw: &str) -> bool {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ip, tail)) = rest.split_once(']') else {
            return false;
        };
        let port_ok = tail.is_empty() || tail.strip_prefix(':').is_some_and(is_valid_port);
        return ip == "::1" && port_ok;
    }
    let (host, port_ok) = match trimmed.split_once(':') {
        Some((h, p)) => (h, is_valid_port(p)),
        None => (trimmed, true),
    };
    port_ok && (host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1")
}

async fn request_timeout(req: Request, next: Next) -> Response {
    match tokio::time::timeout(REQUEST_TIMEOUT, next.run(req)).await {
        Ok(res) => res,
        Err(_) => api_error(
            StatusCode::REQUEST_TIMEOUT,
            "Waktu permintaan melebihi batas.",
        ),
    }
}

async fn security_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let is_static = path.starts_with("/static/") || path.starts_with("/ui/");
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP_POLICY),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if is_static {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    } else {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

async fn app_page() -> Response {
    asset_response(
        "text/html; charset=utf-8",
        include_str!("../static/app.html"),
    )
}

async fn boot_js() -> Response {
    asset_response(
        "application/javascript; charset=utf-8",
        include_str!("../static/boot.js"),
    )
}

async fn styles_css() -> Response {
    asset_response(
        "text/css; charset=utf-8",
        include_str!("../static/styles.css"),
    )
}

async fn charts_js() -> Response {
    asset_response(
        "application/javascript; charset=utf-8",
        include_str!("../static/vendor/lightweight-charts-5.4.0.js"),
    )
}

async fn font_400() -> Response {
    asset_response(
        "font/woff2",
        include_bytes!("../static/vendor/fira-sans-latin-400-normal.woff2"),
    )
}

async fn font_600() -> Response {
    asset_response(
        "font/woff2",
        include_bytes!("../static/vendor/fira-sans-latin-600-normal.woff2"),
    )
}

async fn license_charts() -> Response {
    asset_response(
        "text/plain; charset=utf-8",
        include_str!("../static/vendor/LICENSE-lightweight-charts.txt"),
    )
}

async fn license_fira() -> Response {
    asset_response(
        "text/plain; charset=utf-8",
        include_str!("../static/vendor/LICENSE-fira-sans.txt"),
    )
}

async fn ui_js(State(s): State<AppState>) -> Response {
    ui_file(&s, UI_JS_FILE, "application/javascript; charset=utf-8").await
}

async fn ui_wasm(State(s): State<AppState>) -> Response {
    ui_file(&s, UI_WASM_FILE, "application/wasm").await
}

/// Hanya nama tetap di bawah `ui_dir` yang dibuka (tanpa path dari klien).
async fn ui_file(s: &AppState, name: &'static str, content_type: &'static str) -> Response {
    let path = s.ui_dir.join(name);
    let read = tokio::task::spawn_blocking(move || read_ui_file(&path)).await;
    match read {
        Ok(Some(bytes)) => asset_response(content_type, bytes),
        _ => api_error(StatusCode::NOT_FOUND, "UI belum dibangun."),
    }
}

fn read_ui_file(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_UI_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_UI_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_UI_FILE_BYTES).then_some(bytes)
}

fn asset_response(content_type: &'static str, body: impl IntoResponse) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
        body,
    )
        .into_response()
}

async fn index(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if authenticated_session(&s, &headers).is_none() {
        return Redirect::to("/login").into_response();
    }
    app_page().await
}

async fn status_handler(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if authenticated_session(&s, &headers).is_none() {
        return api_error(StatusCode::UNAUTHORIZED, "Autentikasi diperlukan.");
    }
    Json(Status {
        mode: s.mode.as_str().to_string(),
        symbol: s.config.symbol.clone(),
        timeframe: s.config.timeframe.clone(),
        live_trading: s.mode == Mode::Live,
    })
    .into_response()
}

async fn state_handler(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let Some((_token, session)) = authenticated_session(&s, &headers) else {
        return api_error(StatusCode::UNAUTHORIZED, "Autentikasi diperlukan.");
    };

    let state_path = s.state_path.clone();
    let view = tokio::task::spawn_blocking(move || read_risk_state(&state_path))
        .await
        .unwrap_or(state_file::RiskStateView {
            state_available: false,
            state_status: "unreadable",
            state_message: Some("File state risiko tidak dapat dibaca."),
            risk_state: None,
        });

    let db_connected = match &s.db {
        Some(pool) => within(DB_PING_TIMEOUT, bot_db::ping(pool)).await,
        None => false,
    };

    let cfg = &s.config;
    Json(StateResponse {
        username: session.username,
        csrf_token: session.csrf_token,
        session_expires_at: session.expires_at_unix,
        checked_at: OffsetDateTime::now_utc().unix_timestamp(),
        mode: s.mode.as_str().to_string(),
        symbol: cfg.symbol.clone(),
        timeframe: cfg.timeframe.clone(),
        live_trading: s.mode == Mode::Live,
        bot_capital: cfg.strategy.bot_capital,
        risk: RiskConfigDto {
            risk_per_trade: cfg.risk.risk_per_trade,
            max_daily_loss: cfg.risk.max_daily_loss,
            max_total_drawdown: cfg.risk.max_total_drawdown,
            max_open_positions: cfg.risk.max_open_positions,
            fee_rate: cfg.risk.fee_rate,
        },
        strategy: StrategySummaryDto {
            ema_fast: cfg.strategy.ema_fast,
            ema_slow: cfg.strategy.ema_slow,
            stop_loss_pct: cfg.strategy.stop_loss_pct,
            max_data_age_intervals: cfg.strategy.max_data_age_intervals,
        },
        state_available: view.state_available,
        state_status: view.state_status,
        state_message: view.state_message,
        risk_state: view.risk_state,
        db_connected,
    })
    .into_response()
}

async fn login_handler(State(s): State<AppState>, req: Request) -> Response {
    let client_key = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "local".to_string());

    if let Some(retry_after) = s.rate_limiter.check_blocked(&client_key) {
        let mut res = api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Terlalu banyak percobaan login gagal. Coba lagi nanti.",
        );
        if let Ok(val) = HeaderValue::from_str(&retry_after.to_string()) {
            res.headers_mut().insert(header::RETRY_AFTER, val);
        }
        return res;
    }

    if !is_json_content_type(req.headers()) {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type wajib application/json.",
        );
    }

    let bytes = match axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(StatusCode::BAD_REQUEST, "Body permintaan tidak valid.");
        }
    };
    let payload: LoginRequest = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(_) => {
            return api_error(StatusCode::BAD_REQUEST, "Format JSON login tidak valid.");
        }
    };

    if !s.auth.verify(&payload.username, &payload.password) {
        s.rate_limiter.record_failure(&client_key);
        return api_error(StatusCode::UNAUTHORIZED, "Nama pengguna atau sandi salah.");
    }

    s.rate_limiter.reset(&client_key);
    let created = match s.sessions.create(s.auth.username()) {
        Ok(c) => c,
        Err(_) => {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Gagal membuat sesi autentikasi.",
            );
        }
    };

    let mut res = Json(LoginResponse {
        ok: true,
        username: created.info.username,
        csrf_token: created.info.csrf_token,
    })
    .into_response();
    if let Ok(cookie) = HeaderValue::from_str(&s.auth.session_cookie_header(&created.token)) {
        res.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    res
}

async fn kill_handler(State(s): State<AppState>, req: Request) -> Response {
    let Some((_token, session)) = authenticated_session(&s, req.headers()) else {
        return api_error(StatusCode::UNAUTHORIZED, "Autentikasi diperlukan.");
    };
    if !is_json_content_type(req.headers()) {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type wajib application/json.",
        );
    }
    if !verify_csrf_header(req.headers(), &session) {
        return api_error(StatusCode::FORBIDDEN, "Token CSRF tidak valid atau hilang.");
    }

    let bytes = match axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(StatusCode::BAD_REQUEST, "Body permintaan tidak valid.");
        }
    };
    let payload: KillRequest = match serde_json::from_slice(&bytes) {
        Ok(p) => p,
        Err(_) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "Konfirmasi eksplisit {\"confirm\":true} wajib dikirim.",
            );
        }
    };
    if !payload.confirm {
        return api_error(
            StatusCode::BAD_REQUEST,
            "Konfirmasi eksplisit {\"confirm\":true} wajib dikirim.",
        );
    }

    let _guard = s.state_file_lock.lock().await;
    let state_path = s.state_path.clone();
    let result = tokio::task::spawn_blocking(move || activate_kill_switch(&state_path))
        .await
        .unwrap_or(Err(KillError::Io));

    drop(_guard);

    if result.is_ok()
        && let Some(pool) = s.db.clone()
    {
        db_api::spawn_kill_audit(
            pool,
            session.username.clone(),
            OffsetDateTime::now_utc().unix_timestamp(),
        );
    }

    match result {
        Ok(updated) => Json(KillResponse {
            ok: true,
            killed: updated.killed,
            start_equity: updated.start_equity,
            account_baseline: updated.account_baseline,
            bot_capital: updated.bot_capital,
        })
        .into_response(),
        Err(err @ KillError::Missing) => api_error(StatusCode::CONFLICT, err.safe_message()),
        Err(err @ (KillError::Unsafe | KillError::Corrupt)) => {
            api_error(StatusCode::UNPROCESSABLE_ENTITY, err.safe_message())
        }
        Err(err @ KillError::Busy) => {
            api_error(StatusCode::SERVICE_UNAVAILABLE, err.safe_message())
        }
        Err(err @ KillError::Io) => {
            api_error(StatusCode::INTERNAL_SERVER_ERROR, err.safe_message())
        }
    }
}

async fn logout_handler(State(s): State<AppState>, headers: HeaderMap) -> Response {
    let Some((token, session)) = authenticated_session(&s, &headers) else {
        return api_error(StatusCode::UNAUTHORIZED, "Autentikasi diperlukan.");
    };
    if !is_json_content_type(&headers) {
        return api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type wajib application/json.",
        );
    }
    if !verify_csrf_header(&headers, &session) {
        return api_error(StatusCode::FORBIDDEN, "Token CSRF tidak valid atau hilang.");
    }

    s.sessions.remove(&token);
    let mut res = Json(OkResponse { ok: true }).into_response();
    if let Ok(cookie) = HeaderValue::from_str(&s.auth.clear_session_cookie_header()) {
        res.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    res
}

fn authenticated_session(state: &AppState, headers: &HeaderMap) -> Option<(String, SessionInfo)> {
    let cookie_header = headers.get(header::COOKIE).and_then(|v| v.to_str().ok());
    let token = extract_session_token(cookie_header)?;
    let info = state.sessions.get(&token)?;
    Some((token, info))
}

fn verify_csrf_header(headers: &HeaderMap, session: &SessionInfo) -> bool {
    headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|provided| session.verify_csrf(provided))
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(raw) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let media_type = raw.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

fn api_error(status: StatusCode, error: &'static str) -> Response {
    (status, Json(ErrorBody { error })).into_response()
}

#[cfg(test)]
mod within_tests {
    use super::*;

    #[tokio::test]
    async fn within_treats_timeout_as_failure() {
        assert!(within(Duration::from_millis(200), async { true }).await);
        assert!(!within(Duration::from_millis(200), async { false }).await);
        let slow = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            true
        };
        assert!(!within(Duration::from_millis(20), slow).await);
    }
}
