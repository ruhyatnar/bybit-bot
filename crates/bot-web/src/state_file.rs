//! Baca dan aktifkan kill switch pada file `state_path` (format TOML milik `bot_core::risk::RiskState`).
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use bot_core::risk::{LockError, RiskState, lock_state_file_with_timeout};
use serde::Serialize;

use crate::auth::random_hex_32;

const MAX_STATE_FILE_BYTES: u64 = 1024 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub struct RiskStateDto {
    pub start_equity: f64,
    pub killed: bool,
    pub account_baseline: Option<f64>,
    pub bot_capital: Option<f64>,
}

impl From<RiskState> for RiskStateDto {
    fn from(s: RiskState) -> Self {
        Self {
            start_equity: s.start_equity,
            killed: s.killed,
            account_baseline: s.account_baseline,
            bot_capital: s.bot_capital,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RiskStateView {
    pub state_available: bool,
    pub state_status: &'static str,
    pub state_message: Option<&'static str>,
    pub risk_state: Option<RiskStateDto>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillError {
    Missing,
    Unsafe,
    Corrupt,
    Busy,
    Io,
}

impl KillError {
    pub fn safe_message(self) -> &'static str {
        match self {
            Self::Missing => "File state risiko belum tersedia.",
            Self::Unsafe => "File state risiko ditolak karena bukan file reguler yang aman.",
            Self::Corrupt => {
                "Format file state risiko tidak valid. Periksa file state sebelum mengaktifkan kill switch dari web."
            }
            Self::Busy => "File state risiko sedang dikunci proses lain. Coba lagi sebentar.",
            Self::Io => "Gagal memperbarui file state risiko secara atomik.",
        }
    }
}

/// Baca `state_path` tanpa membocorkan path filesystem, detail error OS, atau stack trace.
/// Membuka file langsung dengan `O_NOFOLLOW | O_NONBLOCK` dan batas ukuran untuk mencegah TOCTOU/FIFO.
pub fn read_risk_state(path: &Path) -> RiskStateView {
    let raw = match read_regular_nofollow_bounded(path) {
        Ok(s) => s,
        Err(KillError::Missing) => {
            return unavailable(
                "missing",
                "File state risiko belum tersedia sebelum bar pertama. Kill switch tetap dapat diaktifkan.",
            );
        }
        Err(KillError::Unsafe) => {
            tracing::warn!("state risiko bukan file reguler atau berupa symlink");
            return unavailable(
                "unsafe",
                "File state risiko ditolak karena bukan file reguler yang aman.",
            );
        }
        Err(KillError::Corrupt) => {
            tracing::warn!("ukuran file state risiko melebihi batas");
            return unavailable("corrupt", "Ukuran file state risiko tidak valid.");
        }
        Err(KillError::Busy) => {
            tracing::warn!("file state risiko sedang dikunci proses lain");
            return unavailable("busy", KillError::Busy.safe_message());
        }
        Err(KillError::Io) => {
            tracing::warn!("gagal membaca file state risiko");
            return unavailable("unreadable", "File state risiko tidak dapat dibaca.");
        }
    };

    match parse_and_validate_state(&raw) {
        Ok(parsed) => RiskStateView {
            state_available: true,
            state_status: "ready",
            state_message: None,
            risk_state: Some(parsed.into()),
        },
        Err(_) => {
            tracing::warn!("format file state risiko tidak valid");
            unavailable("corrupt", "Format file state risiko tidak valid.")
        }
    }
}

/// Set `killed = true` secara atomik sambil mempertahankan seluruh field TOML yang sudah ada.
/// Memegang kunci lintas proses (`flock`) bersama `bot-engine` agar penulisan paralel tidak saling menimpa.
pub fn activate_kill_switch(path: &Path) -> Result<RiskState, KillError> {
    // Tolak target tidak aman (symlink, FIFO, direktori) sebelum membuat direktori atau file `.lock`.
    match read_regular_nofollow_bounded(path) {
        Ok(_) | Err(KillError::Missing) => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        match std::fs::symlink_metadata(parent) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return Err(KillError::Unsafe),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(parent).map_err(|e| {
                    tracing::warn!("gagal membuat direktori state risiko: {}", e.kind());
                    KillError::Io
                })?;
            }
            Err(e) => {
                tracing::warn!("gagal memeriksa direktori state risiko: {}", e.kind());
                return Err(KillError::Io);
            }
        }
    }
    let _lock = lock_state_file_with_timeout(path, LOCK_TIMEOUT).map_err(|err| match err {
        LockError::Busy(_) => {
            tracing::warn!("kunci lintas proses state risiko sedang sibuk");
            KillError::Busy
        }
        LockError::Io(_) => {
            tracing::warn!("gagal memperoleh kunci lintas proses state risiko");
            KillError::Io
        }
    })?;

    // Baca ulang di dalam kunci untuk mencegah race baca-ubah-simpan dengan bot-engine.
    let raw = match read_regular_nofollow_bounded(path) {
        Ok(raw) => raw,
        Err(KillError::Missing) => {
            // Sebelum bar pertama: state minimal yang dikenali bot-engine sebagai kill awal.
            let fresh = RiskState {
                start_equity: 0.0,
                killed: true,
                account_baseline: None,
                bot_capital: None,
                daily_utc_day: None,
                daily_start_equity: None,
                accrued_sell_tax: 0.0,
            };
            let raw = toml::to_string(&fresh).map_err(|_| KillError::Corrupt)?;
            atomic_replace_regular_file(path, raw.as_bytes())?;
            return Ok(fresh);
        }
        Err(e) => return Err(e),
    };
    let mut table: toml::Table = toml::from_str(&raw).map_err(|_| KillError::Corrupt)?;
    let _validated = parse_and_validate_state(&raw)?;

    table.insert("killed".to_string(), toml::Value::Boolean(true));
    let updated_raw = toml::to_string(&table).map_err(|_| KillError::Corrupt)?;
    let updated = parse_and_validate_state(&updated_raw)?;
    if !updated.killed {
        return Err(KillError::Corrupt);
    }

    atomic_replace_regular_file(path, updated_raw.as_bytes())?;
    Ok(updated)
}

fn unavailable(status: &'static str, message: &'static str) -> RiskStateView {
    RiskStateView {
        state_available: false,
        state_status: status,
        state_message: Some(message),
        risk_state: None,
    }
}

fn read_regular_nofollow_bounded(path: &Path) -> Result<String, KillError> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => KillError::Missing,
        #[cfg(unix)]
        _ if e.raw_os_error() == Some(libc::ELOOP) => KillError::Unsafe,
        _ => {
            tracing::warn!("gagal membuka file state risiko: {}", e.kind());
            KillError::Io
        }
    })?;
    let meta = file.metadata().map_err(|e| {
        tracing::warn!("gagal memeriksa metadata fd state risiko: {}", e.kind());
        KillError::Io
    })?;
    if !meta.file_type().is_file() {
        return Err(KillError::Unsafe);
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(KillError::Corrupt);
    }
    let mut raw = String::new();
    file.take(MAX_STATE_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|e| {
            tracing::warn!("gagal membaca isi file state risiko: {}", e.kind());
            KillError::Io
        })?;
    if raw.len() as u64 > MAX_STATE_FILE_BYTES {
        return Err(KillError::Corrupt);
    }
    Ok(raw)
}

fn parse_and_validate_state(raw: &str) -> Result<RiskState, KillError> {
    let state: RiskState = toml::from_str(raw).map_err(|_| KillError::Corrupt)?;
    if !state.start_equity.is_finite() {
        return Err(KillError::Corrupt);
    }
    if let Some(baseline) = state.account_baseline
        && !baseline.is_finite()
    {
        return Err(KillError::Corrupt);
    }
    if let Some(cap) = state.bot_capital
        && (!cap.is_finite() || cap <= 0.0)
    {
        return Err(KillError::Corrupt);
    }
    // `start_equity = 0.0` hanya sah untuk kill sebelum bar pertama.
    if state.start_equity == 0.0 && !state.killed {
        return Err(KillError::Corrupt);
    }
    if state.daily_utc_day.is_some() != state.daily_start_equity.is_some() {
        return Err(KillError::Corrupt);
    }
    if let Some(day_eq) = state.daily_start_equity
        && (!day_eq.is_finite() || day_eq <= 0.0)
    {
        return Err(KillError::Corrupt);
    }
    if !state.accrued_sell_tax.is_finite() || state.accrued_sell_tax < 0.0 {
        return Err(KillError::Corrupt);
    }
    Ok(state)
}

fn ensure_regular_non_symlink(path: &Path) -> Result<(), KillError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => KillError::Missing,
        _ => {
            tracing::warn!("gagal memeriksa metadata state risiko: {}", e.kind());
            KillError::Io
        }
    })?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(KillError::Unsafe);
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(KillError::Corrupt);
    }
    Ok(())
}

fn atomic_replace_regular_file(path: &Path, content: &[u8]) -> Result<(), KillError> {
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("risk_state");
    let nonce = random_hex_32().map_err(|_| KillError::Io)?;
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        &nonce[..16]
    ));

    let write_res = (|| -> Result<(), KillError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path).map_err(|e| {
            tracing::warn!("gagal membuat file sementara state risiko: {}", e.kind());
            KillError::Io
        })?;
        file.write_all(content).map_err(|e| {
            tracing::warn!("gagal menulis file sementara state risiko: {}", e.kind());
            KillError::Io
        })?;
        file.sync_all().map_err(|e| {
            tracing::warn!("gagal sync_all file sementara state risiko: {}", e.kind());
            KillError::Io
        })?;
        drop(file);

        // Periksa ulang tepat sebelum rename agar symlink yang baru dipasang tetap ditolak.
        match ensure_regular_non_symlink(path) {
            Ok(()) | Err(KillError::Missing) => {}
            Err(e) => return Err(e),
        }
        std::fs::rename(&tmp_path, path).map_err(|e| {
            tracing::warn!("gagal rename file sementara state risiko: {}", e.kind());
            KillError::Io
        })?;
        sync_parent_dir(parent)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_res
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) -> Result<(), KillError> {
    let dir = File::open(parent).map_err(|e| {
        tracing::warn!("gagal membuka direktori state risiko: {}", e.kind());
        KillError::Io
    })?;
    match dir.sync_all() {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        Err(e) => {
            tracing::warn!("gagal sync_all direktori state risiko: {}", e.kind());
            Err(KillError::Io)
        }
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) -> Result<(), KillError> {
    Ok(())
}
