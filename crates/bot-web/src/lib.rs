//! Backend dashboard. Fase 2 menambah frontend Leptos, data live lewat WebSocket, dan login.
use axum::{Json, Router, extract::State, response::Html, routing::get};
use bot_core::config::{BotConfig, Mode};
use serde::Serialize;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<BotConfig>,
    pub mode: Mode,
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

pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/health", get(|| async { Json(Health { ok: true }) }))
        .route("/api/status", get(status))
        .with_state(state)
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn status(State(s): State<AppState>) -> Json<Status> {
    Json(Status {
        mode: format!("{:?}", s.mode).to_lowercase(),
        symbol: s.config.symbol.clone(),
        timeframe: s.config.timeframe.clone(),
        live_trading: s.mode == Mode::Live,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state() -> AppState {
        let cfg =
            BotConfig::from_toml_str(include_str!("../../../config/bot.example.toml")).unwrap();
        AppState {
            mode: cfg.effective_mode(None).unwrap(),
            config: Arc::new(cfg),
        }
    }

    #[tokio::test]
    async fn health_ok() {
        let res = app(state())
            .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn status_reports_demo_and_not_live() {
        let res = app(state())
            .oneshot(Request::get("/api/status").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["mode"], "demo");
        assert_eq!(v["live_trading"], false);
        assert_eq!(v["symbol"], "BTCUSDT");
    }
}
