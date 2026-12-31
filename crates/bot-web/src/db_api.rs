//! Endpoint baca-saja dari PostgreSQL: posisi, PnL, log trade, dan audit.
//! Semua wajib login. Tanpa database atau saat query gagal, jawabannya 503 generik
//! (detail error hanya ke log, tidak pernah ke klien).

use std::future::Future;
use std::time::Duration;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::{AppState, api_error, authenticated_session};

const DB_QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const DB_UNAVAILABLE: &str = "Database tidak tersedia.";

#[derive(Serialize)]
struct Items<T> {
    items: Vec<T>,
}

#[derive(Debug, PartialEq)]
struct Params {
    limit: Option<i64>,
    open: Option<bool>,
}

/// Parse query string secara ketat: hanya kunci yang diizinkan, tanpa duplikat,
/// `limit` bilangan bulat dan `open` tepat `true`/`false`.
fn parse_params(uri: &Uri, allow_open: bool) -> Result<Params, &'static str> {
    let mut out = Params {
        limit: None,
        open: None,
    };
    let Some(query) = uri.query() else {
        return Ok(out);
    };
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or("Parameter query tidak valid.")?;
        match key {
            "limit" if out.limit.is_none() => {
                out.limit = Some(
                    value
                        .parse::<i64>()
                        .map_err(|_| "Parameter limit tidak valid.")?,
                );
            }
            "open" if allow_open && out.open.is_none() => {
                out.open = Some(match value {
                    "true" => true,
                    "false" => false,
                    _ => return Err("Parameter open harus true atau false."),
                });
            }
            _ => return Err("Parameter query tidak dikenal atau duplikat."),
        }
    }
    Ok(out)
}

/// Untuk endpoint lain yang hanya menerima `limit` (sekali, bilangan bulat).
pub(crate) fn parse_limit(uri: &Uri) -> Result<Option<i64>, &'static str> {
    parse_params(uri, false).map(|p| p.limit)
}

fn bad_request(msg: &'static str) -> Response {
    api_error(StatusCode::BAD_REQUEST, msg)
}

/// Urutan: login (401), validasi parameter (400), database ada (503), query (503 bila gagal).
async fn run<T, Fut>(
    s: &AppState,
    headers: &HeaderMap,
    parsed: Result<Params, &'static str>,
    what: &'static str,
    query: impl FnOnce(bot_db::PgPool, Params) -> Fut,
) -> Response
where
    T: Serialize,
    Fut: Future<Output = bot_db::DbResult<T>>,
{
    if authenticated_session(s, headers).is_none() {
        return api_error(StatusCode::UNAUTHORIZED, "Autentikasi diperlukan.");
    }
    let params = match parsed {
        Ok(p) => p,
        Err(msg) => return bad_request(msg),
    };
    let Some(pool) = s.db.clone() else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, DB_UNAVAILABLE);
    };
    match tokio::time::timeout(DB_QUERY_TIMEOUT, query(pool, params)).await {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(err)) => {
            tracing::warn!("query database '{what}' gagal: {err}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, DB_UNAVAILABLE)
        }
        Err(_) => {
            tracing::warn!("query database '{what}' melebihi batas waktu");
            api_error(StatusCode::SERVICE_UNAVAILABLE, DB_UNAVAILABLE)
        }
    }
}

pub(crate) async fn positions_handler(
    State(s): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    run(
        &s,
        &headers,
        parse_params(&uri, true),
        "positions",
        |pool, p| async move {
            let rows = bot_db::list_positions(
                &pool,
                p.open.unwrap_or(false),
                bot_db::clamp_limit(p.limit),
            )
            .await?;
            Ok(Items { items: rows })
        },
    )
    .await
}

pub(crate) async fn pnl_handler(
    State(s): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let mode = s.mode.as_str();
    run(
        &s,
        &headers,
        parse_params(&uri, false).and_then(no_limit),
        "pnl",
        |pool, _| async move { bot_db::pnl_summary(&pool, mode).await },
    )
    .await
}

fn no_limit(p: Params) -> Result<Params, &'static str> {
    if p.limit.is_some() {
        return Err("Parameter query tidak dikenal atau duplikat.");
    }
    Ok(p)
}

pub(crate) async fn trades_handler(
    State(s): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    run(
        &s,
        &headers,
        parse_params(&uri, false),
        "trades",
        |pool, p| async move {
            let rows = bot_db::list_orders(&pool, bot_db::clamp_limit(p.limit)).await?;
            Ok(Items { items: rows })
        },
    )
    .await
}

pub(crate) async fn audit_handler(
    State(s): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    run(
        &s,
        &headers,
        parse_params(&uri, false),
        "audit",
        |pool, p| async move {
            let rows = bot_db::list_audit(&pool, bot_db::clamp_limit(p.limit)).await?;
            Ok(Items { items: rows })
        },
    )
    .await
}

/// Catat kill switch ke audit_log tanpa menahan respons: tugas terpisah dengan batas waktu,
/// kegagalan hanya dicatat di log.
pub(crate) fn spawn_kill_audit(pool: bot_db::PgPool, username: String, at_unix: i64) {
    tokio::spawn(async move {
        let detail = serde_json::json!({ "username": username, "at": at_unix }).to_string();
        let res = tokio::time::timeout(
            Duration::from_secs(2),
            bot_db::insert_audit(&pool, "kill_switch", "bot-web", &detail),
        )
        .await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => tracing::error!("gagal mencatat audit kill switch: {err}"),
            Err(_) => tracing::error!("pencatatan audit kill switch melebihi batas waktu"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(q: &str, open: bool) -> Result<Params, &'static str> {
        parse_params(&q.parse::<Uri>().unwrap(), open)
    }

    #[test]
    fn parses_valid_and_rejects_invalid() {
        assert_eq!(
            p("/x", true).unwrap(),
            Params {
                limit: None,
                open: None
            }
        );
        assert_eq!(
            p("/x?open=true&limit=5", true).unwrap(),
            Params {
                limit: Some(5),
                open: Some(true)
            }
        );
        assert!(p("/x?limit=abc", true).is_err());
        assert!(p("/x?limit=1&limit=2", true).is_err());
        assert!(p("/x?open=1", true).is_err());
        assert!(p("/x?open=true", false).is_err());
        assert!(p("/x?foo=bar", true).is_err());
        assert!(p("/x?limit", true).is_err());
    }
}
