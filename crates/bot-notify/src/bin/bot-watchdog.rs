//! Pengawas terpisah untuk `bot-engine` (2B.3).
//!
//! Memeriksa file detak (bukan file state risiko) tiap 30 detik. Bila detak lebih tua dari
//! 2 menit saat ada posisi (atau file tidak ada / rusak setelah start), kirim peringatan lewat
//! Telegram (bila env terisi) dan log, ulangi tiap 30 menit, dan kabari saat pulih.
//!
//! Jalankan:
//!   cargo run -p bot-notify --bin bot-watchdog -- [path/to/heartbeat.txt]
//! Variabel env opsional: TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID, WATCHDOG_INTERVAL_SECS (30),
//! WATCHDOG_STALE_SECS (120), WATCHDOG_REPEAT_SECS (1800).

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bot_notify::{Event, Notifier};

const DEFAULT_HEARTBEAT_PATH: &str = "state/heartbeat.txt";
const DEFAULT_INTERVAL_SECS: u64 = 30;
const DEFAULT_STALE_SECS: u64 = 120;
const DEFAULT_REPEAT_SECS: u64 = 1800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Heartbeat {
    unix_secs: u64,
    in_position: bool,
    killed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchDecision {
    Healthy,
    Recovered,
    Alert(String),
    Suppress,
}

#[derive(Debug, Default)]
struct WatchState {
    alerting: bool,
    last_alert_unix: Option<u64>,
}

fn parse_heartbeat(raw: &str) -> Option<Heartbeat> {
    let mut parts = raw.split_whitespace();
    let unix_secs: u64 = parts.next()?.parse().ok()?;
    let in_position = match parts.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let killed = match parts.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(Heartbeat {
        unix_secs,
        in_position,
        killed,
    })
}

fn evaluate(
    state: &mut WatchState,
    hb: Result<Heartbeat, String>,
    now_unix: u64,
    stale_secs: u64,
    repeat_secs: u64,
) -> WatchDecision {
    let problem = match hb {
        Ok(h) => {
            let age = now_unix.saturating_sub(h.unix_secs);
            if age > stale_secs && h.in_position {
                Some(format!(
                    "detak engine basi {age} dtk (batas {stale_secs} dtk) saat memegang posisi terbuka (killed={})",
                    h.killed
                ))
            } else {
                None
            }
        }
        Err(reason) => Some(format!("detak engine tidak terbaca: {reason}")),
    };

    match problem {
        None => {
            if state.alerting {
                state.alerting = false;
                state.last_alert_unix = None;
                WatchDecision::Recovered
            } else {
                WatchDecision::Healthy
            }
        }
        Some(msg) => {
            let should_send = match state.last_alert_unix {
                None => true,
                Some(last) => now_unix.saturating_sub(last) >= repeat_secs,
            };
            if should_send {
                state.alerting = true;
                state.last_alert_unix = Some(now_unix);
                WatchDecision::Alert(msg)
            } else {
                WatchDecision::Suppress
            }
        }
    }
}

fn read_heartbeat(path: &Path) -> Result<Heartbeat, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_heartbeat(&raw).ok_or_else(|| format!("format tidak valid di {}", path.display()))
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(default)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn main() {
    let path_arg = std::env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_HEARTBEAT_PATH.to_string());
    let path = Path::new(&path_arg);
    let interval_secs = env_u64("WATCHDOG_INTERVAL_SECS", DEFAULT_INTERVAL_SECS);
    let stale_secs = env_u64("WATCHDOG_STALE_SECS", DEFAULT_STALE_SECS);
    let repeat_secs = env_u64("WATCHDOG_REPEAT_SECS", DEFAULT_REPEAT_SECS);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("gagal membuat runtime Tokio");
    rt.block_on(async move {
        let notifier = Notifier::from_env();
        let mut state = WatchState::default();
        eprintln!(
            "bot-watchdog: memantau {} tiap {interval_secs}d (basi > {stale_secs}d, ulang {repeat_secs}d)",
            path.display()
        );
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
        loop {
            ticker.tick().await;
            let now = now_unix_secs();
            match evaluate(&mut state, read_heartbeat(path), now, stale_secs, repeat_secs) {
                WatchDecision::Healthy | WatchDecision::Suppress => {}
                WatchDecision::Alert(msg) => {
                    eprintln!("PERINGATAN [watchdog]: {msg}");
                    notifier.send(Event::Error {
                        context: "bot-watchdog".into(),
                        message: msg,
                    });
                }
                WatchDecision::Recovered => {
                    let msg = "detak engine kembali normal".to_string();
                    eprintln!("PULIH [watchdog]: {msg}");
                    notifier.send(Event::Error {
                        context: "bot-watchdog (pulih)".into(),
                        message: msg,
                    });
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_heartbeat() {
        assert_eq!(
            parse_heartbeat("1700000000 1 0\n"),
            Some(Heartbeat {
                unix_secs: 1_700_000_000,
                in_position: true,
                killed: false
            })
        );
        assert_eq!(
            parse_heartbeat("1700000000 0 1"),
            Some(Heartbeat {
                unix_secs: 1_700_000_000,
                in_position: false,
                killed: true
            })
        );
        assert!(parse_heartbeat("abc 1 0").is_none());
        assert!(parse_heartbeat("100 2 0").is_none());
        assert!(parse_heartbeat("100 1").is_none());
        assert!(parse_heartbeat("100 1 0 extra").is_none());
    }

    #[test]
    fn alerts_repeats_and_recovers() {
        let mut s = WatchState::default();
        let stale_in_pos = Ok(Heartbeat {
            unix_secs: 1_000,
            in_position: true,
            killed: false,
        });
        let stale_flat = Ok(Heartbeat {
            unix_secs: 1_000,
            in_position: false,
            killed: false,
        });
        let fresh = Ok(Heartbeat {
            unix_secs: 3_000,
            in_position: true,
            killed: false,
        });

        // Basi saat flat tidak memicu alarm posisi.
        assert_eq!(
            evaluate(&mut s, stale_flat, 1_200, 120, 1_800),
            WatchDecision::Healthy
        );
        // Basi saat memegang posisi memicu alert pertama.
        assert!(matches!(
            evaluate(&mut s, stale_in_pos.clone(), 1_200, 120, 1_800),
            WatchDecision::Alert(_)
        ));
        // Sebelum 30 menit ditekan agar tidak spam.
        assert_eq!(
            evaluate(&mut s, stale_in_pos.clone(), 1_500, 120, 1_800),
            WatchDecision::Suppress
        );
        // Setelah 30 menit diulang.
        assert!(matches!(
            evaluate(&mut s, stale_in_pos, 3_000, 120, 1_800),
            WatchDecision::Alert(_)
        ));
        // Detak segar mengirim pesan pulih satu kali.
        assert_eq!(
            evaluate(&mut s, fresh.clone(), 3_010, 120, 1_800),
            WatchDecision::Recovered
        );
        assert_eq!(
            evaluate(&mut s, fresh, 3_040, 120, 1_800),
            WatchDecision::Healthy
        );
    }

    #[test]
    fn missing_file_triggers_alert() {
        let mut s = WatchState::default();
        assert!(matches!(
            evaluate(&mut s, Err("tidak ada".into()), 1_000, 120, 1_800),
            WatchDecision::Alert(_)
        ));
    }
}
