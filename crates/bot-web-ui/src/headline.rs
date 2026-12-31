//! Kalimat keadaan bot untuk Ringkasan, hanya dari fakta yang dilaporkan API.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headline {
    pub text: String,
    pub tone: Tone,
}

/// `killed` bernilai Some hanya bila state risiko terbaca.
pub fn headline(
    state_status: &str,
    state_available: bool,
    killed: Option<bool>,
    db_connected: bool,
) -> Headline {
    let db = if db_connected {
        "Database terhubung."
    } else {
        "Database belum terhubung."
    };
    let (text, tone) = match (state_available, killed) {
        (true, Some(true)) => (
            format!(
                "Kill switch aktif: entry baru diblokir dan posisi terbuka ditutup dalam beberapa detik (cek tiap 5 detik). {db}"
            ),
            Tone::Danger,
        ),
        (true, Some(false)) => (
            format!(
                "State risiko terbaca normal dan kill switch nonaktif. Status berjalan bot belum dilaporkan. {db}"
            ),
            Tone::Ok,
        ),
        _ => {
            let why = match state_status {
                "missing" => {
                    return Headline {
                        text: format!(
                            "File state risiko belum ada; bot-engine belum menulis state awal. Kill switch tetap dapat diaktifkan sebelum bar pertama. {db}"
                        ),
                        tone: Tone::Warn,
                    };
                }
                "unsafe" => "File state risiko ditolak karena bukan file reguler yang aman.",
                "corrupt" => "File state risiko tidak valid.",
                "busy" => "File state risiko sedang dipakai proses lain.",
                "unreadable" => "File state risiko tidak dapat dibaca.",
                _ => "State risiko tidak tersedia.",
            };
            (
                format!("{why} Kill switch tidak bisa dipakai. {db}"),
                Tone::Warn,
            )
        }
    };
    Headline { text, tone }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn killed_is_danger() {
        let h = headline("ready", true, Some(true), true);
        assert_eq!(h.tone, Tone::Danger);
        assert!(h.text.contains("dalam beberapa detik (cek tiap 5 detik)"));
        assert!(h.text.starts_with("Kill switch aktif"));
        assert!(h.text.ends_with("Database terhubung."));
    }

    #[test]
    fn ready_is_ok_and_does_not_claim_bot_running() {
        let h = headline("ready", true, Some(false), false);
        assert_eq!(h.tone, Tone::Ok);
        assert!(h.text.contains("belum dilaporkan"));
        assert!(h.text.ends_with("Database belum terhubung."));
    }

    #[test]
    fn every_unavailable_status_is_warn_with_its_own_cause() {
        let mut seen = Vec::new();
        for status in ["missing", "unsafe", "corrupt", "busy", "unreadable", "xyz"] {
            let h = headline(status, false, None, false);
            assert_eq!(h.tone, Tone::Warn);
            assert!(h.text.contains("Kill switch"));
            assert_eq!(
                h.text.contains("tetap dapat diaktifkan"),
                status == "missing"
            );
            assert!(!seen.contains(&h.text), "pesan ganda untuk {status}");
            seen.push(h.text);
        }
    }
}
