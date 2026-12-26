use bot_core::config::BotConfig;
use bot_web::{AppState, app};
use std::sync::Arc;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_env_filter("info").init();
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config/bot.toml".into());
    let cfg = BotConfig::from_file(&path)?;
    let mode = cfg.effective_mode(std::env::var("LIVE_TRADING_ENABLED").ok().as_deref())?;
    // Hanya mendengar di localhost. Untuk akses dari luar, pakai VPN seperti Tailscale; jangan buka ke internet.
    let addr = std::env::var("WEB_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("dashboard di http://{addr}");
    axum::serve(
        listener,
        app(AppState {
            config: Arc::new(cfg),
            mode,
        }),
    )
    .await?;
    Ok(())
}
