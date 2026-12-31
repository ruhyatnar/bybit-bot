//! Klien fetch same-origin untuk API JSON bot-web. Token CSRF hanya di memori.

use std::cell::RefCell;

use gloo_net::http::{RequestBuilder, Response};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use web_sys::RequestCredentials;

use crate::types::{ApiError, KillOk, LoginOk, LogoutOk};

#[derive(Debug, Clone, PartialEq)]
pub struct ApiErr {
    /// 0 bila server tidak terjangkau.
    pub status: u16,
    pub message: String,
    pub retry_after: Option<String>,
}

thread_local! {
    static CSRF: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn set_csrf(token: &str) {
    CSRF.with(|c| *c.borrow_mut() = token.to_string());
}

pub fn csrf() -> String {
    CSRF.with(|c| c.borrow().clone())
}

pub fn goto_login() {
    let _ = leptos::prelude::window().location().assign("/login");
}

fn network_err() -> ApiErr {
    ApiErr {
        status: 0,
        message: "Server dashboard tidak dapat dijangkau. Pastikan layanan aktif.".to_string(),
        retry_after: None,
    }
}

async fn error_from(resp: Response) -> ApiErr {
    let status = resp.status();
    let retry_after = resp.headers().get("retry-after");
    let message = match resp.json::<ApiError>().await {
        Ok(body) => body.error,
        Err(_) => format!("Permintaan gagal (HTTP {status})."),
    };
    ApiErr {
        status,
        message,
        retry_after,
    }
}

/// 401 di mana pun selain login berarti sesi habis: pindah ke /login.
async fn finish<T: DeserializeOwned>(
    resp: Result<Response, gloo_net::Error>,
    redirect_on_401: bool,
) -> Result<T, ApiErr> {
    let resp = resp.map_err(|_| network_err())?;
    if resp.status() == 401 && redirect_on_401 {
        goto_login();
    }
    if !resp.ok() {
        return Err(error_from(resp).await);
    }
    resp.json::<T>().await.map_err(|_| ApiErr {
        status: resp.status(),
        message: "Respons server tidak dikenali.".to_string(),
        retry_after: None,
    })
}

fn same_origin(builder: RequestBuilder) -> RequestBuilder {
    builder
        .credentials(RequestCredentials::SameOrigin)
        .header("Accept", "application/json")
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, ApiErr> {
    finish(
        same_origin(gloo_net::http::Request::get(path)).send().await,
        true,
    )
    .await
}

async fn post<T: DeserializeOwned>(
    path: &str,
    csrf_token: Option<&str>,
    body: &Value,
    redirect_on_401: bool,
) -> Result<T, ApiErr> {
    let mut builder = same_origin(gloo_net::http::Request::post(path));
    if let Some(token) = csrf_token {
        builder = builder.header("X-CSRF-Token", token);
    }
    let request = builder.json(body).map_err(|_| network_err())?;
    finish(request.send().await, redirect_on_401).await
}

pub async fn login(username: &str, password: &str) -> Result<LoginOk, ApiErr> {
    let body = json!({ "username": username, "password": password });
    post("/api/login", None, &body, false).await
}

pub async fn kill() -> Result<KillOk, ApiErr> {
    post(
        "/api/kill",
        Some(&csrf()),
        &json!({ "confirm": true }),
        true,
    )
    .await
}

pub async fn logout() -> Result<LogoutOk, ApiErr> {
    post("/api/logout", Some(&csrf()), &json!({}), false).await
}
