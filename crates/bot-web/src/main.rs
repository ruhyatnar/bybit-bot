use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bot_core::config::BotConfig;
use bot_web::auth::AuthConfig;
use bot_web::{AppState, app, ensure_secure_cookie_for_bind, resolve_bind_addr_from_env};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config/bot.toml".into());
    let cfg = BotConfig::from_file(&path)?;
    let mode = cfg.effective_mode(std::env::var("LIVE_TRADING_ENABLED").ok().as_deref())?;
    let auth = AuthConfig::from_env()?;
    let addr = resolve_bind_addr_from_env()?;
    let cookie_secure = auth.cookie_secure();
    ensure_secure_cookie_for_bind(addr, cookie_secure).map_err(anyhow::Error::msg)?;

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("dashboard mendengarkan di http://{addr}");
    let mut state = AppState::new(Arc::new(cfg), mode, auth)
        .with_loopback_host_check(addr.ip().is_loopback() && !cookie_secure);
    if let Ok(dir) = std::env::var("WEB_UI_DIR") {
        state = state.with_ui_dir(dir);
    }
    for name in [bot_web::UI_JS_FILE, bot_web::UI_WASM_FILE] {
        if !state.ui_dir.join(name).is_file() {
            tracing::warn!(
                "UI belum dibangun ({name} tidak ada); jalankan scripts/build-web-ui.sh"
            );
        }
    }
    // Database opsional: tanpa DATABASE_URL dashboard tetap jalan. Migrasi tidak dijalankan otomatis.
    if let Some(pool) = bot_db::pool_from_env() {
        // Salinan best-effort state risiko ke DB; file state tetap sumber utama.
        bot_db::spawn_risk_state_sync(
            pool.clone(),
            state.state_path.clone(),
            Duration::from_secs(30),
        );
        state = state.with_db(pool);
    } else {
        tracing::warn!("DATABASE_URL tidak tersedia; dashboard berjalan tanpa database");
    }
    axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("menerima sinyal berhenti, menutup dashboard");
}
