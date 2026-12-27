//! Autentikasi fail-closed, sesi acak in-memory (TTL 12 jam), CSRF per sesi, dan rate limit login.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use time::OffsetDateTime;

pub const SESSION_COOKIE_NAME: &str = "bybit_bot_session";
pub const SESSION_TTL_SECS: u64 = 12 * 3600;
const SESSION_TTL: Duration = Duration::from_secs(SESSION_TTL_SECS);
const MAX_SESSIONS: usize = 64;
const MIN_PASSWORD_CHARS: usize = 8;

const RATE_LIMIT_MAX_FAILURES: u32 = 5;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(15 * 60);
const RATE_LIMIT_MAX_KEYS: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum AuthConfigError {
    #[error("WEB_PASSWORD wajib diisi dan tidak boleh kosong")]
    MissingPassword,
    #[error("WEB_PASSWORD minimal 8 karakter")]
    PasswordTooShort,
    #[error("WEB_USERNAME tidak boleh kosong")]
    EmptyUsername,
    #[error("variabel lingkungan {name} harus bernilai 'true' atau 'false'")]
    InvalidEnvBool { name: &'static str },
}

pub fn parse_env_bool(name: &'static str, raw: Option<&str>) -> Result<bool, AuthConfigError> {
    match raw {
        None | Some("") | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => Err(AuthConfigError::InvalidEnvBool { name }),
    }
}

#[derive(Clone)]
pub struct AuthConfig {
    username: String,
    username_hash: [u8; 32],
    password_hash: [u8; 32],
    cookie_secure: bool,
}

impl AuthConfig {
    pub fn from_env() -> Result<Self, AuthConfigError> {
        let username = std::env::var("WEB_USERNAME").ok();
        let password = std::env::var("WEB_PASSWORD").ok();
        let cookie_secure_raw = std::env::var("WEB_COOKIE_SECURE").ok();
        let cookie_secure = parse_env_bool("WEB_COOKIE_SECURE", cookie_secure_raw.as_deref())?;
        Self::from_values(username.as_deref(), password.as_deref(), cookie_secure)
    }

    pub fn from_values(
        username: Option<&str>,
        password: Option<&str>,
        cookie_secure: bool,
    ) -> Result<Self, AuthConfigError> {
        let username = username.unwrap_or("admin").trim().to_string();
        if username.is_empty() {
            return Err(AuthConfigError::EmptyUsername);
        }
        let password = password.ok_or(AuthConfigError::MissingPassword)?;
        if password.is_empty() || password.trim().is_empty() {
            return Err(AuthConfigError::MissingPassword);
        }
        if password.chars().count() < MIN_PASSWORD_CHARS {
            return Err(AuthConfigError::PasswordTooShort);
        }
        Ok(Self {
            username_hash: sha256_bytes(username.as_bytes()),
            password_hash: sha256_bytes(password.as_bytes()),
            username,
            cookie_secure,
        })
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn cookie_secure(&self) -> bool {
        self.cookie_secure
    }

    /// Bandingkan kedua kredensial dengan SHA-256 + `ct_eq` tanpa short-circuit.
    pub fn verify(&self, username: &str, password: &str) -> bool {
        let user_ok = self
            .username_hash
            .ct_eq(&sha256_bytes(username.trim().as_bytes()));
        let pass_ok = self.password_hash.ct_eq(&sha256_bytes(password.as_bytes()));
        bool::from(user_ok & pass_ok)
    }

    pub fn session_cookie_header(&self, token: &str) -> String {
        let secure = if self.cookie_secure { "; Secure" } else { "" };
        format!(
            "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_TTL_SECS}{secure}"
        )
    }

    pub fn clear_session_cookie_header(&self) -> String {
        let secure = if self.cookie_secure { "; Secure" } else { "" };
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0{secure}")
    }
}

#[derive(Clone)]
pub struct SessionInfo {
    pub username: String,
    pub csrf_token: String,
    pub expires_at_unix: i64,
    csrf_hash: [u8; 32],
}

impl SessionInfo {
    pub fn verify_csrf(&self, provided: &str) -> bool {
        let provided_hash = sha256_bytes(provided.as_bytes());
        bool::from(self.csrf_hash.ct_eq(&provided_hash))
    }
}

struct SessionEntry {
    info: SessionInfo,
    expires_at: Instant,
    created_at: Instant,
}

#[derive(Clone, Default)]
pub struct SessionStore {
    inner: Arc<Mutex<HashMap<[u8; 32], SessionEntry>>>,
}

pub struct CreatedSession {
    pub token: String,
    pub info: SessionInfo,
}

impl SessionStore {
    pub fn create(&self, username: &str) -> Result<CreatedSession, getrandom::Error> {
        let token = random_hex_32()?;
        let csrf_token = random_hex_32()?;
        let token_hash = sha256_bytes(token.as_bytes());
        let csrf_hash = sha256_bytes(csrf_token.as_bytes());
        let now = Instant::now();
        let expires_at_unix = OffsetDateTime::now_utc().unix_timestamp() + SESSION_TTL_SECS as i64;
        let info = SessionInfo {
            username: username.to_string(),
            csrf_token,
            expires_at_unix,
            csrf_hash,
        };

        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, entry| entry.expires_at > now);
        if map.len() >= MAX_SESSIONS
            && let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(key, _)| *key)
        {
            map.remove(&oldest_key);
        }
        map.insert(
            token_hash,
            SessionEntry {
                info: info.clone(),
                expires_at: now + SESSION_TTL,
                created_at: now,
            },
        );
        Ok(CreatedSession { token, info })
    }

    pub fn get(&self, token: &str) -> Option<SessionInfo> {
        if !is_valid_token_format(token) {
            return None;
        }
        let token_hash = sha256_bytes(token.as_bytes());
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, entry| entry.expires_at > now);
        map.get(&token_hash).map(|entry| entry.info.clone())
    }

    pub fn remove(&self, token: &str) -> bool {
        if !is_valid_token_format(token) {
            return false;
        }
        let token_hash = sha256_bytes(token.as_bytes());
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(&token_hash).is_some()
    }
}

struct FailureBucket {
    count: u32,
    window_start: Instant,
}

#[derive(Clone)]
pub struct LoginRateLimiter {
    inner: Arc<Mutex<HashMap<String, FailureBucket>>>,
    max_failures: u32,
    window: Duration,
    max_keys: usize,
}

impl Default for LoginRateLimiter {
    fn default() -> Self {
        Self::new(
            RATE_LIMIT_MAX_FAILURES,
            RATE_LIMIT_WINDOW,
            RATE_LIMIT_MAX_KEYS,
        )
    }
}

impl LoginRateLimiter {
    pub fn new(max_failures: u32, window: Duration, max_keys: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            max_failures,
            window,
            max_keys,
        }
    }

    /// Kembalikan `Some(retry_after_secs)` bila klien sedang terkunci akibat gagal berulang.
    pub fn check_blocked(&self, key: &str) -> Option<u64> {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, b| now.saturating_duration_since(b.window_start) < self.window);
        if let Some(bucket) = map.get(key) {
            if bucket.count >= self.max_failures {
                let elapsed = now.saturating_duration_since(bucket.window_start);
                let remaining = self.window.saturating_sub(elapsed).as_secs().max(1);
                return Some(remaining);
            }
            return None;
        }
        // Fail-closed bila kapasitas penuh oleh bucket yang seluruhnya sedang terkunci,
        // supaya banjir kunci palsu tidak bisa menghapus lockout yang aktif.
        if map.len() >= self.max_keys && map.values().all(|b| b.count >= self.max_failures) {
            let min_elapsed = map
                .values()
                .map(|b| now.saturating_duration_since(b.window_start))
                .max()
                .unwrap_or_default();
            let remaining = self.window.saturating_sub(min_elapsed).as_secs().max(1);
            return Some(remaining);
        }
        None
    }

    pub fn record_failure(&self, key: &str) {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.retain(|_, b| now.saturating_duration_since(b.window_start) < self.window);
        if !map.contains_key(key) && map.len() >= self.max_keys {
            // Utamakan eviksi bucket yang belum terkunci agar lockout aktif tetap bertahan.
            let candidate = map
                .iter()
                .filter(|(_, b)| b.count < self.max_failures)
                .min_by_key(|(_, b)| (b.count, b.window_start))
                .map(|(k, _)| k.clone());
            if let Some(evict_key) = candidate {
                map.remove(&evict_key);
            } else {
                return;
            }
        }
        let bucket = map.entry(key.to_string()).or_insert(FailureBucket {
            count: 0,
            window_start: now,
        });
        bucket.count = bucket.count.saturating_add(1);
    }

    pub fn reset(&self, key: &str) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(key);
    }
}

pub fn extract_session_token(cookie_header: Option<&str>) -> Option<String> {
    let raw = cookie_header?;
    for pair in raw.split(';') {
        let trimmed = pair.trim();
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        if name.trim() == SESSION_COOKIE_NAME {
            let token = value.trim();
            if is_valid_token_format(token) {
                return Some(token.to_string());
            }
            return None;
        }
    }
    None
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(input);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn random_hex_32() -> Result<String, getrandom::Error> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf)?;
    Ok(hex::encode(buf))
}

fn is_valid_token_format(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}
