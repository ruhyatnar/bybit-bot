use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use bot_core::config::BotConfig;
use bot_core::risk::{RiskState, lock_state_file_with_timeout};
use bot_web::auth::{AuthConfig, LoginRateLimiter, SESSION_COOKIE_NAME, parse_env_bool};
use bot_web::{AppState, app, ensure_secure_cookie_for_bind, validate_bind_addr};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const TEST_USER: &str = "admin";
const TEST_PASS: &str = "SandiKuat#2026";
static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("bot-web-test-{label}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).expect("buat folder temp tes");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn example_config() -> Arc<BotConfig> {
    Arc::new(BotConfig::from_toml_str(include_str!("../../../config/bot.example.toml")).unwrap())
}

fn make_state(state_path: &Path, cookie_secure: bool) -> AppState {
    let cfg = example_config();
    let mode = cfg.effective_mode(None).unwrap();
    let auth = AuthConfig::from_values(Some(TEST_USER), Some(TEST_PASS), cookie_secure).unwrap();
    AppState::new(cfg, mode, auth).with_state_path(state_path)
}

async fn body_json(res: axum::response::Response) -> Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

fn assert_security_headers(headers: &axum::http::HeaderMap) {
    assert_eq!(
        headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert_eq!(headers.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    assert_eq!(headers.get(header::REFERRER_POLICY).unwrap(), "no-referrer");
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(
        csp,
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
    );
    assert!(!csp.contains("'unsafe-inline'"), "csp={csp}");
    assert!(!csp.contains("'unsafe-eval'"), "csp={csp}");
}

async fn login_and_extract(router: &axum::Router) -> (String, String) {
    let res = router
        .clone()
        .oneshot(
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": TEST_USER, "password": TEST_PASS }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let set_cookie = res
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();
    let payload = body_json(res).await;
    let csrf = payload["csrf_token"].as_str().unwrap().to_string();
    (cookie_pair, csrf)
}

#[tokio::test]
async fn health_endpoint_is_public_and_exact() {
    let dir = TempDir::new("health");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    let res = router
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_security_headers(res.headers());
    assert_eq!(body_json(res).await, json!({ "ok": true }));
}

#[tokio::test]
async fn protected_routes_require_auth() {
    let dir = TempDir::new("protected");
    let router = app(make_state(&dir.join("risk_state.toml"), false));

    let root = router
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert!(
        root.status() == StatusCode::SEE_OTHER || root.status() == StatusCode::FOUND,
        "status={}",
        root.status()
    );
    assert_eq!(root.headers().get(header::LOCATION).unwrap(), "/login");
    assert_security_headers(root.headers());

    for (method, path) in [
        ("GET", "/api/status"),
        ("GET", "/api/state"),
        ("GET", "/api/candles"),
        ("POST", "/api/kill"),
        ("POST", "/api/logout"),
    ] {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
        assert_security_headers(res.headers());
    }
}

const STATIC_ROUTES: [(&str, &str); 9] = [
    ("/static/app.html", "text/html; charset=utf-8"),
    ("/static/boot.js", "application/javascript; charset=utf-8"),
    ("/static/styles.css", "text/css; charset=utf-8"),
    (
        "/static/vendor/lightweight-charts-5.4.0.js",
        "application/javascript; charset=utf-8",
    ),
    (
        "/static/vendor/fira-sans-latin-400-normal.woff2",
        "font/woff2",
    ),
    (
        "/static/vendor/fira-sans-latin-600-normal.woff2",
        "font/woff2",
    ),
    (
        "/static/vendor/LICENSE-lightweight-charts.txt",
        "text/plain; charset=utf-8",
    ),
    (
        "/static/vendor/LICENSE-fira-sans.txt",
        "text/plain; charset=utf-8",
    ),
    ("/login", "text/html; charset=utf-8"),
];

#[tokio::test]
async fn login_page_and_static_assets_are_public_with_security_headers() {
    let dir = TempDir::new("public-static");
    let router = app(make_state(&dir.join("risk_state.toml"), false));

    for (path, content_type) in STATIC_ROUTES {
        let res = get_with_cookie(&router, path, None).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            content_type
        );
        assert_security_headers(res.headers());
        if path != "/login" {
            assert_eq!(
                res.headers().get(header::CACHE_CONTROL).unwrap(),
                "no-cache"
            );
        }
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert!(!bytes.is_empty(), "{path}");
        if path == "/login" {
            let html = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(html.contains("/static/boot.js") && html.contains("boot-status"));
        }
    }
    for gone in [
        "/static/index.html",
        "/static/login.html",
        "/static/login.js",
        "/static/dashboard.js",
        "/static/chart-adapter.js",
    ] {
        let res = get_with_cookie(&router, gone, None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{gone}");
    }
}

#[tokio::test]
async fn login_fails_and_succeeds_with_expected_cookie_flags() {
    let dir = TempDir::new("login");
    let router = app(make_state(&dir.join("risk_state.toml"), false));

    let bad = router
        .clone()
        .oneshot(
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": TEST_USER, "password": "wrong-password" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    assert!(bad.headers().get(header::SET_COOKIE).is_none());

    let wrong_ct = router
        .clone()
        .oneshot(
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("x"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let ok = router
        .oneshot(
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": TEST_USER, "password": TEST_PASS }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let cookie = ok
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.starts_with(&format!("{SESSION_COOKIE_NAME}=")));
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Strict"));
    assert!(cookie.contains("Path=/"));
    assert!(!cookie.contains("Secure"));

    let secure_router = app(make_state(&dir.join("risk_state.toml"), true));
    let secure_ok = secure_router
        .oneshot(
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": TEST_USER, "password": TEST_PASS }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let secure_cookie = secure_ok
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(secure_cookie.contains("; Secure"));
}

#[tokio::test]
async fn login_rate_limits_after_repeated_failures() {
    let dir = TempDir::new("ratelimit");
    let state = make_state(&dir.join("risk_state.toml"), false)
        .with_rate_limiter(LoginRateLimiter::new(3, Duration::from_secs(60), 16));
    let router = app(state);

    for _ in 0..3 {
        let res = router
            .clone()
            .oneshot(
                Request::post("/api/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({ "username": TEST_USER, "password": "wrong-password" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    let blocked = router
        .oneshot(
            Request::post("/api/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "username": TEST_USER, "password": TEST_PASS }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(blocked.headers().get(header::RETRY_AFTER).is_some());
}

#[tokio::test]
async fn status_contract_and_state_for_missing_corrupt_and_valid_file() {
    let dir = TempDir::new("state-view");
    let state_path = dir.join("secret-dir-risk_state.toml");
    let router = app(make_state(&state_path, false));
    let (cookie, _) = login_and_extract(&router).await;

    // Dashboard HTML accessible once authenticated.
    let html = router
        .clone()
        .oneshot(
            Request::get("/")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(html.status(), StatusCode::OK);
    assert_security_headers(html.headers());

    // /api/status preserves original contract.
    let status = router
        .clone()
        .oneshot(
            Request::get("/api/status")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status.status(), StatusCode::OK);
    let sv = body_json(status).await;
    assert_eq!(sv["mode"], "demo");
    assert_eq!(sv["symbol"], "BTCUSDT");
    assert_eq!(sv["timeframe"], "1h");
    assert_eq!(sv["live_trading"], false);

    // Missing state file: honest state_available=false without leaking path.
    let missing_res = router
        .clone()
        .oneshot(
            Request::get("/api/state")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mv = body_json(missing_res).await;
    assert_eq!(mv["state_available"], false);
    assert_eq!(mv["state_status"], "missing");
    assert!(mv["risk_state"].is_null());
    assert!(!mv.to_string().contains("secret-dir-risk_state.toml"));
    assert_eq!(mv["db_connected"], false);

    // Corrupt state file.
    std::fs::write(&state_path, "start_equity = \"rusak\"").unwrap();
    let corrupt_res = router
        .clone()
        .oneshot(
            Request::get("/api/state")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cv = body_json(corrupt_res).await;
    assert_eq!(cv["state_available"], false);
    assert_eq!(cv["state_status"], "corrupt");
    assert!(!cv.to_string().contains("secret-dir-risk_state.toml"));

    // Valid TOML RiskState file.
    let valid = RiskState {
        start_equity: 1234.5,
        killed: false,
        account_baseline: Some(5000.0),
        bot_capital: Some(1000.0),
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    };
    valid.save(&state_path).unwrap();
    let ok_res = router
        .oneshot(
            Request::get("/api/state")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let ov = body_json(ok_res).await;
    assert_eq!(ov["state_available"], true);
    assert_eq!(ov["state_status"], "ready");
    assert_eq!(ov["risk_state"]["start_equity"], 1234.5);
    assert_eq!(ov["risk_state"]["killed"], false);
    assert_eq!(ov["risk_state"]["account_baseline"], 5000.0);
    assert_eq!(ov["risk_state"]["bot_capital"], 1000.0);
}

#[tokio::test]
async fn csrf_and_content_type_enforced_on_kill_and_logout() {
    let dir = TempDir::new("csrf");
    let state_path = dir.join("risk_state.toml");
    let router = app(make_state(&state_path, false));
    let (cookie, _) = login_and_extract(&router).await;

    for path in ["/api/kill", "/api/logout"] {
        let missing_csrf = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_csrf.status(), StatusCode::FORBIDDEN, "{path}");

        let wrong_csrf = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", "bukan-token-valid")
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(wrong_csrf.status(), StatusCode::FORBIDDEN, "{path}");

        let bad_ct = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from("confirm=true"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            bad_ct.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{path}"
        );
    }
}

#[tokio::test]
async fn kill_requires_confirm_true() {
    let dir = TempDir::new("kill-confirm");
    let state_path = dir.join("risk_state.toml");
    RiskState {
        start_equity: 2000.0,
        killed: false,
        account_baseline: None,
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(&state_path)
    .unwrap();
    let router = app(make_state(&state_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    for raw in [r#"{}"#, r#"{"confirm":false}"#, r#"not-json"#] {
        let res = router
            .clone()
            .oneshot(
                Request::post("/api/kill")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &csrf)
                    .body(Body::from(raw))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "body={raw}");
    }
    assert!(!RiskState::load(&state_path).unwrap().unwrap().killed);
}

#[tokio::test]
async fn kill_atomic_preserves_all_fields_and_sets_killed_true() {
    let dir = TempDir::new("kill-atomic");
    let state_path = dir.join("risk_state.toml");
    std::fs::write(
        &state_path,
        "start_equity = 1500.25\nkilled = false\naccount_baseline = 8000.0\ncustom_note = \"keep-me\"\n",
    )
    .unwrap();

    let router = app(make_state(&state_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let res = router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["ok"], true);
    assert_eq!(body["killed"], true);
    assert_eq!(body["start_equity"], 1500.25);
    assert_eq!(body["account_baseline"], 8000.0);

    let parsed = RiskState::load(&state_path).unwrap().unwrap();
    assert!(parsed.killed);
    assert_eq!(parsed.start_equity, 1500.25);
    assert_eq!(parsed.account_baseline, Some(8000.0));

    let raw = std::fs::read_to_string(&state_path).unwrap();
    let table: toml::Table = toml::from_str(&raw).unwrap();
    assert_eq!(table["custom_note"].as_str(), Some("keep-me"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mode file state harus 0600");
    }

    let mut entries: Vec<_> = std::fs::read_dir(&dir.path)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![".risk_state.toml.lock", "risk_state.toml"]);
}

#[tokio::test]
async fn kill_concurrent_requests_serialize_safely() {
    let dir = TempDir::new("kill-race");
    let state_path = dir.join("risk_state.toml");
    RiskState {
        start_equity: 999.0,
        killed: false,
        account_baseline: Some(1500.0),
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(&state_path)
    .unwrap();

    let router = app(make_state(&state_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let mut handles = Vec::new();
    for _ in 0..8 {
        let r = router.clone();
        let c = cookie.clone();
        let t = csrf.clone();
        handles.push(tokio::spawn(async move {
            r.oneshot(
                Request::post("/api/kill")
                    .header(header::COOKIE, &c)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &t)
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
        }));
    }

    for h in handles {
        assert_eq!(h.await.unwrap(), StatusCode::OK);
    }
    let loaded = RiskState::load(&state_path).unwrap().unwrap();
    assert!(loaded.killed);
    assert_eq!(loaded.start_equity, 999.0);
    assert_eq!(loaded.account_baseline, Some(1500.0));
}

#[tokio::test]
async fn kill_creates_state_when_missing_and_fails_safely_when_corrupt_or_symlink() {
    let dir = TempDir::new("kill-errors");
    let missing_path = dir.join("missing.toml");
    let router = app(make_state(&missing_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let res = router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let created = RiskState::load(&missing_path).unwrap().unwrap();
    assert!(created.killed);
    assert_eq!(created.start_equity, 0.0);
    assert!(created.account_baseline.is_none() && created.bot_capital.is_none());
    let raw = std::fs::read_to_string(&missing_path).unwrap();
    assert!(!raw.contains("account_baseline") && !raw.contains("bot_capital"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&missing_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Corrupt file returns 422 and stays untouched.
    let corrupt_path = dir.join("corrupt.toml");
    std::fs::write(&corrupt_path, "not valid toml = [").unwrap();
    let corrupt_router = app(make_state(&corrupt_path, false));
    let (c2, t2) = login_and_extract(&corrupt_router).await;
    let corrupt_res = corrupt_router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &c2)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &t2)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(corrupt_res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        std::fs::read_to_string(&corrupt_path).unwrap(),
        "not valid toml = ["
    );

    #[cfg(unix)]
    {
        let target = dir.join("real.toml");
        RiskState {
            start_equity: 500.0,
            killed: false,
            account_baseline: None,
            bot_capital: None,
            daily_utc_day: None,
            daily_start_equity: None,
            accrued_sell_tax: 0.0,
        }
        .save(&target)
        .unwrap();
        let link = dir.join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let sym_router = app(make_state(&link, false));
        let (c3, t3) = login_and_extract(&sym_router).await;
        let sym_res = sym_router
            .oneshot(
                Request::post("/api/kill")
                    .header(header::COOKIE, &c3)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &t3)
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sym_res.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!RiskState::load(&target).unwrap().unwrap().killed);

        // Dangling symlink, FIFO, dan direktori tetap ditolak tanpa membuat file baru.
        let ghost = dir.join("ghost-target.toml");
        let dangling = dir.join("dangling.toml");
        std::os::unix::fs::symlink(&ghost, &dangling).unwrap();
        let fifo = dir.join("fifo.toml");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let as_dir = dir.join("dir.toml");
        std::fs::create_dir(&as_dir).unwrap();
        for bad in [&dangling, &fifo, &as_dir] {
            let r = app(make_state(bad, false));
            let (c, t) = login_and_extract(&r).await;
            let res = r
                .oneshot(
                    Request::post("/api/kill")
                        .header(header::COOKIE, &c)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("x-csrf-token", &t)
                        .body(Body::from(r#"{"confirm":true}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
        }
        assert!(!ghost.exists());
    }
}

#[tokio::test]
async fn logout_revokes_session_and_clears_cookie() {
    let dir = TempDir::new("logout");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let out = router
        .clone()
        .oneshot(
            Request::post("/api/logout")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(out.status(), StatusCode::OK);
    let set_cookie = out
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(set_cookie.contains("Max-Age=0"));

    let after = router
        .oneshot(
            Request::get("/api/state")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn no_unkill_endpoint_exists() {
    let dir = TempDir::new("no-unkill");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    let (cookie, csrf) = login_and_extract(&router).await;

    for path in ["/api/unkill", "/api/reset-kill", "/api/kill/reset"] {
        let res = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &csrf)
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[test]
fn loopback_validator_rules() {
    assert!(validate_bind_addr("127.0.0.1:8080", false).is_ok());
    assert!(validate_bind_addr("[::1]:8080", false).is_ok());
    assert!(validate_bind_addr("localhost:8080", false).is_ok());

    assert!(validate_bind_addr("0.0.0.0:8080", false).is_err());
    assert!(validate_bind_addr("[::]:8080", false).is_err());
    assert!(validate_bind_addr("192.168.1.10:8080", false).is_err());
    assert!(validate_bind_addr("example.com:8080", false).is_err());

    assert!(validate_bind_addr("0.0.0.0:8080", true).is_ok());
}

#[tokio::test]
async fn loopback_host_check_allows_loopback_and_rejects_rebinding_hosts() {
    let dir = TempDir::new("host-check");
    let state = make_state(&dir.join("risk_state.toml"), false).with_loopback_host_check(true);
    let router = app(state);

    for host in ["127.0.0.1:8080", "localhost:8080", "[::1]:8080"] {
        let res = router
            .clone()
            .oneshot(
                Request::get("/api/health")
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "host={host}");
    }

    for host in [
        "evil.example",
        "127.0.0.1.evil.example",
        "",
        "127.0.0.1:+8080",
        "[::1]:+8080",
    ] {
        let res = router
            .clone()
            .oneshot(
                Request::get("/api/health")
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "host={host}");
    }

    let multi_host = router
        .clone()
        .oneshot(
            Request::get("/api/health")
                .header(header::HOST, "127.0.0.1:8080")
                .header(header::HOST, "evil.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(multi_host.status(), StatusCode::FORBIDDEN);

    let bad_authority = router
        .clone()
        .oneshot(
            Request::get("http://evil.example/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_authority.status(), StatusCode::FORBIDDEN);

    let missing_host = router
        .clone()
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(missing_host.status(), StatusCode::FORBIDDEN);

    let ok_authority = router
        .clone()
        .oneshot(
            Request::get("http://127.0.0.1:8080/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_authority.status(), StatusCode::OK);

    let good_host_bad_authority = router
        .oneshot(
            Request::get("http://evil.example/api/health")
                .header(header::HOST, "127.0.0.1:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(good_host_bad_authority.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn kill_returns_503_when_state_lock_is_held() {
    let dir = TempDir::new("kill-busy");
    let state_path = dir.join("risk_state.toml");
    RiskState {
        start_equity: 1000.0,
        killed: false,
        account_baseline: None,
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(&state_path)
    .unwrap();

    let router = app(make_state(&state_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let lock_guard = lock_state_file_with_timeout(&state_path, Duration::from_secs(1)).unwrap();
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        router.clone().oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        ),
    )
    .await
    .expect("POST /api/kill tidak boleh menggantung melebihi timeout")
    .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!RiskState::load(&state_path).unwrap().unwrap().killed);

    drop(lock_guard);
    let ok_res = tokio::time::timeout(
        Duration::from_secs(5),
        router.oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        ),
    )
    .await
    .expect("POST /api/kill setelah lock dilepas tidak boleh macet")
    .unwrap();
    assert_eq!(ok_res.status(), StatusCode::OK);
    assert!(RiskState::load(&state_path).unwrap().unwrap().killed);
}

#[test]
fn auth_config_fail_closed_on_missing_empty_or_short_password() {
    assert!(AuthConfig::from_values(None, None, false).is_err());
    assert!(AuthConfig::from_values(Some("admin"), Some(""), false).is_err());
    assert!(AuthConfig::from_values(Some("admin"), Some("        "), false).is_err());
    assert!(AuthConfig::from_values(Some("admin"), Some("1234567"), false).is_err());
    assert!(AuthConfig::from_values(Some("  "), Some("12345678"), false).is_err());

    let auth = AuthConfig::from_values(None, Some("12345678"), false).unwrap();
    assert_eq!(auth.username(), "admin");
    assert!(auth.verify("admin", "12345678"));
    assert!(auth.verify(" admin ", "12345678"));
    assert!(!auth.verify("admin", "12345679"));
    assert!(!auth.verify("other", "12345678"));

    assert!(!parse_env_bool("FLAG", None).unwrap());
    assert!(!parse_env_bool("FLAG", Some("")).unwrap());
    assert!(!parse_env_bool("FLAG", Some("false")).unwrap());
    assert!(parse_env_bool("FLAG", Some("true")).unwrap());
    assert!(parse_env_bool("FLAG", Some("TRUE")).is_err());
    assert!(parse_env_bool("FLAG", Some("yes")).is_err());

    assert!(ensure_secure_cookie_for_bind("127.0.0.1:8080".parse().unwrap(), false).is_ok());
    assert!(ensure_secure_cookie_for_bind("0.0.0.0:8080".parse().unwrap(), false).is_err());
    assert!(ensure_secure_cookie_for_bind("0.0.0.0:8080".parse().unwrap(), true).is_ok());
}

#[test]
fn rate_limiter_does_not_evict_active_lockouts() {
    let limiter = LoginRateLimiter::new(2, Duration::from_secs(60), 2);
    limiter.record_failure("attacker-1");
    limiter.record_failure("attacker-1");
    limiter.record_failure("attacker-2");
    limiter.record_failure("attacker-2");
    assert!(limiter.check_blocked("attacker-1").is_some());

    // Banjir kunci baru tidak boleh menghapus lockout aktif.
    for i in 0..10 {
        let k = format!("spoof-{i}");
        assert!(limiter.check_blocked(&k).is_some());
        limiter.record_failure(&k);
    }
    assert!(limiter.check_blocked("attacker-1").is_some());
    assert!(limiter.check_blocked("attacker-2").is_some());
}

#[tokio::test]
async fn state_rejects_invalid_bot_capital_and_fifo() {
    let dir = TempDir::new("invalid-cap-fifo");
    let bad_cap = dir.join("bad_cap.toml");
    std::fs::write(
        &bad_cap,
        "start_equity = 1000.0\nkilled = false\nbot_capital = -5.0\n",
    )
    .unwrap();
    let router = app(make_state(&bad_cap, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let st = router
        .clone()
        .oneshot(
            Request::get("/api/state")
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let sv = body_json(st).await;
    assert_eq!(sv["state_available"], false);
    assert_eq!(sv["state_status"], "corrupt");

    let kill = router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(kill.status(), StatusCode::UNPROCESSABLE_ENTITY);

    #[cfg(unix)]
    {
        use std::ffi::CString;
        let fifo_path = dir.join("state.fifo");
        let c_path = CString::new(fifo_path.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "gagal membuat FIFO uji");

        let fifo_router = app(make_state(&fifo_path, false));
        let (c2, t2) = login_and_extract(&fifo_router).await;
        let res = fifo_router
            .oneshot(
                Request::post("/api/kill")
                    .header(header::COOKIE, &c2)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &t2)
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

/// Semua sumber `.rs` UI, dibaca rekursif saat tes jalan; gagal bila folder atau `types.rs` hilang.
fn ui_sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).expect("folder sumber UI harus ada") {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push((
                    path.display().to_string(),
                    std::fs::read_to_string(&path).unwrap(),
                ));
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bot-web-ui/src");
    let mut out = Vec::new();
    walk(&root, &mut out);
    assert!(!out.is_empty(), "tidak ada .rs di {}", root.display());
    assert!(
        out.iter().any(|(name, _)| name.ends_with("types.rs")),
        "types.rs hilang"
    );
    out
}

#[test]
fn ui_sources_reflect_flatten_behavior() {
    let all: String = ui_sources().into_iter().map(|(_, c)| c).collect();
    assert!(all.contains("Action::Flatten"));
    assert!(all.contains("dalam beberapa detik (cek tiap 5 detik)"));
    assert!(!all.contains("pada bar berikutnya"));
}

#[test]
fn ui_assets_contain_no_em_dash_or_inline_script_or_cdn_or_inner_html() {
    let mut assets = vec![
        (
            "app.html".to_string(),
            include_str!("../static/app.html").to_string(),
        ),
        (
            "boot.js".to_string(),
            include_str!("../static/boot.js").to_string(),
        ),
        (
            "styles.css".to_string(),
            include_str!("../static/styles.css").to_string(),
        ),
    ];
    assets.extend(ui_sources());
    for (name, content) in assets {
        assert!(!content.contains('\u{2014}'), "em dash found in {name}");
        assert!(!content.contains("innerHTML"), "innerHTML found in {name}");
        assert!(!content.contains("outerHTML"), "outerHTML found in {name}");
        assert!(
            !content.contains("inner_html"),
            "inner_html found in {name}"
        );
        assert!(!content.contains("https://cdn"), "CDN URL found in {name}");
        assert!(
            !content.contains("fonts.googleapis.com"),
            "external font in {name}"
        );
        assert!(!content.contains("style=\""), "inline style attr in {name}");
    }
    let html = include_str!("../static/app.html");
    for (i, _) in html.match_indices("<script") {
        let tag = &html[i..i + html[i..].find('>').unwrap()];
        assert!(tag.contains(" src="), "inline script: {tag}");
    }
}

// ---- Endpoint database (tanpa PostgreSQL nyata) ----

const DB_PATHS: [&str; 4] = ["/api/positions", "/api/pnl", "/api/trades", "/api/audit"];

/// Pool lazy ke port yang tidak dipakai: tidak pernah terhubung, tidak boleh panik/hang.
fn dead_pool() -> bot_db::PgPool {
    bot_db::connect_lazy("postgres://bot:x@127.0.0.1:1/bot").expect("pool lazy")
}

async fn get_with_cookie(
    router: &axum::Router,
    path: &str,
    cookie: Option<&str>,
) -> axum::response::Response {
    let mut req = Request::get(path);
    if let Some(c) = cookie {
        req = req.header(header::COOKIE, c);
    }
    router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn db_endpoints_require_auth() {
    let dir = TempDir::new("db-auth");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    for path in DB_PATHS {
        let res = get_with_cookie(&router, path, None).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body_json(res).await["error"], "Autentikasi diperlukan.");
    }
}

#[tokio::test]
async fn db_endpoints_return_503_without_db() {
    let dir = TempDir::new("db-none");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    let (cookie, _csrf) = login_and_extract(&router).await;
    for path in DB_PATHS {
        let res = get_with_cookie(&router, path, Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_security_headers(res.headers());
        assert_eq!(body_json(res).await["error"], "Database tidak tersedia.");
    }
}

#[tokio::test]
async fn db_endpoints_return_503_with_unreachable_db_without_leaking() {
    let dir = TempDir::new("db-dead");
    let router = app(make_state(&dir.join("risk_state.toml"), false).with_db(dead_pool()));
    let (cookie, _csrf) = login_and_extract(&router).await;
    for path in DB_PATHS {
        let res = get_with_cookie(&router, path, Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        let text = body_json(res).await.to_string();
        assert!(
            !text.contains("127.0.0.1") && !text.contains("postgres"),
            "{text}"
        );
        assert!(text.contains("Database tidak tersedia."), "{text}");
    }
}

#[tokio::test]
async fn db_endpoints_validate_query_params_strictly() {
    let dir = TempDir::new("db-params");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    let (cookie, _csrf) = login_and_extract(&router).await;
    for path in [
        "/api/positions?open=maybe",
        "/api/positions?open=1",
        "/api/positions?limit=abc",
        "/api/positions?limit=1&limit=2",
        "/api/positions?bogus=1",
        "/api/trades?open=true",
        "/api/trades?limit=1.5",
        "/api/audit?limit=",
        "/api/pnl?limit=5",
    ] {
        let res = get_with_cookie(&router, path, Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{path}");
    }
    // Parameter valid tetap sampai ke cek database (503, bukan 400).
    let ok = get_with_cookie(&router, "/api/positions?open=true&limit=10", Some(&cookie)).await;
    assert_eq!(ok.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn db_endpoints_are_get_only() {
    let dir = TempDir::new("db-post");
    let router = app(make_state(&dir.join("risk_state.toml"), false));
    let (cookie, csrf) = login_and_extract(&router).await;
    for path in DB_PATHS {
        let res = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, &cookie)
                    .header("x-csrf-token", &csrf)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{path}");
    }
}

#[tokio::test]
async fn state_reports_db_connected_false_without_or_with_dead_db() {
    let dir = TempDir::new("db-state");
    for dead in [false, true] {
        let mut st = make_state(&dir.join("risk_state.toml"), false);
        if dead {
            st = st.with_db(dead_pool());
        }
        let router = app(st);
        let (cookie, _csrf) = login_and_extract(&router).await;
        let res = get_with_cookie(&router, "/api/state", Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(body_json(res).await["db_connected"], false, "dead={dead}");
    }
}

#[tokio::test]
async fn kill_succeeds_even_when_db_is_unreachable() {
    let dir = TempDir::new("db-kill");
    let path = dir.join("risk_state.toml");
    RiskState {
        start_equity: 1000.0,
        killed: false,
        account_baseline: None,
        bot_capital: None,
        daily_utc_day: None,
        daily_start_equity: None,
        accrued_sell_tax: 0.0,
    }
    .save(&path)
    .unwrap();
    let router = app(make_state(&path, false).with_db(dead_pool()));
    let (cookie, csrf) = login_and_extract(&router).await;
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        router.clone().oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header("x-csrf-token", &csrf)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "confirm": true }).to_string()))
                .unwrap(),
        ),
    )
    .await
    .expect("kill tidak boleh menunggu DB")
    .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["killed"], true);
    assert!(RiskState::load(&path).unwrap().unwrap().killed);
}

#[test]
fn ui_sources_wire_api_endpoints() {
    let all: String = ui_sources().into_iter().map(|(_, c)| c).collect();
    for api in [
        "/api/positions",
        "/api/trades",
        "/api/pnl",
        "/api/audit",
        "/api/candles",
        "/api/kill",
        "/api/logout",
        "Database tidak tersedia",
    ] {
        assert!(all.contains(api), "{api}");
    }
}

#[tokio::test]
#[ignore = "butuh PostgreSQL nyata (DATABASE_URL) yang sudah termigrasi; jalankan manual"]
async fn db_endpoints_return_items_with_real_db() {
    let dir = TempDir::new("db-real");
    let pool = bot_db::pool_from_env().expect("DATABASE_URL wajib untuk tes ini");
    let router = app(make_state(&dir.join("risk_state.toml"), false).with_db(pool));
    let (cookie, _csrf) = login_and_extract(&router).await;
    for path in [
        "/api/positions?open=true",
        "/api/trades?limit=5",
        "/api/audit",
    ] {
        let res = get_with_cookie(&router, path, Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert!(body_json(res).await["items"].is_array());
    }
    let res = get_with_cookie(&router, "/api/pnl", Some(&cookie)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(body_json(res).await["realized_pnl"].is_number());
}

// ---- /ui (hasil build WASM) ----

const UI_FILES: [(&str, &str); 2] = [
    ("/ui/bot_web_ui.js", "application/javascript; charset=utf-8"),
    ("/ui/bot_web_ui_bg.wasm", "application/wasm"),
];

fn ui_router(dir: &TempDir, ui_dir: &Path) -> axum::Router {
    app(make_state(&dir.join("risk_state.toml"), false).with_ui_dir(ui_dir))
}

#[tokio::test]
async fn ui_assets_missing_dir_is_404() {
    let dir = TempDir::new("ui-missing");
    let router = ui_router(&dir, &dir.join("tidak-ada"));
    for (path, _) in UI_FILES {
        let res = get_with_cookie(&router, path, None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
        assert_security_headers(res.headers());
        assert_eq!(body_json(res).await["error"], "UI belum dibangun.");
    }
}

#[tokio::test]
async fn ui_assets_are_served_publicly_with_headers() {
    let dir = TempDir::new("ui-ok");
    let ui = dir.join("ui");
    std::fs::create_dir_all(&ui).unwrap();
    std::fs::write(ui.join("bot_web_ui.js"), "export default 1;").unwrap();
    std::fs::write(ui.join("bot_web_ui_bg.wasm"), b"\0asm\x01\0\0\0").unwrap();
    let router = ui_router(&dir, &ui);
    for (path, content_type) in UI_FILES {
        let res = get_with_cookie(&router, path, None).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            content_type
        );
        assert_eq!(
            res.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-cache"
        );
        assert_security_headers(res.headers());
    }
    let wasm = get_with_cookie(&router, "/ui/bot_web_ui_bg.wasm", None).await;
    let bytes = wasm.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"\0asm\x01\0\0\0");
}

#[tokio::test]
async fn ui_assets_reject_oversize_and_other_paths() {
    let dir = TempDir::new("ui-limits");
    let ui = dir.join("ui");
    std::fs::create_dir_all(&ui).unwrap();
    std::fs::write(ui.join("bot_web_ui.js"), "x").unwrap();
    std::fs::File::create(ui.join("bot_web_ui_bg.wasm"))
        .unwrap()
        .set_len(32 * 1024 * 1024 + 1)
        .unwrap();
    std::fs::write(ui.join("other.js"), "x").unwrap();
    std::fs::write(dir.join("Cargo.toml"), "x").unwrap();
    let router = ui_router(&dir, &ui);
    let big = get_with_cookie(&router, "/ui/bot_web_ui_bg.wasm", None).await;
    assert_eq!(big.status(), StatusCode::NOT_FOUND);
    for path in [
        "/ui/other.js",
        "/ui/",
        "/ui",
        "/ui/..%2FCargo.toml",
        "/ui/%2e%2e/bot_web_ui.js",
        "/ui/./bot_web_ui.js",
        "/ui/../Cargo.toml",
    ] {
        let res = get_with_cookie(&router, path, None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

// ---- /api/candles ----

/// Close deterministik tidak linear agar EMA berbeda per titik.
fn write_csv(path: &Path, rows: usize) -> Vec<f64> {
    let mut text = String::from("ts,open,high,low,close,volume\n");
    let mut closes = Vec::new();
    for i in 0..rows {
        let close = 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1;
        closes.push(close);
        text.push_str(&format!(
            "{},{},{},{},{close},{}\n",
            1_700_000_000_000_i64 + i as i64 * 3_600_000,
            close - 0.5,
            close + 1.0,
            close - 1.0,
            10 + i
        ));
    }
    std::fs::write(path, text).unwrap();
    closes
}

fn candles_router(dir: &TempDir, csv: &Path) -> axum::Router {
    app(make_state(&dir.join("risk_state.toml"), false).with_data_path(csv))
}

#[tokio::test]
async fn candles_validate_params_and_auth() {
    let dir = TempDir::new("candles-params");
    let csv = dir.join("data.csv");
    write_csv(&csv, 10);
    let router = candles_router(&dir, &csv);
    let unauth = get_with_cookie(&router, "/api/candles?limit=abc", None).await;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let (cookie, _) = login_and_extract(&router).await;
    for path in [
        "/api/candles?foo=1",
        "/api/candles?open=true",
        "/api/candles?limit=1&limit=2",
        "/api/candles?limit=abc",
        "/api/candles?limit=1.5",
        "/api/candles?limit=",
    ] {
        let res = get_with_cookie(&router, path, Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn candles_unavailable_is_generic_503_without_path_leak() {
    let dir = TempDir::new("candles-503");
    let missing = dir.join("rahasia-hilang.csv");
    let corrupt = dir.join("rahasia-rusak.csv");
    std::fs::write(&corrupt, "ts,open,high,low,close,volume\n1,2,abc,4,5,6\n").unwrap();
    let huge = dir.join("rahasia-besar.csv");
    std::fs::File::create(&huge)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    for csv in [&missing, &corrupt, &huge, &dir.path] {
        let router = candles_router(&dir, csv);
        let (cookie, _) = login_and_extract(&router).await;
        let res = get_with_cookie(&router, "/api/candles", Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{csv:?}");
        assert_security_headers(res.headers());
        let body = body_json(res).await;
        assert_eq!(body, json!({ "error": "Data lilin tidak tersedia." }));
        assert!(!body.to_string().contains("rahasia"));
    }
}

#[tokio::test]
async fn candles_success_limits_and_ema_match_engine() {
    let dir = TempDir::new("candles-ok");
    let csv = dir.join("btc-test.csv");
    let closes = write_csv(&csv, 1200);
    let router = candles_router(&dir, &csv);
    let (cookie, _) = login_and_extract(&router).await;
    let cfg = example_config();
    let (fast, slow) = (cfg.strategy.ema_fast, cfg.strategy.ema_slow);

    let res = get_with_cookie(&router, "/api/candles?limit=5", Some(&cookie)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_security_headers(res.headers());
    let v = body_json(res).await;
    assert_eq!(v["source"], "csv");
    assert_eq!(v["file"], "btc-test.csv");
    assert!(!v.to_string().contains(&dir.path.display().to_string()));
    assert_eq!(v["symbol"], "BTCUSDT");
    assert_eq!(v["timeframe"], "1h");
    assert_eq!(v["ema_fast_period"], fast as u64);
    assert_eq!(v["ema_slow_period"], slow as u64);
    let last_time = 1_700_000_000_i64 + 1199 * 3600;
    assert_eq!(v["last_ts"], last_time);
    let candles = v["candles"].as_array().unwrap();
    assert_eq!(candles.len(), 5);
    assert_eq!(candles[4]["time"], last_time);
    assert_eq!(candles[0]["time"], last_time - 4 * 3600);
    let full_fast = bot_core::indicators::ema(&closes, fast);
    let full_slow = bot_core::indicators::ema(&closes, slow);
    for (key, full) in [("ema_fast", &full_fast), ("ema_slow", &full_slow)] {
        let pts = v[key].as_array().unwrap();
        assert_eq!(pts.len(), 5, "{key}");
        for (k, p) in pts.iter().enumerate() {
            assert_eq!(p["time"], candles[k]["time"]);
            let expected = full[1200 - 5 + k];
            assert!(
                (p["value"].as_f64().unwrap() - expected).abs() < 1e-9,
                "{key}"
            );
        }
    }
    assert!((candles[4]["close"].as_f64().unwrap() - closes[1199]).abs() < 1e-9);

    for (query, len) in [
        ("", 300),
        ("?limit=0", 1),
        ("?limit=-7", 1),
        ("?limit=5000", 1000),
        ("?limit=1000", 1000),
    ] {
        let res = get_with_cookie(&router, &format!("/api/candles{query}"), Some(&cookie)).await;
        assert_eq!(res.status(), StatusCode::OK, "{query}");
        let v = body_json(res).await;
        assert_eq!(v["candles"].as_array().unwrap().len(), len, "{query}");
        assert_eq!(v["ema_fast"].as_array().unwrap().len(), len, "{query}");
    }
}

#[tokio::test]
async fn candles_empty_csv_returns_empty_lists_and_null_last_ts() {
    let dir = TempDir::new("candles-empty");
    let csv = dir.join("kosong.csv");
    std::fs::write(&csv, "ts,open,high,low,close,volume\n").unwrap();
    let router = candles_router(&dir, &csv);
    let (cookie, _) = login_and_extract(&router).await;
    let res = get_with_cookie(&router, "/api/candles", Some(&cookie)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let v = body_json(res).await;
    assert!(v["last_ts"].is_null());
    assert_eq!(v["candles"], json!([]));
}

// ---- Validasi field 2A (daily_utc_day, daily_start_equity, accrued_sell_tax) ----

#[tokio::test]
async fn state_and_kill_preserve_daily_and_sell_tax_fields() {
    let dir = TempDir::new("daily-tax-ok");
    let state_path = dir.join("risk_state.toml");
    std::fs::write(
        &state_path,
        "start_equity = 10000.0\nkilled = false\naccount_baseline = 12000.0\nbot_capital = 5000.0\ndaily_utc_day = 20453\ndaily_start_equity = 9850.5\naccrued_sell_tax = 12.75\ncustom_note = \"preserve-2a\"\n",
    )
    .unwrap();

    let router = app(make_state(&state_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let st = get_with_cookie(&router, "/api/state", Some(&cookie)).await;
    assert_eq!(st.status(), StatusCode::OK);
    let sv = body_json(st).await;
    assert_eq!(sv["state_available"], true);
    assert_eq!(sv["state_status"], "ready");
    assert_eq!(sv["risk_state"]["start_equity"], 10000.0);
    assert_eq!(sv["risk_state"]["killed"], false);
    assert_eq!(sv["risk_state"]["account_baseline"], 12000.0);
    assert_eq!(sv["risk_state"]["bot_capital"], 5000.0);

    let kill = router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(kill.status(), StatusCode::OK);
    let kv = body_json(kill).await;
    assert_eq!(kv["ok"], true);
    assert_eq!(kv["killed"], true);
    assert_eq!(kv["start_equity"], 10000.0);
    assert_eq!(kv["account_baseline"], 12000.0);
    assert_eq!(kv["bot_capital"], 5000.0);

    let loaded = RiskState::load(&state_path).unwrap().unwrap();
    assert!(loaded.killed);
    assert_eq!(loaded.start_equity, 10000.0);
    assert_eq!(loaded.account_baseline, Some(12000.0));
    assert_eq!(loaded.bot_capital, Some(5000.0));
    assert_eq!(loaded.daily_utc_day, Some(20453));
    assert_eq!(loaded.daily_start_equity, Some(9850.5));
    assert_eq!(loaded.accrued_sell_tax, 12.75);

    let raw = std::fs::read_to_string(&state_path).unwrap();
    let table: toml::Table = toml::from_str(&raw).unwrap();
    assert_eq!(table["killed"].as_bool(), Some(true));
    assert_eq!(table["daily_utc_day"].as_integer(), Some(20453));
    assert_eq!(table["daily_start_equity"].as_float(), Some(9850.5));
    assert_eq!(table["accrued_sell_tax"].as_float(), Some(12.75));
    assert_eq!(table["custom_note"].as_str(), Some("preserve-2a"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mode file state harus 0600");
    }

    let mut entries: Vec<_> = std::fs::read_dir(&dir.path)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![".risk_state.toml.lock", "risk_state.toml"]);

    // Batas bawah sah: daily_utc_day = 0 dan accrued_sell_tax = 0.0.
    let zero_path = dir.join("zero_bounds.toml");
    std::fs::write(
        &zero_path,
        "start_equity = 100.0\nkilled = false\ndaily_utc_day = 0\ndaily_start_equity = 0.01\naccrued_sell_tax = 0.0\n",
    )
    .unwrap();
    let zero_router = app(make_state(&zero_path, false));
    let (zc, zt) = login_and_extract(&zero_router).await;
    let zst = body_json(get_with_cookie(&zero_router, "/api/state", Some(&zc)).await).await;
    assert_eq!(zst["state_available"], true);
    assert_eq!(zst["state_status"], "ready");
    let zkill = zero_router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &zc)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &zt)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(zkill.status(), StatusCode::OK);
    let zraw = std::fs::read_to_string(&zero_path).unwrap();
    let ztable: toml::Table = toml::from_str(&zraw).unwrap();
    assert_eq!(ztable["killed"].as_bool(), Some(true));
    assert_eq!(ztable["daily_utc_day"].as_integer(), Some(0));
    assert_eq!(ztable["daily_start_equity"].as_float(), Some(0.01));
    assert_eq!(ztable["accrued_sell_tax"].as_float(), Some(0.0));

    // Symlink ke file valid berfield harian/pajak tetap ditolak tanpa mengubah target.
    #[cfg(unix)]
    {
        let target = dir.join("sym_target.toml");
        std::fs::write(
            &target,
            "start_equity = 5000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = 4900.0\naccrued_sell_tax = 3.5\n",
        )
        .unwrap();
        let link = dir.join("sym_link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let sym_router = app(make_state(&link, false));
        let (sc, st_tok) = login_and_extract(&sym_router).await;
        let sst = body_json(get_with_cookie(&sym_router, "/api/state", Some(&sc)).await).await;
        assert_eq!(sst["state_available"], false);
        assert_eq!(sst["state_status"], "unsafe");
        let skill = sym_router
            .oneshot(
                Request::post("/api/kill")
                    .header(header::COOKIE, &sc)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &st_tok)
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(skill.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!RiskState::load(&target).unwrap().unwrap().killed);
    }
}

#[tokio::test]
async fn state_and_kill_reject_invalid_daily_and_sell_tax_fields() {
    let dir = TempDir::new("daily-tax-invalid");
    let cases = [
        (
            "day_without_equity",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\n",
        ),
        (
            "equity_without_day",
            "start_equity = 1000.0\nkilled = false\ndaily_start_equity = 1000.0\n",
        ),
        (
            "day_equity_zero",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = 0.0\n",
        ),
        (
            "day_equity_neg_zero",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = -0.0\n",
        ),
        (
            "day_equity_negative",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = -100.0\n",
        ),
        (
            "day_equity_nan",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = nan\n",
        ),
        (
            "day_equity_inf",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = inf\n",
        ),
        (
            "day_equity_neg_inf",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = 20453\ndaily_start_equity = -inf\n",
        ),
        (
            "tax_negative",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = -0.01\n",
        ),
        (
            "tax_nan",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = nan\n",
        ),
        (
            "tax_inf",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = inf\n",
        ),
        (
            "tax_neg_inf",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = -inf\n",
        ),
        (
            "day_negative",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = -1\ndaily_start_equity = 1000.0\n",
        ),
        (
            "day_wrong_type",
            "start_equity = 1000.0\nkilled = false\ndaily_utc_day = \"20453\"\ndaily_start_equity = 1000.0\n",
        ),
        (
            "tax_wrong_type",
            "start_equity = 1000.0\nkilled = false\naccrued_sell_tax = \"12.5\"\n",
        ),
    ];

    for (label, content) in cases {
        let filename = format!("secret-{label}.toml");
        let path = dir.join(&filename);
        std::fs::write(&path, content).unwrap();

        let router = app(make_state(&path, false));
        let (cookie, csrf) = login_and_extract(&router).await;

        let st = get_with_cookie(&router, "/api/state", Some(&cookie)).await;
        assert_eq!(st.status(), StatusCode::OK, "{label}");
        let sv = body_json(st).await;
        assert_eq!(sv["state_available"], false, "{label}");
        assert_eq!(sv["state_status"], "corrupt", "{label}");
        assert!(sv["risk_state"].is_null(), "{label}");
        assert!(!sv.to_string().contains(&filename), "{label}");

        // Kontrak eksisting bot-web: file korup/tidak valid membalas 422 UNPROCESSABLE_ENTITY.
        let kill = router
            .oneshot(
                Request::post("/api/kill")
                    .header(header::COOKIE, &cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-csrf-token", &csrf)
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(kill.status(), StatusCode::UNPROCESSABLE_ENTITY, "{label}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            content,
            "file state tidak boleh berubah untuk kasus {label}"
        );
    }
}

#[tokio::test]
async fn legacy_state_file_without_daily_or_tax_loads_and_kills_cleanly() {
    let dir = TempDir::new("legacy-state");
    let state_path = dir.join("risk_state.toml");
    std::fs::write(&state_path, "start_equity = 2500.5\nkilled = false\n").unwrap();

    let router = app(make_state(&state_path, false));
    let (cookie, csrf) = login_and_extract(&router).await;

    let st = get_with_cookie(&router, "/api/state", Some(&cookie)).await;
    assert_eq!(st.status(), StatusCode::OK);
    let sv = body_json(st).await;
    assert_eq!(sv["state_available"], true);
    assert_eq!(sv["state_status"], "ready");
    assert_eq!(sv["risk_state"]["start_equity"], 2500.5);
    assert_eq!(sv["risk_state"]["killed"], false);
    assert!(sv["risk_state"]["account_baseline"].is_null());
    assert!(sv["risk_state"]["bot_capital"].is_null());

    let kill = router
        .oneshot(
            Request::post("/api/kill")
                .header(header::COOKIE, &cookie)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", &csrf)
                .body(Body::from(r#"{"confirm":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(kill.status(), StatusCode::OK);
    let kv = body_json(kill).await;
    assert_eq!(kv["ok"], true);
    assert_eq!(kv["killed"], true);
    assert_eq!(kv["start_equity"], 2500.5);

    let loaded = RiskState::load(&state_path).unwrap().unwrap();
    assert!(loaded.killed);
    assert_eq!(loaded.start_equity, 2500.5);
    assert!(loaded.account_baseline.is_none());
    assert!(loaded.bot_capital.is_none());
    assert!(loaded.daily_utc_day.is_none());
    assert!(loaded.daily_start_equity.is_none());
    assert_eq!(loaded.accrued_sell_tax, 0.0);

    let raw = std::fs::read_to_string(&state_path).unwrap();
    let table: toml::Table = toml::from_str(&raw).unwrap();
    assert_eq!(table.len(), 2);
    assert_eq!(table["start_equity"].as_float(), Some(2500.5));
    assert_eq!(table["killed"].as_bool(), Some(true));
}
