use std::net::SocketAddr;
use std::sync::Arc;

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
    let state = AppState::new(Arc::new(cfg), mode, auth)
        .with_loopback_host_check(addr.ip().is_loopback() && !cookie_secure);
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
